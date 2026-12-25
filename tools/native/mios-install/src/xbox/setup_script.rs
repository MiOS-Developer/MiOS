// AI-hint: Renders the Xbox image's SYSTEM setup stage (the PowerShell setup script and SetupComplete.cmd) from the rendered xbox-spec.json and the verified installers.
// AI-related: usr/libexec/mios/win/xbox/answer.py, usr/share/mios/windows/build/MiOS-Xbox.Provision.ps1, usr/share/mios/windows/build/MiOS-Xbox-Release-Signing.cer, tools/native/mios-install/src/xbox/stage.rs
use super::{
    answer::{req, PayloadError, GROUP_SIDS, INSTALLER_ROLES, PS_EXE, SETUP_SCRIPT},
    base::{checked_tree_file, psq, sha256_bytes, sha256_file},
    value::{repr, Dict, Value},
};
use base64::Engine;
use std::{
    fmt::Display,
    fs::{self, File},
    io::Read,
    path::Path,
};

pub const TOOLS: &[mios_runtime::Tool] = &[];

const RELEASE_CERT: &str = "usr/share/mios/windows/build/MiOS-Xbox-Release-Signing.cer";
const RELEASE_CERT_SHA256: &str =
    "5cda2fa60260fec3d10c4c6871bfb83b089c14dcf3cf2067cdc00e9db99208af";
const RELEASE_CERT_THUMBPRINT: &str = "5C9B587A51195A7F69571E28ADECE704B29FCB25";

type Result<T> = std::result::Result<T, PayloadError>;

fn fail<T>(why: impl Into<String>) -> Result<T> {
    Err(PayloadError(why.into()))
}

