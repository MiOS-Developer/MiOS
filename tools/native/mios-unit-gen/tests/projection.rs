// AI-hint: Tests systemd unit projection against the shipped units in usr/lib/systemd/system.

//! The projection contract: `[units.*]` in the SSOT must RENDER the units the
//! tree ships. What replaced `golden_master.rs`, which diffed
//! `usr/lib/systemd/system` against `tests/golden/` -- a byte copy of that same
//! tree. It could only fail when someone forgot to update the copy, which is
//! what eventually happened, and it never once called the renderer.

use mios_unit_gen::{
    drift_register, project, project_deployment, render_blade_dropins, render_blade_karg,
    render_cockpit, render_ha_backend_preset, render_ipa_enroll, render_uki_cmdline,
    DeploymentKind, OperatorProjection, BLADE_KARG, COCKPIT_CONF, HA_BACKEND_PRESET,
    IPA_ENROLL_ENV, OPERATOR_DROPIN, OPERATOR_IDENTITY_HEADER, OPERATOR_UNIT, UKI_CMDLINE,
};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn ssot() -> String {
    std::fs::read_to_string(root().join("usr/share/mios/mios.toml")).expect("SSOT is readable")
}

#[test]
fn test_declared_units_render_or_are_registered() {
    let p = project(&root()).expect("projection runs");
    let register = drift_register(&ssot()).expect("register parses");

    let unexpected: Vec<&String> = p.drifted.iter().filter(|f| !register.contains(f)).collect();
    assert!(
        unexpected.is_empty(),
        "[units.*] no longer renders these units, and they are not in \
         [unit_projection].drift -- either fix the declaration or register the debt: {unexpected:#?}"
    );
}

#[test]
fn path_units_are_byte_identical_and_drift_or_unregistered_units_are_reported() {
    const PATH_UNITS: [&str; 5] = [
        "hermes-worker.path",
        "mios-additionalimagestores-perms.path",
        "mios-bootc-switch.path",
        "mios-libexec-perms.path",
        "mios-wsl-flatpak-export-sync.path",
    ];
    let source_root = root();
    let source = ssot();
    let generated = mios_unit_gen::project_units(&source).unwrap();
    let temp = tempfile::tempdir().unwrap();
    write_fixture(temp.path(), "usr/share/mios/mios.toml", &source);
    for name in PATH_UNITS {
        let expected = generated
            .get(name)
            .unwrap_or_else(|| panic!("{name} missing from projection"));
        let shipped = fs::read(source_root.join("usr/lib/systemd/system").join(name)).unwrap();
        assert_eq!(
            shipped.as_slice(),
            expected.as_bytes(),
            "{name} is byte-identical to its [units.*.Path] projection"
        );
        write_fixture(
            temp.path(),
            &format!("usr/lib/systemd/system/{name}"),
            expected,
        );
    }
    let clean = project(temp.path()).unwrap();
    for name in PATH_UNITS {
        assert!(
            clean.faithful.iter().any(|p| p == name),
            "{name}: {clean:?}"
        );
    }

    let drifted = "mios-bootc-switch.path";
    let path = temp.path().join("usr/lib/systemd/system").join(drifted);
    let mut body = fs::read_to_string(&path).unwrap();
    body.push_str("# planted drift\n");
    fs::write(&path, body).unwrap();
    let result = project(temp.path()).unwrap();
    assert!(result.drifted.iter().any(|p| p == drifted), "{result:?}");

    write_fixture(
        temp.path(),
        "usr/lib/systemd/system/mios-negtest-unregistered.path",
        "[Path]\nPathExists=/tmp/mios-negtest\n",
    );
    let result = project(temp.path()).unwrap();
    assert!(
        result
            .undeclared
            .iter()
            .any(|p| p == "mios-negtest-unregistered.path"),
        "unregistered .path unit was not rejected: {result:?}"
    );
}

#[test]
fn mount_units_are_byte_identical_to_ssot_projection() {
    const MOUNT_UNITS: [&str; 4] = [
        "var-home.mount",
        "var-lib-containers.mount",
        "var-lib-machines.mount",
        "var-lib-nfs-rpc_pipefs.mount",
    ];
    let generated = mios_unit_gen::project_units(&ssot()).unwrap();
    for name in MOUNT_UNITS {
        let expected = generated
            .get(name)
            .unwrap_or_else(|| panic!("{name} missing from [units.*.Mount] projection"));
        let shipped = fs::read(root().join("usr/lib/systemd/system").join(name)).unwrap();
        assert_eq!(
            shipped.as_slice(),
            expected.as_bytes(),
            "{name} is not byte-identical to its generated unit"
        );
    }

    let temp = tempfile::tempdir().unwrap();
    write_fixture(temp.path(), "usr/share/mios/mios.toml", &ssot());
    for name in MOUNT_UNITS {
        let shipped = root().join("usr/lib/systemd/system").join(name);
        let target = temp.path().join("usr/lib/systemd/system").join(name);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(shipped, target).unwrap();
    }
    let clean = project(temp.path()).unwrap();
    for name in MOUNT_UNITS {
        assert!(
            clean.faithful.iter().any(|p| p == name),
            "{name}: {clean:?}"
        );
    }

    let drifted = "var-lib-machines.mount";
    let path = temp.path().join("usr/lib/systemd/system").join(drifted);
    let mut body = fs::read_to_string(&path).unwrap();
    body.push_str("# planted mount drift\n");
    fs::write(&path, body).unwrap();
    let result = project(temp.path()).unwrap();
    assert!(result.drifted.iter().any(|p| p == drifted), "{result:?}");

    write_fixture(
        temp.path(),
        "usr/lib/systemd/system/mios-negtest-unregistered.mount",
        "[Mount]\nWhat=/tmp/mios-negtest\nWhere=/mnt/mios-negtest\nType=tmpfs\n",
    );
    let result = project(temp.path()).unwrap();
    assert!(
        result
            .undeclared
            .iter()
            .any(|p| p == "mios-negtest-unregistered.mount"),
        "unregistered .mount unit was not rejected: {result:?}"
    );
}

#[test]
fn test_the_register_only_shrinks() {
    let p = project(&root()).expect("projection runs");
    let register = drift_register(&ssot()).expect("register parses");

    let stale: Vec<&String> = register.iter().filter(|f| !p.drifted.contains(f)).collect();
    assert!(
        stale.is_empty(),
        "these units render faithfully now -- drop them from [unit_projection].drift. \
         A register that keeps entries it no longer needs stops measuring the debt \
         and starts hiding the next one: {stale:#?}"
    );
}

#[test]
fn test_every_declared_unit_exists_on_disk() {
    let p = project(&root()).expect("projection runs");
    assert!(
        p.missing.is_empty(),
        "[units.*] declares units the tree does not ship: {:#?}",
        p.missing
    );
}

/// The gate must not be able to pass over an empty set. `[units.*]` covering
/// nothing would make every other assertion here vacuously true.
#[test]
fn test_the_projection_is_not_empty() {
    let p = project(&root()).expect("projection runs");
    let declared = p.faithful.len() + p.drifted.len() + p.missing.len();
    assert!(declared > 0, "[units.*] declares no units at all");
    assert!(
        !p.faithful.is_empty(),
        "not one declared unit renders faithfully -- the renderer is broken, not the SSOT"
    );
}

#[test]
fn test_undeclared_unit_inventory_includes_only_top_level_units() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        "usr/share/mios/mios.toml",
        "[units.\"declared.service\".Service]\nExecStart = \"/bin/true\"\n",
    );
    write_fixture(
        temp.path(),
        "usr/lib/systemd/system/declared.service",
        "[Service]\nExecStart=/bin/true\n",
    );
    let names = [
        "authored.mount",
        "authored.service",
        "authored.slice",
        "authored.socket",
        "authored.target",
        "authored.timer",
        "authored.path",
    ];
    for name in names {
        write_fixture(
            temp.path(),
            &format!("usr/lib/systemd/system/{name}"),
            "authored\n",
        );
    }
    write_fixture(
        temp.path(),
        "usr/lib/systemd/system/ignored.conf",
        "not a unit\n",
    );
    write_fixture(
        temp.path(),
        "usr/lib/systemd/system/nested/ignored.service",
        "not top level\n",
    );
    // A drop-in changes what boots as much as its unit: it is inventoried as
    // `<unit>.d/<name>.conf`; a non-.conf file in the .d directory is not.
    write_fixture(
        temp.path(),
        "usr/lib/systemd/system/authored.service.d/10-authored.conf",
        "[Service]\nNice=5\n",
    );
    write_fixture(
        temp.path(),
        "usr/lib/systemd/system/authored.service.d/README",
        "not a drop-in\n",
    );
    let projection = project(temp.path()).unwrap();
    let mut expected = names.map(str::to_owned).to_vec();
    expected.push("authored.service.d/10-authored.conf".to_owned());
    expected.sort();
    assert_eq!(projection.undeclared, expected);
    assert_eq!(projection.faithful, ["declared.service"]);
    assert!(projection.missing.is_empty());
}

fn blade_ssot(kind: &str) -> String {
    format!("[blade]\ntype = {kind:?}\n[blade.archetypes]\nhybrid = []\nendpoint = []\n")
}

