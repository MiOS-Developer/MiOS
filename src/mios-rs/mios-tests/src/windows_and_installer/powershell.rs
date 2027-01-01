// AI-hint: Tests of the PowerShell scripts, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml, usr/libexec/mios/mios-powershell, Get-MiOS.ps1, build-mios.ps1
use crate::support::*;
use serde_json::{json, Value};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::{error::Error, fs, path::Path, path::PathBuf};
use tempfile::tempdir;

pub type Fallible<T> = Result<T, Box<dyn Error>>;

/// `Pull FILE NAME...` is the text of those functions of a script, without running the script.
const PULL: &str = r#"$ErrorActionPreference = 'Stop'
function Pull($file) {
    $errors = $null
    $ast = [Management.Automation.Language.Parser]::ParseFile($file, [ref]$null, [ref]$errors)
    if ($errors) { throw "$file does not parse" }
    ($args | ForEach-Object {
        $name = $_
        $found = @($ast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }, $true))
        if ($found.Count -ne 1) { throw "$file defines $name $($found.Count) times" }
        $found[0].Extent.Text
    }) -join "`n"
}
$in = Get-Content -Raw -LiteralPath "$PSScriptRoot/in.json" | ConvertFrom-Json
"#;

/// PowerShell that runs `script` from `dir`; it finds `input` in `$in` and this checkout in `$repo`.
fn pwsh(dir: &Path, input: &Value, script: &str) -> Fallible<Run> {
    write(&dir.join("in.json"), &input.to_string());
    let repo = repo().canonicalize()?;
    let script = format!("{PULL}$repo = '{}'\n{script}", repo.display());
    write(&dir.join("case.ps1"), &script);
    pwsh_file(&dir.join("case.ps1"))
}
pub fn pwsh_file(file: &Path) -> Fallible<Run> {
    if !installed("pwsh") {
        skip("pwsh is not installed")?;
    }
    let args = ["-NoProfile", "-NonInteractive", "-File"];
    Ok(run("pwsh").args(args).args([file]).limit(120))
}
/// The JSON list such a script prints; anything on stderr, such as a leaked secret, fails.
fn answers(run: Run) -> Fallible<Vec<Value>> {
    let Done { code, out, err } = run.done()?;
    if code != 0 || !err.is_empty() {
        return Err(format!("exit {code}\n{out}{err}").into());
    }
    serde_json::from_str(&out).map_err(|e| format!("{e}: {out}").into())
}
fn sha256(path: &Path) -> Fallible<String> {
    Ok(run("sha256sum").args([path]).ok()?[..64].into())
}

/// The mios-bootstrap checkout: MIOS_BOOTSTRAP_ROOT, or the one beside this repo.
pub fn bootstrap() -> Fallible<PathBuf> {
    let root = std::env::var_os("MIOS_BOOTSTRAP_ROOT")
        .map_or_else(|| repo().join("../mios-bootstrap"), PathBuf::from);
    if !root.join("build-mios.ps1").is_file() {
        skip("no mios-bootstrap checkout: set MIOS_BOOTSTRAP_ROOT")?;
    }
    Ok(root.canonicalize()?)
}

fn broker(shell: &Path, stage: &Path, args: &[&str]) -> Run {
    run("bash")
        .args(["usr/libexec/mios/mios-powershell"])
        .args(args)
        .env("MIOS_POWERSHELL_EXE", shell)
        .env("MIOS_POWERSHELL_STAGE_DIR", stage)
        .env("TERM", "xterm-256color")
}

fn broker_wraps() -> Check {
    let dir = tempdir()?;
    let (stage, log) = (dir.path().join("stage"), dir.path().join("argv"));
    // Shows the staged script too: the broker deletes it when it ends.
    let stub = r#"#!/bin/sh
printf '%s\n' "$@" >"$LOG"
head -n1 "$MIOS_POWERSHELL_STAGE_DIR"/mios-ps-*.ps1
"#;
    let shell = stand_in(dir.path(), "shell", stub);
    let call = |stage: &Path, knob: &str, value: &str| {
        let args = ["--work-dir", "/etc", "-c", "FIRST-LINE"];
        let run = broker(&shell, stage, &args).env("LOG", &log);
        let out = run.env(knob, value).done()?.out;
        Ok::<_, Box<dyn Error>>((out, fs::read_to_string(&log)?))
    };
    let (body, sent) = call(&stage, "X", "")?;
    assert_eq!(body, "FIRST-LINE\n", "the caller's line numbers are kept");
    let staged = format!("& '{}/mios-ps-", stage.display());
    let wrapper = r#"| Out-String -Stream -Width 200
OutputRendering="PlainText"
$FormatEnumerationLimit=16
exit ([int]$LASTEXITCODE)
Set-Location -LiteralPath '/etc';"#;
    has(&sent, &wrapper.lines().collect::<Vec<_>>())?;
    has(&sent, &[&staged])?;
    let off = call(&stage, "MIOS_POWERSHELL_FLATTEN", "false")?.1;
    has(&off, &[&staged])?;
    lacks(&off, &["Out-String"])?;
    let wide = call(&stage, "MIOS_POWERSHELL_FLATTEN_WIDTH", "321")?.1;
    has(&wide, &["-Width 321"])?;
    // `-Command -` would read a multi-line block one line at a time.
    let unstaged = call(Path::new("/proc/nope/stage"), "X", "")?.1;
    has(&unstaged, &["-EncodedCommand"])?;
    lacks(&unstaged, &["-Command\n-\n"])
}

fn broker_runs() -> Check {
    if !installed("pwsh") {
        return skip("pwsh is not installed");
    }
    let shell = run("sh").args(["-c", "command -v pwsh"]).ok()?;
    let shell = Path::new(shell.trim());
    let dir = tempdir()?;
    let (home, stage) = (dir.path().to_str().unwrap(), dir.path().join("stage"));
    write(&dir.path().join("item.txt"), "x");
    let show = format!("Get-Item '{home}/item.txt' | Select-Object Name, Length");

    let script = format!("'before'\n'two'\nGet-Item /no/such/path\n{show}\nexit 7");
    let done = broker(shell, &stage, &["-c", &script]).done()?;
    assert_eq!(done.code, 7, "{done:?}");
    has(&done.out, &["before\n", "Name", "\nitem.txt"])?;
    has(&done.err, &[".ps1:3"])?;
    lacks(&done.err, &["\x1b["])?;

    let script = "(Get-ChildItem item.txt -Name) + '  '
Get-Item /no/such/path
[pscustomobject]@{A='x';B='yyyyyyyy'}
[pscustomobject]@{A='zzzzzzzzzz';B='q'}";
    let json = ["--json", "--work-dir", home, "-c", script];
    let seen: Value = serde_json::from_str(&broker(shell, &stage, &json).ok()?)?;
    let (out, err) = (&seen["stdout"], seen["stderr"].as_str().unwrap());
    has(err, &[".ps1:2"])?;
    // No padding at a line's end either.
    let table = "item.txt\n\nA          B\n-          -\nx          yyyyyyyy\nzzzzzzzzzz q\n\n";
    let want = json!({"ok": true, "verb": "powershell_run", "exit_code": 0, "stdout": table, "stderr": err});
    assert_eq!(seen, want, "{out}");

    let script = format!("{show}\n'second line'");
    let unstaged = broker(shell, Path::new("/proc/nope/stage"), &["-c", &script]);
    has(&unstaged.done()?.out, &["\nitem.txt", "second line"])
}

