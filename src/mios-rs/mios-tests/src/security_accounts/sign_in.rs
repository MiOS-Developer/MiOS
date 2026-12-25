// AI-hint: Tests of sign-in, the keyring and disk unlock, as one table of cases. The PAM conversations use throwaway folders, a fake user list, the real code and key modules when installed, and stand-ins for the Portal and the root helper; never a live /etc/pam.d and never as root.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/security_accounts.rs, src/mios-rs/mios-runtime/src/shared/mios_sign_in.rs, usr/lib/mios/pam/pam_mios_approve.c, tests/fixtures/pam/pam-converse.c, tests/fixtures/pam/pam_mios_test_unix.c, tests/fixtures/pam/pam_mios_test_key.c, usr/lib/mios/blade.sh, usr/libexec/mios/mios-keyring-autounlock
use crate::support::*;
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const CASES: &[Case] = &[
    ("Open WebUI is behind the MiOS sign-in", || {
        let own = &setting(&["containers", "mios-open-webui"])["Container"];
        let holds = |list: &toml::Value, wanted: &[&str]| {
            let list = list.as_array().unwrap();
            for text in wanted {
                assert!(list.iter().any(|v| v.as_str() == Some(text)), "{text}");
            }
        };
        holds(
            &own["Environment"],
            &[
                "HOST=${MIOS_NETWORK_LOOPBACK}",
                "PORT=${MIOS_PORTS_OPEN_WEBUI_APP:-8230}",
                "DEFAULT_USER_ROLE=${MIOS_OWUI_ACCOUNTS_DEFAULT_ROLE}",
                "ENABLE_SIGNUP=False",
            ],
        );
        let loopback = setting(&["network", "loopback"]).as_str();
        assert_eq!(loopback, Some("127.0.0.1"));
        let accounts = setting(&["owui", "accounts"]);
        assert_ne!(accounts["default_role"].as_str(), Some("admin"));
        let secret = "/etc/mios/secrets/open-webui-signin.env";
        holds(&own["EnvironmentFile"], &[secret]);
        let unit = text("usr/lib/systemd/system/mios-owui-signin.service");
        let credential = unit_values(unit, "Service", "LoadCredential");
        assert_eq!(credential, [format!("open-webui-signin:{secret}")]);
        assert_eq!(unit_values(unit, "Service", "DynamicUser"), ["yes"]);

        // The shared tailnet name leads to the sign-in's own listener, not to Open WebUI.
        let route = setting(&["tailscale", "serve", "routes", "open_webui"]);
        assert_eq!(route["upstream"].as_str(), Some("open_webui_tailnet"));
        assert_eq!(route["require_auth"].as_bool(), Some(true));
        holds(&route["auth_probe_paths"], &["/", "ws:/ws/socket.io/"]);
        let shared = &setting(&["tailscale", "services", "open-webui"])["routes"];
        assert_eq!(shared, &toml::Value::Array(vec!["open_webui".into()]));
        holds(
            &setting(&["ports", "categories", "webui"])["members"],
            &["open_webui_app", "open_webui_tailnet"],
        );
        holds(
            setting(&["urls", "non_addressable"]),
            &["open_webui_tailnet"],
        );
        let paths = &accounts["tailnet_portal_paths"];
        holds(paths, &["/portal/device"]);
        for path in paths.as_array().unwrap() {
            let path = path.as_str().unwrap();
            for theirs in ["/api/", "/ws/", "/ollama/", "/openai/", "/static/"] {
                assert!(!path.starts_with(theirs), "{path} is Open WebUI's own");
            }
        }
        Ok(())
    }),
    ("a PAM sign-in asks for what the settings say", pam),
    (
        "a front door off this machine needs a key and a bound owner",
        || {
            let blade = "blade-01.mesh.mios.local";
            let local = |host: &str| {
                format!("local\thttp://{host}:8700/v1\tloopback front door -- single-tenant, no key needed")
            };
            let mode =
                |mode: &str| format!("api_require_auth = true\nprincipal_bind_mode = \"{mode}\"");
            let key = "[security].api_require_auth is off";
            let binding = "[security].principal_bind_mode is";
            let audit = format!("{binding} audit (an alias of verify), not enforce");
            let gap = |host: &str, gaps: &str| format!("exposed\thttp://{host}:8700/v1\t{gaps}");
            let armed =
                format!("armed\thttp://{blade}:8700/v1\tauth required, principal bound (enforce)");
            let off = "api_require_auth = false\nprincipal_bind_mode = \"off\"";
            let rows = [
                ("127.0.0.1", "".into(), local("127.0.0.1")),
                // Asking a machine of one person for a key would lock its own agents out.
                ("localhost", off.into(), local("localhost")),
                (blade, "".into(), gap(blade, &format!("{key}; {audit}"))),
                (
                    "10.42.0.7",
                    "".into(),
                    gap("10.42.0.7", &format!("{key}; {audit}")),
                ),
                (blade, "api_require_auth = true".into(), gap(blade, &audit)),
                (blade, mode("audit"), gap(blade, &audit)),
                (
                    blade,
                    mode("verify"),
                    gap(blade, &format!("{binding} verify, not enforce")),
                ),
                (
                    blade,
                    mode("verfy"),
                    gap(
                        blade,
                        "[security].principal_bind_mode 'verfy' is not a bind mode",
                    ),
                ),
                (blade, mode("enforce"), armed.clone()),
                (blade, mode("ENFORCE"), armed),
            ];
            let dir = tempfile::tempdir()?;
            // The shipped values alone: reading the whole of mios.toml for every row is slow.
            let shipped: String = ["api_require_auth", "principal_bind_mode"]
                .map(|key| format!("{key} = {}\n", setting(&["security", key])))
                .concat();
            let vendor = dir.path().join("vendor.toml");
            write(&vendor, &format!("[security]\n{shipped}"));
            let mut hosts = Vec::new();
            for (n, (host, security, _)) in rows.iter().enumerate() {
                let path = dir.path().join(n.to_string());
                write(
                    &path,
                    &format!(
                        "[ai]\nendpoint = \"http://{host}:8700/v1\"\n[security]\n{security}\n"
                    ),
                );
                hosts.push(path);
            }
            // set -e: an exposed machine is a report, never a failure.
            let ask = |vendor: &Path, hosts: &[PathBuf]| {
                run("bash")
                .args(["-ec", "source usr/lib/mios/blade.sh; for f; do MIOS_HOST_TOML=$f _auth_posture >$f.said & jobs+=($!); done; for job in ${jobs[@]}; do wait $job; done; for f; do cat $f.said; echo; done", "x"])
                .args(hosts)
                .env("MIOS_USR_DIR", repo().join("usr/lib/mios"))
                .env("MIOS_USER_TOML", "/dev/null")
                .env("MIOS_VENDOR_TOML", vendor)
                .limit(300)
                .ok()
            };
            let whole = repo().join("usr/share/mios/mios.toml");
            let said = ask(&whole, &[dir.path().join("none")])?;
            assert!(said.starts_with("local\t"), "as shipped: {said}");
            let said = ask(&vendor, &hosts)?;
            let said: Vec<&str> = said.lines().collect();
            assert_eq!(said.len(), rows.len(), "{said:?}");
            for ((_, security, want), said) in rows.iter().zip(&said) {
                let rejected = said.ends_with("fails closed to enforce; set enforce");
                assert!(
                    *said == want || rejected && said.starts_with(want.as_str()),
                    "{security}: {said}"
                );
            }
            Ok(())
        },
    ),
    ("the keyring opens without a password prompt", keyring),
    ("one settings table holds the disk encryption", || {
        let table = |changes: &str| {
            format!("[security.luks]\nenabled = true\npin = \"tpm2\"\npcrs = \"7,14\"\nbackend = \"systemd-cryptenroll\"\n{changes}\n")
        };
        let old = "[security.disk_encryption]\nmode = \"tpm2\"\n";
        let off = "[security.luks]\nenabled = false\n";
        let dir = tempfile::tempdir()?;
        // No device of this machine is ever read.
        stand_in(dir.path(), "cryptsetup", "#!/bin/sh\nexit 1\n");
        let (vendor, host) = (dir.path().join("vendor.toml"), dir.path().join("host.toml"));
        let enroll = |settings: &str, own: &str| {
            write(&vendor, settings);
            write(&host, own);
            miosd("mios-luks-enroll")
                .args(["--check"])
                .path_first(dir.path())
                .env("MIOS_VENDOR_TOML", &vendor)
                .env("MIOS_HOST_TOML", &host)
                .env("MIOS_VENDOR_TOML_D", dir.path().join("none"))
                .env("MIOS_HOST_TOML_D", dir.path().join("none"))
                .done()
        };
        let disabled = "LUKS enrollment disabled in merged configuration.\n";
        let good = table("recovery = true");
        for (settings, own) in [
            (old, ""),
            (&format!("{old}{off}"), ""),
            (good.as_str(), off),
        ] {
            let done = enroll(settings, own)?;
            let said = (done.code, done.out.as_str(), done.err.as_str());
            assert_eq!(said, (0, disabled, ""), "{settings}{own}");
        }
        let done = enroll(&good, "")?;
        if Path::new("/etc/crypttab").exists() {
            // An enabled run goes on to this machine's own devices.
            assert_ne!(done.out, disabled);
            lacks(&done.err, &["security.luks"])?;
        } else {
            let said = (done.code, done.out.as_str(), done.err.as_str());
            assert_eq!(said, (0, "No encrypted devices configured.\n", ""));
        }
        for (settings, why) in [
            (table("recovery = false"), "recovery"),
            (good.replace("7,14", "7,99"), "PCRs must be"),
        ] {
            let done = enroll(&settings, "")?;
            assert_eq!((done.code, done.out.as_str()), (1, ""), "{settings}");
            has(&done.err, &["LUKS enrollment: ", why])?;
        }
        let projected = |settings: &str| {
            write(&vendor, settings);
            run("usr/libexec/mios/mios-clevis-luks-gen").args([&vendor])
        };
        has(
            &projected(&table("")).ok()?,
            &["CLEVIS_PCRS=\"7,14\"", "CLEVIS_LUKS_ENABLED=\"true\""],
        )?;
        projected(old).refused("[security.luks] table missing")?;

        let shipped = setting(&["security", "luks"]);
        assert_eq!(shipped["recovery"].as_bool(), Some(true));
        let backend = shipped["backend"].as_str().unwrap();
        assert!(["systemd-cryptenroll", "clevis"].contains(&backend));
        lacks(text("usr/share/mios/mios.toml"), &["disk_encryption"])?;
        for path in files(r"^usr/(libexec|lib/mios|bin|sbin)/") {
            // Links to the installed programs lead nowhere in a checkout.
            let bytes = fs::read(repo().join(path)).unwrap_or_default();
            let whole = String::from_utf8_lossy(&bytes);
            lacks(&whole, &["disk_encryption"]).map_err(|e| format!("{path}: {e}"))?;
        }
        Ok(())
    }),
    (
        "the image signature policy is switched on once, if asked",
        || {
            let tool = "mios-sigpolicy-firstboot";
            let unit = text("usr/lib/systemd/system/mios-sigpolicy-firstboot.service");
            let exec = unit_values(unit, "Service", "ExecStart");
            assert_eq!(exec, [format!("/usr/libexec/mios/{tool}")]);
            let link = fs::read_link(repo().join(&exec[0][1..]))?;
            assert_eq!(link, Path::new("../../bin/miosd"));
            assert_eq!(unit_values(unit, "Service", "Type"), ["oneshot"]);
            let preset = text("usr/lib/systemd/system-preset/90-mios.preset");
            let enabled = format!("enable {tool}.service");
            assert!(preset.lines().any(|line| line.trim() == enabled));

            let shipped = &setting(&["security", "sigstore"])["enforce_on_disk"];
            assert_eq!(shipped.as_bool(), Some(false));
            let state = tempfile::tempdir()?;
            let start = || {
                miosd(tool)
                    .env("MIOS_VENDOR_TOML", repo().join("usr/share/mios/mios.toml"))
                    .env("MIOS_HOST_TOML", state.path().join("none"))
                    .env("MIOS_SIGPOLICY_STATE_DIR", state.path())
                    .env("MIOS_SIGPOLICY_BOOTC", "false")
                    .done()
            };
            let said = |done: Done| done.out + &done.err;
            has(&said(start()?), &["does not request on-disk enforcement"])?;
            // The unit waits for the very file that the program leaves behind.
            let done = unit_values(unit, "Unit", "ConditionPathExists");
            let [done] = done[..] else { panic!("{done:?}") };
            let left = done.strip_prefix("!/var/lib/mios/").unwrap();
            write(&state.path().join(left), "");
            has(&said(start()?), &["already bootstrapped"])
        },
    ),
];
#[test]
fn sign_in() {
    table(CASES);
}

