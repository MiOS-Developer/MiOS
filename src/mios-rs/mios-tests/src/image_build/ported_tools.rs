// AI-hint: Tests of the build tools: phases, records, fake roots and syncing to /.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/image_build.rs
use crate::support::*;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

/// The part of a script from `from` up to, not including, the next `to`.
fn part(file: &str, from: &str, to: &str) -> &'static str {
    let whole = text(file);
    let start = whole
        .find(from)
        .unwrap_or_else(|| panic!("{file} has no {from}"));
    let length = whole[start..]
        .find(to)
        .unwrap_or_else(|| panic!("{file} has no {to} after {from}"));
    &whole[start..start + length]
}

fn strings(value: &toml::Value) -> Vec<&str> {
    let list = value.as_array().expect("a list");
    list.iter().map(|v| v.as_str().expect("a string")).collect()
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn bash(script: &str) -> Run {
    run("bash").args(["-c", script])
}

/// A folder with a `miosd` that runs the one built from this checkout.
fn with_miosd(dir: &Path) -> PathBuf {
    let runner = repo().join("tools/lib/native.sh");
    let script = format!("#!/bin/sh\nexec bash '{}' miosd \"$@\"\n", runner.display());
    stand_in(&dir.join("miosd-bin"), "miosd", &script);
    dir.join("miosd-bin")
}

/// A folder with a `miosd` that knows no command, so scripts take their own way.
fn without_miosd(dir: &Path) -> PathBuf {
    stand_in(&dir.join("no-miosd"), "miosd", "#!/bin/sh\nexit 2\n");
    dir.join("no-miosd")
}

fn git(dir: &Path, args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
    let who = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"];
    let done = run("git").dir(dir).args(who).args(args).ok()?;
    Ok(done.trim().into())
}

fn declared() -> Check {
    let hypervisor = setting(&["field", "hypervisor"]);
    for (key, wanted) in [
        (
            "packages",
            &[
                "qemu-desktop",
                "libvirt",
                "edk2-ovmf",
                "swtpm",
                "dnsmasq",
                "bridge-utils",
            ][..],
        ),
        ("boot_options", &["copytoram", "checksum"]),
        ("probes", &["kvm", "vfio", "libvirtd", "checksum"]),
    ] {
        let have = strings(&hypervisor[key]);
        assert!(wanted.iter().all(|w| have.contains(w)), "{key}: {have:?}");
    }
    let floor = hypervisor["min_release"].as_str().unwrap();
    assert!(regex::Regex::new(r"^\d+\.\d+$").unwrap().is_match(floor));
    has(hypervisor["iso_pattern"].as_str().unwrap(), &["{release}"])?;
    // The newest release is resolved at build time, so no release is pinned.
    for key in hypervisor.as_table().unwrap().keys() {
        assert!(!key.contains("sha") && key != "url", "pinned: {key}");
    }

    let carried = strings(setting(&["packages", "self-build", "pkgs"]));
    let list = setting(&["build", "selfhost", "package_key"]);
    assert_eq!(list.as_str(), Some("packages.self-build.pkgs"));
    let tools = setting(&["build", "selfhost", "tools"]).as_table().unwrap();
    assert!(!tools.is_empty());
    for (tool, package) in tools {
        assert!(carried.contains(&package.as_str().unwrap()), "{tool}");
    }

    let phases = setting(&["build", "phases", "list"]).as_array().unwrap();
    for (script, units) in [
        (
            "47-init-service.sh",
            &[
                "mios-role.service",
                "mios-podman-gc.timer",
                "mios-webtools-firstboot.service",
            ][..],
        ),
        (
            "53-enable-log-copy-service.sh",
            &["mios-copy-build-log.service"],
        ),
    ] {
        let row = phases.iter().find(|r| r["script"].as_str() == Some(script));
        let row = row.unwrap_or_else(|| panic!("no phase {script}"));
        assert_eq!(row["native"].as_str(), Some("enable-wants"), "{script}");
        assert_eq!(strings(&row["units"]), units, "{script}");
        assert!(!repo().join("automation").join(script).exists(), "{script}");
    }
    let budget = ["legibility", "file_budget", "domains", "automation"];
    let files = setting(&[&budget[..], &["max_files"]].concat());
    assert!(files.as_integer().unwrap() <= 164);
    let tracked = setting(&["legibility", "max_tracked_files"]);
    assert!(tracked.as_integer().unwrap() <= 4586);

    assert_eq!(
        setting(&["security", "composefs_native"]).as_bool(),
        Some(true)
    );
    let sbom = setting(&["build", "fetch_verify", "sbom"]);
    assert!(sbom.as_str().unwrap().ends_with("/fetch-refs.tsv"));
    Ok(())
}

fn units_run_miosd() -> Check {
    let log_copy = setting(&["units", "mios-copy-build-log.service", "Service"]);
    let verify = text("usr/lib/systemd/system/mios-verify-root.service");
    let seed = text("usr/lib/systemd/system/mios-git-root-init.service");
    let condition = |unit| unit_values(unit, "Unit", "ConditionPathExists");
    assert_eq!(condition(verify), ["/run/ostree-booted"]);
    assert_eq!(condition(seed), ["/usr/bin/miosd"]);
    for (start, command) in [
        (
            vec![log_copy["ExecStart"].as_str().unwrap()],
            "build-log-copy",
        ),
        (unit_values(verify, "Service", "ExecStart"), "root verify"),
        (unit_values(seed, "Service", "ExecStart"), "root git-init"),
    ] {
        assert_eq!(start, [format!("/usr/bin/miosd {command}")]);
        // A command miosd does not know fails before it prints its help.
        let help = native("miosd").args(command.split(' ')).args(["--help"]);
        has(&help.ok()?, &[&format!("miosd {command}")])?;
    }
    Ok(())
}

/// The native resolver and the shell's own answer the same for each section: packages, exit code, enabled.
fn package_lists() -> Check {
    let usage = native("miosd").args(["packages", "bogus", "x"]).done()?;
    assert_eq!(usage.code, 64, "a wrong call must not read as an answer");
    let dir = tempfile::tempdir()?;
    let calls = dir.path().join("calls");
    let script = format!(
        "#!/bin/sh\necho >> '{}'\nexec '{}/miosd' \"$@\"\n",
        calls.display(),
        with_miosd(dir.path()).display()
    );
    let bin = stand_in(dir.path(), "counted", &script);
    let answers = |toml: &str, sections: &[&str], native: &str| {
        let file = dir.path().join(format!("{}-{native}.toml", sections.len()));
        write(&file, toml);
        let ask = "source automation/lib/packages.sh >/dev/null 2>&1; for s in $SECTIONS; do \
            p=$(get_packages \"$s\" 2>/dev/null); r=$?; _is_section_enabled \"$s\"; \
            echo \"$s $r $? $(printf '%s\\n' $p | sort -u | tr '\\n' ' ')\"; done";
        let asked = bash(ask)
            .env("SECTIONS", sections.join(" "))
            .env("MIOS_TOML", &file)
            .env("MIOSD_BIN", &bin)
            .env("MIOS_PACKAGES_NATIVE", native);
        let told = asked.ok()?;
        let told: Vec<String> = told.lines().map(|l| l.trim_end().into()).collect();
        let called = fs::remove_file(&calls).is_ok();
        assert_eq!(called, native == "1", "who answered");
        assert_eq!(told.len(), sections.len(), "{told:?}");
        Ok::<_, Box<dyn std::error::Error>>(told)
    };

    let made = r#"
[packages.leaf]
pkgs = [
  "a", "b", # c
  "a",
]
[packages.root]
requires_sections = ["leaf"]
pkgs = ["r", "b"]
[packages.off]
enable = false
pkgs = ["x"]
[packages.needs-off]
requires_sections = ["off"]
pkgs = ["y"]
[packages.cyc-a]
requires_sections = ["cyc-b"]
pkgs = ["p"]
[packages.cyc-b]
requires_sections = ["cyc-a"]
pkgs = ["q"]
[packages.empty]
pkgs = []
"#;
    let sections = [
        "leaf",
        "root",
        "off",
        "needs-off",
        "cyc-a",
        "empty",
        "absent",
    ];
    let expected = [
        "leaf 0 0 a b",
        "root 0 0 a b r",
        "off 0 1 x",
        "needs-off 1 0",
        "cyc-a 1 0",
        "empty 0 0",
        "absent 0 0",
    ];
    for native in ["0", "1"] {
        assert_eq!(answers(made, &sections, native)?, expected, "{native}");
    }

    // The shipped sections as written; the shell's reader would need a minute for the whole file.
    let (mut inside, mut shipped) = (false, String::new());
    for line in text("usr/share/mios/mios.toml").lines() {
        if line.starts_with('[') {
            inside = line.starts_with("[packages.");
        }
        if inside {
            shipped += &format!("{line}\n");
        }
    }
    let sections = setting(&["packages"]).as_table().unwrap();
    let sections: Vec<&str> = sections.keys().map(String::as_str).collect();
    assert!(sections.len() > 30);
    let (shell, native) = (
        answers(&shipped, &sections, "0")?,
        answers(&shipped, &sections, "1")?,
    );
    assert_eq!(shell, native);
    assert!(shell.iter().filter(|a| a.contains(" 0 0 ")).count() > 30);
    Ok(())
}

/// What automation/lib gives each phase: log lines, secrets hidden from logs, and the version record.
fn phase_library() -> Check {
    let dir = tempfile::tempdir()?;
    let (record, plain) = (dir.path().join("v.tsv"), dir.path().join("plain.tsv"));
    let script = "source automation/lib/common.sh 2>/dev/null; log hi; \
        PATH=\"$WITH:$PATH\"; record_version tool 2 'from it'; ( record_version $'a\\tb' 1 ) 2>&1; echo \"refused $?\"; \
        PATH=\"$WITHOUT:$PATH\"; MIOS_VERSION_MANIFEST=$PLAIN record_version tool 2 'from it'";
    // Not the shipped file, which takes the shell seconds to load.
    let toml = dir.path().join("mios.toml");
    write(&toml, "[build]\n");
    let told = bash(script)
        .env("MIOS_TOML", toml)
        .env("WITH", with_miosd(dir.path()))
        .env("WITHOUT", without_miosd(dir.path()))
        .env("MIOS_VERSION_MANIFEST", &record)
        .env("PLAIN", &plain)
        .ok()?;
    let stamp = r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d";
    let first = told.lines().next().unwrap_or_default();
    let line = regex::Regex::new(&format!(r"^\[{stamp}\] ==> hi$"))?;
    assert!(line.is_match(first), "{told}");
    has(
        &told,
        &["record-version rejected row: a\tb", "\nrefused 1\n"],
    )?;
    let rows = format!("^component\tversion\tresolved_to\trecorded_at\ntool\t2\tfrom it\t{stamp}");
    let rows = regex::Regex::new(&format!("{rows}\n$"))?;
    for file in [&record, &plain] {
        let written = read(file);
        assert!(rows.is_match(&written), "{}: {written}", file.display());
    }
    // Only miosd writes the JSON copy, so its row did not come from the shell.
    has(&read(dir.path().join("v.tsv.json")), &["\"tool\""])?;
    assert!(!dir.path().join("plain.tsv.json").exists());

    let hide =
        "source automation/lib/masking.sh; register_common_masks; add_mask s3cret; mask_filter";
    for name in [
        "GHCR_TOKEN",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "MIOS_PASSWORD",
        "MIOS_PASSWORD_HASH",
        "SIGNING_SECRET",
        "COSIGN_PASSWORD",
    ] {
        let hidden = bash(hide)
            .env(name, "$6$a.b/c")
            .input("a s3cret b $6$a.b/c d");
        assert_eq!(hidden.ok()?, "a [MASKED] b [MASKED] d", "{name}");
    }
    Ok(())
}

/// The build names a failed phase, its exit code and its log; a phase that passed gets no such report.
fn failed_phase_is_explained() -> Check {
    let dir = tempfile::tempdir()?;
    let stage = part("automation/build.sh", "_run_stage() {", "_run_script() {");
    let script = format!(
        "set -euo pipefail; _miosd=$WITH/miosd; _mios_root=$ROOT; PROGRESS_DIR=$DIR; \
         PROGRESS_STATE=$DIR/state.json; SCRIPT_COUNT=0; FAIL_LOG=(); WARN_LOG=(); WARNED_JSON=()\n\
         declare -A PHASE_FATAL=([soft.sh]=false)\n{stage}\n\
         good() {{ echo fine; }}\nbad() {{ echo broken; return 7; }}\n\
         printf '%s\\n' good.sh soft.sh bad.sh | \"$_miosd\" build-progress --root \"$_mios_root\" --state \"$PROGRESS_STATE\" --event init\n\
         _run_stage \"$NAME\" \"$DOES\" && echo went-on || echo stopped\n"
    );
    for (name, does, ends, explained) in [
        ("good.sh", "good", "went-on", false),
        ("soft.sh", "bad", "went-on", false),
        ("bad.sh", "bad", "stopped", true),
    ] {
        let place = dir.path().join(name);
        fs::create_dir_all(&place)?;
        let done = bash(&script)
            .env("WITH", with_miosd(dir.path()))
            .env("ROOT", repo())
            .env("DIR", &place)
            .env("NAME", name)
            .env("DOES", does)
            .done()?;
        assert_eq!(done.code, 0, "{done:?}");
        assert!(done.out.ends_with(&format!("{ends}\n")), "{done:?}");
        let log = place.join("stage-1.log");
        assert!(["fine\n", "broken\n"].contains(&read(&log).as_str()));
        let told = done.err.replace(['\n', ' '], "");
        let why = format!("buildphase{name}failedwithexitcode7");
        assert_eq!(told.contains(&why), explained, "{done:?}");
        let log = format!("readthesteplogforthecause:{}", log.display());
        assert_eq!(told.contains(&log), explained, "{done:?}");
    }
    Ok(())
}

/// Phase 47 and 53 link the units that exist, may run again, and refuse a script beside the native phase.
fn native_phases_enable_units() -> Check {
    let dir = tempfile::tempdir()?;
    let (root, units) = (dir.path().join("root"), dir.path().join("units"));
    write(
        &root.join("usr/share/mios/mios.toml"),
        text("usr/share/mios/mios.toml"),
    );
    fs::create_dir_all(root.join("automation"))?;
    for unit in [
        "mios-role.service",
        "mios-podman-gc.timer",
        "mios-copy-build-log.service",
    ] {
        write(&units.join(unit), "");
    }
    let phase = |script: &str| {
        native("miosd")
            .args(["build-phase", "--phase", script, "--root"])
            .args([&root])
            .env("SYSTEMD_UNIT_DIR", &units)
    };
    let linked = |unit: &str| fs::read_link(units.join("multi-user.target.wants").join(unit)).ok();
    let done = phase("47-init-service.sh").done()?;
    assert_eq!(done.code, 0, "{done:?}");
    has(
        &done.err,
        &["mios-webtools-firstboot.service not found, skipping"],
    )?;
    assert_eq!(linked("mios-webtools-firstboot.service"), None);
    for unit in ["mios-role.service", "mios-podman-gc.timer"] {
        assert_eq!(linked(unit), Some(format!("../{unit}").into()));
    }
    let log_copy = "53-enable-log-copy-service.sh";
    for _ in 0..2 {
        phase(log_copy).ok()?;
        let target = linked("mios-copy-build-log.service");
        assert_eq!(target, Some("../mios-copy-build-log.service".into()));
    }
    write(&root.join("automation").join(log_copy), "exit 0\n");
    phase(log_copy).refused("competing shell implementation")?;
    Ok(())
}

/// Phase 77 hands sealing to miosd or, switched off, writes the same file itself.
fn composefs_switch() -> Check {
    for (native, args, answer, present, code, calls) in [
        ("true", &[][..], 0, true, 0, "seal-composefs\n"),
        ("true", &["--check"], 3, true, 3, "seal-composefs --check\n"),
        (
            "false",
            &["--check"],
            0,
            true,
            0,
            "seal-composefs --check\n",
        ),
        ("false", &[], 0, true, 0, ""),
    ] {
        composefs_phase(native, args, answer, present, code, calls)?;
    }
    composefs_phase("true", &[], 0, false, 1, "")
}
fn composefs_phase(
    native: &str,
    args: &[&str],
    answer: i32,
    present: bool,
    code: i32,
    calls: &str,
) -> Check {
    let dir = tempfile::tempdir()?;
    let file = |name: &str| dir.path().join(name);
    write(
        &file("mios.toml"),
        &format!("[security]\ncomposefs_mode = \"verity\"\ncomposefs_native = {native}\n"),
    );
    let log = format!(
        "#!/bin/sh\necho \"$@\" >> '{}'\nexit {answer}\n",
        file("calls").display()
    );
    if present {
        stand_in(dir.path(), "miosd", &log);
    }
    let render = format!(
        "#!/bin/sh\nMIOS_VENDOR_TOML='{}' MIOS_MIOSD_BIN='{}' exec '{}' mios-dotfiles-render \"$@\"\n",
        repo().join("usr/share/mios/mios.toml").display(),
        std::env::var("MIOS_MIOSD_BIN").unwrap_or_default(),
        repo().join("tools/lib/miosd.sh").display()
    );
    // The phase falls back on an installed or release miosd; one that is there must not answer for the missing one.
    let mut phase = text("automation/77-composefs-verity.sh").to_string();
    for fallback in [
        "/usr/bin/miosd",
        "/usr/libexec/mios/miosd",
        "/src/mios-rs/target/release/miosd",
    ] {
        assert!(phase.contains(fallback), "{fallback}");
        phase = phase.replace(fallback, "/nonexistent/miosd");
    }
    let done = run("bash")
        .args([stand_in(dir.path(), "phase", &phase)])
        .args(args)
        .env("AUTOMATION_DIR", repo().join("automation"))
        .env("MIOS_TOML", file("mios.toml"))
        .env("COMPOSEFS_CONF", file("prepare-root.conf"))
        .env("SYSTEMD_ETC_DIR", file("systemd"))
        .env("MIOS_MIOSD_BIN", file("miosd"))
        .env(
            "MIOS_DOTFILES_RENDER",
            stand_in(dir.path(), "render", &render),
        )
        .done()?;
    let what = format!("{native} {args:?} {done:?}");
    assert_eq!(done.code, code, "{what}");
    assert_eq!(read(file("calls")), calls, "{what}");
    let sealed = read(file("prepare-root.conf"));
    let by_shell = native == "false" && args.is_empty();
    let shipped = text("usr/lib/ostree/prepare-root.conf");
    assert_eq!(sealed, if by_shell { shipped } else { "" }, "{what}");
    if !present {
        has(&done.err, &["native miosd is required"])?;
    }
    Ok(())
}

/// The git bakes refuse a tag that moved after they resolved it, and record what they fetched.
fn git_sources_are_verified() -> Check {
    let quickshell = "automation/66-bake-quickshell.sh";
    let helpers = part(quickshell, "_FV_SBOM=", "BUILD_DIR=");
    let quickshell = part(
        quickshell,
        "    if fetch_verify_native; then",
        "    git submodule sync",
    );
    let glass = "automation/69-bake-lookingglass-client.sh";
    let glass_helpers = part(glass, "_FV_SBOM=", "if [[ -x \"$LG_BIN\"");
    let glass = part(
        glass,
        "    LG_SHA=\"$(git rev-parse HEAD)\"",
        "    # The version upstream",
    );
    for moved in [false, true] {
        let dir = tempfile::tempdir()?;
        let (up, copy) = (dir.path().join("up"), dir.path().join("copy"));
        fs::create_dir_all(&up)?;
        git(&up, &["init", "-q"])?;
        git(&up, &["commit", "-q", "--allow-empty", "-m", "1"])?;
        git(&up, &["tag", "-a", "v1", "-m", "1"])?;
        git(dir.path(), &["clone", "-q", "up", "copy"])?;
        git(&copy, &["checkout", "-q", "v1"])?;
        let had = git(&copy, &["rev-parse", "HEAD"])?;
        if moved {
            git(&up, &["commit", "-q", "--allow-empty", "-m", "2"])?;
            git(&up, &["tag", "-f", "-a", "v1", "-m", "2"])?;
        }
        let now = git(&up, &["rev-parse", "v1^{commit}"])?;
        let up = up.display();
        for (name, path) in [
            ("native", with_miosd(dir.path())),
            ("shell", without_miosd(dir.path())),
        ] {
            for (program, reference, script) in [
                (
                    "quickshell",
                    "v1",
                    format!("_qs_url='{up}'; PIN_REF=v1; f() {{\n{helpers}\n{quickshell}\nexit 0\n}}; f"),
                ),
                (
                    "lookingglass",
                    // miosd compares with, and records, the commit that was resolved.
                    if name == "native" { now.as_str() } else { "v1" },
                    format!(
                        "LG_REPO='{up}'; LG_REF=v1; LG_EXPECT={now}\n{glass_helpers}\n\
                         for attempt in 1; do\n{glass}\ncontinue 2; done\n[[ -s $_FV_SBOM ]]"
                    ),
                ),
            ] {
                let what = format!("{program} {name} moved={moved}");
                let sbom = dir.path().join(format!("{program}-{name}/refs.tsv"));
                let tools = "mios_err() { echo \"$@\" >&2; }; mios_warn() { mios_err \"$@\"; }; sleep() { :; }";
                let checked = bash(&format!("{tools}\n{script}"))
                    .dir(&copy)
                    .path_first(&path)
                    .env("MIOS_BUILD_FETCH_VERIFY_SBOM", &sbom);
                if moved {
                    checked
                        .refused("moved")
                        .map_err(|e| format!("{what}: {e}"))?;
                    assert_eq!(read(&sbom), "", "{what}");
                } else {
                    checked.ok().map_err(|e| format!("{what}: {e}"))?;
                    let row = format!("{program}\tgit\t{up}\t{reference}\t{had}\n");
                    assert_eq!(read(&sbom), row, "{what}");
                }
            }
        }
    }
    Ok(())
}

/// The model bake fetches one resolved revision, refuses a wrong checksum and records both; kvmfr records its RPM.
fn downloads_are_verified() -> Check {
    let dir = tempfile::tempdir()?;
    let model = "automation/73-model-prep.sh";
    let (commit, abc) = (
        "c".repeat(40),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    );
    let resolve = format!(
        "{}\nrepo=o/r file=m.gguf _rev=\n{}\necho \"$_url\"",
        part(
            model,
            "_hf_rev() {",
            "# The image redistributes the weights"
        ),
        part(model, "    [[ -n \"$_rev\" ]] ||", "    _vendored="),
    );
    let bin = dir.path().join("bin");
    for (header, revision) in [(commit.as_str(), commit.as_str()), ("none", "main")] {
        let answer = format!("#!/bin/sh\nprintf 'X-Repo-Commit: {header}\\r\\n'\n");
        stand_in(&bin, "curl", &answer);
        let url = bash(&resolve).path_first(&bin).ok()?;
        assert_eq!(
            url,
            format!("https://huggingface.co/o/r/resolve/{revision}/m.gguf\n")
        );
    }

    let check = [
        part(model, "_sha() {", "sbom_dir="),
        part(model, "        sha=", "    else\n        rm -f"),
    ]
    .concat();
    let kvmfr = part(
        "automation/68-bake-kvmfr.sh",
        "_FV_SBOM=",
        "mios_ok \"Kvmfr.ko",
    );
    let rpm = "#!/bin/sh\n[ \"$2\" = --qf ] && printf 5d5 || echo akmod-kvmfr-1-2\n";
    stand_in(&bin, "rpm", rpm);
    for (name, path) in [
        ("native", with_miosd(dir.path())),
        ("shell", without_miosd(dir.path())),
    ] {
        for (recorded, good) in [
            (format!("x=1,m={abc}"), true),
            (String::new(), true),
            (format!("m={}", "0".repeat(64)), false),
        ] {
            let place = tempfile::tempdir()?;
            let file = place.path().join("m");
            write(&file, "abc");
            let script = format!(
                "mios_err() {{ echo \"$@\" >&2; }}; dest=m repo=o/r file=m.gguf _url=https://u _rev={commit}\n\
                 SEED_DIR=. sbom_dir=.\n{check}"
            );
            let checked = bash(&script)
                .dir(place.path())
                .path_first(&path)
                .env("MIOS_BUILD_MODEL_SHA256", &recorded);
            if good {
                checked.ok()?;
                let row = format!("m\thttp\thttps://u\t{commit}\t{abc}\n");
                assert_eq!(read(place.path().join("fetch-refs.tsv")), row, "{name}");
            } else {
                checked.refused("!= recorded 0000")?;
            }
            assert_eq!(file.exists(), good, "{name} {recorded}");
        }
        let sbom = dir.path().join(format!("{name}.tsv"));
        bash(&format!("set -e\nPATH=\"$BIN:$PATH\"\n{kvmfr}"))
            .path_first(&path)
            .env("BIN", &bin)
            .env("MIOS_BUILD_FETCH_VERIFY_SBOM", &sbom)
            .ok()?;
        let row = "kvmfr\trpm\thikariknight/looking-glass-kvmfr\takmod-kvmfr-1-2\t5d5\n";
        assert_eq!(read(&sbom), row, "{name}");
    }
    Ok(())
}

/// The agent venv comes only from the hash-locked wheels, and its package list is written down.
fn agent_venv_is_locked() -> Check {
    let script = "automation/72-hermes-agent.sh";
    let install = part(
        script,
        "# LOCKED-INSTALL-BEGIN",
        "# bin/hermes alone proves nothing",
    );
    let hash = format!("--hash=sha256:{}", "0".repeat(64));
    let here = std::env::consts::ARCH;
    let other = if here == "aarch64" {
        "x86_64"
    } else {
        "aarch64"
    };
    let on = |arch: &str| format!("demo-pkg==0.0.1 ; platform_machine==\"{arch}\" {hash}\n");
    let good = format!("Demo_Pkg==1.2 \\\n    {hash}\n");
    let mut lists = Vec::new();
    for (lock, why) in [
        (Some(good.clone()), None),
        (Some(good.clone() + &on(other)), None),
        (Some(good.clone() + &on(here)), Some("differs from lock")),
        (
            Some(format!("demo-pkg==9 {hash}\n")),
            Some("differs from lock"),
        ),
        (
            Some("demo-pkg==1.2\n".into()),
            Some("no --hash=sha256 entries"),
        ),
        (
            None,
            Some("offline bakes require the hash-locked wheel set"),
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let file = |name: &str| dir.path().join(name);
        write(
            &file("site/demo_pkg-1.2.dist-info/METADATA"),
            "Metadata-Version: 2.1\nName: demo-pkg\nVersion: 1.2\n",
        );
        let bin = file("venv/bin");
        // Sees the planted package alone, as the python of a fresh venv sees its own.
        let python = format!(
            "#!/bin/sh\nPYTHONPATH='{}' exec python3 -S \"$@\"\n",
            file("site").display()
        );
        stand_in(&bin, "python3", &python);
        let pip = format!("#!/bin/sh\necho \"$@\" >> '{}'\n", file("pip").display());
        stand_in(&bin, "pip", &pip);
        if let Some(lock) = &lock {
            write(&file("lock"), lock);
        }
        write(&file("wheels/demo_pkg-1.2-py3-none-any.whl"), "");
        let around = format!(
            "set -euo pipefail\nmios_err() {{ echo \"$*\" >&2; }}; mios_warn() {{ mios_err \"$*\"; }}\n\
             get_package_list_setting() {{ :; }}; sleep() {{ :; }}\n\
             VENV_DIR='{}'; INSTALL_TARGET=(-e /src); PIP_OFFLINE_ARGS=--no-index PIP_CONSTRAINTS_ARG= _REQ_ARGS=()\n{install}",
            file("venv").display()
        );
        let build = bash(&around)
            .env("MIOS_HERMES_LOCK", file("lock"))
            .env("MIOS_VENDORED_WHEELS", file("wheels"))
            .env("MIOS_AGENT_SBOM_DIR", file("sbom"));
        let list = file("sbom/agent-venv-packages.txt");
        if let Some(why) = why {
            build.refused(why)?;
            assert!(!list.exists(), "{lock:?}");
            continue;
        }
        build.ok()?;
        let calls = read(file("pip"));
        let calls: Vec<&str> = calls.lines().collect();
        assert_eq!(calls.len(), 2, "no unlocked install follows: {calls:?}");
        for call in &calls {
            has(call, &["--no-index", "--no-deps"])?;
        }
        has(calls[0], &["--require-hashes", "--only-binary=:all:"])?;
        lists.push(read(list));
    }
    let sum = regex::Regex::new(r"^demo-pkg==1\.2\n# sha256 [0-9a-f]{64}\n$")?;
    assert!(sum.is_match(&lists[0]), "{lists:?}");
    assert_eq!(lists[0], lists[1], "the same set gives the same list");
    Ok(())
}

fn locked_wheels_are_shipped() -> Check {
    let lock = setting(&["packages", "ai", "python_lock"]);
    let pins: Vec<&str> = text(lock.as_str().unwrap())
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .collect();
    assert!(pins.len() > 20);
    let dir = tempfile::tempdir()?;
    for tar in files(r"^usr/share/mios/vendored/wheels-.*\.tar$") {
        run("tar")
            .args(["-xf", tar, "-C"])
            .args([dir.path()])
            .ok()?;
    }
    let shipped = run("find")
        .args([dir.path()])
        .args(["-name", "*.whl", "-exec", "sha256sum", "{}", "+"])
        .ok()?;
    let shipped: Vec<&str> = shipped
        .lines()
        .filter_map(|l| l.split(' ').next())
        .collect();
    let exact = regex::Regex::new(r"^([A-Za-z0-9._-]+)==[^=<>~\s]+(?:\s|$)")?;
    let hash = regex::Regex::new(r"--hash=sha256:(\S+)")?;
    let name = |pin: &str| exact.captures(pin).map(|c| c[1].to_string());
    for pin in &pins {
        let own = name(pin).ok_or_else(|| format!("not an exact pin: {pin}"))?;
        let hashes: Vec<_> = hash.captures_iter(pin).map(|c| c[1].to_string()).collect();
        assert!(!hashes.is_empty(), "{own} has no hash");
        for hash in hashes {
            assert!(shipped.contains(&&*hash), "{own}: no shipped wheel {hash}");
        }
        let twice = pins.iter().filter(|p| name(p).as_ref() == Some(&own));
        if twice.count() > 1 {
            has(pin, &["platform_machine=="])?;
        }
    }
    assert!(pins.iter().any(|p| p.starts_with("openai==2.24.0 ")));
    Ok(())
}

/// A checkout with three tracked files, and a MiOS root to sync it to.
fn sync_pair() -> Result<(tempfile::TempDir, PathBuf, PathBuf), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let (src, dest) = (dir.path().join("src"), dir.path().join("dest"));
    // The shape of MiOS's own .gitignore: all of usr/ and etc/ is wanted.
    let wanted = "/*\n!/.gitignore\n!/usr/\n!/usr/**\n!/etc/\n!/etc/**\n";
    let script = "#!/usr/bin/env bash\n# AI-hint: Tracked fixture script.\n";
    for (path, content) in [
        (".gitignore", wanted),
        ("usr/share/mios/tracked.sh", script),
        ("etc/mios/tracked.conf", "tracked=1\n"),
        ("etc/usbguard/rules.conf", "allow\n"),
    ] {
        write(&src.join(path), content);
    }
    git(&src, &["init", "-q"])?;
    git(&src, &["add", "."])?;
    git(&src, &["commit", "-q", "-m", "seed"])?;
    write(
        &dest.join("usr/lib/os-release"),
        "NAME=\"MiOS\"\nVARIANT_ID=mios\n",
    );
    Ok((dir, src, dest))
}

/// Copies the named files as rsync would, for machines without it; only the options the sync gives.
const RSYNC: &str = r#"#!/bin/bash
[[ " $* " == *" -a --no-implied-dirs --from0 --files-from=- "* ]] || exit 9
to="${@: -1}" from="${@: -2:1}"
while IFS= read -r -d '' file; do
    [[ " $* " == *" --dry-run "* ]] && { echo "$file"; continue; }
    install -D -m "$(stat -c %a "$from$file")" "$from$file" "$to$file"
    [[ " $* " != *" --chmod=F600 "* ]] || chmod 600 "$to$file"
done
"#;

fn sync(script: &Path, src: &Path, dest: &Path, mode: &str) -> Run {
    let bin = src.parent().unwrap().join("bin");
    if !installed("rsync") {
        stand_in(&bin, "rsync", RSYNC);
    }
    run("bash")
        .args([script])
        .args([mode])
        .path_first(&bin)
        .env("MIOS_FRONTIER_WORKSPACE", src)
        .env("MIOS_SYNC_ROOT_DEST", dest)
        .env("MIOS_SYNC_ROOT_PRUNE", "0")
}

fn sync_script() -> PathBuf {
    repo().join("usr/libexec/mios/mios-sync-to-root")
}

/// Only tracked files reach / and the AI metadata, not what else lies in the checkout.
fn sync_copies_tracked_files() -> Check {
    let (dir, src, dest) = sync_pair()?;
    let planted = [
        "usr/bin/host-installed",
        "usr/share/mios/host-made.py",
        "etc/mios/host-local.conf",
        "usr/lib/systemd/system/host-made.service",
    ];
    for path in planted {
        let content = "# AI-hint: Not tracked.\nExecStart=/usr/bin/true ${MIOS_PORTS_AGENT_PIPE}\n";
        write(&src.join(path), content);
    }
    let seen = git(&src, &["ls-files", "-o", "--exclude-standard"])?;
    assert_eq!(seen.lines().count(), planted.len(), "all would be wanted");
    let before = git(&src, &["ls-files", "-s"])?;

    let script = sync_script();
    sync(&script, &src, &dest, "dry-run").ok()?;
    assert!(!dest.join("usr/share/mios/tracked.sh").exists());
    sync(&script, &src, &dest, "apply").ok()?;
    for path in ["usr/share/mios/tracked.sh", "etc/mios/tracked.conf"] {
        assert_eq!(read(dest.join(path)), read(src.join(path)), "{path}");
        assert!(dest.join(path).is_file(), "{path}");
    }
    let rules = fs::metadata(dest.join("etc/usbguard/rules.conf"))?;
    assert_eq!(rules.permissions().mode() & 0o777, 0o600);
    for path in planted {
        assert!(!dest.join(path).exists(), "copied: {path}");
    }
    assert_eq!(git(&src, &["ls-files", "-s"])?, before);

    let catalog = dir.path().join("metadata.json");
    native("mios-gen")
        .args(["ai-metadata", "--root"])
        .args([&src])
        .args(["--export"])
        .args([&catalog])
        .ok()?;
    let catalog = read(catalog);
    has(&catalog, &["\"usr/share/mios/tracked.sh\""])?;
    lacks(&catalog, &planted)
}

fn sync_refusals() -> Check {
    let (dir, src, dest) = sync_pair()?;
    let refused = |script: &Path, why: &str| {
        sync(script, &src, &dest, "apply").refused(why)?;
        assert_eq!(sync(script, &src, &dest, "apply").done()?.code, 2, "{why}");
        assert!(!dest.join("usr/share/mios/tracked.sh").exists(), "{why}");
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let release = dest.join("usr/lib/os-release");
    let mios = read(&release);
    write(&release, "NAME=\"Generic\"\nVARIANT_ID=generic\n");
    refused(&sync_script(), "not a MiOS deploy")?;
    write(&release, &mios);
    let index = fs::read(src.join(".git/index"))?;
    write(&src.join(".git/index"), "not an index");
    refused(&sync_script(), "Git ls-files failed")?;
    fs::write(src.join(".git/index"), index)?;

    // The same script with a marker file of this case; a user without rights stands for the read-only /usr.
    let marker = dir.path().join("ostree-booted");
    let script = read(sync_script());
    let changed = script.replace("/run/ostree-booted", &marker.display().to_string());
    assert_ne!(script, changed);
    let changed = stand_in(dir.path(), "sync", &changed);
    let root = run("id").args(["-u"]).ok()? == "0\n";
    if root && !installed("setpriv") {
        return skip("root needs setpriv to try a read-only /usr");
    }
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755))?;
    fs::set_permissions(dest.join("usr"), fs::Permissions::from_mode(0o555))?;
    let home = dir.path().display();
    let mut drop = vec!["env", "HOME=/"];
    if root {
        drop = vec!["setpriv", "--reuid=65534", "--regid=65534"];
        drop.extend(["--clear-groups", "env", "HOME=/"]);
    }
    for (booted, why) in [
        (false, "/usr is not writable"),
        (true, "Immutable bootc/ostree root"),
    ] {
        if booted {
            write(&marker, "");
        }
        let args = [
            "bash".to_string(),
            changed.display().to_string(),
            "apply".into(),
        ];
        run(drop[0])
            .args(&drop[1..])
            .args(args)
            .dir(Path::new("/"))
            .path_first(&dir.path().join("bin"))
            .env("MIOS_FRONTIER_WORKSPACE", format!("{home}/src"))
            .env("MIOS_SYNC_ROOT_DEST", format!("{home}/dest"))
            .refused(why)?;
    }
    // Writable again, the marker alone stops nothing.
    fs::set_permissions(dest.join("usr"), fs::Permissions::from_mode(0o755))?;
    sync(&changed, &src, &dest, "apply").ok()?;
    assert!(dest.join("usr/share/mios/tracked.sh").is_file());
    Ok(())
}

