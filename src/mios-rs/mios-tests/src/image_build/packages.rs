// AI-hint: Tests of the packages, fonts and images a build installs: package sections and profiles, dnf, repo signatures, bound images, the Hyprland stage, build inputs and log masking.
// AI-related: automation/build.sh, automation/lib/packages.sh, automation/65-bake-hyprland.sh, usr/libexec/mios/mios-bake-group, usr/share/mios/mios.toml, src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use std::{error::Error, fs, path::Path};

type Res<T> = Result<T, Box<dyn Error>>;

const PACKAGES: &str = "automation/lib/packages.sh";
const HYPRLAND: &str = "automation/65-bake-hyprland.sh";
const REPOS: &str = "automation/06-enable-external-repos.sh";
/// What lib/common.sh gives a stage, without its machine settings.
const COMMON: &str = r#"DNF_BIN=dnf5 DNF_SETOPT=() DNF_OPTS=()
mios_log() { echo "$*"; }; mios_ok() { echo "$*"; }
mios_warn() { echo "$*" >&2; }; mios_err() { echo "$*" >&2; }
"#;

fn bash(script: &str) -> Run {
    run("bash").args(["-euo", "pipefail", "-c", script, "automation/x.sh"])
}
/// The part of a file from one text up to the next.
fn part(path: &str, from: &str, to: &str) -> &'static str {
    let start = text(path)
        .find(from)
        .unwrap_or_else(|| panic!("{path} has no {from}"));
    let rest = &text(path)[start..];
    let end = rest
        .find(to)
        .unwrap_or_else(|| panic!("{path} has no {to}"));
    &rest[..end]
}
/// One shell function of a script.
fn function(path: &str, name: &str) -> &'static str {
    let whole = format!(r"(?ms)^{name}\(\) [{{(]\n.*?^[}})]$");
    let found = regex::Regex::new(&whole).unwrap().find(text(path));
    found
        .unwrap_or_else(|| panic!("{path} has no {name}()"))
        .as_str()
}
fn lines(path: &Path) -> Vec<String> {
    let text = fs::read_to_string(path).unwrap_or_default();
    text.lines().map(String::from).collect()
}
/// A stand-in that runs the program built from this checkout.
fn built(dir: &Path, program: &str) {
    let runner = repo().join("tools/lib/native.sh");
    let script = format!(
        "#!/bin/sh\nexec bash '{}' {program} \"$@\"\n",
        runner.display()
    );
    stand_in(dir, program, &script);
}
/// A stage folder with the real lib/packages.sh, and a dnf that only logs.
fn stage() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(&dir.path().join("lib/packages.sh"), text(PACKAGES));
    write(&dir.path().join("lib/common.sh"), COMMON);
    let bin = dir.path().join("bin");
    for dnf in ["dnf", "dnf5"] {
        let log = "#!/bin/sh\necho \"$*\" >> \"$DNF_LOG\"\nexit \"${DNF_CODE:-0}\"\n";
        stand_in(&bin, dnf, log);
    }
    stand_in(&bin, "sleep", "#!/bin/sh\n");
    dir
}
/// Runs a script in that folder; returns its end and the dnf calls.
fn staged(dir: &Path, toml: &Path, env: &[(&str, &str)], script: &str) -> Res<(Done, Vec<String>)> {
    let mut run = bash(script)
        .dir(dir)
        .path_first(&dir.join("bin"))
        .env("TMPDIR", dir)
        .env("DNF_LOG", dir.join("dnf.log"))
        .env("MIOS_PACKAGES_NATIVE", "0")
        .env("MIOS_TOML", toml);
    for (name, value) in env {
        run = run.env(name, value);
    }
    let run = with_programs(run, &dir.join("programs"));
    Ok((run.done()?, lines(&dir.join("dnf.log"))))
}

const SECTIONS: &str = r#"[packages.child]
enable = true
pkgs = ["shared", "compiler"]
[packages.parent]
enable = true
requires_sections = ["child"]
pkgs = ["shared", "runtime"]
[packages.self-build]
enable = true
retain_toolchain = true
requires_sections = ["parent"]
pkgs = ["builder"]
"#;
const CATALOG: &str = r#"[{"name":"child","pkgs":["catalog-compiler"]},{"name":"parent","pkgs":["catalog-runtime"]}]"#;

/// Runs a packages.sh command against SECTIONS with one change, and a package catalog when one is given.
fn sections(
    change: (&str, &str),
    catalog: Option<&str>,
    code: &str,
    command: &str,
) -> Res<(Done, Vec<String>)> {
    assert!(SECTIONS.contains(change.0));
    let dir = stage();
    let toml = dir.path().join("packages.toml");
    let mut settings = SECTIONS.replacen(change.0, change.1, 1);
    if let Some(catalog) = catalog {
        settings += "\nbuild_catalog_authoritative = true\n";
        if !catalog.is_empty() {
            write(&dir.path().join("package_sets.json"), catalog);
        }
    }
    write(&toml, &settings);
    let script = format!("source lib/packages.sh\n{command}");
    staged(dir.path(), &toml, &[("DNF_CODE", code)], &script)
}

