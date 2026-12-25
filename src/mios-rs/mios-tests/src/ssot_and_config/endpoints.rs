// AI-hint: Tests of where services and AI endpoints are read from, as one table of cases: one SearXNG port key and listener for every consumer, offloading by overlay, and MiOS AI's one entry point.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml, build-mios.ps1, usr/libexec/mios/mios-lan-status
use crate::support::*;
use regex::Regex;
use serde_json::{json, Value as Json};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::{Arc, Mutex},
    thread,
};
use toml::Value;

type Res<T> = Result<T, Box<dyn Error>>;
const SSOT: &str = "usr/share/mios/mios.toml";
const NAMES: [&str; 4] = [
    "MIOS_PORTS_SEARXNG",
    "MIOS_URLS_SEARXNG",
    "MIOS_SEARCH_ENDPOINT",
    "MIOS_GATEWAY_SEARXNG_URL",
];

/// A pattern, compiled once.
fn re(pattern: &str) -> Regex {
    static KNOWN: Mutex<BTreeMap<String, Regex>> = Mutex::new(BTreeMap::new());
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let new = || Regex::new(pattern).unwrap();
    known.entry(pattern.into()).or_insert_with(new).clone()
}
fn found(pattern: &str, text: &str) -> Vec<String> {
    let all = re(pattern);
    all.captures_iter(text)
        .map(|c| c.iter().skip(1).flatten().map(|m| m.as_str()).collect())
        .collect()
}
fn strings(value: &Value) -> Vec<&str> {
    match value {
        Value::Array(all) => all.iter().filter_map(Value::as_str).collect(),
        one => one.as_str().into_iter().collect(),
    }
}
fn searxng() -> u16 {
    setting(&["ports", "searxng"]).as_integer().unwrap() as u16
}
fn moved(port: u16) -> String {
    format!("[ports.categories.webtools]\nbase = {port}\n")
}
/// The shipped settings without a SearXNG port.
fn without_searxng() -> String {
    let text = text(SSOT).replacen("members = [\"searxng\", ", "members = [\"\", ", 1);
    let gone = re(r"(?m)^searxng\s*=\s*\d+.*\n").replace(&text, "");
    assert!(gone.len() < text.len() && text.contains("members = [\"\", \"crawl4ai\""));
    gone.into()
}

/// Vendor, host and user settings of their own, with no other layer read.
struct Layers(tempfile::TempDir);
impl Layers {
    fn new(vendor: &str, host: &str, user: &str) -> Layers {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("root").join(SSOT), vendor);
        write(&dir.path().join("host.toml"), host);
        write(&dir.path().join("user.toml"), user);
        fs::create_dir(dir.path().join("none.d")).unwrap();
        Layers(dir)
    }
    fn host(host: &str) -> Layers {
        Layers::new(text(SSOT), host, "")
    }
    fn at(&self, name: &str) -> String {
        self.0.path().join(name).to_str().unwrap().into()
    }
    fn on(&self, mut run: Run) -> Run {
        let vendor = format!("root/{SSOT}");
        for (name, at) in [
            ("MIOS_VENDOR_TOML", vendor.as_str()),
            ("MIOS_TOML", &vendor),
            ("MIOS_HOST_TOML", "host.toml"),
            ("MIOS_USER_TOML", "user.toml"),
            ("MIOS_VENDOR_TOML_D", "none.d"),
            ("MIOS_HOST_TOML_D", "none.d"),
            ("MIOS_USER_TOML_D", "none.d"),
        ] {
            run = run.env(name, self.at(at));
        }
        run.env("MIOS_RESOLVER_NATIVE", "0")
            .env("MIOS_DB_AUTHORITATIVE", "0")
    }
    fn python(&self, code: &str) -> Run {
        let paths = "import sys; sys.path[:0] = ['usr/lib/mios', 'usr/lib/mios/agent-pipe']\n";
        self.on(run("python3").args(["-c", &format!("{paths}{code}")]))
    }
    /// What the native resolver writes to install.env, also kept as that file.
    fn install_env(&self) -> Res<BTreeMap<String, String>> {
        let root = self.at("root");
        let env = self.on(native("mios-resolver").args(["--root", &root, "--emit=install-env"]));
        let env = env.ok()?;
        fs::write(self.at("install.env"), &env)?;
        let pairs = env.lines().filter_map(|line| line.split_once('='));
        Ok(pairs.map(|(k, v)| (k.into(), v.into())).collect())
    }
}

type Asked = Arc<Mutex<Vec<String>>>;
/// A loopback web server for the rest of the test run; it keeps every request.
fn serve(answer: impl Fn(&str) -> String + Send + 'static) -> (u16, Asked) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Asked::default();
    let log = asked.clone();
    thread::spawn(move || {
        for mut peer in listener.incoming().flatten() {
            let (mut request, mut part) = (String::new(), [0; 4096]);
            loop {
                let size = peer.read(&mut part).unwrap_or(0);
                request += &String::from_utf8_lossy(&part[..size]);
                let length = found(r"(?i)\r\ncontent-length: *(\d+)", &request);
                let body = length.first().map_or(0, |n| n.parse().unwrap());
                let whole = request.split_once("\r\n\r\n");
                if size == 0 || whole.is_some_and(|(_, sent)| sent.len() >= body) {
                    break;
                }
            }
            let body = answer(&request);
            log.lock().unwrap().push(request);
            let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close";
            write!(peer, "{head}\r\n\r\n{body}").ok();
        }
    });
    (port, asked)
}
fn search_engine() -> (u16, Asked) {
    let image = "http://example.invalid/i.png";
    let hit =
        json!({"title": "t", "url": "http://example.invalid/r", "content": "c", "img_src": image});
    serve(move |_| json!({ "results": [hit] }).to_string())
}

/// The search address `mios-owui-apply-websearch` gives a stand-in Open WebUI.
fn open_webui_search(layers: &Layers, set: Option<&str>) -> (i32, Json, String) {
    let blank =
        json!({"ENABLE_WEB_SEARCH": false, "WEB_SEARCH_ENGINE": "", "SEARXNG_QUERY_URL": ""});
    let web = Arc::new(Mutex::new(blank));
    let seen = web.clone();
    let (port, _) = serve(move |request| {
        if request.contains("/auths/signin") {
            return json!({"token": "t", "role": "admin"}).to_string();
        }
        let mut web = web.lock().unwrap();
        if request.contains(" /api/v1/retrieval/config/update ") {
            let sent = request.split_once("\r\n\r\n").unwrap().1;
            let sent: Json = serde_json::from_str(sent).unwrap();
            for (key, value) in sent["web"].as_object().unwrap() {
                web[key] = value.clone();
            }
        }
        json!({"web": *web}).to_string()
    });
    let account = "identity.email = 'operator@example.invalid'
identity.default_password = 'fixture'
owui.accounts.signin_secret = '/nonexistent/signin.env'";
    write(&layers.0.path().join("owui.d/owui.toml"), account);
    let run = layers.on(miosd("mios-owui-apply-websearch"));
    let run = run
        .env("MIOS_HOST_TOML_D", layers.at("owui.d"))
        .env("MIOS_URLS_OPEN_WEBUI", format!("http://127.0.0.1:{port}"));
    let given = set.into_iter();
    let run = given.fold(run, |run, set| run.env("MIOS_OWUI_SEARXNG_QUERY", set));
    let done = run.done().unwrap();
    let given = seen.lock().unwrap()["SEARXNG_QUERY_URL"].clone();
    (done.code, given, done.err)
}

fn gateway(layers: &Layers) -> Run {
    layers.python(
        "import types, runpy; sys.modules['smolagents'] = types.SimpleNamespace(Tool=object)
print(runpy.run_path('usr/lib/mios/gateway-agent/tool_registry.py')['searxng_url']())",
    )
}
fn web_search(layers: &Layers) -> Run {
    let args = ["-n", "1", "--timeout", "5", "probe"];
    layers.on(miosd("mios-web-search").args(args))
}
/// A verb with stand-ins for the desktop's own programs.
fn desktop(layers: &Layers, verb: &str) -> Run {
    let bin = layers.0.path().join("bin");
    stand_in(&bin, "mios-open-url", "#!/bin/sh\necho \"OPEN $*\"\n");
    stand_in(&bin, "mios-window", "#!/bin/sh\n");
    let verb = run("bash").args([format!("usr/libexec/mios/{verb}")]);
    let env = layers.at("install.env");
    let verb = verb.path_first(&bin).env("MIOS_PATHS_INSTALL_ENV", env);
    layers.on(verb)
}

/// `mios-lan-status` while these loopback ports are in use, with settings of the process.
fn lan_status(layers: &Layers, listening: &[u16], set: &[(&str, &str)]) -> Lan {
    let row = |port: &u16| format!("LISTEN 0 4096 127.0.0.1:{port} 0.0.0.0:*\n");
    let rows: String = listening.iter().map(row).collect();
    let bin = layers.0.path().join("bin");
    stand_in(&bin, "ss", &format!("#!/bin/sh\ncat <<E\n{rows}E\n"));
    let route = "1.1.1.1 via 192.0.2.1 dev eth0 src 192.0.2.10 uid 1000";
    stand_in(&bin, "ip", &format!("#!/bin/sh\necho '{route}'\n"));
    let run = desktop(layers, "mios-lan-status").env("MIOS_LAN_SETUP_PS1", repo().join(SETUP));
    let run = set
        .iter()
        .fold(run, |run, (name, value)| run.env(name, value));
    let done = run.done().unwrap();
    let lan = r"(?m)^\s+https?://<your-windows-LAN-ip>:(\d+/\s+\(\S+)\)$";
    let own = r"(?m)^\s+--\s+:(\d+)\s+searxng: loopback-only listener \(mios\.toml \[ports\]\.searxng\); direct LAN forwarding is unsupported$";
    let lan = found(lan, &done.out);
    let lan = lan.iter().map(|one| one.replace("/   (", " "));
    Lan {
        lan: lan.collect(),
        own: found(own, &done.out),
        done,
    }
}
/// The report, its LAN addresses as "port name", and the ports it calls loopback-only.
struct Lan {
    done: Done,
    lan: BTreeSet<String>,
    own: Vec<String>,
}