#[test]
fn blade_karg_is_a_single_bare_array_and_marks_its_producer() {
    let body = render_blade_karg(&blade_ssot("endpoint")).unwrap();
    let doc: toml::Value = body.parse().unwrap();
    assert_eq!(doc.as_table().unwrap().len(), 1);
    assert_eq!(
        doc["kargs"].as_array().unwrap(),
        &[toml::Value::String("mios.blade=endpoint".into())]
    );
    assert!(body.contains("DO NOT EDIT"));
    assert!(body.contains("mios-unit-gen blade-karg"));
}

#[test]
fn blade_karg_rejects_empty_missing_or_undeclared_type() {
    for input in [
        "".to_owned(),
        "[blade.archetypes]\nhybrid = []\n".to_owned(),
        blade_ssot(""),
        blade_ssot("   "),
        blade_ssot("nosucharchetype"),
    ] {
        assert!(render_blade_karg(&input).is_err(), "accepted {input:?}");
    }
}

#[test]
fn committed_blade_karg_matches_ssot_and_reader_contract() {
    let body = render_blade_karg(&ssot()).unwrap();
    assert_eq!(
        fs::read_to_string(root().join(BLADE_KARG))
            .unwrap()
            .replace("\r\n", "\n"),
        body
    );
    let doc: toml::Value = ssot().parse().unwrap();
    assert!(body.contains(&format!(
        "mios.blade={}",
        doc["blade"]["type"].as_str().unwrap()
    )));
    let resolver = fs::read_to_string(root().join("usr/lib/mios/blade.sh")).unwrap();
    assert!(resolver.contains("_cmdline_tok mios.blade"));
    assert!(resolver.contains("\"${key}=\"*)"));
    assert!(
        fs::read_to_string(root().join("usr/libexec/mios/role-apply"))
            .unwrap()
            .contains("blade.sh")
    );
}

#[test]
fn capability_projection_preserves_selectors_tolerations_and_and_rules() {
    let input = "[blade.requires]\nzed = [\" gpu-serving \", \"service-plane\", \"\"]\nalpha = \"controller\"\nempty = []\n";
    let out = render_blade_dropins(input).unwrap();
    assert_eq!(out.len(), 5);
    assert!(out["usr/share/mios/dropins/blade-gpu-serving.conf"]
        .contains("ConditionPathExists=/etc/mios/blade.d/gpu-serving"));
    let yaml = &out["usr/share/mios/dropins/k3s-node-selectors.yaml"];
    assert!(yaml.find("  alpha:").unwrap() < yaml.find("  zed:").unwrap());
    assert!(yaml.contains("mios.capability/gpu-serving: \"true\""));
    assert!(yaml.contains("key: \"mios.capability/service-plane\"\n        operator: \"Exists\"\n        effect: \"NoSchedule\""));
    let rules = &out["usr/share/mios/dropins/pcs-location-rules.pcs"];
    assert!(rules.contains(
        "zed rule score=100 mios-cap-gpu-serving eq true and mios-cap-service-plane eq true"
    ));
    assert!(!rules.contains("location empty"));
}

#[test]
fn hardware_role_units_get_both_start_conditions_on_the_unit_itself() {
    // The marker path is the SSOT key, wherever it points.
    let roles = "[blade.hardware_roles]\nmios-hostapd = \"radio\"\n";
    let out = render_blade_dropins(&format!("[blade]\nbare_metal_marker = \"/etc/x/marker\"\n{roles}")).unwrap();
    let dropin = &out["usr/lib/systemd/system/mios-hostapd.service.d/50-blade-hardware-role.conf"];
    assert!(dropin.contains("[Unit]\nConditionPathExists=/etc/x/marker\nConditionVirtualization=no\n"));
    for marker in ["", "bare_metal_marker = \"relative/marker\"\n", "bare_metal_marker = \"/a b\"\n"] {
        assert!(render_blade_dropins(&format!("[blade]\n{marker}{roles}")).is_err(), "accepted {marker:?}");
    }
    // The marker is not a capability: nothing lands under the capability markers.
    assert!(!dropin.contains("/etc/mios/blade.d/"));
    assert_eq!(render_blade_dropins("[blade.requires]\nx = \"controller\"\n").unwrap().keys()
        .filter(|k| k.contains("hardware-role")).count(), 0);
    for input in [
        "[blade]\nbare_metal_marker = \"/m\"\n[blade.hardware_roles]\nx = [\"radio\", \"wan-gateway\"]",
        "[blade]\nbare_metal_marker = \"/m\"\n[blade.hardware_roles]\nx = []",
        "[blade]\nbare_metal_marker = \"/m\"\n[blade.hardware_roles]\n\"../x\" = \"radio\"",
    ] {
        assert!(render_blade_dropins(input).is_err(), "accepted {input:?}");
    }
}

#[test]
fn capability_projection_rejects_paths_and_non_string_values() {
    for input in [
        "[blade.requires]\nx = [42]",
        "[blade.requires]\nx = false",
        "[blade.requires]\nx = [\"../../outside\"]",
    ] {
        assert!(render_blade_dropins(input).is_err(), "accepted {input:?}");
    }
}

fn write_fixture(root: &Path, relative: &str, body: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

#[test]
fn deployment_check_names_mutated_and_missing_files_without_writing() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        "usr/share/mios/mios.toml",
        &blade_ssot("endpoint"),
    );
    assert_eq!(
        project_deployment(temp.path(), DeploymentKind::BladeKarg, false, None).unwrap(),
        1
    );
    project_deployment(temp.path(), DeploymentKind::BladeKarg, true, None).unwrap();
    write_fixture(temp.path(), BLADE_KARG, "kargs = [\"mios.blade=wrong\"]\n");
    let err = project_deployment(temp.path(), DeploymentKind::BladeKarg, true, None)
        .unwrap_err()
        .to_string();
    assert!(err.contains(BLADE_KARG) && err.contains("drifted"), "{err}");
    assert!(fs::read_to_string(temp.path().join(BLADE_KARG))
        .unwrap()
        .contains("wrong"));
    fs::remove_file(temp.path().join(BLADE_KARG)).unwrap();
    let err = project_deployment(temp.path(), DeploymentKind::BladeKarg, true, None)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains(BLADE_KARG) && err.contains("cannot read"),
        "{err}"
    );
}

#[test]
fn deployment_output_root_and_ssot_input_are_independent() {
    let input = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    write_fixture(
        input.path(),
        "choice.toml",
        "[blade.requires]\nx = [\"controller\"]\n",
    );
    let path = input.path().join("choice.toml");
    assert_eq!(
        project_deployment(
            output.path(),
            DeploymentKind::BladeDropins,
            false,
            Some(&path)
        )
        .unwrap(),
        3
    );
    project_deployment(
        output.path(),
        DeploymentKind::BladeDropins,
        true,
        Some(&path),
    )
    .unwrap();
    assert!(!input.path().join("usr/share/mios/dropins").exists());
}

#[test]
fn uki_cmdline_preserves_filename_and_token_order_including_duplicates() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        "usr/lib/bootc/kargs.d/20-role.toml",
        "kargs = [\"mios.blade=endpoint\", \"quiet\"]\n",
    );
    write_fixture(
        temp.path(),
        "usr/lib/bootc/kargs.d/01-base.toml",
        "kargs = [\n    \"quiet\", \"mios.blade=hybrid\",\n    \"randomize_kstack_offset=on\", \"pti=on\", \"vsyscall=none\", \"spectre_v2=on\", \"spectre_bhi=on\", \"spec_store_bypass_disable=on\", \"l1tf=full,force\", \"gather_data_sampling=force\", \"tsx=off\", \"kvm.nx_huge_pages=force\"\n]\n",
    );
    write_fixture(temp.path(), "usr/lib/bootc/kargs.d/ignored.txt", "not toml");
    assert_eq!(
        render_uki_cmdline(temp.path()).unwrap(),
        "quiet mios.blade=hybrid randomize_kstack_offset=on pti=on vsyscall=none spectre_v2=on spectre_bhi=on spec_store_bypass_disable=on l1tf=full,force gather_data_sampling=force tsx=off kvm.nx_huge_pages=force mios.blade=endpoint quiet\n"
    );
    project_deployment(temp.path(), DeploymentKind::UkiCmdline, false, None).unwrap();
    project_deployment(temp.path(), DeploymentKind::UkiCmdline, true, None).unwrap();
}

#[test]
fn invalid_uki_input_never_erases_the_existing_cmdline() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(temp.path(), UKI_CMDLINE, "known-good\n");
    for input in ["kargs = [", "kargs = false", "kargs = [42]"] {
        write_fixture(temp.path(), "usr/lib/bootc/kargs.d/01-bad.toml", input);
        let err = project_deployment(temp.path(), DeploymentKind::UkiCmdline, false, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("01-bad.toml"), "{err}");
        assert_eq!(
            fs::read_to_string(temp.path().join(UKI_CMDLINE)).unwrap(),
            "known-good\n"
        );
    }
}