fn section_closures() -> Check {
    let same = ("", "");
    let get = "get_packages parent";
    let (all, listed) = (
        "shared compiler runtime ",
        "catalog-compiler catalog-runtime ",
    );
    // The named file wins over MIOS_TOML for the whole closure.
    let named = "toml=$MIOS_TOML; MIOS_TOML=/none; get_packages_from_toml parent $toml";
    let good = [
        (None, get, all),
        (None, named, all),
        (None, "get_packages optional-absent", ""),
        (Some(CATALOG), get, listed),
    ];
    for (catalog, command, wanted) in good {
        let (done, _) = sections(same, catalog, "0", command)?;
        assert_eq!(done.code, 0, "{command}: {done:?}");
        assert_eq!(done.out.trim_end_matches('\n'), wanted, "{command}");
    }
    let off = ("enable = true", "enable = false");
    let cycle = "[packages.child]\nrequires_sections = [\"parent\"]";
    let cycle = ("[packages.child]", cycle);
    let missing = (r#"["child"]"#, r#"["missing-child"]"#);
    let bad = [
        (missing, None, "missing-child"),
        (off, None, "requires disabled [packages.child]"),
        (
            cycle,
            None,
            "cyclic section dependency:  parent child parent",
        ),
        (same, Some(""), "authoritative package catalog is missing"),
        (same, Some("{bad json"), "authoritative package_sets.json"),
    ];
    for (change, catalog, why) in bad {
        let (done, _) = sections(change, catalog, "0", get)?;
        assert!(done.code != 0 && done.out.is_empty(), "{why}: {done:?}");
        has(&done.err, &[why])?;
    }
    Ok(())
}

fn strict_install() -> Check {
    let same = ("", "");
    let (done, dnf) = sections(same, None, "42", "install_packages_strict parent")?;
    assert!(
        done.code != 0 && dnf.len() == 3,
        "three tries, then the failure: {dnf:?}"
    );
    lacks(&dnf.concat(), &["strict=0", "skip-unavailable"])?;
    let held = "install_packages_strict parent shared shared-0.56.2";
    let (done, dnf) = sections(same, None, "0", held)?;
    assert_eq!((done.code, dnf.len()), (0, 1), "{done:?}");
    let asked: Vec<&str> = dnf[0].split(' ').collect();
    assert!(
        asked.contains(&"shared-0.56.2") && !asked.contains(&"shared"),
        "{dnf:?}"
    );
    let (absent, invalid) = ("is absent from", "invalid constrained package");
    let bad = [
        (None, "undeclared undeclared-1.0.0", absent),
        (None, "shared other-0.56.2", invalid),
        (None, "shared --nogpgcheck", invalid),
        (Some(CATALOG), "shared shared-0.56.2", absent),
    ];
    for (catalog, pair, why) in bad {
        let command = format!("install_packages_strict parent {pair}");
        let (done, dnf) = sections(same, catalog, "0", &command)?;
        assert!(done.code != 0 && dnf.is_empty(), "{pair}: {done:?} {dnf:?}");
        has(&done.err, &[why])?;
    }
    Ok(())
}

fn toolchain_retention() -> Check {
    let strip = text("automation/91-strip-build-toolchain.sh");
    // Stop before anything is removed: only the choice of groups runs.
    let choice = strip
        .split_once("\nfor grp in \"${BUILD_GROUPS[@]}\"; do")
        .unwrap()
        .0;
    let keep = "retain_toolchain = true";
    let ask = |change: &str, script: &str| {
        let dir = stage();
        let toml = dir.path().join("packages.toml");
        write(&toml, &SECTIONS.replace(keep, change));
        let scan = dir.path().join("scan.json");
        let script = script.replace("/tmp/mios-sbom-scan.spdx.json", scan.to_str().unwrap());
        write(&dir.path().join("strip.sh"), &script);
        staged(dir.path(), &toml, &[], "bash strip.sh")
    };
    let (done, dnf) = ask(keep, strip)?;
    assert!(done.code == 0 && dnf.is_empty(), "{done:?} {dnf:?}");
    has(&done.out, &["Retaining build dependencies"])?;
    let (done, dnf) = ask("", strip)?;
    assert!(done.code != 0 && dnf.is_empty(), "{done:?} {dnf:?}");
    has(
        &done.err,
        &["Missing [packages.self-build].retain_toolchain"],
    )?;
    let print = format!("{choice}\nprintf 'GROUP=%s.\\n' \"${{BUILD_GROUPS[@]}}\"\n");
    let (done, _) = ask("retain_toolchain = false", &print)?;
    assert_eq!(done.code, 0, "{done:?}");
    has(&done.out, &["GROUP=build-toolchain."])?;
    lacks(&done.out, &["GROUP=self-build."])
}

fn shipped_sections() -> Check {
    let dir = stage();
    let toml = repo().join("usr/share/mios/mios.toml");
    for group in ["self-build", "devcontainer"] {
        let script = format!("source lib/packages.sh; get_packages_from_toml {group}");
        let (done, _) = staged(dir.path(), &toml, &[], &script)?;
        let all: Vec<&str> = done.out.split_whitespace().collect();
        for package in "rust cargo rustup clippy rustfmt musl-devel musl-gcc musl-libc-static just \
             python3-pytest python3-jsonschema python3-pyflakes"
            .split_whitespace()
        {
            assert!(all.contains(&package), "{group} lacks {package}");
        }
    }
    // The repos stage installs what core's services import, though core leaves out the stages that also need it.
    let repos = text("automation/05-repos.sh");
    let install = &repos[repos.find("for _build_section ").unwrap()..];
    let core = "containers build-toolchain self-build ai utils";
    let core = [("BUILD_PROFILE_SECTIONS", core)];
    let script = format!("source lib/packages.sh\n{install}");
    let (done, dnf) = staged(dir.path(), &toml, &core, &script)?;
    assert_eq!(done.code, 0, "{done:?}");
    has(
        &dnf.concat(),
        &["python3-psycopg3", "python3-cryptography", "cargo"],
    )
}

fn build_profiles() -> Check {
    let chosen = |profile| {
        native("miosd")
            .args(["build", "--sections", "--profile", profile])
            .env("MIOS_ROOT", repo())
            .ok()
    };
    // Full names its sections: all that core has, and its own additions, but no extra.
    let full = chosen("full")?;
    let full: Vec<&str> = full.lines().collect();
    let named = |path: &[&str]| -> Vec<&str> {
        let list = setting(path).as_array().unwrap().iter();
        list.filter_map(|name| name.as_str()).collect()
    };
    for section in named(&["profiles", "full", "package_sections"]) {
        assert!(full.contains(&section), "{section}");
    }
    for extra in named(&["profiles", "extras_sections"]) {
        assert!(!full.contains(&extra), "{extra}");
    }
    let core = chosen("core")?;
    let core: Vec<&str> = core.lines().collect();
    assert!(core.iter().all(|section| full.contains(section)));
    // The tools stage, which core runs, builds mios-tmux.
    assert!(core.contains(&"utils") && core.contains(&"tmux-desktop-build"));
    assert!(!core.contains(&"gaming"));
    let core = core.join(" ");
    let toml = repo().join("usr/share/mios/mios.toml");
    for (profile, command, calls) in [
        (core.as_str(), "install_packages gaming", 0),
        (&core, "install_packages_strict hyprland", 0),
        (&core, "install_packages utils", 1),
        ("*", "install_packages gaming", 1),
        ("", "install_packages gaming", 1),
    ] {
        let dir = stage();
        let script = format!("source lib/packages.sh; {command}");
        let env = [("BUILD_PROFILE_SECTIONS", profile)];
        let (done, dnf) = staged(dir.path(), &toml, &env, &script)?;
        assert_eq!(
            (done.code, dnf.len()),
            (0, calls),
            "{command} in {profile:?}"
        );
        assert_eq!(done.out.contains("outside the build profile"), calls == 0);
    }
    Ok(())
}

/// build.sh up to its finished stage list, before any stage runs.
fn build_script_profile() -> Check {
    let guard = "\n[[ ${#ALL_SCRIPTS[@]} -gt 0 ]]";
    let head = part("automation/build.sh", "#!/bin/bash", guard);
    let ask = |profile: &str| {
        let dir = tempfile::tempdir().unwrap();
        built(dir.path(), "miosd");
        let packages = "source \"${SCRIPT_DIR}/lib/packages.sh\"";
        let toml = repo().join("usr/share/mios/mios.toml");
        let head = head
            .replace(
                r#"SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)""#,
                &format!("SCRIPT_DIR='{}'", repo().join("automation").display()),
            )
            .replace("/tmp/mios-", &format!("{}/mios-", dir.path().display()))
            .replace(
                packages,
                &format!("{packages}\nexport MIOS_TOML='{}'", toml.display()),
            );
        let probe = dir.path().join("build.sh");
        let print = r#"echo "STAGES=${#ALL_SCRIPTS[@]} SECTIONS=[$BUILD_PROFILE_SECTIONS]""#;
        write(&probe, &format!("{head}\n{print}\n"));
        run("bash")
            .args([&probe])
            .env("MIOS_MIOSD_BIN", dir.path().join("miosd"))
            .env("MIOS_PROFILES_DEFAULT", profile)
            .limit(180)
            .done()
            .map_err(|e| e.to_string())
    };
    // Both at once: each loads the whole settings environment first.
    let (core, unknown) = std::thread::scope(|scope| {
        let core = scope.spawn(|| ask("core").unwrap());
        let unknown = ask("zz-planted-profile").unwrap();
        (core.join().unwrap(), unknown)
    });
    assert_eq!(core.code, 0, "{core:?}");
    let sections = native("miosd")
        .args(["build", "--sections", "--profile", "core"])
        .env("MIOS_ROOT", repo())
        .ok()?;
    let sections = sections.replace('\n', " ");
    has(&core.out, &[&format!("SECTIONS=[{sections}]")])?;
    lacks(&core.out, &["STAGES=0 "])?;
    assert_ne!(unknown.code, 0);
    // The refusal itself, not the later step that fails on the same profile.
    let said = format!("{}\n{}", unknown.out, unknown.err);
    let fatal = said.lines().find(|line| line.contains("[FATAL]"));
    has(
        fatal.ok_or_else(|| format!("no FATAL line in {unknown:?}"))?,
        &["miosd build --sections failed", "zz-planted-profile"],
    )?;
    lacks(&said, &["could not resolve selected profile"])
}

const CRITICAL: &str = "gnome-shell gdm podman bootc libvirt kernel-core firewalld cockpit \
                        NetworkManager pipewire tuned chrony openssh-server";
/// The critical package check of build.sh with one package missing from the machine.
fn critical_check(after: &str) -> String {
    let check = function("automation/build.sh", "_check_critical_packages");
    format!(
        r#"{check}
get_packages_strict() {{
    case "$1" in
        critical) echo '{CRITICAL}'; [[ -z "$BROKEN" ]] ;;
        base) printf 'podman bootc\nkernel-core\n' ;;
        *) return 1 ;;
    esac
}}
rpm() {{ echo "$*" >> "$RPM_LOG"; [[ $# == 2 && "$1" == -q && "$2" != "$MISSING" ]]; }}
{after}"#
    )
}
fn critical_packages() -> Check {
    let script = critical_check(
        r#"code=0; _check_critical_packages || code=$?
echo "ok $PKG_OK, missing $PKG_MISS, failed $VALIDATION_FAIL"; exit $code"#,
    );
    let core = "base critical";
    for (missing, profile, code, wanted) in [
        ("", "", 0, "ok 13, missing 0, failed 0"),
        ("kernel-core", "", 1, "ok 12, missing 1, failed 1"),
        ("gdm", "", 1, "ok 12, missing 1, failed 1"),
        // Core skips an absent package that none of its sections asks for, and only that.
        ("gdm", core, 0, "ok 12, missing 0, failed 0"),
        ("kernel-core", core, 1, "ok 12, missing 1, failed 1"),
    ] {
        let dir = tempfile::tempdir()?;
        let done = bash(&script)
            .env("BROKEN", "")
            .env("MISSING", missing)
            .env("RPM_LOG", dir.path().join("rpm"))
            .env("BUILD_PROFILE_SECTIONS", profile)
            .done()?;
        assert_eq!(done.code, code, "{missing} in {profile:?}: {done:?}");
        has(&done.out, &[wanted])?;
        let asked = CRITICAL.split(' ').map(|name| format!("-q {name}"));
        assert_eq!(lines(&dir.path().join("rpm")), asked.collect::<Vec<_>>());
        let marked = |mark: &str| done.out.lines().find(|line| line.contains(mark));
        let named = |line: Option<&str>| line.is_some_and(|line| line.contains(missing));
        assert_eq!(named(marked("[MISS]")), code == 1, "{}", done.out);
        let skipped = marked("(outside profile)");
        assert_eq!(named(skipped), code == 0 && !missing.is_empty());
    }
    // A catalog that fails is not used, even if it printed names.
    let dir = tempfile::tempdir()?;
    let asked = dir.path().join("rpm");
    write(&asked, "");
    let done = bash(&script)
        .env("BROKEN", "1")
        .env("MISSING", "")
        .env("RPM_LOG", &asked)
        .done()?;
    assert_eq!(done.code, 1);
    assert_eq!(fs::read_to_string(&asked)?, "", "no RPM query");
    has(&done.out, &["failed 1"])?;
    has(&done.err, &["critical package catalog is empty"])
}
/// A build whose only stage is the package check, through the real progress ledger.
fn critical_package_stage() -> Check {
    let stages = [
        "_post_package_health",
        "_finding",
        "_run_stage",
        "_stage_child",
    ]
    .map(|name| function("automation/build.sh", name))
    .join("\n");
    let script = critical_check(&format!(
        r#"{stages}
declare -A PHASE_FATAL=([package-health]=true)
SCRIPT_COUNT=0 FAIL_LOG=() WARN_LOG=() PROGRESS_STATE=$PROGRESS_DIR/state.json
ledger() {{ miosd build-progress --root "$_mios_root" --state "$PROGRESS_STATE" "$@"; }}
echo package-health | ledger --event init
_run_stage package-health _post_package_health || true
echo "stages $SCRIPT_COUNT, failed [${{FAIL_LOG[*]:-}}], warned [${{WARN_LOG[*]:-}}]"
ledger --event finish"#
    ));
    for (missing, wanted) in [
        ("", "stages 1, failed [], warned []"),
        (
            "kernel-core",
            "stages 1, failed [package-health: exit=1], warned []",
        ),
    ] {
        let dir = tempfile::tempdir()?;
        built(dir.path(), "miosd");
        let done = bash(&script)
            .path_first(dir.path())
            .env("_miosd", dir.path().join("miosd"))
            .env("_mios_root", repo())
            .env("PROGRESS_DIR", dir.path())
            .env("RPM_LOG", dir.path().join("rpm"))
            .env("BROKEN", "")
            .env("MISSING", missing)
            .done()?;
        assert_eq!(done.code == 0, missing.is_empty(), "{done:?}");
        has(&done.out, &[wanted])?;
        let told = (done.out + &done.err).contains("Critical package health: 1 missing");
        assert_eq!(told, !missing.is_empty());
    }
    Ok(())
}

fn dnf_settings() -> Check {
    let shown = bash(
        r#"source automation/lib/common.sh; source automation/lib/packages.sh
sleep() { :; }
printf 'set %s\n' "${DNF_SETOPT[@]}"
tries=0; second() { tries=$((tries + 1)); [[ $tries -ge 2 ]]; }
_dnf_retry_exec second; echo "worked at try $tries"
tries=0; never() { tries=$((tries + 1)); return 7; }
_dnf_retry_exec never || echo "gave up with $? after $tries""#,
    )
    .ok()?;
    has(
        &shown,
        &[
            "set --setopt=install_weak_deps=False\n",
            "set --setopt=cachedir=/var/cache/dnf5\n",
            "set --setopt=keepcache=1\n",
            "set --setopt=clean_requirements_on_remove=1\n",
            "worked at try 2\n",
            "gave up with 7 after 3\n",
        ],
    )?;
    has(text("Containerfile"), &["dst=/var/cache/dnf5"])?;
    // dnf reads neither this folder nor a capitalised option name.
    for stage in files(r"^automation/[0-9][^/]*\.sh$") {
        lacks(text(stage), &["/usr/lib/dnf/", "Install_weak_deps"])
            .map_err(|e| format!("{stage}: {e}"))?;
    }
    Ok(())
}

/// The repo signature gate of the build over one repo file.
fn signature_gate(repo_file: &str, force: &str) -> Res<Done> {
    let dir = tempfile::tempdir()?;
    write(&dir.path().join("a.repo"), repo_file);
    let gate = function(REPOS, "rpm_gpg_gate");
    bash(&format!("{gate}\nrpm_gpg_gate \"$REPO_DIR\""))
        .dir(&repo().join("automation"))
        .env("REPO_DIR", dir.path())
        .env("MIOS_SSOT_TOML", repo().join("usr/share/mios/mios.toml"))
        .env("MIOS_RPM_GPG_ENFORCE", force)
        .done()
}
const SIGNATURES: &[(&str, &str)] = &[
    ("[tailscale]\ngpgcheck=1\nrepo_gpgcheck=1\n", ""),
    ("[fedora-44]\ngpgcheck=1\nrepo_gpgcheck=0\n", ""),
    ("[fedora-44]\ngpgcheck=0\n", "[fedora-44] gpgcheck=0"),
    ("[evil]\ngpgcheck=0\n", "[evil] gpgcheck=0"),
    (
        "[evil2]\ngpgcheck=1\nrepo_gpgcheck=0\n",
        "[evil2] repo_gpgcheck=0",
    ),
    // An allowed prefix is not an allowed part of a name.
    (
        "[xfedora-44]\nrepo_gpgcheck=0\n",
        "[xfedora-44] repo_gpgcheck=0",
    ),
];
fn repo_signatures() -> Check {
    let policy = setting(&["security", "rpm"]);
    assert_eq!(policy["require_gpgcheck"].as_bool(), Some(true));
    assert_eq!(policy["enforce"].as_bool(), Some(true));
    assert_eq!(policy["gpgcheck_allow"].as_array().unwrap().len(), 0);
    assert!(policy["repo_gpgcheck_allow"].is_array());
    for (repo_file, why) in SIGNATURES {
        for force in ["", "1"] {
            let done = signature_gate(repo_file, force)?;
            assert_eq!(done.code == 0, why.is_empty(), "{repo_file}{done:?}");
            assert_eq!(done.out.contains("violation"), !why.is_empty());
            has(&done.out, &[why])?;
        }
    }
    has(
        text("automation/98-drift-checks.sh"),
        &["_run_check check_rpm_gpgcheck\n"],
    )
}
fn drift_check_signatures() -> Check {
    for (repo_file, why) in SIGNATURES {
        let dir = tempfile::tempdir()?;
        write(&dir.path().join("a.repo"), repo_file);
        let done = native("mios-ssot-lint")
            .args(["rpm-gpg", dir.path().to_str().unwrap()])
            .args(["--toml", "usr/share/mios/mios.toml", "--enforce"])
            .done()?;
        if done.code == 127 {
            return skip("mios-ssot-lint is not built");
        }
        assert_eq!(done.code == 0, why.is_empty(), "{repo_file}{done:?}");
        has(&done.out, &[why])?;
    }
    Ok(())
}
/// The repo files the build itself writes check package signatures.
fn written_repos() -> Check {
    let dir = tempfile::tempdir()?;
    let (out, vendored) = (dir.path().join("fedora.repo"), dir.path().join("rpms"));
    fs::create_dir(&vendored)?;
    native("miosd")
        .args(["render-repos", "--fedora-version", "44", "--output"])
        .args([&out])
        .args(["--vendored-dir"])
        .args([&vendored])
        .ok()?;
    let fedora = fs::read_to_string(&out)?;
    has(&fedora, &["baseurl=file://"])?;
    let mirror = text("automation/04-local-rpm-mirror.sh");
    let script = mirror.replace("/etc/yum.repos.d", dir.path().to_str().unwrap());
    write(&dir.path().join("lib/common.sh"), COMMON);
    write(&dir.path().join("mirror.sh"), &script);
    run("bash")
        .args([dir.path().join("mirror.sh")])
        .env("MIOS_OFFLINE_BUILD", "1")
        .env("MIOS_VERSIONS_FEDORA", "45")
        .ok()?;
    let local = fs::read_to_string(dir.path().join("mios-local-mirror.repo"))?;
    for (repo_file, repos) in [(fedora, 2), (local, 1)] {
        let checked = "\ngpgcheck=1\ngpgkey=file:///usr/share/pki/rpm-gpg/";
        assert_eq!(repo_file.matches(checked).count(), repos, "{repo_file}");
        let done = signature_gate(&repo_file, "1")?;
        assert_eq!(done.code, 0, "{done:?}");
    }
    Ok(())
}
fn signing_key() -> Check {
    let start = "_rpmkey=\"/usr/share/pki/rpm-gpg/";
    let block = part(
        "automation/05-repos.sh",
        start,
        "\nif [[ \"${MIOS_LIVE_APPLY",
    );
    let dir = tempfile::tempdir()?;
    let keys = dir.path().display().to_string();
    write(&dir.path().join("RPM-GPG-KEY-fedora-44-x86_64"), "key");
    let gpg = "#!/bin/sh\n[ -f \"$3\" ] && printf 'pub:x\\nfpr:::::::::ABCD:\\n'\n";
    stand_in(&dir.path().join("bin"), "gpg", gpg);
    bash(&block.replace("/usr/share/pki/rpm-gpg", &keys))
        .path_first(&dir.path().join("bin"))
        .env("_fver", "44")
        .env("MIOS_SBOM_DIR", dir.path())
        .ok()?;
    let record = dir.path().join("rpm-gpg-fingerprint-fedora-44.txt");
    assert_eq!(fs::read_to_string(record)?, "ABCD\n");
    Ok(())
}
fn switched_off_coprs() -> Check {
    let dir = tempfile::tempdir()?;
    for (name, content) in [
        ("_copr:off.repo", "[a]\nenabled=0\n"),
        ("_copr:on.repo", "[b]\nenabled=1\n"),
        ("_copr:mixed.repo", "[b]\nenabled=0\n[c]\nenabled=1\n"),
        ("_copr:unset.repo", "[c]\n"),
        ("vendor.repo", "[d]\nenabled=0\n"),
    ] {
        write(&dir.path().join(name), content);
    }
    let prune = function(REPOS, "prune_disabled_coprs");
    let left = bash(&format!("{COMMON}{prune}\nprune_disabled_coprs . >&2; ls"))
        .dir(dir.path())
        .ok()?;
    assert_eq!(
        left,
        "_copr:mixed.repo\n_copr:on.repo\n_copr:unset.repo\nvendor.repo\n"
    );
    Ok(())
}

const SBOM: &str = "image\tdigest\tgroup\tsize_gb
docker.io/library/alpine:3.20\tlocal\tsys\t1.5
docker.io/library/alpine:3.20\tunknown\tsys\t1.5
docker.io/library/ubuntu:24.04\tlocal\tsys\t2.5
";
const DIGEST: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000001";
/// Bakes one group of images with a stand-in podman; returns its end, the pulls and the image list.
fn bake(images: &str, mode: &str, wanted: &str) -> Res<(Done, Vec<String>, String)> {
    let dir = tempfile::tempdir()?;
    let at = |name: &str| dir.path().join(name);
    let podman = r#"#!/bin/bash
case "$*" in
    *"image inspect"*) case "$MODE" in
        failed) exit 1 ;; missing) ;; malformed) echo sha256:not-a-digest ;; *) echo "$DIGEST" ;;
    esac ;;
    *pull*) echo "${!#}" >> "$PULLS" ;;