fn openssh_release() -> Check {
    let dir = tempdir()?;
    let at = |name: &str| dir.path().join(name);
    write(&at("OpenSSH-Win64.zip"), "zip-payload");
    let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKeyOnly test@mios\n";
    write(&at("keys"), key);
    let mut windows = json!(setting(&["ssh", "windows"]));
    windows["root"] = json!(at("root"));
    let settings = json!({"port": 22, "windows": windows});
    write(&at("settings.json"), &settings.to_string());
    let link = "https://github.com/PowerShell/Win32-OpenSSH/releases/download/v10.1.0.0p1/";
    let url = format!("{link}OpenSSH-Win64.zip");
    let good = sha256(&at("OpenSSH-Win64.zip"))?;
    let (wrong, other) = ("1".repeat(64), "0".repeat(64));
    for (digest, refusal, fetched) in [
        (Some(&good), None, true),
        (
            Some(&wrong),
            Some("checksum mismatch for v10.1.0.0p1"),
            true,
        ),
        (None, Some("publishes no sha256"), false),
    ] {
        let digest = digest.map(|digest| format!("sha256:{digest}"));
        let release = json!({"tag_name": "v10.1.0.0p1", "assets": [
            {"name": "OpenSSH-Win32.zip", "digest": format!("sha256:{other}"), "browser_download_url": format!("{link}OpenSSH-Win32.zip")},
            {"name": "OpenSSH-Win64.zip", "digest": digest, "browser_download_url": url}]});
        let script = r#"
function Invoke-RestMethod { param($Uri, $Headers, [switch]$UseBasicParsing) $in }
function Invoke-WebRequest { param($Uri, $OutFile, [switch]$UseBasicParsing) Set-Content "$PSScriptRoot/got" $Uri; Copy-Item "$PSScriptRoot/OpenSSH-Win64.zip" $OutFile }
& "$repo/usr/share/mios/windows/mios-ssh-setup.ps1" -SettingsPath "$PSScriptRoot/settings.json" -AuthorizedKeysPath "$PSScriptRoot/keys" -StageOnlyProvenancePath "$PSScriptRoot/provenance.json""#;
        let setup = pwsh(dir.path(), &release, script)?;
        for old in ["got", "provenance.json"] {
            fs::remove_file(at(old)).ok();
        }
        match refusal {
            Some(why) => drop(setup.refused(why)?),
            None => drop(setup.ok()?),
        }
        let got = fs::read_to_string(at("got")).unwrap_or_default();
        assert_eq!(got.trim(), if fetched { url.as_str() } else { "" });
        assert!(!at("root/usr/lib/openssh/sshd.exe").exists());
        let record = fs::read_to_string(at("provenance.json"));
        assert_eq!(record.is_err(), refusal.is_some());
        if let Ok(record) = record {
            let record: Value = serde_json::from_str(&record)?;
            let seen = json!([record["tag"], record["sha256"], record["url"]]);
            assert_eq!(seen, json!(["v10.1.0.0p1", good, url]));
        }
    }
    Ok(())
}

fn v2v_import() -> Check {
    let dir = tempdir()?;
    let at = |name: &str| dir.path().join(name);
    let stub = "#!/bin/sh\nprintf '%s\\n' \"$@\" >\"$LOG\"\n";
    stand_in(dir.path(), "virt-v2v", stub);
    write(&at("m.toml"), "[virt.v2v]\nenabled = true\n");
    let mark = at("PWNED");
    // Guest name, disk path, exit code.
    let calls = "guest-1.x|/x/a.ova|0
guest1|/x/a.ova; touch MARK|0
guest1|/x/$(touch MARK).ova|0
g; touch MARK|/x/a.ova|2
g$(touch MARK)|/x/a.ova|2
-oops|/x/a.ova|2
guest1|--evil|2"
        .replace("MARK", mark.to_str().unwrap());
    for call in calls.lines() {
        let [name, path, code] = call.split('|').collect::<Vec<_>>()[..] else {
            return Err(call.into());
        };
        fs::remove_file(at("argv")).ok();
        let done = run("bash")
            .args(["usr/libexec/mios/mios-v2v-import", name, path])
            .path_first(dir.path())
            .env("LOG", at("argv"))
            .env("MIOS_TOML", at("m.toml"))
            .done()?;
        assert_eq!(done.code.to_string(), code, "{call}: {done:?}");
        let argv = fs::read_to_string(at("argv")).unwrap_or_default();
        let whole = argv.ends_with(&format!("\n-on\n{name}\n{path}\n"));
        assert!(if code == "0" { whole } else { argv.is_empty() }, "{argv}");
        assert!(!mark.exists(), "{call} ran a command");
    }
    let script = text("usr/libexec/mios/mios-v2v-import").replace(' ', "");
    lacks(&script, &["os.system(", "os.popen(", "shell=True"])
}

fn one_toml_reader() -> Check {
    let scripts = files(r"^((automation|installation)/(.*/)?)?[^/]+\.psm?1$");
    for name in [
        "Resolve-MiosTomlText",
        "Get-MiosTomlValue",
        "Get-MiosTomlValueFromLayers",
    ] {
        let define = regex::Regex::new(&format!(r"(?mi)^\s*function\s+{name}\b"))?;
        let defined = scripts
            .iter()
            .map(|path| define.find_iter(text(path)).count());
        assert_eq!(defined.sum::<usize>(), 1, "definitions of {name}");
    }
    for path in ["build-mios.ps1", "Get-MiOS.ps1"] {
        has(text(path), &["MiOS.Toml.psm1", "Set-MiosTomlLayerProvider"])?;
        lacks(
            text(path),
            &["[ref]$n) { return $n }", "TryParse(($raw -replace"],
        )?;
    }
    has(text("installation/mios-common.ps1"), &["MiOS.Toml.psm1"])
}