/// The program and the script it replaces keep the same log and say the same.
fn build_log_is_kept() -> Check {
    let script = text("usr/libexec/mios/copy-build-log.sh");
    let (plain, chain) = ("mios-build.log", "mios-build-chain.log.gz");
    for (logs, kept, said) in [
        (
            Some(&[(plain, "A"), (chain, "B")][..]),
            Some("A"),
            "Copied LOGS/mios-build.log to DEST",
        ),
        (
            Some(&[(chain, "B")]),
            Some("B"),
            "Copied LOGS/mios-build-chain.log.gz to DEST",
        ),
        (
            Some(&[("other.txt", "x")]),
            None,
            "No build log found in LOGS",
        ),
        (None, None, "Log directory LOGS not found"),
    ] {
        for native_program in [true, false] {
            let dir = tempfile::tempdir()?;
            let from = dir.path().join("logs");
            let dest = dir.path().join("out/last-build.log");
            for (name, content) in logs.unwrap_or_default() {
                write(&from.join(name), content);
            }
            let (from, to) = (from.display().to_string(), dest.display().to_string());
            let copy = if native_program {
                native("miosd").args(["build-log-copy", "--dest", &to])
            } else {
                let paths = repo().join("usr/lib/mios/paths.sh").display().to_string();
                let here = script
                    .replace("/usr/lib/mios/paths.sh", &paths)
                    .replace("/var/log/mios/last-build.log", &to);
                bash(&here)
            };
            let out = copy.env("MIOS_LOG_DIR", &from).ok()?;
            let expected = format!(
                "[copy-build-log] Starting log preservation\n[copy-build-log] {}\n",
                said.replace("LOGS", &from).replace("DEST", &to)
            );
            assert_eq!(out, expected);
            assert_eq!(fs::read_to_string(&dest).ok().as_deref(), kept, "{said}");
        }
    }
    Ok(())
}