esac
"#;
    stand_in(&at("bin"), "podman", podman);
    write(&at("plan/01-sys.list"), images);
    write(&at("sbom/bound-images.tsv"), SBOM);
    let done = run("bash")
        .args(["usr/libexec/mios/mios-bake-group", "sys"])
        .path_first(&at("bin"))
        .env("MODE", mode)
        .env("DIGEST", DIGEST)
        .env("PULLS", at("pulls"))
        .env("MIOS_BAKE_BOUND_IMAGES", wanted)
        .env("MIOS_PLAN_DIR", at("plan"))
        .env("STORE", at("store"))
        .env("SCRATCH", at("scratch"))
        .env("SBOM_DIR", at("sbom"))
        .done()?;
    let sbom = fs::read_to_string(at("sbom/bound-images.tsv"))?;
    Ok((done, lines(&at("pulls")), sbom))
}
fn bound_images() -> Check {
    let two = "docker.io/library/alpine:3.20\ndocker.io/library/ubuntu:24.04\n";
    let (done, pulls, _) = bake(two, "", "0")?;
    assert!(done.code == 0 && pulls.is_empty(), "{done:?}");
    has(&done.out, &["SKIP bound-images bake"])?;
    let (done, pulls, sbom) = bake(two, "", "1")?;
    assert_eq!(done.code, 0, "{done:?}");
    assert_eq!(pulls, two.lines().collect::<Vec<_>>());
    let wanted = format!(
        "image\tdigest\tgroup\tsize_gb\ndocker.io/library/alpine:3.20\t{DIGEST}\tsys\t1.5\n\
         docker.io/library/ubuntu:24.04\t{DIGEST}\tsys\t2.5\n"
    );
    assert_eq!(sbom, wanted, "one row per image, sizes kept");
    let local = "localhost/mios-testonly:latest\ndocker.io/library/alpine:3.20\n";
    let (done, pulls, _) = bake(local, "", "1")?;
    assert!(done.code != 0 && pulls.is_empty(), "{done:?}");
    has(
        &done.out,
        &["locally-built image localhost/mios-testonly:latest"],
    )?;
    for mode in ["missing", "malformed", "failed"] {
        let (done, _, sbom) = bake(two, mode, "1")?;
        assert_ne!(done.code, 0, "{mode}");
        has(&done.out, &["has no valid SHA-256 digest"])?;
        assert_eq!(sbom, SBOM, "{mode}");
    }
    // An image left for the first boot is not baked as well.
    let plan = "usr/lib/mios/bake/plan.d";
    let first = text(&format!("{plan}/firstboot.list"));
    for list in files(&format!("^{plan}/[0-9].*\\.list$")) {
        for image in first.lines().filter(|image| !image.trim().is_empty()) {
            lacks(text(list), &[image]).map_err(|e| format!("{list}: {e}"))?;
        }
    }
    Ok(())
}

