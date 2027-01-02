// AI-hint: Tests of credential reads, the login store, SSH keys and the shipped password defaults, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/security_accounts.rs, src/mios-rs/mios-runtime/src/shared/mios_credentials.rs, usr/lib/mios/mios_credentials.py
use crate::support::*;
use std::{fs, os::unix::fs::PermissionsExt};

const VENDOR: &str = r#"
[identity]
username = "vendor-user"
default_password = "vendor-pass"
[autounattend]
autologon_user = ""
[autounattend.service]
enable = true
svc_user = "svc"
svc_password = ""
[security.operator_tier]
values = ["identity.default_password"]
toggles = ["tailscale.serve.enabled"]
[tailscale.serve]
enabled = false
[network]
loopback = "127.0.0.1"
[ports]
forge_http = 8400
[units]
forge = "mios-forge.service"
[services.forge]
initial_repo = "mios"
"#;
/// What the Python programs of the first boot read, through the library they share.
const LIBRARY: &str = r#"
import json, sys
sys.path.insert(0, "usr/lib/mios")
import mios_credentials as mc
try:
    print(json.dumps(mc.resolve(mc.load())))
except mc.CredentialError as error:
    sys.exit(str(error))
"#;
/// miosd under the name of the settings reader it carries.
const READER: &str = r#"
for bin in "${MIOS_MIOSD_BIN:-}" "${MIOS_NATIVE_BIN_DIR:-}/miosd" src/mios-rs/target/{debug,release}/miosd; do
    [ -x "$bin" ] && exec -a mios-toml-get "$bin" "$@"
done
echo "miosd is not built" >&2
exit 127
"#;

/// The three layers of one machine in a temporary tree.
struct Layers(tempfile::TempDir);
impl Layers {
    fn new(vendor: &str, host: &str, user: &str) -> Layers {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        for (name, content) in [("v.toml", vendor), ("h.d/90.toml", host), ("u.toml", user)] {
            write(&dir.path().join(name), content);
        }
        Layers(dir)
    }
    fn reads(&self, mut run: Run) -> Run {
        for (name, file) in [
            ("MIOS_VENDOR_TOML", "v.toml"),
            ("MIOS_VENDOR_TOML_D", "v.d"),
            ("MIOS_HOST_TOML", "h.toml"),
            ("MIOS_HOST_TOML_D", "h.d"),
            ("MIOS_USER_TOML", "u.toml"),
            ("MIOS_USER_TOML_D", "u.d"),
        ] {
            run = run.env(name, self.0.path().join(file));
        }
        run.env("MIOS_BOOTSTRAP_BASE_TOML", "-")
            .env("MIOS_DB_AUTHORITATIVE", "0")
            .env("PYTHONDONTWRITEBYTECODE", "1")
    }
    fn tool(&self, args: &[&str]) -> Run {
        self.reads(miosd("mios-credential").args(args))
    }
    fn library(&self) -> Run {
        self.reads(run("python3").args(["-c", LIBRARY]))
    }
}