fn toml_values() -> Check {
    let sample = r#"[net]
port = 8100   # trailing comment
big = 1_000
on = TRUE
off = false
ratio = 2.5
name = "a \"q\" b\\c\td"
lit = 'C:\raw\path'
empty = ""
list = ["x", 'y', "z"]
nums = [1, 2, 3]
badnums = [1, two]
bare = hello world
[net.sub]
port = 9
"#;
    let layer = |tier: &str, text: &str| json!({"Path": tier, "Tier": tier, "Text": text});
    let n = |tier: &str, n: &str| layer(tier, &format!("[a]\nn = {n}\n"));
    let one = json!([layer("vendor", sample)]);
    let two = json!([n("host", "7"), n("vendor", "5")]);
    let shipped = json!([layer("vendor", text("usr/share/mios/mios.toml"))]);
    // Layers, section, key, default, options, value.
    let cases = json!([
        [[n("user", "9"), n("host", "7"), n("vendor", "5")], "a", "n", 0, {}, 9],
        [two, "a", "n", 0, {}, 7],
        [two, "a", "n", 0, {"VendorOnly": true}, 5],
        [two, "a", "n", 0, {"SourcePath": "vendor"}, 5],
        [two, "a", "n", 3, {"SourcePath": "nowhere"}, 3],
        [[n("host", "notanumber"), n("vendor", "5")], "a", "n", 0, {}, 5],
        [shipped, "terminal", "cols", 0, {}, setting(&["terminal", "cols"])],
        [one, "net", "port", 0, {}, 8100],
        [one, "net", "port", "", {}, "8100"],
        [one, "net", "big", 0, {}, 1000],
        [one, "net", "on", false, {}, true],
        [one, "net", "off", true, {}, false],
        [one, "net", "ratio", 0.5, {}, 2.5],
        [one, "net", "name", "", {}, "a \"q\" b\\c\td"],
        [one, "net", "lit", "", {}, "C:\\raw\\path"],
        [one, "net", "empty", "dflt", {}, "dflt"],
        [one, "net", "list", [], {}, ["x", "y", "z"]],
        [one, "net", "nums", [0], {}, [1, 2, 3]],
        [one, "net", "badnums", [7, 8], {}, [7, 8]],
        [one, "net", "bare", "", {}, "hello world"],
        [one, "net.sub", "port", 0, {}, 9],
        [one, "net", "missing", "d", {}, "d"],
        [one, "nope", "port", 7, {}, 7],
    ]);
    let dir = tempdir()?;
    // JSON whole numbers arrive as [long]; the scripts pass [int].
    let script = r#"
Import-Module "$repo/automation/lib/MiOS.Toml.psm1" -DisableNameChecking
$values = @(try { Get-MiosTomlValue -Section a -Key b -Default 1 } catch { $_.Exception.Message })
$script:layers = @([pscustomobject]@{ Path = 'v'; Tier = 'vendor'; Text = 'VEND' })
Set-MiosTomlLayerProvider { $script:layers }
$values += '[' + (Resolve-MiosTomlText -OperatorOnly) + '][' + (Resolve-MiosTomlText) + ']'
foreach ($case in $in) {
    $script:layers, $section, $key, $default, $options, $null = $case
    if ($default -is [long]) { $default = [int]$default }
    if ($default -is [array]) { $default = @($default | ForEach-Object { [int]$_ }) }
    $more = @{}; $options.PSObject.Properties | ForEach-Object { $more[$_.Name] = $_.Value }
    $values += , (Get-MiosTomlValue -Section $section -Key $key -Default $default @more)
}
ConvertTo-Json $values -Compress"#;
    let got = answers(pwsh(dir.path(), &cases, script)?)?;
    has(
        got[0].as_str().ok_or("a default, not an error")?,
        &["No mios.toml layer provider"],
    )?;
    assert_eq!(got[1], "[][VEND]", "operator text, whole text");
    let cases = cases.as_array().unwrap();
    assert_eq!(got.len(), cases.len() + 2);
    for (case, got) in cases.iter().zip(&got[2..]) {
        assert_eq!(got, &case[5], "{} {} {}", case[1], case[2], case[4]);
    }
    Ok(())
}

fn profile_install() -> Check {
    let tracked = text("powershell/profile.ps1");
    let dir = tree(&["powershell/profile.ps1"]);
    let user = dir.path().join("user/profile.ps1");
    write(&user, "$operator = 'keep-me'\n");
    let script = r#"
Pull "$repo/Get-MiOS.ps1" Install-MiOSPowerShellProfile Get-MiosInstalledLayout Assert-MiosNoReparsePath Set-MiosPrivateUserTomlAcl Import-MiosUserToml ConvertTo-MiosNativeArgument Get-MiosLinuxLogin Sync-MiosUserTomlToBuilder Update-MiosWindowsBuildCheckout |
    Set-Content "$PSScriptRoot/functions.ps1"
. "$PSScriptRoot/functions.ps1"
function Get-MiosWindowsInstallRoot { param($Elevated) "$PSScriptRoot/O'Brien" }
function Get-MiosWindowsBootstrapRoot { "$PSScriptRoot/none" }
function Test-MiosElevated { $false }
function Get-MiosTomlValue { param($Section, $Key, $Default) $Default }
$Script:MiosEntryRoot = $PSScriptRoot; $MiosOmpJson = '{}'; $MiosBootstrapRaw = 'https://example.invalid/raw'
$PROFILE = [pscustomobject]@{ CurrentUserAllHosts = "$PSScriptRoot/user/profile.ps1" }
1..2 | ForEach-Object { Install-MiOSPowerShellProfile 6>$null }
. "$PSScriptRoot/O'Brien/powershell/profile-install.ps1"
$i = $MiosInstall
ConvertTo-Json @($i.InstallRoot, $i.NativeBin, $i.BootstrapRaw, $i.DevDistro, $i.Cols)"#;
    let values = answers(pwsh(dir.path(), &json!(null), script)?)?;
    let root = dir.path().join("O'Brien");
    let want = json!([
        root,
        root.join("bin"),
        "https://example.invalid/raw",
        "MiOS-DEV",
        80
    ]);
    assert_eq!(json!(values), want);
    let body = root.join("powershell/profile.ps1");
    assert!(
        fs::read_to_string(&body)? == tracked,
        "the body is not the tracked file"
    );
    let user = fs::read_to_string(&user)?.replace("\r\n", "\n");
    let once = "keep-me
# >>> MiOS oh-my-posh init >>>
# <<< MiOS oh-my-posh init <<<
# >>> MiOS native SSOT runtime >>>";
    for once in once.lines() {
        assert_eq!(user.matches(once).count(), 1, "{once} after two installs");
    }
    let quoted = body.display().to_string().replace('\'', "''");
    has(&user, &[&format!("\n    . '{quoted}'\n")])?;
    // The body is copied as it is, so nothing may be left for the installer to fill in.
    assert!(tracked.lines().count() > 400);
    has(tracked, &["profile-install.ps1"])?;
    let filled = "MiOS native SSOT runtime|$safeInstallRoot|$safeNativeBin|$ompBlobBase64|$userTomlHelperBlock|$windowsRefreshBlock|$miosDevDistroLiteral|$($Script:MiosBootstrapRaw)";
    lacks(tracked, &filled.split('|').collect::<Vec<_>>())?;
    lacks(&tracked.replace("``$", ""), &["`$"])
}