/// The registry check after a build, over Quadlets of these images; returns its end, the recorded versions and the images asked for.
fn registry_digests(
    images: &[&str],
    mode: &str,
    resolver: &str,
) -> Res<(Done, String, Vec<String>)> {
    let dir = tempfile::tempdir()?;
    let (at, bin) = (dir.path().display().to_string(), dir.path().join("bin"));
    for (n, image) in images.iter().enumerate() {
        let quadlet = dir.path().join(format!("vendor/{n}.container"));
        write(&quadlet, &format!("[Container]\nImage={image}\n"));
    }
    if mode != "no tool" {
        let skopeo = r#"#!/bin/bash
echo "${*: -1}" >> "$ASKED"
limit() { echo 'reading manifest: toomanyrequests: rate limit' >&2; exit 1; }
case "$MODE $*" in
    ratelimit\ *mirror.example/library/*|notfound\ *mirror.example*) echo "${DIGEST%1}2" ;;
    ratelimit*) limit ;;
    notfound*) echo 'reading manifest: manifest unknown' >&2; exit 1 ;;
    failed*|*:latest) exit 1 ;; missing*) ;; malformed*) echo sha256:not-a-digest ;;
    *) echo "$DIGEST" ;;
esac
"#;
        stand_in(&bin, "skopeo", skopeo);
    }
    let resolver_program = r#"#!/bin/bash
case "$RESOLVER" in failed) exit 1 ;; empty) ;; *) echo "${RESOLVER:-$2}" ;; esac
"#;
    stand_in(&bin, "resolver", resolver_program);
    let mirrors = "#!/bin/sh\n[ \"$1\" != --lines ] || exec echo docker.io\necho mirror.example\n";
    stand_in(&bin, "toml-get", mirrors);
    let check = function("automation/build.sh", "_post_image_digests")
        .replace("/usr/share/containers/systemd/", &format!("{at}/vendor/"))
        .replace("/etc/containers/systemd/", &format!("{at}/host/"))
        .replace(
            "/usr/libexec/mios/mios-bake-plan",
            &format!("{at}/bin/resolver"),
        )
        .replace("/usr/bin/mios-toml-get", "$MIOS_TOML_GET");
    let script = format!(
        r#"record_version() {{ printf '%s|%s|%s\n' "$@" >> {at}/versions; }}
_finding() {{ echo "$*" >&2; }}
[[ "$MODE" != 'no tool' ]] || PATH={at}/bin
{check}
_post_image_digests"#
    );
    let done = bash(&script)
        .path_first(&bin)
        .env("MODE", mode)
        .env("RESOLVER", resolver)
        .env("DIGEST", DIGEST)
        .env("ASKED", dir.path().join("asked"))
        .env("MIOS_TOML_GET", bin.join("toml-get"))
        .env("MIOS_TOML", dir.path().join("mios.toml"))
        .done()?;
    let versions = fs::read_to_string(dir.path().join("versions")).unwrap_or_default();
    Ok((done, versions, lines(&dir.path().join("asked"))))
}
fn registry_images() -> Check {
    let alpine = "docker.io/library/alpine:3.20";
    let floating = "code.forgejo.org/forgejo/runner:latest";
    let local = "localhost/mios-fixture:latest";
    let concrete = "code.forgejo.org/forgejo/runner:13";
    let mirror = "rate-limited; digest read via mirror.example";
    let skipped = "[SKIP] Registry digest for locally-built image localhost/";
    let second = DIGEST.replace("01", "02") + " via mirror.example";
    for (images, mode, resolver, version, told) in [
        (&[alpine][..], "", "", [alpine, DIGEST], ""),
        (&[alpine], "ratelimit", "", [alpine, &second], mirror),
        (&[alpine, local], "", "", [alpine, DIGEST], skipped),
        (&[floating], "", concrete, [concrete, DIGEST], ""),
    ] {
        let (done, recorded, asked) = registry_digests(images, mode, resolver)?;
        assert_eq!(done.code, 0, "{images:?} {mode}: {done:?}");
        assert_eq!(recorded, format!("quadlet:0|{}\n", version.join("|")));
        has(&done.out, &[told])?;
        let mut wanted = vec![format!("docker://{}", version[0])];
        if mode == "ratelimit" {
            wanted.push("docker://mirror.example/library/alpine:3.20".into());
        }
        assert_eq!(asked, wanted, "the resolved release is asked for");
    }
    let unverified = "has no verified SHA-256 digest";
    let unresolved = "could not resolve its floating release";
    for (images, mode, resolver, why) in [
        (&[alpine][..], "missing", "", unverified),
        (&[alpine], "malformed", "", unverified),
        (&[alpine], "failed", "", unverified),
        // Only a rate limit may be answered by the mirror, and only by one that has the image.
        (&[alpine], "notfound", "", unverified),
        (&["docker.io/other:1"], "ratelimit", "", unverified),
        (&[floating], "", "failed", unresolved),
        (&[floating], "", "empty", unresolved),
        (&[local], "", "", "No registry image digest subjects"),
        (&[alpine], "no tool", "", "inspector skopeo unavailable"),
    ] {
        let (done, recorded, asked) = registry_digests(images, mode, resolver)?;
        assert!(
            done.code != 0 && recorded.is_empty(),
            "{mode} {resolver}: {done:?}"
        );
        has(&done.err, &[why])?;
        let mirrored = asked.iter().any(|image| image.contains("mirror"));
        assert_eq!(mirrored, mode == "ratelimit", "{asked:?}");
        assert!(why == unverified || asked.is_empty(), "{asked:?}");
    }
    Ok(())
}
/// The first boot fetches the images the build left out.
fn first_boot_images() -> Check {
    let start = "FBLIST=\"/usr/lib/mios/bake/plan.d/firstboot.list\"";
    let block = part(
        "usr/libexec/mios/mios-ai-firstboot",
        start,
        "\n# Restart only",
    );
    let dir = tempfile::tempdir()?;
    let at = dir.path();
    let podman = r#"#!/bin/bash
case "$*" in
    *"image exists"*) [[ "$*" == *present* ]] ;;
    *pull*) echo "${!#}" >> "$PULL_LOG"; [[ "$*" != *broken* ]] ;;
esac
"#;
    stand_in(at, "podman", podman);
    stand_in(at, "sleep", "#!/bin/sh\n");
    let list = "docker.io/good:1 # note\n\nlocalhost/built:1\ndocker.io/present:1\ndocker.io/broken:1\ndocker.io/last:1\n";
    write(&at.join("list"), list);
    let block = block.replace(
        "/usr/lib/mios/bake/plan.d/firstboot.list",
        at.join("list").to_str().unwrap(),
    );
    let script = format!("log() {{ echo \"$*\"; }}\n{block}");
    let boot = |pulls: &str| {
        bash(&script)
            .path_first(at)
            .env("PULLS", pulls)
            .env("PULL_LOG", at.join("pulls"))
            .env("STORE", at.join("store"))
            .ok()
    };
    boot("false")?;
    assert!(lines(&at.join("pulls")).is_empty());
    let told = boot("true")?;
    let tries = ["good", "broken", "broken", "broken", "last"].map(|n| format!("docker.io/{n}:1"));
    assert_eq!(lines(&at.join("pulls")), tries);
    has(
        &told,
        &[
            "Pre-staged firstboot-tier image docker.io/last:1 successfully",
            "WARN: could not pre-stage firstboot-tier image docker.io/broken:1",
        ],
    )
}

/// The Hyprland stage from package install to the last plugin, with stand-ins for the builder, dnf and rpm.
/// Returns its end, the plugin builds, the RPM steps and what the build cache got.
fn hyprland_stage(fault: &str, live: &str) -> Res<(Done, [Vec<String>; 3])> {
    let dir = stage();
    let at = |name: &str| dir.path().join(name);
    let gen = r#"#!/bin/bash
set -euo pipefail
verb="$1"; shift
srpm="" out="" name="" root="" all=" $* "
if [[ "$verb" == rpm-artifacts ]]; then
    step=""
    for word in "$@"; do
        case "$word" in
            sign|retain) step+="$word" ;;
            *.rpm) [[ -f "$word" ]] || exit 44; step+=" ${word##*/}" ;;
        esac
    done
    echo "$step" >> "$AT/rpms"
    exit
fi
[[ "$all" != *" --package-spec "* ]] || { echo hyprland-0.56.2; exit; }
while (( $# )); do
    case "$1" in --srpm) srpm="$2" ;; --out) out="$2" ;; --name) name="$2" ;; --root) root="$2" ;; esac
    shift