/// The generated and then baked SearXNG Quadlet and the baked worker unit, or what refused them.
fn baked(layers: &Layers) -> [Res<String>; 2] {
    let root = layers.0.path().join("root");
    let quadlets = "usr/share/containers/systemd";
    let unit = "usr/lib/systemd/system/hermes-worker.service";
    for file in files(r"^usr/lib/sysusers\.d/") {
        write(&root.join(file), text(file));
    }
    let program = |name: &str, args: &[&str]| {
        let run = native(name).args(args).args(["--root", &layers.at("root")]);
        layers.on(run).ok()
    };
    let bake = || program("mios-render-quadlets", &[]);
    let read = |file: &str| Ok(fs::read_to_string(root.join(file))?);
    fs::create_dir_all(root.join(quadlets)).unwrap();
    let container = program("mios-gen", &["pod-quadlets"]).and_then(|_| {
        for pod in ["mios-webtools.pod", "mios-ai.pod"] {
            let pod = read(&format!("{quadlets}/{pod}"))?;
            assert_eq!(unit_values(&pod, "Pod", "Network"), ["host"], "{pod}");
        }
        bake()?;
        read(&format!("{quadlets}/mios-searxng.container"))
    });
    fs::remove_dir_all(root.join(quadlets)).unwrap();
    write(&root.join(unit), text(unit));
    [container, bake().and_then(|_| read(unit))]
}

const SETUP: &str = "usr/libexec/mios/Setup-MiOSLanPortProxy.ps1";
const HEAL: &str = "usr/libexec/mios/Heal-MiOSLocalhostForwarding.ps1";
const SERVE: &str = "usr/share/mios/windows/mios-tailscale-serve.ps1";
const COMMON: &str = "installation/mios-common.ps1";

/// Runs a Windows script whole under stand-ins for elevation, netsh, the firewall, services, tasks and the web, and prints what it did.
const WINDOWS: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
namespace StandIn {
    public enum Role { Administrator }
    public sealed class Sid { public string Value { get { return "S-1-5-21-1-1-1-1001"; } } }
    public sealed class Identity {
        public static Identity GetCurrent() { return new Identity(); }
        public Sid User { get { return new Sid(); } }
    }
    public sealed class Principal {
        public static bool Admin;
        public Principal(Identity identity) {}
        public bool IsInRole(Role role) { return Admin; }
    }
}
'@
[StandIn.Principal]::Admin = (-not $env:NO_ADMIN)
$types = [psobject].Assembly.GetType('System.Management.Automation.TypeAccelerators')
$types::Add('Security.Principal.WindowsPrincipal', [StandIn.Principal])
$types::Add('Security.Principal.WindowsIdentity', [StandIn.Identity])
$types::Add('Security.Principal.WindowsBuiltInRole', [StandIn.Role])
$global:calls = [System.Collections.Generic.List[string]]::new()
$global:said = [System.Collections.Generic.List[string]]::new()
function global:Rec([string]$Name, [object[]]$A) {
    $global:calls.Add((@($Name) + @($A | ForEach-Object { if ($_ -is [array]) { $_ -join ',' } else { [string]$_ } })) -join ' ')
}
foreach ($n in 'Get-NetFirewallRule', 'New-NetFirewallRule', 'Set-NetFirewallRule', 'Remove-NetFirewallRule', 'Get-NetFirewallPortFilter',
               'Set-NetFirewallPortFilter', 'Get-NetFirewallAddressFilter', 'Set-Service', 'Start-Service', 'Get-ScheduledTask',
               'Register-ScheduledTask', 'Unregister-ScheduledTask', 'New-ScheduledTaskAction', 'New-ScheduledTaskPrincipal',
               'New-ScheduledTaskSettingsSet') {
    Set-Item "function:global:$n" ([scriptblock]::Create("Rec '$n' `$args"))
}
function global:New-ScheduledTaskTrigger { }
function global:New-ScheduledTask { [pscustomobject]@{ SecurityDescriptor = '' } }
function global:Start-Process {
    Rec 'Start-Process' $args
    if (@($args | ForEach-Object { $_ }) -contains '-EncodedCommand') { throw 'The operation was canceled by the user.' }
}
function global:netsh { Rec 'netsh' $args; $global:LASTEXITCODE = 0 }
function global:Get-Service { [pscustomobject]@{ Status = 'Running' } }
function global:Get-NetIPAddress { [pscustomobject]@{ IPAddress = '192.168.0.10'; InterfaceAlias = 'Ethernet' } }
function global:Invoke-WebRequest { Rec 'Invoke-WebRequest' $args; [pscustomobject]@{ StatusCode = 200 } }
function global:Write-Host { param([Parameter(Position = 0)]$Object, $ForegroundColor, [switch]$NoNewline) $global:said.Add([string]$Object) }
function global:Write-Warning { param([Parameter(Position = 0)][string]$Message) $global:said.Add("WARNING $Message") }
$bind = if ($env:PARAMS) { $env:PARAMS | ConvertFrom-Json -AsHashtable } else { @{} }
$err = ''
if ($env:PRELOAD) { . $env:PRELOAD }
try { & $env:SCRIPT @bind } catch { $err = [string]$_ }
[ordered]@{ calls = @($global:calls); said = @($global:said); err = $err } | ConvertTo-Json -Depth 4 -Compress
"#;

/// Lifts the dev VM's open ports and the Start menu's web links out of build-mios.ps1 and runs them.
const BOOTSTRAP: &str = r#"
$ErrorActionPreference = 'Stop'
$Src = $env:SCRIPT
$ast = [System.Management.Automation.Language.Parser]::ParseFile($Src, [ref]$null, [ref]$null)
$ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
    $n.Name -in 'Resolve-MiosTomlLayers', 'Get-MiosSsotPort' }, $false) | ForEach-Object { . ([scriptblock]::Create($_.Extent.Text)) }
function Get-Run([string]$From, [string]$To) {
    $a = $ast.Find({ param($n) $n -is [System.Management.Automation.Language.AssignmentStatementAst] -and $n.Left.Extent.Text -eq $From }, $true)
    $all = @($a.Parent.Statements); $i = [array]::IndexOf($all, $a); $j = $i
    while ($all[$j].Extent.Text -notmatch $To) { $j++ }
    [scriptblock]::Create(($all[$i..$j] | ForEach-Object { $_.Extent.Text }) -join "`n")
}
$script:_MiosTomlCache = @{}
Import-Module (Join-Path (Split-Path -Parent $Src) 'automation/lib/MiOS.Toml.psm1') -Force -DisableNameChecking
Set-MiosTomlLayerProvider { Resolve-MiosTomlLayers }
$script:said = @(); $script:links = @()
function Log-Warn { param($T) $script:said += $T }
function Log-Ok { }
function Write-Log { }
function Set-Content { param($Path, $Value, $Encoding, [switch]$Force)
    $script:links += [IO.Path]::GetFileNameWithoutExtension([string]$Path) + ' ' + (@($Value) -match '^URL=')[0] }
. (Get-Run '$_fwServicePorts' '^\$_fwPortsStr\s*=')
$servicesDir = 'services'
. (Get-Run '$_defaultPorts' '^foreach \(\$_w in')
[ordered]@{ ports = @($_fwPortsStr -split ' '); links = @($script:links); said = @($script:said) } | ConvertTo-Json -Compress
"#;

/// A shell program that notes each call; `wsl.exe` and `tailscale.exe` also answer.
/// The VM reports one port nobody serves, so no service of this machine is probed.
const STARTED: &str = r#"#!/bin/sh
n=${0##*/}
echo "$n $*" >> "$STARTED"
case "$n $*" in
  'wsl.exe --list --quiet') echo podman-MiOS-DEV ;;
  *'addr show eth0'*) echo '2: eth0    inet 192.0.2.10/24 brd 192.0.2.255 scope global eth0' ;;
  wsl.exe*) echo 'LISTEN 0 4096 0.0.0.0:1 0.0.0.0:*' ;;
  'tailscale.exe status --json') echo '{"Self":{"DNSName":"node.example.invalid."}}' ;;
  'tailscale.exe status') echo '100.64.0.1 node user linux -' ;;