#[test]
fn ten_cpu_mitigations_survive_clean_uki_cmdline_render() {
    let temp = tempfile::tempdir().unwrap();
    let hardening = r#"kargs = [
    "slab_nomerge",
    "randomize_kstack_offset=on",
    "pti=on",
    "vsyscall=none",
    "spectre_v2=on",
    "spectre_bhi=on",
    "spec_store_bypass_disable=on",
    "l1tf=full,force",
    "gather_data_sampling=force",
    "tsx=off",
    "kvm.nx_huge_pages=force"
]
match-architectures = ["x86_64"]
"#;
    write_fixture(
        temp.path(),
        "usr/lib/bootc/kargs.d/01-mios-hardening.toml",
        hardening,
    );
    let rendered = render_uki_cmdline(temp.path()).unwrap();
    let policy = mios_unit_gen::load_cpu_mitigations_policy(temp.path(), None).unwrap();
    for mitigation in &policy.required {
        assert!(
            rendered.contains(mitigation),
            "expected rendered cmdline to contain mitigation argument {mitigation}"
        );
    }
    project_deployment(temp.path(), DeploymentKind::UkiCmdline, false, None).unwrap();
    project_deployment(temp.path(), DeploymentKind::UkiCmdline, true, None).unwrap();
}

#[test]
fn corrupt_uki_dropin_fails_check_mode() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(temp.path(), UKI_CMDLINE, "known-good\n");
    write_fixture(
        temp.path(),
        "usr/lib/bootc/kargs.d/01-bad.toml",
        "kargs = [ unclosed",
    );
    let err = project_deployment(temp.path(), DeploymentKind::UkiCmdline, true, None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("01-bad.toml"), "{err}");
}

#[test]
fn uki_cmdline_rejects_contradictory_lockdown_and_iommu_modes() {
    let mitigations = r#"
    "randomize_kstack_offset=on", "pti=on", "vsyscall=none", "spectre_v2=on",
    "spectre_bhi=on", "spec_store_bypass_disable=on", "l1tf=full,force",
    "gather_data_sampling=force", "tsx=off", "kvm.nx_huge_pages=force"
    "#;

    // Negative 1: contradictory lockdown= values fail closed and do not overwrite cmdline.
    let temp_lock = tempfile::tempdir().unwrap();
    write_fixture(temp_lock.path(), UKI_CMDLINE, "known-good\n");
    write_fixture(
        temp_lock.path(),
        "usr/lib/bootc/kargs.d/01-base.toml",
        &format!("kargs = [{mitigations}, \"lockdown=integrity\"]\n"),
    );
    write_fixture(
        temp_lock.path(),
        "usr/lib/bootc/kargs.d/30-sec.toml",
        "kargs = [\"lockdown=confidentiality\"]\n",
    );
    let err = project_deployment(temp_lock.path(), DeploymentKind::UkiCmdline, false, None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("lockdown"), "{err}");
    assert_eq!(
        fs::read_to_string(temp_lock.path().join(UKI_CMDLINE)).unwrap(),
        "known-good\n"
    );

    // Negative 2: iommu=pt alongside iommu=force or iommu.passthrough=0 fails closed.
    let temp_iommu = tempfile::tempdir().unwrap();
    write_fixture(temp_iommu.path(), UKI_CMDLINE, "known-good\n");
    write_fixture(
        temp_iommu.path(),
        "usr/lib/bootc/kargs.d/01-vfio.toml",
        &format!("kargs = [{mitigations}, \"iommu=pt\"]\n"),
    );
    write_fixture(
        temp_iommu.path(),
        "usr/lib/bootc/kargs.d/31-ext.toml",
        "kargs = [\"iommu=force\", \"iommu.passthrough=0\"]\n",
    );
    let err = render_uki_cmdline(temp_iommu.path())
        .unwrap_err()
        .to_string();
    assert!(err.contains("IOMMU"), "{err}");
    // Check mode also detects conflict already written on disk.
    write_fixture(
        temp_iommu.path(),
        "usr/lib/bootc/kargs.d/31-ext.toml",
        "kargs = [\"page_poison=1\"]\n",
    );
    write_fixture(
        temp_iommu.path(),
        UKI_CMDLINE,
        "randomize_kstack_offset=on pti=on vsyscall=none spectre_v2=on spectre_bhi=on spec_store_bypass_disable=on l1tf=full,force gather_data_sampling=force tsx=off kvm.nx_huge_pages=force iommu=pt iommu.passthrough=0\n",
    );
    let check_err = project_deployment(temp_iommu.path(), DeploymentKind::UkiCmdline, true, None)
        .unwrap_err()
        .to_string();
    assert!(check_err.contains("IOMMU"), "{check_err}");

    // Negative 3: iommu=pt alongside iommu.strict=1 fails closed in both render and --check
    // without touching the destination file.
    let temp_strict = tempfile::tempdir().unwrap();
    write_fixture(temp_strict.path(), UKI_CMDLINE, "known-good\n");
    write_fixture(
        temp_strict.path(),
        "usr/lib/bootc/kargs.d/01-vfio.toml",
        &format!("kargs = [{mitigations}, \"iommu=pt\"]\n"),
    );
    write_fixture(
        temp_strict.path(),
        "usr/lib/bootc/kargs.d/31-ext.toml",
        "kargs = [\"iommu.strict=1\"]\n",
    );
    let strict_err =
        project_deployment(temp_strict.path(), DeploymentKind::UkiCmdline, false, None)
            .unwrap_err()
            .to_string();
    assert!(strict_err.contains("iommu.strict=1"), "{strict_err}");
    assert_eq!(
        fs::read_to_string(temp_strict.path().join(UKI_CMDLINE)).unwrap(),
        "known-good\n"
    );
    write_fixture(
        temp_strict.path(),
        "usr/lib/bootc/kargs.d/31-ext.toml",
        "kargs = [\"page_poison=1\"]\n",
    );
    write_fixture(
        temp_strict.path(),
        UKI_CMDLINE,
        "randomize_kstack_offset=on pti=on vsyscall=none spectre_v2=on spectre_bhi=on spec_store_bypass_disable=on l1tf=full,force gather_data_sampling=force tsx=off kvm.nx_huge_pages=force iommu=pt iommu.strict=1\n",
    );
    let strict_check_err =
        project_deployment(temp_strict.path(), DeploymentKind::UkiCmdline, true, None)
            .unwrap_err()
            .to_string();
    assert!(
        strict_check_err.contains("iommu.strict=1"),
        "{strict_check_err}"
    );
    assert!(fs::read_to_string(temp_strict.path().join(UKI_CMDLINE))
        .unwrap()
        .contains("iommu.strict=1"));

    // Positive: non-contradictory lockdown=integrity + iommu=pt passes render & check.
    let temp_ok = tempfile::tempdir().unwrap();
    write_fixture(
        temp_ok.path(),
        "usr/lib/bootc/kargs.d/01-vfio.toml",
        &format!("kargs = [{mitigations}, \"iommu=pt\"]\n"),
    );
    write_fixture(
        temp_ok.path(),
        "usr/lib/bootc/kargs.d/30-sec.toml",
        "kargs = [\"lockdown=integrity\"]\n",
    );
    project_deployment(temp_ok.path(), DeploymentKind::UkiCmdline, false, None).unwrap();
    project_deployment(temp_ok.path(), DeploymentKind::UkiCmdline, true, None).unwrap();
}

#[test]
fn missing_cpu_mitigations_fail_check_mode() {
    let temp = tempfile::tempdir().unwrap();
    let hardening = r#"kargs = [
    "slab_nomerge",
    "randomize_kstack_offset=on"
]
"#;
    write_fixture(
        temp.path(),
        "usr/lib/bootc/kargs.d/01-mios-hardening.toml",
        hardening,
    );
    write_fixture(
        temp.path(),
        UKI_CMDLINE,
        "slab_nomerge randomize_kstack_offset=on\n",
    );
    let err = project_deployment(temp.path(), DeploymentKind::UkiCmdline, true, None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("missing required CPU mitigation"), "{err}");
}

#[test]
fn custom_dropin_with_contradictory_mitigation_fails_closed() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(temp.path(), UKI_CMDLINE, "known-good\n");
    write_fixture(
        temp.path(),
        "usr/lib/bootc/kargs.d/02-custom-hardening.toml",
        "kargs = [\"pti=off\"]\n",
    );
    let err = render_uki_cmdline(temp.path()).unwrap_err().to_string();
    assert!(
        err.contains("contradictory CPU mitigation argument forbidden: pti=off"),
        "{err}"
    );
    let deploy_err = project_deployment(temp.path(), DeploymentKind::UkiCmdline, false, None)
        .unwrap_err()
        .to_string();
    assert!(deploy_err.contains("pti=off"), "{deploy_err}");
    assert_eq!(
        fs::read_to_string(temp.path().join(UKI_CMDLINE)).unwrap(),
        "known-good\n"
    );
    let check_err = project_deployment(temp.path(), DeploymentKind::UkiCmdline, true, None)
        .unwrap_err()
        .to_string();
    assert!(check_err.contains("pti=off"), "{check_err}");
}

#[test]
fn renamed_dropin_missing_mitigations_fails_check_and_render() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        "usr/lib/bootc/kargs.d/02-custom.toml",
        "kargs = [\"slab_nomerge\"]\n",
    );
    write_fixture(temp.path(), UKI_CMDLINE, "slab_nomerge\n");
    let err = project_deployment(temp.path(), DeploymentKind::UkiCmdline, true, None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("missing required CPU mitigation"), "{err}");
    let err = render_uki_cmdline(temp.path()).unwrap_err().to_string();
    assert!(err.contains("missing required CPU mitigation"), "{err}");
}