/// How the build driver starts, stages this host's settings, and checks its tools before the long build.
fn build_driver() -> Check {
    let driver = "usr/libexec/mios/mios-build-driver";
    run("bash").args(["-n", driver]).ok()?;
    let dir = tempfile::tempdir()?;
    let file = |name: &str| dir.path().join(name);
    stand_in(&file("bin"), "id", "#!/bin/sh\necho 1000\n");
    let start = part(driver, "if [[ \"$(id -u)\" -eq 0 ]]", "_log() {");
    let told = bash(&format!("set -euo pipefail\n{start}"))
        .path_first(&file("bin"))
        .env("XDG_STATE_HOME", file("state"))
        .ok()?;
    let when = r"^\[mios-build-driver\] starting at \d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\S+\n";
    assert!(regex::Regex::new(when)?.is_match(&told), "{told}");
    let log = fs::read_dir(file("state/mios/log"))?.next().unwrap()?;
    has(&read(log.path()), &["starting at 2"])?;

    write(&file("etc/mios/mios.toml"), "x = 1\n");
    write(&file("etc/mios/secrets.env"), "KEY=1\n");
    let stage = part(driver, "    if [ -d /etc/mios ]; then", "    unset _mat_py")
        .replace("/etc/mios/mios", "$ETC/mios")
        .replace("[ -d /etc/mios ]", "[ -d $ETC ]")
        .replace("\"/usr/libexec/mios/", "\"$ETC/none/");
    let copier = "usr/libexec/mios/materialize-build-ctx.py";
    for (code, said) in [
        (0, "completed successfully"),
        (1, "falling back to static config"),
    ] {
        let ctx = file(&format!("ctx{code}"));
        let tool = format!("#!/bin/sh\necho \"for $MIOS_BUILD_CTX\"\nexit {code}\n");
        stand_in(&ctx, copier, &tool);
        let told = bash(&format!(
            "set -euo pipefail\n_log() {{ echo \"$*\"; }}\nLOG_FILE=/dev/null\n{stage}"
        ))
        .env("ETC", file("etc/mios"))
        .env("BUILD_CTX", &ctx)
        .ok()?;
        has(&told, &[&format!("for {}\n", ctx.display()), said])?;
        assert_eq!(read(ctx.join("etc/mios/mios.toml")), "x = 1\n");
        assert!(
            !ctx.join("etc/mios/secrets.env").exists(),
            "keys stay on the host"
        );
    }

    let deps = part(
        driver,
        "if [[ -x /usr/libexec/mios/mios-build-deps ]]; then",
        "# The Containerfile's other inputs",
    );
    let deps = deps
        .replace("/usr/libexec/mios/", "$BIN/")
        .replace("/usr/share/mios/mios.toml", "$TOML");
    let runner = repo().join("tools/lib/miosd.sh");
    let checker = format!(
        "#!/bin/sh\nexec '{}' mios-build-deps \"$@\"\n",
        runner.display()
    );
    stand_in(&file("bin"), "mios-build-deps", &checker);
    for (tool, goes_on) in [("sh", true), ("mios-no-such-tool", false)] {
        let wanted = format!("[build.selfhost]\npackage_key = \"p.k.pkgs\"\n[build.selfhost.tools]\n{tool} = \"some-rpm\"\n[p.k]\npkgs = []\n");
        write(&file("tools.toml"), &wanted);
        let told = bash(&format!(
            "set -euo pipefail\n_fail() {{ echo \"$*\"; exit 1; }}\nLOG_FILE=/dev/null\n{deps}\necho on"
        ))
        .env("BIN", file("bin"))
        .env("TOML", file("tools.toml"))
        .done()?;
        assert_eq!(told.out.ends_with("on\n"), goes_on, "{told:?}");
        let named = format!("missing build dependency: {tool} (package some-rpm)");
        assert_eq!(told.out.contains(&named), !goes_on, "{told:?}");
        assert_eq!(told.out.contains("dependencies are missing"), !goes_on);
    }
    let rest = part(
        driver,
        "# The Containerfile's other inputs",
        "mios-build-driver --compose pair podman",
    );
    assert!(!rest.is_empty(), "the check comes before the build");
    Ok(())
}

