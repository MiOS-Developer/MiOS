// AI-hint: Tests of passwords applied to services, and what never carries one, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/security_accounts.rs, src/mios-rs/mios-runtime/src/shared/mios_credentials.rs
use crate::support::*;
use regex::Regex;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, path::PathBuf};

const HOST_USER: &str = "fixture-host-user";
const PASSWORD: &str = "fixture-pass-1";
const VENDOR_PASSWORD: &str = "fixture-vendor-pass";
const SERVICE: &str = "fixture-svc";
const VENDOR: &str = r#"[identity]
username = "fixture-vendor-user"
fullname = "Fixture Vendor"
default_password = "fixture-vendor-pass"
[autounattend]
computer_name = "FIXTUREPC"
autologon_user = ""
[autounattend.service]
enable = true
svc_user = "fixture-svc"
svc_password = ""
[field.sysrescue]
enable = true
username = ""
password = ""
wipe_passphrase = "fixturewipe"
"#;

/// The settings files of a machine, in a temporary folder.
struct Tiers(tempfile::TempDir);
impl Tiers {
    fn new(vendor: &str) -> Tiers {
        let tiers = Tiers(tempfile::tempdir().unwrap());
        // The Windows scripts read their machine settings from the shipped file.
        let mut vendor = vendor.to_owned();
        let mut wanted = false;
        for line in text("usr/share/mios/mios.toml").lines() {
            if line.starts_with('[') {
                wanted = ["[windows.xbox.preferences]", "[windows.xbox.start]"]
                    .iter()
                    .any(|table| line.starts_with(table));
            }
            if wanted {
                vendor += line;
                vendor += "\n";
            }
        }
        tiers.put("vendor.toml", &vendor);
        for dir in ["vendor.d", "host.d", "user.d"] {
            fs::create_dir(tiers.at(dir)).unwrap();
        }
        tiers
    }
    /// The host names the account, and the person sets its password.
    fn layered() -> Tiers {
        let tiers = Tiers::new(VENDOR);
        let host = format!("[identity]\nusername = \"{HOST_USER}\"\n");
        tiers.put("host.d/90.toml", &host);
        let user = format!("[identity]\ndefault_password = \"{PASSWORD}\"\n");
        tiers.put("user.toml", &user);
        tiers
    }
    fn at(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn put(&self, name: &str, content: &str) {
        write(&self.at(name), content);
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.at(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
    }
    fn env(&self, run: Run) -> Run {
        let vendor = run
            .env("MIOS_DB_AUTHORITATIVE", "0")
            .env("MIOS_BOOTSTRAP_BASE_TOML", "-");
        ["VENDOR", "HOST", "USER"]
            .into_iter()
            .fold(vendor, |run, tier| {
                let name = tier.to_lowercase();
                run.env(
                    &format!("MIOS_{tier}_TOML"),
                    self.at(&format!("{name}.toml")),
                )
                .env(
                    &format!("MIOS_{tier}_TOML_D"),
                    self.at(&format!("{name}.d")),
                )
            })
    }
    fn pwsh(&self, args: &[&str]) -> Run {
        let shell = run("pwsh")
            .args(["-NoProfile", "-NonInteractive"])
            .args(args)
            .env("DOTNET_SYSTEM_GLOBALIZATION_INVARIANT", "1")
            .env("MIOS_FIXTURE", self.0.path());
        self.env(shell).limit(300)
    }
}

/// The checkout of mios-bootstrap, which holds the Windows installer; CI names it.
fn bootstrap() -> Option<PathBuf> {
    let named = ["MIOS_BOOTSTRAP_DIR", "MIOS_BOOTSTRAP_ROOT"].map(|name| std::env::var(name).ok());
    let dir = named.into_iter().flatten().find(|dir| !dir.is_empty());
    let dir = dir.unwrap_or("/var/lib/mios-build/repos/mios-bootstrap-build".into());
    let dir = PathBuf::from(dir);
    dir.join("field/autounattend").is_dir().then_some(dir)
}
/// A file of mios-bootstrap.
fn theirs(root: &Path, path: &str) -> String {
    let bytes = fs::read(root.join(path)).unwrap_or_else(|e| panic!("mios-bootstrap {path}: {e}"));
    String::from_utf8_lossy(&bytes).into_owned()
}
macro_rules! need {
    (bootstrap) => {
        match bootstrap() {
            Some(dir) => dir,
            None => return skip("no mios-bootstrap checkout: set MIOS_BOOTSTRAP_DIR"),
        }
    };
    ($program:literal) => {
        if !installed($program) {
            return skip(concat!("no ", $program));
        }
    };
}

type Said = Result<String, Box<dyn std::error::Error>>;
/// The output of a command that must succeed and show no planted secret, on standard error either.
fn no_leak(run: Run) -> Said {
    let done = run.done()?;
    lacks(&format!("{}{}", done.out, done.err), &["fixture-leak"])?;
    if done.code != 0 {
        return Err(format!("exit {}\n{}", done.code, done.err).into());
    }
    Ok(done.out)
}

/// Fails if one of the patterns matches.
fn no_match(whole: &str, patterns: &[&str]) -> Check {
    match patterns
        .iter()
        .find(|p| Regex::new(p).unwrap().is_match(whole))
    {
        Some(pattern) => Err(format!("must not match: {pattern}").into()),
        None => Ok(()),
    }
}

/// A shell function out of the installer.
fn function(script: &str, name: &str) -> String {
    let whole = Regex::new(&format!(r"(?ms)^{name}\(\) \{{\n.*?^\}}\n")).unwrap();
    let found = whole
        .find(script)
        .unwrap_or_else(|| panic!("no function {name}"));
    found.as_str().into()
}
/// mios-install.sh of this repo, and of mios-bootstrap where it is here.
fn installers() -> Vec<String> {
    const PATH: &str = "installation/mios-install.sh";
    let other = bootstrap().map(|dir| theirs(&dir, PATH));
    [text(PATH).to_owned()].into_iter().chain(other).collect()
}

/// What stops a unit that runs `mios-credential apply` from writing the ledger or the person's home.
fn ledger_defects(name: &str, unit: &str) -> Vec<String> {
    const LEDGER: &str = "/var/lib/mios/credential-apply";
    let last = |key| {
        unit_values(unit, "Service", key)
            .last()
            .copied()
            .unwrap_or("no")
    };
    let writable = unit_values(unit, "Service", "ReadWritePaths").join(" ");
    let applies = |command: &str| {
        let program = command.split_whitespace().next().unwrap_or("");
        let script = repo().join(program.trim_start_matches(['-', '@', '!', ':', '/']));
        let body = fs::read(script).unwrap_or_default();
        command.contains("mios-credential apply")
            || Regex::new(r#"(\$CRED|mios-credential)"? apply"#)
                .unwrap()
                .is_match(&String::from_utf8_lossy(&body))
    };
    let mut found = Vec::new();
    for line in unit.lines().map(str::trim) {
        let command = line
            .split_once('=')
            .filter(|(key, _)| key.starts_with("Exec"));
        // A command after '+' runs outside the sandbox.
        let Some((_, command)) = command.filter(|(_, c)| !c.starts_with('+') && applies(c)) else {
            continue;
        };
        let mut paths = writable.split(' ').map(|p| p.trim_start_matches('-'));
        if ["strict", "full"].contains(&last("ProtectSystem")) && !paths.any(|p| p == LEDGER) {
            found.push(format!("{name}: {command}: the ledger is read-only"));
        }
        if ["yes", "true", "tmpfs"].contains(&last("ProtectHome")) {
            found.push(format!("{name}: {command}: the homes are hidden"));
        }
    }
    found
}

const APPLY_UNIT: &str = "usr/lib/systemd/system/mios-credential-apply.service";
const SYNC: &str = "usr/libexec/mios/system-sync-env.sh";
const SECRETS: &str = "[security.secret_keys]\nkeys = [\"MIOS_IDENTITY_DEFAULT_PASSWORD\", \"MIOS_TTYD_AUTH_PASS\"]\n";
const SETTINGS: &str = "[identity]\nusername = \"fixop\"\ndefault_password = \"fixture-leak-pw\"\n[ttyd]\nauth_pass = \"fixture-leak-tty\"\n";
const PUBLIC_ENV: &str = "MIOS_IDENTITY_USERNAME=u\nMIOS_IDENTITY_HOSTNAME=h\nMIOS_AI_ENDPOINT=http://e/v1\nMIOS_AI_MODEL=m\nMIOS_AI_EMBED_MODEL=e\n";

const CASES: &[Case] = &[
    // ---------------------------------------------------------------- the reconciler and its unit
    (
        "every unit that applies passwords can write its ledger",
        || {
            let mut runners = Vec::new();
            for path in files(r"^usr/lib/systemd/system/[^/]+\.service$") {
                let unit = text(path);
                assert_eq!(ledger_defects(path, unit), [""; 0]);
                if unit.contains("mios-credential apply") {
                    runners.push(path);
                }
            }
            // The IDE's unit takes what the reconciler wrote and applies nothing itself.
            assert!(
                runners.contains(&APPLY_UNIT) && !runners.iter().any(|p| p.contains("mios-agents"))
            );
            let good = text(APPLY_UNIT);
            let paths = Regex::new("(?m)^ReadWritePaths=.*$")?;
            for (bad, why) in [
                (
                    paths.replace(good, "ReadWritePaths=/run /etc").into_owned(),
                    "read-only",
                ),
                (
                    good.replace("[Service]", "[Service]\nProtectHome=yes"),
                    "hidden",
                ),
            ] {
                let found = ledger_defects("x", &bad);
                assert!(
                    found.len() == 1 && found[0].contains(why),
                    "{why}: {found:?}"
                );
            }
            Ok(())
        },
    ),
    (
        "the reconciler keeps open sessions and can write every home",
        || {
            let unit = text(APPLY_UNIT);
            let command = setting(&[
                "units",
                "mios-credential-apply.service",
                "Service",
                "ExecStart",
            ]);
            let command = command.as_str().unwrap();
            assert!(command.split(' ').any(|arg| arg == "--no-restart"));
            assert_eq!(unit_values(unit, "Service", "ExecStart"), [command]);
            assert_eq!(unit_values(unit, "Service", "ProtectSystem"), ["strict"]);
            let writable = unit_values(unit, "Service", "ReadWritePaths").join(" ");
            let writable: Vec<&str> = writable.split(' ').collect();
            for path in ["-/var/home", "-/home", "/run", "/etc"] {
                assert!(writable.contains(&path), "{path}");
            }
            // systemd ranks a ProtectHome= mount above ReadWritePaths=, also a read-only one.
            let home = unit_values(unit, "Service", "ProtectHome");
            assert!(home.is_empty() || home == ["no"], "{home:?}");
            Ok(())
        },
    ),
    (
        "the web terminals take no login and share their socket with the Portal",
        || {
            let unit = |name: &str| text(&format!("usr/lib/systemd/system/{name}.service"));
            for name in ["mios-ttyd-bash", "mios-ttyd-powershell", "mios-agent-pipe"] {
                let of = |key| unit_values(unit(name), "Service", key);
                assert!(
                    of("SupplementaryGroups")
                        .join(" ")
                        .contains("mios-agent-pipe"),
                    "{name}"
                );
                if name != "mios-agent-pipe" {
                    assert!(of("ImportCredential").is_empty(), "{name}");
                    assert_eq!(of("RuntimeDirectory"), [name]);
                }
            }
            Ok(())
        },
    ),
    ("the Portal queues a save that root can check", || {
        need!("python3");
        let dir = tempfile::tempdir()?;
        let script = r#"
import os, sys
sys.path.insert(0, "usr/lib/mios")
import mios_credentials as mc
inbox = sys.argv[1]
rows = {"identity.default_password": 'new "pw"', "tailscale.serve.enabled": True}
for where, proof in ((inbox, ""), (inbox + "/absent", "fixture")):
    try:
        mc.inbox_submit({"paths": {"run_credential_inbox_dir": where}}, rows, proof)
        sys.exit("queued without a login or an inbox")
    except mc.CredentialError:
        assert os.listdir(inbox) == []
for password, proof in (('new "pw"', "fixture"), ('fixture "quoted" \\ save', "fixture login")):
    rows["identity.default_password"] = password
    print(mc.inbox_submit({"paths": {"run_credential_inbox_dir": inbox}}, rows, proof))"#;
        let queued = run("python3")
            .args(["-c", script])
            .args([dir.path()])
            .ok()?;
        // The first proof is the one the tests of the program that reads it hold too; the second is the
        // HMAC-SHA256 of the two lines, keyed by the login.
        let want = [
            (
                r#"new "pw""#,
                r#""new \"pw\"""#,
                "a02462008f3d1e1b92502729f06172640fe156f4047a877d91224326816043f3",
            ),
            (
                r#"fixture "quoted" \ save"#,
                r#""fixture \"quoted\" \\ save""#,
                "d51422ceab6fa3b8b051e1902f4e68b0fc794f414e8b0c3a6e8e81bc07379d98",
            ),
        ];
        assert_eq!(queued.lines().count(), want.len());
        assert_eq!(fs::read_dir(dir.path())?.count(), want.len());
        let unguessable = Regex::new(r"^\d+-[0-9a-f]{32}\.toml$")?;
        for (name, (password, written, proof)) in queued.lines().zip(want) {
            assert!(unguessable.is_match(name), "guessable: {name}");
            let request = dir.path().join(name);
            assert_eq!(fs::metadata(&request)?.permissions().mode() & 0o777, 0o600);
            let request = fs::read_to_string(request)?;
            lacks(&request, &["fixture login"])?;
            let read: toml::Table = request.parse()?;
            assert_eq!(
                read["identity"]["default_password"].as_str(),
                Some(password)
            );
            assert_eq!(
                request,
                format!("identity.default_password = {written}\ntailscale.serve.enabled = true\nrequest.proof = \"{proof}\"\n")
            );
        }
        Ok(())
    }),
    (
        "the forge's first boot leaves the password to the reconciler",
        || {
            need!("python3");
            let dir = tempfile::tempdir()?;
            let at = |name: &str| dir.path().join(name);
            let script = text("usr/libexec/mios/forge-firstboot.sh")
                .replace(
                    "/usr/libexec/mios/mios-credential",
                    at("cred").to_str().unwrap(),
                )
                .replace("/var/lib/mios", at("var").to_str().unwrap())
                .replace("/etc/mios", at("etc").to_str().unwrap());
            lacks(
                &script,
                &[
                    "install.env",
                    "PASSWORD",
                    " --password ",
                    "openssl",
                    "curl",
                    "git -C /",
                ],
            )?;
            write(&at("firstboot"), &script);
            let log = |name: &str, more: &str| {
                let script = format!("#!/bin/sh\necho \"$*\" >>\"$0.calls\"\n{more}\n");
                stand_in(dir.path(), name, &script);
            };
            for tool in ["shared", "logger", "install", "systemctl"] {
                log(tool, "");
            }
            log("podman", "exit 1"); // The step after the password: no runner token.
            for (code, why) in [
                (1, "operator/repository could not be verified"),
                (0, "runner registration token creation failed"),
            ] {
                let answers = "case \"$*\" in *forge_http) echo 3000;; *loopback) echo 127.0.0.1;; get*url) ;; get*) echo x.service;;";
                log("cred", &format!("{answers} apply*) exit {code};; esac"));
                fs::remove_file(at("cred.calls")).ok();
                run("bash")
                    .args([at("firstboot")])
                    .path_first(dir.path())
                    .env("MIOS_SHARED_DATA_BIN", at("shared"))
                    .refused(why)?;
                let calls = fs::read_to_string(at("cred.calls"))?;
                let done: Vec<&str> = calls.lines().filter(|c| !c.starts_with("get ")).collect();
                assert_eq!(done, ["apply --wait --bootstrap forge"]);
                assert_eq!(
                    at("podman.calls").exists(),
                    code == 0,
                    "went on without a verified login"
                );
                assert!(!at("var").exists());
            }
            let asked = fs::read_to_string(at("podman.calls"))?;
            assert!(
                asked.trim().ends_with("actions generate-runner-token")
                    && asked.lines().count() == 1
            );
            Ok(())
        },
    ),
    // ---------------------------------------------------------------- what the installer records
    (
        "the installer records the account and the password it was given",
        || {
            need!("python3");
            let typed = "fixture \"typed\" \\ pw";
            let skel = text("etc/skel/.config/mios/mios.toml");
            for script in installers() {
                let (account, credential) = (
                    function(&script, "write_host_identity"),
                    function(&script, "write_operator_credential"),
                );
                has(&script, &["write_host_identity \"${LINUX_USER}\""])?;
                let staging = function(&script, "stage_user_profile_artifacts");
                assert!(
                    staging.find("write_operator_credential \"${LINUX_USER}\"")
                        > staging.rfind("seed_user_skel_for_all_accounts"),
                    "a later copy of the template erases the password"
                );
                // The forge's admin is the operator: nothing asks for another one.
                lacks(
                    &script,
                    &[
                        "_FORGE_ADMIN_",
                        "FORGE_ADMIN_USER=",
                        "Forge admin",
                        "forge/admin-password",
                    ],
                )?;

                let dir = tempfile::tempdir()?;
                let stubs = "log_ok() { :; }; log_warn() { :; }; log_err() { echo \"$*\" >&2; }; PROFILE_DIR=\"$1\"\n\
                         getent() { echo \"fixop:x:1000:1000::$1:/bin/bash\"; }; sudo() { shift 2; \"$@\"; }\n";
                let stubs = stubs.replace("::$1:", &format!("::{}:", dir.path().display()));
                let call = |code: &str, value: &str| {
                    let code = format!("{stubs}{account}{credential}{code}");
                    let command = run("bash").args(["-c", &code, "_"]).args([dir.path()]);
                    command.args([value])
                };
                let host = "write_host_identity \"$2\"";
                call(host, "fixop").ok()?;
                for name in ["x\"\n[evil]", "Root"] {
                    call(host, name).refused("not a plain Linux account name")?;
                }
                let written: toml::Table =
                    fs::read_to_string(dir.path().join("mios.d/10-identity.toml"))?.parse()?;
                assert_eq!(written, "identity.username = 'fixop'".parse()?);

                let tier = dir.path().join(".config/mios/mios.toml");
                write(&tier, skel);
                let person = "USER_PASSWORD=\"$2\"; write_operator_credential fixop";
                call(person, typed).ok()?;
                for bad in ["fixture\nnewline", ""] {
                    call(person, bad).refused("not recorded")?;
                }
                let mut want: toml::Table = skel.parse()?;
                let identity = want.entry("identity").or_insert(toml::Table::new().into());
                identity
                    .as_table_mut()
                    .unwrap()
                    .insert("default_password".into(), typed.into());
                assert_eq!(fs::read_to_string(&tier)?.parse::<toml::Table>()?, want);
                assert_eq!(fs::metadata(&tier)?.permissions().mode() & 0o777, 0o600);
            }
            Ok(())
        },
    ),
    ("no image build makes, takes or asks for a password", || {
        let user = text("automation/11-user.sh");
        has(user, &["usermod -p '!*' \"${C_USER}\""])?;
        lacks(
            user,
            &[
                "openssl passwd",
                "chpasswd",
                "_mios_cred hash",
                "MIOS_IDENTITY_USERNAME:-mios",
            ],
        )?;
        lacks(
            text("automation/build-mios.sh"),
            &["--build-arg MIOS_PASSWORD_HASH="],
        )?;
        let driver = "usr/libexec/mios/mios-build-driver";
        for path in ["Containerfile", "Justfile", driver] {
            let never = [
                "ARG MIOS_USER_PASSWORD_HASH",
                "--build-arg MIOS_USER_PASSWORD_HASH",
                "id=mios_user_password_hash",
                "bake-hash",
                "$_MIOS_CRED hash)",
            ];
            lacks(text(path), &never).map_err(|why| format!("{path}: {why}"))?;
        }
        lacks(
            text(driver),
            &[
                "_hash_password",
                ":-mios}",
                "default: 'mios'",
                "tee /etc/mios/secrets.env",
                "read -rsp",
            ],
        )?;
        // The account "user" with the password "user" is gone from the first boot.
        no_match(
            text("usr/libexec/mios/mios-ai-firstboot"),
            &[
                r#""name":\s*"user""#,
                r#"raw_pwd == "user""#,
                r#"default_password",\s*"user""#,
            ],
        )
    }),
    // ---------------------------------------------------------------- the settings page, install.env and the login shell
    (
        "the settings page keeps a password that was left blank",
        || {
            need!("node");
            let script = r#"
import { readFileSync } from "node:fs";
const lib = process.cwd() + "/usr/lib/mios/ts/portal/";
const toml = await import(lib + "toml.ts"), settings = await import(lib + "settings.ts");
const shipped = readFileSync("usr/share/mios/mios.toml", "utf8");
const m = settings.makeModel(shipped, toml.parseToml(shipped), null);
for (const id of ["identity.default_password", "ttyd.auth_pass", "ttyd.require_auth"]) {
  const path = settings.splitPath(id);
  const mark = 'data-field="' + toml.pathId(path) + '"';
  const pages = [path.slice(0, -1), path.slice(0, -2)].map(toml.pathId).filter(Boolean);
  const shown = pages.some((page) => settings.settingsPage(m, '#', page, "", -1).includes(mark));
  const f = shown && settings.fieldOf(m, path);
  console.log(id, shown && f.kind, shown && settings.readControl(f, "", "<redacted>"));
}"#;
            let seen = run("node")
                .args(["--no-warnings", "--input-type=module", "-e", script])
                .ok()?;
            assert_eq!(
                seen,
                "identity.default_password secret <redacted>\nttyd.auth_pass secret <redacted>\n\
             ttyd.require_auth false false\n"
            );
            Ok(())
        },
    ),
    ("install.env never gets a secret from the settings", || {
        let resolver = tempfile::tempdir()?;
        // userenv.sh names the installed settings in MIOS_TOML, which would win over --root.
        let real = format!(
            "#!/bin/sh\nunset MIOS_TOML\nexec bash '{}/tools/lib/native.sh' mios-resolver \"$@\"\n",
            repo().display()
        );
        let real = stand_in(resolver.path(), "resolver", &real);
        if run(&real).args(["--help"]).done()?.code == 127 {
            return skip("mios-resolver is not built");
        }
        let secrets = run("bash")
            .args([SYNC, "--secret-keys"])
            .env("MIOS_ROOT", repo())
            .ok()?;
        has(
            &secrets,
            &["MIOS_IDENTITY_DEFAULT_PASSWORD\n", "MIOS_TTYD_AUTH_PASS\n"],
        )?;
        let sync = run("bash")
            .args([SYNC, "--dry-run"])
            .env("MIOS_ROOT", repo())
            .env("MIOS_RESOLVER_BIN", real)
            .env("MIOS_IDENTITY_DEFAULT_PASSWORD", "fixture-leak-a")
            .env("MIOS_TTYD_AUTH_PASS", "fixture-leak-b")
            .limit(300);
        let written = no_leak(sync)?;
        has(&written, &["MIOS_IDENTITY_USERNAME="])?;
        let leaked = written.lines().filter_map(|line| line.split_once('='));
        assert_eq!(
            leaked
                .filter(|(key, _)| secrets.lines().any(|s| s == *key))
                .count(),
            0
        );
        Ok(())
    }),
    (
        "install.env is replaced only by a safe file, and no refusal shows a secret",
        || {
            let dir = tempfile::tempdir()?;
            let at = |name: &str| dir.path().join(name);
            write(&at("usr/share/mios/mios.toml"), SECRETS);
            write(&at("usr/lib/mios/userenv.sh"), "");
            let run_with = |script: &Path, args: &[&str], native: &str| {
                run("bash")
                    .args([script])
                    .args(args)
                    .env("MIOS_ROOT", dir.path())
                    .env("MIOS_RESOLVER_BIN", at("resolver"))
                    .env("MIOS_MIGRATION_USE_RUST_RESOLVER_INSTALL_ENV", native)
            };
            let resolves = |more: &str| {
                stand_in(
                    dir.path(),
                    "resolver",
                    &format!("#!/bin/sh\ncat <<'X'\n{PUBLIC_ENV}{more}\nX\n"),
                );
            };
            let script = repo().join(SYNC);
            resolves("MIOS_X=1");
            has(
                &run_with(&script, &["--dry-run"], "true").ok()?,
                &["MIOS_AI_MODEL=m\n", "MIOS_X=1\n"],
            )?;
            for (line, why) in [
                (
                    "MIOS_IDENTITY_DEFAULT_PASSWORD=fixture-leak",
                    "emitted a secret key (MIOS_IDENTITY_DEFAULT_PASSWORD)",
                ),
                ("MIOS_X=fixture-leak two", "non-bare value for MIOS_X"),
            ] {
                resolves(line);
                lacks(
                    &run_with(&script, &["--dry-run"], "true").refused(why)?,
                    &["fixture-leak"],
                )?;
            }

            // Its last check before the file is replaced, on a writer that lets everything through.
            let (from, to) = (
                "generate_selected_env > \"$TMP\"",
                "cat \"$PLANTED\" > \"$TMP\"",
            );
            let whole = text(SYNC);
            assert_eq!(whole.matches(from).count(), 1);
            let planted = at("sync.sh");
            write(
                &planted,
                &whole
                    .replace(from, to)
                    .replace("/etc/mios/", &format!("{}/", at("etc").display())),
            );
            for native in ["true", "false"] {
                for (line, refusal) in [
                    ("MIOS_TTYD_AUTH_PASS=\"fixture-leak\"", Some("SELFTEST")),
                    (
                        "MIOS_TTYD_AUTH_PASS=fixture-leak",
                        Some("SELFTEST secret present"),
                    ),
                    ("MIOS_X='unterminated", Some("SELFTEST")),
                    ("MIOS_X=bare", None),
                ] {
                    write(&at("etc/install.env"), "MIOS_OLD=kept\n");
                    write(&at("planted"), &format!("{line}\n"));
                    let run = run_with(&planted, &[], native).env("PLANTED", at("planted"));
                    let want = match refusal {
                        Some(why) => {
                            lacks(&run.refused(why)?, &["fixture-leak"])?;
                            "MIOS_OLD=kept\n".into()
                        }
                        None => run.ok().map(|_| format!("{line}\n"))?,
                    };
                    assert_eq!(
                        fs::read_to_string(at("etc/install.env"))?,
                        want,
                        "{line}, {native}"
                    );
                    assert_eq!(
                        fs::read_dir(at("etc"))?.count(),
                        1,
                        "a draft was left behind"
                    );
                }
            }
            Ok(())
        },
    ),
    (
        "a login shell gets every setting but the listed secrets",
        || {
            need!("python3");
            let shell = |listed: &str, end: fn(Run) -> Said| {
                let tiers = Tiers::new(&format!("{SETTINGS}{listed}"));
                let emit = run("python3").args(["usr/lib/mios/mios_toml.py", "--emit=shell"]);
                end(tiers.env(emit))
            };
            let names = [
                "MIOS_IDENTITY_DEFAULT_PASSWORD=",
                "MIOS_DEFAULT_PASSWORD=",
                "MIOS_TTYD_AUTH_PASS=",
            ];
            let safe = shell(SECRETS, no_leak)?;
            has(&safe, &["export MIOS_IDENTITY_USERNAME=fixop\n"])?;
            lacks(&safe, &names)?;
            // The list in the settings decides, and a listed name covers its other spellings.
            let one = shell(&SECRETS.replace(", \"MIOS_TTYD_AUTH_PASS\"", ""), Run::ok)?;
            has(&one, &names[2..])?;
            lacks(&one, &names[..2])?;
            has(&shell("", Run::ok)?, &names)?;
            let shipped = setting(&["security", "secret_keys", "keys"]).to_string();
            has(
                &shipped,
                &[
                    "\"MIOS_IDENTITY_DEFAULT_PASSWORD\"",
                    "\"MIOS_TTYD_AUTH_PASS\"",
                ],
            )
        },
    ),
    (
        "a shown settings file has no secret in it, or is not shown",
        || {
            need!("python3");
            let tiers = Tiers::new(SECRETS);
            let own =
                "[identity]\ndefault_password = \"fixture-leak-pw\"  # c\nusername = \"fixop\"\n\
                   [ttyd]\nauth_pass = \"\"\"\nfixture-leak-tty\n\"\"\"\n";
            let redacted = "[identity]\ndefault_password = \"<redacted>\"\nusername = \"fixop\"\n\
                        [ttyd]\nauth_pass = \"<redacted>\"\n";
            let show = |tiers: &Tiers, layer: &str| {
                tiers.put("user.toml", layer);
                let arg = format!("--redact-toml={}", tiers.at("user.toml").display());
                tiers.env(run("python3").args(["usr/lib/mios/mios_toml.py", &arg]))
            };
            assert_eq!(no_leak(show(&tiers, own))?, redacted);
            let broken = "[identity]\ndefault_password = \"fixture-leak-pw\"\nbroken = \n";
            lacks(
                &show(&tiers, broken).refused("layer withheld")?,
                &["fixture-leak"],
            )?;
            let unlisted = Tiers::new("");
            lacks(
                &show(&unlisted, own).refused("secret_keys] is unresolved")?,
                &["fixture-leak"],
            )?;

            // --show-source prints each file that way.
            tiers.put("usr/lib/mios/userenv.sh", "");
            tiers.put("usr/share/mios/mios.toml", SECRETS);
            tiers.put("home/.config/mios/mios.toml", own);
            stand_in(
                tiers.0.path(),
                "resolver",
                &format!("#!/bin/sh\nprintf '%s' '{PUBLIC_ENV}'\n"),
            );
            let show = run("bash")
                .args([SYNC, "--show-source", "--dry-run"])
                .env("MIOS_ROOT", tiers.0.path())
                .env("HOME", tiers.at("home"))
                .env("MIOS_RESOLVER_BIN", tiers.at("resolver"));
            has(
                &no_leak(show)?,
                &[
                    redacted,
                    "# ===== generated install.env =====\nMIOS_IDENTITY_USERNAME=u\n",
                ],
            )
        },
    ),
    // ---------------------------------------------------------------- the rescue stick
    (
        "the rescue stick signs in with the rendered login or none",
        || {
            const SCRIPT: &str = "usr/share/mios/ventoy/autorun/01-sysrescue-firstboot.sh";
            let other = bootstrap()
                .map(|dir| theirs(&dir, "field/resources/autorun/01-sysrescue-firstboot.sh"));
            for script in [text(SCRIPT).to_owned()].into_iter().chain(other) {
                let end = script.find("# 1. SSH host keys").unwrap();
                let block = &script[script.find("MIOS_USER=\"\"").unwrap()..end];
                let dir = tempfile::tempdir()?;
                let code = format!(
                    "set -euo pipefail\n{block}\necho \"$MIOS_USER|$_mios_sysrescue_password\""
                );
                let boot = || {
                    run("bash")
                        .args(["-c", &code])
                        .args([dir.path().join("autorun0")])
                        .done()
                };
                write(
                    &dir.path().join("mios-sysrescue.env"),
                    &format!("SR_USER='{HOST_USER}'\nSR_PASS='{PASSWORD}'\n"),
                );
                assert_eq!(boot()?.out, format!("{HOST_USER}|{PASSWORD}\n"));
                fs::remove_file(dir.path().join("mios-sysrescue.env"))?;
                let none = boot()?;
                assert_eq!(none.out, "|\n");
                has(&none.err, &["no SSOT credential"])?;
            }
            Ok(())
        },
    ),
    (
        "the rescue stick's files get the login from the settings, or stay as they are",
        || {
            let root = need!(bootstrap).join("field/resources/ventoy");
            let names = [
                "sysrescue_grub.cfg",
                "sysrescue_syslinux.cfg",
                "mios-kickstart.cfg",
            ];
            let whole = names.map(|name| theirs(&root, name)).join("\n");
            no_match(
                &whole,
                &[
                    r"\b(rootpass|userpass)=mios\b",
                    r"(?m)^password rescue mios\b",
                    r"(?m)^user .*--password=",
                ],
            )?;
            assert!(Regex::new(r"(?m)^user --name=__mios_ks_user__ \S+ --lock$")?.is_match(&whole));
            need!("pwsh");
            let render = |tiers: &Tiers| {
                for name in names {
                    tiers.put(&format!("stick/ventoy/{name}"), &theirs(&root, name));
                }
                let script = root.join("Render-Sysrescue.ps1");
                tiers.pwsh(&["-File", script.to_str().unwrap()]).args([
                    Path::new("-TargetRoot"),
                    &tiers.at("stick"),
                    Path::new("-TomlPath"),
                    &tiers.at("vendor.toml"),
                ])
            };
            let tiers = Tiers::layered();
            render(&tiers).ok()?;
            let grub = tiers.read("stick/ventoy/sysrescue_grub.cfg");
            has(
                &grub,
                &[
                    &format!("rootpass={PASSWORD}"),
                    "password rescue fixturewipe",
                ],
            )?;
            lacks(&grub, &["__MIOS_SR_"])?;
            let user = format!(r"(?m)^user --name={HOST_USER} \S+ --iscrypted --password=\$6\$");
            assert!(Regex::new(&user)?.is_match(&tiers.read("stick/ventoy/mios-kickstart.cfg")));
            let login = tiers.read("stick/mios-sysrescue.env");
            has(
                &login,
                &[
                    &format!("SR_USER='{HOST_USER}'"),
                    &format!("SR_PASS='{PASSWORD}'"),
                ],
            )?;

            let tiers = Tiers::new(&VENDOR.replace(VENDOR_PASSWORD, ""));
            render(&tiers).refused("default_password")?;
            has(
                &tiers.read("stick/ventoy/sysrescue_grub.cfg"),
                &["__MIOS_SR_ROOTPASS__"],
            )?;
            assert!(!tiers.at("stick/mios-sysrescue.env").exists());
            Ok(())
        },
    ),
    // ---------------------------------------------------------------- Windows
    (
        "the Windows answer file takes its accounts from the settings, or is not written",
        || {
            let root = need!(bootstrap).join("field/autounattend");
            need!("pwsh");
            let render = |tiers: &Tiers, more: &[&str]| {
                let script = root.join("New-MiOSAutounattend.ps1");
                let paths = [tiers.at("vendor.toml"), tiers.at("answer.xml")]
                    .map(|p| p.display().to_string());
                tiers
                    .pwsh(&[
                        "-File",
                        script.to_str().unwrap(),
                        "-TomlPath",
                        &paths[0],
                        "-OutXml",
                        &paths[1],
                    ])
                    .args(["-ObfuscatePasswords"])
                    .args(more)
            };
            // What Windows reads: the accounts, the automatic sign-in and the two scripts.
            let read = r#"$ErrorActionPreference = 'Stop'
$x = [xml](Get-Content -Raw "$env:MIOS_FIXTURE/answer.xml")
function Text($v) { [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($v)) }
function Plain($n) { $v = Text $n.Value
  if ($n.PlainText -ne 'false' -or -not $v.EndsWith('Password')) { throw 'not obfuscated' }
  $v.Substring(0, $v.Length - 8) }
foreach ($a in $x.GetElementsByTagName('LocalAccount')) { "account $($a.Name) $(Plain $a.Password)" }
$l = $x.GetElementsByTagName('AutoLogon')[0]
"sign-in $($l.Enabled) $($l.Username) $(Plain $l.Password) $($l.LogonCount)"
foreach ($n in $x.SelectNodes("//*[local-name()='Name' or local-name()='Username']")) { "name <$($n.InnerText)>" }
Text $x.GetElementsByTagName('FirstLogonScript')[0].InnerText
Text $x.GetElementsByTagName('SpecializeScript')[0].InnerText"#;
            let sign_in = format!("sign-in true {HOST_USER} {PASSWORD} 9999999");
            let tiers = Tiers::layered();
            render(&tiers, &[]).ok()?;
            let seen = tiers.pwsh(&["-Command", read]).ok()?;
            let accounts: Vec<_> = seen.lines().filter(|l| l.starts_with("account ")).collect();
            assert_eq!(accounts, [format!("account {HOST_USER} {PASSWORD}")]);
            has(
                &seen,
                &[
                    &sign_in,
                    "/v AutoLogonCount /f",
                    &format!("$_.Name -ne ''{HOST_USER}''"),
                    &format!("/ru \"{SERVICE}\" /rp \"{PASSWORD}\""),
                ],
            )?;
            lacks(
                &seen,
                &[
                    "name <mios>",
                    "name <user>",
                    "name <password>",
                    "name <mios-sudo>",
                    "name <Administrator>",
                ],
            )?;

            // The installer's own copy of the settings yields to what this machine resolved.
            let copy = Tiers::new(VENDOR);
            let resolved = tiers.at("resolved.json").display().to_string();
            tiers
                .env(miosd("mios-credential"))
                .args(["win-json", "--out", &resolved])
                .ok()?;
            render(&copy, &["-ResolvedJson", &resolved]).ok()?;
            has(&copy.pwsh(&["-Command", read]).ok()?, &[&sign_in])?;

            for (value, key) in [
                (VENDOR_PASSWORD, "identity.default_password"),
                ("fixture-vendor-user", "identity.username"),
                (SERVICE, "autounattend.service.svc_user"),
            ] {
                let tiers = Tiers::new(&VENDOR.replace(value, ""));
                lacks(&render(&tiers, &[]).refused(key)?, &[VENDOR_PASSWORD])?;
                assert!(!tiers.at("answer.xml").exists(), "{key}");
            }
            Ok(())
        },
    ),
    (
        "the Windows setup hands its sign-in to the person's account",
        || {
            let root = need!(bootstrap).join("field/autounattend");
            need!("pwsh");
            let tiers = Tiers::layered();
            fs::create_dir(tiers.at("scripts"))?;
            let script = r#"$ErrorActionPreference = 'Stop'
$at = $env:MIOS_FIXTURE; . "ROOT/MiOS-Provision.lib.ps1"
$ast = [Management.Automation.Language.Parser]::ParseFile("ROOT/New-MiOSISO.ps1", [ref]$null, [ref]$null)
$fn = $ast.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Set-MiOSProvisionWiring' }, $true)
Invoke-Expression $fn.Extent.Text
$t = Read-MiosToml -Path "$at/vendor.toml"
Set-MiOSProvisionWiring -Mount "$at/scripts" -ScriptsDst "$at/scripts" -Toml $t | Out-Null
New-MiOSHostServiceCommands -Toml $t"#;
            let services = tiers
                .pwsh(&["-Command", &script.replace("ROOT", root.to_str().unwrap())])
                .ok()?;
            has(
                &services,
                &[&format!("/ru \"{SERVICE}\" /rp \"{PASSWORD}\"")],
            )?;
            has(
                &tiers.read("scripts/mios-provision.cmd"),
                &[
                    &format!("set \"ALUSER={HOST_USER}\""),
                    &format!("set \"ALPW={PASSWORD}\""),
                    &format!("if \"%SVCUSER%\"==\"\" set \"SVCUSER={SERVICE}\""),
                    // Setup runs as the service account; then the person's is staged, for administrators only.
                    "/v DefaultUserName /t REG_SZ /d \"%SVCUSER%\"",
                    "MiOS\\AutoLogon\" /v User /t REG_SZ /d \"%ALUSER%\"",
                    "MiOS\\AutoLogon\" /v Persistent /t REG_DWORD /d 1",
                    "S-1-5-32-544",
                ],
            )
        },
    ),
    (
        "the old Windows preset converter refuses before it reads or writes",
        || {
            let root = need!(bootstrap).join("field/autounattend");
            need!("pwsh");
            let tiers = Tiers::layered();
            let [script, preset] =
                ["ConvertTo-MiOSPreset.ps1", "presets/mios-xbox.xml"].map(|n| root.join(n));
            let refusal = tiers
                .pwsh(&[
                    "-File",
                    script.to_str().unwrap(),
                    "-InputPreset",
                    preset.to_str().unwrap(),
                ])
                .args([
                    Path::new("-OutputPreset"),
                    &tiers.at("out.xml"),
                    Path::new("-TomlPath"),
                    &tiers.at("vendor.toml"),
                ])
                .refused("retired")?;
            assert!(!tiers.at("out.xml").exists());
            lacks(&refusal, &[PASSWORD])
        },
    ),
    ("the Windows scripts fall back to no built-in login", || {
        let root = need!(bootstrap);
        let field = |name: &str| theirs(&root, &format!("field/autounattend/{name}"));
        for name in [
            "MiOS-Provision.lib.ps1",
            "New-MiOSAutounattend.ps1",
            "ConvertTo-MiOSPreset.ps1",
            "New-MiOSISO.ps1",
            "MiOS-Provision.ps1",
            "Deploy-MiOSXbox.ps1",
            "Invoke-MiOSProvision.ps1",
        ] {
            no_match(
                &field(name),
                &[
                    r"Get-Toml \$Toml 'identity\.(username|default_password)' '(mios|user)'",
                    r"'autounattend\.service\.svc_(user|password)' '(mios-sudo|mios|user)'",
                    r"@\{u='mios';p=",
                    r"Cfg 'identity\.default_password' '(user|mios)'",
                ],
            )
            .map_err(|why| format!("{name}: {why}"))?;
        }
        has(
            &field("MiOS-Provision.ps1"),
            &[
                r"HKLM:\SOFTWARE\MiOS\AutoLogon",
                "Remove-ItemProperty -Path $winlogon -Name AutoLogonCount",
            ],
        )?;
        let installer = theirs(&root, "build-mios.ps1");
        no_match(
            &installer,
            &[
                r"return '\$6\$",
                r"return @\{ Hash = ''; Plain = '[^']+' \}",
            ],
        )?;
        has(&installer, &["no login credential in any mios.toml layer"])?;
        // The tracked preset names no account and holds no password.
        let preset = field("MiOS-Xbox.xml");
        no_match(
            &preset,
            &[
                r"<(\w+:)?(Name|Username)>\s*(mios|user|password|mios-sudo|Administrator)\s*</",
                r"(?s)<Password>(?:[^<]|<[^/V]|</[^P])*<Value>\s*[^<\s]",
            ],
        )
    }),
    (
        "the Windows installer sends the password hash over stdin alone",
        || {
            let script = text("build-mios.ps1");
            let block = &script[script.find("# -- Phase 7 -- Write identity").unwrap()..];
            let block = &block[..block.find("End-Phase 7").unwrap()];
            for name in ["$identB64", "$hostB64"] {
                let mut uses = block
                    .lines()
                    .map(str::trim)
                    .filter(|line| line.contains(name) && !line.starts_with(&format!("{name} =")))
                    .peekable();
                assert!(uses.peek().is_some(), "{name} is never sent");
                for line in uses {
                    assert!(
                        line.starts_with(&format!("{name} | &")),
                        "on a command line: {line}"
                    );
                }
            }
            lacks(block, &["Invoke-DistroSh"])
        },
    ),
];
#[test]
fn credential_apply() {
    table(CASES);
}