fn oscontrol_policy() -> Check {
    let server = text("usr/share/mios/windows/mios-oscontrol-server.ps1");
    let start = server.find("# ---- request-boundary policy");
    let end = server.find("# ---- scheduled-task install");
    let policy = &server[start.ok_or("no policy block")?..end.ok_or("no policy end")?];
    // What is accepted and what is refused, by check.
    let tables = json!({
        "source": [
            ["127.0.0.1", "100.64.0.1", "100.127.255.254", "172.16.5.5", "172.31.255.255", "::1", "::ffff:100.100.1.1"],
            ["100.63.255.255", "100.128.0.1", "172.15.0.1", "172.32.0.1", "192.168.1.5", "10.0.0.1", "8.8.8.8", "garbage", ""]],
        "launch": [
            ["notepad", "Visual Studio Code", "steam://open/bigpicture", "ms-settings:network"],
            ["powershell", "pwsh.exe", "CMD", r"C:\Windows\System32\cmd.exe", r"..\..\evil.exe", "../../etc/passwd",
             r"\\attacker\share\x.exe", "shell:startup", "file:///c:/x.exe", "javascript:alert(1)", "notepad; calc",
             "calc|whoami", "a*b", "a..b", "x".repeat(300), "bad\nname", ""]],
        "args": [["--new-window"], ["a".repeat(2000)]],
        "type": [["a".repeat(4096)], ["a".repeat(4097)]],
        "combo": [
            ["ctrl+c", "alt+F4", "Enter", "a", "ctrl+shift+Esc", "win+d"],
            ["ctrl+{ENTER}", "^%{F4}", "ctrl+c~", "{", "ctrl+(", "ctrl+alt+shift+win+a", "x".repeat(100), "ctrl+", "+"]],
    });
    let script = r#"
$checks = @{
    source = { Test-MiosSourceAllowed $args[0] }
    launch = { (Test-MiosLaunchRequest $args[0] '').ok }
    args   = { (Test-MiosLaunchRequest 'notepad' $args[0]).ok }
    type   = { -not (Test-MiosTypeText $args[0]) }
    combo  = { -not (Test-MiosKeyCombo $args[0]) }
}
$wrong = foreach ($check in $in.PSObject.Properties) {
    foreach ($side in 0, 1) {
        foreach ($text in $check.Value[$side]) {
            if ((& $checks[$check.Name] $text) -ne ($side -eq 0)) { "$($check.Name): $text" }
        }
    }
}
ConvertTo-Json @(@($wrong), $OscPolicy) -Depth 4"#;
    let dir = tempdir()?;
    let got = answers(pwsh(dir.path(), &tables, &format!("{policy}{script}"))?)?;
    assert_eq!(got[0], json!([]), "judged wrongly");
    let shipped = json!(setting(&["windows", "oscontrol"]));
    assert_eq!(
        got[1], shipped,
        "the built-in defaults and mios.toml differ"
    );
    let gates = "Test-MiosSourceAllowed $ctx.Request.RemoteEndPoint.Address
$reject = Test-MiosTypeText
$reject = Test-MiosKeyCombo
$argGate = Test-MiosLaunchRequest";
    has(server, &gates.lines().collect::<Vec<_>>())?;
    let evaluates = regex::Regex::new(r"(?mi)Invoke-Expression|^\s*iex\b")?;
    assert!(!evaluates.is_match(server));
    Ok(())
}

fn input_shims() -> Check {
    let folder = "usr/share/mios/windows";
    let paths = ["mios-pc-control.ps1", "mios-uia-dump.ps1"].map(|n| format!("{folder}/{n}"));
    let dir = tree(&[&paths[0], &paths[1]]);
    let program = dir.path().join(folder).join("mios-pc-control.exe");
    for (path, call, want) in [
        (
            &paths[0],
            "'type' 'two words' 'it''s' -Json",
            "type|-Json|two words|it's|",
        ),
        (
            &paths[1],
            "-ProcessId 5 -MaxDepth 3",
            "dump|-ProcessId|5|-MaxDepth|3|",
        ),
        (
            &paths[1],
            "-ForegroundWindow:$false",
            "dump|-ProcessId|0|-MaxDepth|15|--desktop|",
        ),
    ] {
        let script = format!("& \"$PSScriptRoot/{path}\" {call}\nexit $LASTEXITCODE");
        fs::remove_file(&program).ok();
        pwsh(dir.path(), &json!(null), &script)?.refused("missing")?;
        let stub = "#!/bin/sh\nprintf '%s|' \"$@\"\nexit 3\n";
        stand_in(program.parent().unwrap(), "mios-pc-control.exe", stub);
        let done = pwsh(dir.path(), &json!(null), &script)?.done()?;
        assert_eq!((done.code, &*done.out), (3, want), "{call}: {}", done.err);
        assert!(
            text(path).lines().count() < 40,
            "{path} is a full script again"
        );
        lacks(text(path), &["DllImport", "SendWait"])?;
    }
    let windows = setting(&["build", "native", "windows_only"]);
    assert!(windows
        .as_array()
        .unwrap()
        .contains(&"mios-pc-control".into()));
    Ok(())
}

fn unknown_input_action() -> Check {
    let dir = tempdir()?;
    stand_in(
        dir.path(),
        "wslpath",
        "#!/bin/sh\nprintf 'W:%s\\n' \"$2\"\n",
    );
    stand_in(dir.path(), "mios-windows", "#!/bin/sh\necho \"$@\"\n");
    let sent = miosd("mios-pc-control")
        .args(["dump", "it's"])
        .path_first(dir.path())
        .env("MIOS_OSCONTROL_EXECUTOR", "http://127.0.0.1:9")
        .ok()?;
    let sent: Vec<_> = sent.split_whitespace().collect();
    let want = "ps & 'W:/usr/share/mios/windows/mios-pc-control.ps1' -Action 'dump' 'it''s'";
    assert_eq!(sent.join(" "), want);
    Ok(())
}

fn login_credential() -> Check {
    let hash = format!("$6$fixturesalt${}", "A".repeat(86));
    let word = "fixture-stdin-\u{394}\u{3a9}-'-$-`-password";
    let layer = |text: &str| json!({"Path": text, "Tier": "user", "Text": text});
    let hashed = layer(&format!("[auth]\npassword_hash = '{hash}'\n"));
    let plain = layer(&format!("[identity]\ndefault_password = \"{word}\"\n"));
    let word_with_newline =
        layer("[identity]\ndefault_password = \"fixture-refused\\ncredential\"\n");
    let missing = "no login credential in any mios.toml layer";
    let calls = format!(
        "wsl.exe|-d fixture-primary --exec openssl passwd -6 -stdin|{word}
wsl.exe|-d fixture-legacy --exec openssl passwd -6 -stdin|{word}
podman|machine ssh fixture-primary -- openssl passwd -6 -stdin|{word}
"
    );
    let first = calls.split_inclusive('\n').next();
    // Settings layers or a password, the providers that fail, the value, else the error, the provider calls.
    let cases = json!([
        [[plain, hashed], "", {"Hash": "", "Plain": word}, null, ""],
        [[hashed, plain], "", {"Hash": hash, "Plain": ""}, null, ""],
        [[], "", null, missing, ""],
        [[layer("")], "", null, missing, ""],
        [[layer("[auth]\npassword_hash = 'not-a-hash'\n"), plain], "", null, "auth.password_hash", ""],
        [[layer("[auth]\npassword_hash = '$6$truncated'\n"), plain], "", null, "auth.password_hash", ""],
        [[word_with_newline, plain], "", null, "control characters", ""],
        [word, "", hash, null, first],
        [word, "wsl.exe", hash, null, calls],
        [word, "wsl.exe podman", null, "no credential was substituted", calls],
        [null, "", null, "identity.default_password", ""],
        ["", "", null, "identity.default_password", ""],
        ["fixture-refused\ncredential", "", null, "identity.default_password", ""],
        ["fixture-refused\0credential", "", null, "identity.default_password", ""],
    ]);
    let dir = tempdir()?;
    let provider = r#"#!/bin/sh
me=${0##*/}
printf '%s|%s|%s\n' "$me" "$*" "$(cat)" >>"$LOG"
case $FAIL in *"$me"*) exit 17 ;; esac
echo "$HASH"
"#;
    stand_in(dir.path(), "wsl.exe", provider);
    stand_in(dir.path(), "podman", provider);
    let script = r#"
Import-Module "$repo/automation/lib/MiOS.Toml.psm1" -DisableNameChecking
. ([scriptblock]::Create((Pull "$repo/build-mios.ps1" Resolve-MiosLoginCredential Get-PasswordHash)))
function Resolve-MiosTomlLayers { $script:ask }
Set-MiosTomlLayerProvider { $script:ask }
$BuilderDistro = 'fixture-primary'; $LegacyDistro = 'fixture-legacy'
$OutputEncoding = [Text.Encoding]::ASCII
$number = 0
$answers = foreach ($case in $in) {
    $script:ask, $env:FAIL, $null = $case
    $env:LOG = "$PSScriptRoot/$number.log"; $number++
    try { @{ value = $(if ($ask -is [array]) { Resolve-MiosLoginCredential } else { Get-PasswordHash -Plain $ask }) } }
    catch { @{ error = $_.Exception.Message } }
    if ($OutputEncoding.CodePage -ne 20127) { throw 'the output encoding was not put back' }
}
ConvertTo-Json @($answers) -Depth 4"#;
    let run = pwsh(dir.path(), &cases, script)?;
    let got = answers(run.path_first(dir.path()).env("HASH", &hash))?;
    let cases = cases.as_array().unwrap();
    assert_eq!(got.len(), cases.len());
    for (i, (case, got)) in cases.iter().zip(&got).enumerate() {
        assert_eq!(got["value"], case[2], "case {i}: {got}");
        if let Some(why) = case[3].as_str() {
            let said = got["error"].as_str().ok_or("no error")?;
            has(said, &[why])?;
            lacks(said, &[word, "fixture-refused"])?;
        }
        let log = fs::read_to_string(dir.path().join(format!("{i}.log")));
        assert_eq!(
            log.unwrap_or_default(),
            case[4],
            "provider calls of case {i}"
        );
    }
    Ok(())
}