/// Without a database the tool says why and writes nothing, and phase 02 goes on with the settings file.
fn materialize_needs_a_database() -> Check {
    // Bound but not listening: each connection is refused.
    let socket = "import socket,subprocess,sys; s=socket.socket(); s.bind(('127.0.0.2',0)); \
        sys.exit(subprocess.run(sys.argv[2:], env={**__import__('os').environ, sys.argv[1]: str(s.getsockname()[1])}).returncode)";
    let dir = tempfile::tempdir()?;
    let toml = dir.path().join("mios.toml");
    let ctx = dir.path().join("ctx");
    let asked = |args: &[&str]| {
        run("python3")
            .args(["-c", socket, "MIOS_PORTS_PGVECTOR"])
            .args(args)
            .env("MIOS_PGVECTOR_HOST", "127.0.0.2")
    };
    asked(&["bash", "tools/lib/miosd.sh", "materialize-build-ctx.py"])
        .env("MIOS_BUILD_CTX", &ctx)
        .env("TOML_PATH", &toml)
        .refused("Database materialization failed")?;
    assert_eq!(fs::read_dir(&ctx)?.count(), 0);
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);

    fs::remove_dir(&ctx)?;
    let phase = ["bash", "-u", "automation/02-materialize-build-ctx.sh"];
    for (wanted, tried) in [("true", true), ("false", false)] {
        write(
            &toml,
            &format!("[build]\nbuild_catalog_authoritative = {wanted}\n"),
        );
        let done = asked(&phase).env("MIOS_TOML", &toml).done()?;
        assert_eq!(done.code, 0, "{done:?}");
        let all = done.out + &done.err;
        let into = format!("materialize build-ctx into {}", dir.path().display());
        for said in [into.as_str(), "falling back to TOML"] {
            assert_eq!(all.contains(said), tried, "{all}");
        }
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    }
    Ok(())
}

