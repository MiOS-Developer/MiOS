// AI-hint: Tests of the SELinux policy loader, the generated service keys and the drive key rotation, as one table of cases.
// AI-related: usr/libexec/mios/selinux-init, usr/lib/systemd/system/mios-secret-init.service, usr/lib/systemd/system/mios-luks-rotate.timer, src/mios-rs/mios-tests/src/security_accounts.rs
use crate::support::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    path::PathBuf,
};

const UNITS: &str = "usr/lib/systemd/system";
fn unit(name: &str) -> &'static str {
    text(&format!("{UNITS}/{name}"))
}
/// The words of KEY in [Unit].
fn needs(name: &str, key: &str) -> Vec<&'static str> {
    let values = unit_values(unit(name), "Unit", key);
    values.into_iter().flat_map(str::split_whitespace).collect()
}

/// The SELinux tools, with their state as files in $MOCK. Each call is one line in `calls`.
const SELINUX_TOOLS: &str = r#"#!/bin/bash
cd "$MOCK"; me="${0##*/}"; echo "$me $*" >> calls
fail() { printf '%s\n' "$@" >&2; exit 1; }
case "$me $*" in
getenforce*) cat mode ;;
logger*) ;;
mios-resolver*) read -r a b < ports; printf 'MIOS_PORTS_COCKPIT=%s\nMIOS_PORTS_COCKPIT_LINK=%s\n' "$a" "$b" ;;
"semodule -l") sed 's/$/ 1.0/' modules ;;
"semodule -i "*)
    shift; names="$(basename -a -s .pp "$@")"
    [[ ! -e broken ]] || fail "policy store is broken"
    bad="$(grep -xFf refused <<< "$names" | head -n 1)"
    [[ -z "$bad" ]] || fail "Failed to resolve allow statement at /var/lib/selinux/targeted/tmp/modules/400/$bad/cil:3" "semodule:  Failed!"
    [[ ! -e locked || "$names" == mios_cockpit_proxy ]] || fail "libsemanage.semanage_get_lock: Could not get direct transaction lock"
    sort -u -o modules modules - <<< "$names" ;;
"semanage port -l"*)
    echo "SELinux Port Type              Proto    Port Number"
    [[ "$*" == *-C ]] || { echo "unreserved_port_t tcp 1024-65535"; cat vendor; }
    cat labels ;;
"semanage port -a -t "*)
    [[ "$(grep -c '^semanage port -a' calls)" != "$(cat broken_add 2>/dev/null)" ]] || fail "port store is broken"
    ! grep -q " tcp $7\$" labels || fail "port $7 already defined"
    echo "$4 tcp $7" >> labels ;;
"semanage port -d -p tcp "*) sed -i "/ tcp $5\$/d" labels ;;
*) fail "unexpected: $me $*" ;;
esac
"#;