fn settings_layers() -> Check {
    let dir = tempdir()?;
    let at = |name: &str| dir.path().join(name);
    write(&at("usr/share/mios/mios.toml"), "[ports]\nadmin = 1\n");
    write(
        &at("MiOS/usr/share/mios/mios.toml"),
        "[ports]\nplanted = 1\n",
    );
    let script = r#"
. ([scriptblock]::Create((Pull "$repo/build-mios.ps1" Resolve-MiosTomlLayers)))
$_MiosTomlCache = @{}
Resolve-MiosTomlLayers | ForEach-Object { $_.Text }"#;
    let seen = pwsh(dir.path(), &json!(null), script)?
        .env("SystemDrive", dir.path())
        .env("USERPROFILE", at("home"))
        .env("APPDATA", at("appdata"))
        .ok()?;
    assert_eq!(seen.trim(), "[ports]\nadmin = 1");
    Ok(())
}

fn ask_route() -> Check {
    let dir = tempdir()?;
    let at = |name: &str| dir.path().join(name);
    let installer = text("build-mios.ps1").replace("\r\n", "\n");
    let script = installer.split_once("    $askScript = @'\n");
    let script = script.and_then(|(_, rest)| rest.split_once("\n'@"));
    write(&at("mios-ask.ps1"), script.ok_or("no ask script")?.0);
    let resolver = r#"#!/bin/sh
[ "$*" = --emit=json ] || exit 9
cat "${0%/*}/out"
[ -z "$FAIL" ] || { echo fixture-private-key >&2; exit 17; }
"#;
    stand_in(dir.path(), "mios-resolver.exe", resolver);
    // What the real resolver makes of three layers.
    let mut real = native("mios-resolver").args(["--emit=json"]);
    let vendor = "[ai]
endpoint = 'http://127.0.0.1:${MIOS_PORTS_AGENT_PIPE}/v1'
agent_model = 'fixture-vendor'
model = 'fixture-backend'
key = 'fixture-private-key'
[ports]
stack_id = 1
agent_pipe = 8700
";
    for (tier, toml) in [
        ("VENDOR", vendor),
        ("HOST", "[ai]\nagent_model = 'fixture-host'\n"),
        ("USER", "[ai]\nagent_model = 'fixture-user'\n"),
    ] {
        write(&at(tier), toml);
        real = real
            .env(&format!("MIOS_{tier}_TOML"), at(tier))
            .env(&format!("MIOS_{tier}_TOML_D"), at("none"));
    }
    let real = real.env("MIOS_TOML_ROOT", dir.path()).ok()?;
    let door = "http://127.0.0.1:18700/v1";
    let chat = format!("{door}/chat/completions");
    let exports = |endpoint: &str, model: Option<&str>, key: &str| {
        json!({"exports": {"MIOS_AI_ENDPOINT": endpoint, "MIOS_AI_AGENT_MODEL": model, "MIOS_AI_MODEL": "fixture-backend", "MIOS_AI_KEY": key}}).to_string()
    };
    let at_endpoint = |endpoint| exports(endpoint, Some("fixture-agent"), "fixture-private-key");
    let good = at_endpoint(door);
    // The resolver's output (null: no resolver), the caller's environment, the request.
    let cases = json!([
        [good, {}, [chat, "fixture-agent", "Bearer fixture-private-key"]],
        [real, {}, [chat, "fixture-user", "Bearer fixture-private-key"]],
        [good, {"MIOS_AI_ENDPOINT": "https://fixture.invalid:19700/v1/", "MIOS_AI_GATEWAY_MODEL": "fixture-chosen", "MIOS_AI_KEY": "fixture-explicit-key"},
            ["https://fixture.invalid:19700/v1/chat/completions", "fixture-chosen", "Bearer fixture-explicit-key"]],
        [exports(door, None, "fixture-private-key"), {}, null],
        [exports(door, Some("fixture-agent"), "${MIOS_PRIVATE_KEY}"), {}, null],
        [at_endpoint("http://127.0.0.1:PLACEHOLDER/v1"), {}, null],
        [at_endpoint("https://name:fixture-private-key@example.invalid/v1"), {}, null],
        [at_endpoint("http://127.0.0.1/v1?key=fixture-private-key"), {}, null],
        [at_endpoint("file:///v1"), {}, null],
        ["invalid-json", {}, null],
        [good, {"FAIL": "1"}, null],
        [null, {"MIOS_AI_ENDPOINT": door, "MIOS_AI_GATEWAY_MODEL": "m", "MIOS_AI_KEY": "fixture-private-key"}, null],
    ]);
    let script = r#"
function Invoke-RestMethod {
    param($Method, $Uri, $Headers, $Body, $TimeoutSec, $ErrorAction)
    $global:sent = @($Uri, ($Body | ConvertFrom-Json).model, $Headers.Authorization)
    @{ choices = @(@{ message = @{ content = 'fixture-ok' } }) }
}
$answers = foreach ($case in $in) {
    $out, $settings, $null = $case
    Remove-Item Env:FAIL, Env:MIOS_AI_* -ErrorAction Ignore
    $env:MIOS_AI_MODEL = 'inherited-backend-must-not-route'
    $settings.PSObject.Properties | ForEach-Object { Set-Item "Env:$($_.Name)" $_.Value }
    if ($null -eq $out) { Remove-Item "$PSScriptRoot/mios-resolver.exe" }
    [IO.File]::WriteAllText("$PSScriptRoot/out", $out)
    $global:sent = $null
    $said = ''
    try { & "$PSScriptRoot/mios-ask.ps1" 'fixture question' *>&1 | ForEach-Object { $said += "$_" } }
    catch { $said += 'FAILED: ' + $_.Exception.Message }
    @{ sent = $sent; said = $said }
}
ConvertTo-Json @($answers) -Depth 4"#;
    let got = answers(pwsh(dir.path(), &cases, script)?)?;
    let cases = cases.as_array().unwrap();
    assert_eq!(got.len(), cases.len());
    for (case, got) in cases.iter().zip(&got) {
        assert_eq!(got["sent"], case[2], "{case}: {got}");
        let said = got["said"].as_str().unwrap();
        let start = ["fixture-ok", "FAILED: MiOS "][usize::from(case[2].is_null())];
        assert!(said.starts_with(start), "{case}: {got}");
        lacks(said, &["fixture-private-key", "fixture-explicit-key"])?;
    }
    Ok(())
}