done
if [[ "$verb" == build-hyprland ]]; then
    mkdir -p "$out/source"
    echo binary > "$out/hyprland-0.56.2-2.mios2.fc44.x86_64.rpm"
    [[ "$FAULT" == "no source" ]] || echo SDK > "$out/source/hyprland-0.56.2-2.fc44.src.rpm"
else
    echo "$verb $root $name $(cat "$srpm")" >> "$AT/plugins"
    [[ "$FAULT" != "$name" || -z "$name" ]]
fi
"#;
    stand_in(&at("bin"), "mios-gen", gen);
    let cache = r#"#!/bin/bash
case "$1 $2" in
    "cache key") echo a-key ;;
    "cache save") (cd "$5" && find . -type f | LC_ALL=C sort) >> "$AT/cached" ;;
    *) exit 1 ;;
esac
"#;
    stand_in(&at("bin"), "mios-bake-plan", cache);
    let rpm = "#!/bin/sh\n[ \"$*\" = '-q hyprland' ] && echo hyprland-0.56.2-1 || echo hyprland\n";
    stand_in(&at("bin"), "rpm", rpm);
    stand_in(&at("bin"), "mios-toml-get", "#!/bin/sh\necho false\n");
    for quiet in
        "systemctl ux/wm_config_gen.py desktop/gpu_terminal.py win/wt_profile_inject.py".split(' ')
    {
        stand_in(&at("bin"), quiet, "#!/bin/sh\n");
    }
    let bin = format!("{}/", at("bin").display());
    let phase = part(
        HYPRLAND,
        "#!/bin/bash",
        "\n# Rebuild xdg-desktop-portal-hyprland",
    );
    let phase = phase.replace("/usr/libexec/mios/", &bin);
    write(&at("hyprland.sh"), &phase);
    let env = [
        ("AT", dir.path().to_str().unwrap()),
        ("FAULT", fault),
        ("MIOS_LIVE_APPLY", live),
    ];
    let toml = repo().join("usr/share/mios/mios.toml");
    let (done, _) = staged(dir.path(), &toml, &env, "bash hyprland.sh")?;
    let logs = ["plugins", "rpms", "cached"].map(|log| lines(&at(log)));
    Ok((done, logs))
}
fn hyprland_plugins() -> Check {
    let (binary, source) = (
        "hyprland-0.56.2-2.mios2.fc44.x86_64.rpm",
        "hyprland-0.56.2-2.fc44.src.rpm",
    );
    let (done, [plugins, rpms, cached]) = hyprland_stage("", "0")?;
    assert_eq!(done.code, 0, "{done:?}");
    let build = |plugin: &str| format!("build-hyprland-plugin / {plugin} SDK");
    for plugin in "hyprbars windowshade mios-wobbly hypr3d mios-pacing mios-appmenu".split(' ') {
        assert!(plugins.contains(&build(plugin)), "{plugin}: {plugins:?}");
    }
    assert!(plugins.contains(&"build-hyprglass /  SDK".into()));
    let matching = |built: &String| built.contains(" / ") && built.ends_with(" SDK");
    assert!(plugins.iter().all(matching), "{plugins:?}");
    assert_eq!(
        rpms.join("\n"),
        format!("sign {binary}\nretain {binary} {source}")
    );
    assert_eq!(cached.join("\n"), format!("./{binary}\n./source/{source}"));
    let (done, [plugins, ..]) = hyprland_stage("no source", "0")?;
    assert!(done.code != 0 && plugins.is_empty(), "{done:?} {plugins:?}");
    has(&done.err, &["Matching compositor SDK source is missing"])?;
    let (done, [plugins, ..]) = hyprland_stage("hyprbars", "0")?;
    assert_ne!(done.code, 0, "a failed plugin fails the stage");
    assert_eq!(plugins.last(), Some(&build("hyprbars")), "and stops it");
    // A running machine keeps its compositor and plugins.
    let (done, built) = hyprland_stage("", "1")?;
    assert!(done.code == 0 && built.concat().is_empty(), "{done:?}");
    Ok(())
}
fn hyprland_rpms() -> Check {
    let functions = part(HYPRLAND, "_hl_select_rpms() {", "_hl_produce() {");
    let main = "hyprland-0.57.2-4.mios3.fc45.x86_64.rpm";
    let debug = "hyprland-debuginfo-0.57.2-4.mios3.fc45.x86_64.rpm";
    let devel = "hyprland-devel-0.57.2-4.mios3.fc45.x86_64.rpm";
    for (files, chosen) in [
        (&[main, debug][..], vec![main]),
        (&[main, debug, devel], vec![main, devel]),
        (&[debug, devel], vec![]),
    ] {
        let dir = tempfile::tempdir()?;
        for file in files {
            write(&dir.path().join(file), "");
        }
        let script = format!("{COMMON}{functions}\n_hl_rpms=.; _hl_select_rpms\nprintf '%s\\n' \"${{_hl_binary_rpms[@]#./}}\"");
        let select = bash(&script).dir(dir.path());
        if chosen.is_empty() {
            select.refused("Exactly one patched compositor binary RPM is required")?;
        } else {
            assert_eq!(select.ok()?.lines().collect::<Vec<_>>(), chosen);
        }
    }
    // What the build added goes, except what the compositor and its SDK need.
    let clean = |fault: &str| -> Res<(Done, Vec<String>)> {
        let dir = tempfile::tempdir()?;
        let script = format!(
            r#"{COMMON}{functions}
rpm() {{
    if [[ "$1" == -qp ]]; then printf 'hyprland\nhyprland-devel\n'
    else printf 'base\nhyprland\nhyprland-devel\naquamarine\nlua-devel\nbuild-only-compiler\n'; fi
}}
dnf() {{
    if [[ "$*" == *repoquery* ]]; then
        [[ "$*" == *'--providers-of=requires --recursive'* && "$FAULT" != query ]] || return 13
        printf 'base\naquamarine\nlua-devel\n'
    else
        echo "$*" >> removed; [[ "$FAULT" != remove ]]
    fi
}}
echo base > before; _hl_binary_rpms=(a.rpm b.rpm)
_hl_cleanup_builddeps before"#
        );
        let done = bash(&script).dir(dir.path()).env("FAULT", fault).done()?;
        Ok((done, lines(&dir.path().join("removed"))))
    };
    let removal = "-y remove --noautoremove build-only-compiler";
    let (done, removed) = clean("")?;
    assert!(done.code == 0 && removed == [removal], "{removed:?}");
    let (done, removed) = clean("query")?;
    assert!(done.code != 0 && removed.is_empty(), "{done:?} {removed:?}");
    has(&done.err, &["Cannot resolve the installed compositor/SDK"])?;
    let (done, removed) = clean("remove")?;
    assert!(done.code != 0 && removed == [removal], "{removed:?}");
    Ok(())
}

