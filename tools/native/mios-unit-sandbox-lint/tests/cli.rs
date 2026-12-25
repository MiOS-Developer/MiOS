// AI-hint: Table test of mios-unit-sandbox-lint: a new long-running unit below the shipped floor is refused and named.
// AI-related: tools/native/mios-unit-sandbox-lint/src/main.rs, usr/share/mios/mios.toml
use std::{fs, path::Path, process::Command};

const UNITS: &str = "usr/lib/systemd/system";
const SSOT: &str = "usr/share/mios/mios.toml";

#[test]
fn a_new_long_running_unit_must_meet_the_shipped_floor() {
    let repo = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let lint = |root: &Path| {
        let done = Command::new(env!("CARGO_BIN_EXE_mios-unit-sandbox-lint"))
            .arg("--root")
            .arg(root)
            .output()
            .unwrap();
        (
            done.status.code().unwrap(),
            String::from_utf8(done.stderr).unwrap(),
        )
    };
    let text = fs::read_to_string(repo.join(SSOT)).unwrap();
    let settings: toml::Value = text.parse().unwrap();
    let mut floor = settings["security"]["unit_sandbox"].clone();
    assert!(
        floor["baseline"].as_array().unwrap().len() as i64
            <= floor["max_baseline"].as_integer().unwrap()
    );
    assert!(floor["floor"]
        .as_array()
        .unwrap()
        .contains(&"NoNewPrivileges=true".into()));
    assert!(floor["exempt"].get("hermes-worker.service").is_some());
    // The planted unit is the only one, so no shipped unit is owed a baseline row.
    floor
        .as_table_mut()
        .unwrap()
        .insert("baseline".into(), toml::Value::Array(vec![]));

    let good = "[Service]\nExecStart=/bin/true\nNoNewPrivileges=true\nProtectSystem=strict\nPrivateTmp=true\n\
                CapabilityBoundingSet=CAP_NET_BIND_SERVICE\nSystemCallFilter=@system-service\n";
    let privileged = good.replace("Privileges=true", "Privileges=false");
    let unbounded = good.replace("CAP_NET_BIND_SERVICE", "~");
    for (unit, body, missing) in [
        ("good.service", good, None),
        ("bare.service", "[Service]\nExecStart=/bin/true\n", Some("NoNewPrivileges=true, ProtectSystem=strict, PrivateTmp=true, CapabilityBoundingSet=bounded, SystemCallFilter=@system-service")),
        ("privileged.service", &privileged, Some("NoNewPrivileges=true")),
        ("unbounded.service", &unbounded, Some("CapabilityBoundingSet=bounded")),
        ("once.service", "[Service]\nType=oneshot\nExecStart=/bin/true\n", None),
        ("hermes-worker.service", &privileged, None),
    ] {
        let dir = tempfile::tempdir().unwrap();
        for folder in [UNITS, "usr/share/mios"] {
            fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        fs::write(dir.path().join(SSOT), format!("[security]\nunit_sandbox = {floor}\n")).unwrap();
        fs::write(dir.path().join(UNITS).join(unit), body).unwrap();
        let wanted = missing.map(|m| format!("{unit}: below the sandbox floor, missing {m}\n"));
        assert_eq!(lint(dir.path()), (wanted.is_some().into(), wanted.unwrap_or_default()), "{unit}");
    }
}