fn private_render() -> Check {
    let library = bootstrap()?.join("field/autounattend/MiOS-Provision.lib.ps1");
    let dir = tempdir()?;
    let at = |name: &str| dir.path().join(name);
    let ps = |input: Value, script: &str| {
        let script = format!(". '{}'\n{script}", library.display());
        let mut run = pwsh(dir.path(), &input, &script)?.env("MIOS_BOOTSTRAP_BASE_TOML", "-");
        for tier in ["VENDOR", "HOST", "USER"] {
            let drop_ins = format!("{tier}.d");
            fs::create_dir_all(at(&drop_ins))?;
            run = run
                .env(&format!("MIOS_{tier}_TOML"), at(tier))
                .env(&format!("MIOS_{tier}_TOML_D"), at(&drop_ins));
        }
        Ok::<_, Box<dyn Error>>(run)
    };
    // Only the public template, or the library's own private file, may be replaced.
    let template = "__MIOS_PLACEHOLDER__\n";
    write(&at("template"), template);
    let seal = sha256(&at("template"))?;
    let target = at("output.env");
    let render = r#"
foreach ($text in 'fixture-first-value', 'fixture-revised-value') {
    Write-MiOSPrivateText -Path "$PSScriptRoot/output.env" -Text $text -PublicTemplateSha256 $in
}"#;
    for (before, after) in [
        ("fixture-existing-public", "fixture-existing-public"),
        (template, "fixture-revised-value"),
    ] {
        write(&target, before);
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644))?;
        let inode = fs::metadata(&target)?.ino();
        let done = ps(json!(seal), render)?.done()?;
        let (now, kept) = (fs::metadata(&target)?, before == after);
        assert_eq!(done.code != 0, kept, "{done:?}");
        assert_eq!(done.err.contains("template seal"), kept, "{done:?}");
        assert_eq!(fs::read_to_string(&target)?, after);
        assert_eq!(now.mode() & 0o777, if kept { 0o644 } else { 0o600 });
        assert!(!kept || now.ino() == inode, "the refused file was replaced");
        for file in fs::read_dir(dir.path())? {
            let name = file?.file_name();
            assert!(
                !name.to_string_lossy().starts_with(".mios-private-"),
                "{name:?} is left"
            );
        }
    }
    // A private projection replaces every credential of a fork, in the base and in an edition.
    let fork = r#"[identity]
username="fixture-fork-user"
default_password="""fixture-multiline
value"""
[autounattend]
autologon_enable=false
accounts=[{name="fixture-fork-account", password="fixture-fork-value"}]
[autounattend.service]
enable=false
[branding]
oem_manufacturer="fixture-base-brand"
[editions.fixture.identity]
username="fixture-edition-user"
default_password="fixture-edition-value"
[editions.fixture.autounattend]
autologon_enable=false
autologon_user="fixture-edition-user"
autologon_persistent=false
autologon_count=2
[editions.fixture.autounattend.service]
enable=true
svc_user="fixture-edition-service"
svc_password="fixture-edition-service-value"
[editions.fixture.field.sysrescue]
username="fixture-edition-rescue"
password="fixture-edition-rescue-value"
[editions.fixture.auth]
password_hash="$6$fixturesalt$fixturehashvalue"
[editions.fixture.branding]
oem_manufacturer="fixture-edition-brand"
"#;
    write(&at("VENDOR"), fork);
    let (user, word) = ("fixture-projected-user", "fixture-\u{3c0}-quoted-'#-value");
    let (rescue, rescue_word) = ("fixture-projected-rescue", "fixture-projected-rescue-value");
    let projection = json!({"schema": "mios-resolved-credentials/1", "accounts": [], "has_accounts": false, "scalars": {
        "identity.username": user, "identity.default_password": word, "autounattend.service.enable": "false",
        "field.sysrescue.username": rescue, "field.sysrescue.password": rescue_word}});
    write(&at("resolved.json"), &projection.to_string());
    fs::set_permissions(at("resolved.json"), fs::Permissions::from_mode(0o600))?;
    let resolve = r#"
$answers = foreach ($edition in $in) {
    $t = Read-MiosToml -Path $env:MIOS_VENDOR_TOML -ResolvedJson "$PSScriptRoot/resolved.json"
    $t = Apply-MiosEdition -T $t -Edition $edition 6>$null
    $c = Resolve-MiOSCredentials -Toml $t
    , @($c.username, $c.default_password, @($c.accounts | ForEach-Object { $_.name }), $c.autologon.password,
        $c.autologon.enable, $c.autologon.persistent, $c.autologon.count, [bool]$c.service.enable,
        (Get-Toml $t 'field.sysrescue.username'), (Get-Toml $t 'field.sysrescue.password'),
        $t.scalars.ContainsKey('auth.password_hash'), (Get-Toml $t 'branding.oem_manufacturer'))
}
ConvertTo-Json @($answers) -Depth 4"#;
    let got = answers(ps(json!(["", "fixture"]), resolve)?)?;
    let want = |brand| {
        json!([
            user,
            word,
            [user],
            word,
            true,
            true,
            9999999,
            false,
            rescue,
            rescue_word,
            false,
            brand
        ])
    };
    assert_eq!(
        got,
        [want("fixture-base-brand"), want("fixture-edition-brand")]
    );
    let bare = "Read-MiosToml -Path $env:MIOS_VENDOR_TOML | Out-Null";
    let bare = ps(json!(null), bare)?.refused("use private -ResolvedJson")?;
    lacks(&bare, &["fixture-multiline", "fixture-fork-value"])?;
    // Rendering the branding commands runs none of them.
    let branding = "[branding.windows]
enable=true
[branding]
living_wallpaper=true
living_wallpaper_mode=\"shader\"
";
    write(&at("VENDOR"), branding);
    let render = r#"
$t = Read-MiosToml -Path $env:MIOS_VENDOR_TOML -SingleFile
foreach ($name in 'New-Item', 'Invoke-WebRequest', 'Expand-Archive', 'Copy-Item', 'Start-Process') {
    Set-Item "function:global:$name" { throw 'forbidden host operation' }
}
ConvertTo-Json @(New-MiOSBrandingCommands -Toml $t)"#;
    let commands = answers(ps(json!(null), render)?)?;
    assert!(!commands.is_empty() && commands.iter().all(Value::is_string));
    lacks(&json!(commands).to_string(), &["forbidden host operation"])?;
    Ok(())
}