#[test]
fn override_dropin_with_contradictory_mitigation_fails_closed() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        "usr/lib/bootc/kargs.d/01-mios-hardening.toml",
        "kargs = [\"randomize_kstack_offset=on\", \"pti=on\", \"vsyscall=none\", \"spectre_v2=on\", \"spectre_bhi=on\", \"spec_store_bypass_disable=on\", \"l1tf=full,force\", \"gather_data_sampling=force\", \"tsx=off\", \"kvm.nx_huge_pages=force\"]\n",
    );
    write_fixture(
        temp.path(),
        "usr/lib/bootc/kargs.d/99-override.toml",
        "kargs = [\"spectre_v2=off\"]\n",
    );
    let err = render_uki_cmdline(temp.path()).unwrap_err().to_string();
    assert!(err.contains("spectre_v2=off"), "{err}");
    let check_err = project_deployment(temp.path(), DeploymentKind::UkiCmdline, true, None)
        .unwrap_err()
        .to_string();
    assert!(check_err.contains("spectre_v2=off"), "{check_err}");
}

#[test]
fn dropin_with_nospectre_v2_alias_fails_closed() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        "usr/lib/bootc/kargs.d/01-mios-hardening.toml",
        "kargs = [\"randomize_kstack_offset=on\", \"pti=on\", \"vsyscall=none\", \"spectre_v2=on\", \"spectre_bhi=on\", \"spec_store_bypass_disable=on\", \"l1tf=full,force\", \"gather_data_sampling=force\", \"tsx=off\", \"kvm.nx_huge_pages=force\"]\n",
    );
    write_fixture(
        temp.path(),
        "usr/lib/bootc/kargs.d/99-override.toml",
        "kargs = [\"nospectre_v2\"]\n",
    );
    let err = render_uki_cmdline(temp.path()).unwrap_err().to_string();
    assert!(
        err.contains("contradictory CPU mitigation argument forbidden: nospectre_v2"),
        "{err}"
    );
    let check_err = project_deployment(temp.path(), DeploymentKind::UkiCmdline, true, None)
        .unwrap_err()
        .to_string();
    assert!(check_err.contains("nospectre_v2"), "{check_err}");
}

#[test]
fn override_dropin_with_last_value_tampering_fails_closed() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        "usr/lib/bootc/kargs.d/01-mios-hardening.toml",
        "kargs = [\"randomize_kstack_offset=on\", \"pti=on\", \"vsyscall=none\", \"spectre_v2=on\", \"spectre_bhi=on\", \"spec_store_bypass_disable=on\", \"l1tf=full,force\", \"gather_data_sampling=force\", \"tsx=off\", \"kvm.nx_huge_pages=force\"]\n",
    );
    write_fixture(
        temp.path(),
        "usr/lib/bootc/kargs.d/99-override.toml",
        "kargs = [\"spectre_v2=auto\"]\n",
    );
    let err = render_uki_cmdline(temp.path()).unwrap_err().to_string();
    assert!(
        err.contains("contradictory CPU mitigation argument forbidden: spectre_v2=auto"),
        "{err}"
    );
    let check_err = project_deployment(temp.path(), DeploymentKind::UkiCmdline, true, None)
        .unwrap_err()
        .to_string();
    assert!(check_err.contains("spectre_v2=auto"), "{check_err}");
}

#[test]
fn deployment_cli_writes_then_checks_the_requested_root() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        "usr/share/mios/mios.toml",
        &blade_ssot("endpoint"),
    );
    let invoke = |check: bool| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_mios-unit-gen"));
        cmd.args(["blade-karg", "--root"]).arg(temp.path());
        if check {
            cmd.arg("--check");
        }
        cmd.output().unwrap()
    };
    assert!(invoke(false).status.success());
    assert!(invoke(true).status.success());
    write_fixture(temp.path(), BLADE_KARG, "corrupt\n");
    let result = invoke(true);
    assert!(!result.status.success());
    // The error is wrapped to 80 columns with a border, also inside a path.
    let said = String::from_utf8_lossy(&result.stderr).replace(['│', '\n', ' '], "");
    assert!(said.contains(BLADE_KARG), "{said}");
}

#[test]
fn deployment_cli_advertises_modes_and_rejects_incomplete_options() {
    let binary = env!("CARGO_BIN_EXE_mios-unit-gen");
    let advertised = std::process::Command::new(binary)
        .arg("--list-projections")
        .output()
        .unwrap();
    assert!(advertised.status.success());
    assert_eq!(
        String::from_utf8(advertised.stdout).unwrap(),
        "blade-dropins\nblade-karg\nuki-cmdline\ncockpit\nha-backend-preset\nipa-enroll\nbootc-install\nkeybindings\n"
    );
    let temp = tempfile::tempdir().unwrap();
    for options in [vec!["--root"], vec!["--toml", "--check"], vec!["--unknown"]] {
        let result = std::process::Command::new(binary)
            .arg("blade-karg")
            .args(&options)
            .current_dir(temp.path())
            .output()
            .unwrap();
        assert!(!result.status.success(), "accepted {options:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains(options[0]));
        assert!(!temp.path().join(BLADE_KARG).exists());
    }
}

#[test]
fn ha_backend_preset_follows_ssot_without_enabling_cluster_membership() {
    let roster = "# AI-hint: fixture\n\n# Role and operator policy\ndisable corosync.service\ndisable pacemaker.service\ndisable mios-ha-bootstrap.service\nenable operator-owned.service\n";
    let enabled = "[packages.ha]\nenable = true\n";
    let rendered = render_ha_backend_preset(enabled, roster).unwrap();
    assert!(rendered.starts_with("# AI-hint: fixture\n\n"));
    assert!(rendered.lines().any(|line| line == "enable pcsd.service"));
    assert!(!rendered
        .lines()
        .any(|line| line == "enable pcsd-ruby.service"));
    assert!(rendered.ends_with(&roster[roster.find("# Role").unwrap()..]));
    assert_eq!(
        render_ha_backend_preset(enabled, &rendered).unwrap(),
        rendered
    );
    let disabled = render_ha_backend_preset("[packages.ha]\nenable = false\n", &rendered).unwrap();
    assert!(disabled.lines().any(|line| line == "disable pcsd.service"));
    assert!(!disabled.lines().any(|line| line == "enable pcsd.service"));
    for member in [
        "corosync.service",
        "pacemaker.service",
        "mios-ha-bootstrap.service",
    ] {
        assert!(disabled
            .lines()
            .any(|line| line == format!("disable {member}")));
    }
}

#[test]
fn ha_backend_preset_rejects_ambiguous_policy_before_writing() {
    let enabled = "[packages.ha]\nenable = true\n";
    for roster in [
        "disable pcsd.service\n",
        "# MIOS-GEN: HA-BACKEND-PRESET BEGIN\n",
        "# MIOS-GEN: HA-BACKEND-PRESET END\n# MIOS-GEN: HA-BACKEND-PRESET BEGIN\n",
        "prefix # MIOS-GEN: HA-BACKEND-PRESET BEGIN\n# MIOS-GEN: HA-BACKEND-PRESET END\n",
    ] {
        let temp = tempfile::tempdir().unwrap();
        write_fixture(temp.path(), "usr/share/mios/mios.toml", enabled);
        write_fixture(temp.path(), HA_BACKEND_PRESET, roster);
        assert!(
            project_deployment(temp.path(), DeploymentKind::HaBackendPreset, false, None).is_err()
        );
        assert_eq!(
            fs::read_to_string(temp.path().join(HA_BACKEND_PRESET)).unwrap(),
            roster
        );
    }
    for ssot in ["[packages.ha]\nenable = 'yes'\n", "[packages]\n"] {
        assert!(render_ha_backend_preset(ssot, "").is_err());
    }
}

#[test]
fn ha_backend_preset_cli_projects_checks_and_detects_profile_drift() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        "usr/share/mios/mios.toml",
        "[packages.ha]\nenable = true\n",
    );
    write_fixture(
        temp.path(),
        HA_BACKEND_PRESET,
        "# AI-hint: fixture\n\ndisable pacemaker.service\n",
    );
    let invoke = |check: bool| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_mios-unit-gen"));
        command
            .args(["ha-backend-preset", "--root"])
            .arg(temp.path());
        if check {
            command.arg("--check");
        }
        command.output().unwrap()
    };
    assert!(invoke(false).status.success());
    assert!(invoke(true).status.success());
    write_fixture(
        temp.path(),
        "usr/share/mios/mios.toml",
        "[packages.ha]\nenable = false\n",
    );
    let drift = invoke(true);
    assert!(!drift.status.success());
    assert!(String::from_utf8_lossy(&drift.stderr).contains(HA_BACKEND_PRESET));
    assert!(invoke(false).status.success());
    assert!(invoke(true).status.success());
}

fn service_ssot() -> &'static str {
    "[cockpit]\nallow_unencrypted = false\nlogin_to = true\nidle_timeout = 15\n\n[identity.ipa]\nenabled = true\nrealm = 'EXAMPLE.INTERNAL'\nserver = 'ipa.example.internal'\ndomain = 'example.internal'\nenroll_principal = 'admin'\notp_file = '/etc/mios/secrets.env'\notp_key = 'MIOS_IPA_OTP'\n"
}