/// Programs save and find secrets in a private session, however the keyring got there.
fn keyring() -> Check {
    for program in [
        "gnome-keyring-daemon",
        "secret-tool",
        "busctl",
        "dbus-run-session",
    ] {
        if !installed(program) {
            return skip(format!("{program} is not installed"));
        }
    }
    const SESSION: &str = r#"
until_() { for _ in $(seq 300); do "$@" 2>/dev/null && return; sleep 0.1; done; echo "never: $*"; }
pid() { busctl --user status org.freedesktop.secrets 2>/dev/null | sed -n 's/^PID=//p'; }
gone() { [ -z "$(pid)" ]; }
open_() { busctl --user --auto-start=no call org.freedesktop.secrets /org/freedesktop/secrets/collection/login \
    org.freedesktop.DBus.Properties Get ss org.freedesktop.Secret.Collection Locked | grep -q false; }
start() { usr/libexec/mios/mios-keyring-autounlock >/dev/null; }
other_password() { printf old | gnome-keyring-daemon --replace --unlock --components=secrets --daemonize >/dev/null; until_ open_; }
save() { printf ok | timeout 30 secret-tool store --label=t a b; echo "saved=$(timeout 30 secret-tool lookup a b)"; }
"#;
    for (name, steps, moved) in [
        ("the first start", "start; save", false),
        (
            "a program that asks after a crash",
            "start; kill -9 $(pid); until_ gone; save",
            false,
        ),
        (
            "an empty keyring of another password",
            "other_password; start; save",
            true,
        ),
        (
            "a keyring with secrets stays",
            "other_password; save; start",
            false,
        ),
    ] {
        let home = tempfile::tempdir()?;
        for folder in ["run", "data"] {
            fs::create_dir(home.path().join(folder))?;
            chmod(&home.path().join(folder), 0o700);
        }
        let script = format!("{SESSION}\n{steps}\nkill -9 $(pid)");
        let done = run("bash")
            // To a file: a daemon that is slow to end would keep a pipe open.
            .args([
                "-c",
                "dbus-run-session -- bash -c \"$1\" >$HOME/said 2>&1; cat $HOME/said",
                "x",
                &script,
            ])
            // A folder of programs without mios-toml-get stops the helper; the shipped settings are read without it.
            .env("MIOS_NATIVE_BIN_DIR", "")
            .env("XDG_RUNTIME_DIR", home.path().join("run"))
            .env("XDG_DATA_HOME", home.path().join("data"))
            .limit(240)
            .done();
        stop_session(&home.path().join("data"))?;
        let done = done?;
        assert!(done.out.contains("saved=ok"), "{name}: {done:?}");
        // The bus says who made it start a daemon: a question of the helper's own must not add a second one.
        assert!(!done.out.contains("comm=\"busctl"), "{name}: {done:?}");
        let kept = fs::read_dir(home.path().join("data/keyrings"))?;
        let names: Vec<String> = kept
            .map(|file| file.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        let aside = names.iter().any(|n| n.starts_with("login.keyring.old-"));
        assert_eq!(aside, moved, "{name}: {names:?}");
    }
    Ok(())
}

/// Ends every program of the keyring session with this data folder. Its bus is gone, so nothing starts a new one.
fn stop_session(data: &Path) -> Check {
    let mark = format!("XDG_DATA_HOME={}", data.display());
    for _ in 0..100 {
        let mut left = Vec::new();
        for entry in fs::read_dir("/proc")? {
            let folder = entry?.path();
            // Other users' programs cannot be read, and ended ones have nothing left to read.
            let has = fs::read(folder.join("environ")).unwrap_or_default();
            if has.split(|b| *b == 0).any(|set| set == mark.as_bytes()) {
                left.push(folder.file_name().unwrap().to_owned());
            }
        }
        if left.is_empty() {
            return Ok(());
        }
        run("kill").args(["-9"]).args(left).done()?;
        thread::sleep(std::time::Duration::from_millis(50));
    }
    Err(format!("programs with {mark} do not end").into())
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// What a machine's settings say about the second factor.
const ON: &str = "mode = 'on'\nservices = ['login', 'greetd', 'cockpit', 'mios-rdp', 'mios-remote-login', 'portal']";
const PERSON: &str =
    "mode = 'on'\nservices = ['login', 'greetd', 'hyprlock', 'wayvnc', 'mios-rdp']";
const STRICT: &str = "mode = 'on'\nservices = ['mios-rdp']\napproval_without_number = false";
const CODE_ONLY: &str = "mode = 'on'\nservices = ['login']\nmethods = ['totp']";
const DRY: &str = "mode = 'dry-run'\nservices = ['login', 'greetd', 'mios-rdp']";
const OFF: &str = "mode = 'off'";

/// Settings; service; what is typed ($pw, $code, one `|` between answers, `;` before a second sign-in); what the
/// owner's other screen says; what is out of order; the result: in or out, how many prompts, who was asked what;
/// texts that the person sees or that were sent, or after a `!` that no message to the person has, in any letter case.
type SignIn = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    fn(&Lab),
    &'static str,
    &'static [&'static str],
);
const FINE: fn(&Lab) = |_| ();
const SAID: &str = "would have been refused";
#[rustfmt::skip]
const SIGN_INS: &[SignIn] = &[
    // Several prompts.
    (ON, "greetd", "wrong||", "allow", FINE, "out 1", &["PROMPT: Password: "]),
    (ON, "greetd", "$pw", "allow", |lab| lab.put("touched", ""), "in 1", &[]),
    (ON, "login", "$pw|$code", "allow", FINE, "in 2", &["PROMPT: Verification code"]),
    (ON, "login", "$pw|000000", "deny", FINE, "out 2 portal/open portal/wait", &[]),
    (ON, "cockpit", "$pw|", "allow", FINE, "in 2 portal/open portal/wait", &["choose 42", "service=cockpit", "numbers=1", "user=$me"]),
    (ON, "greetd", "$pw|", "timeout", FINE, "out 2 portal/open portal/wait", &["nobody answered in time"]),
    (ON, "mios-remote-login", "$pw|", "unavailable", FINE, "out 2 portal/open portal/wait", &["the database does not answer"]),
    (ON, "greetd", "$pw|", "refused too many sign-ins are waiting from this source", FINE, "out 2 portal/open", &["too many sign-ins"]),
    (ON, "login", "$pw|$code;$pw|$code", "deny", FINE, "in 2; out 2 portal/open portal/wait", &[]),
    (ON, "greetd", "$pw|$code", "allow", |lab| lab.real_key(), "in 2", &["!touch"]),
    // A socket that others could have made is not the Portal.
    (ON, "greetd", "$pw|", "allow", |lab| chmod(&lab.portal, 0o666), "out 2", &["the Portal does not answer"]),
    (ON, "greetd", "$pw|", "allow", |lab| chmod(lab.portal.parent().unwrap(), 0o777), "out 2", &["the Portal does not answer"]),
    (ON, "greetd", "$pw|", "allow", |lab| fs::remove_file(&lab.portal).unwrap(), "out 2", &["the Portal does not answer"]),
    // Not listed, though it goes through login, which is.
    (ON, "hyprlock", "$pw", "allow", FINE, "in 1", &["PROMPT: Password: "]),
    // One field: the password and then the code, or the password alone and the approval.
    (ON, "mios-rdp", "$pw$code", "allow", FINE, "in 1", &[]),
    (ON, "mios-rdp", "wrong$code|wrong$code", "allow", FINE, "out 1", &[]),
    (ON, "mios-rdp", "$pw|$pw", "allow", FINE, "in 2 portal/open portal/wait", &["numbers=0", "rhost=100.64.0.9"]),
    (ON, "mios-rdp", "$pw123456|$pw123456", "allow", FINE, "out 2", &[]),
    (STRICT, "mios-rdp", "$pw|$pw", "allow", FINE, "out 2", &["no second factor was given"]),
    (CODE_ONLY, "login", "$pw|", "allow", FINE, "out 2", &[]),
    // A dry run asks the same, lets in and says so.
    (DRY, "greetd", "$pw|", "deny", FINE, "in 2 portal/open portal/wait", &[SAID]),
    (DRY, "mios-rdp", "$pw|$pw", "unavailable", FINE, "in 2 portal/open portal/wait", &[SAID]),
    (DRY, "greetd", "wrong|", "allow", FINE, "out 1", &[]),
    (DRY, "greetd", "$pw|", "allow", |lab| fs::remove_file(&lab.portal).unwrap(), "in 2", &[SAID]),
    (DRY, "greetd", "$pw|", "allow", |lab| fs::remove_file(lab.dir.path().join(APPROVE)).unwrap(), "in 2", &[]),
    (OFF, "login", "wrong", "allow", FINE, "out 1", &[]),
    (OFF, "greetd", "$pw", "allow", FINE, "in 1", &["PROMPT: Password: "]),
    (OFF, "mios-rdp", "$pw", "allow", FINE, "in 1", &["PROMPT: Password: "]),
    (OFF, "login", "$pw", "allow", FINE, "in 1", &["PROMPT: Password: "]),
    (OFF, "cockpit", "$pw", "allow", FINE, "in 1", &["PROMPT: Password: "]),
    // hyprlock and wayvnc run as the person, who can read neither the code file nor the Portal's socket.
    (PERSON, "hyprlock", "$pw|246810", "allow", FINE, "in 2 helper/code", &["Code of your app", "service=hyprlock", "password=$pw&", "user=$me"]),
    (PERSON, "hyprlock", "$pw|", "allow", FINE, "in 2 helper/open helper/wait", &["password=$pw&", "numbers=1"]),
    (PERSON, "hyprlock", "$pw|x", "allow", FINE, "in 2 helper/open helper/wait", &[]),
    (PERSON, "hyprlock", "$pw|135791", "deny", FINE, "out 2 helper/code helper/open helper/wait", &[]),
    (PERSON, "hyprlock", "wrong|246810", "allow", FINE, "out 1", &[]),
    (PERSON, "wayvnc", "$pw246810", "allow", FINE, "in 1 helper/code", &["password=$pw&", "code=246810"]),
    (PERSON, "wayvnc", "$pw|$pw", "allow", FINE, "in 1 helper/open helper/wait", &["numbers=0"]),
    (PERSON, "wayvnc", "$pw123456|$pw123456", "allow", FINE, "out 1 helper/code", &[]),
    (PERSON, "greetd", "$pw|", "allow", FINE, "in 2 portal/open portal/wait", &[]),
    (PERSON, "hyprlock", "$pw|246810", "allow", |lab| chmod(lab.helper.parent().unwrap(), 0o777), "out 2", &["the Portal does not answer"]),
];