/// What a script reads beside itself is there: a missing reader is skipped quietly, and [colors] with it.
fn files_beside() -> Check {
    let beside = regex::Regex::new(r"Join-Path \$PSScriptRoot '(\.\.[^']+)'")?;
    let mut seen = 0;
    for script in files(r"^(automation|installation|tools|usr)/.*\.psm?1$") {
        let folder = Path::new(script).parent().unwrap();
        for (_, [rel]) in beside.captures_iter(text(script)).map(|c| c.extract()) {
            // A program is built, not tracked; a mios.toml is one of several places to look.
            let elsewhere = rel.ends_with(".exe") || rel.ends_with("mios.toml");
            let found = elsewhere || repo().join(folder).join(rel.replace('\\', "/")).exists();
            assert!(found, "{script}: {rel} names nothing");
            seen += 1;
        }
    }
    assert!(seen >= 7, "only {seen} paths found");
    Ok(())
}

/// The iGPU server takes the Radeon, else an Intel or Qualcomm GPU, by name wherever Vulkan lists it, and starts on no other.
fn igpu_device() -> Check {
    let script = r#"
$ast = [Management.Automation.Language.Parser]::ParseFile("$repo/usr/share/mios/windows/mios-igpu-server.ps1", [ref]$null, [ref]$null)
$pick = $ast.Find({ param($n) $n -is [Management.Automation.Language.IfStatementAst] -and $n.Extent.Text.StartsWith("if (`$Device -eq 'auto')") }, $true)
$pick = [scriptblock]::Create($pick.Extent.Text)
function Ok { }
function List { $listed }
$exe = $rpcExe = 'List'
ConvertTo-Json @(foreach ($case in $in) {
    $listed = $case[1]
    foreach ($Mode in 'Server', 'Rpc') { $Device = $case[0]; try { . $pick; $Device } catch { "$_".Split(';')[0] } }
})
"#;
    let none = "no AMD, Intel or Qualcomm Vulkan device found";
    #[rustfmt::skip]
    let cases = [
        ("auto", "Available devices:\n  Vulkan0: AMD Radeon(TM) Graphics (32143 MiB)\n  Vulkan1: NVIDIA GeForce RTX 4090 (24138 MiB)\n", "Vulkan0"),
        ("auto", "  Vulkan0: NVIDIA GeForce RTX 4090 (24138 MiB)\n  Vulkan1: AMD Radeon(TM) Graphics (32143 MiB)", "Vulkan1"),
        ("auto", "Vulkan0: NVIDIA RTX 4090\nVulkan1: Intel Graphics\nVulkan2: Radeon RX 780M (Vulkan)", "Vulkan2"),
        ("auto", "Vulkan0: NVIDIA RTX 4090\nVulkan1: Intel(R) UHD Graphics (16 MiB)", "Vulkan1"),
        ("auto", "  Vulkan0: NVIDIA RTX for AMD hosts\n", none),
        ("auto", "  Vulkan1: NVIDIA GeForce RTX 4090 (24138 MiB)\n", none),
        ("auto", "  Vulkan0: Unknown Virtual Adapter (Virtual)\n", none),
        ("auto", "", none),
        ("Vulkan0", "  Vulkan0: NVIDIA RTX 4090", "Vulkan0"),
    ];
    let listed = cases.map(|(asked, devices, _)| json!([asked, devices]));
    let got = answers(pwsh(tempdir()?.path(), &json!(listed), script)?)?;
    let want: Vec<_> = cases
        .iter()
        .flat_map(|c| [json!(c.2), json!(c.2)])
        .collect();
    assert_eq!(got, want);
    Ok(())
}

/// The wallpaper's address carries mios.toml [colors], and the shipped ones where nothing can be read.
fn wallpaper_colours() -> Check {
    let script = r#"
function global:Test-Path {
    if ("$args" -match 'HKLM|HKCU|Registry::') { return $false }
    Microsoft.PowerShell.Management\Test-Path @args
}
foreach ($n in 'New-Item', 'Get-ItemProperty', 'New-ItemProperty', 'Write-Host') { Set-Item "function:global:$n" {} }
function global:Set-ItemProperty { if ("$args" -match '^-Path:? HKLM:\S+ -Name:? WallpaperUrl') { $global:url = "$args" } }
$env:USERPROFILE = $PSScriptRoot
$script = "$repo/usr/share/mios/windows/Set-MiOSWallpaper.ps1"
if ($in.alone) { Copy-Item $script $PSScriptRoot; $script = "$PSScriptRoot/Set-MiOSWallpaper.ps1" }
& $script
ConvertTo-Json @($global:url)
"#;
    let colours = setting(&["colors"]).as_table().unwrap();
    let ansi = |i: usize| {
        let name = format!("ansi_{i}_");
        let (_, value) = colours.iter().find(|(k, _)| k.starts_with(&name)).unwrap();
        value.as_str().unwrap().trim_start_matches('#')
    };
    let shipped: Vec<_> = (0..16).map(|i| format!("a{i}={}&", ansi(i))).collect();
    for alone in [false, true] {
        let dir = tempdir()?;
        let own = "[colors]\nansi_3_yellow = \"#123456\"\n";
        write(&dir.path().join(".config/mios/mios.toml"), own);
        let url = answers(pwsh(dir.path(), &json!({"alone": alone}), script)?)?;
        let url = url[0].as_str().ok_or("no address was written")?;
        let mut want = shipped.clone();
        if !alone {
            want[3] = "a3=123456&".into();
        }
        has(url, &[&format!("living-wallpaper.html?{}", want.concat())])?;
    }
    let page = text("usr/share/mios/branding/living-wallpaper.html").replace(['\n', ' '], "");
    let own: Vec<_> = (0..16).map(|i| format!("\"{}\"", ansi(i))).collect();
    has(&page, &[&format!("varDEF=[{}];", own.join(","))])
}

/// A fetched installer has no folder of its own, so it fetches its settings reader too. It stops here once that is loaded.
fn fetched_entries() -> Check {
    let script = r#"
$env:MIOS_CACHE_BUSTED = $env:MIOS_GETMIOS_FILE_RELAUNCHED = '1'
$reader = [IO.File]::ReadAllText("$repo/automation/lib/MiOS.Toml.psm1")
ConvertTo-Json @(foreach ($name in 'Get-MiOS.ps1', 'build-mios.ps1') {
    foreach ($reply in $reader, 'not the reader') {
        function global:Invoke-RestMethod { param($Uri, $Headers) $global:asked = $Uri; $reply }
        $source = [IO.File]::ReadAllText("$repo/$name")
        $source = $source.Substring(0, $source.IndexOf('$script:_MiosTomlCache = @{}'))
        $asked = $null
        try { & ([scriptblock]::Create("$source`nGet-Command Get-MiosTomlValueFromLayers")) *> $null; $why = '' }
        catch { $why = "$_" }
        "$asked $((Get-Command Get-MiosTomlValue -ErrorAction Ignore).Source) $why".Trim()
        Remove-Module MiOS.Toml -ErrorAction Ignore
    }
})"#;
    let reader =
        "https://raw.githubusercontent.com/mios-developer/MiOS/main/automation/lib/MiOS.Toml.psm1";
    let dir = tempfile::tempdir()?;
    for seen in answers(pwsh(dir.path(), &json!(null), script)?)?.chunks(2) {
        assert_eq!(seen[0], format!("{reader} MiOS.Toml"));
        let refused = format!("{reader}  The MiOS settings reader could not be fetched.");
        assert_eq!(seen[1], refused);
    }
    Ok(())
}