#[test]
fn cockpit_projects_every_declared_setting() {
    let body = render_cockpit(service_ssot()).unwrap();
    assert!(body.contains(
        "[WebService]\nAllowUnencrypted = false\nLoginTo = true\n\n[Session]\nIdleTimeout = 15\n"
    ));
    assert!(body.contains("regenerate with mios-unit-gen cockpit"));
}

#[test]
fn cockpit_rejects_missing_malformed_and_wrongly_typed_settings() {
    for input in [
        String::new(),
        "[cockpit".into(),
        service_ssot().replace("allow_unencrypted = false", "allow_unencrypted = 'false'"),
        service_ssot().replace("idle_timeout = 15", "idle_timeout = -1"),
        service_ssot().replace("idle_timeout = 15", "idle_timeout = '15'"),
        service_ssot().replace("login_to = true\n", ""),
    ] {
        assert!(
            render_cockpit(&input).is_err(),
            "accepted invalid input: {input}"
        );
    }
}

#[test]
fn ipa_projects_all_enrollment_fields_without_a_credential_value() {
    let body = render_ipa_enroll(service_ssot()).unwrap();
    for line in [
        "MIOS_IPA_ENABLED=\"true\"",
        "MIOS_IPA_REALM=\"EXAMPLE.INTERNAL\"",
        "MIOS_IPA_SERVER=\"ipa.example.internal\"",
        "MIOS_IPA_DOMAIN=\"example.internal\"",
        "MIOS_IPA_ENROLL_PRINCIPAL=\"admin\"",
        "MIOS_IPA_OTP_FILE=\"/etc/mios/secrets.env\"",
        "MIOS_IPA_OTP_KEY=\"MIOS_IPA_OTP\"",
    ] {
        assert!(body.lines().any(|s| s == line), "missing {line}");
    }
    assert!(!body.contains("MIOS_IPA_PASSWORD="));
}

#[test]
fn ipa_otp_file_that_names_the_secrets_file_projects_its_path() {
    let input = format!(
        "{}\n[remote.gnome]\ncredentials_file = '/etc/mios/secrets.env'\n",
        service_ssot().replace(
            "otp_file = '/etc/mios/secrets.env'",
            "otp_file = '${MIOS_REMOTE_GNOME_CREDENTIALS_FILE}'"
        )
    );
    let body = render_ipa_enroll(&input).unwrap();
    assert!(
        body.lines()
            .any(|s| s == "MIOS_IPA_OTP_FILE=\"/etc/mios/secrets.env\""),
        "{body}"
    );
    let unknown = input.replace("MIOS_REMOTE_GNOME_CREDENTIALS_FILE", "MIOS_NO_SUCH_FILE");
    assert!(render_ipa_enroll(&unknown).is_err());
}

#[test]
fn ipa_values_roundtrip_through_bash_without_expanding_shell_syntax() {
    let realm = "quote\" slash\\ dollar$HOME $(printf injected) `printf injected`";
    let input = service_ssot().replace(
        "realm = 'EXAMPLE.INTERNAL'",
        &format!("realm = {}", toml::Value::String(realm.into())),
    );
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        "enroll.env",
        &render_ipa_enroll(&input).unwrap(),
    );
    let result = std::process::Command::new("bash")
        .args([
            "-c",
            "source \"$1\"; printf '%s' \"$MIOS_IPA_REALM\"",
            "mios-test",
        ])
        .arg(temp.path().join("enroll.env"))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(String::from_utf8(result.stdout).unwrap(), realm);
}

#[test]
fn invalid_service_settings_do_not_overwrite_existing_outputs() {
    let temp = tempfile::tempdir().unwrap();
    for (kind, path, input) in [
        (
            DeploymentKind::Cockpit,
            COCKPIT_CONF,
            service_ssot().replace("idle_timeout = 15", "idle_timeout = false"),
        ),
        (
            DeploymentKind::IpaEnroll,
            IPA_ENROLL_ENV,
            service_ssot().replace("otp_key = 'MIOS_IPA_OTP'", "otp_key = 'bad-key'"),
        ),
        (
            DeploymentKind::IpaEnroll,
            IPA_ENROLL_ENV,
            service_ssot().replace("enabled = true", "enabled = 1"),
        ),
        (
            DeploymentKind::IpaEnroll,
            IPA_ENROLL_ENV,
            service_ssot().replace("realm = 'EXAMPLE.INTERNAL'", "realm = \"bad\\nrealm\""),
        ),
        (
            DeploymentKind::IpaEnroll,
            IPA_ENROLL_ENV,
            service_ssot().replace("domain = 'example.internal'\n", ""),
        ),
    ] {
        write_fixture(temp.path(), path, "known-good\n");
        write_fixture(temp.path(), "usr/share/mios/mios.toml", &input);
        assert!(project_deployment(temp.path(), kind, false, None).is_err());
        assert_eq!(
            fs::read_to_string(temp.path().join(path)).unwrap(),
            "known-good\n"
        );
    }
}

#[test]
fn service_cli_projects_independent_roots_and_checks_corruption() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(temp.path(), "source.toml", service_ssot());
    for (mode, path) in [("cockpit", COCKPIT_CONF), ("ipa-enroll", IPA_ENROLL_ENV)] {
        let invoke = |check: bool| {
            let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_mios-unit-gen"));
            command
                .arg(mode)
                .arg("--root")
                .arg(temp.path().join("output"))
                .arg("--toml")
                .arg(temp.path().join("source.toml"));
            if check {
                command.arg("--check");
            }
            command.output().unwrap()
        };
        assert!(invoke(false).status.success());
        assert!(invoke(true).status.success());
        write_fixture(&temp.path().join("output"), path, "corrupt\n");
        let result = invoke(true);
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains(path));
        assert_eq!(
            fs::read_to_string(temp.path().join("output").join(path)).unwrap(),
            "corrupt\n"
        );
    }
}

#[test]
fn committed_service_configs_match_ssot() {
    for kind in [DeploymentKind::Cockpit, DeploymentKind::IpaEnroll] {
        assert_eq!(project_deployment(&root(), kind, true, None).unwrap(), 1);
    }
}

#[test]
fn bootc_install_config_projects_install_and_rejects_unknown_filesystems() {
    let ok =
        mios_unit_gen::render_bootc_install("[bootc_install]\nroot_fs_type = \"btrfs\"\n").unwrap();
    assert!(ok.contains("[install]\nroot-fs-type = \"btrfs\"\n"), "{ok}");
    assert!(
        mios_unit_gen::render_bootc_install("[bootc_install]\nroot_fs_type = \"zfs\"\n").is_err()
    );
    assert!(mios_unit_gen::render_bootc_install("[image]\nref = \"x\"\n").is_err());
    let repart = mios_unit_gen::render_repart_root(
        "[bootc_install]\nroot_fs_type = \"xfs\"\nroot_min_gb = 90\nroot_padding_gb = 2\n",
    )
    .unwrap();
    assert!(
        repart.contains("SizeMinBytes=90G\nPaddingMinBytes=2G\nFormat=xfs\n"),
        "{repart}"
    );
    assert!(mios_unit_gen::render_repart_root(
        "[bootc_install]\nroot_fs_type = \"xfs\"\nroot_min_gb = 0\nroot_padding_gb = 2\n"
    )
    .is_err());
}

#[test]
fn the_check_names_up_to_ten_undeclared_units_and_counts_the_rest() {
    for (user, table, folder) in [(false, "units", "system"), (true, "user_units", "user")] {
        for (extra, named, rest) in [(0, 0, None), (3, 3, None), (14, 10, Some("and 4 more"))] {
            let temp = tempfile::tempdir().unwrap();
            let ssot = format!(
                "[{table}.\"a.service\".Service]\nExecStart = \"/bin/true\"\n[unit_projection]\nmax_undeclared = 0\nmax_undeclared_user = 0\n"
            );
            write_fixture(temp.path(), "usr/share/mios/mios.toml", &ssot);
            let unit = "[Service]\nExecStart=/bin/true\n";
            let names = (0..extra).map(|i| format!("zz-{i:02}")).chain(["a".into()]);
            for name in names {
                let path = format!("usr/lib/systemd/{folder}/{name}.service");
                write_fixture(temp.path(), &path, unit);
            }
            let done = std::process::Command::new(env!("CARGO_BIN_EXE_mios-unit-gen"))
                .args(["--check", "--root"])
                .arg(temp.path())
                .args(user.then_some("--user"))
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&done.stderr);
            assert_eq!(done.status.success(), extra == 0, "{folder}: {said}");
            assert_eq!(said.matches("UNDECLARED zz-").count(), named, "{said}");
            let more = said.lines().find(|l| l.contains("more not named"));
            assert_eq!(more.is_some(), rest.is_some(), "{said}");
            assert!(more.unwrap_or_default().contains(rest.unwrap_or_default()));
        }
    }
}