/// The Hyprland stage refuses a source tree whose user units differ from the settings.
fn user_unit_gate() -> Check {
    let runner = format!(
        "bash '{}' mios-unit-gen",
        repo().join("tools/lib/native.sh").display()
    );
    let gate =
        function(HYPRLAND, "_check_user_units").replace("/usr/libexec/mios/mios-unit-gen", &runner);
    let planted = r#"for i in $(seq 1 40); do
printf '[Unit]\nDescription=x\n[Service]\nExecStart=/usr/bin/true\n' > usr/lib/systemd/user/package-$i.service; done"#;
    let one =
        "printf '[Service]\\nExecStart=/usr/bin/true\\n' > usr/lib/systemd/user/undeclared.service";
    let one_tracked = format!("{one}; git add usr");
    let drift =
        "printf '\\n[Unit]\\nDescription=x\\n' >> usr/lib/systemd/user/mios-appmenu.service";
    let gone = "rm usr/lib/systemd/user/mios-appmenu.service";
    let new_setting = "printf \"\\n[user_units.'mios-new.service'.Service]\\nExecStart = '/usr/bin/true'\\n\" >> usr/share/mios/mios.toml";
    let rows: [(&str, &str, &[&str]); 9] = [
        // An image build: every unit in the tree counts.
        ("0", ":", &[]),
        ("0", planted, &["CEILING"]),
        ("0", one, &["UNDECLARED", "undeclared.service"]),
        // A running machine: only the tracked ones, as they are on disk now.
        ("1", planted, &[]),
        ("1", &one_tracked, &["UNDECLARED", "undeclared.service"]),
        ("1", drift, &["DRIFT", "mios-appmenu.service"]),
        ("1", gone, &["MISSING", "mios-appmenu.service"]),
        ("1", new_setting, &["MISSING", "mios-new.service"]),
        ("1", "rm -rf .git", &["not a git repository"]),
    ];
    std::thread::scope(|scope| {
        let check = |(live, change, wanted): (&str, &str, &[&str])| {
            let dir = tempfile::tempdir().unwrap();
            let script = format!(
                r#"mkdir -p usr/share/mios usr/lib/systemd
cp "$REPO/usr/share/mios/mios.toml" usr/share/mios; cp -a "$REPO/usr/lib/systemd/user" usr/lib/systemd
git init -q; git add usr; {change}
{gate}
_check_user_units "$PWD""#
            );
            let done = bash(&script)
                .dir(dir.path())
                .env("REPO", repo())
                .env("MIOS_LIVE_APPLY", live)
                .done()
                .unwrap();
            let all = done.out + &done.err;
            assert_eq!(done.code == 0, wanted.is_empty(), "{live} {change}: {all}");
            let told = all
                .lines()
                .any(|line| wanted.iter().all(|text| line.contains(text)));
            assert!(told || wanted.is_empty(), "{live} {change}: {all}");
        };
        for row in rows {
            scope.spawn(move || check(row));
        }
    });
    // The check comes before the stage writes the units itself.
    let after = part(
        HYPRLAND,
        "\n_check_user_units \"$_rpm_source_root\"",
        "\nmkdir -p /etc/hypr",
    );
    has(after, &["while IFS= read -r _unit; do"])
}

