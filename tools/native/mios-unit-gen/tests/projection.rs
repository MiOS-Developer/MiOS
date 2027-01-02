// AI-hint: Tests systemd unit projection against the shipped units in usr/lib/systemd/system.

//! The projection contract: `[units.*]` in the SSOT must RENDER the units the
//! tree ships, and every deployment projection writes only what it validated.
#![allow(clippy::panic, clippy::unwrap_used)]

use mios_unit_gen::{
    drift_register, project, project_deployment, project_operator_identity, render_blade_dropins,
    render_blade_karg, render_cockpit, render_ha_backend_preset, render_ipa_enroll,
    render_uki_cmdline, unexpandable_placeholders, DeploymentKind, OperatorProjection, Projection,
    BLADE_KARG, COCKPIT_CONF, HA_BACKEND_PRESET, IPA_ENROLL_ENV, OPERATOR_DROPIN,
    OPERATOR_IDENTITY_HEADER, OPERATOR_UNIT, UKI_CMDLINE,
};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::LazyLock;

const SSOT_PATH: &str = "usr/share/mios/mios.toml";
const SYSTEM_UNITS: &str = "usr/lib/systemd/system";
const USER_UNITS: &str = "usr/lib/systemd/user";

static ROOT: LazyLock<PathBuf> =
    LazyLock::new(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."));
static SSOT: LazyLock<String> = LazyLock::new(|| shipped(SSOT_PATH));
static DOC: LazyLock<toml::Value> = LazyLock::new(|| SSOT.parse().expect("SSOT parses"));
/// The shipped tree against its declarations: system units, then user units.
static SHIPPED: LazyLock<[Projection; 2]> = LazyLock::new(|| {
    [project(&ROOT), mios_unit_gen::project_user(&ROOT)].map(|p| p.expect("projection runs"))
});

fn shipped(relative: &str) -> String {
    fs::read_to_string(ROOT.join(relative)).expect(relative)
}

fn has_line(body: &str, wanted: &str) -> bool {
    body.lines().any(|line| line == wanted)
}

/// A scratch root the projections read and write.
struct Tree(tempfile::TempDir);

impl Tree {
    fn new(files: &[(&str, &str)]) -> Self {
        let tree = Tree(tempfile::tempdir().expect("scratch root"));
        for (relative, body) in files {
            tree.write(relative, body);
        }
        tree
    }

    fn with_ssot(ssot: &str) -> Self {
        Self::new(&[(SSOT_PATH, ssot)])
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn write(&self, relative: &str, body: &str) {
        let path = self.path().join(relative);
        fs::create_dir_all(path.parent().expect("a file path")).expect("fixture directory");
        fs::write(path, body).expect("fixture file");
    }

    fn append(&self, relative: &str, text: &str) {
        self.write(relative, &(self.read(relative) + text));
    }

    fn read(&self, relative: &str) -> String {
        fs::read_to_string(self.path().join(relative)).expect(relative)
    }

    fn exists(&self, relative: &str) -> bool {
        self.path().join(relative).exists()
    }

    /// `project_deployment` in write or check mode, its error as text.
    fn deploy(&self, kind: DeploymentKind, check: bool) -> Result<usize, String> {
        project_deployment(self.path(), kind, check, None).map_err(|e| e.to_string())
    }

    fn deploy_error(&self, kind: DeploymentKind, check: bool) -> String {
        self.deploy(kind, check)
            .expect_err("the projection must refuse")
    }

    fn identity(&self, write: bool) -> Option<(usize, usize)> {
        project_operator_identity(self.path(), write)
            .ok()
            .map(|OperatorProjection { projected, removed }| (projected, removed))
    }
}

fn cli<S: AsRef<OsStr>>(args: impl IntoIterator<Item = S>, cwd: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mios-unit-gen"))
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("the generator runs")
}

// --- The shipped tree -------------------------------------------------------

/// Every shipped unit and drop-in, system and user, is declared and renders
/// faithfully: the drift register is drained, the undeclared count sits at its
/// shrink-only ceiling, and neither comparison ran over an empty set.
#[test]
fn the_shipped_tree_is_exactly_its_projection() {
    let register = drift_register(&SSOT).unwrap();
    let ceiling = |key| mios_unit_gen::projection_ceiling(&SSOT, key).unwrap();
    let mut wrong = Vec::new();
    let mut expect = |holds: bool, why: String| {
        if !holds {
            wrong.push(why);
        }
    };
    expect(
        register.is_empty() && ceiling("max_drift") == Some(0),
        format!("[unit_projection].drift is drained; keep it so: {register:?}"),
    );
    for (p, scope, ceiling_key) in [
        (&SHIPPED[0], "units", "max_undeclared"),
        (&SHIPPED[1], "user_units", "max_undeclared_user"),
    ] {
        expect(
            !p.faithful.is_empty(),
            format!("[{scope}.*]: not one unit renders faithfully"),
        );
        let new: Vec<_> = p.drifted.iter().filter(|f| !register.contains(f)).collect();
        expect(
            new.is_empty(),
            format!("[{scope}.*] no longer renders these units; fix the declaration: {new:#?}"),
        );
        expect(
            p.missing.is_empty(),
            format!(
                "[{scope}.*] declares units the tree does not ship: {:#?}",
                p.missing
            ),
        );
        expect(
            Some(p.undeclared.len()) == ceiling(ceiling_key) && p.undeclared.is_empty(),
            format!(
                "undeclared {scope}, [unit_projection].{ceiling_key}: {:#?}",
                p.undeclared
            ),
        );
    }
    let stale: Vec<_> = register
        .iter()
        .filter(|f| !SHIPPED[0].drifted.contains(f))
        .collect();
    expect(
        stale.is_empty(),
        format!("registered as drifting, yet faithful: {stale:#?}"),
    );
    for name in [
        "mios-shell.service",
        "mios-desktop.target",
        "mios-wallpaper.service",
    ] {
        expect(
            SHIPPED[1].faithful.iter().any(|f| f == name),
            format!("{name} is not faithful"),
        );
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The committed preset rosters equal what `--emit-preset` renders, and a unit
/// the layout does not place, or one with an unknown scope, is refused.
#[test]
fn preset_rosters_match_the_ssot_and_place_every_unit() {
    use mios_unit_gen::preset::render_presets;
    for (scope, text) in render_presets(&SSOT).expect("rosters render") {
        let committed = shipped(&format!("usr/lib/systemd/{scope}-preset/90-mios.preset"));
        assert_eq!(
            committed, text,
            "{scope} preset drifted from [units.*].enable"
        );
    }
    let layout = "[presets.system]\norder = []\n[presets.user]\norder = []\n[units.\"a.service\"]\nenable = true\n";
    for unit in ["", "scope = \"galaxy\"\n"] {
        assert!(
            render_presets(&format!("{layout}{unit}")).is_err(),
            "accepted {unit:?}"
        );
    }
}

/// `--emit-preset` writes what the settings say, and its check refuses anything else.
#[test]
fn the_rosters_follow_the_settings_and_check_refuses_a_changed_one() {
    let roster = "[packages.ha]\nenable = false\n[presets.system]\norder = [\"a.service\"]\n[presets.user]\norder = [\"b.service\"]\n[units.\"a.service\"]\nenable = true\n[units.\"b.service\"]\nenable = true\nscope = \"user\"\n[user_units.\"b.service\".Install]\nWantedBy = \"default.target\"\n";
    let tree = Tree::with_ssot(roster);
    let run = |mode: &str| {
        let root = tree.path().as_os_str();
        let args = [
            "--emit-preset".as_ref(),
            "--root".as_ref(),
            root,
            mode.as_ref(),
        ];
        let done = cli(args, tree.path());
        let said = String::from_utf8_lossy(&done.stderr).into_owned();
        (done.status.success(), said)
    };
    let (write, check) = (|| run("--write").0, || run("--check").0);
    assert!(write() && check());
    for (scope, unit) in [("system", "a"), ("user", "b")] {
        let preset = format!("usr/lib/systemd/{scope}-preset/90-mios.preset");
        let written = tree.read(&preset);
        assert!(
            has_line(&written, &format!("enable {unit}.service")),
            "{written}"
        );
        for broken in [written.replace("enable", "disable"), String::new()] {
            tree.write(&preset, &broken);
            assert!(!check(), "{scope}");
        }
        tree.write(&preset, &written);
        assert!(check());
    }
    tree.write(
        SSOT_PATH,
        &roster.replacen("enable = true", "enable = false", 1),
    );
    assert!(!check() && write());
    let system = tree.read("usr/lib/systemd/system-preset/90-mios.preset");
    assert!(
        has_line(&system, "disable a.service") && !system.contains("enable a"),
        "{system}"
    );

    // What the user manager could never start.
    for (from, to, why) in [
        (
            "default.target",
            "multi-user.target",
            "\"b.service\"] installs into multi-user.target",
        ),
        (
            "[user_units.\"b",
            "[user_units.\"c",
            "\"b.service\"] is enabled for users, but ships no file",
        ),
    ] {
        tree.write(SSOT_PATH, &roster.replace(from, to));
        for mode in ["--write", "--check"] {
            let (accepted, said) = run(mode);
            assert!(!accepted && said.contains(why), "{said}");
        }
    }
    tree.write(
        &format!("{USER_UNITS}/b.service"),
        "[Service]\nExecStart=/bin/true\n",
    );
    assert!(write(), "a unit the tree ships needs no declaration");
}

/// Nothing the projection ships carries a placeholder systemd leaves
/// unexpanded, and the strict-without-a-writable-path lists are exact.
#[test]
fn rendered_units_leave_no_placeholder_and_list_their_missing_write_grants() {
    for (rendered, key) in [
        (mios_unit_gen::render_units(&SSOT), "strict_no_write"),
        (
            mios_unit_gen::render_user_units(&SSOT),
            "strict_no_write_user",
        ),
    ] {
        let rendered = rendered.unwrap();
        for (name, body) in &rendered {
            assert_eq!(unexpandable_placeholders(body), [], "{name}");
        }
        let mut listed = mios_unit_gen::projection_list(&SSOT, key).unwrap();
        listed.sort();
        let measured = mios_unit_gen::strict_without_write_grant(&rendered);
        assert_eq!(measured, listed, "[unit_projection].{key}");
    }
}

/// The importer is the renderer's inverse: re-importing a faithful unit yields
/// a declaration that renders the same file.
#[test]
fn every_faithful_unit_reimports_to_itself() {
    for (p, table, dir) in [
        (&SHIPPED[0], "units", SYSTEM_UNITS),
        (&SHIPPED[1], "user_units", USER_UNITS),
    ] {
        for name in &p.faithful {
            let body = shipped(&format!("{dir}/{name}"));
            if let Err(e) = mios_unit_gen::import_unit(&DOC, table, name, &body) {
                panic!("{name}: {e}");
            }
        }
    }
}

/// `.path` and `.mount` units are byte-identical to their projection; a planted
/// edit is drift and a unit nobody declared is reported, for each type.
#[test]
fn path_and_mount_units_are_exact_and_strays_and_edits_are_reported() {
    let generated = mios_unit_gen::project_units(&SSOT).unwrap();
    for (names, edited, stray, stray_body) in [
        (
            &[
                "hermes-worker.path",
                "mios-additionalimagestores-perms.path",
                "mios-bootc-switch.path",
                "mios-libexec-perms.path",
                "mios-wsl-flatpak-export-sync.path",
            ][..],
            "mios-bootc-switch.path",
            "mios-planted-unregistered.path",
            "[Path]\nPathExists=/tmp/mios-planted\n",
        ),
        (
            &[
                "var-home.mount",
                "var-lib-containers.mount",
                "var-lib-machines.mount",
                "var-lib-nfs-rpc_pipefs.mount",
            ][..],
            "var-lib-machines.mount",
            "mios-planted-unregistered.mount",
            "[Mount]\nWhat=/tmp/mios-planted\nWhere=/mnt/mios-planted\nType=tmpfs\n",
        ),
    ] {
        let tree = Tree::with_ssot(&SSOT);
        for &name in names {
            let expected = generated
                .get(name)
                .unwrap_or_else(|| panic!("{name} is not declared"));
            let unit = format!("{SYSTEM_UNITS}/{name}");
            assert_eq!(
                &shipped(&unit),
                expected,
                "{name} is not its generated unit"
            );
            tree.write(&unit, expected);
        }
        let clean = project(tree.path()).unwrap();
        for name in names {
            assert!(
                clean.faithful.iter().any(|f| f == name),
                "{name}: {clean:?}"
            );
        }
        tree.append(&format!("{SYSTEM_UNITS}/{edited}"), "# planted drift\n");
        tree.write(&format!("{SYSTEM_UNITS}/{stray}"), stray_body);
        let dirty = project(tree.path()).unwrap();
        assert!(dirty.drifted.iter().any(|f| f == edited), "{dirty:?}");
        assert!(dirty.undeclared.iter().any(|f| f == stray), "{dirty:?}");
    }
}

/// `--write` renders the whole declaration without drift, a hand edit turns the
/// check red, and writing again restores exactly the edited file.
#[test]
fn a_hand_edited_unit_is_drift_and_writing_restores_it() {
    let tree = Tree::with_ssot(&SSOT);
    assert!(!mios_unit_gen::write_projection(tree.path(), false)
        .unwrap()
        .is_empty());
    let p = project(tree.path()).unwrap();
    let register = drift_register(&SSOT).unwrap();
    assert!(
        p.drifted.iter().all(|d| register.contains(d)),
        "{:#?}",
        p.drifted
    );
    let victim = p.faithful.first().expect("a faithful unit");
    tree.append(&format!("{SYSTEM_UNITS}/{victim}"), "# hand edit\n");
    let p = project(tree.path()).unwrap();
    assert!(
        p.drifted.contains(victim),
        "a hand edit of {victim} was not drift"
    );
    let written = mios_unit_gen::write_projection(tree.path(), false).unwrap();
    assert_eq!(written, [victim.as_str()]);
    assert!(project(tree.path()).unwrap().faithful.contains(victim));
}

/// Top-level units and `.conf` drop-ins are inventoried; other files are not.
#[test]
fn the_undeclared_inventory_holds_units_and_drop_ins_only() {
    let tree = Tree::with_ssot("[units.\"declared.service\".Service]\nExecStart = \"/bin/true\"\n");
    let unit = |name: &str, body: &str| tree.write(&format!("{SYSTEM_UNITS}/{name}"), body);
    unit("declared.service", "[Service]\nExecStart=/bin/true\n");
    let mut expected: Vec<String> = [
        "mount", "path", "service", "slice", "socket", "target", "timer",
    ]
    .map(|ext| format!("authored.{ext}"))
    .to_vec();
    // A drop-in changes what boots as much as its unit.
    expected.push("authored.service.d/10-authored.conf".into());
    expected.sort();
    for name in &expected {
        unit(name, "authored\n");
    }
    for ignored in [
        "ignored.conf",
        "nested/ignored.service",
        "authored.service.d/README",
    ] {
        unit(ignored, "not a unit\n");
    }
    let p = project(tree.path()).unwrap();
    assert_eq!((p.undeclared, p.missing), (expected, vec![]));
    assert_eq!(p.faithful, ["declared.service"]);
}

#[test]
fn the_check_names_up_to_ten_undeclared_units_and_counts_the_rest() {
    for (user, table, folder) in [(false, "units", "system"), (true, "user_units", "user")] {
        for (extra, named, rest) in [(0, 0, None), (3, 3, None), (14, 10, Some("and 4 more"))] {
            let ssot = format!(
                "[{table}.\"a.service\".Service]\nExecStart = \"/bin/true\"\n[unit_projection]\nmax_undeclared = 0\nmax_undeclared_user = 0\n"
            );
            let tree = Tree::with_ssot(&ssot);
            let unit = "[Service]\nExecStart=/bin/true\n";
            let names = (0..extra).map(|i| format!("zz-{i:02}")).chain(["a".into()]);
            for name in names {
                let path = format!("usr/lib/systemd/{folder}/{name}.service");
                tree.write(&path, unit);
            }
            let mut args = vec![
                "--check".as_ref(),
                "--root".as_ref(),
                tree.path().as_os_str(),
            ];
            args.extend(user.then_some(OsStr::new("--user")));
            let done = cli(args, tree.path());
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
fn user_units_are_projected_apart_from_system_units() {
    let doc = "[units.\"same.service\".Service]\nExecStart = \"/bin/system\"\n[user_units.\"same.service\".Service]\nExecStart = \"/bin/user\"\n[user_units.\"session.target\".Unit]\nWants = \"same.service\"\n";
    let tree = Tree::with_ssot(doc);
    let user = || mios_unit_gen::project_user(tree.path()).unwrap();
    tree.write(
        &format!("{SYSTEM_UNITS}/same.service"),
        "[Service]\nExecStart=/bin/system\n",
    );
    let rendered = mios_unit_gen::render_user_units(doc).unwrap();
    assert!(rendered["same.service"].contains("ExecStart=/bin/user"));
    assert_eq!(user().missing, ["same.service", "session.target"]);
    for (name, body) in &rendered {
        tree.write(&format!("{USER_UNITS}/{name}"), body);
    }
    assert_eq!((user().faithful.len(), user().drifted), (2, vec![]));
    tree.write(
        &format!("{USER_UNITS}/same.service"),
        "[Service]\nExecStart=/bin/wrong\n",
    );
    assert_eq!(user().drifted, ["same.service"]);
    assert_eq!(project(tree.path()).unwrap().faithful, ["same.service"]);
}

/// A directive systemd cannot expand that is the same fact as another key names that key; the
/// generator bakes the value the resolver emits for it. A bare Exec*= reference stays for systemd,
/// and an unknown name is left as written, so the UNEXPANDABLE gate reports it.
#[test]
fn a_directive_that_names_another_key_is_baked_from_it() {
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
    let rendered = mios_unit_gen::render_user_units(doc).unwrap();
    for (unit, line) in [
        (
            "tool.service",
            "ConditionFileIsExecutable=/usr/libexec/mios/tool",
        ),
        (
            "tool.service",
            "ExecStartPost=/bin/echo ${MIOS_USER_UNITS_TOOL_SERVICE_SERVICE_EXECSTART}",
        ),
        ("tool.timer", "Documentation=file:///usr/libexec/mios/tool"),
        ("tool.timer", "ConditionPathExists=${MIOS_NO_SUCH_KEY}"),
    ] {
        assert!(
            has_line(&rendered[unit], line),
            "{line} in {}",
            rendered[unit]
        );
    }
    assert_eq!(unexpandable_placeholders(&rendered["tool.timer"]).len(), 1);
}

/// The launcher runs for the configured operator's uid only; a missing or
/// invalid uid stays an unexpandable placeholder.
#[test]
fn the_launcher_condition_is_the_configured_operator_uid() {
    let mut source = DOC.clone();
    for (username, uid) in [("renamed-operator", 1000), ("alternate-operator", 1107)] {
        source["identity"]["username"] = username.into();
        source["remote"]["rdp"]["operator_uid"] = uid.into();
        let rendered =
            mios_unit_gen::render_user_units(&toml::to_string(&source).unwrap()).unwrap();
        let unit = &rendered["mios-launcher.service"];
        assert!(has_line(unit, &format!("ConditionUser={uid}")));
        for other in ["root", "user", username, "0", "820", "828"] {
            assert!(
                !has_line(unit, &format!("ConditionUser={other}")),
                "{other}"
            );
        }
        assert_eq!(unexpandable_placeholders(unit), []);
    }
    for uid in ["", "0", "-1", "4294967295", "\"1000\""] {
        let field = if uid.is_empty() {
            String::new()
        } else {
            format!("operator_uid = {uid}")
        };
        let source = format!("[remote.rdp]\n{field}\n[user_units.\"mios-launcher.service\".Unit]\nConditionUser = \"${{MIOS_REMOTE_RDP_OPERATOR_UID}}\"\n");
        let rendered = mios_unit_gen::render_user_units(&source).unwrap();
        assert!(
            !unexpandable_placeholders(&rendered["mios-launcher.service"]).is_empty(),
            "{field}"
        );
    }
}

/// One native proxy serves both configured listeners: no container, enabled by
/// the presets, bound to the service-plane capability.
#[test]
fn cockpit_is_one_native_proxy_with_both_configured_listeners() {
    assert!(DOC["containers"].get("mios-cockpit-link").is_none());
    assert!(DOC["quadlets"]["enable"].get("mios-cockpit-link").is_none());
    assert!(!ROOT
        .join("usr/share/containers/systemd/mios-cockpit-link.container")
        .exists());
    assert!(
        !shipped("usr/share/mios/configurator/mios.html").contains("name: \"mios-cockpit-link\"")
    );
    assert_eq!(
        DOC["blade"]["requires"]["mios-cockpit-link"][0].as_str(),
        Some("service-plane")
    );
    let preset = shipped("usr/lib/systemd/system-preset/90-mios.preset");
    for unit in [
        "cockpit.socket",
        "mios-cockpit-link.socket",
        "mios-cockpit-link.service",
    ] {
        assert!(has_line(&preset, &format!("enable {unit}")), "{unit}");
    }
    let mut doc = DOC.clone();
    doc["ports"]["cockpit"] = 18110.into();
    doc["ports"]["cockpit_link"] = 18120.into();
    doc["ports"]["cockpit_internal"] = 19090.into();
    doc["ports"]["categories"]["admin"]["pinned"]["cockpit_internal"] = 19090.into();
    doc["network"]["loopback"] = "127.0.0.2".into();
    for stack in [0, 1] {
        doc["ports"]["stack_id"] = stack.into();
        let units = mios_unit_gen::render_units(&toml::to_string(&doc).unwrap()).unwrap();
        let listeners: Vec<_> = units["mios-cockpit-link.socket"]
            .lines()
            .filter(|line| line.contains("ListenStream="))
            .collect();
        let expected =
            [18110, 18120].map(|port| format!("ListenStream=0.0.0.0:{}", port + stack * 10000));
        assert_eq!(listeners, expected);
        assert_eq!(
            units["cockpit.socket.d/listen.conf"],
            "# AI-hint: Cockpit listens on the address and port of [network] and [ports] instead of its own default.\n\
             [Socket]\nListenStream=\nListenStream=0.0.0.0:19090\nFreeBind=yes\nReusePort=yes\n"
        );
        let service = &units["mios-cockpit-link.service"];
        for wanted in [
            "ExecStart=/usr/lib/systemd/systemd-socket-proxyd 127.0.0.2:19090",
            "Requires=cockpit.socket mios-cockpit-link.socket",
            "DynamicUser=yes",
            "NoNewPrivileges=yes",
        ] {
            assert!(service.contains(wanted), "{wanted}");
        }
        for unwanted in ["${", "podman"] {
            assert!(!service.contains(unwanted), "{unwanted}");
        }
    }
}

#[test]
fn forgejo_floats_only_at_the_bake_and_ships_as_the_locally_built_image() {
    let forge = &DOC["services"]["forge"];
    let float = "codeberg.org/forgejo/forgejo:latest";
    let reference = "${MIOS_SERVICES_FORGE_IMAGE}";
    for (value, expected) in [
        (&DOC["versions"]["forgejo"], "latest"),
        (&forge["base_image"], float),
        (
            &forge["source_url"],
            "https://codeberg.org/forgejo/forgejo.git",
        ),
        (&forge["image"], "localhost/mios-forge:latest"),
        (
            &DOC["containers"]["mios-forge"]["Container"]["Image"],
            reference,
        ),
        (&DOC["image"]["sidecars"]["forge"], reference),
    ] {
        assert_eq!(value.as_str(), Some(expected));
    }
    assert_eq!(
        SSOT.matches(float).count(),
        1,
        "only the bake base image may name the float tag"
    );
    // The bake resolves the float once to a stable release and pins what it
    // resolved, so the shipped image never depends on a moving tag.
    let bake = shipped("usr/libexec/mios/57-mios-sys-build.sh");
    for anchor in [
        "/usr/bin/mios-bake-plan latest-git",
        "/usr/bin/mios-bake-plan latest-image",
        "[[ \"$_forge_ref\" =~ ^v?[0-9]+(\\.[0-9]+)*$ ]]",
        "Forgejo source and official image release differ",
        "[[ \"$_forge_commit\" =~ ^[0-9a-f]{40}$",
        "--build-arg \"BASE_IMAGE=${_forge_base}@${_forge_base_digest}\"",
        "--build-arg \"SOURCE_COMMIT=$_forge_commit\"",
        // The receipt records every pinned input beside the image it produced.
        "payload={\"source_ref\":ref,\"source_commit\":commit,\"base_image\":base,\"base_digest\":base_digest,\"builder_image\":builder,\"builder_digest\":builder_digest,\"patch_sha256\":patch,\"image_digest\":digest,",
        "_write_forge_receipt \"$_forge_receipt\" \"$_forge_ref\" \"$_forge_commit\" \"$_forge_base\" \"$_forge_base_digest\" \"$_forge_builder\" \"$_forge_builder_digest\" \"$_forge_patch_sha\" \"$_forge_digest\"",
    ] {
        assert!(bake.contains(anchor), "the Forgejo bake no longer pins its inputs: {anchor}");
    }
    assert!(ROOT
        .join("usr/share/mios/forge/password-stdin.patch")
        .is_file());
}

// --- Blade kernel argument and capability drop-ins --------------------------

fn blade_ssot(kind: &str) -> String {
    format!("[blade]\ntype = {kind:?}\n[blade.archetypes]\nhybrid = []\nendpoint = []\n")
}

#[test]
fn the_blade_karg_is_one_bare_array_the_resolver_reads() {
    let body = render_blade_karg(&blade_ssot("endpoint")).unwrap();
    let doc: toml::Table = body.parse().unwrap();
    assert_eq!(doc, toml::toml! { kargs = ["mios.blade=endpoint"] });
    assert!(body.contains("DO NOT EDIT") && body.contains("mios-unit-gen blade-karg"));
    for input in [
        String::new(),
        "[blade.archetypes]\nhybrid = []\n".into(),
        blade_ssot(""),
        blade_ssot("   "),
        blade_ssot("nosucharchetype"),
    ] {
        assert!(render_blade_karg(&input).is_err(), "accepted {input:?}");
    }
    let body = render_blade_karg(&SSOT).unwrap();
    assert_eq!(shipped(BLADE_KARG).replace("\r\n", "\n"), body);
    let kind = DOC["blade"]["type"].as_str().unwrap();
    assert!(body.contains(&format!("mios.blade={kind}")));
    let resolver = shipped("usr/lib/mios/blade.sh");
    assert!(resolver.contains("_cmdline_tok mios.blade") && resolver.contains("\"${key}=\"*)"));
    assert!(shipped("usr/libexec/mios/role-apply").contains("blade.sh"));
}

#[test]
fn blade_capabilities_and_hardware_roles_become_start_conditions() {
    let out = render_blade_dropins("[blade.requires]\nzed = [\" gpu-serving \", \"service-plane\", \"\"]\nalpha = \"controller\"\nempty = []\n").unwrap();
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

    // A hardware role puts both conditions on the unit itself, with the marker the SSOT names. It
    // is not a capability: nothing lands under the capability markers, and none implies a role.
    let out = render_blade_dropins(
        "[blade]\nbare_metal_marker = \"/etc/x/marker\"\n[blade.hardware_roles]\nmios-hostapd = \"radio\"\n",
    )
    .unwrap();
    let dropin = &out["usr/lib/systemd/system/mios-hostapd.service.d/50-blade-hardware-role.conf"];
    assert!(
        dropin.contains("[Unit]\nConditionPathExists=/etc/x/marker\nConditionVirtualization=no\n")
    );
    assert!(!dropin.contains("/etc/mios/blade.d/"));
    let out = render_blade_dropins("[blade.requires]\nx = \"controller\"\n").unwrap();
    assert!(!out.keys().any(|k| k.contains("hardware-role")));

    let role =
        |marker: &str, role: &str| format!("[blade]\n{marker}\n[blade.hardware_roles]\n{role}\n");
    let marker = "bare_metal_marker = \"/m\"";
    for input in [
        role("", "x = \"radio\""),
        role("bare_metal_marker = \"relative/marker\"", "x = \"radio\""),
        role("bare_metal_marker = \"/a b\"", "x = \"radio\""),
        role(marker, "x = [\"radio\", \"wan-gateway\"]"),
        role(marker, "x = []"),
        role(marker, "\"../x\" = \"radio\""),
        "[blade.requires]\nx = [42]".into(),
        "[blade.requires]\nx = false".into(),
        "[blade.requires]\nx = [\"../../outside\"]".into(),
    ] {
        assert!(render_blade_dropins(&input).is_err(), "accepted {input:?}");
    }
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
    let doc = &*DOC;
    let dropins = render_blade_dropins(&SSOT).unwrap();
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
    let listed = cli(
        ["--list".as_ref(), "--root".as_ref(), ROOT.as_os_str()],
        &ROOT,
    );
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

// --- Deployment projections: library and command line -----------------------

#[test]
fn a_deployment_check_reports_and_never_writes() {
    let tree = Tree::with_ssot(&blade_ssot("endpoint"));
    assert_eq!(tree.deploy(DeploymentKind::BladeKarg, false), Ok(1));
    assert_eq!(tree.deploy(DeploymentKind::BladeKarg, true), Ok(1));
    let wrong = "kargs = [\"mios.blade=wrong\"]\n";
    tree.write(BLADE_KARG, wrong);
    let err = tree.deploy_error(DeploymentKind::BladeKarg, true);
    assert!(err.contains(BLADE_KARG) && err.contains("drifted"), "{err}");
    assert_eq!(tree.read(BLADE_KARG), wrong);
    fs::remove_file(tree.path().join(BLADE_KARG)).unwrap();
    let err = tree.deploy_error(DeploymentKind::BladeKarg, true);
    assert!(
        err.contains(BLADE_KARG) && err.contains("cannot read"),
        "{err}"
    );

    // The output root and the SSOT it is rendered from are independent.
    let input = Tree::new(&[("choice.toml", "[blade.requires]\nx = [\"controller\"]\n")]);
    let choice = input.path().join("choice.toml");
    let output = Tree::new(&[]);
    for check in [false, true] {
        let kind = DeploymentKind::BladeDropins;
        assert_eq!(
            project_deployment(output.path(), kind, check, Some(&choice)).unwrap(),
            3
        );
    }
    assert!(!input.exists("usr/share/mios/dropins"));
    for kind in [DeploymentKind::Cockpit, DeploymentKind::IpaEnroll] {
        assert_eq!(
            project_deployment(&ROOT, kind, true, None).unwrap(),
            1,
            "the committed file"
        );
    }
}

/// Each mode writes, checks, and names the file on one line when the output is
/// corrupt or its SSOT moved on.
#[test]
fn the_cli_writes_then_checks_the_requested_root() {
    let ha = |enable: bool| format!("[packages.ha]\nenable = {enable}\n");
    let roster = "# AI-hint: fixture\n\ndisable pacemaker.service\n";
    for (mode, ssot, output, before, moved_on) in [
        ("blade-karg", blade_ssot("endpoint"), BLADE_KARG, None, None),
        ("cockpit", service_ssot().into(), COCKPIT_CONF, None, None),
        (
            "ipa-enroll",
            service_ssot().into(),
            IPA_ENROLL_ENV,
            None,
            None,
        ),
        (
            "ha-backend-preset",
            ha(true),
            HA_BACKEND_PRESET,
            Some(roster),
            Some(ha(false)),
        ),
    ] {
        // The SSOT under the root itself, or named with --toml from elsewhere.
        for named in [false, true] {
            let source = Tree::with_ssot(&ssot);
            let elsewhere = Tree::new(&[]);
            let out = if named { &elsewhere } else { &source };
            if let Some(body) = before {
                out.write(output, body);
            }
            let invoke = |check: bool| {
                let mut args = vec![mode.into(), "--root".into(), out.path().to_path_buf()];
                if named {
                    args.extend(["--toml".into(), source.path().join(SSOT_PATH)]);
                }
                if check {
                    args.push("--check".into());
                }
                cli(args, elsewhere.path())
            };
            let refused = || {
                let result = invoke(true);
                assert!(!result.status.success(), "{mode} accepted a wrong {output}");
                let err = String::from_utf8_lossy(&result.stderr).into_owned();
                assert!(err.contains(output), "{mode}: {err}");
            };
            assert!(invoke(false).status.success(), "{mode}");
            assert!(invoke(true).status.success(), "{mode}");
            if let Some(ssot) = &moved_on {
                source.write(SSOT_PATH, ssot);
                refused();
                assert!(invoke(false).status.success(), "{mode}");
                assert!(invoke(true).status.success(), "{mode}");
            } else {
                out.write(output, "corrupt\n");
                refused();
                assert_eq!(out.read(output), "corrupt\n", "{mode}");
            }
        }
    }
}

#[test]
fn the_cli_advertises_its_modes_and_rejects_incomplete_options() {
    let scratch = Tree::new(&[]);
    let advertised = cli(["--list-projections"], scratch.path());
    assert!(advertised.status.success());
    assert_eq!(
        String::from_utf8(advertised.stdout).unwrap(),
        "blade-dropins\nblade-karg\nuki-cmdline\ncockpit\nha-backend-preset\nipa-enroll\nbootc-install\nkeybindings\nrole-units\n"
    );
    for options in [&["--root"][..], &["--toml", "--check"], &["--unknown"]] {
        let result = cli([&["blade-karg"], options].concat(), scratch.path());
        assert!(!result.status.success(), "accepted {options:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains(options[0]));
        assert!(!scratch.exists(BLADE_KARG));
    }
}

#[test]
fn render_cli_emits_lf_only_from_crlf_ssot_fixture() {
    let unit = "[units.\"line-ending.service\"]\ncomment = \"\"\"# line 1\n# line 2\"\"\"\n[units.\"line-ending.service\".Service]\nExecStart = \"/usr/bin/true\"\n";
    let ssot = format!("{unit}{}", unit.replace("units.", "user_units."));
    let tree = Tree::with_ssot(&ssot.replace('\n', "\r\n"));
    let render = |unit: &str, scope: &[&str]| {
        let root = tree.path().to_str().unwrap();
        cli(
            [&["--root", root, "--render", unit], scope].concat(),
            tree.path(),
        )
    };
    for scope in [&[][..], &["--user"]] {
        let rendered = render("line-ending.service", scope);
        let said = String::from_utf8_lossy(&rendered.stderr);
        assert!(rendered.status.success(), "{said}");
        assert_eq!(
            String::from_utf8_lossy(&rendered.stdout),
            "# line 1\n# line 2\n\n[Service]\nExecStart=/usr/bin/true\n"
        );
    }
    let invalid = render("missing.service", &[]);
    assert!(!invalid.status.success() && invalid.stdout.is_empty());
    assert!(String::from_utf8_lossy(&invalid.stderr)
        .contains("[units.\"missing.service\"] is not declared in the SSOT"));
}

// --- HA backend preset ------------------------------------------------------

#[test]
fn the_ha_backend_preset_follows_the_ssot_and_never_enables_membership() {
    let roster = "# AI-hint: fixture\n\n# Role and operator policy\ndisable corosync.service\ndisable pacemaker.service\ndisable mios-ha-bootstrap.service\nenable operator-owned.service\n";
    let enabled = "[packages.ha]\nenable = true\n";
    let rendered = render_ha_backend_preset(enabled, roster).unwrap();
    assert!(rendered.starts_with("# AI-hint: fixture\n\n"));
    assert!(rendered.ends_with(&roster[roster.find("# Role").unwrap()..]));
    assert!(has_line(&rendered, "enable pcsd.service"));
    assert!(!has_line(&rendered, "enable pcsd-ruby.service"));
    assert_eq!(
        render_ha_backend_preset(enabled, &rendered).unwrap(),
        rendered
    );
    let disabled = render_ha_backend_preset("[packages.ha]\nenable = false\n", &rendered).unwrap();
    assert!(!has_line(&disabled, "enable pcsd.service"));
    for unit in ["pcsd", "corosync", "pacemaker", "mios-ha-bootstrap"] {
        assert!(
            has_line(&disabled, &format!("disable {unit}.service")),
            "{unit}"
        );
    }

    // An ambiguous roster is refused and stays as it was.
    let (begin, end) = (
        "# MIOS-GEN: HA-BACKEND-PRESET BEGIN\n",
        "# MIOS-GEN: HA-BACKEND-PRESET END\n",
    );
    for roster in [
        "disable pcsd.service\n".into(),
        begin.into(),
        format!("{end}{begin}"),
        format!("prefix {begin}{end}"),
    ] {
        let tree = Tree::new(&[(SSOT_PATH, enabled), (HA_BACKEND_PRESET, &roster)]);
        tree.deploy_error(DeploymentKind::HaBackendPreset, false);
        assert_eq!(tree.read(HA_BACKEND_PRESET), roster);
    }
    for ssot in ["[packages.ha]\nenable = 'yes'\n", "[packages]\n"] {
        assert!(
            render_ha_backend_preset(ssot, "").is_err(),
            "accepted {ssot:?}"
        );
    }
}

// --- Kernel command line ----------------------------------------------------

/// The CPU mitigations every accepted command line carries.
const MITIGATIONS: &str = "randomize_kstack_offset=on pti=on vsyscall=none spectre_v2=on spectre_bhi=on spec_store_bypass_disable=on l1tf=full,force gather_data_sampling=force tsx=off kvm.nx_huge_pages=force";

fn kargs(line: &str) -> String {
    format!(
        "kargs = {:?}\n",
        line.split_whitespace().collect::<Vec<_>>()
    )
}

/// A root whose kargs.d holds each `(file name, content)`.
fn kargs_tree(dropins: &[(&str, String)]) -> Tree {
    let tree = Tree::new(&[]);
    tree.write(SSOT_PATH, &SSOT);
    for (name, body) in dropins {
        tree.write(&format!("usr/lib/bootc/kargs.d/{name}"), body);
    }
    tree
}

/// Tokens keep file-name order, then file order, duplicates included.
#[test]
fn the_uki_cmdline_joins_every_drop_in_in_order() {
    let hardening = format!(
        "{}match-architectures = [\"x86_64\"]\n",
        kargs(&format!("slab_nomerge {MITIGATIONS}"))
    );
    for (dropins, expected) in [
        (
            vec![
                ("20-role.toml", kargs("mios.blade=endpoint quiet")),
                (
                    "01-base.toml",
                    kargs(&format!("quiet mios.blade=hybrid {MITIGATIONS}")),
                ),
                ("ignored.txt", "not toml".into()),
            ],
            format!("quiet mios.blade=hybrid {MITIGATIONS} mios.blade=endpoint quiet\n"),
        ),
        (
            vec![("01-mios-hardening.toml", hardening)],
            format!("slab_nomerge {MITIGATIONS}\n"),
        ),
        (
            // Lockdown and IOMMU modes that do not contradict each other.
            vec![
                ("01-vfio.toml", kargs(&format!("{MITIGATIONS} iommu=pt"))),
                ("30-sec.toml", kargs("lockdown=integrity")),
            ],
            format!("{MITIGATIONS} iommu=pt lockdown=integrity\n"),
        ),
    ] {
        let tree = kargs_tree(&dropins);
        assert_eq!(render_uki_cmdline(tree.path()).unwrap(), expected);
        let policy = mios_unit_gen::load_cpu_mitigations_policy(tree.path(), None).unwrap();
        for mitigation in &policy.required {
            assert!(expected.contains(mitigation), "{mitigation}");
        }
        for check in [false, true] {
            tree.deploy(DeploymentKind::UkiCmdline, check).unwrap();
        }
    }
}

/// Malformed input, a contradictory mode, a weakened or a missing mitigation:
/// rendering refuses it, the check names it, and the last good file stays.
#[test]
fn the_uki_cmdline_refuses_bad_and_contradictory_drop_ins() {
    let forbidden = "contradictory CPU mitigation argument forbidden: ";
    let base = |extra: &str| ("01-base.toml", kargs(&format!("{MITIGATIONS} {extra}")));
    let over = |line: &str| ("99-override.toml", kargs(line));
    let bad = |body: &str| ("01-bad.toml", body.to_owned());
    for (dropins, reason) in [
        (vec![bad("kargs = [")], "01-bad.toml".to_owned()),
        (vec![bad("kargs = [ unclosed")], "01-bad.toml".into()),
        (vec![bad("kargs = false")], "01-bad.toml".into()),
        (vec![bad("kargs = [42]")], "01-bad.toml".into()),
        (
            vec![base("lockdown=integrity"), over("lockdown=confidentiality")],
            "lockdown".into(),
        ),
        (
            vec![base("iommu=pt"), over("iommu=force iommu.passthrough=0")],
            "IOMMU".into(),
        ),
        (
            vec![base("iommu=pt"), over("iommu.strict=1")],
            "iommu.strict=1".into(),
        ),
        (
            vec![("02-custom-hardening.toml", kargs("pti=off"))],
            format!("{forbidden}pti=off"),
        ),
        (
            vec![base(""), over("spectre_v2=off")],
            "spectre_v2=off".into(),
        ),
        (
            vec![base(""), over("nospectre_v2")],
            format!("{forbidden}nospectre_v2"),
        ),
        (
            vec![base(""), over("spectre_v2=auto")],
            format!("{forbidden}spectre_v2=auto"),
        ),
    ] {
        let tree = kargs_tree(&dropins);
        tree.write(UKI_CMDLINE, "known-good\n");
        for err in [
            render_uki_cmdline(tree.path())
                .expect_err(&reason)
                .to_string(),
            tree.deploy_error(DeploymentKind::UkiCmdline, false),
            tree.deploy_error(DeploymentKind::UkiCmdline, true),
        ] {
            assert!(err.contains(&reason), "{reason}: {err}");
        }
        assert_eq!(tree.read(UKI_CMDLINE), "known-good\n", "{reason}");
    }

    // A tree without settings is refused by the file's name, not judged by another tree's settings.
    let bare = kargs_tree(&[base("")]);
    fs::remove_file(bare.path().join(SSOT_PATH)).unwrap();
    let err = bare.deploy_error(DeploymentKind::UkiCmdline, true);
    let file = bare.path().join(SSOT_PATH).display().to_string();
    assert!(err.contains(&format!("{file}: No such file")), "{err}");

    // The check also reads the command line already on disk.
    let missing = "missing required CPU mitigation";
    let sound = kargs(&format!("{MITIGATIONS} iommu=pt page_poison=1"));
    for (name, dropin, on_disk, reason) in [
        (
            "01-vfio.toml",
            &sound,
            format!("{MITIGATIONS} iommu=pt iommu.passthrough=0\n"),
            "IOMMU",
        ),
        (
            "01-vfio.toml",
            &sound,
            format!("{MITIGATIONS} iommu=pt iommu.strict=1\n"),
            "iommu.strict=1",
        ),
        (
            "01-mios-hardening.toml",
            &kargs("slab_nomerge randomize_kstack_offset=on"),
            "slab_nomerge randomize_kstack_offset=on\n".into(),
            missing,
        ),
        (
            "02-custom.toml",
            &kargs("slab_nomerge"),
            "slab_nomerge\n".into(),
            missing,
        ),
    ] {
        let tree = kargs_tree(&[(name, dropin.clone())]);
        tree.write(UKI_CMDLINE, &on_disk);
        let err = tree.deploy_error(DeploymentKind::UkiCmdline, true);
        assert!(err.contains(reason), "{reason}: {err}");
        assert_eq!(tree.read(UKI_CMDLINE), on_disk);
    }
}

// --- Cockpit, directory enrolment and installer settings --------------------

fn service_ssot() -> &'static str {
    "[cockpit]\nallow_unencrypted = false\nlogin_to = true\nidle_timeout = 15\n\n[identity.ipa]\nenabled = true\nrealm = 'EXAMPLE.INTERNAL'\nserver = 'ipa.example.internal'\ndomain = 'example.internal'\nenroll_principal = 'admin'\notp_file = '/etc/mios/secrets.env'\notp_key = 'MIOS_IPA_OTP'\n"
}

/// `service_ssot` with one setting replaced; the setting must exist.
fn service_ssot_with(from: &str, to: &str) -> String {
    assert!(service_ssot().contains(from), "{from}");
    service_ssot().replace(from, to)
}

#[test]
fn cockpit_and_enrolment_settings_are_projected_whole() {
    let body = render_cockpit(service_ssot()).unwrap();
    assert!(body.contains(
        "[WebService]\nAllowUnencrypted = false\nLoginTo = true\n\n[Session]\nIdleTimeout = 15\n"
    ));
    assert!(body.contains("regenerate with mios-unit-gen cockpit"));

    // The one-time password's place is projected, never a password.
    let named = format!(
        "{}\n[remote.gnome]\ncredentials_file = '/etc/mios/secrets.env'\n",
        service_ssot_with(
            "otp_file = '/etc/mios/secrets.env'",
            "otp_file = '${MIOS_REMOTE_GNOME_CREDENTIALS_FILE}'"
        )
    );
    for input in [service_ssot(), &named] {
        let body = render_ipa_enroll(input).unwrap();
        for (key, value) in [
            ("ENABLED", "true"),
            ("REALM", "EXAMPLE.INTERNAL"),
            ("SERVER", "ipa.example.internal"),
            ("DOMAIN", "example.internal"),
            ("ENROLL_PRINCIPAL", "admin"),
            ("OTP_FILE", "/etc/mios/secrets.env"),
            ("OTP_KEY", "MIOS_IPA_OTP"),
        ] {
            assert!(
                has_line(&body, &format!("MIOS_IPA_{key}=\"{value}\"")),
                "{key}: {body}"
            );
        }
        assert!(!body.contains("MIOS_IPA_PASSWORD="));
    }
    let unknown = named.replace("MIOS_REMOTE_GNOME_CREDENTIALS_FILE", "MIOS_NO_SUCH_FILE");
    assert!(render_ipa_enroll(&unknown).is_err());

    // Shell syntax in a value reaches the enrolment script as text.
    let realm = "quote\" slash\\ dollar$HOME $(printf injected) `printf injected`";
    let quoted = format!("realm = {}", toml::Value::String(realm.into()));
    let input = service_ssot_with("realm = 'EXAMPLE.INTERNAL'", &quoted);
    let tree = Tree::new(&[("enroll.env", &render_ipa_enroll(&input).unwrap())]);
    let result = Command::new("bash")
        .args([
            "-c",
            "source \"$1\"; printf '%s' \"$MIOS_IPA_REALM\"",
            "mios-test",
        ])
        .arg(tree.path().join("enroll.env"))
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
fn invalid_service_settings_never_replace_the_existing_output() {
    use DeploymentKind::{Cockpit, IpaEnroll};
    let with = service_ssot_with;
    for (kind, path, input) in [
        (Cockpit, COCKPIT_CONF, String::new()),
        (Cockpit, COCKPIT_CONF, "[cockpit".into()),
        (
            Cockpit,
            COCKPIT_CONF,
            with("allow_unencrypted = false", "allow_unencrypted = 'false'"),
        ),
        (
            Cockpit,
            COCKPIT_CONF,
            with("idle_timeout = 15", "idle_timeout = -1"),
        ),
        (
            Cockpit,
            COCKPIT_CONF,
            with("idle_timeout = 15", "idle_timeout = '15'"),
        ),
        (
            Cockpit,
            COCKPIT_CONF,
            with("idle_timeout = 15", "idle_timeout = false"),
        ),
        (Cockpit, COCKPIT_CONF, with("login_to = true\n", "")),
        (
            IpaEnroll,
            IPA_ENROLL_ENV,
            with("otp_key = 'MIOS_IPA_OTP'", "otp_key = 'bad-key'"),
        ),
        (
            IpaEnroll,
            IPA_ENROLL_ENV,
            with("enabled = true", "enabled = 1"),
        ),
        (
            IpaEnroll,
            IPA_ENROLL_ENV,
            with("realm = 'EXAMPLE.INTERNAL'", "realm = \"bad\\nrealm\""),
        ),
        (
            IpaEnroll,
            IPA_ENROLL_ENV,
            with("domain = 'example.internal'\n", ""),
        ),
    ] {
        let tree = Tree::new(&[(SSOT_PATH, &input), (path, "known-good\n")]);
        tree.deploy_error(kind, false);
        assert_eq!(tree.read(path), "known-good\n", "{input}");
        assert!(
            !matches!(kind, Cockpit) || render_cockpit(&input).is_err(),
            "{input}"
        );
    }
}

/// Lingering service accounts belong to mios-ai too, but have no workspace chats to deliver to.
/// The observer creates the relay directory first, and delivery refuses one others can read.
#[test]
fn workspace_delivery_skips_service_accounts_and_its_relay_directory_starts_private() {
    let rendered = mios_unit_gen::render_user_units(&SSOT).unwrap();
    let has = |unit: &str, line: &str| rendered[unit].lines().any(|l| l == line);
    let delivery = "mios-workspace-dispatch.service";
    assert!(has(delivery, "ConditionGroup=mios-ai"));
    assert!(has(delivery, "ConditionUser=!@system"));
    for unit in [delivery, "mios-status-agents.service"] {
        assert!(has(unit, "UMask=0077"), "{unit}");
    }
}

#[test]
fn installer_settings_reject_unknown_filesystems_and_empty_roots() {
    use mios_unit_gen::{render_bootc_install, render_repart_root};
    let repart = |fs: &str, min: u32| {
        format!(
            "[bootc_install]\nroot_fs_type = {fs:?}\nroot_min_gb = {min}\nroot_padding_gb = 2\n"
        )
    };
    let install = render_bootc_install("[bootc_install]\nroot_fs_type = \"btrfs\"\n").unwrap();
    assert!(
        install.contains("[install]\nroot-fs-type = \"btrfs\"\n"),
        "{install}"
    );
    let root = render_repart_root(&repart("xfs", 90)).unwrap();
    assert!(
        root.contains("SizeMinBytes=90G\nPaddingMinBytes=2G\nFormat=xfs\n"),
        "{root}"
    );
    assert!(render_repart_root(&repart("xfs", 0)).is_err());
    for refused in [
        "[bootc_install]\nroot_fs_type = \"zfs\"\n",
        "[image]\nref = \"x\"\n",
    ] {
        assert!(
            render_bootc_install(refused).is_err(),
            "accepted {refused:?}"
        );
    }
}

// --- Operator identity ------------------------------------------------------

/// `unit` runs as the operator account; dedicated.service never does.
fn operator_ssot(user: &str, unit: &str) -> String {
    format!("[identity]\nusername = {user:?}\n[units.\"{unit}\".Service]\nUser = '${{MIOS_IDENTITY_USERNAME}}'\nGroup = '${{MIOS_IDENTITY_USERNAME}}'\n[units.\"dedicated.service\".Service]\nUser='mios-ai'\n")
}

fn dropin_of(unit: &str) -> String {
    format!("etc/systemd/system/{unit}.d/{OPERATOR_DROPIN}")
}

#[test]
fn operator_identity_uses_protected_host_layers_and_actual_primary_group() {
    let tree = Tree::new(&[
        (SSOT_PATH, &operator_ssot("vendoruser", "fixture.service")),
        ("etc/mios/mios.toml", "[identity]\nusername='hostuser'\n"),
        (
            "etc/mios/mios.d/90-operator.toml",
            "[identity]\nusername='actualuser'\n",
        ),
    ]);
    assert_eq!(
        tree.identity(false),
        None,
        "a check cannot pass before the first write"
    );
    assert_eq!(tree.identity(true), Some((1, 0)));
    let first = tree.read(&dropin_of("fixture.service"));
    assert!(first.contains("User=actualuser\nGroup=\n"), "{first}");
    assert!(!tree.exists("etc/systemd/system/dedicated.service.d"));
    for write in [false, true] {
        assert_eq!(tree.identity(write), Some((1, 0)));
    }
    assert_eq!(tree.read(&dropin_of("fixture.service")), first);
}

#[test]
fn operator_identity_refuses_unsafe_names_files_and_parents() {
    let refused = |user: &str, unit: &str| {
        let result = mios_unit_gen::render_operator_identity(&operator_ssot(user, unit));
        assert!(result.is_err(), "accepted {user:?} for {unit:?}");
    };
    for user in [
        "root",
        "",
        "0",
        "bad\nUser=root",
        "%u",
        "../name",
        "bad:name",
    ] {
        refused(user, "fixture.service");
    }
    refused("operator", "../fixture.service");

    // A file an administrator owns is neither overwritten nor followed by other writes.
    let ssot = operator_ssot("operator", "fixture.service");
    let administrator = "# Admin owned\n[Service]\nUser=other\n";
    let tree = Tree::new(&[
        (SSOT_PATH, &ssot),
        (&dropin_of("fixture.service"), administrator),
    ]);
    assert_eq!(tree.identity(true), None);
    assert_eq!(tree.read(&dropin_of("fixture.service")), administrator);

    // Neither is a symbolic link or a directory everybody may write to.
    use std::os::unix::fs::{symlink, PermissionsExt};
    let tree = Tree::with_ssot(&ssot);
    let outside = Tree::new(&[]);
    let parent = tree.path().join("etc/systemd/system");
    fs::create_dir_all(tree.path().join("etc/systemd")).unwrap();
    symlink(outside.path(), &parent).unwrap();
    assert_eq!(tree.identity(true), None);
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    fs::remove_file(&parent).unwrap();
    fs::create_dir_all(&parent).unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(tree.identity(true), None);
}

/// A later release runs a unit as a dedicated account. The old drop-in would
/// still force the operator account, so it goes; what an administrator put at
/// the same place, and anything behind a symbolic link, stays.
#[test]
fn operator_identity_retires_only_the_drop_ins_it_owns() {
    let administrator = "# Administrator owned\n[Service]\nUser=other\n";
    let kept = "etc/systemd/system/fixture.service.d/50-administrator.conf";
    for beside in [None, Some(kept)] {
        let tree = Tree::with_ssot(&operator_ssot("operator", "fixture.service"));
        assert_eq!(tree.identity(true), Some((1, 0)));
        assert!(tree.exists(&dropin_of("fixture.service")));
        if let Some(path) = beside {
            tree.write(path, "[Service]\nEnvironment=KEEP=1\n");
        }
        tree.write(SSOT_PATH, &operator_ssot("operator", "moved.service"));
        assert_eq!(
            tree.identity(false),
            None,
            "a stale drop-in fails the check"
        );
        assert_eq!(tree.identity(true), Some((1, 1)));
        assert!(!tree.exists(&dropin_of("fixture.service")));
        assert!(tree.exists(&dropin_of("moved.service")));
        assert_eq!(
            tree.exists("etc/systemd/system/fixture.service.d"),
            beside.is_some()
        );
        assert_eq!(tree.exists(kept), beside.is_some());
        assert_eq!(tree.identity(false), Some((1, 0)));
    }

    let moved = operator_ssot("operator", "moved.service");
    let tree = Tree::new(&[
        (SSOT_PATH, &moved),
        (&dropin_of("fixture.service"), administrator),
    ]);
    assert_eq!(tree.identity(true), Some((1, 0)));
    assert_eq!(tree.read(&dropin_of("fixture.service")), administrator);

    let linked = format!("{OPERATOR_IDENTITY_HEADER}[Service]\nUser=old\n");
    let outside = Tree::new(&[(OPERATOR_DROPIN, &linked)]);
    let tree = Tree::with_ssot(&moved);
    let system = tree.path().join("etc/systemd/system");
    fs::create_dir_all(&system).unwrap();
    std::os::unix::fs::symlink(outside.path(), system.join("fixture.service.d")).unwrap();
    assert_eq!(tree.identity(true), Some((1, 0)));
    assert_eq!(outside.read(OPERATOR_DROPIN), linked);
}

/// Exactly the services that select the operator account require its projection
/// and start after it, and the projection covers exactly those.
#[test]
fn operator_units_require_the_identity_projection_and_are_ordered_after_it() {
    let units = DOC["units"].as_table().unwrap();
    let ordered: BTreeSet<&str> = units[OPERATOR_UNIT]["Unit"]["Before"]
        .as_str()
        .expect("the identity unit orders itself before the operator services")
        .split_whitespace()
        .collect();
    let user = |unit: &toml::Value| {
        unit.get("Service")
            .and_then(|s| s.get("User"))
            .and_then(toml::Value::as_str)
            .map(str::to_owned)
    };
    let selected: BTreeSet<&str> = units
        .iter()
        .filter(|(_, unit)| user(unit).as_deref() == Some("${MIOS_IDENTITY_USERNAME}"))
        .map(|(name, _)| name.as_str())
        .collect();
    assert!(!selected.is_empty());
    assert_eq!(
        ordered, selected,
        "the Before list of {OPERATOR_UNIT} (left)"
    );
    for &name in &selected {
        assert_eq!(
            units[name]["Unit"]["Requires"].as_str(),
            Some(OPERATOR_UNIT),
            "{name}"
        );
    }
    for (key, value) in [
        ("Type", "oneshot"),
        (
            "ExecStart",
            "/usr/bin/mios-unit-gen operator-identity --root / --write",
        ),
        ("ExecStartPost", "/usr/bin/systemctl daemon-reload"),
        ("ReadWritePaths", "/etc/systemd/system"),
        ("ProtectSystem", "strict"),
        ("NoNewPrivileges", "yes"),
    ] {
        assert_eq!(
            units[OPERATOR_UNIT]["Service"][key].as_str(),
            Some(value),
            "{key}"
        );
    }
    let rendered = mios_unit_gen::render_operator_identity(&SSOT).unwrap();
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