/// The overlay turns CRLF into LF in scripts and leaves programs byte for byte.
fn overlay_line_endings() -> Check {
    let overlay = "tools/mios-overlay.sh";
    run("bash").args(["-n", overlay]).ok()?;
    let dir = tempfile::tempdir()?;
    let normalize = part(
        overlay,
        "find /usr/bin /usr/libexec/mios -type f",
        "\nlog \"",
    );
    let normalize = normalize.replace("/usr/bin /usr/libexec/mios", "\"$DIR\"");
    let program = b"\x7fELF\x02\x01\r\x00\r\n\x00\xff";
    fs::write(dir.path().join("program"), program)?;
    for name in ["a.sh", "b.py", "c.env"] {
        write(&dir.path().join(name), "echo hello\r\n");
    }
    bash(&normalize).env("DIR", dir.path()).ok()?;
    assert_eq!(fs::read(dir.path().join("program"))?, program);
    for name in ["a.sh", "b.py", "c.env"] {
        assert_eq!(read(dir.path().join(name)), "echo hello\n", "{name}");
    }
    Ok(())
}

/// `just preflight` builds the probe when it is missing; only a bootstrap goes on without one.
fn preflight_recipe() -> Check {
    let recipe = part("Justfile", "\npreflight:\n", "\n\n# Release-only");
    let recipe = recipe
        .replace("\npreflight:\n    @", "")
        .replace("/usr/libexec/mios/", "./none/")
        .replace("/etc/mios/", "./none/");
    let probe = "#!/bin/sh\necho \"probe $*\"\n";
    let builds = format!(
        "#!/bin/sh\necho \"cargo $*\"\nmkdir -p target/release\nprintf '%s' '{probe}' > target/release/mios-probe\nchmod +x target/release/mios-probe\n"
    );
    for (cargo, bootstrap, ready, code, said) in [
        (builds.as_str(), "0", false, 0, "probe build --root .\n"),
        (
            "#!/bin/sh\nexit 9\n",
            "0",
            true,
            0,
            "probe build --root .\n",
        ),
        (
            "#!/bin/sh\nexit 1\n",
            "1",
            false,
            0,
            "continuing in fallback mode",
        ),
        (
            "#!/bin/sh\nexit 1\n",
            "0",
            false,
            2,
            "mios-probe is not built",
        ),
    ] {
        let dir = tempfile::tempdir()?;
        write(&dir.path().join("src/mios-rs/Cargo.toml"), "");
        stand_in(&dir.path().join("bin"), "cargo", cargo);
        if ready {
            let place = dir.path().join("src/mios-rs/target/debug");
            stand_in(&place, "mios-probe", probe);
        }
        let done = run("sh")
            .args(["-c", &recipe])
            .dir(dir.path())
            .path_first(&dir.path().join("bin"))
            .env("MIOS_BOOTSTRAP", bootstrap)
            .done()?;
        assert_eq!(done.code, code, "{done:?}");
        let all = done.out + &done.err;
        has(&all, &[said])?;
        let tried = all.contains("attempting on-demand build via cargo");
        assert_eq!(tried, !ready, "{all}");
        if cargo == builds {
            has(&all, &["cargo build --release -p mios-probe"])?;
        }
    }
    Ok(())
}

pub const CASES: &[Case] = &[
    ("the settings of the build tools", declared),
    ("units start miosd commands that exist", units_run_miosd),
    (
        "package lists read the same in shell and Rust",
        package_lists,
    ),
    (
        "the library of the phases logs, hides and records",
        phase_library,
    ),
    ("a failed phase is explained", failed_phase_is_explained),
    ("native phases enable units", native_phases_enable_units),
    ("the composefs phase obeys its switch", composefs_switch),
    (
        "git sources are verified and recorded",
        git_sources_are_verified,
    ),
    (
        "downloads are verified and recorded",
        downloads_are_verified,
    ),
    (
        "the agent venv is built from the lock",
        agent_venv_is_locked,
    ),
    ("every locked wheel is shipped", locked_wheels_are_shipped),
    (
        "a sync to / copies tracked files",
        sync_copies_tracked_files,
    ),
    ("a sync to / refuses the wrong root", sync_refusals),
    ("the build log is kept", build_log_is_kept),
    ("the build driver starts, stages and checks", build_driver),
    (
        "the build context needs a database",
        materialize_needs_a_database,
    ),
    ("the overlay only touches scripts", overlay_line_endings),
    ("preflight builds its probe", preflight_recipe),
];