const CASES: &[Case] = &[
    (
        "the highest layer names the account and its password",
        || {
            let host = "[identity]\nusername = \"host-user\"\n";
            let layers = Layers::new(
                VENDOR,
                host,
                "[identity]\ndefault_password = \"user-pass\"\n",
            );
            assert_eq!(layers.tool(&["username"]).ok()?, "host-user\n");
            let file = layers.0.path().join("out.json");
            layers
                .tool(&["win-json", "--out", file.to_str().unwrap()])
                .ok()?;
            assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o600);
            let written: serde_json::Value = serde_json::from_str(&fs::read_to_string(&file)?)?;
            assert_eq!(written["scalars"]["identity.username"], "host-user");
            assert_eq!(written["scalars"]["identity.default_password"], "user-pass");

            let read: serde_json::Value = serde_json::from_str(&layers.library().ok()?)?;
            for (path, want) in [
                ("/username", "host-user"),
                ("/default_password", "user-pass"),
                ("/accounts/0/name", "host-user"),
                ("/accounts/0/password", "user-pass"),
                ("/service/user", "svc"),
                ("/service/password", "user-pass"),
                ("/autologon/user", "host-user"),
                ("/autologon/password", "user-pass"),
            ] {
                assert_eq!(read.pointer(path).unwrap(), want, "{path}");
            }
            assert_eq!(read["accounts"].as_array().unwrap().len(), 1);
            assert_eq!(read["autologon"]["persistent"], true);
            assert_eq!(read["autologon"]["count"], 9_999_999);

            let given = "$6$fixturesalt$fixturehashvalue";
            let hash = layers
                .tool(&["hash"])
                .env("MIOS_PASSWORD_HASH", given)
                .ok()?;
            assert_eq!(hash.trim(), given);
            if !installed("openssl") {
                return skip("openssl is not installed");
            }
            let hash = layers.tool(&["hash"]).ok()?;
            let salt = hash.strip_prefix("$6$").unwrap().split('$').next().unwrap();
            let again = run("openssl")
                .args(["passwd", "-6", "-salt", salt, "-stdin"])
                .input("user-pass\n")
                .ok()?;
            assert_eq!(hash, again);
            Ok(())
        },
    ),
    (
        "a credential that is missing or cannot be is refused by name",
        || {
            let whole = Layers::new(VENDOR, "", "");
            whole.tool(&["check"]).ok()?;
            whole.library().ok()?;
            for (from, to, key) in [
                ("\"vendor-pass\"", "\"\"", "identity.default_password"),
                ("\"vendor-user\"", "\"\"", "identity.username"),
                ("\"svc\"", "\"\"", "autounattend.service.svc_user"),
                (
                    "autologon_user = \"\"",
                    "autologon_user = \"ghost\"",
                    "autologon_user",
                ),
                (
                    "autologon_user = \"\"",
                    "autologon_user = \"SVC\"",
                    "is the service account",
                ),
                (
                    "autologon_user = \"\"",
                    "autologon_persistent = false",
                    "autologon_count",
                ),
            ] {
                let layers = Layers::new(&VENDOR.replacen(from, to, 1), "", "");
                for reader in [layers.tool(&["check"]), layers.library()] {
                    lacks(&reader.refused(key)?, &["vendor-pass"])?;
                }
            }
            let layers = Layers::new(&VENDOR.replace("vendor-pass", ""), "", "");
            let file = layers.0.path().join("out.json");
            for args in [
                &["hash"][..],
                &["check"],
                &["win-json", "--out", file.to_str().unwrap()],
            ] {
                let done = layers.tool(args).done()?;
                assert_eq!(done.code, 3, "{args:?}: {done:?}");
                has(&done.err, &["identity.default_password"])?;
            }
            assert!(!file.exists());
            Ok(())
        },
    ),
    (
        "the Portal takes the applied login and no published copy",
        || {
            const PORTAL: &str = r#"
import json, logging, os, sys
sys.path.insert(0, "usr/lib/mios")
import mios_credentials as mc
data = {"identity": {"username": "u", "default_password": "vendor-pass"},
        "paths": {"install_env": os.path.join(sys.argv[1], "install.env")}}
print(json.dumps(mc.portal_login(data, logging)))
"#;
            let dir = tempfile::tempdir()?;
            let login = || run("python3").args(["-c", PORTAL, dir.path().to_str().unwrap()]);
            let named = || {
                login()
                    .env("MIOS_PORTAL_PASSWORD", "x")
                    .env("MIOS_PORTAL_USER", "u")
            };
            let refused = |login: Run| -> Check {
                let done = login.done()?;
                assert_eq!((done.code, done.out.as_str()), (0, "[\"\", \"\"]\n"));
                has(&done.err, &["no applied credential"])
            };
            refused(login())?;
            let copy = "MIOS_PORTAL_PASSWORD=x\nMIOS_PORTAL_USER=u\n";
            write(&dir.path().join("install.env"), copy);
            refused(named())?;
            write(&dir.path().join("mios.portal.password"), "applied");
            write(&dir.path().join("mios.portal.user"), "someone");
            let applied = named().env("CREDENTIALS_DIRECTORY", dir.path()).done()?;
            assert_eq!(
                (applied.code, applied.out.as_str(), applied.err.as_str()),
                (0, "[\"applied\", \"someone\"]\n", "")
            );
            Ok(())
        },
    ),
    (
        "root takes only the switches of a named file, a person all of it",
        || {
            let own = "[tailscale.serve]\nenabled = true\n[network]\nloopback = \"10.9.9.9\"\n";
            let layers = Layers::new(VENDOR, "", own);
            let get = |key| layers.tool(&["get", key]);
            let root = run("id").args(["-u"]).ok()?.trim() == "0";
            assert_eq!(get("tailscale.serve.enabled").ok()?, "true\n");
            let loopback = get("network.loopback").ok()?;
            assert_eq!(loopback, if root { "127.0.0.1\n" } else { "10.9.9.9\n" });
            let person = |command: &[&str]| {
                // The checkout may be below a home that only root may enter.
                let drop = "setpriv --reuid=65534 --regid=65534 --clear-groups \
                            --inh-caps=+dac_read_search --ambient-caps=+dac_read_search";
                let drop = drop.split_whitespace().filter(|_| root);
                layers.reads(run("env").args(drop.chain(command.iter().copied())))
            };
            if !person(&["test", "-r", "tools/lib/miosd.sh"])
                .done()
                .is_ok_and(|done| done.code == 0)
            {
                return skip("setpriv cannot run a program as another account");
            }
            let get = |clear: &str| {
                let command = "tools/lib/miosd.sh mios-credential get network.loopback";
                let words = ["env", clear, command].map(str::split_whitespace);
                person(&words.into_iter().flatten().collect::<Vec<_>>())
            };
            assert_eq!(get("").ok()?, "10.9.9.9\n");
            // With no file named, it is the one in the person's own home.
            let own = "[network]\nloopback = \"10.8.8.8\"\n";
            write(&layers.0.path().join("home/.config/mios/mios.toml"), own);
            let got = get("-u MIOS_USER_TOML -u MIOS_USER_TOML_D")
                .env("HOME", layers.0.path().join("home"));
            assert_eq!(got.ok()?, "10.8.8.8\n");
            Ok(())
        },
    ),
    (
        "the settings readers agree, and none prints a password",
        || {
            let layers = Layers::new(VENDOR, "[ports]\nforge_http = 8411\n", "");
            let help = miosd("mios-credential").args(["--help"]).ok()?;
            has(&help, &["fail-closed credential reads"])?;
            for (section, key, want) in [
                ("network", "loopback", "127.0.0.1\n"),
                ("ports", "forge_http", "8411\n"),
                ("services.forge", "initial_repo", "mios\n"),
                ("identity", "username", "vendor-user\n"),
                ("units", "forge", "mios-forge.service\n"),
            ] {
                let name = format!("{section}.{key}");
                assert_eq!(layers.tool(&["get", &name]).ok()?, want, "{name}");
                let reader = run("bash").args(["-c", READER, "", section, key]);
                let script = run("usr/libexec/mios/mios-toml-get").args([section, key]);
                for other in [reader, script.env("MIOS_NATIVE_BIN_DIR", "")] {
                    assert_eq!(layers.reads(other).ok()?, want, "{name}");
                }
            }
            let done = layers.tool(&["get", "identity.default_password"]).done()?;
            assert_eq!((done.code, done.out.as_str()), (2, ""));
            has(&done.err, &["identity.default_password is a secret path"])?;
            lacks(&done.err, &["vendor-pass"])?;
            // As root the other reader would take root's own file, not the operator's.
            lacks(
                text("usr/libexec/mios/forge-firstboot.sh"),
                &["mios-toml-get"],
            )
        },
    ),
    (
        "the image trusts no key and no authority, and no saved page can add one",
        || {
            let list = |path: &[&str]| setting(path).as_array().unwrap().clone();
            let surfaces = list(&["security", "credential_apply", "surfaces"]);
            for name in ["ssh", "ssh_ca", "ssh_host_trust"] {
                assert!(surfaces.contains(&name.into()), "{name}");
            }
            assert_eq!(setting(&["auth", "existing_ssh_key"]).as_str(), Some(""));
            for authority in ["ca", "host_ca"] {
                assert_eq!(
                    setting(&["ssh", authority, "enabled"]).as_bool(),
                    Some(false)
                );
                assert_eq!(
                    setting(&["ssh", authority, "public_key"]).as_str(),
                    Some("")
                );
            }
            assert!(list(&["ssh", "mesh", "hosts"]).is_empty());
            let tier = |key| list(&["security", "operator_tier", key]);
            assert_eq!(tier("lines"), ["auth.existing_ssh_key".into()]);
            let open = [tier("values"), tier("toggles")].concat();
            assert!(!open
                .iter()
                .any(|key| key.as_str().unwrap().starts_with("ssh.")));
            Ok(())
        },
    ),
    (
        "sshd gets one hardened policy, and each keyword once",
        || {
            let render = |toml: &str| {
                let dir = tempfile::tempdir().unwrap();
                write(&dir.path().join("mios.toml"), toml);
                let [toml, root] = [dir.path().join("mios.toml"), dir.path().join("root")];
                let out = native("miosd")
                    .args(["render-sshd", "--toml"])
                    .args([&toml])
                    .args(["--root"])
                    .args([&root]);
                (dir, root, out)
            };
            let (_dir, root, out) = render(text("usr/share/mios/mios.toml"));
            out.ok()?;
            let vendor =
                fs::read_to_string(root.join("etc/ssh/sshd_config.d/05-mios-vendor.conf"))?;
            assert_eq!(vendor, "Include /usr/lib/ssh/sshd_config.d/*.conf\n");
            let mut files: Vec<String> = files(r"^usr/lib/ssh/sshd_config\.d/")
                .into_iter()
                .map(|path| text(path).to_owned())
                .collect();
            for folder in ["etc/ssh/sshd_config.d", "usr/lib/ssh/sshd_config.d"] {
                for entry in fs::read_dir(root.join(folder))? {
                    files.push(fs::read_to_string(entry?.path())?);
                }
            }
            let mut policy = std::collections::BTreeMap::new();
            for line in files.iter().flat_map(|file| file.lines()) {
                let Some((key, value)) = line.trim().split_once(char::is_whitespace) else {
                    continue;
                };
                let key = key.to_lowercase();
                if !key.starts_with('#') && !["port", "include"].contains(&key.as_str()) {
                    let twice = policy.insert(key.clone(), value.trim());
                    assert!(
                        twice.is_none(),
                        "{key} is set twice; the file order would decide"
                    );
                }
            }
            for (key, want) in [
                ("permitrootlogin", "no"),
                ("passwordauthentication", "no"),
                ("kbdinteractiveauthentication", "no"),
                ("authenticationmethods", "publickey"),
                ("x11forwarding", "no"),
                ("allowagentforwarding", "no"),
                ("allowtcpforwarding", "yes"),
                ("maxauthtries", "3"),
                ("trustedusercakeys", "/etc/ssh/mios-user-ca.pub"),
                (
                    "authorizedprincipalsfile",
                    "/usr/lib/ssh/mios-principals/%u",
                ),
            ] {
                assert_eq!(policy.get(key), Some(&want), "{key}");
            }

            let small = "[ports]\nssh = 8110\nssh_wsl = 2222\n[ssh]\nuser = \"agent\"\n\
                     [ssh.ca]\nca_file = \"/ca\"\nprincipals_dir = \"/p\"\n";
            for (line, key) in [
                ("user = \"agent\"\n", "ssh.user"),
                ("ca_file = \"/ca\"\n", "ssh.ca.ca_file"),
                ("principals_dir = \"/p\"\n", "ssh.ca.principals_dir"),
                ("ssh = 8110\n", "ports.ssh"),
            ] {
                let (_dir, _, out) = render(&small.replace(line, ""));
                out.refused(&format!("[{key}] is unset"))?;
            }
            // The build step labels for SELinux the ports the program writes.
            let step = text("automation/46-sshd-port.sh");
            let block =
                &step[step.find("_ssh_ports=(").unwrap()..step.find("mios_log \"Pin").unwrap()];
            let shipped = |key| setting(&["ports", key]).to_string();
            let [admin, usual] = [shipped("ssh"), shipped("ssh_wsl")];
            for (ssh, wsl, want) in [
                (admin.as_str(), usual.as_str(), &["8100", "22"][..]),
                ("22", "22", &["22"]),
                ("8110", "2222", &["8110", "2222"]),
            ] {
                let ports = small.replace("8110", ssh).replace("2222", wsl);
                let (_dir, root, out) = render(&ports);
                out.ok()?;
                let written =
                    fs::read_to_string(root.join("etc/ssh/sshd_config.d/09-mios-ssh-port.conf"))?;
                let lines: Vec<String> = want.iter().map(|port| format!("Port {port}")).collect();
                assert_eq!(written.lines().collect::<Vec<_>>(), lines);
                let labelled = run("bash")
                    .args(["-euc", &format!("{block}\necho \"${{_ssh_ports[*]}}\"")])
                    .env("MIOS_PORTS_SSH", ssh)
                    .env("MIOS_PORTS_SSH_WSL", wsl)
                    .ok()?;
                assert_eq!(labelled.trim(), want.join(" "));
            }
            let pinned = setting(&["ports", "categories", "admin", "pinned", "ssh_wsl"]);
            assert_eq!(pinned, setting(&["ports", "ssh_wsl"]));
            assert!(setting(&["ports"]).get("ssh_protocol").is_none());
            Ok(())
        },
    ),
    ("the SSH login is one account of no group", || {
        let login = setting(&["ssh", "user"]).as_str().unwrap();
        let rows: Vec<&str> = files(r"^usr/lib/sysusers\.d/")
            .into_iter()
            .flat_map(|path| text(path).lines())
            .filter(|line| {
                let mut words = line.split_whitespace();
                ["u", "u!", "m"].contains(&words.next().unwrap_or(""))
                    && words.next() == Some(login)
            })
            .collect();
        assert!(rows.len() == 1 && rows[0].starts_with('u'), "{rows:?}");
        Ok(())
    }),
    (
        "the generated settings of the build hold the name and no password",
        || {
            let secret = setting(&["security", "secret_keys", "keys"])
                .as_array()
                .unwrap();
            for path in ["automation/lib/globals.sh", "automation/lib/globals.ps1"] {
                let sets = |name: &str| {
                    let set = format!(r"(?m)(\b|_mios_input ){name}(:=|=|\+x\}}| MIOS_)|:{name} =");
                    regex::Regex::new(&set).unwrap().is_match(text(path))
                };
                assert!(sets("MIOS_IDENTITY_USERNAME"), "{path}");
                for name in secret.iter().map(|name| name.as_str().unwrap()) {
                    assert!(!sets(name), "{path} sets {name}");
                }
            }
            Ok(())
        },
    ),
];
#[test]
fn credentials() {
    table(CASES);
}