fn font_archive() -> Check {
    if !installed("unzip") {
        return skip("needs unzip");
    }
    let font = setting(&["theme", "font"]);
    let member = font["native_archive"].as_str().unwrap();
    let member = member.strip_prefix("usr/share/mios/vendored/").unwrap();
    let dir = tempfile::tempdir()?;
    let unpack = r#"for bundle in "$REPO"/usr/share/mios/vendored/*.tar; do
    if tar -xf "$bundle" "$MEMBER" 2>/dev/null; then mv "$MEMBER" good.zip; break; fi
done
python3 -c 'import zipfile; zipfile.ZipFile("empty.zip", "w").writestr("README", "no font")'
sha256sum empty.zip"#;
    let empty = bash(unpack)
        .dir(dir.path())
        .env("REPO", repo())
        .env("MEMBER", member)
        .ok()?;
    let install = function("automation/56-fonts.sh", "_install_geist_nerd_font");
    let fonts = |archive: &str, sha: &str| {
        bash(&format!(
            "{COMMON}{install}\nrm -rf out; _install_geist_nerd_font {archive} {sha} out"
        ))
        .dir(dir.path())
    };
    fonts("good.zip", font["native_sha256"].as_str().unwrap()).ok()?;
    assert!(fs::read_dir(dir.path().join("out"))?.count() > 0);
    fonts("good.zip", &"0".repeat(64)).refused("FAILED")?;
    assert!(!dir.path().join("out").exists());
    fonts("empty.zip", &empty[..64]).refused("filename not matched")?;
    // The sandbox image is built from the finished programs and fonts.
    let stages = setting(&["build", "phases", "list"]).as_array().unwrap();
    let place = |name| {
        stages
            .iter()
            .position(|stage| stage["name"].as_str() == Some(name))
            .unwrap()
    };
    let sandbox = place("bake-coderun-sandbox");
    assert!(place("native-build") < sandbox && place("fonts") < sandbox);
    Ok(())
}
fn local_image_inputs() -> Check {
    let script = "usr/libexec/mios/57-mios-sys-build.sh";
    let dir = tempfile::tempdir()?;
    let getter = r#"#!/bin/bash
case "$1 $2" in
    "services.sunshine base") echo registry.example.invalid/sunshine:x ;;
    "services.sunshine image") echo localhost/mios-sunshine:x ;;
    "services.sunshine runtime_packages" | "services.node image") echo "$VALUE" ;;
    *) exit 2 ;;
esac
"#;
    let getter = stand_in(dir.path(), "get", getter);
    let sunshine = (
        "_sunshine_inputs",
        "\"$_sunshine_base $_sunshine_image $_sunshine_packages\"",
    );
    let node = ("_node_inputs", "\"$_node_image\"");
    let ask = |(name, print): (&str, &str), value: &str| {
        bash(&format!(
            "log() {{ echo \"$*\"; }}\n{}\n{name}; echo {print}",
            function(script, name)
        ))
        .env("MIOS_TOML_GET", &getter)
        .env("VALUE", value)
    };
    let packages = "pipewire curl libpipewire-0.3-common";
    let wanted =
        format!("registry.example.invalid/sunshine:x localhost/mios-sunshine:x {packages}\n");
    assert_eq!(ask(sunshine, packages).ok()?, wanted);
    ask(sunshine, "").refused("Sunshine build inputs are incomplete")?;
    for bad in ["--allow-unauthenticated", "curl;touch /tmp/control"] {
        ask(sunshine, bad).refused("invalid Sunshine package argument")?;
    }
    let image = "localhost/mios-node:x";
    assert_eq!(ask(node, image).ok()?.trim(), image);
    for bad in "|ghcr.io/private/node:latest|localhost/--node bad|localhost/|--build-arg".split('|')
    {
        ask(node, bad).refused("node image must resolve to a local build target")?;
    }
    Ok(())
}
/// The Containerfile's own shell: it drops a password from outside and takes the names the settings give.
fn containerfile_defaults() -> Check {
    let start = part(
        "Containerfile",
        "    set +x; set -e;",
        "    install -d -m 0755 /tmp/build;",
    );
    let unset = "unset MIOS_USER_PASSWORD_HASH MIOS_PASSWORD_HASH;";
    has(start, &[unset])?;
    for (script, left) in [(start.to_string(), ""), (start.replace(unset, ""), "x")] {
        let shown = || {
            run("bash")
                .args([
                    "-c",
                    &format!("{script}\necho \"${{MIOS_USER_PASSWORD_HASH:-}}\""),
                ])
                .env("MIOS_USER_PASSWORD_HASH", "x")
        };
        // The step itself refuses to build anything but core, without images in it.
        for (profile, bake, core) in [
            ("full", "0", false),
            ("core", "1", false),
            ("core", "0", true),
        ] {
            let shown = shown().env("MIOS_PROFILES_DEFAULT", profile);
            let shown = shown.env("MIOS_BAKE_BOUND_IMAGES", bake).done()?;
            assert_eq!(
                (shown.code, shown.out.trim()),
                if core { (0, left) } else { (1, "") }
            );
        }
    }
    let dir = tempfile::tempdir()?;
    built(dir.path(), "mios-resolver");
    let toml = "[identity]\nusername = \"a-user\"\nhostname = \"a-host\"\n[ai]\nmodel = \"a-model\"\nembed_model = \"an-embed\"\n\
                [security.sigstore]\ncosign_release_url = \"https://example.invalid/x\"\n";
    write(&dir.path().join("tree/usr/share/mios/mios.toml"), toml);
    let tree = dir.path().join("tree").display().to_string();
    let names = part(
        "Containerfile",
        "    _res=\"$(command -v mios-resolver",
        "    export MIOS_IDENTITY_USERNAME",
    )
    .replace("/tmp/build", &tree);
    let ask = |script: &str| {
        bash(&format!("{script}\necho $MIOS_IDENTITY_USERNAME $MIOS_IDENTITY_HOSTNAME $MIOS_AI_MODEL $MIOS_AI_EMBED_MODEL"))
            .path_first(dir.path())
    };
    let given = ask(&names)
        .env("MIOS_IDENTITY_USERNAME", "my-user")
        .env("MIOS_IDENTITY_HOSTNAME", "my-host");
    for (run, wanted) in [
        (ask(&names), "a-user a-host a-model an-embed"),
        (given, "my-user my-host a-model an-embed"),
    ] {
        assert_eq!(run.ok()?.lines().last(), Some(wanted));
    }
    let old = names.replace("(IDENTITY_USERNAME|IDENTITY_HOSTNAME|", "(USER|HOSTNAME|");
    assert_ne!(old, names);
    ask(&old).refused("MIOS_IDENTITY_USERNAME is not resolved by the SSOT")?;
    let exports = native("mios-resolver")
        .args(["--root", &tree, "--emit=shell"])
        .ok()?;
    let url = exports
        .lines()
        .find(|line| line.starts_with("export MIOS_SECURITY_SIGSTORE_COSIGN_RELEASE_URL="));
    has(url.unwrap_or(""), &["https://example.invalid/x"])
}
/// 55-native-build.sh only builds miosd and hands over; miosd's own tests cover the rest.
fn native_build() -> Check {
    let ask = |env: &[(&str, &str)]| -> Res<(Done, Vec<String>, Vec<String>, String)> {
        let dir = tempfile::tempdir()?;
        let at = |name: &str| dir.path().join(name);
        write(
            &at("tree/automation/55-native-build.sh"),
            text("automation/55-native-build.sh"),
        );
        write(&at("tree/src/mios-rs/Cargo.toml"), "[workspace]\n");
        stand_in(&at("bin"), "rustc", "#!/bin/sh\necho 'host: a-host'\n");
        stand_in(&at("bin"), "rustup", "#!/bin/sh\n");
        let engine = "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$AT/engine\"\n[ -z \"$FAULT\" ] || { echo planted >&2; exit \"$FAULT\"; }\n";
        stand_in(&at("bin"), "engine", engine);
        let cargo = r#"#!/bin/bash
printf '%s\n' "$@" > "$AT/cargo"
while [[ "$1" != --target-dir ]]; do shift; done
mkdir -p "$2/a-host/release"; cp "$AT/bin/engine" "$2/a-host/release/miosd"
"#;
        stand_in(&at("bin"), "cargo", cargo);
        let mut run = run("bash")
            .args([at("tree/automation/55-native-build.sh")])
            .path_first(&at("bin"))
            .env("AT", dir.path())
            .env("FAULT", "")
            .env("CARGO_TARGET_DIR", at("out"))
            .env("MIOS_NATIVE_INSTALL_ROOT", at("stage"));
        for (name, value) in env {
            run = run.env(name, value);
        }
        let done = run.done()?;
        let place = dir.path().display().to_string();
        Ok((done, lines(&at("engine")), lines(&at("cargo")), place))
    };
    let dated = ("SOURCE_DATE_EPOCH", "1");
    let (done, engine, cargo, at) = ask(&[dated])?;
    assert_eq!(done.code, 0, "{done:?}");
    let wanted =
        format!("native-build --root {at}/tree --target-dir {at}/out --install-root {at}/stage");
    assert_eq!(engine.join(" "), wanted);
    assert!(cargo.contains(&"--locked".into()), "{cargo:?}");
    let (done, ..) = ask(&[dated, ("FAULT", "35")])?;
    assert_eq!((done.code, done.err.as_str()), (35, "planted\n"));
    let old_folder = ("MIOS_NATIVE_DEST_DIR", "/x");
    for (env, why) in [
        (vec![dated, old_folder], "Use MIOS_NATIVE_INSTALL_ROOT"),
        (vec![], "SOURCE_DATE_EPOCH is unset"),
    ] {
        let (done, engine, ..) = ask(&env)?;
        assert!(done.code != 0 && engine.is_empty(), "{done:?}");
        has(&done.err, &[why])?;
    }
    Ok(())
}