/// A tree for the shipped loader: staged modules, its state folder and the tools above.
struct Loader(tempfile::TempDir);
impl Loader {
    fn new() -> Loader {
        let loader = Loader(tempfile::tempdir().unwrap());
        for name in [
            "semanage",
            "semodule",
            "mios-resolver",
            "getenforce",
            "logger",
        ] {
            stand_in(&loader.at("bin"), name, SELINUX_TOOLS);
        }
        for name in ["modules", "labels", "vendor", "refused", "calls"] {
            loader.set(name, "");
        }
        loader.set("mode", "Enforcing\n");
        loader.set("ports", "8110 8120\n");
        loader.stage("mios_cockpit_proxy", "v1");
        fs::create_dir_all(loader.at("var/selinux")).unwrap();
        // The marker of an older loader, which must not keep this one from working.
        loader.set("var/.selinux-init-done", "");
        loader
    }
    fn at(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }
    fn set(&self, path: &str, content: &str) {
        write(&self.at(path), content);
    }
    fn stage(&self, module: &str, content: &str) {
        self.set(
            &format!("usr/share/selinux/packages/mios/{module}.pp"),
            content,
        );
    }
    fn unset(&self, path: &str) {
        fs::remove_file(self.at(path)).unwrap();
    }
    /// The loader with `paths` in place of the installed /usr/lib/mios/paths.sh.
    fn with(&self, paths: PathBuf) -> Run {
        let bridge = r#"paths="$2"; source() { [[ "$1" != /usr/lib/mios/paths.sh ]] || set -- "$paths"; builtin source "$@"; }; source "$1""#;
        run("bash")
            .args(["-c", bridge, "loader", "usr/libexec/mios/selinux-init"])
            .args([paths])
            .path_first(&self.at("bin"))
            .env("MOCK", self.0.path())
            .env("MIOS_VAR_DIR", self.at("var"))
            .env("MIOS_SHARE_DIR", self.at("usr/share/mios"))
            .env("MIOS_LIBEXEC_DIR", self.at("bin"))
    }
    fn run(&self) -> Run {
        self.with(repo().join("usr/lib/mios/paths.sh"))
    }
    /// What the loader logs when it works.
    fn log(&self) -> Result<String, Box<dyn Error>> {
        let done = self.run().done()?;
        match done.code {
            0 => Ok(done.err),
            code => Err(format!("exit {code}: {}", done.err).into()),
        }
    }
    fn lines(&self, path: &str) -> Vec<String> {
        let text = fs::read_to_string(self.at(path)).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }
    /// The labelled ports as "PORT TYPE", sorted.
    fn labels(&self) -> Vec<String> {
        let mut labels: Vec<_> = self
            .lines("labels")
            .iter()
            .map(|line| line.replace(" tcp ", " "))
            .collect();
        labels.sort();
        labels
    }
    fn calls(&self, start: &str) -> usize {
        self.lines("calls")
            .iter()
            .filter(|call| call.starts_with(start))
            .count()
    }
    /// The modules of each load, the Cockpit policy's own left out.
    fn loads(&self) -> Vec<String> {
        let calls = self.lines("calls");
        let loads = calls
            .iter()
            .filter_map(|call| call.strip_prefix("semodule -i "));
        let names = loads.map(|paths| {
            let names: BTreeSet<_> = paths
                .split(' ')
                .map(|path| path.rsplit('/').next().unwrap().trim_end_matches(".pp"))
                .collect();
            names.into_iter().collect::<Vec<_>>().join(" ")
        });
        names
            .filter(|names| names != "mios_cockpit_proxy")
            .collect()
    }
}
const PROXY: &str = "systemd_socket_proxyd_port_t";
fn proxy(ports: &[&str]) -> Vec<String> {
    ports.iter().map(|port| format!("{PROXY} {port}")).collect()
}

/// {service file: its line} and the keys file of a fresh first boot.
fn made_keys() -> Result<(BTreeMap<String, String>, String), Box<dyn Error>> {
    let home = tempfile::tempdir()?;
    let (keys, folder) = (home.path().join("secrets.env"), home.path().join("secrets"));
    let command = unit_values(unit("mios-secret-init.service"), "Service", "ExecStart");
    assert_eq!(
        command,
        ["/usr/libexec/mios/sec/rotate-quadlet-secrets.py --init"]
    );
    miosd("rotate-quadlet-secrets.py")
        .args(["--init", "--secrets-file"])
        .args([&keys])
        .args(["--secrets-dir"])
        .args([&folder])
        .ok()?;
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(&folder)? {
        let entry = entry?;
        files.insert(
            entry.file_name().into_string().unwrap(),
            fs::read_to_string(entry.path())?,
        );
    }
    Ok((files, fs::read_to_string(keys)?))
}

/// The lines of an Exec, PodmanArgs or health check setting that carry a secret.
fn leaks(unit: &toml::Value) -> Vec<String> {
    let secret = regex::Regex::new(r"(?i)--(?:password|passwd|token|secret|api-?key)[ =]|\$\{?[A-Z_]*(?:PASSWORD|_PASS\b|TOKEN|SECRET|API_KEY)").unwrap();
    let command = regex::Regex::new("^(Exec|PodmanArgs|HealthCmd)").unwrap();
    let sections = unit.as_table().into_iter().flat_map(|unit| unit.values());
    let settings = sections.filter_map(toml::Value::as_table).flatten();
    settings
        .filter(|(key, _)| command.is_match(key))
        .flat_map(|(_, value)| {
            value
                .as_array()
                .cloned()
                .unwrap_or_else(|| vec![value.clone()])
        })
        .map(|line| line.to_string())
        .filter(|line| secret.is_match(line))
        .collect()
}