/// User services must never be projected into the system manager's directory.
#[test]
fn user_scope_isolated_and_detects_missing_and_drift() {
    use mios_unit_gen::{project_user, render_user_units};
    let temp = tempfile::tempdir().unwrap();
    let doc = r#"
[units."same.service".Service]
ExecStart = "/bin/system"
[user_units."same.service".Service]
ExecStart = "/bin/user"
[user_units."session.target".Unit]
Wants = "same.service"
"#;
    write_fixture(temp.path(), "usr/share/mios/mios.toml", doc);
    write_fixture(
        temp.path(),
        "usr/lib/systemd/system/same.service",
        "[Service]\nExecStart=/bin/system\n",
    );
    let rendered = render_user_units(doc).unwrap();
    assert!(rendered["same.service"].contains("ExecStart=/bin/user"));
    let missing = project_user(temp.path()).unwrap();
    assert_eq!(missing.missing, ["same.service", "session.target"]);
    for (name, body) in &rendered {
        write_fixture(temp.path(), &format!("usr/lib/systemd/user/{name}"), body);
    }
    let good = project_user(temp.path()).unwrap();
    assert_eq!(good.faithful.len(), 2);
    assert!(good.drifted.is_empty());
    write_fixture(
        temp.path(),
        "usr/lib/systemd/user/same.service",
        "[Service]\nExecStart=/bin/wrong\n",
    );
    assert_eq!(project_user(temp.path()).unwrap().drifted, ["same.service"]);
    assert_eq!(project(temp.path()).unwrap().faithful, ["same.service"]);
}

/// A directive systemd cannot expand that is the same fact as another key names that key; the
/// generator bakes the value the resolver emits for it. A bare Exec*= reference stays for systemd.
#[test]
fn a_directive_that_names_another_key_is_baked_from_it() {
    use mios_unit_gen::render_user_units;
    let doc = r#"
[user_units."tool.service".Unit]
Documentation = "file:///usr/libexec/mios/tool"
ConditionFileIsExecutable = "${MIOS_USER_UNITS_TOOL_SERVICE_SERVICE_EXECSTART}"
[user_units."tool.service".Service]
ExecStart = "/usr/libexec/mios/tool"
ExecStartPost = "/bin/echo ${MIOS_USER_UNITS_TOOL_SERVICE_SERVICE_EXECSTART}"
[user_units."tool.timer".Unit]
Documentation = "${MIOS_USER_UNITS_TOOL_SERVICE_UNIT_DOCUMENTATION}"
ConditionPathExists = "${MIOS_NO_SUCH_KEY}"
"#;
    let rendered = render_user_units(doc).unwrap();
    let service = &rendered["tool.service"];
    assert!(
        service.contains("\nConditionFileIsExecutable=/usr/libexec/mios/tool\n"),
        "{service}"
    );
    assert!(
        service.contains(
            "\nExecStartPost=/bin/echo ${MIOS_USER_UNITS_TOOL_SERVICE_SERVICE_EXECSTART}\n"
        ),
        "a runtime Exec*= reference is systemd's: {service}"
    );
    let timer = &rendered["tool.timer"];
    assert!(
        timer.contains("\nDocumentation=file:///usr/libexec/mios/tool\n"),
        "{timer}"
    );
    // An unknown name is left as written, so the UNEXPANDABLE gate reports it.
    assert!(
        timer.contains("\nConditionPathExists=${MIOS_NO_SUCH_KEY}\n"),
        "{timer}"
    );
    assert_eq!(
        mios_unit_gen::unexpandable_placeholders(timer).len(),
        1,
        "{timer}"
    );
}

#[test]
fn shipped_user_session_units_match_ssot() {
    let p = mios_unit_gen::project_user(&root()).unwrap();
    assert!(p.missing.is_empty(), "{:?}", p.missing);
    assert!(p.drifted.is_empty(), "{:?}", p.drifted);
    assert!(p.faithful.contains(&"mios-shell.service".into()));
    assert!(p.faithful.contains(&"mios-desktop.target".into()));
    assert!(p.faithful.contains(&"mios-wallpaper.service".into()));
}

/// Coverage ratchet: every shipped unit and drop-in is declared, or the count
/// of those that are not sits exactly at its shrink-only ceiling.
#[test]
fn test_undeclared_units_sit_at_their_ceiling() {
    let ssot = ssot();
    for (user, key) in [(false, "max_undeclared"), (true, "max_undeclared_user")] {
        let p = if user {
            mios_unit_gen::project_user(&root())
        } else {
            project(&root())
        }
        .unwrap();
        let max = mios_unit_gen::projection_ceiling(&ssot, key).unwrap();
        assert_eq!(
            Some(p.undeclared.len()),
            max,
            "[unit_projection].{key} must equal the undeclared count (it only comes down): {:#?}",
            p.undeclared
        );
        if user {
            assert!(
                p.drifted.is_empty(),
                "[user_units.*] drifted: {:#?}",
                p.drifted
            );
            assert!(
                p.missing.is_empty(),
                "[user_units.*] missing: {:#?}",
                p.missing
            );
        }
    }
}

/// XW51B8MG / 43B32AST: nothing the projection ships carries a placeholder
/// systemd leaves unexpanded.
#[test]
fn test_projected_units_carry_no_unexpandable_placeholder() {
    let ssot = ssot();
    for rendered in [
        mios_unit_gen::render_units(&ssot).unwrap(),
        mios_unit_gen::render_user_units(&ssot).unwrap(),
    ] {
        for (name, body) in &rendered {
            let found = mios_unit_gen::unexpandable_placeholders(body);
            assert!(found.is_empty(), "{name}: {found:?}");
        }
    }
}

/// 6S2G69Q2: the strict-without-a-writable-path list is exactly the measured set.
#[test]
fn test_strict_no_write_list_is_exact() {
    let ssot = ssot();
    for (user, key) in [(false, "strict_no_write"), (true, "strict_no_write_user")] {
        let rendered = if user {
            mios_unit_gen::render_user_units(&ssot)
        } else {
            mios_unit_gen::render_units(&ssot)
        }
        .unwrap();
        let mut listed = mios_unit_gen::projection_list(&ssot, key).unwrap();
        listed.sort();
        assert_eq!(
            mios_unit_gen::strict_without_write_grant(&rendered),
            listed,
            "[unit_projection].{key}"
        );
    }
}

/// The gate goes red on a hand-edited projected unit, and `--write` (the
/// generator) is what puts it back. Run on a scratch copy of the real SSOT.
#[test]
fn test_hand_edited_projected_unit_is_drift_and_write_restores_it() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(temp.path(), "usr/share/mios/mios.toml", &ssot());
    let written = mios_unit_gen::write_projection(temp.path(), false).unwrap();
    assert!(!written.is_empty());
    let p = project(temp.path()).unwrap();
    assert!(
        p.drifted
            .iter()
            .all(|d| drift_register(&ssot()).unwrap().contains(d)),
        "{:#?}",
        p.drifted
    );
    let victim = p.faithful.first().expect("a faithful unit").clone();
    let path = temp.path().join("usr/lib/systemd/system").join(&victim);
    let mut body = fs::read_to_string(&path).unwrap();
    body.push_str("# hand edit\n");
    fs::write(&path, &body).unwrap();
    let p = project(temp.path()).unwrap();
    assert!(
        p.drifted.contains(&victim),
        "a hand edit of {victim} was not drift"
    );
    assert_eq!(
        mios_unit_gen::write_projection(temp.path(), false).unwrap(),
        vec![victim.clone()]
    );
    assert!(project(temp.path()).unwrap().faithful.contains(&victim));
}