fn log_masking() -> Check {
    let masked = bash(
        r#"source automation/lib/masking.sh
dir=$(mktemp -d); trap 'rm -rf "$dir"' EXIT
head -c 1048576 /dev/urandom > "$dir/in"
mask_filter < "$dir/in" | cmp - "$dir/in"
add_mask super-secret-12345
mask_filter < "$dir/in" | cmp - "$dir/in"
echo "with super-secret-12345 in it" | mask_filter"#,
    );
    assert_eq!(masked.ok()?, "with [MASKED] in it\n");
    let get = |trace: &str, file: &str, token: &str, args: &str| {
        let script = format!(
            "source automation/lib/masking.sh\ncurl() {{ echo \"$*\"; }}\n{trace}\nscurl {args}"
        );
        let dir = tempfile::tempdir()?;
        write(&dir.path().join("mios_github_token"), &format!("{file}\n"));
        bash(&script)
            .env("SCURL_SECRETS_DIR", dir.path())
            .env("GITHUB_TOKEN", token)
            .done()
    };
    // Secret file, environment, the request, the token it may carry.
    for row in [
        "||-sS https://api.github.com/repos/o/r|",
        "from-file||-sS https://api.github.com/repos/o/r|from-file",
        "from-file||-sS https://evil.example/?u=https://github.com/x|",
        "from-file||-sS https://github.com.evil.example/x|",
        "from-file|from-env|-sS https://github.com/o/r/a|from-env",
        "from-file||-sSL --output=/tmp/x.gz https://github.com/o|from-file",
    ] {
        let [file, token, args, sent] = row.split('|').collect::<Vec<_>>()[..] else {
            panic!("{row}");
        };
        let done = get("", file, token, args)?;
        let header = format!("-H Authorization: token {sent} ");
        assert_eq!(done.out.contains("Authorization"), !sent.is_empty());
        assert!(sent.is_empty() || done.out.contains(&header), "{done:?}");
        assert!(done.out.trim_end().ends_with(args), "{args}: {done:?}");
    }
    let traced = get("set -x", "", "from-env", "-sS https://api.github.com/x")?;
    has(&traced.err, &["scurl"])?;
    lacks(&traced.err, &["from-env"])
}

/// Flatpaks come with the image as install lists, and only the core image, which has every development tool, brings the Rust toolchain.
fn keeps_image_small(delivery: &str, folder: &str, version: &str, profiles: &[&str]) -> bool {
    let version: Vec<u32> = version.split('.').filter_map(|n| n.parse().ok()).collect();
    delivery == "preinstall.d"
        && folder.starts_with("/usr/share/flatpak/preinstall.d")
        && version >= vec![1, 17]
        && profiles == ["core"]
}
fn image_size() -> Check {
    let flatpak = |key| setting(&["flatpak", key]).as_str().unwrap();
    let (delivery, folder) = (flatpak("delivery"), flatpak("preinstall_dir"));
    let version = flatpak("min_flatpak");
    let profiles = setting(&["build", "toolchain", "profiles"]).as_array();
    let core: Vec<&str> = profiles.unwrap().iter().flat_map(|p| p.as_str()).collect();
    assert!(keeps_image_small(delivery, folder, version, &core));
    assert!(!keeps_image_small("bake", folder, version, &core));
    assert!(!keeps_image_small(
        delivery,
        "/var/lib/flatpak",
        version,
        &core
    ));
    assert!(!keeps_image_small(delivery, folder, "1.16", &core));
    assert!(!keeps_image_small(
        delivery,
        folder,
        version,
        &["core", "full"]
    ));
    for other in [&["full"][..], &[]] {
        assert!(!keeps_image_small(delivery, folder, version, other));
    }
    assert_eq!(
        setting(&["profiles", "core", "floor"]).as_bool(),
        Some(true)
    );
    Ok(())
}

#[test]
fn packages() {
    const CASES: &[Case] = &[
        ("a section brings what it requires", section_closures),
        ("a strict install is complete or fails", strict_install),
        ("the toolchain stays by default", toolchain_retention),
        ("the shipped sections are complete", shipped_sections),
        ("a build profile chooses the sections", build_profiles),
        ("build.sh takes the asked profile", build_script_profile),
        ("critical packages are checked", critical_packages),
        ("a missing one fails the build", critical_package_stage),
        ("dnf retries and skips weak packages", dnf_settings),
        ("repos must check signatures", repo_signatures),
        ("the drift check wants the same", drift_check_signatures),
        ("the build's own repos check them", written_repos),
        ("the Fedora signing key is recorded", signing_key),
        ("switched-off COPR repos go", switched_off_coprs),
    ];
    table(CASES);
}
#[test]
fn images_and_inputs() {
    const CASES: &[Case] = &[
        ("bound images are recorded by digest", bound_images),
        ("registry images need a real digest", registry_images),
        ("the first boot fetches the rest", first_boot_images),
        ("Hyprland plugins match the compositor", hyprland_plugins),
        ("compositor RPMs keep what they need", hyprland_rpms),
        ("user units must match the settings", user_unit_gate),
        ("the font archive holds fonts", font_archive),
        ("local images take only safe inputs", local_image_inputs),
        ("the Containerfile's own defaults", containerfile_defaults),
        ("the native build hands over to miosd", native_build),
        ("secrets stay out of logs", log_masking),
        ("the image stays small", image_size),
    ];
    table(CASES);
}