/// The functions every step of the stage uses.
const PS_LIB: &str = r##"
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$MiOSState = [ordered]@{}
$script:MiOSSerial = $null
function Open-MiOSSerial {
    # Host-readable log: the domain logs this guest port to a host file ([vm.looking_glass].serial_log). A
    # System.IO.Ports.SerialPort, never [IO.File] on \\.\COM1 (.NET Framework FileStream refuses device paths).
    if ($script:MiOSSerial -and $script:MiOSSerial.IsOpen) { return }
    try {
        $p = New-Object System.IO.Ports.SerialPort -ArgumentList $MiOSSerialPort, $MiOSSerialBaud
        $p.WriteTimeout = 2000
        $p.NewLine = "`r`n"
        $p.Open()
        $script:MiOSSerial = $p
    } catch { $script:MiOSSerial = $null }
}
function Write-MiOSLog([string]$m) {
    $line = "[{0}] [MiOS {1}] {2}" -f [DateTime]::UtcNow.ToString('o'), $MiOSStage, $m
    Write-Output $line
    Open-MiOSSerial
    if ($script:MiOSSerial) {
        try { $script:MiOSSerial.WriteLine($line) } catch { try { $script:MiOSSerial.Close() } catch {}; $script:MiOSSerial = $null }
    }
    try { Add-Content -LiteralPath $MiOSLogFile -Value $line -Encoding UTF8 -ErrorAction SilentlyContinue } catch {}
}
function Invoke-MiOSStep([string]$Name, [scriptblock]$Body) {
    Write-MiOSLog "$Name start"
    try { & $Body; $MiOSState[$Name] = 'ok'; Write-MiOSLog "$Name ok" }
    catch { $MiOSState[$Name] = "failed: $($_.Exception.Message)"; Write-MiOSLog "$Name FAILED: $($_.Exception.Message)" }
}
# -- guest devices (xbox-bm-01): one image for VMs and bare metal, decided per PCI device ---------------------------
$MiOSDevices = [ordered]@{}
function Get-MiOSPciIds {
    # present PCI functions as 'VVVV:DDDD' (PCI\VEN_VVVV&DEV_DDDD...)
    @(Get-PnpDevice -PresentOnly -ErrorAction Stop | ForEach-Object {
        if ([string]$_.InstanceId -match '^PCI\\VEN_([0-9A-Fa-f]{4})&DEV_([0-9A-Fa-f]{4})') { '{0}:{1}' -f $Matches[1].ToUpper(), $Matches[2].ToUpper() }
    } | Sort-Object -Unique)
}
function Find-MiOSPciMatch([string[]]$Patterns, [string[]]$Present) {
    # the first present id a 'VVVV:DDDD' / 'VVVV:*' pattern matches, else $null
    foreach ($p in $Patterns) {
        $pv, $pd = ([string]$p).ToUpper() -split ':', 2
        foreach ($id in $Present) {
            $iv, $id2 = ([string]$id) -split ':', 2
            if ($iv -eq $pv -and ($pd -eq '*' -or $pd -eq $id2)) { return $id }
        }
    }
    return $null
}
function Invoke-MiOSGuestStep([string]$Name, [string]$Device, [scriptblock]$Body) {
    # a guest-only step runs only when its SSOT-declared device is present; otherwise it is "not applicable" with the
    # probe's evidence -- never failed, never queued for retry, its service never started
    $d = $MiOSDevices[$Device]
    if (-not $d) { $MiOSState[$Name] = "failed: device $Device was not probed"; Write-MiOSLog "$Name FAILED: device $Device was not probed"; return }
    if (-not $d.present) {
        $why = "not applicable: no $Device device (PCI $(@($d.pci) -join '|') absent)"
        $MiOSState[$Name] = $why
        Write-MiOSLog "$Name $why"
        return
    }
    Invoke-MiOSStep $Name $Body
}
function Assert-MiOSSha256([string]$Path, [string]$Sha256) {
    $got = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($got -ne $Sha256.ToLowerInvariant()) { throw "$Path sha256 $got does not match the build manifest" }
}
function Assert-MiOSSigned([string]$Path, [string]$Signer) {
    # rendered only for installers their publisher signs; an unsigned artefact is anchored by Assert-MiOSSha256 alone
    if (-not $Signer) { throw "$Path`: no expected Authenticode signer" }
    $s = Get-AuthenticodeSignature -LiteralPath $Path
    if ($s.Status -ne 'Valid' -or -not $s.SignerCertificate -or $s.SignerCertificate.Subject -notmatch [regex]::Escape($Signer)) {
        throw "$Path Authenticode $($s.Status) ($($s.SignerCertificate.Subject)); expected a valid signature by $Signer"
    }
}
function Invoke-MiOSInstaller([string]$File, [string[]]$Arguments) {
    $p = Start-Process -FilePath $File -ArgumentList $Arguments -Wait -PassThru -WindowStyle Hidden
    if ($p.ExitCode -notin 0, 1641, 3010) { throw "$File exited $($p.ExitCode)" }
}
function Invoke-MiOSMsi([string]$Msi, [string]$Name, [string[]]$Properties = @()) {
    # One MSI per call (never a composite bundle), with a verbose log the failure message points at; $Properties are
    # NAME=value public properties from the SSOT.
    New-Item -ItemType Directory -Force -Path $MiOSLogDir | Out-Null
    $log = Join-Path $MiOSLogDir "$Name.msi.log"
    $p = Start-Process -FilePath (Join-Path $env:SystemRoot 'System32\msiexec.exe') -Wait -PassThru -WindowStyle Hidden `
        -ArgumentList (@('/i', ('"{0}"' -f $Msi), '/qn', '/norestart', '/l*v', ('"{0}"' -f $log)) + @($Properties))
    if ($p.ExitCode -notin 0, 1641, 3010) {
        $why = ''
        try { $why = (@(Get-Content -LiteralPath $log -Tail 600 | Select-String -Pattern 'Return value 3|Error \d{4}\.' | Select-Object -Last 2 | ForEach-Object { $_.Line.Trim() }) -join ' | ') } catch {}
        throw "msiexec $Name exited $($p.ExitCode) (log $log) $why"
    }
}
$script:MiOSRetry = @()
function Add-MiOSRetry([string]$Name, [string]$Msi, [string]$Sha256, [string]$Service) {
    # a guest-tool MSI that failed here is re-run by the SYSTEM retry task at the next startup (until its service exists)
    $script:MiOSRetry += [ordered]@{ name = $Name; msi = $Msi; sha256 = $Sha256; service = $Service }
}
function Start-MiOSDtc {
    # COM+ registrations inside an MSI (qemu-ga's qga-vss RegisterCom) need the Distributed Transaction Coordinator;
    # without it they fail with 0x8004E00F (CONTEXT_E_TMNOTAVAILABLE) and the MSI rolls back
    $d = Get-Service -Name 'MSDTC' -ErrorAction SilentlyContinue
    if (-not $d) { Write-MiOSLog 'MSDTC service absent'; return }
    if ([string]$d.StartType -eq 'Disabled') { Set-Service -Name 'MSDTC' -StartupType Manual }
    if ((Get-Service -Name 'MSDTC').Status -ne 'Running') {
        try { Start-Service -Name 'MSDTC' } catch { Write-MiOSLog "MSDTC did not start: $($_.Exception.Message)" }
    }
    Write-MiOSLog "MSDTC $((Get-Service -Name 'MSDTC').Status)"
}
function Start-MiOSService([string]$Name) {
    Set-Service -Name $Name -StartupType Automatic
    if ((Get-Service -Name $Name).Status -ne 'Running') { Start-Service -Name $Name }
    $st = [string](Get-Service -Name $Name).Status
    if ($st -ne 'Running') { throw "service $Name is $st after start" }
}
function Wait-MiOSListen([int]$Port, [string]$What, [int]$Seconds = 60) {
    # a service reported Running is not a reachable one: require a TCP listener on its port
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        if (@(Get-NetTCPConnection -State Listen -LocalPort $Port -ErrorAction SilentlyContinue).Count) { Write-MiOSLog "$What listening on TCP $Port"; return }
        Start-Sleep -Seconds 2
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "$What is not listening on TCP $Port after $Seconds s"
}
function Get-MiOSAccount {
    try { return [Security.Principal.WindowsIdentity]::GetCurrent().Name } catch { return [Environment]::UserName }
}
function Save-MiOSState([string]$Path) {
    $doc = [ordered]@{ schema = 'mios-xbox-setup-state/2'; stage = $MiOSStage; account = (Get-MiOSAccount)
                       at = [DateTime]::UtcNow.ToString('o'); steps = $MiOSState }
    $tmp = "$Path.tmp"
    [IO.File]::WriteAllText($tmp, ($doc | ConvertTo-Json -Depth 5), [Text.UTF8Encoding]::new($false))
    Move-Item -LiteralPath $tmp -Destination $Path -Force
    $na = @($MiOSState.Values | Where-Object { [string]$_ -like 'not applicable*' }).Count
    Write-MiOSLog "state written: $Path ($(@($MiOSState.Values | Where-Object { $_ -ne 'ok' -and [string]$_ -notlike 'not applicable*' }).Count) failed, $na not applicable, of $($MiOSState.Count))"
}
"##;

/// PowerShell text under construction. In a template, «name» is a variable set here or a dotted path of the spec
/// document, escaped for the single quotes around it; «!name» goes in as it is and «#name» must be an integer.
struct Script<'a> {
    doc: &'a Value,
    vars: Vec<(String, String)>,
    out: String,
}

impl Script<'_> {
    fn set(&mut self, name: &str, value: impl Display) {
        self.vars.push((name.to_owned(), value.to_string()));
    }

    fn get(&self, name: &str) -> Result<String> {
        if let Some(var) = self.vars.iter().rev().find(|var| var.0 == name) {
            return Ok(var.1.clone());
        }
        Ok(top(self.doc, name)?.to_string())
    }

    /// The folder and name of the task `[windows.xbox.provision].<key>` names, as «folder» and «task».
    fn set_task(&mut self, key: &str) -> Result<()> {
        let name = req(&self.doc["spec"], &format!("provision.{key}"))?.to_string();
        let (folder, task) = task_path(&name)?;
        self.set("folder", folder);
        self.set("task", task);
        Ok(())
    }

    fn put(&mut self, template: &str) -> Result<()> {
        let template = template.strip_prefix('\n').unwrap_or(template);
        let mut parts = template.split('«');
        self.out += parts.next().unwrap_or_default();
        for part in parts {
            let (name, rest) = part.split_once('»').unwrap_or((part, ""));
            let value = if let Some(name) = name.strip_prefix('!') {
                self.get(name)?
            } else if let Some(name) = name.strip_prefix('#') {
                match self.get(name)?.trim().parse::<i64>() {
                    Ok(value) => value.to_string(),
                    Err(_) => return fail(format!("{name}: not an integer in xbox-spec.json")),
                }
            } else {
                self.get(name)?.replace('\'', "''")
            };
            self.out += &value;
            self.out += rest;
        }
        Ok(())
    }
}

/// A key of the whole document that must be there.
fn top<'a>(doc: &'a Value, dotted: &str) -> Result<&'a Value> {
    match dotted.strip_prefix("spec.") {
        Some(below) => req(&doc["spec"], below),
        None => doc
            .at(dotted)
            .ok_or_else(|| PayloadError(format!("{dotted}: missing in xbox-spec.json"))),
    }
}

/// `row[key]`, which must be a non-empty string; `what` names the row.
fn text<'a>(row: &'a Value, key: &str, what: &str) -> Result<&'a str> {
    match row[key].text() {
        "" => fail(format!("{what}.{key}: missing in xbox-spec.json")),
        value => Ok(value),
    }
}

/// The list at a key of [windows.xbox]: another type is refused, or the check built from it would be empty.
fn list<'a>(x: &'a Value, dotted: &str) -> Result<&'a [Value]> {
    req(x, dotted)?.as_list().ok_or_else(|| {
        PayloadError(format!(
            "windows.xbox.{dotted}: not a list in xbox-spec.json"
        ))
    })
}

/// The rows of a list that may be absent or empty; `what` names it.
fn optional<'a>(value: &'a Value, what: &str) -> Result<&'a [Value]> {
    match value.as_list() {
        None if value.truthy() => fail(format!("{what}: not a list in xbox-spec.json")),
        _ => Ok(value.rows()),
    }
}

fn table<'a>(x: &'a Value, dotted: &str) -> Result<&'a Dict> {
    req(x, dotted)?.as_dict().ok_or_else(|| {
        PayloadError(format!(
            "windows.xbox.{dotted}: not a table in xbox-spec.json"
        ))
    })
}

fn quoted(rows: &[Value]) -> String {
    rows.iter().map(psq).collect::<Vec<_>>().join(", ")
}

/// The tools of the rendered shell record.
pub fn shell_tools(doc: &Value) -> Result<&Value> {
    let shell = &doc["shell"];
    if shell["tools"].as_dict().is_none() || shell["files"].as_list().is_none() {
        return fail("xbox-spec.json has no shell record (render it with render_spec.py)");
    }
    Ok(&shell["tools"])
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or_default()
}

/// The [windows.xbox.devices.<name>] tables, each with its PCI id patterns.
fn guest_devices(x: &Value) -> Result<Vec<(&str, &[Value])>> {
    let tables = x["devices"].as_dict().into_iter().flat_map(|t| t.items());
    let tables: Vec<_> = tables.filter(|row| row.1.as_dict().is_some()).collect();
    if tables.is_empty() || !x["devices"]["record"].truthy() {
        return fail("windows.xbox.devices: no device tables or no record path (render the spec with render_spec.py)");
    }
    tables
        .into_iter()
        .map(|(name, table)| match table["pci"].rows() {
            [] => fail(format!("windows.xbox.devices.{name}.pci: empty")),
            pci => Ok((name.as_str(), pci)),
        })
        .collect()
}

/// The verified build input of one role: its file is there and still has the recorded sha256.
pub fn installer<'a>(inputs: &'a Value, role: &str) -> Result<&'a Value> {
    let bad = |why: &str| PayloadError(format!("build input {role}: {why}"));
    let row = &inputs["installers"][role];
    let path = row["path"].text();
    if path.is_empty() || !row["sha256"].truthy() {
        return Err(bad("not fetched/verified (inputs.json)"));
    }
    if !Path::new(path).is_file() {
        return Err(bad(&format!("{path} missing")));
    }
    let have =
        sha256_file(Path::new(path)).map_err(|e| bad(&format!("{path} unreadable ({e})")))?;
    if have != row["sha256"].text().to_lowercase() {
        return Err(bad("sha256 differs from the verified download"));
    }
    Ok(row)
}

/// The Authenticode check of an installer its publisher signs. One it does not sign rests on its sha256 alone:
/// NotSigned is never accepted as a signature.
fn signed(var: &str, row: &Value, required: bool) -> Result<String> {
    if row["signer"].truthy() {
        return Ok(format!(
            "    Assert-MiOSSigned {var} {}\n",
            psq(&row["signer"])
        ));
    }
    if required {
        return fail(format!(
            "build input {}: no Authenticode signer recorded for a signed installer",
            row["path"]
        ));
    }
    Ok(String::new())
}

fn glob_matches(glob: &str, name: &str) -> bool {
    let body = regex::escape(glob).replace(r"\*", ".*").replace(r"\?", ".");
    regex::Regex::new(&format!("(?is)^{body}$")).is_ok_and(|glob| glob.is_match(name))
}

/// The file name each installer has in the image, by role.
pub fn installer_names(doc: &Value, inputs: &Value) -> Result<Vec<(&'static str, String)>> {
    let spec = |path: &str| Ok(req(&doc["spec"], path)?.to_string());
    let mut names = Vec::new();
    for role in INSTALLER_ROLES {
        let name = match *role {
            "virtio_guest_tools" => spec("guest_tools.virtio_win_guest_tools.file")?,
            "spice_vdagent" => spec("guest_tools.spice_vdagent.package")?,
            "qemu_ga" => spec("guest_tools.qemu_ga.package")?,
            "looking_glass_host" => "looking-glass-host.zip".into(),
            "looking_glass_idd" => "looking-glass-idd.zip".into(),
            role => file_name(installer(inputs, role)?["path"].text()).to_owned(),
        };
        let asset = match *role {
            "winfsp" => "guest_tools.winfsp.asset",
            "pwsh" => "shell.pwsh.asset",
            _ => "",
        };
        if !asset.is_empty() && !glob_matches(&spec(asset)?, &name) {
            return fail(format!("build input {role}: {name} does not match {asset}"));
        }
        if *role == "virtio_guest_tools" && name.to_lowercase().ends_with(".exe") {
            return fail(
                "windows.xbox.guest_tools.virtio_win_guest_tools.file: the composite bundle .exe is never run \
                 (silent session-0 install exits 1603); name the virtio-win-gt MSI",
            );
        }
        names.push((*role, name));
    }
    Ok(names)
}

/// `MiOS\X` as the task folder `\MiOS\` and the task name `X`.
fn task_path(name: &str) -> Result<(String, &str)> {
    let mut parts: Vec<_> = name.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    let Some(leaf) = parts.pop() else {
        return fail(format!("task name {} is empty", repr(name)));
    };
    let folder: String = parts.iter().map(|part| format!("{part}\\")).collect();
    Ok((format!("\\{folder}"), leaf))
}

/// A UTF-8 text file with or without a BOM, its line ends as `\n`.
fn read_text(path: &Path) -> std::io::Result<String> {
    let text = fs::read_to_string(path)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// The directory ACL function of the display-driver installer: the stage needs it on machines without that device too.
fn shared_directory_acl(doc: &Value, root: &Path) -> Result<String> {
    const KEY: &str = "drivers.looking_glass_idd.installer";
    let source = req(&doc["spec"], KEY)?.to_string();
    let text = checked_tree_file(root, &source, KEY, false)
        .and_then(|path| Ok(read_text(&path)?))
        .map_err(|e| PayloadError(e.to_string()))?;
    let (begin, end) = ("# BEGIN Protect-MiOSDir", "# END Protect-MiOSDir");
    if text.matches(begin).count() == 1 && text.matches(end).count() == 1 {
        let body = text.split(begin).nth(1).and_then(|t| t.split(end).next());
        if let Some((_, body)) = body.and_then(|body| body.split_once('\n')) {
            return Ok(body.trim().to_owned());
        }
    }
    fail("canonical Protect-MiOSDir function markers are missing or duplicated")
}

/// A shipped component by name; `key` is the spec key that names it.
fn component<'a>(x: &'a Value, name: &Value, key: &str) -> Result<&'a Value> {
    let ship = list(x, "components.ship")?;
    for row in ship {
        text(row, "name", "windows.xbox.components.ship[]")?;
    }
    ship.iter()
        .rfind(|row| row["name"] == *name)
        .ok_or_else(|| PayloadError(format!("windows.xbox.{key}: not a components.ship entry")))
}

/// Where a shipped component is in the image.
fn target(x: &Value, comp: &Value) -> Result<String> {
    const WHAT: &str = "windows.xbox.components.ship[]";
    let file = match text(comp, "kind", WHAT)? {
        "native" => format!("{}.exe", text(comp, "name", WHAT)?),
        _ => file_name(text(comp, "source", WHAT)?).to_owned(),
    };
    Ok(format!("{}\\{file}", req(x, "components.dest_dir")?))
}

/// The binary path name CreateService gets for [windows.xbox.services.<name>], and the exe that must exist.
pub fn service_binpath(doc: &Value, name: &str, root: &Path) -> Result<(String, String)> {
    let x = &doc["spec"];
    let key = format!("services.{name}");
    let service = req(x, &key)?;
    let comp = component(x, &service["component"], &format!("{key}.component"))?;
    let exe = target(x, comp)?;
    let mut args = match &service["args"] {
        args if args.truthy() => args.to_string(),
        _ => String::new(),
    };
    if service["args_from"].truthy() {
        let bad = |why: &str| PayloadError(format!("windows.xbox.{key}.args_from: {why}"));
        let config = component(x, &service["args_from"], "")
            .ok()
            .filter(|config| config["kind"].text() == "config")
            .ok_or_else(|| bad("not a shipped config"))?;
        let source = config["source"].text();
        let text = read_text(&root.join(source))
            .map_err(|e| bad(&format!("{source} unreadable ({e})")))?;
        let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
        let Some(line) = lines.nth(1) else {
            return fail(format!("{source}: needs an exe line and an argument line"));
        };
        args = line.to_owned();
    }
    match service["host"].text() {
        "self" if args.is_empty() => Ok((format!("\"{exe}\""), exe)),
        "self" => Ok((format!("\"{exe}\" {args}"), exe)),
        "MiosServiceTool" => {
            let host = text(service, "host_name", &format!("windows.xbox.{key}"))?;
            let host = format!("{}\\{host}.exe", req(x, "components.dest_dir")?);
            Ok((format!("\"{host}\""), host))
        }
        _ => fail(format!(
            "windows.xbox.{key}.host: {} unsupported",
            service["host"].repr()
        )),
    }
}

/// The step that trusts the image's own release publisher. Only the pinned public certificate is ever embedded.
pub fn release_publisher_trust(root: &Path) -> Result<String> {
    let mut der = Vec::new();
    File::open(root.join(RELEASE_CERT))
        .and_then(|file| file.take(8192).read_to_end(&mut der))
        .map_err(|_| PayloadError("MiOS-Xbox release publisher certificate missing".into()))?;
    if sha256_bytes(&der) != RELEASE_CERT_SHA256 {
        return fail("MiOS-Xbox release publisher certificate digest mismatch");
    }
    let mut out = Script {
        doc: &Value::Null,
        vars: Vec::new(),
        out: String::new(),
    };
    out.set(
        "der",
        base64::engine::general_purpose::STANDARD.encode(&der),
    );
    out.set("sha256", RELEASE_CERT_SHA256.to_uppercase());
    out.set("thumbprint", RELEASE_CERT_THUMBPRINT);
    out.put(RELEASE_TRUST)?;
    Ok(out.out)
}

const RELEASE_TRUST: &str = r#"
$ReleasePublisherReady = $false
Invoke-MiOSStep 'release_publisher_trust' {
    $releaseDer = [Convert]::FromBase64String('«der»')
    $releaseHasher = [Security.Cryptography.SHA256]::Create()
    try { $releaseHash = [BitConverter]::ToString($releaseHasher.ComputeHash($releaseDer)).Replace('-', '') }
    finally { $releaseHasher.Dispose() }
    if ($releaseHash -ne '«sha256»') { throw 'MiOS-Xbox release certificate digest mismatch' }
    $publisher = [Security.Cryptography.X509Certificates.X509Certificate2]::new($releaseDer)
    try {
        if ($publisher.Thumbprint -ne '«thumbprint»' -or $publisher.HasPrivateKey -or
            $publisher.Subject -ne 'CN=MiOS-Xbox Release Signing' -or $publisher.Issuer -ne $publisher.Subject -or
            (Get-Date) -lt $publisher.NotBefore -or (Get-Date) -ge $publisher.NotAfter) { throw 'Unexpected MiOS-Xbox publisher certificate' }
        $eku = @($publisher.Extensions | Where-Object { $_.Oid.Value -eq '2.5.29.37' } | ForEach-Object { $_.EnhancedKeyUsages } | ForEach-Object { $_.Value })
        $ca = @($publisher.Extensions | Where-Object { $_.Oid.Value -eq '2.5.29.19' -and $_.CertificateAuthority })
        $usage = @($publisher.Extensions | Where-Object { $_.Oid.Value -eq '2.5.29.15' })
        if ($eku.Count -ne 1 -or $eku[0] -ne '1.3.6.1.5.5.7.3.3' -or $ca.Count -or
            $usage.Count -ne 1 -or [int]$usage[0].KeyUsages -ne 128) { throw 'Expected a code-signing-only leaf' }
        $releaseStore = [Security.Cryptography.X509Certificates.X509Store]::new('Root', 'LocalMachine')
        try {
            $releaseStore.Open([Security.Cryptography.X509Certificates.OpenFlags]::ReadWrite)
            if ($releaseStore.Certificates.Find('FindByThumbprint', $publisher.Thumbprint, $false).Count -eq 0) { $releaseStore.Add($publisher) }
            if ($releaseStore.Certificates.Find('FindByThumbprint', $publisher.Thumbprint, $false).Count -eq 0) { throw 'MiOS-Xbox publisher trust was not installed' }
            $script:ReleasePublisherReady = $true
        } finally { $releaseStore.Close() }
    } finally { $publisher.Dispose() }
}
if (-not $ReleasePublisherReady) { throw 'MiOS-Xbox release publisher setup failed' }

"#;

/// The PowerShell stage SetupComplete.cmd runs as SYSTEM, after setup and before the first sign-in. Every
/// privileged step is here, because the desktop account is a standard user.
pub fn render_setup_script(doc: &Value, inputs: &Value, root: &Path) -> Result<String> {
    let x = &doc["spec"];
    let names = installer_names(doc, inputs)?;
    let mut s = Script {
        doc,
        vars: Vec::new(),
        out: String::new(),
    };
    for (role, name) in names {
        let row = installer(inputs, role)?;
        s.set(&format!("file:{role}"), name);
        s.set(&format!("sha:{role}"), &row["sha256"]);
        if role != "looking_glass_host" {
            let required = matches!(role, "webview2" | "pwsh");
            s.set(&format!("signed:{role}"), signed("$f", row, required)?);
        }
    }
    let lg = &doc["resolved"]["vm.display_ref"];
    let (Some(exclusive), Some(mirror)) = (lg.get("idd_exclusive"), lg.get("mirror_displays"))
    else {
        return fail("windows.xbox.vm.display_ref: must resolve to [vm.looking_glass] (idd_exclusive, mirror_displays)");
    };
    let devices = guest_devices(x)?;
    let guest_tools = table(x, "guest_tools")?.keys();
    let gated = guest_tools.map(|tool| format!("guest_tools.{tool}"));
    for path in gated.chain(["drivers.looking_glass_idd".to_owned()]) {
        let device = req(x, &format!("{path}.required_device"))?;
        if !devices.iter().any(|row| row.0 == device.text()) {
            return fail(format!(
                "windows.xbox.{path}.required_device: {} is not a [windows.xbox.devices] table",
                device.repr()
            ));
        }
    }
    if !doc["ssh"]["authorized_keys"].truthy() {
        return fail("xbox-spec.json ssh: no operator public key (render it with render_spec.py)");
    }
    // A mistyped table would read as "not enabled" and drop its step without a word.
    for path in [
        "winrm",
        "portal_home",
        "users.admin",
        "users.builtin_administrator",
    ] {
        let value = doc.at(path).unwrap_or(&Value::Null);
        let needed = path == "users.builtin_administrator" || value.truthy();
        if needed && value.as_dict().is_none() {
            return fail(format!("{path}: not a table in xbox-spec.json"));
        }
    }
    let desk = top(doc, "users.desktop")?;
    let admin = Some(&doc["users"]["admin"]).filter(|admin| admin.truthy());
    s.set("dest", req(x, "components.dest_dir")?);
    s.set("state", req(x, "provision.state_dir")?);
    s.set("desk", top(doc, "users.desktop.name")?);
    s.set("acl", shared_directory_acl(doc, root)?);
    s.set("lib", PS_LIB.trim_matches('\n'));
    let want = |(name, pci): &(&str, &[Value])| format!("{} = @({})", psq(name), quoted(pci));
    s.set(
        "devices",
        devices.iter().map(want).collect::<Vec<_>>().join("; "),
    );
    s.put(
        r#"
# MiOS-Xbox SetupComplete stage (SYSTEM). Rendered by usr/libexec/mios/win/xbox/answer.py from xbox-spec.json.
# Every value below is the spec's; re-render instead of editing. Results: setup-state.json + provision-state.json;
# every log line also goes to the guest serial port the host logs ([vm.looking_glass].serial_log).
$MiOSStage = 'setupcomplete'
$MiOSLogFile = '«state»\setup.log'
$MiOSLogDir = '«spec.provision.log_dir»'
$MiOSSerialPort = '«spec.provision.serial_port»'
$MiOSSerialBaud = «#spec.provision.serial_baud»
«!lib»
«!acl»
$MiOS = '«dest»'
$Inst = '«dest»\installers'
$Fod = '«dest»\fod'
$Prov = '«dest»\windows\MiOS-Xbox.Provision.ps1'
$Drv = '«dest»\drivers'
$PsExe = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
$ConhostExe = Join-Path $env:SystemRoot 'System32\conhost.exe'
foreach ($d in @($MiOS, '«state»') | Select-Object -Unique) { Protect-MiOSDir $d $true $false }
New-Item -ItemType Directory -Force -Path '«state»', $MiOSLogDir | Out-Null
Write-MiOSLog ('SYSTEM stage start as {0}' -f (Get-MiOSAccount))

Invoke-MiOSStep 'environment_probe' {
    # SSOT [windows.xbox.devices]. HypervisorPresent is recorded as a FACT only: MiOS's own nested_virt_features
    # step makes it true on bare metal, so it never decides a step. A failed PCI probe runs every guest step.
    $hv = $null; try { $hv = [bool](Get-CimInstance Win32_ComputerSystem -ErrorAction Stop).HypervisorPresent } catch {}
    $pci = @(); $probeOk = $true
    try { $pci = @(Get-MiOSPciIds) } catch { $probeOk = $false; Write-MiOSLog "PCI probe failed ($($_.Exception.Message)): every guest step runs" }
    $want = [ordered]@{ «!devices» }
    foreach ($k in $want.Keys) {
        $hit = if ($probeOk) { Find-MiOSPciMatch $want[$k] $pci } else { $null }
        $MiOSDevices[$k] = [ordered]@{ present = ((-not $probeOk) -or [bool]$hit); pci = @($want[$k]); matched = $hit; probed = $probeOk }
    }
    $rec = [ordered]@{ schema = 'mios-xbox-environment/1'; at = [DateTime]::UtcNow.ToString('o'); hypervisor_present = $hv
                       probe_ok = $probeOk; pci_present = @($pci); devices = $MiOSDevices }
    [IO.File]::WriteAllText('«spec.devices.record»', ($rec | ConvertTo-Json -Depth 5), [Text.UTF8Encoding]::new($false))
    Write-MiOSLog ('devices: ' + (@($MiOSDevices.Keys | ForEach-Object { '{0}={1}' -f $_, $(if ($MiOSDevices[$_].present) { 'present' } else { 'absent' }) }) -join ', ') + "; HypervisorPresent=$hv (fact only)")
}
"#,
    )?;
    match req(x, "release_signing.trust_root")? {
        Value::Bool(true) => s.out += &release_publisher_trust(root)?,
        Value::Bool(false) => {}
        _ => return fail("windows.xbox.release_signing.trust_root: must be true or false"),
    }
    let infs = list(x, "drivers.virtio_win.inf")?.iter();
    let infs: Vec<_> = infs
        .map(|inf| inf.to_string().to_lowercase().into())
        .collect();
    s.set("infs", quoted(&infs));
    s.set("exclusive", u8::from(exclusive.truthy()));
    s.set("mirror", u8::from(mirror.truthy()));
    s.set("legacy", quoted(list(x, "provision.legacy_mirror_tasks")?));
    let idd = &inputs["installers"]["looking_glass_idd"];
    for key in ["url", "version", "signer"] {
        let Some(value) = idd.get(key) else {
            return fail(format!("build input looking_glass_idd: no {key}"));
        };
        s.set(key, value);
    }
    s.put(
        r#"
Invoke-MiOSGuestStep 'virtio_win_guest_tools' '«spec.guest_tools.virtio_win_guest_tools.required_device»' {
    $f = Join-Path $Inst '«file:virtio_guest_tools»'
    Assert-MiOSSha256 $f '«sha:virtio_guest_tools»'
«!signed:virtio_guest_tools»    Invoke-MiOSMsi $f 'virtio-win-gt'
}
Invoke-MiOSGuestStep 'qemu_ga' '«spec.guest_tools.qemu_ga.required_device»' {
    $f = Join-Path $Inst '«file:qemu_ga»'
    Assert-MiOSSha256 $f '«sha:qemu_ga»'
«!signed:qemu_ga»    Start-MiOSDtc
    try { Invoke-MiOSMsi $f 'qemu-ga' } catch { Add-MiOSRetry 'qemu-ga' $f '«sha:qemu_ga»' '«spec.guest_tools.qemu_ga.service»'; throw }
    Start-MiOSService '«spec.guest_tools.qemu_ga.service»'
}
Invoke-MiOSGuestStep 'spice_vdagent' '«spec.guest_tools.spice_vdagent.required_device»' {
    $f = Join-Path $Inst '«file:spice_vdagent»'
    Assert-MiOSSha256 $f '«sha:spice_vdagent»'
«!signed:spice_vdagent»    try { Invoke-MiOSMsi $f 'spice-vdagent' } catch { Add-MiOSRetry 'spice-vdagent' $f '«sha:spice_vdagent»' '«spec.guest_tools.spice_vdagent.service»'; throw }
    Start-MiOSService '«spec.guest_tools.spice_vdagent.service»'
}
Invoke-MiOSStep 'virtio_drivers' {
    # offline-injected into install.wim; proven AFTER every MSI step (an MSI rollback can uninstall driver
    # packages) and repaired from the verified tree the image carries (PnPUtil /add-driver /subdirs /install)
    $want = @(«!infs»)
    $have = @(Get-WindowsDriver -Online | ForEach-Object { [IO.Path]::GetFileNameWithoutExtension([string]$_.OriginalFileName).ToLowerInvariant() })
    $missing = @($want | Where-Object { $have -notcontains $_ })
    if ($missing.Count) {
        Write-MiOSLog "virtio driver packages missing ($($missing -join ', ')): re-adding from $Drv"
        $o = & (Join-Path $env:SystemRoot 'System32\pnputil.exe') /add-driver (Join-Path $Drv '*.inf') /subdirs /install
        Write-MiOSLog ('pnputil exit {0}: {1}' -f $LASTEXITCODE, ((@($o) | Select-Object -Last 3) -join ' '))
        $have = @(Get-WindowsDriver -Online | ForEach-Object { [IO.Path]::GetFileNameWithoutExtension([string]$_.OriginalFileName).ToLowerInvariant() })
        $missing = @($want | Where-Object { $have -notcontains $_ })
    }
    if ($missing.Count) { throw "virtio driver packages not in the driver store: $($missing -join ', ')" }
}
Invoke-MiOSGuestStep 'looking_glass_idd' '«spec.drivers.looking_glass_idd.required_device»' {
    $z = Join-Path $Inst '«file:looking_glass_idd»'
    & (Join-Path $MiOS 'mios-looking-glass-idd.ps1') -Url '«url»' -Sha256 '«sha:looking_glass_idd»' -Version '«version»' -Signer 'CN=«signer»' -Package $z -ExclusiveMonitor «!exclusive» -MirrorDisplays «!mirror» -MirrorTask '«spec.provision.mirror_task»' -LegacyMirrorTasks @(«!legacy»)
}
"#,
    )?;
    let host = req(x, "guest_tools.looking_glass_host")?;
    if host.get("install").is_none_or(Value::truthy) {
        let row = &inputs["installers"]["looking_glass_host"];
        s.set(
            "signed:looking_glass_host",
            signed("$exe.FullName", row, true)?,
        );
        s.put(
            r#"
Invoke-MiOSGuestStep 'looking_glass_host' '«spec.guest_tools.looking_glass_host.required_device»' {
    $z = Join-Path $Inst '«file:looking_glass_host»'
    Assert-MiOSSha256 $z '«sha:looking_glass_host»'
    $d = Join-Path $env:ProgramData 'MiOS\looking-glass\host'
    Expand-Archive -Force -LiteralPath $z -DestinationPath $d
    $exe = Get-ChildItem -Path $d -Recurse -Filter 'looking-glass-host-setup.exe' | Select-Object -First 1
    if (-not $exe) { throw 'looking-glass-host-setup.exe not in the host artifact' }
«!signed:looking_glass_host»    Invoke-MiOSInstaller $exe.FullName @('/S')
    Start-MiOSService '«spec.guest_tools.looking_glass_host.service»'
}
"#,
        )?;
    }
    let tools = shell_tools(doc)?;
    let pwsh = text(&tools["pwsh"], "exe", "shell.tools.pwsh")?.replace('/', "\\");
    s.set("pwsh", format!("C:\\{pwsh}"));
    s.set(
        "msi_properties",
        quoted(list(x, "shell.pwsh.msi_properties")?),
    );
    s.put(
        r#"
Invoke-MiOSGuestStep 'winfsp' '«spec.guest_tools.winfsp.required_device»' {
    $f = Join-Path $Inst '«file:winfsp»'
    Assert-MiOSSha256 $f '«sha:winfsp»'
    Invoke-MiOSMsi $f 'winfsp'
}
Invoke-MiOSGuestStep 'virtiofs' '«spec.guest_tools.virtiofs.required_device»' {
    $svc = Get-Service -Name '«spec.guest_tools.virtiofs.service»' -ErrorAction SilentlyContinue
    if (-not $svc) {
        $exe = Get-ChildItem -Path (Join-Path $env:ProgramFiles 'Virtio-Win') -Recurse -Filter 'virtiofs.exe' -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $exe) { throw 'virtiofs.exe not installed by the virtio-win-gt MSI' }
        New-Service -Name '«spec.guest_tools.virtiofs.service»' -BinaryPathName ('"{0}"' -f $exe.FullName) -StartupType Automatic -DependsOn 'WinFsp.Launcher' -DisplayName 'Virtio FS Service' | Out-Null
    }
    Set-Service -Name '«spec.guest_tools.virtiofs.service»' -StartupType Automatic
}
Invoke-MiOSStep 'webview2' {
    $f = Join-Path $Inst '«file:webview2»'
    Assert-MiOSSha256 $f '«sha:webview2»'
«!signed:webview2»    Invoke-MiOSInstaller $f @('/silent', '/install')
}
Invoke-MiOSStep 'shell_pwsh' {
    $f = Join-Path $Inst '«file:pwsh»'
    Assert-MiOSSha256 $f '«sha:pwsh»'
«!signed:pwsh»    Invoke-MiOSMsi $f 'pwsh' @(«!msi_properties»)
    if (-not (Test-Path -LiteralPath '«pwsh»')) { throw 'pwsh.exe is absent after the PowerShell 7 MSI' }
}
Invoke-MiOSStep 'gpu_step' {
    & '«spec.gpu.script_path»' -SpecPath '«spec.gpu.spec_path»' -Register
}
Invoke-MiOSStep 'groups' {
"#,
    )?;
    for (path, user) in [("desktop", Some(desk)), ("admin", admin)] {
        let groups = user.map_or(&Value::Null, |user| &user["groups"]);
        for group in optional(groups, &format!("windows.xbox.users.{path}.groups"))? {
            let wanted = group.text().to_lowercase();
            let Some((_, sid)) = GROUP_SIDS.iter().find(|row| row.0 == wanted) else {
                let group = group.repr();
                return fail(format!(
                    "windows.xbox.users.{path}.groups: no well-known SID for {group}"
                ));
            };
            s.set("sid", sid);
            s.set("member", top(doc, &format!("users.{path}.name"))?);
            s.put("    if (-not (Get-LocalGroupMember -SID '«sid»' -Member '«member»' -ErrorAction SilentlyContinue)) { Add-LocalGroupMember -SID '«sid»' -Member '«member»' }\n")?;
        }
    }
    s.put(
        r#"
}
Invoke-MiOSStep 'utc_clock' {
    Set-ItemProperty -Path 'HKLM:\SYSTEM\CurrentControlSet\Control\TimeZoneInformation' -Name 'RealTimeIsUniversal' -Type DWord -Value 1
}
Invoke-MiOSStep 'network_private' {
    $deadline = [DateTime]::UtcNow.AddSeconds(«#spec.provision.network_wait_s»)
    do { $np = @(Get-NetConnectionProfile -ErrorAction SilentlyContinue); if ($np.Count) { break }; Start-Sleep -Seconds 5 } while ([DateTime]::UtcNow -lt $deadline)
    if (-not $np.Count) { throw 'no network profile identified within «#spec.provision.network_wait_s» s' }
    foreach ($c in $np) { if ([string]$c.NetworkCategory -eq 'Public') { Set-NetConnectionProfile -InterfaceIndex $c.InterfaceIndex -NetworkCategory '«spec.provision.network_category»' } }
    $pub = @(Get-NetConnectionProfile | Where-Object { [string]$_.NetworkCategory -eq 'Public' })
    if ($pub.Count) { throw "network profile still Public: $(@($pub | ForEach-Object { $_.InterfaceAlias }) -join ', ')" }
}
"#,
    )?;
    if doc["winrm"]["enable"].truthy() {
        s.put(
            r#"
Invoke-MiOSStep 'winrm' {
    try { Enable-PSRemoting -SkipNetworkProfileCheck -Force | Out-Null }
    catch {
        # e.g. a profile still Public after network_private, or WinRM quickconfig refusing in this context: configure
        # the service + HTTP listener directly; the MiOS rule below is the firewall exception (any profile, scoped)
        Write-MiOSLog "Enable-PSRemoting failed ($($_.Exception.Message)): configuring the WinRM service and listener directly"
        Set-Service -Name 'WinRM' -StartupType Automatic
        if ((Get-Service -Name 'WinRM').Status -ne 'Running') { Start-Service -Name 'WinRM' }
        if (-not (Get-ChildItem WSMan:\localhost\Listener | Where-Object { $_.Keys -contains 'Transport=HTTP' })) {
            New-Item -Path WSMan:\localhost\Listener -Transport HTTP -Address * -Force | Out-Null
        }
    }
    Set-Item -Path WSMan:\localhost\Service\Auth\Basic -Value $false
    Set-Item -Path WSMan:\localhost\Service\AllowUnencrypted -Value $false
    $l = Get-ChildItem WSMan:\localhost\Listener | Where-Object { $_.Keys -contains 'Transport=HTTP' } | Select-Object -First 1
    if (-not $l) { throw 'no WinRM HTTP listener' }
    if ((Get-Item (Join-Path $l.PSPath 'Port')).Value -ne '«#winrm.port»') { Set-Item -Path (Join-Path $l.PSPath 'Port') -Value «#winrm.port» -Force }
    Get-NetFirewallRule -Name 'WINRM-HTTP-In-TCP*' -ErrorAction SilentlyContinue | Disable-NetFirewallRule
    Remove-NetFirewallRule -Name 'MiOS-WinRM-HTTP' -ErrorAction SilentlyContinue
    New-NetFirewallRule -Name 'MiOS-WinRM-HTTP' -DisplayName 'MiOS WinRM (host probe)' -Direction Inbound -Protocol TCP -LocalPort «#winrm.port» -RemoteAddress '«winrm.remote_address»' -Profile Any -Action Allow | Out-Null
    Start-MiOSService 'WinRM'
    Wait-MiOSListen «#winrm.port» 'WinRM'
}
"#,
        )?;
    }
    // The image build installs these offline. Here each is proven, or installed from the package staged in the
    // image: never from Windows Update.
    let fods = req(x, "features.capability_fod")?;
    let capabilities = &x["features"]["capabilities_add"];
    for cap in optional(capabilities, "windows.xbox.features.capabilities_add")? {
        let row = &fods[cap.text()];
        let what = format!("windows.xbox.features.capability_fod.{cap}");
        s.set("cap", cap);
        s.set(
            "proof",
            text(row, "proof", &what)?.trim_start_matches(['\\', '/']),
        );
        s.put(
            r#"
Invoke-MiOSStep 'capability:«!cap»' {
    $c = Get-WindowsCapability -Online -Name '«cap»*' | Select-Object -First 1
    if (-not $c) { throw 'capability «!cap» is not offered by this build' }
    if ($c.State -ne 'Installed') {
        Write-MiOSLog 'capability «!cap» was not baked offline: installing it from the staged FOD (LimitAccess)'
        Add-WindowsCapability -Online -Name (Get-WindowsCapability -Online -Name '«cap»*' | Select-Object -First 1).Name -Source $Fod -LimitAccess | Out-Null
    }
    $proof = Join-Path $env:SystemDrive '«proof»'
    if (-not (Test-Path -LiteralPath $proof)) { throw "capability «!cap»: $proof is absent" }
}
"#,
        )?;
    }
    let wallpaper = req(x, "wallpaper.setup_component")?;
    let script = component(x, wallpaper, "wallpaper.setup_component")?;
    let source = text(script, "source", "windows.xbox.components.ship[]")?;
    s.set("wallpaper", file_name(source));
    let page = text(&doc["resolved"], "wallpaper.target_ref", "resolved")?;
    s.set("page", page.replace('/', "\\"));
    s.put(
        r#"
Invoke-MiOSStep 'ssh_setup' {
    # the inbox (FOD) sshd configured from the SSOT inputs the image carries: no download, no GitHub
    & (Join-Path $MiOS 'mios-ssh-setup.ps1') -SettingsPath '«ssh.settings_path»' -AuthorizedKeysPath '«ssh.authorized_keys_path»' -InboxOpenSsh
}
Invoke-MiOSStep 'sshd_service' {
    Start-MiOSService 'sshd'
}
Invoke-MiOSStep 'rdp' {
    $ts = 'HKLM:\SYSTEM\CurrentControlSet\Control\Terminal Server'
    if ([int](Get-ItemProperty -Path $ts).fDenyTSConnections -ne 0) { throw 'fDenyTSConnections is not 0: Remote Desktop is off' }
    $rdpPort = [int](Get-ItemProperty -Path ($ts + '\WinStations\RDP-Tcp')).PortNumber
    $rules = @(Get-NetFirewallRule -Name 'RemoteDesktop-UserMode-In-TCP', 'RemoteDesktop-UserMode-In-UDP' -ErrorAction SilentlyContinue)
    if (-not @($rules | Where-Object { $_.Name -eq 'RemoteDesktop-UserMode-In-TCP' }).Count) { throw 'inbox firewall rule RemoteDesktop-UserMode-In-TCP is absent' }
    foreach ($r in $rules) { Set-NetFirewallRule -Name $r.Name -Enabled True -Profile Any -RemoteAddress @('LocalSubnet', '100.64.0.0/10') }
    if ((Get-Service -Name 'TermService').Status -ne 'Running') { Start-Service -Name 'TermService' }
    Wait-MiOSListen $rdpPort 'Remote Desktop'
}
Invoke-MiOSStep 'wallpaper_setup' {
    if (-not (Test-Path -LiteralPath '«page»')) { throw '«page» is not in the image' }
    & (Join-Path $MiOS '«wallpaper»')
}
"#,
    )?;
    for (name, service) in table(x, "services")?.items() {
        let (command, exe) = service_binpath(doc, name, root)?;
        let shown = service.get("display").filter(|shown| shown.truthy());
        s.set("name", name);
        s.set("exe", exe);
        s.set("command", command);
        s.set(
            "shown",
            shown.map_or_else(|| name.clone(), Value::to_string),
        );
        s.put(
            r#"
Invoke-MiOSStep 'service:«name»' {
    if (-not (Test-Path -LiteralPath '«exe»')) { throw '«exe» is not in the image' }
    if (-not (Get-Service -Name '«name»' -ErrorAction SilentlyContinue)) {
        New-Service -Name '«name»' -BinaryPathName '«command»' -DisplayName '«shown»' -StartupType Automatic | Out-Null
    }
    Start-MiOSService '«name»'
}
"#,
        )?;
    }
    for (name, task) in table(x, "tasks")?.items() {
        let key = format!("tasks.{name}");
        let what = format!("windows.xbox.{key}");
        let comp = component(x, &task["component"], &format!("{key}.component"))?;
        let exe = target(x, comp)?;
        let as_system = text(task, "run_as", &what)? == "system";
        let as_desktop = task["run_as"].text() == "desktop";
        let at_startup = text(task, "trigger", &what)? == "startup";
        let port = if task["port_ref"].truthy() {
            match doc["resolved"][format!("{key}.port_ref").as_str()].as_int() {
                Some(port @ 1..=65535) => Some(port),
                _ => return fail(format!("{what}.port_ref: must resolve to a TCP port")),
            }
        } else {
            None
        };
        let is_script = exe.to_lowercase().ends_with(".ps1");
        s.set("name", name);
        s.set("exe", exe);
        s.set("port", port.unwrap_or_default());
        s.set(
            "flag",
            port.map_or(String::new(), |port| format!(" -Port {port}")),
        );
        s.put(
            r#"
Invoke-MiOSStep 'task:«name»' {
    if (-not (Test-Path -LiteralPath '«exe»')) { throw '«exe» is not in the image' }
"#,
        )?;
        s.put(match (is_script, port) {
            // A headless console host, or the hidden PowerShell still opens a terminal window over the desktop.
            (true, _) if as_desktop => r#"    $a = New-ScheduledTaskAction -Execute $ConhostExe -Argument ('--headless "{0}" -NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "{1}"«!flag»' -f $PsExe, '«exe»')
"#,
            (true, _) => r#"    $a = New-ScheduledTaskAction -Execute $PsExe -Argument ('-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "{0}"«!flag»' -f '«exe»')
"#,
            (false, None) => "    $a = New-ScheduledTaskAction -Execute '«exe»'\n",
            (false, Some(_)) => "    $a = New-ScheduledTaskAction -Execute '«exe»' -Argument '-Port «!port»'\n",
        })?;
        s.put(if at_startup {
            "    $t = New-ScheduledTaskTrigger -AtStartup\n"
        } else {
            "    $t = New-ScheduledTaskTrigger -AtLogOn -User '«desk»'\n"
        })?;
        s.put(if as_system {
            "    $p = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest\n"
        } else {
            "    $p = New-ScheduledTaskPrincipal -UserId '«desk»' -LogonType Interactive -RunLevel Limited\n"
        })?;
        s.put(
            r#"
    $s = New-ScheduledTaskSettingsSet -StartWhenAvailable -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)
    Register-ScheduledTask -TaskPath '\MiOS\' -TaskName '«name»' -Action $a -Trigger $t -Principal $p -Settings $s -Force | Out-Null
"#,
        )?;
        if let (Some(port), true) = (port, as_desktop) {
            // The loopback listener needs a URL reservation for a standard user.
            s.set("url", format!("http://127.0.0.1:{port}/"));
            s.put(
                r#"
    try { & netsh.exe http delete urlacl url=«!url» | Out-Null } catch {}
    $o = & netsh.exe http add urlacl url=«!url» user='«desk»'
    if ($LASTEXITCODE) { throw ('netsh http add urlacl «!url» exited ' + $LASTEXITCODE + ': ' + ($o -join ' ')) }
"#,
            )?;
        }
        if as_system && at_startup {
            s.put("    Start-ScheduledTask -TaskPath '\\MiOS\\' -TaskName '«name»'\n")?;
        }
        s.out += "}\n";
    }
    let nested = &x["features"]["enable_if_nested_virt"];
    let nested = optional(nested, "windows.xbox.features.enable_if_nested_virt")?;
    if !nested.is_empty() {
        s.put(
            r#"
Invoke-MiOSStep 'nested_virt_features' {
    $cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
    if ($cpu -and [bool]$cpu.VirtualizationFirmwareEnabled) {
"#,
        )?;
        for feature in nested {
            s.set("feature", feature);
            s.put("        Enable-WindowsOptionalFeature -Online -FeatureName '«feature»' -All -NoRestart | Out-Null\n")?;
        }
        s.put(
            r#"
    } else { Write-MiOSLog 'no nested virtualization exposed: conditional features stay off' }
}
"#,
        )?;
    }
    s.put(
        r#"
Invoke-MiOSStep 'power' {
    powercfg.exe /setactive «!spec.settings.power.scheme»
    powercfg.exe /change monitor-timeout-ac «#spec.settings.power.monitor_timeout_ac_min»
    powercfg.exe /change standby-timeout-ac «#spec.settings.power.standby_timeout_ac_min»
"#,
    )?;
    if !req(x, "settings.power.hibernate")?.truthy() {
        s.put("    powercfg.exe /hibernate off\n")?;
    }
    s.set_task("retry_task")?;
    // The retry also runs once a few minutes on: this stage is still inside Windows Setup, and the tools must not
    // wait for a reboot.
    s.put(
        r#"
}
Invoke-MiOSStep 'guest_tools_retry' {
    $q = '«state»\retry.json'
    if (-not $script:MiOSRetry.Count) { Remove-Item -LiteralPath $q -ErrorAction SilentlyContinue; return }
    [IO.File]::WriteAllText($q, (ConvertTo-Json -InputObject @($script:MiOSRetry) -Depth 3), [Text.UTF8Encoding]::new($false))
    $a = New-ScheduledTaskAction -Execute $PsExe -Argument ('-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "{0}" -Stage Retry' -f $Prov)
    $t = New-ScheduledTaskTrigger -AtStartup; $t.Delay = 'PT1M'
    $t2 = New-ScheduledTaskTrigger -Once -At ([DateTime]::Now.AddMinutes(3))
    $p = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
    $s = New-ScheduledTaskSettingsSet -StartWhenAvailable -ExecutionTimeLimit (New-TimeSpan -Minutes 30)
    Register-ScheduledTask -TaskPath '«folder»' -TaskName '«task»' -Action $a -Trigger @($t, $t2) -Principal $p -Settings $s -Force | Out-Null
    Write-MiOSLog "guest tools queued for the startup retry: $(@($script:MiOSRetry | ForEach-Object { $_.name }) -join ', ')"
}
"#,
    )?;
    let portal = &doc["portal_home"];
    let portal_on = portal["enable"].truthy();
    if portal_on {
        let script = text(portal, "register_script", "portal_home")?;
        s.set("register", file_name(script));
        s.put(
            r#"
Invoke-MiOSStep 'portal_home_layout' {
    $o = & '«dest»\windows\«register»' -ConfigPath '«portal_home.config_path»' -LayoutOnly 2>&1
    $o | ForEach-Object { Write-MiOSLog ([string]$_) }
    if ($LASTEXITCODE) { throw ('Register-MiOSPortalHome -LayoutOnly exited ' + $LASTEXITCODE) }
}
"#,
        )?;
    }
    if portal_on || req(x, "store_hydrate.packages")?.truthy() {
        if req(x, "store_hydrate.stage")?.text() != "first_logon" {
            return fail("windows.xbox.store_hydrate.stage: only first_logon is implemented");
        }
        s.set_task("hydrate_task")?;
        s.put(
            r#"
Invoke-MiOSStep 'store_hydrate_task' {
    # Store installs and the portal home registration are per user: the task runs AS the desktop user at its
    # logon; SYSTEM only registers it
    $a = New-ScheduledTaskAction -Execute $ConhostExe -Argument ('--headless "{0}" -NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "{1}" -Stage Hydrate' -f $PsExe, $Prov)
    $t = New-ScheduledTaskTrigger -AtLogOn -User '«desk»'
    $p = New-ScheduledTaskPrincipal -UserId '«desk»' -LogonType Interactive -RunLevel Limited
    $s = New-ScheduledTaskSettingsSet -StartWhenAvailable -ExecutionTimeLimit (New-TimeSpan -Hours 2)
    Register-ScheduledTask -TaskPath '«folder»' -TaskName '«task»' -Action $a -Trigger $t -Principal $p -Settings $s -Force | Out-Null
}
"#,
        )?;
    }
    s.set_task("verify_task")?;
    s.put(
        r#"
Invoke-MiOSStep 'verify_task' {
    $a = New-ScheduledTaskAction -Execute $PsExe -Argument ('-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "{0}" -Stage Verify' -f $Prov)
    $t1 = New-ScheduledTaskTrigger -AtStartup; $t1.Delay = 'PT2M'
    $t2 = New-ScheduledTaskTrigger -AtLogOn -User '«desk»'; $t2.Delay = 'PT5M'
    $p = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
    $s = New-ScheduledTaskSettingsSet -StartWhenAvailable -ExecutionTimeLimit (New-TimeSpan -Minutes 30)
    Register-ScheduledTask -TaskPath '«folder»' -TaskName '«task»' -Action $a -Trigger @($t1, $t2) -Principal $p -Settings $s -Force | Out-Null
}
"#,
    )?;
    // Windows moves the answer file's AutoLogon to Winlogon only at the first desktop sign-in, after this stage. The
    // Verify task deletes the count then, so this step requires that task unless the move already happened.
    if desk["autologon"].truthy() && desk["autologon_persistent"].truthy() {
        s.put(
            r#"
Invoke-MiOSStep 'autologon_persistent' {
    $wl = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
    $v = Get-ItemProperty -Path $wl
    if ([string]$v.AutoAdminLogon -ne '1') { throw 'Winlogon AutoAdminLogon is not 1 (no AutoLogon is configured)' }
    if ([string]$v.DefaultUserName -eq '«desk»') {
        Remove-ItemProperty -Path $wl -Name 'AutoLogonCount' -ErrorAction SilentlyContinue
        if (@((Get-ItemProperty -Path $wl).PSObject.Properties.Name) -contains 'AutoLogonCount') { throw 'Winlogon AutoLogonCount is still set' }
    } else {
        if (-not (Get-ScheduledTask -TaskPath '«folder»' -TaskName '«task»' -ErrorAction SilentlyContinue)) { throw 'the SYSTEM Verify task that makes AutoLogon persistent after the first sign-in is not registered' }
        Write-MiOSLog ("Winlogon still holds the OOBE autologon ({0}): Windows transfers the AutoLogon of «!desk» at the first sign-in; the SYSTEM Verify task «!task» then deletes AutoLogonCount" -f $v.DefaultUserName)
    }
}
"#,
        )?;
    }
    // Windows keeps its copy of the answer file, and that holds the account passwords.
    s.put(
        r#"
Invoke-MiOSStep 'answer_file_cache' {
    $left = @()
    foreach ($rel in @('Panther\unattend.xml', 'Panther\unattend-original.xml', 'Panther\autounattend.xml', 'System32\Sysprep\unattend.xml')) {
        $p = Join-Path $env:SystemRoot $rel
        if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Force; if (Test-Path -LiteralPath $p) { $left += $p } else { Write-MiOSLog "removed the cached answer file $p" } }
    }
    if ($left.Count) { throw "cached answer file(s) still present: $($left -join ', ')" }
}
"#,
    )?;
    match &doc["users"]["builtin_administrator"]["disable_at"] {
        at if !at.truthy() => {}
        at if at.text() == "finalize" => {
            let path = if admin.is_some() { "admin" } else { "desktop" };
            s.set("admin", top(doc, &format!("users.{path}.name"))?);
            s.put(
                r#"
Invoke-MiOSStep 'finalize_rid500' {
    # last privileged change of the SYSTEM stage: the elevation admin is proven first
    $me = Get-LocalUser -Name '«admin»'
    if (-not $me.Enabled) { throw 'the elevation admin is disabled; RID 500 stays enabled' }
    if (-not (Get-LocalGroupMember -SID 'S-1-5-32-544' -Member '«admin»' -ErrorAction SilentlyContinue)) { throw 'the elevation admin is not in Administrators; RID 500 stays enabled' }
    Get-LocalUser | Where-Object { $_.SID.Value -like '*-500' } | Disable-LocalUser
    if (@(Get-LocalUser | Where-Object { $_.SID.Value -like '*-500' -and $_.Enabled }).Count) { throw 'RID 500 is still enabled' }
}
"#,
            )?;
        }
        _ => {
            return fail(
                "windows.xbox.users.builtin_administrator.disable_at: only finalize is implemented",
            )
        }
    }
    s.put(
        r#"
Save-MiOSState '«state»\setup-state.json'
try { & $Prov -Stage Verify | ForEach-Object { Write-MiOSLog $_ } } catch { Write-MiOSLog "Verify FAILED: $($_.Exception.Message)" }
Write-MiOSLog 'SYSTEM stage done'
"#,
    )?;
    Ok(s.out)
}

/// SetupComplete.cmd: Windows runs it as SYSTEM after setup. Its two echo lines go straight to the serial port, so
/// the host sees a start and an end even when PowerShell does not run.
pub fn render_setupcomplete_cmd(doc: &Value) -> Result<String> {
    let port = req(&doc["spec"], "provision.serial_port")?;
    Ok([
        "@echo off",
        "rem MiOS-Xbox SetupComplete (rendered by usr/libexec/mios/win/xbox/answer.py; runs as SYSTEM before first logon)",
        &format!("echo [SetupComplete] Starting provisioning > {port} 2>nul"),
        r#"if not exist "%ProgramData%\MiOS" mkdir "%ProgramData%\MiOS""#,
        &format!(r#""{PS_EXE}" -NoProfile -ExecutionPolicy Bypass -File "%SystemRoot%\Setup\Scripts\{SETUP_SCRIPT}" >> "%ProgramData%\MiOS\setupcomplete.log" 2>&1"#),
        &format!("echo [SetupComplete] Provisioning complete (exit %ERRORLEVEL%) > {port} 2>nul"),
        "exit /b 0",
        "",
    ]
    .join("\r\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        dict,
        xbox::testing::{self, have, live, setup_stage, Case},
    };
    use mios_runtime::support;

    const DOC: &str = r#"{
      "spec": {
        "components": {"dest_dir": "C:\\It's\\MiOS", "ship": [
          {"name": "tool", "kind": "native", "source": "build:tool"},
          {"name": "page", "kind": "script", "source": "win/Set-Page.ps1"},
          {"name": "cfg", "kind": "config", "source": "win/tool.cfg"}]},
        "provision": {"log_dir": "C:\\L", "serial_port": "COM1", "serial_baud": 115200, "state_dir": "C:\\S",
          "network_wait_s": 120, "network_category": "Private", "mirror_task": "MiOS\\Mirror", "legacy_mirror_tasks": ["Old"],
          "retry_task": "MiOS\\Retry", "hydrate_task": "MiOS/Hydrate", "verify_task": "Verify"},
        "devices": {"record": "C:\\S\\env.json", "virtio": {"pci": ["1AF4:*"]}, "shm": {"pci": ["1AF4:1110", "1AF4:1111"]}},
        "release_signing": {"trust_root": true},
        "guest_tools": {
          "virtio_win_guest_tools": {"required_device": "virtio", "file": "gt.msi"},
          "qemu_ga": {"required_device": "virtio", "package": "ga.msi", "service": "GA"},
          "spice_vdagent": {"required_device": "virtio", "package": "vd.msi", "service": "VD"},
          "looking_glass_host": {"required_device": "shm", "service": "LG", "install": true},
          "winfsp": {"required_device": "virtio", "asset": "WINFSP*"},
          "virtiofs": {"required_device": "virtio", "service": "Fs"}},
        "drivers": {"virtio_win": {"inf": ["VioStor", "netkvm"]}, "looking_glass_idd": {"required_device": "shm", "installer": "win/idd.ps1"}},
        "shell": {"pwsh": {"asset": "p?sh", "msi_properties": ["A=1", "B=0"]}},
        "gpu": {"script_path": "C:\\g.ps1", "spec_path": "C:\\g.json"},
        "features": {"capabilities_add": ["Ssh"], "capability_fod": {"Ssh": {"proof": "\\W\\sshd.exe"}}, "enable_if_nested_virt": ["Vmp"]},
        "wallpaper": {"setup_component": "page"},
        "services": {"d": {"component": "tool", "host": "self", "args_from": "cfg", "display": "D's"},
          "h": {"component": "tool", "host": "MiosServiceTool", "host_name": "Host"}},
        "tasks": {
          "a": {"component": "page", "run_as": "desktop", "trigger": "logon", "port_ref": "ports.a"},
          "b": {"component": "page", "run_as": "system", "trigger": "startup"},
          "c": {"component": "tool", "run_as": "desktop", "trigger": "startup", "port_ref": "ports.c"},
          "e": {"component": "tool", "run_as": "system", "trigger": "logon"}},
        "settings": {"power": {"scheme": "SCHEME", "monitor_timeout_ac_min": 0, "standby_timeout_ac_min": 5, "hibernate": false}},
        "store_hydrate": {"packages": [], "stage": "first_logon"}},
      "resolved": {"vm.display_ref": {"idd_exclusive": true, "mirror_displays": false}, "wallpaper.target_ref": "C:/W/page.html",
        "tasks.a.port_ref": 81, "tasks.c.port_ref": 82},
      "ssh": {"authorized_keys": ["k"], "settings_path": "C:\\ssh.json", "authorized_keys_path": "C:\\keys"},
      "winrm": {"enable": true, "port": 5985, "remote_address": "LocalSubnet"},
      "shell": {"tools": {"pwsh": {"exe": "PF/pwsh.exe"}}, "files": []},
      "portal_home": {"enable": true, "register_script": "win/Reg.ps1", "config_path": "C:\\p.json"},
      "users": {
        "desktop": {"name": "O'Neil", "groups": ["Users"], "autologon": true, "autologon_persistent": true},
        "admin": {"name": "adm", "groups": ["Administrators", "Remote Desktop Users"]},
        "builtin_administrator": {"disable_at": "finalize"}}
    }"#;

    /// A spec, a tree with the files the stage takes text from, and the verified installers.
    fn fixture() -> (Value, Value, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let checkout = testing::repo();
        let cert = root.join(RELEASE_CERT);
        fs::create_dir_all(cert.parent().unwrap()).unwrap();
        fs::create_dir(root.join("win")).unwrap();
        fs::copy(checkout.join(RELEASE_CERT), cert).unwrap();
        let acl = "\u{feff}# BEGIN Protect-MiOSDir (shared)\r\nfunction Protect-MiOSDir { 1 }\r\n\r\n# END Protect-MiOSDir\r\n";
        fs::write(root.join("win/idd.ps1"), acl).unwrap();
        fs::write(root.join("win/tool.cfg"), "C:\\x.exe\n\n run --flag \n").unwrap();
        let installers = INSTALLER_ROLES.iter().map(|role| {
            let path = root.join(role);
            fs::write(&path, role).unwrap();
            let row = dict! {
                "path" => path.display().to_string(),
                "sha256" => sha256_bytes(role.as_bytes()).to_uppercase(),
                "signer" => if *role == "qemu_ga" { "" } else { "S" },
                "version" => "1",
                "url" => "u",
            };
            (*role, row)
        });
        let inputs = dict! {"installers" => installers.collect::<Value>()};
        (Value::parse_json(DOC).unwrap(), inputs, dir)
    }

    fn set(doc: &mut Value, path: &str, value: impl Into<Value>) {
        let (above, last) = path.rsplit_once('/').unwrap_or(("", path));
        let mut node = doc;
        for key in above.split('/').filter(|key| !key.is_empty()) {
            node = node.as_dict_mut().unwrap().get_mut(key).unwrap();
        }
        node.as_dict_mut().unwrap().insert(last, value);
    }

    /// The body of a step of the script.
    fn step<'a>(script: &'a str, name: &str) -> &'a str {
        let (_, body) = script.split_once(&format!("Step '{name}'")).unwrap();
        body.split_once("\n}").unwrap().0
    }

    #[test]
    fn the_script_is_byte_identical() {
        let (mut doc, inputs, root) = fixture();
        let hash = |doc: &Value| {
            let text = render_setup_script(doc, &inputs, root.path()).unwrap();
            (sha256_bytes(text.as_bytes()), text)
        };
        let (full, text) = hash(&doc);
        assert_eq!(
            full, "1184eb6bd0240666aa53f7024527614336d5fa33a3a112c23d3846e1cf9ec3d7",
            "{text}"
        );
        // With a terminal as the default console, a hidden PowerShell still opens a window over the desktop; only
        // the desktop user's tasks need the headless host.
        let headless = "New-ScheduledTaskAction -Execute $ConhostExe -Argument ('--headless";
        for (name, desktop) in [
            ("task:a", true),
            ("store_hydrate_task", true),
            ("task:b", false),
        ] {
            assert_eq!(step(&text, name).contains(headless), desktop, "{name}");
        }
        assert!(step(&text, "store_hydrate_task").contains("-Stage Hydrate' -f $PsExe, $Prov)"));
        set(&mut doc, "spec/release_signing/trust_root", false);
        set(
            &mut doc,
            "spec/guest_tools/looking_glass_host/install",
            false,
        );
        set(&mut doc, "users/admin", Value::Null);
        set(&mut doc, "users/desktop/autologon", false);
        set(
            &mut doc,
            "users/builtin_administrator/disable_at",
            Value::Null,
        );
        set(&mut doc, "winrm/enable", false);
        set(&mut doc, "portal_home/enable", false);
        // Without the trust step the certificate is not even read.
        fs::remove_file(root.path().join(RELEASE_CERT)).unwrap();
        let (small, text) = hash(&doc);
        assert_eq!(
            small, "361324a084cb7d1b72569275e4a3fe77347d99c0f945288c743fd41c828418bd",
            "{text}"
        );
    }

    #[test]
    fn a_bad_spec_is_refused_by_name() {
        for (path, value, why) in [
            ("spec/release_signing/trust_root", Value::from("false"), "windows.xbox.release_signing.trust_root: must be true or false"),
            ("spec/release_signing/trust_root", 0.into(), "windows.xbox.release_signing.trust_root: must be true or false"),
            ("spec/release_signing/trust_root", Value::Null, "windows.xbox.release_signing.trust_root: must be true or false"),
            ("spec/devices/shm/pci", Value::Null, "windows.xbox.devices.shm.pci: empty"),
            ("spec/guest_tools/qemu_ga/required_device", "gone".into(), "windows.xbox.guest_tools.qemu_ga.required_device: 'gone' is not a [windows.xbox.devices] table"),
            ("spec/guest_tools/winfsp/asset", "x*".into(), "build input winfsp: winfsp does not match guest_tools.winfsp.asset"),
            ("spec/guest_tools/virtio_win_guest_tools/file", "all.EXE".into(), "windows.xbox.guest_tools.virtio_win_guest_tools.file: the composite bundle .exe is never run (silent session-0 install exits 1603); name the virtio-win-gt MSI"),
            ("spec/shell/pwsh/asset", "x*".into(), "build input pwsh: pwsh does not match shell.pwsh.asset"),
            ("spec/services/d/args_from", "tool".into(), "windows.xbox.services.d.args_from: not a shipped config"),
            ("spec/provision/serial_baud", "fast".into(), "spec.provision.serial_baud: not an integer in xbox-spec.json"),
            ("spec/provision/verify_task", "\\".into(), "task name '\\\\' is empty"),
            ("spec/store_hydrate/stage", "oobe".into(), "windows.xbox.store_hydrate.stage: only first_logon is implemented"),
            ("resolved/tasks.a.port_ref", true.into(), "windows.xbox.tasks.a.port_ref: must resolve to a TCP port"),
            ("users/desktop/groups", vec!["Guests"].into(), "windows.xbox.users.desktop.groups: no well-known SID for 'Guests'"),
            ("spec/drivers/virtio_win/inf", Value::Null, "windows.xbox.drivers.virtio_win.inf: not a list in xbox-spec.json"),
            ("users/builtin_administrator", Value::Null, "users.builtin_administrator: not a table in xbox-spec.json"),
            ("winrm", true.into(), "winrm: not a table in xbox-spec.json"),
            ("users/admin/groups", "Administrators".into(), "windows.xbox.users.admin.groups: not a list in xbox-spec.json"),
            ("spec/services", "".into(), "windows.xbox.services: not a table in xbox-spec.json"),
            ("ssh", Value::Null, "xbox-spec.json ssh: no operator public key (render it with render_spec.py)"),
            ("ssh/authorized_keys", Value::Null, "xbox-spec.json ssh: no operator public key (render it with render_spec.py)"),
        ] {
            let (mut doc, inputs, root) = fixture();
            set(&mut doc, path, value);
            assert_eq!(render_setup_script(&doc, &inputs, root.path()).unwrap_err().0, why);
        }
    }

    #[test]
    fn changed_inputs_are_refused() {
        let (doc, mut inputs, root) = fixture();
        let render = |inputs: &Value| {
            render_setup_script(&doc, inputs, root.path())
                .unwrap_err()
                .0
        };
        let cert = root.path().join(RELEASE_CERT);
        fs::write(&cert, [fs::read(&cert).unwrap(), vec![0]].concat()).unwrap();
        assert_eq!(
            render(&inputs),
            "MiOS-Xbox release publisher certificate digest mismatch"
        );
        fs::remove_file(&cert).unwrap();
        assert_eq!(
            render(&inputs),
            "MiOS-Xbox release publisher certificate missing"
        );
        let begin = "# BEGIN Protect-MiOSDir\n";
        for text in [
            "function Protect-MiOSDir {}",
            &format!("{begin}{begin}# END Protect-MiOSDir"),
        ] {
            fs::write(root.path().join("win/idd.ps1"), text).unwrap();
            assert_eq!(
                render(&inputs),
                "canonical Protect-MiOSDir function markers are missing or duplicated"
            );
        }
        let config = root.path().join("win/tool.cfg");
        fs::write(&config, "C:\\x.exe\n").unwrap();
        assert_eq!(
            service_binpath(&doc, "d", root.path()).unwrap_err().0,
            "win/tool.cfg: needs an exe line and an argument line"
        );
        set(&mut inputs, "installers/pwsh/signer", "");
        assert!(render(&inputs).ends_with("no Authenticode signer recorded for a signed installer"));
        fs::write(root.path().join("qemu_ga"), "swapped").unwrap();
        assert_eq!(
            render(&inputs),
            "build input qemu_ga: sha256 differs from the verified download"
        );
    }

    #[test]
    fn setupcomplete_is_byte_identical() {
        let (doc, ..) = fixture();
        assert_eq!(render_setupcomplete_cmd(&doc).unwrap(), "@echo off\r\nrem MiOS-Xbox SetupComplete (rendered by usr/libexec/mios/win/xbox/answer.py; runs as SYSTEM before first logon)\r\necho [SetupComplete] Starting provisioning > COM1 2>nul\r\nif not exist \"%ProgramData%\\MiOS\" mkdir \"%ProgramData%\\MiOS\"\r\n\"%SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -NoProfile -ExecutionPolicy Bypass -File \"%SystemRoot%\\Setup\\Scripts\\mios-xbox-setup.ps1\" >> \"%ProgramData%\\MiOS\\setupcomplete.log\" 2>&1\r\necho [SetupComplete] Provisioning complete (exit %ERRORLEVEL%) > COM1 2>nul\r\nexit /b 0\r\n");
    }

    #[test]
    fn the_live_stage_does_the_privileged_work_as_system() {
        let (merged, doc) = live();
        let case = Case::live_payload();
        let (script, steps) = setup_stage(&case.good);
        let at = |name: &str| {
            let found = steps.iter().position(|step| step.0 == name);
            found.unwrap_or_else(|| panic!("no step {name}"))
        };
        assert_eq!(at("finalize_rid500"), steps.len() - 1);
        for (first, then) in [
            ("groups", "finalize_rid500"),
            ("virtio_win_guest_tools", "virtio_drivers"),
            ("qemu_ga", "virtio_drivers"),
            ("spice_vdagent", "virtio_drivers"),
            ("network_private", "rdp"),
            ("network_private", "winrm"),
            ("capability:OpenSSH.Server", "ssh_setup"),
            ("wallpaper_setup", "service:MiOS-Wallpaper-Service"),
            ("verify_task", "autologon_persistent"),
            ("verify_task", "answer_file_cache"),
        ] {
            assert!(at(first) < at(then), "{first} before {then}");
        }
        for gone in ["rdp_firewall", "looking_glass_host", "task:MiOS-AgentRelay"] {
            assert!(!steps.iter().any(|step| step.0 == gone), "{gone}");
        }

        let x = &doc["spec"];
        let desk = &doc["users"]["desktop"]["name"];
        let (dest, winrm) = (&x["components"]["dest_dir"], &doc["winrm"]["port"]);
        let osc = &merged["ports"]["oscontrol"];
        let verify = x["provision"]["verify_task"].text();
        let verify = verify.rsplit('\\').next().unwrap();
        let limited = format!("-UserId '{desk}' -LogonType Interactive -RunLevel Limited");
        // What each step says, in this order.
        for (step, says) in [
            ("finalize_rid500", vec!["S-1-5-32-544", "Disable-LocalUser", "RID 500 is still enabled"]),
            ("autologon_persistent", vec!["Remove-ItemProperty -Path $wl -Name 'AutoLogonCount'", &format!("-TaskName '{verify}'")]),
            ("store_hydrate_task", vec!["-Stage Hydrate", &limited]),
            ("verify_task", vec!["-Stage Verify", "-UserId 'SYSTEM' -LogonType ServiceAccount"]),
            ("ssh_setup", vec![doc["ssh"]["settings_path"].text(), "-InboxOpenSsh"]),
            ("capability:OpenSSH.Server", vec!["-Source $Fod -LimitAccess", r"Windows\System32\OpenSSH\sshd.exe"]),
            ("service:MiOS-FhsSync", vec![&format!(r#"'"{dest}\miosd.exe" fhs-sync --daemon --interval 15 --root C:\'"#), "Start-MiOSService 'MiOS-FhsSync'"]),
            ("service:MiOS-Wallpaper-Service", vec![&format!(r#""{dest}\mios-wallpaperd.exe""#)]),
            ("service:miosd", vec![&format!(r#""{dest}\MiOS-Daemon.exe""#)]),
            ("task:MiOS-OsControl", vec!["mios-oscontrol-server.ps1", &format!("-Port {osc}"), "-LogonType Interactive", &format!("http add urlacl url=http://127.0.0.1:{osc}/")]),
            ("virtio_win_guest_tools", vec!["virtio-win-gt-x64.msi", "Invoke-MiOSMsi"]),
            // COM+ registration inside the MSI needs MSDTC.
            ("qemu_ga", vec!["Start-MiOSDtc", "Invoke-MiOSMsi", "Add-MiOSRetry 'qemu-ga'"]),
            ("spice_vdagent", vec!["spice-vdagent-x64.msi", "Add-MiOSRetry 'spice-vdagent'", "Start-MiOSService 'spice-agent'"]),
            ("virtio_drivers", vec!["Get-WindowsDriver -Online", "/add-driver (Join-Path $Drv '*.inf') /subdirs /install"]),
            ("network_private", vec!["-NetworkCategory 'Private'"]),
            ("winrm", vec![
                "    try { Enable-PSRemoting -SkipNetworkProfileCheck -Force | Out-Null }\n    catch {",
                r"New-Item -Path WSMan:\localhost\Listener -Transport HTTP -Address * -Force",
                "New-NetFirewallRule -Name 'MiOS-WinRM-HTTP'",
                "Start-MiOSService 'WinRM'",
                &format!("Wait-MiOSListen {winrm} 'WinRM'"),
            ]),
            ("rdp", vec![
                "fDenyTSConnections -ne 0",
                r"WinStations\RDP-Tcp')).PortNumber",
                "-Enabled True -Profile Any -RemoteAddress @('LocalSubnet', '100.64.0.0/10')",
                "Start-Service -Name 'TermService'",
                "Wait-MiOSListen $rdpPort 'Remote Desktop'",
            ]),
            ("answer_file_cache", vec![r"Panther\unattend.xml", r"Panther\unattend-original.xml", r"System32\Sysprep\unattend.xml", "throw"]),
            ("guest_tools_retry", vec![
                "-Stage Retry",
                "$t = New-ScheduledTaskTrigger -AtStartup",
                "$t2 = New-ScheduledTaskTrigger -Once -At ([DateTime]::Now.AddMinutes(3))",
                "'MiOS-GuestToolsRetry'",
                "-Trigger @($t, $t2)",
            ]),
        ] {
            let mut rest = steps[at(step)].2.as_str();
            for part in says {
                let found = rest.find(part);
                rest = &rest[found.unwrap_or_else(|| panic!("{step}: no {part}"))..];
            }
        }
        // One Looking Glass server, only with the shared-memory device.
        assert_eq!(
            steps[at("looking_glass_idd")].1,
            x["drivers"]["looking_glass_idd"]["required_device"].text()
        );
        assert_eq!(
            x["guest_tools"]["looking_glass_host"]["install"],
            Value::Bool(false)
        );

        assert_eq!(
            merged["vm"]["looking_glass"]["serial_log"].text(),
            "/var/log/libvirt/qemu/{domain}-serial0.log"
        );
        let serial = &x["provision"]["serial_port"];
        for said in [
            "& $Prov -Stage Verify",
            "System.IO.Ports.SerialPort",
            &format!("$MiOSSerialPort = '{serial}'"),
            "'/l*v'",
        ] {
            assert!(script.contains(said), "{said}");
        }
        let lower = script.to_lowercase();
        for gone in [
            "invoke-webrequest",
            "invoke-restmethod",
            "github.com",
            "releases/latest",
            "-install -config",
            "mios-oscontrol-server.exe",
            r"c:\usr\bin\miosd.exe",
            "sc.exe create",
            "virtio-win-guest-tools.exe",
            "/install', '/quiet'",
            "registered but not running",
            "defaultusername is not the desktop account",
            r"appendalltext('\\.\com1'",
        ] {
            assert!(!lower.contains(gone), "{gone}");
        }
        // The relay is a program run per request: shipped, never a task.
        let mut actions = script
            .lines()
            .filter(|line| line.contains("New-ScheduledTaskAction"));
        assert!(!actions.any(|line| line.contains("mios-agent-relay.exe'")));
        let named = regex::Regex::new(
            r"Test-Path -LiteralPath '([^']+)'\)\) \{ throw '[^']+ is not in the image'",
        );
        let named: Vec<_> = named
            .unwrap()
            .captures_iter(&script)
            .map(|found| super::super::answer::win_rel(&found[1]))
            .collect();
        assert!(named.len() > 4);
        for path in named {
            assert!(case.good.join(&path).is_file(), "{path} is not staged");
        }
    }

    #[test]
    fn the_stage_behaves_in_powershell() {
        if !have(&["pwsh"]) {
            return;
        }
        let case = Case::live_payload();
        let (_, steps) = setup_stage(&case.good);
        let body = |name: &str| &steps.iter().find(|step| step.0 == name).unwrap().2;
        let desk = case.doc["users"]["desktop"]["name"].text();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().display();
        for file in [
            "win/Panther/unattend.xml",
            "win/Panther/unattend-original.xml",
            "win/System32/Sysprep/unattend.xml",
            // A directory with a file in it is not removed.
            "stuck/Panther/unattend.xml/child",
        ] {
            crate::xbox::testing::put(dir.path(), file, "<unattend/>");
        }
        // No such port here: the log must go on without it.
        let mut script = format!(
            "$MiOSStage = 'test'\n$MiOSLogFile = '{root}/setup.log'\n$MiOSLogDir = '{root}'\n$MiOSSerialPort = 'COM9'\n$MiOSSerialBaud = 115200\n{PS_LIB}"
        );
        script += r#"
function Get-NetTCPConnection { param($State, $LocalPort, $ErrorAction) if ($LocalPort -eq 4242) { [pscustomobject]@{ LocalPort = 4242 } } }
Write-MiOSLog 'hello host' | Out-Null
Invoke-MiOSStep 'boom' { throw 'x' } | Out-Null
Invoke-MiOSStep 'up' { Wait-MiOSListen 4242 'Up' 4 } | Out-Null
Invoke-MiOSStep 'down' { Wait-MiOSListen 4343 'Down' 3 } | Out-Null
Invoke-MiOSStep 'qemu_ga' { try { throw 'msiexec qemu-ga exited 1603 RegisterCom 0x8004E00F' } catch { Add-MiOSRetry 'qemu-ga' 'C:\x.msi' 'abc' 'QEMU-GA'; throw } } | Out-Null
"#;
        for tree in ["win", "stuck"] {
            let cache = body("answer_file_cache");
            script += &format!("$env:SystemRoot = '{root}/{tree}'\nInvoke-MiOSStep 'cache:{tree}' {{\n{cache}}} | Out-Null\n");
        }
        script += "function Get-ItemProperty { param($Path) [pscustomobject]$script:wl }
function Remove-ItemProperty { param($Path, $Name, $ErrorAction) $script:removed += $Name; $script:wl.Remove($Name) }
function Get-ScheduledTask { param($TaskPath, $TaskName, $ErrorAction) if ($script:task) { $TaskName } }
$removed = @()\n";
        for (name, on, user, more, task) in [
            // Winlogon as Windows leaves it at SetupComplete, with and without the Verify task.
            ("deferred", 1, "defaultuser0", "", true),
            ("no-task", 1, "defaultuser0", "", false),
            ("off", 0, "defaultuser0", "", true),
            ("moved", 1, desk, "; AutoLogonCount = '9999999'", true),
        ] {
            let step = body("autologon_persistent");
            script += &format!(
                "$wl = [ordered]@{{ AutoAdminLogon = '{on}'; DefaultUserName = '{user}'{more} }}; $task = ${task}\n\
                 Invoke-MiOSStep 'logon:{name}' {{\n{step}}} | Out-Null\n$MiOSState['removed:{name}'] = $removed -join ' '\n"
            );
        }
        let stage = case.good.join("Windows/Setup/Scripts").join(SETUP_SCRIPT);
        script += &format!(
            "$bad = $null; [void][Management.Automation.Language.Parser]::ParseFile('{}', [ref]$null, [ref]$bad)\n\
             $MiOSState['parse'] = \"$bad\"\n$MiOSState['retry'] = $script:MiOSRetry\nSave-MiOSState '{root}/state.json' | Out-Null\n",
            stage.display()
        );
        let file = dir.path().join("t.ps1");
        fs::write(&file, script).unwrap();
        let argv = ["pwsh", "-NoProfile", "-NonInteractive", "-File"];
        let argv = [&argv[..], &[file.to_str().unwrap()]].concat();
        let done = support::run(&argv, None, None).unwrap();
        let said = String::from_utf8_lossy(&[done.stdout, done.stderr].concat()).into_owned();
        assert_eq!(done.code, 0, "{said}");
        let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
        let state = Value::parse_json(&read("state.json")).unwrap();
        let state = &state["steps"];
        for (step, want) in [
            ("boom", "failed: x"),
            ("up", "ok"),
            ("down", "failed: Down is not listening on TCP 4343 after 3 s"),
            ("qemu_ga", "failed: msiexec qemu-ga exited 1603 RegisterCom 0x8004E00F"),
            ("cache:win", "ok"),
            ("logon:deferred", "ok"),
            ("removed:deferred", ""),
            ("logon:no-task", "failed: the SYSTEM Verify task that makes AutoLogon persistent after the first sign-in is not registered"),
            ("logon:off", "failed: Winlogon AutoAdminLogon is not 1 (no AutoLogon is configured)"),
            ("logon:moved", "ok"),
            ("removed:moved", "AutoLogonCount"),
            ("parse", ""),
        ] {
            assert_eq!(state[step].text(), want, "{step}");
        }
        assert!(state["cache:stuck"].text().starts_with("failed:"));
        let retry = dict! {"name" => "qemu-ga", "msi" => r"C:\x.msi", "sha256" => "abc", "service" => "QEMU-GA"};
        assert_eq!(state["retry"], vec![retry].into());
        for gone in [
            "Panther/unattend.xml",
            "Panther/unattend-original.xml",
            "System32/Sysprep/unattend.xml",
        ] {
            assert!(!dir.path().join("win").join(gone).exists(), "{gone}");
        }
        let log = read("setup.log");
        assert!(log.contains("hello host") && log.contains("boom FAILED: x"));
    }

    const GUEST_STEPS: [&str; 6] = [
        "virtio_win_guest_tools",
        "qemu_ga",
        "spice_vdagent",
        "winfsp",
        "virtiofs",
        "looking_glass_idd",
    ];

    #[test]
    fn the_shipped_stage_secures_its_folders_and_gates_each_guest_step() {
        let case = Case::live_payload();
        let (x, (text, steps)) = (&case.doc["spec"], setup_stage(&case.good));
        let step = |name: &str| &steps.iter().find(|step| step.0 == name).unwrap().2;
        let at = |part: &str| text.find(part).unwrap_or_else(|| panic!("no {part}"));
        assert_eq!(text.matches("function Protect-MiOSDir(").count(), 1);
        assert_eq!(
            text.matches(&shared_directory_acl(&case.doc, &case.root).unwrap())
                .count(),
            1
        );
        let state = &x["provision"]["state_dir"];
        let protect = format!("foreach ($d in @($MiOS, '{state}') | Select-Object -Unique) {{ Protect-MiOSDir $d $true $false }}");
        for later in [
            "\nNew-Item -ItemType Directory -Force -Path",
            "Write-MiOSLog ('SYSTEM stage start",
            "Invoke-MiOSStep 'environment_probe'",
            "Invoke-MiOSGuestStep 'looking_glass_idd'",
        ] {
            assert!(at(&protect) < at(later), "{later}");
        }

        assert_eq!(steps[0].0, "environment_probe");
        assert!(!steps.iter().any(|step| step.0 == "looking_glass_host"));
        for name in GUEST_STEPS {
            let device = match name {
                "looking_glass_idd" => "ivshmem",
                name => x["guest_tools"][name]["required_device"].text(),
            };
            let found = steps.iter().find(|step| step.0 == name).unwrap();
            assert_eq!(found.1, device, "{name}");
        }
        let task = format!("-MirrorTask '{}'", x["provision"]["mirror_task"]);
        assert!(step("looking_glass_idd").contains(&task));
        // Whether there is a hypervisor is a fact in the record and decides nothing.
        let probe = step("environment_probe");
        assert!(probe.contains("HypervisorPresent") && !probe.contains("if ($hv"));

        let input = &case.inputs["installers"]["pwsh"];
        let msi = file_name(input["path"].text());
        let below = x["components"]["dest_dir"].text()[3..].replace('\\', "/");
        assert!(case
            .good
            .join(format!("{below}/installers/{msi}"))
            .is_file());
        let properties = quoted(x["shell"]["pwsh"]["msi_properties"].rows());
        let exe = case.doc["shell"]["tools"]["pwsh"]["exe"]
            .text()
            .replace('/', "\\");
        for part in [
            format!("Join-Path $Inst '{msi}'"),
            format!("Assert-MiOSSha256 $f '{}'", input["sha256"]),
            format!("Assert-MiOSSigned $f '{}'", input["signer"]),
            format!("Invoke-MiOSMsi $f 'pwsh' @({properties})"),
            exe,
        ] {
            assert!(step("shell_pwsh").contains(&part), "{part}");
        }

        const PART: &[&str] = &["guest_tools.", "looking_glass."];
        assert_eq!(case.found(&case.good, PART), [""; 0]);
        let bad = case.copy();
        let device = |name: &str| x["guest_tools"][name]["required_device"].text();
        let (agent, share) = (device("qemu_ga"), device("virtiofs"));
        testing::edit(
            &bad,
            &format!("Windows/Setup/Scripts/{SETUP_SCRIPT}"),
            &[
                (&format!("GuestStep 'qemu_ga' '{agent}'"), "Step 'qemu_ga'"),
                (&format!("GuestStep 'virtiofs' '{share}'"), "GuestStep 'virtiofs' 'virtio'"),
                (
                    "Invoke-MiOSGuestStep 'winfsp'",
                    "Invoke-MiOSGuestStep 'looking_glass_host' 'ivshmem' {\n}\nInvoke-MiOSGuestStep 'winfsp'",
                ),
                (&task, "-MirrorTask 'MiOS display mirror'"),
            ],
        );
        let want = [
            "guest_tools.ungated:guest_tools.qemu_ga",
            "guest_tools.wrong-device:guest_tools.virtiofs",
            "looking_glass.mirror-task-path",
            "looking_glass.two-servers",
        ];
        assert_eq!(case.found(&bad, PART), want);
    }

    #[test]
    fn the_shipped_stage_runs_in_powershell() {
        if !have(&["pwsh"]) {
            return;
        }
        let case = Case::live_payload();
        let (x, (text, steps)) = (&case.doc["spec"], setup_stage(&case.good));
        let (prefix, _) = text
            .split_once("Invoke-MiOSStep 'environment_probe' {")
            .unwrap();
        let acl = shared_directory_acl(&case.doc, &case.root).unwrap();
        // The real start of the stage; what would touch the machine only records itself.
        let start = |present: bool, fail: bool| {
            let dir = case.scratch();
            let fakes = format!(
                "function Protect-MiOSDir([string]$Path, [bool]$UsersRead, [bool]$Quarantine) {{\n\
                 $script:Events.Add(('acl:{{0}}:{{1}}:{{2}}' -f $Path, $UsersRead, $Quarantine))\n\
                 if (${fail}) {{ throw 'planted' }}\n}}\n\
                 function New-Item {{ param($ItemType, [switch]$Force, $Path) $script:Events.Add('write:directories') }}\n\
                 function Write-MiOSLog($m) {{ $script:Events.Add('write:log') }}\n\
                 function Get-MiOSAccount {{ 'fixture SYSTEM' }}\n\
                 $MiOSDevices['ivshmem'] = @{{ present = ${present} }}\n"
            );
            let said = testing::pwsh(
                &dir,
                &format!(
                    "$script:Events = New-Object 'System.Collections.Generic.List[string]'\n\
                     $env:SystemRoot = '{}'\ntry {{\n{}\n$script:Events.Add('write:environment')\n}} \
                     catch {{ $script:Events.Add('failed:' + $_.Exception.Message) }}\n$script:Events\n",
                    dir.display(),
                    prefix.replace(&acl, &fakes)
                ),
            );
            said.lines().map(str::to_owned).collect::<Vec<_>>()
        };
        let secured = |dir: &Value| format!("acl:{dir}:True:False");
        let dirs = [&x["components"]["dest_dir"], &x["provision"]["state_dir"]].map(secured);
        for present in [false, true] {
            let wrote = ["write:directories", "write:log", "write:environment"].map(str::to_owned);
            assert_eq!(start(present, false), [&dirs[..], &wrote].concat());
        }
        assert_eq!(start(false, true), [dirs[0].as_str(), "failed:planted"]);

        // The real library, device probe and gates over a list of PCI functions.
        let run = |pci: &[&str]| {
            let dir = case.scratch();
            let file = |name: &str| dir.join(name).display().to_string();
            let pci = pci.iter().map(|id| {
                let (vendor, device) = id.split_once(':').unwrap();
                format!(r"'PCI\VEN_{vendor}&DEV_{device}&SUBSYS_00000000&REV_00\3&0&0'")
            });
            let pci: Vec<_> = pci.collect();
            let record = x["devices"]["record"].text();
            let gates = steps.iter().filter(|step| !step.1.is_empty());
            let gates = gates.map(|(name, device, _)| {
                format!("Invoke-MiOSGuestStep '{name}' '{device}' {{ $null = 1 }}")
            });
            let gates: Vec<_> = gates.collect();
            assert_eq!(gates.len(), GUEST_STEPS.len());
            testing::pwsh(
                &dir,
                &format!(
                    "$MiOSStage = 'test'; $MiOSLogFile = '{}'; $MiOSLogDir = '{}'\n\
                     $MiOSSerialPort = 'COM250'; $MiOSSerialBaud = 115200\n{PS_LIB}\n\
                     function Get-PnpDevice {{ param([switch]$PresentOnly, $ErrorAction) @({}) | ForEach-Object {{ [pscustomobject]@{{ InstanceId = $_ }} }} }}\n\
                     function Get-CimInstance {{ param($ClassName, $ErrorAction) [pscustomobject]@{{ HypervisorPresent = $true }} }}\n\
                     Invoke-MiOSStep 'environment_probe' {{\n{}\n}}\n{}\nSave-MiOSState '{}' | Out-Null\n",
                    file("setup.log"),
                    dir.display(),
                    pci.join(", "),
                    steps[0].2.replace(record, &file("environment.json")),
                    gates.join("\n"),
                    file("state.json"),
                ),
            );
            let read = |name: &str| Value::parse_json(&testing::read_utf(&dir.join(name))).unwrap();
            (
                read("state.json")["steps"].clone(),
                read("environment.json"),
            )
        };
        // GPU, host bridges, network and disk of a real machine.
        let metal = [
            "10DE:2489",
            "1022:1480",
            "1022:1481",
            "8086:1539",
            "1987:5021",
        ];
        let (steps, seen) = run(&metal);
        assert_eq!(steps["environment_probe"].text(), "ok");
        for name in GUEST_STEPS {
            let state = steps[name].text();
            assert!(state.starts_with("not applicable"), "{name}: {state}");
        }
        assert_eq!(steps.as_dict().unwrap().len(), 1 + GUEST_STEPS.len());
        assert!(steps["qemu_ga"].text().contains("no virtio_serial device"));
        assert!(steps["looking_glass_idd"].text().contains("1AF4:1110"));
        assert_eq!(seen["hypervisor_present"], Value::Bool(true));
        assert_eq!(seen["devices"]["ivshmem"]["present"], Value::Bool(false));
        let guest = [
            "1AF4:1000",
            "1AF4:1003",
            "1AF4:1041",
            "1AF4:105A",
            "1AF4:1110",
            "1B36:0001",
            "10DE:2489",
        ];
        let (steps, seen) = run(&guest);
        for name in GUEST_STEPS {
            assert_eq!(steps[name].text(), "ok", "{name}");
        }
        let devices = seen["devices"].as_dict().unwrap();
        assert!(devices.items().all(|device| device.1["present"].truthy()));
    }

    #[test]
    fn only_installers_their_publisher_signs_are_checked_for_a_signature() {
        let (dir, repo) = (tempfile::tempdir().unwrap(), testing::repo());
        let (_, doc) = live();
        assert!(doc["spec"]["resolve"].get("qemu_ga_signer").is_none());
        let mut inputs = testing::build_inputs(dir.path(), &doc);
        const MICROSOFT: &str = "Microsoft Corporation";
        for role in INSTALLER_ROLES {
            let signer = match *role {
                "webview2" | "pwsh" => MICROSOFT,
                "looking_glass_host" | "looking_glass_idd" => "HostFission",
                _ => "",
            };
            set(&mut inputs, &format!("installers/{role}/signer"), signer);
        }
        let text = render_setup_script(&doc, &inputs, &repo).unwrap();
        for name in ["virtio_win_guest_tools", "qemu_ga", "spice_vdagent"] {
            let step = step(&text, name);
            assert!(step.contains("Assert-MiOSSha256 $f") && !step.contains("Assert-MiOSSigned"));
        }
        let signed = format!("Assert-MiOSSigned $f '{MICROSOFT}'");
        for name in ["webview2", "shell_pwsh"] {
            assert!(step(&text, name).contains(&signed), "{name}");
        }
        let layout = step(&text, "portal_home_layout");
        assert!(layout.contains(r"Register-MiOSPortalHome.ps1' -ConfigPath 'C:\ProgramData\MiOS\portal-home.json' -LayoutOnly"));
        assert!(!PS_LIB.contains("NotSigned"));

        // Nor does the image build accept an unsigned file by the name of its vendor.
        let bypass = r"(?i)Status\s+-eq\s+'NotSigned'\s+-and\s+\$\w+\s+-eq\s+'Red Hat'";
        let bypass = regex::Regex::new(bypass).unwrap();
        assert!(bypass.is_match("if ($s.Status -eq 'NotSigned' -and $Signer -eq 'Red Hat') {"));
        let build = repo.join("usr/share/mios/windows/build/New-MiOSXboxImage.ps1");
        assert!(!bypass.is_match(&fs::read_to_string(build).unwrap()));
        set(&mut inputs, "installers/webview2/signer", "");
        let refused = render_setup_script(&doc, &inputs, &repo).unwrap_err().0;
        assert!(refused.contains("no Authenticode signer"), "{refused}");
    }

    #[test]
    fn only_a_valid_signature_of_the_named_signer_passes() {
        if !have(&["pwsh"]) {
            return;
        }
        let script = [
            PS_LIB,
            r#"
$MiOSLogDir = [IO.Path]::GetTempPath()
function Get-AuthenticodeSignature { param([string]$LiteralPath)
    [pscustomobject]@{ Status = $status; SignerCertificate = $(if ($subject) { [pscustomobject]@{ Subject = $subject } } else { $null }) } }
foreach ($row in @(
    @('NotSigned', '', 'Red Hat'),
    @('Valid', 'CN=Evil, O=Evil', 'Red Hat'),
    @('Valid', 'CN=Red Hat, O=Red Hat, Inc.', ''),
    @('Valid', 'CN=Microsoft Corporation, O=Microsoft Corporation', 'Microsoft Corporation'))) {
    $status, $subject, $signer = $row
    try { Assert-MiOSSigned 'a.exe' $signer; 'ok' } catch { 'threw' }
}"#,
        ]
        .concat();
        let argv = ["pwsh", "-NoProfile", "-NonInteractive", "-Command", &script];
        let done = support::run(&argv, None, None).unwrap();
        let said = String::from_utf8_lossy(&done.stdout);
        let said: Vec<_> = said.split_whitespace().collect();
        assert_eq!(said, ["threw", "threw", "threw", "ok"]);
    }

    #[test]
    fn the_release_publisher_is_trusted_before_the_installers_or_not_at_all() {
        let case = Case::live_payload();
        let mut doc = case.doc.clone();
        // MiOS-Xbox images trust the MiOS-Xbox release publisher unless a layer says otherwise.
        assert_eq!(
            doc["spec"]["release_signing"]["trust_root"],
            Value::Bool(true)
        );
        const INSTALLER: &str = "Invoke-MiOSGuestStep 'virtio_win_guest_tools'";
        const REFUSAL: &str = "if (-not $ReleasePublisherReady) { throw";
        let step = regex::Regex::new(r"Invoke-MiOS(?:Guest)?Step '([^']+)'").unwrap();
        let steps = |script: &str| -> Vec<String> {
            let steps = step.captures_iter(script);
            steps.map(|step| step[1].to_owned()).collect()
        };
        let script = render_setup_script(&doc, &case.inputs, &case.root).unwrap();
        assert_eq!(
            steps(&script)[..2],
            ["environment_probe", "release_publisher_trust"]
        );
        for want in [
            RELEASE_CERT_THUMBPRINT,
            "$publisher.HasPrivateKey",
            "'Root', 'LocalMachine'",
            "1.3.6.1.5.5.7.3.3",
        ] {
            assert!(script.contains(want), "{want}");
        }
        assert!(script.find(REFUSAL).unwrap() < script.find(INSTALLER).unwrap());
        let encoded = script.split_once("FromBase64String('").unwrap().1;
        let encoded = encoded.split_once('\'').unwrap().0;
        let cert = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        assert_eq!(cert, fs::read(case.root.join(RELEASE_CERT)).unwrap());

        testing::set(&mut doc, "spec.release_signing.trust_root", false);
        let script = render_setup_script(&doc, &case.inputs, &case.root).unwrap();
        let steps = steps(&script);
        assert_eq!(steps[0], "environment_probe");
        assert!(!steps.contains(&"release_publisher_trust".to_owned()));
        for never in [
            "ReleasePublisherReady",
            "FromBase64String",
            "'Root', 'LocalMachine'",
            RELEASE_CERT_THUMBPRINT,
        ] {
            assert!(!script.contains(never), "{never}");
        }
        assert!(script.contains(INSTALLER));
    }
}