/// Every shipped unit's declaration is the importer's inverse: re-importing a
/// faithful unit yields a declaration that renders the same file.
#[test]
fn test_reimport_of_every_faithful_unit_round_trips() {
    let ssot = ssot();
    for (user, table, dir) in [
        (false, "units", "usr/lib/systemd/system"),
        (true, "user_units", "usr/lib/systemd/user"),
    ] {
        let p = if user {
            mios_unit_gen::project_user(&root())
        } else {
            project(&root())
        }
        .unwrap();
        for name in &p.faithful {
            let body = fs::read_to_string(root().join(dir).join(name)).unwrap();
            mios_unit_gen::import_unit(&ssot, table, name, &body)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }
}

/// The projection is complete: every shipped unit and drop-in, system and
/// user, is declared and renders faithfully -- the register is drained.
#[test]
fn test_the_whole_unit_tree_is_projected() {
    let ssot = ssot();
    assert!(
        drift_register(&ssot).unwrap().is_empty(),
        "[unit_projection].drift is drained; keep it so"
    );
    assert_eq!(
        mios_unit_gen::projection_ceiling(&ssot, "max_drift").unwrap(),
        Some(0)
    );
    for user in [false, true] {
        let p = if user {
            mios_unit_gen::project_user(&root())
        } else {
            project(&root())
        }
        .unwrap();
        assert!(
            p.drifted.is_empty() && p.undeclared.is_empty() && p.missing.is_empty(),
            "{p:#?}"
        );
    }
}

#[test]
fn launcher_condition_uses_the_configured_operator_uid() {
    let mut source: toml::Value = toml::from_str(&ssot()).unwrap();
    for (username, uid) in [("renamed-operator", 1000), ("alternate-operator", 1107)] {
        source["identity"]["username"] = username.into();
        source["remote"]["rdp"]["operator_uid"] = uid.into();
        let rendered =
            mios_unit_gen::render_user_units(&toml::to_string(&source).unwrap()).unwrap();
        let unit = &rendered["mios-launcher.service"];
        assert!(unit.contains(&format!("ConditionUser={uid}\n")));
        for other in ["root", "user", username, "0", "820", "828"] {
            assert!(!unit
                .lines()
                .any(|line| line == format!("ConditionUser={other}")));
        }
        assert!(mios_unit_gen::unexpandable_placeholders(unit).is_empty());
    }
}

#[test]
fn launcher_condition_rejects_missing_or_invalid_operator_uid() {
    for field in [
        "",
        "operator_uid = 0",
        "operator_uid = -1",
        "operator_uid = 4294967295",
        "operator_uid = \"1000\"",
    ] {
        let source = format!(
            r#"[remote.rdp]
{field}
[user_units."mios-launcher.service".Unit]
ConditionUser = "${{MIOS_REMOTE_RDP_OPERATOR_UID}}"
"#
        );
        let rendered = mios_unit_gen::render_user_units(&source).unwrap();
        assert!(
            !mios_unit_gen::unexpandable_placeholders(&rendered["mios-launcher.service"])
                .is_empty(),
            "{field}"
        );
    }
}

#[test]
fn cockpit_is_one_native_proxy_with_both_configured_listeners() {
    let mut doc: toml::Value = toml::from_str(&ssot()).expect("SSOT parses");
    assert!(doc["containers"].get("mios-cockpit-link").is_none());
    assert!(doc["quadlets"]["enable"].get("mios-cockpit-link").is_none());
    assert!(!root()
        .join("usr/share/containers/systemd/mios-cockpit-link.container")
        .exists());
    let ui = fs::read_to_string(root().join("usr/share/mios/configurator/mios.html")).unwrap();
    assert!(!ui.contains("name: \"mios-cockpit-link\""));
    for stack in [0, 1] {
        doc["ports"]["stack_id"] = toml::Value::Integer(stack);
        doc["ports"]["cockpit"] = toml::Value::Integer(18110);
        doc["ports"]["cockpit_link"] = toml::Value::Integer(18120);
        doc["ports"]["cockpit_internal"] = toml::Value::Integer(19090);
        doc["ports"]["categories"]["admin"]["pinned"]["cockpit_internal"] =
            toml::Value::Integer(19090);
        doc["network"]["loopback"] = toml::Value::String("127.0.0.2".into());
        let units = mios_unit_gen::render_units(&toml::to_string(&doc).unwrap()).unwrap();
        let socket = &units["mios-cockpit-link.socket"];
        let listeners: String = socket
            .lines()
            .filter(|line| line.starts_with("ListenStream="))
            .map(|line| format!("{line}\n"))
            .collect();
        let expected_listeners = format!(
            "ListenStream=0.0.0.0:{}\nListenStream=0.0.0.0:{}\n",
            18110 + stack * 10000,
            18120 + stack * 10000
        );
        assert_eq!(listeners.as_bytes(), expected_listeners.as_bytes());
        assert_eq!(socket.matches("ListenStream=").count(), 2);
        let cockpit_dropin = &units["cockpit.socket.d/listen.conf"];
        assert_eq!(
            cockpit_dropin.as_bytes(),
            b"[Socket]\nListenStream=\nListenStream=0.0.0.0:19090\nFreeBind=yes\nReusePort=yes\n"
        );
        let service = &units["mios-cockpit-link.service"];
        assert!(
            service.contains("ExecStart=/usr/lib/systemd/systemd-socket-proxyd 127.0.0.2:19090")
        );
        assert!(!service.contains("${"));
        assert!(!service.contains("podman"));
        assert!(service.contains("Requires=cockpit.socket mios-cockpit-link.socket"));
        assert!(service.contains("DynamicUser=yes"));
        assert!(service.contains("NoNewPrivileges=yes"));
    }
}

#[test]
fn cockpit_projection_respects_native_presets_and_service_plane_role() {
    let doc: toml::Value = toml::from_str(&ssot()).unwrap();
    assert_eq!(
        doc["blade"]["requires"]["mios-cockpit-link"][0].as_str(),
        Some("service-plane")
    );
    let preset =
        fs::read_to_string(root().join("usr/lib/systemd/system-preset/90-mios.preset")).unwrap();
    for unit in [
        "cockpit.socket",
        "mios-cockpit-link.socket",
        "mios-cockpit-link.service",
    ] {
        assert!(preset.lines().any(|line| line == format!("enable {unit}")));
    }
}

#[test]
fn forgejo_floats_only_at_the_bake_and_ships_as_the_locally_built_image() {
    let doc: toml::Value = toml::from_str(&ssot()).unwrap();
    let forge = &doc["services"]["forge"];
    // The SSOT floats the upstream tag. Only the bake input may name it.
    assert_eq!(doc["versions"]["forgejo"].as_str(), Some("latest"));
    assert_eq!(
        forge["base_image"].as_str(),
        Some("codeberg.org/forgejo/forgejo:latest")
    );
    assert_eq!(
        forge["source_url"].as_str(),
        Some("https://codeberg.org/forgejo/forgejo.git")
    );
    assert_eq!(forge["image"].as_str(), Some("localhost/mios-forge:latest"));
    for image in [
        doc["containers"]["mios-forge"]["Container"]["Image"].as_str(),
        doc["image"]["sidecars"]["forge"].as_str(),
    ] {
        assert_eq!(image, Some("${MIOS_SERVICES_FORGE_IMAGE}"));
    }
    assert_eq!(
        ssot()
            .matches("codeberg.org/forgejo/forgejo:latest")
            .count(),
        1,
        "only the bake base image may name the upstream float tag"
    );
    // The bake resolves the float once to a stable release and pins what it
    // resolved, so the shipped image never depends on a moving tag.
    let bake = fs::read_to_string(root().join("usr/libexec/mios/57-mios-sys-build.sh")).unwrap();
    for anchor in [
        "/usr/bin/mios-bake-plan latest-git",
        "/usr/bin/mios-bake-plan latest-image",
        "[[ \"$_forge_ref\" =~ ^v?[0-9]+(\\.[0-9]+)*$ ]]",
        "Forgejo source and official image release differ",
        "[[ \"$_forge_commit\" =~ ^[0-9a-f]{40}$",
        "--build-arg \"BASE_IMAGE=${_forge_base}@${_forge_base_digest}\"",
        "--build-arg \"SOURCE_COMMIT=$_forge_commit\"",
        "keys=(\"source_ref\",\"source_commit\",\"base_image\",\"base_digest\",\"builder_image\",\"builder_digest\",\"patch_sha256\",\"image_digest\")",
    ] {
        assert!(
            bake.contains(anchor),
            "the Forgejo bake no longer pins its inputs: {anchor}"
        );
    }
    assert!(root()
        .join("usr/share/mios/forge/password-stdin.patch")
        .is_file());
}

fn operator_ssot(user: &str) -> String {
    format!("[identity]\nusername = {user:?}\n[units.\"fixture.service\".Service]\nUser = '${{MIOS_IDENTITY_USERNAME}}'\nGroup = '${{MIOS_IDENTITY_USERNAME}}'\n[units.\"dedicated.service\".Service]\nUser='mios-ai'\n")
}

const ONE_PROJECTED: OperatorProjection = OperatorProjection {
    projected: 1,
    removed: 0,
};

fn selected_operator_ssot(unit: &str) -> String {
    format!("[identity]\nusername = 'operator'\n[units.\"{unit}\".Service]\nUser = '${{MIOS_IDENTITY_USERNAME}}'\nGroup = '${{MIOS_IDENTITY_USERNAME}}'\n")
}

#[test]
fn operator_identity_uses_protected_host_layers_and_actual_primary_group() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        "usr/share/mios/mios.toml",
        &operator_ssot("vendoruser"),
    );
    write_fixture(
        temp.path(),
        "etc/mios/mios.toml",
        "[identity]\nusername='hostuser'\n",
    );
    write_fixture(
        temp.path(),
        "etc/mios/mios.d/90-operator.toml",
        "[identity]\nusername='actualuser'\n",
    );
    let output = temp
        .path()
        .join("etc/systemd/system/fixture.service.d/20-mios-operator.conf");
    assert!(mios_unit_gen::project_operator_identity(temp.path(), false).is_err());
    assert_eq!(
        mios_unit_gen::project_operator_identity(temp.path(), true).unwrap(),
        ONE_PROJECTED
    );
    let first = fs::read_to_string(&output).unwrap();
    assert!(first.contains("User=actualuser\nGroup=\n"), "{first}");
    assert!(!temp
        .path()
        .join("etc/systemd/system/dedicated.service.d")
        .exists());
    assert_eq!(
        mios_unit_gen::project_operator_identity(temp.path(), false).unwrap(),
        ONE_PROJECTED
    );
    assert_eq!(
        mios_unit_gen::project_operator_identity(temp.path(), true).unwrap(),
        ONE_PROJECTED
    );
    assert_eq!(fs::read_to_string(output).unwrap(), first);
}

#[test]
fn operator_identity_rejects_root_controls_specifiers_and_traversal() {
    for user in [
        "root",
        "",
        "0",
        "bad\nUser=root",
        "%u",
        "../name",
        "bad:name",
    ] {
        assert!(
            mios_unit_gen::render_operator_identity(&operator_ssot(user)).is_err(),
            "{user:?}"
        );
    }
    let traversing = operator_ssot("operator").replace("fixture.service", "../fixture.service");
    assert!(mios_unit_gen::render_operator_identity(&traversing).is_err());
}