/// These two stay PowerShell: mios-bootstrap's CI runs its byte mirrors of them on Windows.
fn web_entry() -> Check {
    let script = |name: &str| pwsh_file(&repo().join("tests").join(name));
    let trap = script("test_getmios_failure_diagnostics.ps1")?.ok()?;
    has(&trap, &["RESULT: PASS"])?;
    let entry = script("test_getmios_web_entry.ps1")?;
    let entry = entry.args(["-BootstrapRoot".into(), bootstrap()?]);
    has(&entry.ok()?, &["RESULT: PASS"])
}

const CASES: &[Case] = &[
    ("broker wraps the script", broker_wraps),
    ("broker output is plain text", broker_runs),
    ("OpenSSH needs its digest", openssh_release),
    ("v2v import runs no shell", v2v_import),
    ("one mios.toml reader", one_toml_reader),
    ("mios.toml values and layers", toml_values),
    ("profile copied as tracked", profile_install),
    ("desktop control policy", oscontrol_policy),
    ("input scripts only forward", input_shims),
    ("unknown input action", unknown_input_action),
    ("login hashed over stdin", login_credential),
    ("no shared settings layer", settings_layers),
    ("mios-ask front door", ask_route),
    ("private provisioning files", private_render),
    ("a fetched installer fetches its reader", fetched_entries),
    ("web entry and failure trap", web_entry),
    ("scripts find what they read", files_beside),
    ("wallpaper colours", wallpaper_colours),
    ("the iGPU server never takes an NVIDIA card", igpu_device),
];

const SSOT: &str = "usr/share/mios/mios.toml";
const WALLPAPER: &str = "usr/share/mios/windows/Set-MiOSWallpaper.ps1";
const LOW_POWER: &str = r"C:\Windows\Web\MiOS\MiOS-Wallpaper.exe
C:\Windows\Web\MiOS\MiOS-Wallpaper-Service.exe
C:\Windows\Web\MiOS\mios-wallpaperd.exe
C:\ProgramData\mios\igpu\bin\llama-server.exe
C:\ProgramData\mios\igpu\bin\rpc-server.exe
C:\ProgramData\mios\igpu\bin\ggml-rpc-server.exe";
const WEBVIEW: &str = r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\1.0\msedgewebview2.exe
C:\Program Files (x86)\Microsoft\EdgeWebView\Application\1.1\msedgewebview2.exe
C:\Program Files\Microsoft\EdgeWebView\Application\1.0\msedgewebview2.exe
C:\Users\person\AppData\Local\Microsoft\EdgeWebView\Application\2.0\msedgewebview2.exe";
/// The keys of [colors] in the order of the page's a0 to a15, bg and fg, with the script's own colors.
const COLORS: &str =
    "ansi_0_black 282262 ansi_1_red DC271B ansi_2_green 3E7765 ansi_3_yellow F35C15 \
    ansi_4_blue 1A407F ansi_5_magenta 734F39 ansi_6_cyan B7C9D7 ansi_7_white E7DFD3 \
    ansi_8_bright_black 948E8E ansi_9_bright_red FF6B5C ansi_10_bright_green 5FAA8E \
    ansi_11_bright_yellow FF8540 ansi_12_bright_blue 3D6BA8 ansi_13_bright_magenta 9D7660 \
    ansi_14_bright_cyan E0E0E0 ansi_15_bright_white FFFFFF bg 282262 fg E7DFD3";

/// The page's address with these [colors]; a color that is not in them is the script's own.
fn wallpaper_url(colors: &toml::Table, mode: &str) -> String {
    let words: Vec<&str> = COLORS.split_whitespace().collect();
    let pairs = words.chunks(2).enumerate().map(|(i, pair)| {
        let color = colors.get(pair[0]).map_or(pair[1], |c| c.as_str().unwrap());
        let slot = if i < 16 {
            format!("a{i}")
        } else {
            pair[0].into()
        };
        format!("{slot}={}", color.trim_start_matches('#'))
    });
    let query = pairs.collect::<Vec<_>>().join("&");
    format!("file:///C:/Windows/Web/MiOS/living-wallpaper.html?{query}{mode}")
}

const WALLPAPER_CASES: &[Case] = &[(
    "the wallpaper script writes the page's address from [colors] and asks for the low-power GPU",
    || {
        if !installed("pwsh") {
            return skip("PowerShell (pwsh) is not installed");
        }
        let one = |color: &str| format!("[colors]\nansi_0_black = \"{color}\"\n");
        let users = r"Registry::HKEY_USERS\.DEFAULT Registry::HKEY_USERS\S-1-5-21-1-1000";
        for (label, mode, query, colors, set) in [
            ("shipped", "auto", "", text(SSOT).to_string(), "webview"),
            ("no settings", "auto", "", String::new(), ""),
            ("dark", "dark", "&mode=dark", one("#112233"), "switched-off"),
            (
                "light",
                "light",
                "&mode=light",
                one("112233"),
                "webview broken-hive",
            ),
        ] {
            let dir = tree(&[
                WALLPAPER,
                "installation/mios-common.ps1",
                "automation/lib/MiOS.Toml.psm1",
            ]);
            if !colors.is_empty() {
                write(&dir.path().join(SSOT), &colors);
            }
            let fixture = repo()
                .join("src/mios-rs/mios-tests/src/windows_and_installer/powershell/wallpaper.ps1");
            let said = run("pwsh")
                .args(["-NoProfile", "-NonInteractive", "-File"])
                .args([&fixture])
                .args([
                    "-Tree",
                    dir.path().to_str().unwrap(),
                    "-Mode",
                    mode,
                    "-Set",
                    set,
                ])
                .limit(120)
                .ok()?;
            let mut writes: Vec<&str> = said.lines().filter(|l| l.starts_with("WRITE")).collect();

            let parsed: toml::Table = colors.parse()?;
            let none = toml::Table::new();
            let table = parsed
                .get("colors")
                .map_or(&none, |c| c.as_table().unwrap());
            let url = wallpaper_url(table, query);
            let mut wanted = vec![format!(
                r"WRITE|HKLM:\SOFTWARE\MiOS|WallpaperUrl|String|{url}"
            )];
            if !set.contains("switched-off") {
                wanted.push(r"WRITE|HKLM:\SOFTWARE\MiOS\Wallpaper|Enabled|DWord|1".into());
            }
            let hives = "HKCU:".split(' ').chain(users.split(' '));
            for hive in hives.filter(|h| !(set.contains("broken-hive") && h.ends_with("DEFAULT"))) {
                let webview = if set.contains("webview") { WEBVIEW } else { "" };
                for program in LOW_POWER.lines().chain(webview.lines()) {
                    let key = format!(r"{hive}\Software\Microsoft\DirectX\UserGpuPreferences");
                    wanted.push(format!("WRITE|{key}|{program}|String|GpuPreference=1;"));
                }
            }
            writes.sort_unstable();
            wanted.sort_unstable();
            assert_eq!(writes, wanted, "{label}:\n{said}");
        }
        Ok(())
    },
)];
#[test]
fn powershell() {
    table(CASES);
}

#[test]
fn wallpaper() {
    table(WALLPAPER_CASES);
}