const PASSWORD: &str = "right horse";
const APPROVE: &str = "pam_mios_approve.so";
/// The secret of the code app and the same bytes in hexadecimal.
const SECRET: (&str, &str) = ("7777777777777777", "ffffffffffffffffffff");
/// Each service's file. login, cockpit and hyprlock as Fedora ships them (their auth lines).
const SERVICES: [(&str, &str, &str); 7] = [
    ("greetd", "etc/pam.d/greetd", ""),
    ("mios-rdp", "usr/lib/pam.d/mios-rdp", ""),
    ("mios-remote-login", "usr/lib/pam.d/mios-remote-login", ""),
    ("wayvnc", "usr/lib/pam.d/wayvnc", ""),
    (
        "login",
        "etc/pam.d/login",
        "auth substack system-auth\nauth include postlogin\n",
    ),
    (
        "cockpit",
        "etc/pam.d/cockpit",
        "auth required pam_sepermit.so\nauth substack password-auth\nauth include postlogin\n",
    ),
    ("hyprlock", "etc/pam.d/hyprlock", "auth include login\n"),
];

/// What every sign-in shares: the built programs and the stacks that `mios-credential sign-in render` makes.
struct Bench {
    dir: tempfile::TempDir,
    me: String,
    as_nobody: bool,
    /// The folder with the real modules for codes and keys.
    modules: Option<PathBuf>,
}

