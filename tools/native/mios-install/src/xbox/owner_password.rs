// AI-hint: Gives a MiOS-Xbox guest the owner's own admin password, typed once at a terminal and sent only as the WinRM command's stdin, and proves AutoLogon still signs the desktop account in; plus its canary for a disposable guest.
// AI-related: tools/native/mios-install/src/xbox/winrm.rs, tools/native/mios-install/src/xbox/probe.rs, usr/share/mios/mios.toml
use super::{
    base::load_merged,
    items::SpecError,
    probe::{credentials, probe_settings},
    value::{repr, Value},
    winrm::{self, PowerShell, Reply, Session},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use mios_runtime::support::{quiet_pipe, Outcome};
use std::{
    fs::{self, File},
    io::{self, ErrorKind, IsTerminal, Read, Write},
    mem::zeroed,
    os::{
        fd::{AsFd, AsRawFd, FromRawFd},
        unix::fs::OpenOptionsExt,
    },
    time::{Duration, Instant},
};

pub const TOOLS: &[mios_runtime::Tool] = &[
    ("owner_password.py", main),
    ("owner_password_canary.py", canary_main),
];

const DEFAULT_MIN_LENGTH: i64 = 8;

/// Winlogon reads AutoLogon's password from this LSA secret when the registry holds no DefaultPassword.
const LSA: &str = r#"
if (-not ('MiosLsa' -as [type])) {
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class MiosLsa {
    [StructLayout(LayoutKind.Sequential)] struct U { public ushort Length; public ushort MaximumLength; public IntPtr Buffer; }
    [StructLayout(LayoutKind.Sequential)] struct A { public int Length; public IntPtr Root; public IntPtr Name; public int Attributes; public IntPtr Sd; public IntPtr Qos; }
    [DllImport("advapi32.dll")] static extern uint LsaOpenPolicy(IntPtr system, ref A attributes, int access, out IntPtr handle);
    [DllImport("advapi32.dll")] static extern uint LsaStorePrivateData(IntPtr handle, ref U key, IntPtr data);
    [DllImport("advapi32.dll")] static extern uint LsaRetrievePrivateData(IntPtr handle, ref U key, out IntPtr data);
    [DllImport("advapi32.dll")] static extern uint LsaClose(IntPtr handle);
    [DllImport("advapi32.dll")] static extern uint LsaFreeMemory(IntPtr buffer);
    [DllImport("advapi32.dll")] static extern int LsaNtStatusToWinError(uint status);
    static U Text(string s) { U u = new U(); u.Buffer = Marshal.StringToHGlobalUni(s); u.Length = (ushort)(s.Length * 2); u.MaximumLength = (ushort)(u.Length + 2); return u; }
    static IntPtr Open() {
        A a = new A(); a.Length = Marshal.SizeOf(typeof(A)); IntPtr h;
        uint st = LsaOpenPolicy(IntPtr.Zero, ref a, 0x000F0FFF, out h);
        if (st != 0) throw new System.ComponentModel.Win32Exception(LsaNtStatusToWinError(st));
        return h;
    }
    public static void Store(string key, string value) {
        IntPtr h = Open(); U k = Text(key); U v = Text(value); IntPtr pv = Marshal.AllocHGlobal(Marshal.SizeOf(typeof(U)));
        try {
            Marshal.StructureToPtr(v, pv, false);
            uint st = LsaStorePrivateData(h, ref k, pv);
            if (st != 0) throw new System.ComponentModel.Win32Exception(LsaNtStatusToWinError(st));
        } finally { Marshal.FreeHGlobal(pv); Marshal.FreeHGlobal(k.Buffer); Marshal.FreeHGlobal(v.Buffer); LsaClose(h); }
    }
    public static string Read(string key) {
        IntPtr h = Open(); U k = Text(key); IntPtr p = IntPtr.Zero;
        try {
            if (LsaRetrievePrivateData(h, ref k, out p) != 0 || p == IntPtr.Zero) return null;
            U v = (U)Marshal.PtrToStructure(p, typeof(U));
            return Marshal.PtrToStringUni(v.Buffer, v.Length / 2);
        } finally { if (p != IntPtr.Zero) LsaFreeMemory(p); Marshal.FreeHGlobal(k.Buffer); LsaClose(h); }
    }
}
'@
}
Add-Type -AssemblyName System.DirectoryServices.AccountManagement
function Test-MiosSignIn([string]$name, [string]$secret) {
    $ctx = New-Object System.DirectoryServices.AccountManagement.PrincipalContext('Machine')
    try { return $ctx.ValidateCredentials($name, $secret) } finally { $ctx.Dispose() }
}
"#;

#[derive(Debug, PartialEq)]
struct Accounts {
    desktop: String,
    admin: String,
}

/// The accounts of the full build spec. Refused: the guest projection, a spec rendered now, an admin whose password is
/// an SSOT value, and a spec without a separate admin, since the owner's password never goes to the AutoLogon account.
fn accounts_to_set(doc: &Value) -> Result<Accounts, SpecError> {
    let (desktop, admin) = (&doc["users"]["desktop"], &doc["users"]["admin"]);
    let accounts = Accounts {
        desktop: desktop["name"].to_string(),
        admin: admin["name"].to_string(),
    };
    let why = if doc["projection"].text() == "guest" {
        "the guest projection carries no credentials: use the build's full xbox-spec.json"
    } else if doc["in_memory"].truthy() {
        "a spec rendered now does not know the image's one-off passwords: use the build's xbox-spec.json"
    } else if !desktop["name"].truthy() {
        "users.desktop: no account in the spec"
    } else if !desktop["autologon"].truthy() {
        "users.desktop: AutoLogon is off, so nothing needs an unattended password: nothing to set"
    } else if !admin["name"].truthy() {
        "users.admin: no separate admin account: the owner's password never goes to the AutoLogon account"
    } else if !admin["one_off"].truthy() {
        "users.admin: this image's password comes from the SSOT, not a one-off: nothing to set"
    } else if accounts.admin.to_lowercase() == accounts.desktop.to_lowercase() {
        "users.admin and users.desktop are the same account"
    } else {
        for name in [&accounts.desktop, &accounts.admin] {
            let plain = |b: u8| b.is_ascii_alphanumeric() || b"._ -".contains(&b);
            if name.len() > 20 || !name.bytes().all(plain) {
                let name = repr(name);
                return Err(SpecError(format!(
                    "account name {name} is not a plain Windows account name"
                )));
            }
        }
        return Ok(accounts);
    };
    Err(SpecError(why.into()))
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The PowerShell the guest runs: the desktop account's new password, made there, then with `admin_too` the owner's
/// password for the admin, read from stdin. It holds no secret, and each step is safe to run again.
fn guest_script(accounts: &Accounts, admin_too: bool) -> String {
    let (desktop, admin) = (quoted(&accounts.desktop), quoted(&accounts.admin));
    let mut script = format!(
        r#"$ErrorActionPreference = 'Stop'
{LSA}
$wl = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
$v = Get-ItemProperty -LiteralPath $wl
if ([string]$v.AutoAdminLogon -ne '1' -or ([string]$v.DefaultUserName).Split('\')[-1] -ine {desktop}) {{
    throw 'Winlogon does not sign the desktop account in automatically: nothing was changed'
}}
if ((Get-LocalGroupMember -Group (Get-LocalGroup -SID 'S-1-5-32-544')).Name | Where-Object {{ $_.Split('\')[-1] -ieq {desktop} }}) {{
    throw 'the desktop account is an administrator: nothing was changed'
}}
# mios-step desktop
$b = New-Object byte[] 24
$rng = [Security.Cryptography.RandomNumberGenerator]::Create(); $rng.GetBytes($b); $rng.Dispose()
$dpw = [Convert]::ToBase64String($b) + '-Aa1'
[Array]::Clear($b, 0, $b.Length)
Set-LocalUser -Name {desktop} -Password (ConvertTo-SecureString -String $dpw -AsPlainText -Force)
'desktop:set'
[MiosLsa]::Store('DefaultPassword', $dpw)
if ($null -ne $v.PSObject.Properties['DefaultPassword']) {{ Remove-ItemProperty -LiteralPath $wl -Name DefaultPassword }}
'autologon:lsa'
if (-not (Test-MiosSignIn {desktop} $dpw)) {{ throw 'the new AutoLogon secret does not sign the desktop account in' }}
$dpw = $null
'desktop:valid'
"#
    );
    if admin_too {
        script += &format!(
            r#"# mios-step admin
$line = [Console]::In.ReadLine()
if ([string]::IsNullOrEmpty($line)) {{ throw 'no password on stdin: the admin account was not changed' }}
$sec = ConvertTo-SecureString -String $line -AsPlainText -Force
$line = $null
Set-LocalUser -Name {admin} -Password $sec
'admin:set'
"#
        );
    }
    script + "'done'"
}

/// Proves on the guest what AutoLogon will use; it prints only 'autologon:ok' or what is wrong.
fn verify_script(accounts: &Accounts) -> String {
    let desktop = quoted(&accounts.desktop);
    format!(
        r#"$ErrorActionPreference = 'Stop'
{LSA}
$v = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
if ([string]$v.AutoAdminLogon -ne '1' -or ([string]$v.DefaultUserName).Split('\')[-1] -ine {desktop}) {{ 'autologon:off'; exit 0 }}
if ($null -ne $v.PSObject.Properties['DefaultPassword']) {{ 'autologon:registry-password'; exit 0 }}
$s = [MiosLsa]::Read('DefaultPassword')
$ok = ($null -ne $s) -and (Test-MiosSignIn {desktop} $s)
$s = $null
if ($ok) {{ 'autologon:ok' }} else {{ 'autologon:secret-does-not-sign-in' }}"#
    )
}

type Guest = Box<dyn PowerShell>;
type SignIn = Box<dyn Fn(&str, &str) -> winrm::Result<Guest>>;

/// The one guest this run changes: its accounts, the build's one-off admin password, and how to sign in.
struct Join {
    accounts: Accounts,
    one_off: String,
    session: SignIn,
}

fn words(reply: &Reply) -> Vec<String> {
    let text = String::from_utf8_lossy(&reply.std_out);
    text.split_whitespace().map(str::to_owned).collect()
}

impl Join {
    /// The admin's session when `password` signs it in; a refused sign-in is an answer, not an error.
    fn signs_in(&self, password: &str) -> Option<Guest> {
        let session = (self.session)(&self.accounts.admin, password).ok()?;
        let reply = session.run_ps("whoami").ok()?;
        (reply.status_code == 0).then_some(session)
    }

    /// Connect, change, verify; returns what is still wrong. The admin signs in with the owner's password when an
    /// earlier run stopped after changing it. No text here or from `say` holds a password.
    fn apply(&self, password: &str, admin_too: bool, say: &dyn Fn(&str)) -> Vec<String> {
        let session = self.signs_in(&self.one_off).or_else(|| {
            let session = self.signs_in(password)?;
            say("owner_password: the admin already has the owner's password (an earlier run stopped): repairing the rest");
            Some(session)
        });
        let Some(session) = session else {
            return vec![
                "neither the build's one-off password nor the owner's signs the admin in".into(),
            ];
        };
        let data = if admin_too { password } else { "" };
        // The connection may fail after the change was made, so only the verification decides.
        match session.run_ps_input(&guest_script(&self.accounts, admin_too), data) {
            Ok(reply) if reply.status_code == 0 => {
                let mut done = words(&reply);
                done.retain(|step| step != "done");
                say(&format!("owner_password: {}", done.join(", ")));
            }
            Ok(reply) => say(&format!(
                "owner_password: the guest refused the change (exit {}); checking",
                reply.status_code
            )),
            Err(e) => say(&format!(
                "owner_password: the change reported {:?}; checking",
                e.kind
            )),
        }
        if admin_too {
            self.verify(password)
        } else {
            Vec::new()
        }
    }

    /// What is still wrong: nothing when the owner's password signs the admin in and the guest proves AutoLogon.
    fn verify(&self, password: &str) -> Vec<String> {
        let Some(session) = self.signs_in(password) else {
            return vec!["the owner's password does not sign the admin in".into()];
        };
        let got = match session.run_ps(&verify_script(&self.accounts)) {
            Ok(reply) => words(&reply),
            Err(e) => return vec![format!("AutoLogon could not be checked ({:?})", e.kind)],
        };
        if got.iter().any(|word| word == "autologon:ok") {
            return Vec::new();
        }
        let got = Some(got.join(" ")).filter(|got| !got.is_empty());
        let got = got.as_deref().unwrap_or("no answer");
        vec![format!("AutoLogon is not ready ({got})")]
    }
}

/// Zero or a file descriptor from a libc call, or the error it left.
fn checked(result: i32) -> io::Result<i32> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(result)
}

/// One line read from the terminal while it shows nothing.
fn read_hidden(prompt: &str, keys: &mut File, screen: &mut File) -> io::Result<String> {
    let terminal = keys.as_raw_fd();
    // SAFETY: plain C structures for which zero is valid, live descriptors, and a new descriptor owned once.
    unsafe {
        let (mut shown, mut ending, mut before) = (zeroed(), zeroed(), zeroed());
        checked(libc::tcgetattr(terminal, &mut shown))?;
        libc::sigemptyset(&mut ending);
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
            libc::sigaddset(&mut ending, signal);
        }
        let signals = File::from_raw_fd(checked(libc::signalfd(-1, &ending, libc::SFD_CLOEXEC))?);
        checked(libc::sigprocmask(libc::SIG_BLOCK, &ending, &mut before))?;
        let mut hidden = shown;
        hidden.c_lflag &= !libc::ECHO;
        let line = checked(libc::tcsetattr(terminal, libc::TCSAFLUSH, &hidden))
            .and_then(|_| screen.write_all(prompt.as_bytes()))
            .and_then(|()| read_line(keys, &signals));
        let restored = checked(libc::tcsetattr(terminal, libc::TCSAFLUSH, &shown));
        let ended = screen.write_all(b"\n");
        // A signal that arrived meanwhile takes effect here, with the terminal as it was.
        libc::sigprocmask(libc::SIG_SETMASK, &before, std::ptr::null_mut());
        let line = line?;
        restored?;
        ended.map(|()| line)
    }
}

/// One line without its end; Interrupted once a signal is waiting in `signals`.
fn read_line(keys: &mut File, signals: &File) -> io::Result<String> {
    let mut line = Vec::new();
    while line.last() != Some(&b'\n') {
        let mut wait = [keys.as_raw_fd(), signals.as_raw_fd()].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        // SAFETY: `wait` holds the two descriptors for the whole call.
        match checked(unsafe { libc::poll(wait.as_mut_ptr(), 2, -1) }) {
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            ready => ready?,
        };
        if wait[1].revents != 0 {
            return Err(ErrorKind::Interrupted.into());
        }
        let mut part = [0; 1024];
        match keys.read(&mut part)? {
            0 if line.is_empty() => return Err(ErrorKind::UnexpectedEof.into()),
            0 => break,
            count => line.extend(&part[..count]),
        }
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    String::from_utf8(line).map_err(|_| ErrorKind::InvalidData.into())
}

/// A hidden line from the controlling terminal, or from stdin and stderr when there is none.
fn typed(prompt: &str) -> io::Result<String> {
    let mut terminal = File::options();
    terminal.read(true).write(true);
    terminal.custom_flags(libc::O_NOCTTY);
    let (mut keys, mut screen): (File, File) = match terminal.open("/dev/tty") {
        Ok(terminal) => (terminal.try_clone()?, terminal),
        Err(_) => (
            io::stdin().as_fd().try_clone_to_owned()?.into(),
            io::stderr().as_fd().try_clone_to_owned()?.into(),
        ),
    };
    read_hidden(prompt, &mut keys, &mut screen)
}

/// The owner's password, typed twice; None after three attempts that will not do.
fn ask(
    min_length: i64,
    mut prompt: impl FnMut(&str) -> io::Result<String>,
) -> io::Result<Option<String>> {
    for _ in 0..3 {
        let first = prompt("The owner's password for this Windows machine's admin account: ")?;
        if (first.chars().count() as i64) < min_length {
            eprintln!("At least {min_length} characters.");
        } else if first.contains(['\r', '\n']) {
            eprintln!("One line only.");
        } else if prompt("The same again: ")? != first {
            eprintln!("The two were not the same.");
        } else {
            return Ok(Some(first).filter(|first| !first.is_empty()));
        }
    }
    Ok(None)
}

fn min_length() -> i64 {
    let merged = load_merged(None).unwrap_or_default();
    let value = merged["accounts"]["owner_password_min_length"].to_string();
    let length = value.trim().parse().ok().filter(|length| *length != 0);
    length.unwrap_or(DEFAULT_MIN_LENGTH)
}

/// The guest the options name, checked but not yet contacted. SpecError: the spec or the options are unusable.
fn load(spec: &str, address: Option<&str>, endpoint: Option<&str>) -> Outcome<Join> {
    let text = fs::read_to_string(spec).map_err(|e| format!("{spec}: {e}"))?;
    let doc = Value::parse_json(&text).map_err(|e| format!("{spec}: {e}"))?;
    let accounts = accounts_to_set(&doc)?;
    let (user, one_off) = credentials(&doc, None)?;
    let refuse = |why: &str| SpecError(why.into());
    if user.to_lowercase() != accounts.admin.to_lowercase() {
        return Err(refuse("the spec's probe credentials are not the admin account's").into());
    }
    let settings = probe_settings(&doc)?;
    let given = |option: Option<&str>| option.filter(|value| !value.is_empty()).map(str::to_owned);
    let endpoint = given(endpoint)
        .or_else(|| {
            Some(format!(
                "http://{}:{}/wsman",
                given(address)?,
                settings.winrm_port
            ))
        })
        .ok_or_else(|| refuse("give --address or --endpoint"))?;
    let session = move |user: &str, password: &str| -> winrm::Result<Guest> {
        let (operation, read) = (settings.operation_timeout_s, settings.read_timeout_s);
        let made = Session::new(
            &endpoint,
            user,
            password,
            &settings.transport,
            operation,
            read,
        )?;
        Ok(Box::new(made))
    };
    session(&accounts.admin, "").map_err(|e| SpecError(e.to_string()))?;
    Ok(Join {
        accounts,
        one_off,
        session: Box::new(session),
    })
}

/// The value of each of `names`, of which the first `required` must be given; Err holds the exit code.
fn options<'a, const N: usize>(
    help: &str,
    names: [&str; N],
    required: usize,
    args: &'a [String],
) -> Result<[Option<&'a str>; N], i32> {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{help}");
        return Err(0);
    }
    let usage = help.split("\n\n").next().unwrap_or_default();
    let program = usage.split_whitespace().nth(1).unwrap_or_default();
    let wrong = |why: String| {
        eprintln!("{usage}\n{program}: error: {why}");
        2
    };
    let mut values = [None; N];
    let mut rest = args.iter().map(String::as_str).peekable();
    while let Some(arg) = rest.next() {
        let (name, given) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
        // A shortened name counts while it fits only one option.
        let mut fits = (0..N).filter(|at| name.len() > 2 && names[*at].starts_with(name));
        let (Some(at), None) = (fits.next(), fits.next()) else {
            return Err(wrong(format!("unrecognized arguments: {arg}")));
        };
        let value = given.or_else(|| rest.next_if(|next| !next.starts_with('-')));
        if value.is_none() {
            let name = names[at];
            return Err(wrong(format!("argument {name}: expected one argument")));
        }
        values[at] = value;
    }
    let missing: Vec<_> = (0..required).filter(|at| values[*at].is_none()).collect();
    if !missing.is_empty() {
        let missing: Vec<_> = missing.into_iter().map(|at| names[at]).collect();
        let missing = missing.join(", ");
        return Err(wrong(format!(
            "the following arguments are required: {missing}"
        )));
    }
    Ok(values)
}

/// Say why nothing was done: 2 for an unusable spec or option, 1 for anything else.
fn failed(program: &str, e: &(dyn std::error::Error + Send + Sync + 'static)) -> i32 {
    eprintln!("{program}: {e}");
    if e.is::<SpecError>() {
        2
    } else {
        1
    }
}

const HELP: &str = "\
usage: owner_password.py [-h] --spec SPEC [--address ADDRESS]
                         [--endpoint ENDPOINT]

Gives a MiOS-Xbox guest the owner's own admin password (the join step of an image that bakes none).
Exit 0 = done, 1 = something is still wrong (run it again), 2 = unusable spec or usage,
3 = no password typed at a terminal.

options:
  -h, --help           show this help message and exit
  --spec SPEC          the build's full xbox-spec.json (mode 0600)
  --address ADDRESS    the guest's IPv4 address
  --endpoint ENDPOINT  WinRM URL (default
                       http://<address>:<[windows.xbox.probe].winrm_port>/wsman)";

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let names = ["--spec", "--address", "--endpoint"];
    let [spec, address, endpoint] = match options(HELP, names, 1, args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let join = match load(spec.unwrap_or_default(), address, endpoint) {
        Ok(join) => join,
        Err(e) => return failed("owner_password", &*e),
    };
    // A piped password was written down somewhere.
    let password = if io::stdin().is_terminal() && io::stderr().is_terminal() {
        ask(min_length(), typed)
    } else {
        Ok(None)
    };
    match password {
        Ok(password) => set(&join, password.as_deref(), &|text| eprintln!("{text}")),
        Err(e) => failed("owner_password", &e),
    }
}

fn set(join: &Join, password: Option<&str>, say: &dyn Fn(&str)) -> i32 {
    let Some(password) = password else {
        say("owner_password: no password typed at a terminal: nothing changed");
        return 3;
    };
    let wrong = join.apply(password, true, say);
    for what in &wrong {
        say(&format!("owner_password: {what}"));
    }
    if !wrong.is_empty() {
        say("owner_password: run it again to repair; the same password is fine");
        return 1;
    }
    let Accounts { desktop, admin } = &join.accounts;
    println!("owner_password: {admin} uses the owner's password; {desktop} signs in by itself with a password only this machine knows");
    0
}

const CANARY_HELP: &str = "\
usage: owner_password_canary.py [-h] --spec SPEC [--address ADDRESS]
                                [--endpoint ENDPOINT] --disposable DISPOSABLE
                                [--reboot-wait-s REBOOT_WAIT_S]
                                [--autologon-wait-s AUTOLOGON_WAIT_S]

Synthetic canary for owner_password.py on a disposable MiOS-Xbox guest: use a throwaway VM made from the
build under test. The canary makes its own owner password and never shows it, so the guest ends with a
password nobody knows. Exit 0 = every stage passed.

options:
  -h, --help            show this help message and exit
  --spec SPEC           the build's full xbox-spec.json
  --address ADDRESS     the disposable guest's IPv4 address
  --endpoint ENDPOINT   WinRM URL instead of --address
  --disposable DISPOSABLE
                        the guest's own computer name: proves it is the
                        throwaway one
  --reboot-wait-s REBOOT_WAIT_S
                        (default: 900)
  --autologon-wait-s AUTOLOGON_WAIT_S
                        (default: 300)";
const EXPLORER_OWNERS: &str = "Get-CimInstance Win32_Process -Filter \"Name='explorer.exe'\" | \
     ForEach-Object { (Invoke-CimMethod -InputObject $_ -MethodName GetOwner).User }";

struct Canary<'a> {
    disposable: &'a str,
    reboot_wait: Duration,
    autologon_wait: Duration,
    sleep: fn(Duration),
}

impl Canary<'_> {
    /// Every stage says PASS or FAIL with what was checked; true when all pass.
    fn run(&self, join: &Join, say: &mut dyn FnMut(String)) -> Outcome<bool> {
        let mut all = true;
        let mut check = |name: &str, good: bool, why: String| {
            all &= good;
            say(if good {
                format!("[PASS] {name}")
            } else {
                format!("[FAIL] {name} -- {why}")
            });
            good
        };
        let first = join.signs_in(&join.one_off);
        check(
            "the guest signs in with the build's one-off admin password",
            first.is_some(),
            "use a fresh disposable guest of this build".into(),
        );
        let Some(first) = first else {
            return Ok(false);
        };
        let name = words(&first.run_ps("$env:COMPUTERNAME")?).concat();
        let name = name.to_uppercase();
        // Windows keeps the first 15 characters of a computer name.
        let named: String = self.disposable.to_uppercase().chars().take(15).collect();
        if !check(
            "the guest is the one named disposable",
            name == named,
            format!("it is {}", repr(&name)),
        ) {
            return Ok(false);
        }

        let mut random = [0; 18];
        File::open("/dev/urandom")?.read_exact(&mut random)?;
        let synthetic = URL_SAFE_NO_PAD.encode(random) + "-Sy1";
        let quiet = |_: &str| {};

        let wrong = join.apply(&synthetic, false, &quiet);
        let session = join.signs_in(&join.one_off);
        let script = verify_script(&join.accounts);
        let proof = match &session {
            Some(session) => words(&session.run_ps(&script)?),
            None => vec!["no admin session".into()],
        };
        check(
            "stopped after the desktop step: the admin is unchanged and AutoLogon's secret already works",
            wrong.is_empty() && proof.iter().any(|word| word == "autologon:ok"),
            proof.join(" "),
        );

        let wrong = join.apply(&synthetic, true, &quiet);
        check(
            "the full run: the admin signs in with the new password and AutoLogon's secret works",
            wrong.is_empty(),
            wrong.join("; "),
        );
        check(
            "the build's one-off password no longer signs the admin in",
            join.signs_in(&join.one_off).is_none(),
            String::new(),
        );
        let wrong = join.apply(&synthetic, true, &quiet);
        check(
            "a re-run (after one that stopped late) repairs and verifies again",
            wrong.is_empty(),
            wrong.join("; "),
        );

        if let Some(session) = join.signs_in(&synthetic) {
            // The connection may drop as Windows goes down.
            let _ = session.run_ps("Restart-Computer -Force");
        }
        (self.sleep)(Duration::from_secs(30));
        let pause = Duration::from_secs(10);
        let (start, mut back) = (Instant::now(), None);
        while back.is_none() && start.elapsed() < self.reboot_wait {
            back = join.signs_in(&synthetic);
            if back.is_none() {
                (self.sleep)(pause);
            }
        }
        check(
            "after the reboot the admin signs in with the new password",
            back.is_some(),
            format!("not within {}s", self.reboot_wait.as_secs()),
        );
        let Some(back) = back else {
            return Ok(false);
        };
        let desktop = join.accounts.desktop.to_lowercase();
        let (start, mut owners, mut signed_in) = (Instant::now(), Vec::new(), false);
        while !signed_in && start.elapsed() < self.autologon_wait {
            owners = words(&back.run_ps(EXPLORER_OWNERS)?);
            signed_in = owners.iter().any(|owner| owner.to_lowercase() == desktop);
            if !signed_in {
                (self.sleep)(pause);
            }
        }
        check(
            "after the reboot AutoLogon signed the desktop account in",
            signed_in,
            format!(
                "desktop sessions: [{}] after {}s",
                owners.join(", "),
                self.autologon_wait.as_secs()
            ),
        );
        let wrong = join.verify(&synthetic);
        check(
            "after the reboot AutoLogon's secret still signs the desktop account in",
            wrong.is_empty(),
            wrong.join("; "),
        );
        Ok(all)
    }
}

fn canary_main(args: &[String]) -> i32 {
    quiet_pipe();
    let names = [
        "--spec",
        "--disposable",
        "--address",
        "--endpoint",
        "--reboot-wait-s",
        "--autologon-wait-s",
    ];
    let given = match options(CANARY_HELP, names, 2, args) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let [spec, disposable, address, endpoint, reboot, autologon] = given;
    let seconds = |name: &str, given: Option<&str>, default| {
        let seconds = given.map_or(Ok(default), str::parse);
        seconds.map(Duration::from_secs).map_err(|_| {
            let given = repr(given.unwrap_or_default());
            SpecError(format!(
                "argument {name}: invalid number of seconds: {given}"
            ))
        })
    };
    let run = || -> Outcome<bool> {
        let canary = Canary {
            disposable: disposable.unwrap_or_default(),
            reboot_wait: seconds(names[4], reboot, 900)?,
            autologon_wait: seconds(names[5], autologon, 300)?,
            sleep: std::thread::sleep,
        };
        let join = load(spec.unwrap_or_default(), address, endpoint)?;
        canary.run(&join, &mut |line| println!("{line}"))
    };
    match run() {
        Ok(passed) => i32::from(!passed),
        Err(e) => failed("owner_password_canary", &*e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dict;
    use base64::engine::general_purpose::STANDARD;
    use sha2::{Digest, Sha256};
    use std::{cell::RefCell, rc::Rc};

    const NEW: &str = "Owner-typed-Passw0rd";
    const ONE_OFF: &str = "Build-0ne-off-Xy:7";

    /// One guest: its two passwords, AutoLogon's secret, and what it was sent.
    struct State {
        desktop: String,
        admin: String,
        secret: String,
        /// False: the LSA store silently keeps nothing, which only the guest's proof can catch.
        lsa_works: bool,
        /// False: Winlogon signs somebody else in.
        autologon: bool,
        /// The connection drops right after this step.
        drop_after: &'static str,
        rebooted: bool,
        scripts: Vec<String>,
        stdin: Vec<String>,
    }
    struct Fake(Rc<RefCell<State>>, String);

    impl Fake {
        fn signed_in(&self) -> winrm::Result<std::cell::RefMut<'_, State>> {
            let state = self.0.borrow_mut();
            if state.admin != self.1 {
                return Err(winrm::Error::new(winrm::Kind::InvalidCredentials, "no"));
            }
            Ok(state)
        }
    }
    fn answer(status_code: i64, text: &str) -> winrm::Result<Reply> {
        Ok(Reply {
            status_code,
            std_out: text.into(),
            std_err: Vec::new(),
        })
    }
    impl PowerShell for Fake {
        fn run_ps(&self, script: &str) -> winrm::Result<Reply> {
            let mut state = self.signed_in()?;
            state.scripts.push(script.into());
            let works = state.secret == state.desktop;
            match script {
                "whoami" => answer(0, "kabu-admin"),
                "$env:COMPUTERNAME" => answer(0, "XBOX-CANARY\r\n"),
                "Restart-Computer -Force" => {
                    state.rebooted = true;
                    answer(0, "")
                }
                EXPLORER_OWNERS if works && state.rebooted => answer(0, "Kabu\r\n"),
                EXPLORER_OWNERS => answer(0, ""),
                _ if !state.autologon => answer(0, "autologon:off"),
                _ if works => answer(0, "autologon:ok"),
                _ => answer(0, "autologon:secret-does-not-sign-in"),
            }
        }
        fn run_ps_input(&self, script: &str, data: &str) -> winrm::Result<Reply> {
            let mut state = self.signed_in()?;
            state.scripts.push(script.into());
            state.stdin.push(data.into());
            let dropped = || Err(winrm::Error::new(winrm::Kind::Connection, "dropped"));
            if !state.autologon {
                return answer(1, "");
            }
            state.desktop = format!("made-{}", state.scripts.len());
            if state.lsa_works {
                state.secret = state.desktop.clone();
            }
            if state.drop_after == "desktop" {
                return dropped();
            }
            if !script.contains("# mios-step admin") {
                return answer(0, "desktop:set\r\ndone\r\n");
            }
            state.admin = data.into();
            if state.drop_after == "admin" {
                return dropped();
            }
            answer(0, "desktop:set\r\nadmin:set\r\ndone\r\n")
        }
    }

    fn guest() -> (Rc<RefCell<State>>, Join) {
        let state = Rc::new(RefCell::new(State {
            desktop: ONE_OFF.into(),
            admin: ONE_OFF.into(),
            secret: String::new(),
            lsa_works: true,
            autologon: true,
            drop_after: "",
            rebooted: false,
            scripts: Vec::new(),
            stdin: Vec::new(),
        }));
        let shared = Rc::clone(&state);
        let join = Join {
            accounts: accounts_to_set(&spec()).unwrap(),
            one_off: ONE_OFF.into(),
            session: Box::new(move |_, password| {
                Ok(Box::new(Fake(Rc::clone(&shared), password.into())))
            }),
        };
        (state, join)
    }
    fn spec() -> Value {
        dict! {"users" => dict! {
            "desktop" => dict! {"name" => "kabu", "password" => ONE_OFF, "one_off" => true, "autologon" => true},
            "admin" => dict! {"name" => "kabu-admin", "password" => ONE_OFF, "one_off" => true},
        }}
    }
    fn apply(join: &Join) -> (Vec<String>, String) {
        let said = RefCell::new(String::new());
        let wrong = join.apply(NEW, true, &|text| *said.borrow_mut() += text);
        (wrong, said.into_inner())
    }

    #[test]
    fn scripts_are_the_python_ones() {
        let accounts = Accounts {
            desktop: "o'k".into(),
            admin: "kabu-admin".into(),
        };
        let hash = |text: String| format!("{:x}", Sha256::digest(text));
        assert_eq!(
            hash(guest_script(&accounts, true)),
            "5a0392246e0eb02471d0eebe3f77d7e60e8720ad157e38ce617da35c0809a89e"
        );
        assert_eq!(
            hash(guest_script(&accounts, false)),
            "6f990acdf2eb19c1532f8076d8126227aaf527280d6050376513dacefe7b6292"
        );
        assert_eq!(
            hash(verify_script(&accounts)),
            "5b70103091cea10e150d8f88a2f24a6ba9b977e87ba946369240ef963c0758d9"
        );
    }

    #[test]
    fn the_password_reaches_the_admin_only_and_only_as_stdin() {
        let (state, join) = guest();
        let (wrong, said) = apply(&join);
        assert!(wrong.is_empty(), "{wrong:?}");
        assert_eq!(said, "owner_password: desktop:set, admin:set");
        let state = state.borrow();
        assert_eq!(
            (state.admin.as_str(), &state.stdin[..]),
            (NEW, &[NEW.to_owned()][..])
        );
        assert!(![NEW, ONE_OFF].contains(&&*state.desktop) && state.secret == state.desktop);
        let base64 = STANDARD.encode(NEW);
        for secret in [NEW, &base64, &state.desktop, ONE_OFF] {
            assert!(!said.contains(secret));
            assert!(state.scripts.iter().all(|script| !script.contains(secret)));
        }
        // The guest's own proof of AutoLogon comes last.
        assert_eq!(state.scripts.last(), Some(&verify_script(&join.accounts)));
    }

    #[test]
    fn the_exit_code_says_what_is_left_to_do() {
        let (state, join) = guest();
        let run = |password: Option<&str>| {
            let said = RefCell::new(String::new());
            let code = set(&join, password, &|text| *said.borrow_mut() += text);
            (code, said.into_inner())
        };
        assert_eq!(run(None).0, 3);
        assert!(state.borrow().scripts.is_empty());
        state.borrow_mut().drop_after = "desktop";
        let (code, said) = run(Some(NEW));
        assert!(code == 1 && said.contains("run it again") && !said.contains(NEW));
        assert_eq!(state.borrow().admin, ONE_OFF);
        state.borrow_mut().drop_after = "";
        assert_eq!(run(Some(NEW)).0, 0);
        let state = state.borrow();
        assert_eq!((&*state.admin, &state.secret), (NEW, &state.desktop));
        assert_eq!(failed("owner_password", &SpecError("why".into())), 2);
    }

    #[test]
    fn a_stopped_run_is_repaired_and_a_failed_one_is_named() {
        let (state, join) = guest();
        state.borrow_mut().drop_after = "desktop";
        let (wrong, said) = apply(&join);
        assert_eq!(wrong, ["the owner's password does not sign the admin in"]);
        assert_eq!(
            said,
            "owner_password: the change reported Connection; checking"
        );
        state.borrow_mut().drop_after = "admin";
        assert!(apply(&join).0.is_empty());
        state.borrow_mut().drop_after = "";
        let (wrong, said) = apply(&join);
        assert!(wrong.is_empty() && said.contains("an earlier run stopped"));

        state.borrow_mut().lsa_works = false;
        assert_eq!(
            apply(&join).0,
            ["AutoLogon is not ready (autologon:secret-does-not-sign-in)"]
        );
        state.borrow_mut().admin = "someone else's".into();
        assert_eq!(
            apply(&join).0,
            ["neither the build's one-off password nor the owner's signs the admin in"]
        );

        let (state, join) = guest();
        state.borrow_mut().autologon = false;
        let (wrong, said) = apply(&join);
        assert_eq!(wrong, ["the owner's password does not sign the admin in"]);
        assert!(said.contains("refused the change (exit 1)"));
        let state = state.borrow();
        let left = [&state.admin, &state.desktop, &state.secret].map(String::as_str);
        assert_eq!(left, [ONE_OFF, ONE_OFF, ""]);
    }

    #[test]
    fn specs_this_step_must_not_touch_are_refused() {
        let refused = |role: &str, key: &str, value: Value| {
            let mut doc = spec();
            let mut node = doc.as_dict_mut().unwrap();
            if !role.is_empty() {
                for name in ["users", role] {
                    node = node.get_mut(name).unwrap().as_dict_mut().unwrap();
                }
            }
            node.insert(key, value);
            accounts_to_set(&doc).unwrap_err().0
        };
        for (role, key, value, why) in [
            ("", "projection", "guest".into(), "carries no credentials"),
            ("", "in_memory", true.into(), "the build's xbox-spec.json"),
            ("desktop", "autologon", false.into(), "AutoLogon is off"),
            ("admin", "name", Value::Null, "no separate admin"),
            ("admin", "one_off", false.into(), "not a one-off"),
            ("admin", "name", "KABU".into(), "are the same account"),
            ("admin", "name", "a;b".into(), "account name 'a;b' is not"),
            (
                "admin",
                "name",
                "a23456789012345678901".into(),
                "not a plain",
            ),
        ] {
            let said = refused(role, key, value);
            assert!(said.contains(why), "{said}");
        }
    }

    #[test]
    fn typing_is_asked_again_three_times_at_most() {
        let typing = |lines: &[&str]| {
            let mut lines = lines.iter();
            let got = ask(8, |_| {
                let line = lines.next().ok_or(ErrorKind::UnexpectedEof)?;
                Ok(line.to_string())
            });
            (got.map_err(|e| e.kind()), lines.len())
        };
        assert_eq!(
            typing(&["short", NEW, "other", NEW, NEW]),
            (Ok(Some(NEW.into())), 0)
        );
        assert_eq!(typing(&["short"; 4]), (Ok(None), 1));
        let twice = [NEW, "Owner-typed-Passw0rdx"];
        assert_eq!(typing(&[twice, twice, twice].concat()), (Ok(None), 0));
        assert_eq!(typing(&[NEW]), (Err(ErrorKind::UnexpectedEof), 0));
    }

    #[test]
    fn a_typed_line_is_not_shown_and_the_terminal_comes_back() {
        let (mut ours, mut theirs) = (0, 0);
        let none = std::ptr::null_mut();
        let made = unsafe { libc::openpty(&mut ours, &mut theirs, none, none as _, none as _) };
        assert_eq!(made, 0);
        let (mut ours, mut keys) = unsafe { (File::from_raw_fd(ours), File::from_raw_fd(theirs)) };
        let echoes = |file: &File| unsafe {
            let mut state = zeroed();
            assert_eq!(libc::tcgetattr(file.as_raw_fd(), &mut state), 0);
            state.c_lflag & libc::ECHO != 0
        };
        let mut screen = keys.try_clone().unwrap();
        let person = std::thread::spawn(move || {
            let mut seen = [0; 64];
            let shown = ours.read(&mut seen).unwrap();
            let hidden = !echoes(&ours);
            ours.write_all("pässword\n".as_bytes()).unwrap();
            let after = ours.read(&mut seen[shown..]).unwrap();
            let seen = String::from_utf8(seen[..shown + after].to_vec()).unwrap();
            (hidden, seen, ours)
        });
        let line = read_hidden("Say: ", &mut keys, &mut screen).unwrap();
        assert_eq!(line, "pässword");
        let (hidden, seen, _ours) = person.join().unwrap();
        assert!(hidden && echoes(&keys));
        assert_eq!(seen, "Say: \r\n");
    }

    #[test]
    fn the_canary_needs_every_stage_and_the_named_guest() {
        let run = |lsa_works: bool, disposable: &str| {
            let (state, join) = guest();
            state.borrow_mut().lsa_works = lsa_works;
            let canary = Canary {
                disposable,
                reboot_wait: Duration::from_secs(5),
                autologon_wait: Duration::from_millis(50),
                sleep: |_| {},
            };
            let mut lines = Vec::new();
            let ok = canary.run(&join, &mut |line| lines.push(line)).unwrap();
            let shown = lines.join("\n");
            let state = state.borrow();
            for secret in [&*state.admin, &*state.desktop, ONE_OFF] {
                assert!(!shown.contains(secret));
            }
            let reboots = state.scripts.iter().filter(|s| s.starts_with("Restart-"));
            (ok, lines, (state.stdin.len(), reboots.count()))
        };
        let (ok, lines, (_, reboots)) = run(true, "xbox-canary");
        assert!(ok && reboots == 1 && lines.len() == 9, "{lines:?}");
        assert!(lines.iter().all(|line| line.starts_with("[PASS] ")));

        let (ok, lines, _) = run(false, "xbox-canary");
        let expected = "[FAIL] after the reboot AutoLogon signed the desktop account in -- desktop sessions: [] after 0s";
        assert!(
            !ok && lines.iter().any(|line| line == expected),
            "{lines:?}"
        );

        let (ok, lines, changes) = run(true, "real-xbox");
        assert_eq!((ok, lines.len(), changes), (false, 2, (0, 0)));
        assert_eq!(
            lines[1],
            "[FAIL] the guest is the one named disposable -- it is 'XBOX-CANARY'"
        );
    }
}