esac
"#;
/// A scratch tree of the Windows scripts and the environment they run in.
struct Windows(tempfile::TempDir, Vec<(&'static str, String)>);
#[derive(Debug)]
struct Seen {
    calls: Vec<String>,
    said: Vec<String>,
    started: Vec<String>,
    err: String,
}
impl Windows {
    fn new(vendor: &str, user: &str) -> Res<Windows> {
        if !installed("pwsh") {
            skip("pwsh is not installed")?;
        }
        let reader = "automation/lib/MiOS.Toml.psm1";
        let dir = tree(&["build-mios.ps1", COMMON, reader, SETUP, HEAL, SERVE]);
        let at = dir.path();
        write(&at.join(SSOT), vendor);
        write(&at.join("home/.config/mios/mios.toml"), user);
        fs::create_dir_all(at.join("home/MiOS")).unwrap();
        for name in ["wsl.exe", "tailscale.exe", "netsh.exe", "pwsh.exe"] {
            stand_in(&at.join("bin"), name, STARTED);
        }
        Ok(Windows(dir, Vec::new()))
    }
    fn shipped() -> Res<Windows> {
        Windows::new(text(SSOT), "")
    }
    /// With a mios.toml reader that fails to load, or none at all.
    fn unreadable(missing: bool) -> Res<Windows> {
        let windows = Windows::shipped()?;
        let reader = windows.0.path().join(COMMON);
        write(&reader, "throw 'failed to load'\n");
        if missing {
            fs::remove_file(reader)?;
        }
        Ok(windows)
    }
    fn at(&self, name: &str) -> String {
        self.0.path().join(name).to_str().unwrap().into()
    }
    fn with(mut self, name: &'static str, value: impl ToString) -> Windows {
        self.1.push((name, value.to_string()));
        self
    }
    fn preloaded(self) -> Windows {
        let reader = self.at(COMMON);
        self.with("PRELOAD", reader)
    }
    fn pwsh(&self, code: &str, script: &str) -> Res<Json> {
        write(&self.0.path().join("harness.ps1"), code);
        // On an installed MiOS the scripts' last candidate is its own settings file: hide that.
        let hide = "mount -t tmpfs none /usr/share/mios && exec \"$@\"";
        let mut run = if Path::new("/usr/share/mios").exists() {
            run("unshare").args(["-rm", "--", "sh", "-c", hide, "sh"])
        } else {
            run("env")
        };
        run = run
            .args([
                "pwsh",
                "-NoProfile",
                "-NonInteractive",
                "-File",
                &self.at("harness.ps1"),
            ])
            .path_first(&self.0.path().join("bin"))
            .dir(self.0.path())
            .limit(180)
            .env("SCRIPT", self.at(script))
            .env("STARTED", self.at("started"))
            .env("SystemDrive", self.at(""))
            .env("MIOS_NO_COLOR", "1");
        for name in ["HOME", "USERPROFILE", "APPDATA", "ProgramData"] {
            run = run.env(name, self.at("home"));
        }
        for (name, value) in &self.1 {
            run = run.env(name, value);
        }
        let out = run.ok()?;
        let last = out.trim().lines().last().ok_or("no output")?;
        Ok(serde_json::from_str(last)?)
    }
    fn run(&self, script: &str) -> Res<Seen> {
        let got = self.pwsh(WINDOWS, script)?;
        let list = |key: &str| {
            let all: Vec<String> = serde_json::from_value(got[key].clone()).unwrap();
            let here = self.at("");
            all.iter().map(|s| s.replace(&here, "TREE/")).collect()
        };
        let started = fs::read_to_string(self.at("started")).unwrap_or_default();
        Ok(Seen {
            calls: list("calls"),
            said: list("said"),
            started: started.lines().map(Into::into).collect(),
            err: got["err"].as_str().unwrap().into(),
        })
    }
}
/// Copies of the texts that match.
fn those(all: &[String], wanted: impl Fn(&str) -> bool) -> Vec<String> {
    all.iter().filter(|one| wanted(one)).cloned().collect()
}
impl Seen {
    /// Each notice that SearXNG is not forwarded or served, by the port it names.
    fn notices(&self) -> Vec<String> {
        let skip = r"^\s+skip\s+searxng\s+:(\d+)\s+\(loopback-only listener, mios\.toml \[ports\]\.searxng; tailnet serve unsupported\)$";
        let setup = r"^\s+\[\*\] (?:Firewall: no SearXNG LAN rule|portproxy: SearXNG is not forwarded) -- direct LAN forwarding is unsupported \(loopback-only listener on mios\.toml \[ports\]\.searxng, port (\d+)\)$";
        let all = |s: &String| found(&format!("{skip}|{setup}"), s);
        self.said.iter().flat_map(all).collect()
    }
    fn called(&self, pattern: &str) -> Vec<String> {
        found(&format!("(?m){pattern}"), &self.calls.join("\n"))
    }
    /// The calls without the ones that name this port.
    fn others(&self, port: u16) -> Vec<String> {
        let named = re(&format!(r"\b{port}\b"));
        those(&self.calls, |call| !named.is_match(call))
    }
    /// The services the tailnet script went through, without its SearXNG notice.
    fn services(&self) -> Vec<String> {
        those(&self.said, |line| line.contains("(not listening)"))
    }
    /// What it changed in the tailnet's serve table.
    fn served(&self) -> Vec<String> {
        those(&self.started, |s| {
            s.contains(" serve ") && !s.contains(" serve status")
        })
    }
    /// How often it says that the SearXNG port is missing.
    fn unresolved(&self) -> usize {
        let missing = "[ports].searxng does not resolve";
        those(&self.said, |line| line.contains(missing)).len()
    }
    fn warned(&self) -> bool {
        self.said.iter().any(|line| line.starts_with("WARNING"))
    }
}
const FORWARDS: &str =
    r"^netsh interface portproxy add v4tov4 listenaddress=0\.0\.0\.0 listenport=(\d+) ";
const RULES: &str = r"^New-NetFirewallRule -DisplayName MiOS - \S+ \((\d+)/tcp\) ";
const DELETES: &str =
    r"^netsh interface portproxy delete v4tov4 listenaddress=0\.0\.0\.0 listenport=(\d+)$";
/// Setup forwards and opens SearXNG nowhere: it only removes what an earlier release added.
fn never_forwarded(seen: &Seen, port: u16) {
    let named = re(&format!(r"(?i)searx|\b{port}\b"));
    for call in seen.calls.iter().filter(|c| named.is_match(c)) {
        let undo = "^(Remove-NetFirewallRule|netsh interface portproxy delete) ";
        assert!(re(undo).is_match(call), "{call}");
    }
}

/// Where a line claims a SearXNG address of its own: (line, rule).
fn stale(path: &str, text: &str) -> Vec<(usize, &'static str)> {
    const NAME: &str = r"(?:MIOS_PORTS?_SEARXNG|MIOS_URLS_SEARXNG|MIOS_SEARXNG_(?:PORT|URL)|MIOS_SEARCH_ENDPOINT|MIOS_GATEWAY_SEARXNG_URL)";
    let fallback = format!(
        r#"\$\{{{NAME}:-[^}}]|\.get\(\s*["']{NAME}["']\s*,|\b{NAME}\b.*?\b\d{{4,5}}\b|Key\s*=\s*'searxng'\s*;\s*Default\s*="#
    );
    let rules = [
        ("port fallback", fallback.as_str()),
        (
            "container name as host",
            r"mios-searxng:\d|//mios-searxng\b",
        ),
        ("bridge route", r"host\.containers\.internal"),
        ("host maps", r"(?i)host maps\s*\d+\s*->\s*\d+"),
        (
            "port literal",
            r#"\b(?i:searxng|port)["']?\s*=\s*\d{2,5}\b|\b\d{2,5}\s+searxng\b"#,
        ),
        (
            "wildcard bind",
            r"\b0\.0\.0\.0\b|\[::\]|(?:BIND_ADDRESS|GRANIAN_HOST)\s*=",
        ),
        (
            "retired drop-in",
            r"10-mios-dev-host-network\.conf|mios-searxng\.container\.d\b",
        ),
        ("retired port", r"\b(?:8888|8899)\b"),
    ]
    .map(|(name, rule)| (name, re(rule)));
    // A loopback bind, or the container-internal key the SSOT declares.
    let allowed = re(
        r#"(?i:searxng_internal)["'\s=:]+8888\b|(?:BIND_ADDRESS|GRANIAN_HOST)\s*=\s*["']?(?:127\.0\.0\.1\b|localhost\b|\$\{MIOS_NETWORK_LOOPBACK\b)"#,
    );
    // A line that only removes an old listener or drop-in.
    let cleanup = re(
        r"^(?:sudo\s+)?rm\s+-f\s+\S+$|^&\s*netsh\s+interface\s+portproxy\s+delete\s+v4tov4\s+listenaddress=0\.0\.0\.0\s+listenport=\$\w+(?:\s+2>&1\s*\|\s*Out-Null)?$",
    );
    let (mut section, mut seed, mut paragraph, mut all) = ("", false, false, Vec::new());
    let mut tests = false;
    let lines: Vec<&str> = text.lines().collect();
    for (at, line) in lines.iter().map(|line| line.trim()).enumerate() {
        // A Rust file's own tests, up to the end of that module.
        let opens = |next: &&str| line == "#[cfg(test)]" && next.contains("mod ");
        tests = (tests && lines[at] != "}") || lines.get(at + 1).is_some_and(opens);
        if tests {
            continue;
        }
        if line.starts_with('[') {
            section = line;
        }
        // The settings page carries mios.toml itself, which is read under its own name.
        seed = (seed || line.contains("id=\"ms-seed\"")) && !line.contains("</script>");
        let named = |line: &str| line.to_ascii_lowercase().contains("searx");
        if path.ends_with(".md") && (at == 0 || lines[at - 1].trim().is_empty()) {
            let whole = lines[at..].iter().take_while(|l| !l.trim().is_empty());
            paragraph = whole.into_iter().any(|l| named(l));
        }
        let about = named(line);
        let search = line.contains("/search?q=");
        if seed || !(about || paragraph || search || line.contains(NAMES[2])) {
            continue;
        }
        let clean = cleanup.is_match(line);
        let own_port = path == SSOT && section == "[ports]";
        let rest = allowed.replace_all(line, "");
        for (rule, _) in rules.iter().filter(|(_, r)| r.is_match(&rest)) {
            if match *rule {
                "port fallback" | "container name as host" => true,
                "bridge route" => about || search,
                "port literal" => about && !own_port,
                // mios.toml names the retired ports to ban them.
                "retired port" => about && path != SSOT,
                "retired drop-in" => (about || paragraph) && !clean,
                _ => about && !clean,
            } {
                all.push((at + 1, *rule));
            }
        }
    }
    all
}

/// Settings by their path, `a/b/c`, each with its values.
type Flat = BTreeMap<String, Vec<String>>;
fn flatten(path: String, value: &Value, all: &mut Flat) {
    let under = |key: &str| format!("{path}{}{key}", if path.is_empty() { "" } else { "/" });
    match value {
        Value::Table(table) => {
            for (key, value) in table {
                flatten(under(key), value, all);
            }
        }
        Value::Array(list) if list.iter().any(Value::is_table) => {
            for (at, value) in list.iter().enumerate() {
                flatten(under(&at.to_string()), value, all);
            }
        }
        Value::Array(list) => {
            all.insert(path, list.iter().map(plain).collect());
        }
        one => {
            all.insert(path, vec![plain(one)]);
        }
    }
}
fn plain(value: &Value) -> String {
    value.as_str().map_or_else(|| value.to_string(), Into::into)
}
fn flat() -> Flat {
    let mut all = Flat::new();
    flatten(String::new(), &Value::Table(settings().clone()), &mut all);
    all
}
/// The settings with one more value, put before the others of that path.
fn planted(data: &Flat, path: &str, value: &str) -> Flat {
    let mut data = data.clone();
    data.entry(path.into()).or_default().insert(0, value.into());
    data
}
/// The settings `start/NAME end`: each name with the first value there.
fn at<'a>(data: &'a Flat, start: &str, end: &str) -> Vec<(&'a str, &'a str)> {
    let under = data
        .range(start.to_owned()..)
        .map(|(path, all)| (path.strip_prefix(start), all));
    let under = under.take_while(|(rest, _)| rest.is_some());
    let named = under.filter_map(|(rest, all)| {
        let name = rest?.strip_suffix(end).filter(|name| !name.contains('/'))?;
        Some((name, all.first()?.as_str()))
    });
    named.collect()
}
fn set_of(data: &Flat, path: &str) -> BTreeSet<String> {
    data[path].iter().cloned().collect()
}

/// The `[ports]` keys a text names, by variable or by number.
fn ports_in(text: &str, data: &Flat) -> BTreeSet<String> {
    let named = found(r"MIOS_PORTS?_([A-Z0-9_]+)", text);
    let numbers = found(r"\b(\d{4,5})\b", text);
    let ports = at(data, "ports/", "").into_iter();
    let ports = ports.filter(|(key, port)| {
        named.contains(&key.to_uppercase()) || numbers.iter().any(|number| number == port)
    });
    ports.map(|(key, _)| key.into()).collect()
}

const PIPE_LISTENS: &str = "units/mios-agent-pipe.socket/Socket/ListenStream";
const LANES: &str = "ports/categories/inference/members";
fn pipe_ports(data: &Flat) -> BTreeSet<String> {
    ports_in(&data[PIPE_LISTENS].join(" "), data)
}
/// Every `[ports]` key mios.toml addresses as a `/v1` API.
fn ai_apis(data: &Flat) -> BTreeSet<String> {
    let api = r"https?://[^/\s]+:\$\{MIOS_PORTS_([A-Z0-9_]+)(?::-\d+)?\}/v1";
    let urls = data
        .values()
        .flatten()
        .filter(|value| value.contains("}/v1"));
    let keys: Vec<_> = urls.flat_map(|url| found(api, url)).collect();
    keys.iter().map(|key| key.to_lowercase()).collect()
}

/// Whatever else answers for agent-pipe.
fn second_doors(data: &Flat) -> Vec<String> {
    let (pipe, mut out) = (pipe_ports(data), Vec::new());
    // What starts a program or opens a port; a client names no port here.
    let starts = ["Exec", "PublishPort", "PodmanArgs", "Listen"];
    for (path, values) in data {
        let (part, last) = (path.split('/').next(), path.rsplit('/').next().unwrap());
        let unit = ["units", "containers", "pods"].map(Some).contains(&part);
        let own = path.starts_with("units/mios-agent-pipe.");
        let opens = unit && !own && starts.iter().any(|start| last.starts_with(start));
        if opens && !pipe.is_disjoint(&ports_in(&values.join(" "), data)) {
            out.push(format!("{path} leads to agent-pipe"));
        }
    }
    for address in &data[PIPE_LISTENS] {
        if !address.starts_with('/') && !address.starts_with("${MIOS_NETWORK_LOOPBACK") {
            out.push(format!("agent-pipe listens beyond this machine: {address}"));
        }
    }
    let open = set_of(data, "firewall/open_ports");
    if pipe.iter().any(|p| p != "agent_pipe" && open.contains(p)) {
        out.push("the firewall opens agent-pipe's internal listener".into());
    }
    let mut behind = &ai_apis(data) - &set_of(data, LANES);
    behind.remove("agent_pipe");
    let open = &open | &set_of(data, "firewall/windows/expose");
    let opened = &open & &behind;
    out.extend(
        opened
            .iter()
            .map(|port| format!("the firewall opens {port}, behind MiOS AI")),
    );
    let mut to_pipe = Vec::new();
    for (name, port) in at(data, "tailscale/serve/routes/", "/upstream") {
        if behind.contains(port) || port == "agent_pipe" {
            out.push(format!("route {name} publishes {port}, behind MiOS AI"));
        }
        if pipe.contains(port) {
            to_pipe.push(name);
        }
    }
    let login = |name| data.get(&format!("tailscale/serve/routes/{name}/require_auth"));
    if to_pipe.len() != 1 || login(to_pipe[0]).is_none_or(|on| on != &["true"]) {
        out.push(format!(
            "agent-pipe is published once, with a login, not by {to_pipe:?}"
        ));
    }
    if !to_pipe.contains(&&*data["tailscale/services/ai/routes"][0]) {
        out.push("the tailnet name ai is not MiOS AI".into());
    }
    out
}

const PORTAL_QML: &str = "usr/share/mios/quickshell/PortalData.qml";
/// Where programs and people are told which address MiOS AI has.
const CLIENTS: [&str; 11] = [
    ".env.mios",
    "etc/profile.d/50-mios.sh",
    "automation/build-mios.sh",
    "etc/skel/.config/aichat/config.yaml",
    "etc/mios/kb.conf.toml",
    "etc/mios/ai/config.json",
    "usr/share/mios/api/chat.example.json",
    "usr/share/mios/api/chat.local.example.json",
    PORTAL_QML,
    "installation/mios-install.ps1",
    "installation/mios-install.sh",
];
/// Docs may name other AI servers, never another port of MiOS.
const DOCS: [&str; 3] = [
    "usr/share/doc/mios/reference/api.md",
    "usr/share/doc/mios/guides/install.md",
    "usr/share/mios/cookbooks/local-rag-day0.md",
];

/// Every place that shows people another address for MiOS AI; `added` is text put at the end of one file.
fn second_addresses(data: &Flat, added: (&str, &str)) -> Vec<String> {
    let read = |path: &str| text(path).to_owned() + if path == added.0 { added.1 } else { "" };
    let (all, mut out) = (&ai_apis(data) | &pipe_ports(data), Vec::new());
    let hidden = |key: &str| key != "agent_pipe" && all.contains(key);
    for (name, port) in at(data, "desktop/launchers/", "/port_key") {
        if hidden(port) {
            out.push(format!("launcher {name}"));
        }
    }
    for name in &data["desktop/start_menu/publish"] {
        let port = data.get(&format!("desktop/start_menu/{name}_port_key"));
        if hidden(port.map_or(name, |port| &port[0])) {
            out.push(format!("Start menu {name}"));
        }
    }
    for script in ["build-mios.ps1", SERVE] {
        let keys = r"Key='(\w+)';\s+Name=|Get-PortFromSsot 'MIOS_PORTS_\w+' '(\w+)'";
        // The Portal's own listener is served there, and shown as the Portal.
        let keys = those(&found(keys, &read(script)), |key| {
            hidden(key) && key != "portal_tailnet"
        });
        out.extend(keys.iter().map(|key| format!("{script}: {key}")));
    }
    let hide = set_of(data, "portal/home/hide_apps");
    for (name, port) in at(data, "tailscale/serve/routes/", "/upstream") {
        if all.contains(port) && !hide.contains(name) && !hide.contains(port) {
            out.push(format!("Portal app {name}"));
        }
    }
    for lane in &set_of(data, "portal/home/lanes") - &set_of(data, LANES) {
        if lane != "agent_pipe" {
            out.push(format!("Portal AI model {lane}"));
        }
    }
    let cards = data
        .iter()
        .filter(|(path, _)| path.starts_with("settings_page/cards/"));
    for key in cards
        .filter(|(path, _)| path.ends_with("/keys"))
        .flat_map(|card| card.1)
    {
        let value = data.get(&key.replace('.', "/"));
        if key != "ai.endpoint" && value == Some(&data["ai/endpoint"]) {
            out.push(format!("settings card for the address: {key}"));
        }
    }
    let manifests = files(r"^usr/share/mios/ai/v1/[^/]+\.json$").into_iter();
    for path in manifests
        .filter(|path| !path.ends_with("/metadata.json"))
        .chain(CLIENTS)
    {
        let text = read(path);
        let urls: String = text.lines().filter(|line| line.contains("/v1")).collect();
        // A copied default also drifts when somebody moves the listener.
        let copied = r#"(?:127\.0\.0\.1:|localhost:)\d+|["']\d{1,5}["']|\|\|\s*\d+\b"#;
        if path == PORTAL_QML && re(copied).is_match(&text) {
            out.push(format!("{path}: literal Portal port"));
        }
        let named =
            r"(?:localhost|127\.0\.0\.1):(\d{4,5})/v1|MIOS_PORTS_([A-Z0-9_]+)(?::-\d+)?\}/v1";
        let own = |key: &str| key == "AGENT_PIPE" || key == data["ports/agent_pipe"][0];
        let wrong = those(&found(named, &urls), |key| !own(key));
        out.extend(wrong.iter().map(|key| format!("{path}: {key}")));
    }
    for doc in DOCS {
        let named = r":(?:<\[ports\]\.|\$\{MIOS_PORTS_)(\w+)[^\s/]*/v1";
        let wrong = those(&found(named, &read(doc)), |key| {
            key.to_lowercase() != "agent_pipe"
        });
        out.extend(wrong.iter().map(|key| format!("{doc}: {key}")));
    }
    out
}

/// Sections of `[generation.walk].mostly_dead_sections` without a reason, and `[ai]` names a program reads that the walk leaves out.
fn walk_gaps(data: &Flat, read: &BTreeSet<String>) -> Vec<String> {
    let reason =
        |section: &str| data.get(&format!("generation/walk/mostly_dead_reasons/{section}"));
    let dead = &data["generation/walk/mostly_dead_sections"];
    let mut out = those(dead, |s| {
        reason(s).is_none_or(|why| why[0].trim().is_empty())
    });
    let mut keep = set_of(data, "generation/walk/emit_keep");
    keep.extend(set_of(data, "generation/walk/emit_exempt/names"));
    let names = at(data, "ai/", "").into_iter();
    let names = names.map(|(key, _)| format!("MIOS_AI_{}", key.to_uppercase()));
    out.extend(names.filter(|name| read.contains(name) && !keep.contains(name)));
    out
}

fn resolvers() -> Check {
    let port = searxng();
    let shape = setting(&["ports", "categories"]).as_table().unwrap();
    let place = |c: &Value| {
        strings(c.get("members")?)
            .iter()
            .position(|m| *m == "searxng")
    };
    let owners: Vec<_> = shape
        .values()
        .filter_map(|c| Some((c, place(c)?)))
        .collect();
    let [(owner, place)] = owners[..] else {
        return Err("SearXNG is in one category".into());
    };
    let stride = owner.get("stride").map_or(1, |s| s.as_integer().unwrap());
    let derived = owner["base"].as_integer().unwrap() + place as i64 * stride;
    assert_eq!(derived, port as i64, "the flat value is the category's");

    let local = |port: u16| {
        let url = format!("http://localhost:{port}");
        [port.to_string(), url.clone(), format!("{url}/"), url].map(Some)
    };
    let layer = |url: &str, search: &str, own: &str| {
        format!(
            "urls.searxng = '{url}'\nsearch.endpoint = '{search}'\ngateway.searxng_url = '{own}'\n"
        )
    };
    let (stack, blank) = ("ports.stack_id = 1", layer("", "", ""));
    let given = ["http://a:9443/u", "http://a:9443/s/", "http://a:9443"];
    let kept = [&port.to_string(), given[0], given[1], given[2]].map(|v| Some(v.to_owned()));
    for (vendor, host, user, want) in [
        (text(SSOT), "", "".into(), local(port)),
        (text(SSOT), &moved(18830), "".into(), local(18830)),
        (text(SSOT), "ports.searxng = 18831", "".into(), local(port)),
        (text(SSOT), stack, "".into(), local(port + 10000)),
        (text(SSOT), "", layer(given[0], given[1], given[2]), kept),
        (text(SSOT), "", blank, local(port)),
        (&without_searxng(), "", "".into(), [None, None, None, None]),
    ] {
        let layers = Layers::new(vendor, host, &user);
        let native = layers.install_env()?;
        let native = NAMES.map(|name| native.get(name).cloned());
        assert_eq!(native, want, "native resolver: {host}{user}");
        let python = layers.python(&format!(
            "import json, mios_toml
def one(name):
    try: return mios_toml.resolved_export(name)
    except KeyError: return None
print(json.dumps([one(name) for name in {NAMES:?}]))"
        ));
        let python: Vec<Option<String>> = serde_json::from_str(&python.ok()?)?;
        assert_eq!(python, want, "Python resolver: {host}{user}");
    }
    Ok(())
}

fn offload() -> Check {
    let names = [
        "AI_ENDPOINT",
        "SEARCH_ENDPOINT",
        "URLS_SEARXNG",
        "URLS_FORGE",
    ];
    let overlay = |host: &str| {
        let url = format!("http://{host}:8");
        format!("ai.endpoint = '{url}700/v1'\nsearch.endpoint = '{url}800/'\nurls.searxng = '{url}800'\n")
    };
    let blade = "blade-01.mesh.mios.local";
    for (layer, host) in [
        (String::new(), "localhost"),
        ("ai.endpoint = ''".into(), "localhost"),
        (overlay("localhost"), "localhost"),
        (overlay("10.42.0.7"), "10.42.0.7"),
        (overlay(blade), blade),
    ] {
        let layers = Layers::host(&layer);
        let native = layers.install_env()?;
        let merged = layers.python(
            "import json, mios_toml; d = mios_toml.load_merged()
print(json.dumps([d['ai']['endpoint'], d['search']['endpoint'], d['urls']['searxng'], d['urls']['forge']]))",
        );
        let merged: Vec<String> = serde_json::from_str(&merged.ok()?)?;
        // What the overlay does not name stays here.
        for (at, host) in [host, host, host, "localhost"].into_iter().enumerate() {
            for value in [&native[&format!("MIOS_{}", names[at])], &merged[at]] {
                assert!(
                    value.starts_with(&format!("http://{host}:")),
                    "{layer}: {value}"
                );
            }
        }
    }
    Ok(())
}

fn units() -> Check {
    let port = searxng();
    for (host, port) in [
        ("", port),
        (&moved(18830), 18830),
        ("ports.searxng = 18831", port),
        ("ports.stack_id = 1", port + 10000),
    ] {
        let [container, worker] = baked(&Layers::host(host));
        let container = container?;
        let line = |key: &str| unit_values(&container, "Container", key);
        for want in [
            &format!("GRANIAN_PORT={port}"),
            "GRANIAN_HOST=127.0.0.1",
            &format!("SEARXNG_BIND_ADDRESS=127.0.0.1:{port}"),
            &format!("BIND_ADDRESS=127.0.0.1:{port}"),
            &format!("SEARXNG_BASE_URL=http://localhost:{port}/"),
        ] {
            assert!(line("Environment").contains(&want), "{want}: {container}");
        }
        let link = format!("io.podman_desktop.openInBrowser=http://localhost:{port}/");
        assert!(line("Label").contains(&link.as_str()), "{container}");
        assert_eq!(line("Pod"), ["mios-webtools.pod"]);
        lacks(&container, &["${MIOS_PORTS_SEARXNG", "PublishPort"])?;
        let want = format!("SEARXNG_URL=http://127.0.0.1:{port}");
        assert!(unit_values(&worker?, "Service", "Environment").contains(&want.as_str()));
    }
    for refused in baked(&Layers::new(&without_searxng(), "", "")) {
        has(&refused.unwrap_err().to_string(), &["MIOS_PORTS_SEARXNG"])?;
    }
    let webui = ["containers", "mios-open-webui", "Container", "Pod"];
    assert_eq!(setting(&webui).as_str(), Some("mios-ai.pod"));
    assert!(strings(setting(&["firewall", "open_ports"])).contains(&"searxng"));
    lacks(
        text("usr/lib/systemd/system/mios-firewall-ports.service"),
        &["MIOS_PORTS_SEARXNG"],
    )?;
    // What calls SearXNG on the host's loopback has no network of its own.
    let private =
        r"PrivateNetwork=(yes|true)|NetworkNamespacePath=|JoinsNamespaceOf=|IPAddressDeny=any";
    let dir =
        r"^usr/lib/systemd/system/(hermes-worker\.service|mios-gateway-agent\.service\.d/.*)$";
    assert!(files(dir).len() > 1);
    for unit in files(dir) {
        assert!(!re(private).is_match(text(unit)), "{unit}");
    }
    Ok(())
}

fn consumers() -> Check {
    let (free, asked) = search_engine();
    let port = searxng();
    for (host, port) in [(String::new(), port), (moved(free), free)] {
        let layers = Layers::host(&host);
        let (url, env) = (format!("http://localhost:{port}"), layers.install_env()?);
        assert_eq!(gateway(&layers).ok()?.trim(), url);
        let given = open_webui_search(&layers, None);
        assert_eq!(
            (given.0, given.1),
            (0, json!(format!("{url}/search?q=<query>")))
        );
        let opened = desktop(&layers, "mios-launch").args(["searxng"]);
        let opened = opened.env(NAMES[1], &env[NAMES[1]]).ok()?;
        assert_eq!(opened.trim(), format!("OPEN {url}"));
        for name in &NAMES[..2] {
            let apps = desktop(&layers, "mios-apps").args(["--json", "--filter", "searxng"]);
            has(
                &apps.env(name, &env[*name]).ok()?,
                &[&format!("mios-open-url {url}\"")],
            )?;
        }
    }
    let layers = Layers::host(&moved(free));
    layers.install_env()?;
    let reply: Json = serde_json::from_str(&web_search(&layers).ok()?)?;
    assert_eq!(reply["success"], true);
    let shown = desktop(&layers, "mios-show-image").args(["probe"]).ok()?;
    has(
        &shown,
        &[
            &format!("http://localhost:{free}"),
            "OPEN http://example.invalid/i.png",
        ],
    )?;
    let asked = asked.lock().unwrap();
    has(
        &asked[0],
        &["GET /search?", &format!("ost: localhost:{free}\r\n")],
    )?;
    has(&asked[1], &["GET /search?q=probe&", "categories=images"])
}

fn portal_port() -> Check {
    for (vendor, host, want) in [
        (text(SSOT), String::new(), Some(searxng().to_string())),
        (text(SSOT), moved(18830), Some("18830".into())),
        (&without_searxng(), String::new(), None),
    ] {
        let code = "import asyncio
from mios_pipe.routing import portal_proxy
async def asked(request, port, *a, **k): print(port)
portal_proxy.proxy_http = asked
asyncio.run(portal_proxy.proxy_search(None))";
        let done = Layers::new(vendor, &host, "").python(code).done()?;
        if done.err.contains("No module named 'httpx'") {
            return skip("python3 has no httpx");
        }
        assert_eq!(done.out.trim().lines().last(), want.as_deref(), "{done:?}");
        assert!(want.is_some() || done.err.contains("MIOS_PORTS_SEARXNG does not resolve"));
    }
    Ok(())
}

fn given_addresses() -> Check {
    let (port, asked) = search_engine();
    let explicit = format!("http://127.0.0.1:{port}/explicit");
    let search = "http://s.example.internal/search?q=<query>";
    let user = format!(
        "urls.searxng = '{explicit}'\nsearch.endpoint = 'http://s.example.internal/'
gateway.searxng_url = 'http://g.example.internal:9443'"
    );
    let layers = Layers::new(text(SSOT), "", &user);
    let own = gateway(&layers).ok()?;
    assert_eq!(own.trim(), "http://g.example.internal:9443");
    web_search(&layers).ok()?;
    assert_eq!(open_webui_search(&layers, None).1, search);
    let layers = Layers::new(text(SSOT), &moved(port), "urls.searxng = ''");
    web_search(&layers).env(NAMES[1], &explicit).ok()?;
    web_search(&layers).env(NAMES[1], "").ok()?;
    let asked = asked.lock().unwrap();
    let paths: Vec<_> = asked.iter().map(|a| a.split('?').next().unwrap()).collect();
    assert_eq!(
        paths,
        [
            "GET /explicit/search",
            "GET /explicit/search",
            "GET /search"
        ]
    );
    assert_eq!(open_webui_search(&layers, Some(search)).1, search);
    let own = format!("http://localhost:{port}/search?q=<query>");
    assert_eq!(open_webui_search(&layers, Some("")).1, own);
    Ok(())
}

fn missing_port() -> Check {
    let layers = Layers::new(&without_searxng(), "", "");
    layers.install_env()?;
    gateway(&layers).refused("MIOS_GATEWAY_SEARXNG_URL does not resolve")?;
    let done = web_search(&layers).done()?;
    let reply: Json = serde_json::from_str(&done.out)?;
    assert_eq!((done.code, &reply["success"]), (1, &json!(false)));
    has(
        reply["error"].as_str().unwrap(),
        &["MIOS_URLS_SEARXNG does not resolve"],
    )?;
    let (code, given, said) = open_webui_search(&layers, None);
    assert_eq!((code, given), (1, json!("")));
    has(&said, &["MIOS_SEARCH_ENDPOINT"])?;
    let refused = desktop(&layers, "mios-launch")
        .args(["searxng"])
        .refused(NAMES[1])?;
    lacks(&refused, &["OPEN"])?;
    let image = desktop(&layers, "mios-show-image").args(["probe"]).done()?;
    assert_eq!(image.code, 78);
    has(&image.err, &["MIOS_URLS_SEARXNG is unresolved"])?;
    if ["/usr/lib/mios/mios_toml.py", "/etc/mios/install.env"]
        .iter()
        .any(|p| Path::new(p).exists())
    {
        return skip("mios-apps would read this installed MiOS");
    }
    let apps = desktop(&layers, "mios-apps")
        .args(["--json", "--filter", "searxng"])
        .done()?;
    assert_eq!(apps.code, 0);
    lacks(&apps.out, &["mios-open-url"])?;
    has(&apps.err, &["MIOS_URLS_SEARXNG is unresolved"])
}

fn lan_report() -> Check {
    let default = searxng();
    let forge = setting(&["ports", "forge_http"]).as_integer().unwrap() as u16;
    let forge_only = BTreeSet::from([format!("{forge} forge_http")]);
    let settled = |host: &str, vendor: &str| -> Res<Layers> {
        let layers = Layers::new(vendor, host, "");
        layers.install_env()?;
        Ok(layers)
    };
    let set = [(NAMES[0], "18840")];
    // The process wins over install.env.
    for (host, set, want) in [
        (String::new(), &set[..0], default),
        (moved(18830), &set[..0], 18830),
        (moved(18830), &set, 18840),
    ] {
        let seen = lan_status(&settled(&host, text(SSOT))?, &[want, default, forge], set);
        assert_eq!((seen.done.code, seen.own), (0, vec![want.to_string()]));
        assert_eq!(seen.lan, forge_only);
        lacks(&seen.done.err, &["searxng"])?;
    }
    let bare = [
        ("MIOS_PATHS_INSTALL_ENV", "/nonexistent"),
        ("MIOS_FIREWALL_WINDOWS_EXPOSE", "forge_http"),
        ("MIOS_PORTS_FORGE_HTTP", &forge.to_string()),
    ];
    for set in [&bare[..0], &bare] {
        let seen = lan_status(&settled("", &without_searxng())?, &[default, forge], set);
        assert_eq!(
            (seen.done.code, seen.own.len(), seen.lan),
            (0, 0, forge_only.clone())
        );
        has(&seen.done.err, &["[ports].searxng does not resolve"])?;
    }
    Ok(())
}

fn windows_setup() -> Check {
    let port = searxng();
    let shipped = Windows::shipped()?.run(SETUP)?;
    assert_eq!(shipped.notices(), [port.to_string(), port.to_string()]);
    never_forwarded(&shipped, port);
    assert!(shipped.called(DELETES).contains(&port.to_string()));
    let rule = format!("Remove-NetFirewallRule -DisplayName MiOS - searxng ({port}/tcp) ");
    let calls = shipped.calls.join("\n");
    has(&calls, &[&rule])?;
    lacks(&calls, &["portproxy add v4tov6"])?;
    assert!(
        !shipped.warned() && shipped.unresolved() == 0,
        "{shipped:?}"
    );
    let again = Windows::shipped()?.with(NAMES[0], port).run(SETUP)?;
    assert_eq!(again.calls, shipped.calls);
    let forwards = shipped.called(FORWARDS);
    assert!(
        !forwards.is_empty() && forwards == shipped.called(RULES),
        "{shipped:?}"
    );
    // mios-lan-status lists the same ports, and points at this script.
    let layers = Layers::host("");
    layers.install_env()?;
    let listening: Vec<u16> = forwards.iter().map(|p| p.parse().unwrap()).collect();
    let status = lan_status(&layers, &listening, &[]);
    let listed = status
        .lan
        .iter()
        .map(|one| one.split(' ').next().unwrap().to_owned());
    assert_eq!(
        BTreeSet::from_iter(listed),
        BTreeSet::from_iter(forwards.clone())
    );
    let how = "as yourself (not as Administrator)";
    has(
        &status.done.out,
        &["Setup-MiOSLanPortProxy.ps1\"", how, "never searxng"],
    )?;
    // With the operator's own token nothing changes: Windows is asked, and here it declines.
    let seen = Windows::shipped()?.with("NO_ADMIN", 1).run(SETUP)?;
    let warned = |s: &String| s.starts_with("  [!] Windows host exposure: ");
    assert!(
        seen.err.is_empty() && seen.said.iter().any(warned),
        "{seen:?}"
    );
    let changes = r"^((?:New|Set|Remove)-NetFirewallRule |(?:Register|Unregister)-ScheduledTask |netsh interface portproxy (?:add|set|delete) |Start-Process .*Setup-MiOS)";
    assert_eq!(seen.called(changes), [""; 0]);

    let line = re(r"(?m)^(searxng\s*=\s*)\d+").replace(text(SSOT), "${1}18830");
    let base = re(r"(?s)(\[ports\.categories\.webtools\].*?\nbase\s*=\s*)\d+");
    let seen = Windows::new(&base.replace(&line, "${1}18830"), "")?.run(SETUP)?;
    assert_eq!(
        (seen.err.as_str(), seen.notices()),
        ("", vec!["18830".to_owned(); 2])
    );
    never_forwarded(&seen, 18830);
    let seen = Windows::new(&without_searxng(), "")?.run(SETUP)?;
    assert!(
        seen.err.is_empty() && seen.notices().is_empty() && seen.unresolved() == 2,
        "{seen:?}"
    );
    assert_eq!(
        (seen.called(FORWARDS), seen.called(RULES)),
        (forwards.clone(), forwards)
    );
    assert_eq!(seen.calls, seen.others(port), "nothing stands in for it");
    lacks(&seen.calls.join("\n"), &["searxng"])
}

fn windows_heal() -> Check {
    let port = searxng();
    // Its last act is to wait for a key, which no console here gives.
    let healed = |windows: &Windows, port: u16| -> Res<Seen> {
        let seen = windows.run(HEAL)?;
        has(&seen.err, &["ReadKey"])?;
        assert!(seen.started.is_empty() && !seen.warned(), "{seen:?}");
        assert_eq!(seen.called("^(Start-Process)"), [""; 0]);
        assert!(seen.called(DELETES).contains(&port.to_string()), "{seen:?}");
        let probe = format!("Invoke-WebRequest -Uri http://localhost:{port}/ ");
        has(&seen.calls.join("\n"), &[&probe])?;
        Ok(seen)
    };
    let shipped = healed(&Windows::shipped()?, port)?;
    assert_eq!(
        healed(&Windows::shipped()?.preloaded(), port)?.calls,
        shipped.calls
    );
    let seen = Windows::shipped()?.with("NO_ADMIN", 1).run(HEAL)?;
    let relaunch = format!("Start-Process -FilePath pwsh.exe -ArgumentList -NoProfile,-ExecutionPolicy,Bypass,-File,TREE/{HEAL} -Verb RunAs");
    assert_eq!((seen.calls, seen.err), (vec![relaunch], String::new()));
    let moved = || Windows::new(text(SSOT), "[ports]\nsearxng = 18830\n");
    for windows in [moved()?, moved()?.preloaded()] {
        let seen = healed(&windows, 18830)?;
        assert_eq!(seen.others(18830), shipped.others(port));
    }
    let gone = || Windows::new(&without_searxng(), "");
    for windows in [
        gone()?,
        gone()?.preloaded(),
        Windows::unreadable(false)?,
        Windows::unreadable(true)?,
    ] {
        let seen = windows.run(HEAL)?;
        assert!(
            seen.err.contains("ReadKey") && seen.unresolved() == 1,
            "{seen:?}"
        );
        assert_eq!(
            seen.calls,
            shipped.others(port),
            "every other port is healed as before"
        );
    }
    Ok(())
}

fn windows_tailnet() -> Check {
    let own = searxng().to_string();
    let shipped = Windows::shipped()?.run(SERVE)?;
    assert!(
        shipped.err.is_empty() && shipped.calls.is_empty() && !shipped.warned(),
        "{shipped:?}"
    );
    assert!(
        shipped.services().len() > 5 && !shipped.served().is_empty(),
        "{shipped:?}"
    );
    let others = |s: &str| !s.starts_with("tailscale.exe ") && !s.starts_with("wsl.exe ");
    assert_eq!(those(&shipped.started, others), [""; 0]);
    let moved = "[ports]\nsearxng = 18830\n";
    let gone = || Windows::new(&without_searxng(), "");
    // A layer or variable moves the notice, and leaves every other service and route as it was.
    for (windows, want) in [
        (Windows::shipped()?, Some(&*own)),
        (Windows::shipped()?.preloaded(), Some(&*own)),
        (Windows::shipped()?.with(NAMES[0], &own), Some(&*own)),
        (Windows::shipped()?.with(NAMES[0], 18830), Some("18830")),
        (Windows::new(text(SSOT), moved)?, Some("18830")),
        (gone()?, None),
        (gone()?.preloaded(), None),
        (Windows::unreadable(false)?, None),
        (Windows::unreadable(true)?, None),
    ] {
        let seen = windows.run(SERVE)?;
        assert_eq!(seen.notices(), Vec::from_iter(want), "{seen:?}");
        assert_eq!(seen.unresolved(), usize::from(want.is_none()));
        // Without the reader the script knows no route.
        let read = fs::read_to_string(windows.at(COMMON)).is_ok_and(|now| now == text(COMMON));
        assert_eq!(seen.served(), if read { shipped.served() } else { vec![] });
        let services = shipped.services();
        let left = those(&seen.services(), |line| {
            read || services.iter().any(|s| s == line)
        });
        assert_eq!(left, services);
    }
    let named = re(&format!(r"[=:]{own}\b"));
    assert!(!shipped.served().iter().any(|s| named.is_match(s)));
    // A route it added earlier is turned off when mios.toml has none, not when mios.toml is unread.
    for (windows, off) in [(Windows::shipped()?, 1), (Windows::unreadable(true)?, 0)] {
        let owned = "{\"tcp:18850:\": \"tcp://127.0.0.1:18850\"}";
        let ledger = "home/MiOS/tailscale-serve-owned.json";
        write(&windows.0.path().join(ledger), owned);
        let seen = windows.run(SERVE)?;
        let gone = those(&seen.started, |s| s.contains(" serve --tcp=18850 off"));
        assert_eq!(gone.len(), off, "{seen:?}");
    }
    let dry = Windows::shipped()?
        .with("PARAMS", "{\"DryRun\": true}")
        .run(SERVE)?;
    assert_eq!(
        (dry.err.as_str(), dry.notices(), dry.served()),
        ("", vec![own], vec![])
    );
    let bad = Windows::shipped()?
        .with("PARAMS", "{\"Method\": \"bogus\"}")
        .run(SERVE)?;
    assert!(bad.started.is_empty() && bad.calls.is_empty() && dry.calls.is_empty());
    has(&bad.err, &["parameter 'Method'", "ValidateSet"])
}

fn windows_bootstrap() -> Check {
    let lifted = |vendor: &str| Windows::new(vendor, "")?.pwsh(BOOTSTRAP, "build-mios.ps1");
    let list = |seen: &Json, key: &str| -> Vec<String> {
        serde_json::from_value(seen[key].clone()).unwrap()
    };
    let (shipped, gone) = (lifted(text(SSOT))?, lifted(&without_searxng())?);
    let port = searxng().to_string();
    let link = format!("MiOS Search (SearXNG) URL=http://localhost:{port}/");
    for (key, own) in [("ports", &port), ("links", &link)] {
        let mut all = list(&shipped, key);
        assert!(all.len() > 5 && all.contains(own), "{all:?}");
        all.retain(|one| one != own);
        assert_eq!(list(&gone, key), all, "every other one stays");
    }
    let named = |seen, step: &str| {
        let missing = "[ports].searxng does not resolve";
        list(seen, "said")
            .iter()
            .any(|s| s.starts_with(step) && s.contains(missing))
    };
    for step in ["dev VM firewalld:", "MiOS Services:"] {
        assert!(named(&gone, step) && !named(&shipped, step), "{gone}");
    }
    // A param() after a statement is a call of a command named param.
    let check = "foreach ($p in $args) { $e = $null; $a = [System.Management.Automation.Language.Parser]::ParseFile($p, [ref]$null, [ref]$e)
$c = @($a.FindAll({ param($n) $n -is [System.Management.Automation.Language.CommandAst] -and $n.GetCommandName() -eq 'param' }, $true))
\"$($e.Count) $($c.Count) $([bool]$a.ParamBlock)\" }";
    let windows = Windows::shipped()?;
    let at = |name: &str| windows.0.path().join(name);
    write(&at("check.ps1"), check);
    write(
        &at("late.ps1"),
        "Set-StrictMode -Version Latest\nparam([switch]$Off)\n",
    );
    let scripts = [
        "check.ps1",
        SETUP,
        HEAL,
        SERVE,
        "build-mios.ps1",
        "late.ps1",
    ]
    .map(at);
    let out = run("pwsh")
        .args(["-NoProfile", "-File"])
        .args(scripts)
        .ok()?;
    let want = [
        "0 0 False",
        "0 0 False",
        "0 0 True",
        "0 0 True",
        "0 1 False",
    ];
    assert_eq!(out.lines().collect::<Vec<_>>(), want);
    Ok(())
}

fn own_addresses() -> Check {
    let script = text("build-mios.ps1").replace("\r\n", "\n");
    lacks(
        &script,
        &["GRANIAN_HOST=", "GRANIAN_PORT=", "BIND_ADDRESS="],
    )?;
    let named = r"(?mi)^.*(?:searx.*\b\d{4,5}\b|\b\d{4,5}\b.*searx).*$";
    assert!(!re(named).is_match(&script), "a SearXNG line has a port");
    let old = "/etc/containers/systemd/mios-searxng.container.d/10-mios-dev-host-network.conf";
    has(&script, &[&format!("rm -f {old}\n")])?;
    // Within a block of a file no line looks like this.
    for (file, from, to, never) in [
        (
            script.as_str(),
            "for svc_pair in \\\n",
            "; do\n",
            "mios-searxng",
        ),
        (
            &script,
            "<<'CFGLOCAL'\n",
            "\nCFGLOCAL\n",
            r"(?m)^\s*(tools|web_search):",
        ),
        (
            text("usr/share/mios/searxng/settings.yml"),
            "\nserver:\n",
            "\n\n",
            r"(?m)^\s+(base_url|port|bind_address):",
        ),
        (
            text("usr/share/mios/hermes/config.yaml"),
            "  web_search:\n",
            "\n\n",
            "base_url",
        ),
    ] {
        let rest = file.split_once(from).ok_or(from)?.1;
        assert!(
            !re(never).is_match(rest.split(to).next().unwrap()),
            "{never}"
        );
    }
    lacks(
        text("usr/share/mios/configurator/mios.html"),
        &[&format!(":{}", searxng())],
    )?;
    let launcher = setting(&["desktop", "launchers", "mios-svc-searxng"]);
    assert_eq!(launcher["port_key"].as_str(), Some("searxng"));
    assert!(!re(r"\b\d{4,5}\b").is_match(launcher["ai_hint"].as_str().unwrap()));
    Ok(())
}

/// By rule, lines that must be found; the last group must not be. Each line is a path and its text.
const PLANTED: [(&str, &str); 9] = [
    (
        "port fallback",
        r#"x "GRANIAN_PORT=${MIOS_PORTS_SEARXNG:-8800}"
x.py _portal_port("MIOS_PORTS_SEARXNG", "searxng", 8800)
x.py os.environ.get("MIOS_SEARCH_ENDPOINT", here)
x.ps1 $x = $env:MIOS_PORTS_SEARXNG; if (-not $x) { $x = 8800 }
x.ps1     @{ Key = 'searxng'; Default = 8800 },
x.ps1 Get-PortFromSsot 'MIOS_PORTS_SEARXNG' 'searxng' 8800
x.rs ssot.require("MIOS_URLS_SEARXNG").unwrap_or("http://localhost:8800");"#,
    ),
    (
        "container name as host",
        r#"x.yaml     base_url: http://mios-searxng:8080
x.md Point Hermes at http://mios-searxng instead.
x.html <script>const searx = 'http://mios-searxng:8080';</script>"#,
    ),
    (
        "bridge route",
        r#"x PROBE_LIST="http://host.containers.internal:8800"  # searxng"#,
    ),
    (
        "host maps",
        "x.toml searxng            = 8800     # SearXNG (host maps 8800->8888)",
    ),
    (
        "port literal",
        r#"usr/share/mios/mios.toml [network]\nsearxng = 8800
other.toml [ports]\nsearxng = 8800
usr/share/mios/mios.toml destination = "searxng", port = 8801
x SERVICES=("8801 searxng")"#,
    ),
    (
        "wildcard bind",
        r#"x.md SearXNG listens on 0.0.0.0 for the LAN.
x.md   searxng: BIND_ADDRESS=[::]:${MIOS_PORTS_SEARXNG}
x.md   searxng: GRANIAN_HOST=:: binds every address.
x SEARXNG_BIND_ADDRESS=192.168.1.5:8080
x & netsh interface portproxy add v4tov4 listenaddress=0.0.0.0 listenport=$_searxngPort"#,
    ),
    (
        "retired drop-in",
        r#"x rm -f a; echo Network=host > /etc/containers/systemd/mios-searxng.container.d/x.conf
x.md The dev VM writes the 10-mios-dev-host-network.conf drop-in\nfor mios-searxng too."#,
    ),
    (
        "retired port",
        "build-mios.ps1     base_url: http://localhost:8888  # searxng\nx.md SearXNG answers on 8899.",
    ),
    (
        "",
        r#"usr/share/mios/mios.toml [ports]\nsearxng = 8800
x cockpit_internal = 9090 # host maps 8110->9090
x "GRANIAN_PORT=${MIOS_PORTS_SEARXNG}"
x { source = "hermes", destination = "searxng", port_key = "searxng", protocol = "tcp" },
x $_searxngPort = Get-MiosSsotPort -Key 'searxng'
x [ -n "${MIOS_URLS_SEARXNG:-}" ]
x Environment=SEARXNG_URL=http://${MIOS_NETWORK_LOOPBACK:-127.0.0.1}:${MIOS_PORTS_SEARXNG}
x Get-PortFromSsot 'MIOS_PORTS_SEARXNG' 'searxng'
x if ($searxngPort -lt 1 -or $searxngPort -gt 65535) {
x sudo rm -f /etc/containers/systemd/mios-searxng.container.d/10-mios-dev-host-network.conf
x & netsh interface portproxy delete v4tov4 listenaddress=0.0.0.0 listenport=$_searxngPort 2>&1 | Out-Null
x "SEARXNG_BIND_ADDRESS=127.0.0.1:${MIOS_PORTS_SEARXNG}",
x "SEARXNG_BIND_ADDRESS=${MIOS_NETWORK_LOOPBACK:-127.0.0.1}:${MIOS_PORTS_SEARXNG}",
x.rs let base = ssot.require("MIOS_URLS_SEARXNG")?;"#,
    ),
];
fn stale_addresses() -> Check {
    for (rule, lines) in PLANTED {
        for line in lines.lines() {
            let (path, planted) = line.split_once(' ').unwrap();
            let hits = stale(path, &planted.replace("\\n", "\n"));
            let right = if rule.is_empty() {
                hits.is_empty()
            } else {
                hits.iter().any(|h| h.1 == rule)
            };
            assert!(right, "{rule}: {line}: {hits:?}");
        }
    }
    // Left out: tests, the task history, and what is generated from mios.toml.
    let skip = re(
        r"(^|/)tests?/|(^|/)test[_-][^/]*$|_test\.rs$|^src/mios-rs/mios-tests/|^tasks\.jsonl$|^automation/lib/globals\.|^(automation|tools)/manifest\.json$|^\.devloop/|^usr/share/mios/(ai/v1|reference|k3s-workloads)/|^usr/share/doc/mios/reference/",
    );
    let named = run("git")
        .args(["grep", "-liE", "searx|MIOS_SEARCH_ENDPOINT|/search\\?q="])
        .ok()?;
    let read: Vec<_> = named.lines().filter(|path| !skip.is_match(path)).collect();
    let root = "usr/share/doc/mios/manual/root.md";
    for path in [
        SSOT,
        "build-mios.ps1",
        HEAL,
        SERVE,
        "usr/libexec/mios/mios-lan-status",
        root,
    ] {
        assert!(read.contains(&path), "{path} is not read");
    }
    let hits = |path: &&str| -> Vec<String> {
        stale(path, text(path))
            .iter()
            .map(|hit| format!("{path}:{hit:?}"))
            .collect()
    };
    assert_eq!(read.iter().flat_map(hits).collect::<Vec<_>>(), [""; 0]);
    Ok(())
}

fn url_names() -> Check {
    let table = settings()["urls"].as_table().unwrap().iter();
    let urls: Vec<_> = table
        .filter_map(|(key, v)| Some((key.as_str(), v.as_str()?)))
        .collect();
    let own = |key: &str| format!("MIOS_URLS_{}", key.to_uppercase());
    let old = |key: &str| format!("MIOS_{}_URL", key.to_uppercase());
    let names: Vec<_> = urls
        .iter()
        .flat_map(|(key, _)| [own(key), old(key)])
        .collect();
    // Left out: docs, tests, history, and what is generated from mios.toml or writes these names.
    let skip = re(
        r"^(usr/share/doc/|usr/share/mios/(reference/|mios\.toml|configurator/mios\.html|(names\.generated|referenced_names)\.txt)|automation/(lib/globals\.|manifest\.json)|tools/(manifest\.json|test_)|docs/|tasks\.jsonl|ROADMAP\.md|ADR\.md|tests/|src/mios-rs/mios-tests/|tools/native/(mios-resolver/|mios-gen/src/(env_snapshot|render)\.rs)|usr/lib/mios/mios_toml\.py)",
    );
    let names = format!("MIOS_AI_ENDPOINT|{}", names.join("|"));
    let grep = run("git").args(["grep", "-owE", &names]).ok()?;
    let mut readers = BTreeMap::<&str, BTreeSet<&str>>::new();
    for (path, name) in grep.lines().filter_map(|line| line.rsplit_once(':')) {
        if !skip.is_match(path) {
            readers.entry(name).or_default().insert(path);
        }
    }
    let read = |name: String| readers.contains_key(name.as_str());
    assert!(readers["MIOS_AI_ENDPOINT"].len() > 5);
    for (key, value) in &urls {
        // The older name is a setting of its own where the address is taken from it.
        let taken = *value == format!("${{{}}}", old(key));
        assert!(taken || re("^https?://").is_match(value), "{key} = {value}");
        assert!(
            taken || !read(own(key)) || !read(old(key)),
            "{key} has two names"
        );
        // An address between services belongs to no page.
        assert!(
            !["pgvector", "llm_light", "hermes", "crawl_service"].contains(key),
            "{key}"
        );
    }
    for key in ["searxng", "forge"] {
        assert!(read(own(key)) && !read(old(key)), "{key}");
    }
    Ok(())
}

fn one_entry_point() -> Check {
    let data = &flat();
    assert_eq!(second_doors(data), [""; 0]);
    assert_eq!(second_addresses(data, ("", "")), [""; 0]);
    assert_eq!(
        data["ai/endpoint"],
        ["http://localhost:${MIOS_PORTS_AGENT_PIPE}/v1"]
    );
    let lanes = &set_of(data, LANES) & &ai_apis(data);
    for lane in ["llm_light", "cpu_node", "llm_heavy"] {
        assert!(lanes.contains(lane), "{lane}");
    }
    let one = |found: Vec<String>, why: &str| {
        assert!(
            found.len() == 1 && found[0].contains(why),
            "{why}: {found:?}"
        );
    };
    let pipe = &data["ports/agent_pipe"][0];
    let forward = "socat TCP-LISTEN:8999,fork TCP:127.0.0.1:${MIOS_PORTS_AGENT_PIPE:-8700}";
    let proxy = format!(
        "systemd-socket-proxyd 127.0.0.1:{}",
        data["ports/portal_tailnet"][0]
    );
    for (why, path, value) in [
        ("leads to", "units/x.service/Service/ExecStart", forward),
        ("leads to", "units/x.service/Service/ExecStart", &proxy),
        (
            "leads to",
            "containers/x/Container/PublishPort",
            &format!("8999:{pipe}"),
        ),
        ("listens beyond", PIPE_LISTENS, &format!("0.0.0.0:{pipe}")),
        ("internal listener", "firewall/open_ports", "portal_tailnet"),
        ("firewall opens hermes", "firewall/windows/expose", "hermes"),
        (
            "x publishes hermes",
            "tailscale/serve/routes/x/upstream",
            "hermes",
        ),
        (
            "portal publishes agent_pipe",
            "tailscale/serve/routes/portal/upstream",
            "agent_pipe",
        ),
        (
            "published once",
            "tailscale/serve/routes/x/upstream",
            "portal_tailnet",
        ),
        (
            "the tailnet name ai",
            "tailscale/services/ai/routes",
            "llm_light",
        ),
    ] {
        one(second_doors(&planted(data, path, value)), why);
    }
    for (why, path, value) in [
        ("launcher x", "desktop/launchers/x/port_key", "llm_light"),
        ("Start menu hermes", "desktop/start_menu/publish", "hermes"),
        (
            "Portal app x",
            "tailscale/serve/routes/x/upstream",
            "agent_pipe",
        ),
        ("Portal AI model hermes", "portal/home/lanes", "hermes"),
        (
            "agent_pipe.endpoint",
            "settings_page/cards/0/keys",
            "agent_pipe.endpoint",
        ),
    ] {
        one(second_addresses(&planted(data, path, value), ("", "")), why);
    }
    for (file, added) in [
        ("build-mios.ps1", "@{ Key='llm_light';  Name='x' }"),
        (SERVE, "Get-PortFromSsot 'MIOS_PORTS_HERMES' 'hermes' 1"),
        (
            "usr/share/mios/ai/v1/surface.json",
            "http://localhost:8640/v1",
        ),
        (CLIENTS[3], "http://localhost:8730/v1"),
        (CLIENTS[3], "${MIOS_PORTS_HERMES}/v1"),
        (DOCS[0], "http://localhost:<[ports].hermes>/v1"),
        (
            PORTAL_QML,
            &format!("\nproperty string fallback: \"{pipe}\""),
        ),
    ] {
        one(second_addresses(data, (file, added)), file);
    }
    Ok(())
}

fn unread_ai_settings() -> Check {
    let places = [
        "usr/libexec",
        "usr/lib",
        "usr/share/containers",
        "etc",
        "automation",
    ];
    let grep = run("git")
        .args(["grep", "-hoIE", "MIOS_AI_[A-Z0-9_]+", "--"])
        .args(places);
    let kinds = ["json", "md", "tsv", "lock"].map(|kind| format!(":!*.{kind}"));
    let mut read: BTreeSet<String> = grep.args(kinds).ok()?.lines().map(Into::into).collect();
    assert!(read.contains("MIOS_AI_ENDPOINT"));
    let data = flat();
    assert_eq!(walk_gaps(&data, &read), [""; 0]);
    let data = planted(&data, "ai/probe_key", "x");
    assert_eq!(walk_gaps(&data, &read), [""; 0], "nobody reads it");
    read.insert("MIOS_AI_PROBE_KEY".into());
    assert_eq!(walk_gaps(&data, &read), ["MIOS_AI_PROBE_KEY"]);
    let data = planted(&data, "generation/walk/emit_keep", "MIOS_AI_PROBE_KEY");
    assert_eq!(walk_gaps(&data, &read), [""; 0]);
    let data = planted(&data, "generation/walk/mostly_dead_reasons/ai", "");
    assert_eq!(walk_gaps(&data, &read), ["ai"]);
    Ok(())
}

const CASES: &[Case] = &[
    ("both resolvers follow every layer", resolvers),
    ("an overlay alone moves a service", offload),
    ("units carry the port on loopback", units),
    ("consumers ask the resolved address", consumers),
    ("the Portal asks the resolved port", portal_port),
    ("a given address wins, a blank does not", given_addresses),
    ("a missing port is named by consumers", missing_port),
    ("mios-lan-status keeps SearXNG local", lan_report),
    ("Windows setup never forwards SearXNG", windows_setup),
    ("Windows heal cleans the SearXNG port", windows_heal),
    ("the tailnet never serves SearXNG", windows_tailnet),
    ("the Windows bootstrap links SearXNG", windows_bootstrap),
    ("shipped files add no SearXNG address", own_addresses),
    ("no file has a stale SearXNG address", stale_addresses),
    ("a page address has one name", url_names),
    ("MiOS AI has one entry point", one_entry_point),
    ("no [ai] setting is read and left out", unread_ai_settings),
];
#[test]
fn endpoints() {
    table(CASES);
}
