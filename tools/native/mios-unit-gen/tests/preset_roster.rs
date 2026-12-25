// AI-hint: Parity test: the committed system and user 90-mios.preset equal what --emit-preset generates from mios.toml.
use std::path::Path;

#[test]
fn committed_presets_match_generated_rosters() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let ssot = std::fs::read_to_string(root.join("usr/share/mios/mios.toml")).unwrap();
    let rendered = mios_unit_gen::preset::render_presets(&ssot).expect("rosters render");
    for (scope, text) in rendered {
        let committed = std::fs::read_to_string(
            root.join(format!("usr/lib/systemd/{scope}-preset/90-mios.preset")),
        )
        .unwrap();
        assert_eq!(
            committed, text,
            "{scope} preset drifted from [units.*].enable"
        );
    }
}

const ROSTER: &str = "[packages.ha]\nenable = false\n[presets.system]\norder = [\"a.service\"]\n[presets.user]\norder = [\"b.service\"]\n[units.\"a.service\"]\nenable = true\n[units.\"b.service\"]\nenable = true\nscope = \"user\"\n";

#[test]
fn unplaced_or_misscoped_unit_is_rejected() {
    for (unit, why) in [
        ("", "omits it"),
        ("scope = \"galaxy\"\n", "must be system or user"),
    ] {
        let bad = format!("{ROSTER}[units.\"orphan.service\"]\nenable = true\n{unit}");
        let error = mios_unit_gen::preset::render_presets(&bad)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("orphan.service") && error.contains(why),
            "{error}"
        );
    }
}

#[test]
fn the_rosters_follow_the_settings_and_check_refuses_a_changed_one() {
    let root = tempfile::tempdir().unwrap();
    let at = |path: &str| root.path().join(path);
    let settings = |text: &str| {
        std::fs::create_dir_all(at("usr/share/mios")).unwrap();
        std::fs::write(at("usr/share/mios/mios.toml"), text).unwrap();
    };
    let run = |mode: &str| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_mios-unit-gen"));
        command
            .args(["--emit-preset", "--root"])
            .arg(root.path())
            .arg(mode);
        command.output().unwrap().status.success()
    };
    settings(ROSTER);
    assert!(run("--write") && run("--check"));
    for (scope, unit) in [("system", "a"), ("user", "b")] {
        let preset = at(&format!("usr/lib/systemd/{scope}-preset/90-mios.preset"));
        let written = std::fs::read_to_string(&preset).unwrap();
        assert!(
            written.contains(&format!("enable {unit}.service\n")),
            "{written}"
        );
        for broken in [written.replace("enable", "disable"), String::new()] {
            std::fs::write(&preset, broken).unwrap();
            assert!(!run("--check"), "{scope}");
        }
        std::fs::write(&preset, written).unwrap();
        assert!(run("--check"));
    }
    settings(&ROSTER.replacen("enable = true", "enable = false", 1));
    assert!(!run("--check") && run("--write"));
    let system =
        std::fs::read_to_string(at("usr/lib/systemd/system-preset/90-mios.preset")).unwrap();
    assert!(
        system.contains("disable a.service\n") && !system.contains("enable a"),
        "{system}"
    );
}

#[test]
fn role_members_join_the_role_target_and_the_map() {
    use mios_unit_gen::role_units::{render_role_units, with_derived_wants};
    let plain = "[units.\"mios-desktop.target\".Unit]\nWants = \"x.service\"\n";
    assert_eq!(with_derived_wants(plain).unwrap(), plain);
    assert_eq!(render_role_units(plain).unwrap(), "{}\n");
    let roles = format!("{plain}[units.\"a.service\"]\nroles = [\"desktop\"]\n");
    let derived: toml::Value = toml::from_str(&with_derived_wants(&roles).unwrap()).unwrap();
    let target = &derived["units"]["mios-desktop.target"]["Unit"]["Wants"];
    assert_eq!(target.as_str(), Some("x.service a.service"));
    let map = render_role_units(&roles).unwrap();
    assert_eq!(map, "{\n  \"desktop\": [\n    \"a.service\"\n  ]\n}\n");
}

#[test]
fn every_shipped_capability_gets_its_drop_in_and_upstream_units_no_file() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let ssot = std::fs::read_to_string(root.join("usr/share/mios/mios.toml")).unwrap();
    let doc: toml::Value = toml::from_str(&ssot).unwrap();
    let dropins = mios_unit_gen::render_blade_dropins(&ssot).unwrap();
    let gates = doc["blade"]["requires"].as_table().unwrap().values();
    for cap in gates
        .flat_map(|caps| caps.as_array().unwrap())
        .filter_map(toml::Value::as_str)
    {
        let dropin = &dropins[&format!("usr/share/mios/dropins/blade-{cap}.conf")];
        assert!(
            dropin.contains(&format!("ConditionPathExists=/etc/mios/blade.d/{cap}\n")),
            "{dropin}"
        );
    }
    let mut list = std::process::Command::new(env!("CARGO_BIN_EXE_mios-unit-gen"));
    let listed = list.args(["--list", "--root"]).arg(&root).output().unwrap();
    let listed = String::from_utf8(listed.stdout).unwrap();
    let listed: Vec<_> = listed.lines().collect();
    assert!(listed.contains(&"mios-ai-firstboot.service"));
    for unit in ["sshd.service", "podman.socket"] {
        assert!(
            doc["units"].get(unit).is_some() && !listed.contains(&unit),
            "{unit}"
        );
    }
    assert_eq!(
        doc["units"]["mios-ai-firstboot.service"]["enable"].as_bool(),
        Some(true)
    );
}