/// One sign-in's own PAM folder, sockets and code file.
struct Lab {
    dir: tempfile::TempDir,
    portal: PathBuf,
    helper: PathBuf,
    key: Option<PathBuf>,
}

fn pam() -> Check {
    let headers = "#include <security/pam_appl.h>\nint main(void){return pam_start_confdir == 0;}";
    let mut bench = Bench {
        dir: tempfile::tempdir_in("/tmp")?,
        me: run("id").args(["-un"]).ok()?.trim().into(),
        as_nobody: run("id").args(["-u"]).ok()?.trim() == "0",
        modules: None,
    };
    let dir = bench.dir.path().to_path_buf();
    chmod(&dir, 0o755);
    if !installed("cc") {
        return skip("no C compiler");
    }
    let probe = dir.join("probe");
    let probe = run("cc").args(["-x", "c", "-", "-lpam", "-o", probe.to_str().unwrap()]);
    if probe.input(headers).done()?.code != 0 {
        return skip("no libpam headers with pam_start_confdir");
    }
    if bench.as_nobody {
        if !installed("setpriv") {
            return skip("running as root and there is no setpriv: stand-ins never sign root in");
        }
        bench.me = "nobody".into();
    }
    for (source, out) in [
        ("tests/fixtures/pam/pam-converse.c", "converse"),
        ("tests/fixtures/pam/pam_mios_test_unix.c", "unix.so"),
        ("tests/fixtures/pam/pam_mios_test_key.c", "key.so"),
        ("usr/lib/mios/pam/pam_mios_approve.c", APPROVE),
    ] {
        let shared: &[&str] = match out.ends_with(".so") {
            true => &["-fPIC", "-shared"],
            false => &[],
        };
        let out = dir.join(out);
        run("cc")
            .args(["-O2", "-Wall", "-Wextra", "-Werror", "-o"])
            .args([out.to_str().unwrap(), source])
            .args(shared)
            .args(["-lpam"])
            .ok()?;
        chmod(&out, 0o755);
    }
    for folder in ["lib64", "lib/x86_64-linux-gnu", "lib/aarch64-linux-gnu"] {
        let folder = Path::new("/usr").join(folder).join("security");
        let there = |name: &str| folder.join(name).is_file();
        if there("pam_google_authenticator.so") && there("pam_u2f.so") && installed("openssl") {
            bench.modules = Some(folder);
        }
    }
    let mut stacks = BTreeMap::new();
    for row in SIGN_INS {
        if !stacks.contains_key(row.0) {
            stacks.insert(row.0, bench.render(row.0, stacks.len())?);
        }
    }

    let (rows, failed) = (Mutex::new(SIGN_INS.iter()), Mutex::new(Vec::new()));
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| loop {
                let Some(row) = rows.lock().unwrap().next() else {
                    return;
                };
                if let Err(why) = bench.sign_in(row, &stacks[row.0]) {
                    let line = format!("{} [{}] {:?}: {why}", row.1, row.0, row.2);
                    failed.lock().unwrap().push(line);
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap();
    if !failed.is_empty() {
        return Err(failed.join("\n").into());
    }
    match bench.modules {
        None => skip("codes and a real key: no pam_google_authenticator, pam_u2f or openssl; the rest passed"),
        Some(_) => Ok(()),
    }
}

impl Bench {
    /// A machine with these settings, as `mios-credential sign-in render` leaves it.
    fn render(&self, settings: &str, number: usize) -> Res<PathBuf> {
        let (at, me) = (self.dir.path().join(number.to_string()), &self.me);
        let root = at.join("root");
        for needed in ["pam_u2f.so", "pam_google_authenticator.so", APPROVE] {
            write(&root.join("usr/lib64/security").join(needed), "");
        }
        write(&root.join("usr/libexec/mios/mios-sign-in-helper"), "");
        let account = format!("{me}:x:1000:1000::/:/bin/sh\n");
        write(&root.join("etc/passwd"), &account);
        for (_, path, own) in SERVICES {
            write(
                &root.join(path),
                if own.is_empty() { text(path) } else { own },
            );
        }
        let secret = at.join(format!("store/{me}.json"));
        write(&secret, &format!("{{\"secret\": \"{}\"}}", SECRET.0));
        chmod(&secret, 0o600);
        let host = at.join("host.toml");
        write(&host, &format!("[security.sign_in]\n{settings}\n"));
        miosd("mios-credential")
            .args(["sign-in", "render", "--root"])
            .args([&root])
            .args(["--store"])
            .args([at.join("store")])
            .env("MIOS_VENDOR_TOML", repo().join("usr/share/mios/mios.toml"))
            .env("MIOS_HOST_TOML", host)
            .env("MIOS_VENDOR_TOML_D", at.join("none"))
            .env("MIOS_HOST_TOML_D", at.join("none"))
            .ok()?;
        Ok(root)
    }

    /// The machine's stacks with this sign-in's own files in place of the machine's.
    fn lab(&self, root: &Path, answer: &str, seen: &Arc<Mutex<String>>) -> Res<Lab> {
        let dir = tempfile::tempdir_in("/tmp")?;
        let at = |name: &str| dir.path().join(name).display().to_string();
        let built = |name: &str| self.dir.path().join(name).display().to_string();
        write(
            &dir.path().join("users"),
            &format!("{}:{PASSWORD}\n", self.me),
        );
        write(
            &dir.path().join("u2f_keys"),
            &format!("{}:AAAA,BBBB,es256,+presence\n", self.me),
        );
        fs::copy(built(APPROVE), at(APPROVE))?;
        let code = format!("etc/mios/sign-in/totp/{}", self.me);
        if root.join(&code).exists() {
            write(&dir.path().join("totp").join(&self.me), "");
            fs::copy(root.join(&code), dir.path().join("totp").join(&self.me))?;
        }
        let real = |name: &str| match &self.modules {
            Some(folder) => folder.join(name).display().to_string(),
            None => at("not-installed.so"),
        };
        let put = |name: &str, path: PathBuf| -> Check {
            let mut stack = fs::read_to_string(&path)?;
            for (from, to) in [
                (
                    "pam_unix.so",
                    format!("{} db={}", built("unix.so"), at("users")),
                ),
                ("/run/mios-sign-in-person/helper.sock", at("helper/sock")),
                ("/run/mios-sign-in/sign-in.sock", at("portal/sock")),
                (APPROVE, at(APPROVE)),
                ("/etc/mios/sign-in/totp/", at("totp/")),
                ("user=root", format!("user={}", self.me)),
                (
                    "pam_google_authenticator.so",
                    real("pam_google_authenticator.so"),
                ),
                (
                    "pam_u2f.so",
                    format!("{} touched={}", built("key.so"), at("touched")),
                ),
                ("/etc/mios/sign-in/u2f_keys", at("u2f_keys")),
            ] {
                stack = stack.replace(from, &to);
            }
            write(&dir.path().join("pam.d").join(name), &stack);
            Ok(())
        };
        let substack = "mios-second-factor";
        let own = root.join("etc/pam.d").join(substack);
        let shipped = root.join("usr/lib/pam.d").join(substack);
        put(substack, if own.exists() { own } else { shipped })?;
        for name in ["system-auth", "password-auth"] {
            put(name, repo().join("usr/lib/pam.d").join(name))?;
        }
        for (name, path, _) in SERVICES {
            put(name, root.join(path))?;
        }
        write(&dir.path().join("pam.d/postlogin"), "");
        let lab = Lab {
            portal: serve(dir.path(), "portal", 0o700, 0o600, answer, seen)?,
            helper: serve(dir.path(), "helper", 0o755, 0o666, answer, seen)?,
            key: self
                .modules
                .as_ref()
                .map(|folder| folder.join("pam_u2f.so")),
            dir,
        };
        Ok(lab)
    }

    fn sign_in(&self, row: &SignIn, root: &Path) -> Check {
        let &(_, service, typed, answer, disturb, want, texts) = row;
        if typed.contains("$code") && self.modules.is_none() {
            return Ok(());
        }
        let seen = Arc::new(Mutex::new(String::new()));
        let lab = self.lab(root, answer, &seen)?;
        let dir = lab.dir.path();
        disturb(&lab);
        let code = dir.join("totp").join(&self.me);
        if code.exists() {
            let as_person = ["hyprlock", "wayvnc"].contains(&service);
            chmod(&code, if as_person { 0 } else { 0o400 });
        }
        if self.as_nobody {
            run("chown").args(["-R", "65534:65534"]).args([dir]).ok()?;
        }
        let typed = typed.replace("$pw", PASSWORD);
        let typed = match typed.contains("$code") {
            true => typed.replace("$code", &code_now()?),
            false => typed,
        };
        let (mut result, mut all) = (Vec::new(), String::new());
        for typed in typed.split(';') {
            let converse = self.dir.path().join("converse");
            let converse = match self.as_nobody {
                true => run("setpriv")
                    .args(["--reuid=65534", "--regid=65534", "--clear-groups", "--"])
                    .args([converse]),
                false => run(converse),
            };
            let from: &[&str] = match service {
                "mios-rdp" => &["--rhost", "100.64.0.9"],
                _ => &[],
            };
            let done = converse
                .dir(dir)
                .args([dir.join("pam.d")])
                .args([service, &self.me])
                .args(from)
                .args(["--"])
                .args(typed.split('|'))
                .limit(120)
                .done()?;
            let calls = std::mem::take(&mut *seen.lock().unwrap());
            let mut short = String::from(if done.code == 0 { "in" } else { "out" });
            short += &format!(" {}", done.out.matches("PROMPT: ").count());
            for call in calls.lines() {
                short += &format!(" {}", call.split_once(' ').unwrap().0);
            }
            result.push(short);
            all += &format!("{}{}{calls}", done.out, done.err);
        }
        let want = match self.modules {
            // Every second prompt is the code module's, but for the lock screen, where MiOS's own module asks.
            None if service != "hyprlock" => want.replace(" 2", " 1"),
            _ => want.to_owned(),
        };
        if result.join("; ") != want {
            return Err(format!("{result:?}, expected {want}\n{all}").into());
        }
        for text in texts {
            if let Some(unwanted) = text.strip_prefix('!') {
                let mut told = all.lines().filter(|line| line.starts_with("INFO: "));
                if told.any(|line| line.to_lowercase().contains(unwanted)) {
                    return Err(format!("the person was told of {unwanted}\n{all}").into());
                }
                continue;
            }
            let text = text.replace("$pw", PASSWORD).replace("$me", &self.me);
            has(&all, &[&text]).map_err(|e| format!("{e}\n{all}"))?;
        }
        Ok(())
    }
}

impl Lab {
    fn put(&self, name: &str, content: &str) {
        write(&self.dir.path().join(name), content);
    }
    /// The real key module, with no key plugged in, in place of the stand-in.
    fn real_key(&self) {
        let path = self.dir.path().join("pam.d/mios-second-factor");
        let stack = fs::read_to_string(&path).unwrap();
        let own = regex::Regex::new(r"\S+/key\.so touched=\S+").unwrap();
        assert!(own.is_match(&stack));
        if let Some(key) = &self.key {
            let stack = own.replace_all(&stack, key.to_str().unwrap());
            write(&path, &stack);
        }
    }
}

/// A stand-in for the Portal or the root helper on a unix socket. It notes each call and its form in `seen`.
fn serve(
    dir: &Path,
    who: &'static str,
    folder_mode: u32,
    mode: u32,
    answer: &str,
    seen: &Arc<Mutex<String>>,
) -> Res<PathBuf> {
    let path = dir.join(who).join("sock");
    fs::create_dir(dir.join(who))?;
    let listener = UnixListener::bind(&path)?;
    chmod(&dir.join(who), folder_mode);
    chmod(&path, mode);
    let (answer, seen) = (answer.to_owned(), seen.clone());
    thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let (mut lines, mut call, mut length) = (BufReader::new(client), String::new(), 0);
            lines.read_line(&mut call).ok();
            let mut line = String::new();
            while lines.read_line(&mut line).is_ok_and(|n| n > 2) {
                if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                line.clear();
            }
            let mut form = vec![0; length];
            lines.read_exact(&mut form).ok();
            let form = String::from_utf8(form).unwrap().replace("%20", " ");
            let what = call.split(' ').nth(1).unwrap_or_default();
            let what = what.rsplit('/').next().unwrap();
            let right = format!("password={PASSWORD}&code=246810");
            let said = match what {
                "code" if form.ends_with(&right) => "ok",
                "code" => "no wrong code",
                "open" if !answer.starts_with("refused") => "ok abc123 42",
                _ => &answer,
            };
            // Before the answer, so that the note is there when the sign-in ends.
            *seen.lock().unwrap() += &format!("{who}/{what} {form}&\n");
            let length = said.len() + 1;
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n{said}\n");
            lines.get_mut().write_all(head.as_bytes()).ok();
        }
    });
    Ok(path)
}

/// The six digits the code app shows now (RFC 6238).
fn code_now() -> Res<String> {
    let step = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() / 30;
    let bytes: String = step.to_be_bytes().map(|b| format!("\\x{b:02x}")).concat();
    let hash = format!(
        "printf '{bytes}' | openssl dgst -sha1 -mac HMAC -macopt hexkey:{} -r",
        SECRET.1
    );
    let hash = run("bash").args(["-c", &hash]).ok()?;
    let at = usize::from_str_radix(&hash[39..40], 16)? * 2;
    let number = u32::from_str_radix(&hash[at..at + 8], 16)? & 0x7fff_ffff;
    Ok(format!("{:06}", number % 1_000_000))
}