const CASES: &[Case] = &[
    (
        "the Cockpit policy and its labels are installed once and again when lost or changed",
        || {
            let loader = Loader::new();
            let installs = |count| {
                loader.log()?;
                assert_eq!(loader.labels(), proxy(&["8110", "8120"]));
                assert_eq!(loader.calls("semodule -i"), count);
                assert_eq!(loader.calls("semanage port -a"), 2);
                assert!(loader.at("var/selinux/mios_cockpit_proxy.sha256").is_file());
                Check::Ok(())
            };
            installs(1)?;
            installs(1)?;
            // A receipt does not hide that the module is gone.
            loader.set("modules", "");
            installs(2)?;
            loader.stage("mios_cockpit_proxy", "v2");
            installs(3)
        },
    ),
    ("the loader takes back only the labels it made", || {
        // The operator gave one of ours another type since.
        let loader = Loader::new();
        loader.log()?;
        loader.set(
            "labels",
            &format!("http_port_t tcp 8110\n{PROXY} tcp 8120\n"),
        );
        loader.set("ports", "18110 18120\n");
        loader.log()?;
        let mut expected = proxy(&["18110", "18120"]);
        expected.insert(0, "http_port_t 8110".into());
        assert_eq!(loader.labels(), expected);
        // This one was there before the loader ran.
        let loader = Loader::new();
        loader.set("labels", &format!("{PROXY} tcp 8110\n"));
        loader.log()?;
        loader.set("ports", "18110 18120\n");
        loader.log()?;
        assert_eq!(loader.labels(), proxy(&["18110", "18120", "8110"]));
        assert_eq!(
            loader.lines("var/selinux/cockpit-ports"),
            ["18110", "18120"]
        );
        // Half done counts as ours too.
        let loader = Loader::new();
        loader.set("broken_add", "2");
        loader.run().refused("port store is broken")?;
        let made = loader.lines("var/selinux/cockpit-ports");
        assert_eq!((made.len(), loader.labels()), (1, proxy(&[&made[0]])));
        loader.unset("broken_add");
        loader.set("ports", "18110 18120\n");
        loader.log()?;
        assert_eq!(loader.labels(), proxy(&["18110", "18120"]));
        Ok(())
    }),
    (
        "the loader changes nothing when a port or its own state is wrong",
        || {
            for (file, content, why, loads) in [
                (
                    "ports",
                    "bad 8120\n",
                    "invalid resolved MIOS_PORTS_COCKPIT",
                    0,
                ),
                (
                    "ports",
                    "8110 65536\n",
                    "invalid resolved MIOS_PORTS_COCKPIT_LINK",
                    0,
                ),
                (
                    "var/selinux/cockpit-ports",
                    "not-a-port",
                    "invalid owned Cockpit port receipt",
                    0,
                ),
                (
                    "labels",
                    "http_port_t tcp 8110-8120\n",
                    "explicit local http_port_t",
                    0,
                ),
                (
                    "vendor",
                    "websm_port_t tcp 8110\n",
                    "existing websm_port_t",
                    0,
                ),
                ("broken", "", "policy store is broken", 1),
            ] {
                let loader = Loader::new();
                loader.set(file, content);
                let before = loader.labels();
                loader.run().refused(why)?;
                assert_eq!(loader.labels(), before, "{why}");
                assert_eq!(loader.calls("semodule -i"), loads, "{why}");
                assert_eq!(loader.calls("semanage port -a"), 0, "{why}");
                assert!(
                    !loader.at("var/selinux/mios_cockpit_proxy.sha256").exists(),
                    "{why}"
                );
            }
            let loader = Loader::new();
            loader
                .with(loader.at("absent-paths.sh"))
                .refused("absent-paths.sh")?;
            assert!(loader.lines("calls").is_empty());
            Ok(())
        },
    ),
    (
        "staged modules load whenever the policy store lacks them",
        || {
            let loader = Loader::new();
            for name in ["mios_grd", "mios_gdm", "mios_unsupported"] {
                loader.stage(name, "v1");
            }
            loader.set("refused", "mios_unsupported\n");
            has(
                &loader.log()?,
                &["refuses mios_unsupported: Failed to resolve allow statement"],
            )?;
            // One load for all, and one more without the module the policy named.
            let mut expected = vec!["mios_gdm mios_grd mios_unsupported", "mios_gdm mios_grd"];
            assert_eq!(loader.loads(), expected);
            loader.log()?;
            assert_eq!(loader.loads(), expected, "nothing changed");
            // A distribution upgrade empties the store.
            loader.set("modules", "");
            loader.log()?;
            expected.push("mios_gdm mios_grd");
            assert_eq!(loader.loads(), expected);
            loader.stage("mios_grd", "v2");
            loader.log()?;
            expected.push("mios_grd");
            assert_eq!(loader.loads(), expected);
            Ok(())
        },
    ),
    ("a held policy lock is no refusal", || {
        let loader = Loader::new();
        loader.stage("mios_grd", "v1");
        loader.set("locked", "");
        has(
            &loader.log()?,
            &["WARN: modules not loaded", "mios_grd", "transaction lock"],
        )?;
        loader.unset("locked");
        loader.log()?;
        assert_eq!(loader.loads(), ["mios_grd", "mios_grd"]);
        Ok(())
    }),
    ("a machine without SELinux needs no policy", || {
        let loader = Loader::new();
        loader.set("mode", "Disabled\n");
        loader.unset("usr/share/selinux/packages/mios/mios_cockpit_proxy.pp");
        loader.log()?;
        assert_eq!(loader.calls("sem"), 0);
        loader.set("mode", "Enforcing\n");
        loader.run().refused("missing regular Cockpit policy")?;
        Ok(())
    }),
    ("the Cockpit listeners wait for the policy loader", || {
        let loader = "mios-selinux-init.service";
        for name in ["mios-cockpit-link.socket", "mios-cockpit-link.service"] {
            for key in ["Requires", "After"] {
                assert!(needs(name, key).contains(&loader), "{name} {key}");
            }
        }
        // It runs at every boot, not only the first.
        assert_eq!(
            needs(loader, "ConditionPathExists"),
            ["/usr/share/selinux/packages/mios"]
        );
        assert!(needs(loader, "After").contains(&"systemd-tmpfiles-setup.service"));
        assert_eq!(
            unit_values(unit(loader), "Service", "ExecStart"),
            ["/usr/libexec/mios/selinux-init"]
        );
        Ok(())
    }),
    ("the Cockpit policy allows two things and compiles", || {
        let dir = tempfile::tempdir()?;
        run("bash")
            .args(["-c", r#"for b in "${MIOS_MIOSD_BIN:-}" "${MIOS_NATIVE_BIN_DIR:-}/miosd" src/mios-rs/target/{release,debug}/miosd; do [[ ! -x "$b" ]] || exec "$b" "$@"; done; echo "no miosd" >&2; exit 127"#])
            .args(["miosd", "render-selinux", "--toml", "usr/share/mios/mios.toml", "--emit", "modules", "--out"])
            .args([dir.path()])
            .ok()?;
        let policy = fs::read_to_string(dir.path().join("mios_cockpit_proxy.te"))?;
        let allowed: Vec<_> = policy
            .lines()
            .filter(|line| line.contains("allow "))
            .collect();
        assert_eq!(
            allowed,
            [
                "allow init_t systemd_socket_proxyd_t:process2 nnp_transition;",
                "allow systemd_socket_proxyd_t websm_port_t:tcp_socket name_connect;",
            ]
        );
        // The first of them is what this setting takes.
        assert_eq!(
            unit_values(
                unit("mios-cockpit-link.service"),
                "Service",
                "NoNewPrivileges"
            ),
            ["yes"]
        );
        if !installed("checkmodule") || !installed("semodule_package") {
            return skip("checkmodule and semodule_package are not installed");
        }
        run("checkmodule")
            .dir(dir.path())
            .args(["-M", "-m", "-o", "p.mod", "mios_cockpit_proxy.te"])
            .ok()?;
        run("semodule_package")
            .dir(dir.path())
            .args(["-o", "p.pp", "-m", "p.mod"])
            .ok()?;
        assert!(fs::metadata(dir.path().join("p.pp"))?.len() > 0);
        Ok(())
    }),
    ("no unit puts a secret on a command line", || {
        for (line, count) in [
            ("ExecStart = 'x --token=1'", 1),
            ("PodmanArgs = ['--rm', '--secret y']", 1),
            ("HealthCmd = 'psql ${PGPASSWORD}'", 1),
            ("ExecStart = 'x --tokens-file=/etc/y'", 0),
            ("Environment = 'A=$API_KEY'", 0),
        ] {
            let unit = format!("[Service]\n{line}\n").parse()?;
            assert_eq!(leaks(&unit).len(), count, "{line}");
        }
        let kinds = ["units", "user_units", "containers", "pods"];
        let units = kinds
            .iter()
            .filter_map(|kind| settings().get(*kind)?.as_table())
            .flatten();
        let found: Vec<_> = units
            .filter(|(_, unit)| !leaks(unit).is_empty())
            .map(|(name, _)| name)
            .collect();
        // Disabled, so it never runs.
        assert_eq!(found, ["mios-ha-bootstrap.service"]);
        Ok(())
    }),
    (
        "text from outside and the verbs it must not start are named",
        || {
            for (key, known) in [
                ("firewall_high_privilege_verbs", "powershell_run"),
                ("taint_verbs", "cu_screenshot"),
                ("text_view_taint_prefixes", "/etc/"),
            ] {
                let list = setting(&["security", key]).as_array().unwrap();
                let filled = |v: &toml::Value| v.as_str().is_some_and(|v| !v.is_empty());
                assert!(list.iter().all(filled), "{key}");
                assert!(list.iter().any(|v| v.as_str() == Some(known)), "{key}");
            }
            Ok(())
        },
    ),
    ("the cluster password is made on each host", || {
        let name = "mios-ha-bootstrap.service";
        let baked = |text: &str| {
            regex::Regex::new(r#"(?m)(^|[\s"'=])HA_PASSWORD="#)
                .unwrap()
                .is_match(text)
        };
        assert!(baked("Environment=HA_PASSWORD=x") && baked("Environment = \"HA_PASSWORD=x\""));
        assert!(!baked(unit(name)), "in the unit");
        assert!(
            !baked(&setting(&["units", name, "Service"]).to_string()),
            "in mios.toml"
        );
        let from = unit_values(unit(name), "Service", "EnvironmentFile");
        assert_eq!(from, ["/etc/mios/secrets.env"]);
        for key in ["Requires", "After"] {
            assert!(
                needs(name, key).contains(&"mios-secret-init.service"),
                "{key}"
            );
        }
        let keys = made_keys()?.1;
        assert!(regex::Regex::new("(?m)^HA_PASSWORD=[0-9a-f]{64}$")?.is_match(&keys));
        Ok(())
    }),
    ("each service signs with its own generated key", || {
        let (files, _) = made_keys()?;
        let expected = [
            ("k3s.env", "mios-k3s"),
            ("open-webui-rag.env", "mios-open-webui"),
            ("open-webui-signin.env", "mios-open-webui"),
            ("open-webui.env", "mios-open-webui"),
            ("searxng.env", "mios-searxng"),
        ];
        assert_eq!(files.keys().collect::<Vec<_>>(), expected.map(|row| row.0));
        for ((file, line), (_, service)) in files.iter().zip(expected) {
            let key = line.split('=').next().unwrap();
            let quadlet = setting(&["containers", service, "Container"]);
            let list = |name| {
                let value = quadlet.get(name).cloned().unwrap_or(false.into());
                let lines = value.as_array().cloned().unwrap_or_else(|| vec![value]);
                lines
                    .iter()
                    .filter_map(|line| Some(line.as_str()?.to_owned()))
                    .collect::<Vec<_>>()
            };
            let loaded = list("EnvironmentFile");
            assert!(
                loaded.contains(&format!("/etc/mios/secrets/{file}")),
                "{service}: {loaded:?}"
            );
            lacks(&list("Environment").join("\n"), &[&format!("{key}=")])?;
        }
        lacks(
            text("usr/share/mios/searxng/settings.yml"),
            &["\n  secret_key:"],
        )?;
        let wanted = unit_values(unit("mios-secret-init.service"), "Install", "WantedBy");
        assert_eq!(wanted, ["multi-user.target"]);
        Ok(())
    }),
    (
        "the drive keys are rotated every month by a program that knows the command",
        || {
            let command = unit_values(unit("mios-luks-rotate.service"), "Service", "ExecStart");
            assert_eq!(
                command,
                ["/usr/libexec/mios/sec/mios-luks-rotate auto-rotate"]
            );
            miosd("mios-luks-rotate")
                .args(["auto-rotate", "--help"])
                .ok()?;
            miosd("mios-luks-rotate")
                .args(["no-such", "--help"])
                .refused("no-such")?;
            let timer = unit("mios-luks-rotate.timer");
            assert_eq!(unit_values(timer, "Timer", "OnCalendar"), ["monthly"]);
            assert_eq!(unit_values(timer, "Install", "WantedBy"), ["timers.target"]);
            Ok(())
        },
    ),
];
#[test]
fn hardening() {
    table(CASES);
}