#[test]
fn operator_identity_preserves_administrator_file_and_fails_before_other_writes() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        "usr/share/mios/mios.toml",
        &operator_ssot("operator"),
    );
    let relative = "etc/systemd/system/fixture.service.d/20-mios-operator.conf";
    write_fixture(
        temp.path(),
        relative,
        "# Admin owned\n[Service]\nUser=other\n",
    );
    assert!(mios_unit_gen::project_operator_identity(temp.path(), true).is_err());
    assert_eq!(
        fs::read_to_string(temp.path().join(relative)).unwrap(),
        "# Admin owned\n[Service]\nUser=other\n"
    );
}

#[cfg(unix)]
#[test]
fn operator_identity_refuses_symlinks_and_shared_writable_parents() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        "usr/share/mios/mios.toml",
        &operator_ssot("operator"),
    );
    let outside = tempfile::tempdir().unwrap();
    let parent = temp.path().join("etc/systemd/system");
    fs::create_dir_all(parent.parent().unwrap()).unwrap();
    symlink(outside.path(), &parent).unwrap();
    assert!(mios_unit_gen::project_operator_identity(temp.path(), true).is_err());
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    fs::remove_file(&parent).unwrap();
    fs::create_dir_all(&parent).unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(mios_unit_gen::project_operator_identity(temp.path(), true).is_err());
}

#[test]
fn operator_identity_removes_owned_drop_ins_for_units_the_ssot_no_longer_selects() {
    let temp = tempfile::tempdir().unwrap();
    let vendor = "usr/share/mios/mios.toml";
    let system = "etc/systemd/system";
    write_fixture(
        temp.path(),
        vendor,
        &selected_operator_ssot("fixture.service"),
    );
    assert_eq!(
        mios_unit_gen::project_operator_identity(temp.path(), true).unwrap(),
        ONE_PROJECTED
    );
    let retired = format!("{system}/fixture.service.d/{OPERATOR_DROPIN}");
    assert!(temp.path().join(&retired).is_file());

    // A later release runs fixture.service as a dedicated account. Its old
    // drop-in would still force the operator account, so it must not survive.
    write_fixture(
        temp.path(),
        vendor,
        &selected_operator_ssot("moved.service"),
    );
    assert!(mios_unit_gen::project_operator_identity(temp.path(), false).is_err());
    assert_eq!(
        mios_unit_gen::project_operator_identity(temp.path(), true).unwrap(),
        OperatorProjection {
            projected: 1,
            removed: 1
        }
    );
    assert!(!temp.path().join(&retired).exists());
    assert!(!temp
        .path()
        .join(format!("{system}/fixture.service.d"))
        .exists());
    assert!(temp
        .path()
        .join(format!("{system}/moved.service.d/{OPERATOR_DROPIN}"))
        .is_file());
    assert_eq!(
        mios_unit_gen::project_operator_identity(temp.path(), false).unwrap(),
        ONE_PROJECTED
    );
}

#[test]
fn operator_identity_leaves_administrator_content_at_a_retired_path_alone() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        "usr/share/mios/mios.toml",
        &selected_operator_ssot("moved.service"),
    );
    let administrator = format!("etc/systemd/system/fixture.service.d/{OPERATOR_DROPIN}");
    let body = "# Administrator owned\n[Service]\nUser=other\n";
    write_fixture(temp.path(), &administrator, body);
    assert_eq!(
        mios_unit_gen::project_operator_identity(temp.path(), true).unwrap(),
        ONE_PROJECTED
    );
    assert_eq!(
        fs::read_to_string(temp.path().join(administrator)).unwrap(),
        body
    );
}

#[test]
fn operator_identity_keeps_a_retired_directory_holding_administrator_drop_ins() {
    let temp = tempfile::tempdir().unwrap();
    let vendor = "usr/share/mios/mios.toml";
    let system = "etc/systemd/system";
    write_fixture(
        temp.path(),
        vendor,
        &selected_operator_ssot("fixture.service"),
    );
    assert_eq!(
        mios_unit_gen::project_operator_identity(temp.path(), true).unwrap(),
        ONE_PROJECTED
    );
    let kept = format!("{system}/fixture.service.d/50-administrator.conf");
    write_fixture(temp.path(), &kept, "[Service]\nEnvironment=KEEP=1\n");
    write_fixture(
        temp.path(),
        vendor,
        &selected_operator_ssot("moved.service"),
    );
    assert_eq!(
        mios_unit_gen::project_operator_identity(temp.path(), true).unwrap(),
        OperatorProjection {
            projected: 1,
            removed: 1
        }
    );
    assert!(temp.path().join(kept).is_file());
    assert!(!temp
        .path()
        .join(format!("{system}/fixture.service.d/{OPERATOR_DROPIN}"))
        .exists());
}

#[cfg(unix)]
#[test]
fn operator_identity_never_removes_through_a_symbolic_link() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    write_fixture(
        temp.path(),
        "usr/share/mios/mios.toml",
        &selected_operator_ssot("moved.service"),
    );
    let outside = tempfile::tempdir().unwrap();
    let linked = format!("{OPERATOR_IDENTITY_HEADER}[Service]\nUser=old\n");
    fs::write(outside.path().join(OPERATOR_DROPIN), &linked).unwrap();
    let system = temp.path().join("etc/systemd/system");
    fs::create_dir_all(&system).unwrap();
    symlink(outside.path(), system.join("fixture.service.d")).unwrap();
    assert_eq!(
        mios_unit_gen::project_operator_identity(temp.path(), true).unwrap(),
        ONE_PROJECTED
    );
    assert_eq!(
        fs::read_to_string(outside.path().join(OPERATOR_DROPIN)).unwrap(),
        linked
    );
}

#[test]
fn operator_units_require_the_identity_projection_and_are_ordered_after_it() {
    let doc: toml::Value = toml::from_str(&ssot()).unwrap();
    let units = doc["units"].as_table().expect("units table");
    let ordered: Vec<&str> = units[OPERATOR_UNIT]["Unit"]["Before"]
        .as_str()
        .expect("the identity unit orders itself before the operator services")
        .split_whitespace()
        .collect();
    let selected: BTreeSet<&str> = units
        .iter()
        .filter(|(_, unit)| {
            unit.get("Service")
                .and_then(|service| service.get("User"))
                .and_then(toml::Value::as_str)
                == Some("${MIOS_IDENTITY_USERNAME}")
        })
        .map(|(name, _)| name.as_str())
        .collect();
    assert!(!selected.is_empty());
    for &name in &selected {
        assert_eq!(
            units[name]["Unit"]["Requires"].as_str(),
            Some(OPERATOR_UNIT),
            "{name} selects the operator account without requiring its projection"
        );
        assert!(
            ordered.contains(&name),
            "{name} is missing from the Before list of {OPERATOR_UNIT}"
        );
    }
    for name in ordered {
        assert!(
            selected.contains(&name),
            "{name} no longer selects the operator account"
        );
    }
    let service = &units[OPERATOR_UNIT]["Service"];
    assert_eq!(service["Type"].as_str(), Some("oneshot"));
    assert_eq!(
        service["ExecStart"].as_str(),
        Some("/usr/bin/mios-unit-gen operator-identity --root / --write")
    );
    assert_eq!(
        service["ExecStartPost"].as_str(),
        Some("/usr/bin/systemctl daemon-reload")
    );
    assert_eq!(
        service["ReadWritePaths"].as_str(),
        Some("/etc/systemd/system")
    );
    assert_eq!(service["ProtectSystem"].as_str(), Some("strict"));
    assert_eq!(service["NoNewPrivileges"].as_str(), Some("yes"));
    // The projection covers exactly the services that select the account.
    let rendered = mios_unit_gen::render_operator_identity(&ssot()).unwrap();
    let projected: BTreeSet<&str> = rendered
        .keys()
        .map(|path| {
            path.strip_prefix("etc/systemd/system/")
                .and_then(|path| path.strip_suffix(&format!(".d/{OPERATOR_DROPIN}")))
                .expect("projection path shape")
        })
        .collect();
    assert_eq!(projected, selected);
}

#[test]
fn render_cli_emits_lf_only_from_crlf_ssot_fixture() {
    let temp = tempfile::tempdir().unwrap();
    let unit = "[units.\"line-ending.service\"]\ncomment = \"\"\"# line 1\n# line 2\"\"\"\n[units.\"line-ending.service\".Service]\nExecStart = \"/usr/bin/true\"\n";
    let ssot = format!("{unit}{}", unit.replace("units.", "user_units."));
    write_fixture(
        temp.path(),
        "usr/share/mios/mios.toml",
        &ssot.replace('\n', "\r\n"),
    );

    let binary = env!("CARGO_BIN_EXE_mios-unit-gen");
    for scope in [&[][..], &["--user"]] {
        let rendered = std::process::Command::new(binary)
            .args(["--root"])
            .arg(temp.path())
            .args(["--render", "line-ending.service"])
            .args(scope)
            .output()
            .unwrap();
        assert!(
            rendered.status.success(),
            "render failed: {}",
            String::from_utf8_lossy(&rendered.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&rendered.stdout),
            "# line 1\n# line 2\n\n[Service]\nExecStart=/usr/bin/true\n"
        );
    }

    let invalid = std::process::Command::new(binary)
        .args(["--root"])
        .arg(temp.path())
        .args(["--render", "missing.service"])
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr)
        .contains("[units.\"missing.service\"] is not declared in the SSOT"));
    assert!(invalid.stdout.is_empty());
}
