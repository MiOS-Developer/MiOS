// AI-hint: Tests of the suite registry, the suite runner, the workflow steps' shell and the CI container helpers.
// AI-related: tools/ci-suites.py, tests/run-suites.sh, tools/lib/ci-runtime.sh, src/mios-rs/mios-gate/src/port/ci_suites.rs
use crate::support::*;
use std::{
    collections::BTreeSet,
    error::Error,
    fs,
    net::{TcpListener, TcpStream},
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
};

const GITHUB: &str = ".github/workflows/mios-ci.yml";
const FORGEJO: &str = ".forgejo/workflows/build-mios.yml";
const SSOT: &str = "usr/share/mios/mios.toml";
const DEV: &str = ".devcontainer/Containerfile";
const DEV_BUILT: &str = ".devcontainer/devcontainer.json";
const DEV_PULLED: &str = ".devcontainer/cloud/devcontainer.json";
const RUNTIME: &str = "tools/lib/ci-runtime.sh";

// ---- The registry: the workflows run the Python program, the drift gate the one in mios-gate ----

const REGISTRY: &str = r#"
[image]
name = "example/os"
ref = "example/os:1"
core_ref = "example/os:core"
core_local_tag = "localhost/core:1"
released = ["example/os"]
[ide]
base_ref_key = "image.core_ref"
base_local_key = "image.core_local_tag"
[dotfiles.vscode]
client_portable_surfaces = [".vscode/settings.json", ".devcontainer/devcontainer.json"]
[dotfiles.devcontainer]
image_key = "image.core_ref"
image_surfaces = [".devcontainer/cloud/devcontainer.json"]
[build.images.devcontainer.build_args]
MIOS_IMAGE_REF = "image.core_local_tag"
[packages.build]
pkgs = ["compiler", "shared"]
enable = true
[packages.dev]
pkgs = ["dev-tool", "shared"]
requires_sections = ["build"]
[ci]
max_exempt_suites = 1
max_unclaimed_suites = 1
max_tool_skips = 1
suite_timeout_s = 900
runners = ["tests/run-suites.sh"]
exempt = { "tests/bake.sh" = "takes an image, task_1" }
tool_skips = { "tests/test-a.sh" = "mktool: no package" }
fixture_helpers = { "tests/fixtures/meter.sh" = "tests/test-a.sh" }
smoke = { build_timeout_minutes = 330 }
tier_matrix = { order = ["lint", "unit"], timeout_minutes = { lint = 5, unit = 9 } }
fedora = { image = "example/ci:1", repos = [], package_sets = ["dev"], packages = ["extra", "shared"], repo_excludepkgs = { vendor-prod = ["sdk*", "rt*", "sdk*"], alpha = ["x"] } }
[ci.tiers]
lint = ["automation/lint-json.sh"]
unit = ["tests/test-a.sh"]
[ci.globs.tools]
dir = "tools"
glob = "test_*.py"
skip = ["test_live.py"]
skip_reason = "needs a database"
[ci.unclaimed]
"tools/test_live.py" = "needs a database"
[ci.job_timeout_minutes]
drift-gate = 15
smoke-test = 355
"#;

const WORKFLOW: &str = r#"name: fixture
jobs:
  caller:
    uses: ./.github/workflows/other.yml
  drift-gate:
    timeout-minutes: 15
    container:
      image: example/ci:1
    steps:
      - name: provision
        run: |
          options="$(python3 ./tools/ci-suites.py --dnf-options)"
          dnf install -y $options $packages
          bash tests/run-suites.sh lint
          bash tests/run-suites.sh unit
  smoke-test:
    timeout-minutes: 355
    steps:
      - name: bounded step
        timeout-minutes: 300
        run: true
"#;

const CONTAINER: &str = "# dnf install in a comment is fine
ARG MIOS_IMAGE_REF
FROM ${MIOS_IMAGE_REF}
RUN set -eu; \\
    systemd-tmpfiles --create --prefix=/var/home; \\
    install -d -m 0755 /workspaces
ENV MIOS_DEVCONTAINER=1
";

/// What the registry gives [ci.fedora] beyond its packages.
const EXCLUSIONS: &str =
    ", repo_excludepkgs = { vendor-prod = [\"sdk*\", \"rt*\", \"sdk*\"], alpha = [\"x\"] }";

/// A clean registry tree, with one text of one file replaced.
fn registry(path: &str, from: &str, to: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (file, body) in [
        (SSOT, REGISTRY),
        (GITHUB, WORKFLOW),
        (FORGEJO, WORKFLOW),
        (DEV, CONTAINER),
        (
            DEV_BUILT,
            r#"{"build": {"args": {"MIOS_IMAGE_REF": "example/os:core"}}}"#,
        ),
        (DEV_PULLED, r#"{"image": "example/os:core"}"#),
        ("tests/run-suites.sh", "python3 tools/ci-suites.py\n"),
        ("tests/bake.sh", ""),
        ("tests/test-a.sh", ""),
        ("tests/fixtures/meter.sh", ""),
        ("automation/lint-json.sh", ""),
        ("tools/test_b.py", ""),
        ("tools/test_live.py", ""),
    ] {
        let mut body = body.to_owned();
        if file == path && !from.is_empty() {
            assert!(body.contains(from), "{file} has no {from:?}");
            body = body.replacen(from, to, 1);
        }
        write(&dir.path().join(file), &body);
    }
    run("sh")
        .args(["-c", "git init -q && git add -A"])
        .dir(dir.path())
        .ok()
        .unwrap();
    dir
}

/// Both programs on one tree: they must agree on the exit code and the output.
fn registry_tool(root: &Path, args: &[&str]) -> Result<Done, Box<dyn Error>> {
    let with = |run: Run| {
        let run = run.args(args).env("MIOS_DRIFT_ROOT", root);
        run.env("PYTHONDONTWRITEBYTECODE", "1").done()
    };
    let gate = with(native("mios-gate").args(["ci-suites.py"]))?;
    let python = with(run("python3").args(["tools/ci-suites.py"]))?;
    if (gate.code, &gate.out) != (python.code, &python.out) {
        return Err(format!("{args:?}: mios-gate {gate:?}\nbut Python {python:?}").into());
    }
    Ok(python)
}

/// (file, text, its replacement, what `--check` says about it)
type Edit = (&'static str, &'static str, &'static str, &'static str);

/// Each edit of the clean tree makes `--check` fail and say why.
fn check_refuses(edits: &[Edit]) -> Check {
    for (path, from, to, why) in edits {
        let done = registry_tool(registry(path, from, to).path(), &["--check"])?;
        if done.code != 1 || !done.out.contains(why) {
            return Err(format!("{from:?} -> {to:?} should say {why:?}: {done:?}").into());
        }
    }
    Ok(())
}

const REGISTRY_CASES: &[Case] = &[
    ("a registered tree is clean", || {
        let tree = registry("", "", "");
        let done = registry_tool(tree.path(), &["--check"])?;
        assert_eq!((done.code, done.out.trim()), (0, ""), "{}", done.err);
        let unit = registry_tool(tree.path(), &["--tier", "unit"])?;
        assert_eq!(
            unit.out,
            "bash\ttests/test-a.sh\npython3\ttools/test_b.py\n"
        );
        assert_eq!(registry_tool(tree.path(), &["--tier", "none"])?.code, 2);
        Ok(())
    }),
    ("a broken registry is named", || {
        #[rustfmt::skip]
        let edits: &[Edit] = &[
            (SSOT, "max_exempt_suites = 1", "max_exempt_suites = 0", "exempt suites 1 > ceiling 0"),
            (SSOT, "max_exempt_suites = 1\n", "", "[ci] has no max_exempt_suites"),
            (SSOT, "takes an image, task_1", "   ", "[ci.exempt] tests/bake.sh carries no reason"),
            (SSOT, "test_live.py", "test_gone.py", "a stale skip would"),
            (SSOT, "lint = [", "lint = [\"tests/test-a.sh\", ", "tests/test-a.sh is registered in both"),
            (SSOT, "\"tests/test-a.sh\"]", "\"tests/gone.sh\"]", "lists tests/gone.sh, which does not exist"),
            (SSOT, "= \"tests/test-a.sh\" }", "= \"tests/none.sh\" }", "owner tests/none.sh runs in no tier"),
            (SSOT, "{ \"tests/fixtures/meter.sh\"", "{ \"tests/test-a.sh\"", "tests/test-a.sh is not a fixture helper"),
            (SSOT, "fixtures/meter.sh", "fixtures/gone.sh", "tests/fixtures/gone.sh does not exist"),
            (SSOT, "{ \"tests/test-a.sh\" = \"mk", "{ \"tests/none.sh\" = \"mk", "[ci.tool_skips] tests/none.sh runs in no tier"),
            (SSOT, "mktool: no package", "  ", "[ci.tool_skips] tests/test-a.sh names no missing tool"),
            (SSOT, "max_tool_skips = 1\n", "", "tool-skipping suites 1 > ceiling 0"),
        ];
        check_refuses(edits)
    }),
    ("a broken tier matrix is named", || {
        #[rustfmt::skip]
        let edits: &[Edit] = &[
            (SSOT, "[\"lint\", \"unit\"]", "[\"lint\"]", "must name each [ci.tiers] tier ['lint', 'unit'] once"),
            (SSOT, "[\"lint\", \"unit\"]", "[\"lint\", \"unit\", \"unit\"]", "tier ['lint', 'unit'] once"),
            (SSOT, ", unit = 9", "", "timeout_minutes.unit is not a positive integer"),
            (SSOT, "order =", "other =", "[ci.tier_matrix].order is absent"),
        ];
        check_refuses(edits)
    }),
    ("a git that refuses is not a clean tree", || {
        let (tree, shim) = (registry("", "", ""), tempfile::tempdir()?);
        sh(
            shim.path(),
            "git",
            "echo 'dubious ownership' >&2\nexit 128\n",
        );
        for tool in [
            native("mios-gate").args(["ci-suites.py"]),
            run("python3").args(["tools/ci-suites.py"]),
        ] {
            tool.args(["--check"])
                .env("MIOS_DRIFT_ROOT", tree.path())
                .path_first(shim.path())
                .refused("cannot enumerate tracked suites")?;
        }
        Ok(())
    }),
    ("a suite limit must be a positive number", || {
        let limit = |to: &str| registry(SSOT, "suite_timeout_s = 900", to);
        assert_eq!(
            registry_tool(limit("suite_timeout_s = 900").path(), &["--suite-timeout"])?.out,
            "900\n"
        );
        for bad in [
            "",
            "suite_timeout_s = 0",
            "suite_timeout_s = -5",
            "suite_timeout_s = \"900\"",
            "suite_timeout_s = true",
        ] {
            let tree = limit(bad);
            assert_eq!(
                registry_tool(tree.path(), &["--suite-timeout"])?.code,
                1,
                "{bad}"
            );
            let checked = registry_tool(tree.path(), &["--check"])?;
            has(
                &checked.out,
                &["[ci].suite_timeout_s must be a positive integer"],
            )?;
        }
        Ok(())
    }),
    ("every workflow job has its limit", || {
        const TABLE: &str = "[ci.job_timeout_minutes]\ndrift-gate = 15\nsmoke-test = 355\n";
        #[rustfmt::skip]
        let edits: &[Edit] = &[
            (GITHUB, "    timeout-minutes: 15\n", "", "mios-ci.yml job 'drift-gate' has no timeout-minutes"),
            // A limit on a step does not bound its job.
            (GITHUB, "    timeout-minutes: 355\n", "", "mios-ci.yml job 'smoke-test' has no timeout-minutes"),
            (GITHUB, "minutes: 15", "minutes: 20", "timeout-minutes 20 differs from [ci.job_timeout_minutes].drift-gate = 15"),
            (GITHUB, "other.yml\n", "other.yml\n    timeout-minutes: 30\n", "job 'caller' calls a reusable workflow and cannot take"),
            (SSOT, "drift-gate = 15\n", "", "job 'drift-gate' is not in [ci.job_timeout_minutes]"),
            (SSOT, "drift-gate = 15", "drift-gate = 15\ngone = 10", "[ci.job_timeout_minutes].gone names no workflow job"),
            (SSOT, "drift-gate = 15", "drift-gate = 0", ".drift-gate must be a positive integer"),
            (SSOT, "drift-gate = 15", "drift-gate = -1", ".drift-gate must be a positive integer"),
            (SSOT, "drift-gate = 15", "drift-gate = \"15\"", ".drift-gate must be a positive integer"),
            (SSOT, "drift-gate = 15", "drift-gate = true", ".drift-gate must be a positive integer"),
            (SSOT, "smoke-test = 355", "smoke-test = 330", ".smoke-test must exceed [ci.smoke].build_timeout_minutes (330)"),
            (SSOT, TABLE, "", "[ci.job_timeout_minutes] is missing"),
        ];
        check_refuses(edits)
    }),
    ("the dev container is the image plus wiring", || {
        const FROM: &str = "FROM ${MIOS_IMAGE_REF}";
        const WIRING: &str = "install -d -m 0755 /workspaces";
        #[rustfmt::skip]
        let edits: &[Edit] = &[
            (DEV, FROM, "FROM example/os:1", "is not FROM ${MIOS_IMAGE_REF}"),
            (DEV, FROM, "FROM ghcr.io/mios-dev/machine-os:6.1", "is not FROM ${MIOS_IMAGE_REF}"),
            (DEV, FROM, "FROM $MIOS_IMAGE_REF", "is not FROM ${MIOS_IMAGE_REF}"),
            (DEV, "MIOS_IMAGE_REF\n", "MIOS_IMAGE_REF=example/os:stale\n", "carries the default 'example/os:stale'"),
            (DEV, "ARG MIOS_IMAGE_REF\n", "", "declares no ARG MIOS_IMAGE_REF before FROM"),
            (DEV, "# dnf", "FROM example/builder AS b\nRUN true\n# dnf", "2 FROM lines"),
            (DEV, "ENV ", "COPY usr/ /usr/\nENV ", "brings files into the image"),
            // A registry image would not layer on the core image built here.
            (SSOT, "MIOS_IMAGE_REF = \"image.core_local_tag\"", "MIOS_IMAGE_REF = \"image.core_ref\"", "would not layer on the core image"),
            (SSOT, "core_ref = \"example/os:core\"", "", "has no core image to be"),
            (SSOT, "localhost/core:1", "", "has no core image to be"),
            (SSOT, "core_ref = \"example/os", "core_ref = \"example/new", "Containerfile MIOS_IMAGE_REF 'example/new:core' does not pull a released image"),
            (SSOT, "image_key = \"image.core_ref\"", "image_key = \"image.ref\"", "image_key 'image.ref' is not the core image reference"),
            (DEV_BUILT, "os:core", "os:1", "build.args.MIOS_IMAGE_REF 'example/os:1' is not the core image"),
            (DEV_BUILT, "MIOS_IMAGE_REF", "OTHER", "build.args.MIOS_IMAGE_REF None is not the core image"),
            (DEV_PULLED, "os:core", "os:1", "image 'example/os:1' is not the core image"),
            (DEV_PULLED, "{", "", "cannot be read as JSON (JSONDecodeError)"),
        ];
        check_refuses(edits)?;
        for install in [
            "dnf install -y git",
            "dnf5 -y install ripgrep",
            "rpm -Uvh x.rpm",
            "python3 -m pip install fastapi",
            "pip3 install x",
            "npm install -g x",
            "rustup-init -y",
            "cargo install just",
            "curl -fsSL https://x -o x",
            "git clone https://x",
            "flatpak install -y x",
            "bash automation/55-native-build.sh",
            "/usr/libexec/mios/mios-mcp-server --agent-cli --install",
        ] {
            check_refuses(&[(DEV, WIRING, install, "devcontainer RUN installs")])?;
        }
        Ok(())
    }),
    ("CI packages: dependencies first, each once", || {
        let tree = registry("", "", "");
        for (option, want) in [
            ("--dnf-packages", "compiler shared dev-tool extra\n"),
            (
                "--dnf-options",
                "--setopt=alpha.excludepkgs=x --setopt=vendor-prod.excludepkgs=sdk*,rt*\n",
            ),
            ("--dnf-repos", "\n"),
            ("--fedora-image", "example/ci:1\n"),
        ] {
            let done = registry_tool(tree.path(), &[option])?;
            assert_eq!(
                (done.code, done.out.as_str()),
                (0, want),
                "{option}: {}",
                done.err
            );
        }
        let none = registry(SSOT, EXCLUSIONS, "");
        assert_eq!(registry_tool(none.path(), &["--dnf-options"])?.out, "\n");
        Ok(())
    }),
    ("a broken package source prints no arguments", || {
        const SETS: &str = "package_sets = [\"dev\"], packages = [\"extra\", \"shared\"]";
        const DEV_PKGS: &str = "[\"dev-tool\", \"shared\"]";
        const EXCLUDES: &str = "{ vendor-prod = [\"sdk*\", \"rt*\", \"sdk*\"], alpha = [\"x\"] }";
        #[rustfmt::skip]
        let mut edits = vec![
            ("--dnf-packages", "[packages.build]", "[packages.other]"),
            ("--dnf-packages", "enable = true", "enable = false"),
            ("--dnf-packages", "enable = true", "requires_sections = [\"dev\"]"),
            ("--dnf-packages", DEV_PKGS, "[]"),
            ("--dnf-packages", SETS, "package_sets = [], packages = []"),
            ("--dnf-packages", "fedora = {", "other = {"),
            ("--dnf-repos", "fedora = {", "other = {"),
            ("--dnf-options", "fedora = {", "other = {"),
            ("--fedora-image", "fedora = {", "other = {"),
            ("--dnf-repos", "fedora = {", "fedora = \"wrong type\"\nother = {"),
        ];
        let tokens = r#"[""]|["two packages"]|["line\nbreak"]|["--nogpgcheck"]|[42]"#;
        edits.extend(tokens.split('|').map(|to| ("--dnf-packages", DEV_PKGS, to)));
        let tables = r#""dotnet*"|{ "bad id" = ["x"] }|{ r = [] }|{ r = ["a,b"] }|{ r = ["a=b"] }|{ r = "dotnet*" }|{ -r = ["x"] }"#;
        edits.extend(tables.split('|').map(|to| ("--dnf-options", EXCLUDES, to)));
        for (option, from, to) in edits {
            let tree = registry(SSOT, from, to);
            let done = registry_tool(tree.path(), &[option])?;
            assert_eq!(
                (done.code, done.out.as_str()),
                (1, ""),
                "{option}: {from} -> {to}"
            );
            has(&done.err, &[option])?;
            has(&registry_tool(tree.path(), &["--check"])?.out, &[option])?;
        }
        Ok(())
    }),
    ("the workflow applies image and exclusions", || {
        const LOST: &str = "mios-ci.yml never applies";
        check_refuses(&[
            (GITHUB, "--dnf-options", "--dnf-gone", LOST),
            (GITHUB, "$options $packages", "$packages", LOST),
        ])?;
        // Without exclusions there is nothing to apply.
        let none = registry(SSOT, EXCLUSIONS, "");
        let plain = WORKFLOW.replace("--dnf-options", "--dnf-gone");
        write(
            &none.path().join(GITHUB),
            &plain.replace("$options $packages", "$packages"),
        );
        let done = registry_tool(none.path(), &["--check"])?;
        assert_eq!((done.code, done.out.trim()), (0, ""), "{}", done.err);
        let done = registry_tool(
            registry(SSOT, "example/ci:1", "example/ci:2").path(),
            &["--check"],
        )?;
        assert_eq!(
            done.out,
            "drift-gate container differs from [ci.fedora].image\n"
        );
        Ok(())
    }),
    ("the shipped registry resolves", || {
        // Which files are registered is check_ci_suite_coverage's finding; every other one counts here.
        let checked = registry_tool(repo(), &["--check"])?;
        let files = [
            "does not exist",
            "runs in no tier",
            "that no tier or glob claims",
            "matches no file",
            "stale entry",
        ];
        let other = checked
            .out
            .lines()
            .filter(|line| !line.is_empty() && !files.iter().any(|why| line.contains(why)));
        assert_eq!(other.collect::<Vec<_>>(), [""; 0]);

        let matrix: serde_json::Value =
            serde_json::from_str(&registry_tool(repo(), &["--matrix"])?.out)?;
        let rows = matrix["include"].as_array().unwrap();
        assert_eq!(rows[0]["tier"], "lint");
        assert!(rows
            .iter()
            .all(|row| row["timeout_minutes"].as_u64() > Some(0)));
        let tiers: BTreeSet<_> = rows
            .iter()
            .map(|row| row["tier"].as_str().unwrap())
            .collect();
        let wanted = setting(&["ci", "tiers"]).as_table().unwrap();
        assert_eq!(tiers, wanted.keys().map(String::as_str).collect());

        let python = registry_tool(repo(), &["--python-packages"])?.out;
        let files: Vec<_> = python
            .split("-r ")
            .skip(1)
            .map(|rest| rest.split_whitespace().next().unwrap())
            .collect();
        assert!(
            !files.is_empty() && files.iter().all(|file| repo().join(file).is_file()),
            "{python}"
        );
        for option in ["--dnf-repos", "--dnf-options", "--fedora-image"] {
            let done = registry_tool(repo(), &[option])?;
            assert!(
                done.code == 0 && !done.out.trim().is_empty(),
                "{option}: {done:?}"
            );
        }
        Ok(())
    }),
    ("Microsoft's repository supplies no .NET", || {
        let listed = registry_tool(repo(), &["--dnf-packages"])?.out;
        let packages: Vec<_> = listed.split_whitespace().collect();
        assert_eq!(
            packages.iter().collect::<BTreeSet<_>>().len(),
            packages.len()
        );
        for section in ["devcontainer", "self-build", "build-toolchain"] {
            for name in setting(&["packages", section, "pkgs"]).as_array().unwrap() {
                assert!(
                    packages.contains(&name.as_str().unwrap()),
                    "{section}: {name}"
                );
            }
        }
        let options = registry_tool(repo(), &["--dnf-options"])?.out;
        let excludes: Vec<_> = options
            .split_whitespace()
            .filter_map(|o| o.strip_prefix("--setopt=packages-microsoft-com-prod.excludepkgs="))
            .collect();
        let [excludes] = excludes[..] else {
            return Err(options.into());
        };
        let excluded = |name: &str| {
            excludes.split(',').any(|pattern| {
                let pattern = regex::escape(pattern)
                    .replace("\\*", ".*")
                    .replace("\\?", ".");
                regex::Regex::new(&format!("^{pattern}$"))
                    .unwrap()
                    .is_match(name)
            })
        };
        let dotnet = packages.iter().filter(|name| name.starts_with("dotnet"));
        for name in [
            "netstandard-targeting-pack-2.1",
            "aspnetcore-runtime-8.0",
            "dotnet-runtime-10.0",
        ]
        .iter()
        .chain(dotnet)
        {
            assert!(
                excluded(name),
                "{name} may come from Microsoft's repository"
            );
        }
        assert!(packages.contains(&"powershell") && !excluded("powershell"));
        Ok(())
    }),
];

// ---- CPU admission in Python; mios-gate's own tests cover the same cases there ----

const CAPACITY: &str = r#"
import importlib.util, sys
from pathlib import Path
spec = importlib.util.spec_from_file_location("ci_suites", "tools/ci-suites.py")
tool = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tool)
affinity, base = int(sys.argv[1]), Path(sys.argv[2])
print(tool._effective_cpu_capacity(affinity=range(affinity), cgroup_file=base / "cgroup.txt", mountinfo_file=base / "mountinfo.txt"))
"#;

/// The CPUs a process sees below these cgroup files (under a mount point with a space in its name).
fn cpus(
    affinity: &str,
    membership: &str,
    mount: &str,
    limits: &[(&str, &str)],
) -> Result<Done, Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let at = dir.path().join("cpu group");
    fs::create_dir_all(at.join("job/child"))?;
    for (file, body) in limits {
        match body.is_empty() {
            true => fs::create_dir_all(at.join(file))?,
            false => write(&at.join(file), body),
        }
    }
    let at = at.display().to_string().replace(' ', "\\040");
    write(&dir.path().join("cgroup.txt"), &format!("{membership}\n"));
    write(
        &dir.path().join("mountinfo.txt"),
        &format!("42 35 0:29 {}\n", mount.replace("AT", &at)),
    );
    run("python3")
        .args(["-c", CAPACITY, affinity])
        .args([dir.path()])
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .done()
}

const CAPACITY_CASES: &[Case] = &[("CPU capacity is the strictest limit", || {
    const V2: &str = "/ AT rw - cgroup2 cgroup rw";
    const V1: &str = "/ AT rw - cgroup cgroup rw,cpu,cpuacct";
    const CHILD: &str = "0::/job/child";
    const OLD: &str = "0:cpu,cpuacct:/job/child";
    #[rustfmt::skip]
    let rows = [
        ("8", CHILD, V2, &[("cpu.max", "max 100000"), ("job/cpu.max", "200000 100000"), ("job/child/cpu.max", "800000 100000")][..], "2"),
        ("8", CHILD, V2, &[("cpu.max", "max 100000"), ("job/child/cpu.max", "350000 100000")], "7/2"),
        ("2", CHILD, V2, &[("job/child/cpu.max", "800000 100000")], "2"),
        ("8", OLD, V1, &[("cpu.cfs_quota_us", "-1"), ("cpu.cfs_period_us", "100000"), ("job/child/cpu.cfs_quota_us", "250000"), ("job/child/cpu.cfs_period_us", "100000")], "5/2"),
        ("8", "0::/outer/job", "/outer AT rw - cgroup2 cgroup rw", &[("cpu.max", "400000 100000"), ("job/cpu.max", "max 100000")], "4"),
    ];
    for (affinity, membership, mount, limits, want) in rows {
        let done = cpus(affinity, membership, mount, limits)?;
        assert_eq!((done.code, done.out.trim()), (0, want), "{}", done.err);
    }
    #[rustfmt::skip]
    let rows = [
        ("8", CHILD, V2, &[("job/child/cpu.max", "bad")][..], "cannot establish CPU quota"),
        ("8", CHILD, V2, &[("job/child/cpu.max", "0 100000")], "cannot establish CPU quota"),
        ("8", CHILD, V2, &[("job/child/cpu.max", "400000 0")], "cannot establish CPU quota"),
        ("8", CHILD, V2, &[("job/child/cpu.max", "nan 100000")], "cannot establish CPU quota"),
        // A folder in its place: a limit that cannot be read is not "no limit".
        ("8", CHILD, V2, &[("job/child/cpu.max", "")], "cannot establish CPU quota"),
        ("8", OLD, V1, &[("job/child/cpu.cfs_quota_us", "200000")], "period is missing"),
        ("8", CHILD, "/ AT rw - tmpfs cgroup rw", &[], "limits are not visible"),
        ("0", CHILD, V2, &[], "affinity is empty"),
        ("8", "0::/../escape", V2, &[], "rooted kernel path"),
    ];
    for (affinity, membership, mount, limits, why) in rows {
        let done = cpus(affinity, membership, mount, limits)?;
        assert_ne!(done.code, 0, "expected: {why}");
        has(&done.err, &["ValueError", why])?;
    }
    Ok(())
})];

// ---- tests/run-suites.sh ----

/// The runner over a two-suite registry with a limit of two seconds.
fn runner(script: &str, first: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, body) in [
        ("tests/run-suites.sh", script),
        ("tests/first.sh", first),
        ("tests/ok.sh", "echo fine\n"),
        ("tools/ci-suites.py", "import sys\nif '--tier' in sys.argv: print('bash\\ttests/first.sh\\nbash\\ttests/ok.sh')\nif '--suite-timeout' in sys.argv: print(2)\n"),
    ] {
        write(&dir.path().join(path), body);
    }
    dir
}
fn run_unit(dir: &tempfile::TempDir) -> Run {
    run("bash")
        .args([dir.path().join("tests/run-suites.sh")])
        .args(["unit"])
}
/// The orphan keeps the output pipe the runner reads after its parent is gone.
const HANG: &str = "sleep 300 &\nsleep 300\n";

const RUNNER_CASES: &[Case] = &[
    ("the runner drops the host's settings", || {
        let dir = runner(
            text("tests/run-suites.sh"),
            "set -eu\ntest \"$MIOS_DRIFT_REQUIRE_TOOLS\" = 1\ntest \"$MIOS_RATCHET_BASE\" = base\n\
             test \"$MIOS_NATIVE_BIN_DIR\" = '/a catalog'\ntest \"${MIOS_PROFILE_ROLE-unset}\" = unset\n\
             test \"${MIOS_DRIFT_CHECK_SOFT-unset}\" = unset\n",
        );
        let out = run_unit(&dir)
            .env("MIOS_DRIFT_REQUIRE_TOOLS", "1")
            .env("MIOS_RATCHET_BASE", "base")
            .env("MIOS_NATIVE_BIN_DIR", "/a catalog")
            .env("MIOS_PROFILE_ROLE", "host-only")
            .env("MIOS_DRIFT_CHECK_SOFT", "1")
            .ok()?;
        has(&out, &["2 passed, 0 failed"])
    }),
    ("a suite that hangs fails by name", || {
        let done = run_unit(&runner(text("tests/run-suites.sh"), HANG)).done()?;
        assert_eq!(done.code, 1);
        has(
            &done.out,
            &[
                "[FAIL] tests/first.sh (timed out after 2s",
                "[ OK ] tests/ok.sh",
                "1 passed, 1 failed",
            ],
        )?;
        let limit = "timeout --kill-after=10s \"${SUITE_TIMEOUT}s\" ";
        has(text("tests/run-suites.sh"), &[limit])?;
        let unlimited = text("tests/run-suites.sh").replace(limit, "");
        let stuck = run_unit(&runner(&unlimited, HANG)).limit(5).done();
        assert!(stuck.is_err_and(|e| e.to_string().contains("still ran")));
        Ok(())
    }),
];

// ---- The shell of workflow steps ----

/// The `run: |` script of a named workflow step.
fn step(workflow: &str, name: &str) -> String {
    let body = text(workflow).split_once(&format!("      - name: {name}\n"));
    let body = body
        .unwrap_or_else(|| panic!("{workflow} has no step {name}"))
        .1;
    let script = body.split_once("        run: |\n").unwrap().1;
    let lines = script
        .lines()
        .take_while(|line| line.is_empty() || line.starts_with("          "));
    lines
        .map(|line| line.get(10..).unwrap_or("").to_owned() + "\n")
        .collect()
}
/// A stand-in program in sh.
fn sh(dir: &Path, name: &str, script: &str) -> PathBuf {
    stand_in(dir, name, &format!("#!/bin/sh\n{script}"))
}
/// Only this file supplies settings, whatever the machine has.
fn only_settings(mut run: Run, vendor: &Path) -> Run {
    for tier in [
        "VENDOR_TOML_D",
        "HOST_TOML",
        "HOST_TOML_D",
        "USER_TOML",
        "USER_TOML_D",
    ] {
        run = run.env(&format!("MIOS_{tier}"), "/nonexistent");
    }
    let run = run.env("MIOS_VENDOR_TOML", vendor);
    run.env("PYTHONDONTWRITEBYTECODE", "1")
}
fn bash(script: &str) -> Run {
    run("/bin/bash").args(["-c", script])
}

/// The self-tests of the drift gate have their own live step, after the gate itself.
fn negatives_step(workflow: &str, job: &str) -> Check {
    let json = run("python3")
        .args([
            "-c",
            "import json, sys, yaml; print(json.dumps(yaml.safe_load(sys.stdin), default=str))",
        ])
        .input(workflow)
        .ok()?;
    let workflow: serde_json::Value = serde_json::from_str(&json)?;
    let steps = workflow["jobs"][job]["steps"].as_array();
    let steps = steps.ok_or("no such job with a list of steps")?;
    let named = |name: &str| steps.iter().position(|step| step["name"] == name);
    let gate = named("Drift-gate tier").ok_or("no gate step")?;
    let own = named("Drift-gate negative self-tests").ok_or("no self-test step")?;
    let mut live = steps[own]["run"]
        .as_str()
        .unwrap_or("")
        .lines()
        .map(str::trim);
    if !live.any(|line| !line.starts_with('#') && line.contains("tests/drift-gate-negatives.sh")) {
        return Err("the self-test step runs something else".into());
    }
    if own < gate {
        Err("the self-tests run before the gate".into())
    } else {
        Ok(())
    }
}

const STEP_CASES: &[Case] = &[
    ("a failed exporter stops the toolchain step", || {
        let script = step(GITHUB, "Provision the analysis toolchain");
        let dir = tempfile::tempdir()?;
        let calls = dir.path().join("calls");
        sh(
            dir.path(),
            "dnf",
            &format!("echo \"$*\" >>'{}'\n", calls.display()),
        );
        sh(dir.path(), "python3", "case \"$*\" in\n*--dnf-repos) ;;\n*--dnf-options) echo '--setopt=vendor.excludepkgs=sdk*';;\n*--dnf-packages) echo compiler;;\n*--python-packages) echo pyflakes;;\n*'-m pip install'*) ;;\n*) exit 2;;\nesac\n");
        bash(&script).path_first(dir.path()).ok()?;
        assert_eq!(fs::read_to_string(&calls)?, "install -y --setopt=install_weak_deps=False --setopt=vendor.excludepkgs=sdk* compiler\n");
        fs::remove_file(&calls)?;
        sh(
            dir.path(),
            "python3",
            "echo 'exporter refused' >&2\nexit 2\n",
        );
        bash(&script)
            .path_first(dir.path())
            .refused("exporter refused")?;
        assert!(!calls.exists());
        Ok(())
    }),
    ("the smoke build needs image and cache", || {
        let script = step(GITHUB, "Smoke build");
        let dir = tempfile::tempdir()?;
        let calls = dir.path().join("calls");
        sh(
            dir.path(),
            "sudo",
            &format!("echo \"$*\" >'{}'\n", calls.display()),
        );
        let build = |cached: bool| {
            let run = bash(&script).dir(dir.path()).path_first(dir.path());
            if !cached {
                return run;
            }
            run.env("BAKE_CACHE_HOST", "/runner/bake")
                .env("BAKE_CACHE_MOUNT", "/var/tmp/bake")
        };
        let base = |body: &str| {
            sh(
                dir.path(),
                "usr/libexec/mios/mios-toml-get",
                &format!("{body}\n"),
            )
        };
        for broken in ["exit 7", "exit 0"] {
            base(broken);
            assert_ne!(build(true).done()?.code, 0, "{broken}");
            assert!(!calls.exists(), "{broken}");
        }
        base("echo example/base:stable");
        build(true).ok()?;
        has(
            &fs::read_to_string(&calls)?,
            &[
                "mios-build-driver --compose pair podman mios:smoke",
                "--volume /runner/bake:/var/tmp/bake:rw",
            ],
        )?;
        fs::remove_file(&calls)?;
        build(false).refused("BAKE_CACHE_HOST")?;
        assert!(!calls.exists());
        Ok(())
    }),
    ("a changed bake cache gets its own key", || {
        let script = step(GITHUB, "List what the bake cache holds");
        let dir = tempfile::tempdir()?;
        sh(dir.path(), "sudo", "exec \"$@\"\n");
        let (cache, output) = (dir.path().join("bake cache"), dir.path().join("output"));
        let pending = cache.join("lookingglass/.pending-cc.json");
        let list = |entries: &[&str], matched: &str| -> Result<(String, bool), Box<dyn Error>> {
            if cache.exists() {
                fs::remove_dir_all(&cache)?
            }
            entries
                .iter()
                .try_for_each(|entry| fs::create_dir_all(cache.join(entry)))?;
            write(&pending, "{}");
            write(&output, "");
            bash(&script)
                .path_first(dir.path())
                .env("BAKE_CACHE_HOST", &cache)
                .env("BAKE_CACHE_PREFIX", "s1-")
                .env("BAKE_CACHE_MATCHED", matched)
                .env("BAKE_CACHE_RUN", "77-2")
                .env("GITHUB_OUTPUT", &output)
                .ok()?;
            assert!(!pending.exists());
            let printed = fs::read_to_string(&output)?;
            let value = |key: &str| {
                printed
                    .lines()
                    .find_map(|line| line.strip_prefix(key))
                    .unwrap()
                    .to_owned()
            };
            Ok((value("key="), value("store=") == "true"))
        };
        let both = ["hyprland/aa", "lookingglass/bb"];
        let (key, store) = list(&both, "")?;
        let content = key
            .strip_suffix("-77-2")
            .ok_or("the key does not name the run")?
            .to_owned();
        assert!(store && content.starts_with("s1-"));
        #[rustfmt::skip]
        let rows = [
            // Restored unchanged, under a key with or without the run in it.
            (&both[..], content.clone(), false),
            (&both, format!("{content}-12-1"), false),
            (&both, format!("s1-{}-12-1", "0".repeat(32)), true),
            // Back to an earlier set.
            (&both[..1], format!("{content}-12-1"), true),
            (&[], String::new(), false),
        ];
        for (entries, matched, stored) in rows {
            assert_eq!(list(entries, &matched)?.1, stored, "{entries:?} {matched}");
        }
        Ok(())
    }),
    ("both workflows run the gate's self-tests", || {
        assert!(repo().join("tests/drift-gate-negatives.sh").is_file());
        if run("python3").args(["-c", "import yaml"]).done()?.code != 0 {
            return skip("python3 with yaml is missing");
        }
        let own = "      - name: Drift-gate negative self-tests\n";
        let call = "        run: bash ./tests/drift-gate-negatives.sh\n";
        let step = format!("{own}{call}");
        for (path, job) in [(GITHUB, "drift-gate"), (FORGEJO, "build")] {
            let good = text(path);
            negatives_step(good, job).map_err(|e| format!("{path}: {e}"))?;
            has(good, &[&step])?;
            let hollow = format!("{own}        run: true\n");
            let unquoted = format!("      - name: Note: tests\n        run: true\n{step}");
            for (from, to, why) in [
                (&step[..], "", "no self-test step"),
                (&step, &hollow, "runs something else"),
                (&step, &unquoted, "mapping values are not allowed here"),
                ("    steps:\n", "    steps: none\n    was:\n", "no such job"),
                ("\njobs:\n", "\njobs: none\nwas:\n", "no such job"),
            ] {
                let error = negatives_step(&good.replace(from, to), job).unwrap_err();
                has(&error.to_string(), &[why])?;
            }
        }
        Ok(())
    }),
    ("both workflows carry every gate step", || {
        let parity = |root: &Path| {
            native("mios-gate")
                .args(["check-ci-workflow-parity"])
                .env("MIOS_DRIFT_ROOT", root)
        };
        parity(repo()).ok()?;
        for (path, from, to, why) in [
            (
                FORGEJO,
                "- name: Rust format, lint and tests",
                "- name: renamed",
                "Rust format, lint and tests",
            ),
            (
                GITHUB,
                "cargo clippy",
                "true",
                "no longer runs 'cargo clippy'",
            ),
        ] {
            let tree = tree(&[SSOT, GITHUB, FORGEJO]);
            has(text(path), &[from])?;
            write(&tree.path().join(path), &text(path).replace(from, to));
            parity(tree.path()).refused(why)?;
        }
        has(
            text("automation/98-drift-checks.sh"),
            &["\n    _run_check check_ci_workflow_parity\n"],
        )?;
        has(
            text("tests/drift-gate-negatives.sh"),
            &["_run_test test_ci_workflow_parity\n"],
        )
    }),
    ("gate-rust runs five cargo checks twice", || {
        // The recipe is one shell command, so it runs here without just.
        let recipe = |name: &str| -> Option<String> {
            let body = text("Justfile")
                .split_once(&format!("\n{name}:"))?
                .1
                .split_once('\n')?
                .1;
            Some(
                body.lines()
                    .take_while(|line| line.starts_with([' ', '\t']))
                    .map(|line| format!("{line}\n"))
                    .collect(),
            )
        };
        has(
            &recipe("drift-gate").ok_or("no drift-gate recipe")?,
            &["just gate-rust\n"],
        )?;
        let script = recipe("gate-rust").ok_or("no gate-rust recipe")?;
        let script = script.trim_start().strip_prefix('@').unwrap();
        let (none, dir) = (tempfile::tempdir()?, tempfile::tempdir()?);
        let bare = || bash(script).env("PATH", none.path());
        has(&bare().ok()?, &["SKIP: cargo absent"])?;
        bare()
            .env("MIOS_DRIFT_REQUIRE_TOOLS", "1")
            .refused("cargo absent")?;

        let cargo = |fail: &str| {
            sh(
                dir.path(),
                "cargo",
                &format!("echo \"cargo in $PWD: $*\"\n[ \"$1\" != '{fail}' ]\n"),
            )
        };
        cargo("none");
        let out = bash(script).path_first(dir.path()).ok()?;
        for workspace in ["src/mios-rs: ", "tools/native: "] {
            let ran: String = out
                .lines()
                .filter_map(|line| line.split_once(workspace))
                .map(|(_, rest)| format!("{rest}\n"))
                .collect();
            has(
                &ran,
                &[
                    "fmt --all --check\n",
                    "clippy --workspace",
                    "--all-targets --locked -- -D warnings\n",
                    "test --workspace",
                    "--locked\n",
                    "deny check\n",
                    "audit\n",
                ],
            )?;
        }
        for gate in ["fmt", "clippy", "test"] {
            cargo(gate);
            assert_ne!(
                bash(script).path_first(dir.path()).done()?.code,
                0,
                "{gate}"
            );
        }
        Ok(())
    }),
];

// ---- Built programs the scripts start ----

const NATIVE_CASES: &[Case] = &[
    ("sync-generated starts the built mios-gen", || {
        let dir = tempfile::tempdir()?;
        let (root, bins) = (dir.path(), dir.path().join("native tools"));
        // The script refuses any MIOS_* setting but its own, so none of the caller's may stay.
        let sync = |settings: &[(&str, &Path)]| {
            let run = run("env").args([
                "-u",
                "MIOS_MIOSD_BIN",
                "-u",
                "MIOS_NATIVE_BIN_DIR",
                "-u",
                "MIOS_TOML_GET",
            ]);
            let settings = settings
                .iter()
                .map(|(name, value)| format!("{name}={}", value.display()));
            let path = format!("PATH={}:/usr/bin:/bin", bins.display());
            run.args(settings)
                .args([path])
                .args(["bash", "tools/sync-generated.sh"])
                .env("MIOS_ROOT", root)
        };
        let named = [("MIOS_NATIVE_BIN_DIR", bins.as_path())];
        const MISSING: &str = "required native tool mios-gen is missing";
        fs::create_dir(&bins)?;
        sync(&named).refused(MISSING)?;
        sh(&bins, "mios-gen.exe", "echo windows\n");
        assert_eq!(sync(&named).done()?.out, "");
        let gen = sh(&bins, "mios-gen", "printf '%s\\n' \"$@\"\n");
        let want = format!("sync\n--root\n{}\n", root.display());
        assert_eq!(sync(&[]).ok()?, want);
        assert_eq!(sync(&named).ok()?, want);
        sync(&[("MIOS_THEME", root)]).refused("capture environment is not clean")?;
        fs::set_permissions(&gen, fs::Permissions::from_mode(0o644))?;
        let done = sync(&named).done()?;
        assert!(
            done.code != 0 && done.out.is_empty() && done.err.contains(MISSING),
            "{done:?}"
        );
        Ok(())
    }),
    ("the native build sets up rustup first", || {
        let dir = tempfile::tempdir()?;
        let (bins, log) = (dir.path().join("bin"), dir.path().join("log"));
        let script = dir.path().join("source/automation/55-native-build.sh");
        write(&script, text("automation/55-native-build.sh"));
        write(&dir.path().join("source/src/mios-rs/Cargo.toml"), "");
        fs::create_dir(&bins)?;
        for tool in ["dirname", "sed", "mkdir", "cp", "chmod"] {
            let found = ["/usr/bin", "/bin"]
                .map(|at| Path::new(at).join(tool))
                .into_iter()
                .find(|p| p.exists());
            symlink(found.ok_or(tool)?, bins.join(tool))?;
        }
        let driver = sh(
            dir.path(),
            "driver",
            "command -v rustup >/dev/null || exit 9\necho \"$1\" >>\"$LOG\"\n",
        );
        sh(&bins, "rustc", "echo 'host: fixture'\n");
        sh(&bins, "cargo", "while [ \"$1\" != --target-dir ]; do shift; done\nmkdir -p \"$2/fixture/release\"\ncp \"$DRIVER\" \"$2/fixture/release/miosd\"\n");
        sh(&bins, "rustup-init", "[ \"$FAIL\" = 1 ] && exit 7\nmkdir -p \"$CARGO_HOME/bin\"\nprintf '#!/bin/sh\\n' >\"$CARGO_HOME/bin/rustup\"\nchmod +x \"$CARGO_HOME/bin/rustup\"\necho rustup >>\"$LOG\"\n");
        let build = |fail: &str| {
            run("/bin/bash")
                .args([&script])
                .env("PATH", &bins)
                .env("DRIVER", &driver)
                .env("LOG", &log)
                .env("FAIL", fail)
                .env("SOURCE_DATE_EPOCH", "1")
                .env("CARGO_HOME", dir.path().join("cargo home"))
                .env("CARGO_TARGET_DIR", dir.path().join("a target"))
                .env("MIOS_NATIVE_INSTALL_ROOT", dir.path().join("installed"))
        };
        assert_eq!(build("1").done()?.code, 7);
        assert!(!log.exists());
        build("0").ok()?;
        assert_eq!(fs::read_to_string(&log)?, "rustup\nnative-build\n");
        Ok(())
    }),
    ("a resolver that refuses has no substitute", || {
        let dir = tempfile::tempdir()?;
        sh(
            dir.path(),
            "mios-resolver",
            "echo 'planted refusal' >&2\nexit 9\n",
        );
        sh(dir.path(), "miosd", "touch \"$FALLBACK\"\n");
        let fallback = dir.path().join("fallback");
        bash("source usr/lib/mios/userenv.sh")
            .path_first(dir.path())
            .env("MIOS_ROOT", dir.path())
            .env("FALLBACK", &fallback)
            .refused("planted refusal")?;
        assert!(!fallback.exists());
        Ok(())
    }),
    ("both resolvers read old variable names alike", || {
        const PORT: &str = "[ports]\nagent_pipe = 8700\n[identity]\nusername = 'mios'\n";
        const NESTED: &str = "[llamacpp]\ncpu_node_threads = 14\n[llamacpp.light_runtime]\ndropin = '/etc/fixture.conf'\n[llamacpp.light_backends.cpu]\ndevice = 'none'\n[llamacpp.light_backends.vulkan]\ndevice = 'Vulkan0'\n";
        const SIGNS: &str = "[llamacpp.light-backends]\n'vulkan/device' = 'Vulkan1'\n[paths.'asset@name']\nvalue = 'v'\n";
        const SHARED: &str = "[identity]\nfullname = 'one'\n[user]\nname = 'two'\n[image.sidecars]\nk3s = 'example/k3s:v1'\n";
        // (settings, environment, what it exports or the refusal's texts)
        type Row<'a> = (
            &'a str,
            &'a [(&'a str, &'a str)],
            Result<&'a [(&'a str, &'a str)], &'a [&'a str]>,
        );
        let conflict = &[
            ("MIOS_PORT_AGENT_PIPE", "9100"),
            ("MIOS_USER", "secret-one"),
            ("MIOS_DEFAULT_USER", "secret-two"),
            ("MIOS_IDENTITY_USERNAME", "canonical"),
        ];
        #[rustfmt::skip]
        let rows: [Row; 7] = [
            (PORT, &conflict[..1], Ok(&[("MIOS_PORTS_AGENT_PIPE", "9100"), ("MIOS_PORT_AGENT_PIPE", "9100"), ("MIOS_AGENT_PIPE_PORT", "9100")])),
            (PORT, &conflict[..3], Err(&["MIOS_USER"])),
            (PORT, conflict, Ok(&[("MIOS_IDENTITY_USERNAME", "canonical")])),
            // A name two settings share, or that carries only an image's tag, sets neither.
            (SHARED, &[("MIOS_USER_FULLNAME", "x"), ("MIOS_K3S_VERSION", "v9")], Ok(&[("MIOS_IDENTITY_FULLNAME", "one"), ("MIOS_IMAGE_SIDECARS_K3S", "example/k3s:v1")])),
            (NESTED, &[], Ok(&[("MIOS_LLAMACPP_LIGHT_RUNTIME_DROPIN", "/etc/fixture.conf"), ("MIOS_LLAMACPP_LIGHT_BACKENDS_VULKAN_DEVICE", "Vulkan0"), ("MIOS_CPU_NODE_THREADS", "14")])),
            (SIGNS, &[], Ok(&[("MIOS_LLAMACPP_LIGHT_BACKENDS_VULKAN_DEVICE", "Vulkan1"), ("MIOS_PATHS_ASSET_NAME_VALUE", "v")])),
            ("[a]\nx_y = 1\n[a.x]\ny = 2\n", &[], Err(&["MIOS_A_X_Y"])),
        ];
        let name = regex::Regex::new("^[A-Z_][A-Z0-9_]*$")?;
        for (settings, environment, want) in rows {
            let dir = tempfile::tempdir()?;
            write(&dir.path().join(SSOT), settings);
            for program in [
                run("python3").args(["usr/lib/mios/mios_toml.py", "--emit=json"]),
                native("mios-resolver").args(["--emit=json"]),
            ] {
                let program = program.env("MIOS_ROOT", dir.path());
                let mut program = only_settings(program, &dir.path().join(SSOT));
                for (key, value) in environment {
                    program = program.env(key, value);
                }
                let done = program.done()?;
                match want {
                    Ok(exports) => {
                        assert_eq!(done.code, 0, "{}", done.err);
                        let got: serde_json::Value = serde_json::from_str(&done.out)?;
                        let got = got.get("exports").unwrap_or(&got).as_object().unwrap();
                        for (key, value) in exports {
                            assert_eq!(
                                got.get(*key).and_then(|v| v.as_str()),
                                Some(*value),
                                "{key}"
                            );
                        }
                        // A table is no value, and every name is one a shell can export.
                        assert!(
                            !got.contains_key("MIOS_LLAMACPP_LIGHT_RUNTIME")
                                && !got.contains_key("MIOS_LLAMACPP_LIGHT_BACKENDS")
                        );
                        assert!(got.keys().all(|key| name.is_match(key)), "{:?}", got.keys());
                    }
                    Err(whys) => {
                        assert_ne!(done.code, 0, "accepted {environment:?} in {settings}");
                        has(&done.err, whys)?;
                        lacks(&(done.out + &done.err), &["secret-one", "secret-two"])?;
                    }
                }
            }
        }
        Ok(())
    }),
    ("a refused old name changes no setting", || {
        run("python3").args(["-c", REFUSED_OVERLAY]).ok()?;
        Ok(())
    }),
];

/// The resolver as a library: good names overlay the settings, a conflict leaves them as they were.
const REFUSED_OVERLAY: &str = r#"
import copy, sys
sys.path.insert(0, "usr/lib/mios")
import mios_toml
data = {"ports": {"agent_pipe": 8700}, "identity": {"username": "mios"}, "env": {"KEPT": "1"}}
original = copy.deepcopy(data)
env = {"MIOS_PORT_AGENT_PIPE": "9100", "MIOS_USER": "one", "MIOS_DEFAULT_USER": "two"}
try:
    mios_toml.overlay_inputs(data, env.get)
    sys.exit("the conflict was accepted")
except ValueError as why:
    assert "MIOS_USER" in str(why), why
assert data == original, data
del env["MIOS_DEFAULT_USER"]
mios_toml.overlay_inputs(data, env.get)
assert data["env"]["MIOS_PORTS_AGENT_PIPE"] == "9100", data
assert data["env"]["MIOS_IDENTITY_USERNAME"] == "one", data
"#;

// ---- The Portal build's containers, with a stand-in for sudo that logs what it is asked ----

/// The real registry program, told how many CPUs this machine has.
const PINNED: &str = r#"
import importlib.util, sys
from fractions import Fraction
if sys.argv[1:] == ["--fedora-image"]:
    print("example/ci:1")
else:
    spec = importlib.util.spec_from_file_location("ci_suites", "REPO/tools/ci-suites.py")
    tool = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(tool)
    tool._effective_cpu_capacity = lambda: Fraction("CPUS")
    sys.exit(tool.main(sys.argv[1:]))
"#;

struct Portal {
    helper: String,
    minimum: &'static str,
    requested: &'static str,
    cpus: &'static str,
    /// The podman verb that fails, and with which code.
    fails: (&'static str, i32),
    packages: &'static str,
    taken: bool,
}
/// The Portal fixture with these changes.
fn portal(change: impl FnOnce(&mut Portal)) -> Portal {
    let mut portal = Portal {
        helper: text(RUNTIME).into(),
        minimum: "4",
        requested: "4",
        cpus: "4",
        fails: ("none", 0),
        packages: "\"python3\", \"python3-pillow\"",
        taken: false,
    };
    change(&mut portal);
    portal
}
struct Ran {
    done: Done,
    calls: Vec<Vec<String>>,
    dir: tempfile::TempDir,
}

impl Portal {
    /// Runs a script with $1 the checkout, $2 the build state, $3 a downloaded artifact.
    fn run(&self, script: &str) -> Result<Ran, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let (root, log) = (dir.path().join("source tree"), dir.path().join("log"));
        let minimum = match self.minimum {
            "" => String::new(),
            cpus => format!("minimum_cpus = {cpus}"),
        };
        let ssot = format!(
            "[bootstrap.dev_vm]\n{}\n[packages.devcontainer]\npkgs = [\"podman\"]\n[desktop.portal.builder]\npackages = [{}]\nscope_memory_max = \"2G\"\n\
             containerfile_dir = \"/usr/share/mios/portal-build\"\nproduct_tree = \"/src/mios-portal\"\n",
            minimum, self.packages
        );
        let pinned = PINNED
            .replace("REPO", &repo().display().to_string())
            .replace("CPUS", self.cpus);
        for (path, body) in [
            (SSOT, ssot.as_str()),
            ("tools/ci-suites.py", &pinned),
            (RUNTIME, &self.helper),
            ("icon.svg", "<svg/>"),
        ] {
            write(&root.join(path), body);
        }
        // The quoting is the program's: an odd value must reach the check, not the shell.
        let config = format!(
            "#!/bin/sh\ncat <<'E'\nPB_ICON_SRC=/icon.svg\nPB_SCOPE_MEM=2G\nPB_CPUS='{}'\nE\n",
            self.requested
        );
        stand_in(&root, "usr/libexec/mios/mios-portal-build", &config);
        let miosd = stand_in(dir.path(), "miosd", "#!/bin/sh\necho mios-portal-tree\n");
        let (verb, code) = self.fails;
        let sudo = format!("#!/bin/bash\nprintf '%s\\x1f' \"$@\" >>'{0}'; printf '\\x1e' >>'{0}'\n[ \"$1 $2\" != 'podman {verb}' ] || exit {code}\n", log.display());
        stand_in(&dir.path().join("bin"), "sudo", &sudo);
        fs::create_dir(dir.path().join("artifact"))?;
        if self.taken {
            write(&dir.path().join("state/owner"), "theirs");
        }
        let done = bash(script)
            .args(["ci"])
            .args([
                &root,
                &dir.path().join("state"),
                &dir.path().join("artifact"),
            ])
            .dir(&root)
            .path_first(&dir.path().join("bin"))
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("MIOS_MIOSD_BIN", miosd)
            .done()?;
        let calls = fs::read_to_string(&log).unwrap_or_default();
        let words = |call: &str| call.split_terminator('\x1f').map(String::from).collect();
        let calls = calls.split_terminator('\x1e').map(words).collect();
        Ok(Ran { done, calls, dir })
    }
}
impl Ran {
    fn call(&self, start: &str) -> Option<&Vec<String>> {
        self.calls
            .iter()
            .find(|call| call.join(" ").starts_with(start))
    }
    fn refused_before_start(&self, why: &str) -> Check {
        assert_ne!(self.done.code, 0, "accepted, expected: {why}");
        assert!(self.calls.is_empty(), "{:?}", self.calls);
        has(&self.done.err, &[why])
    }
}
fn after<'a>(call: &'a [String], option: &str) -> Vec<&'a str> {
    call.windows(2)
        .filter(|pair| pair[0] == option)
        .map(|pair| pair[1].as_str())
        .collect()
}

const BUILD: &str = ". tools/lib/ci-runtime.sh; mios_ci_build_portal \"$1\" \"$2\"";
const VERIFY: &str = ". tools/lib/ci-runtime.sh; mios_ci_verify_portal \"$1\" \"$3\"";
const STORAGE: &str = ". tools/lib/ci-runtime.sh; mios_ci_prepare_storage \"$1\"";
const MIOSD: &str = "/miosd:/usr/bin/miosd:ro";
const OVERRIDE: &str = "CONTAINERS_CONF_OVERRIDE=/var/lib/mios-build/containers.conf";

/// What would stop a nested build in the container the helper started.
fn nested_build_problem(ran: &Ran) -> Option<&'static str> {
    let (run, exec) = (ran.call("podman run")?, ran.call("podman exec")?);
    let state = fs::canonicalize(ran.dir.path().join("state")).unwrap();
    let mounted = |at: &str| {
        after(run, "-v")
            .into_iter()
            .find_map(|mount| mount.strip_suffix(at).map(Path::new))
    };
    let on_disk = mounted(":/var/tmp:rw").is_some_and(|temp| {
        temp.parent() == Some(&state)
            && fs::metadata(temp).unwrap().permissions().mode() & 0o7777 == 0o1777
    });
    if !on_disk {
        return Some("an overlay over an overlay");
    }
    let config =
        fs::read_to_string(mounted(":/var/lib/mios-build:rw")?.join("containers.conf")).unwrap();
    let config: toml::Table = config.parse().unwrap();
    let set = |table: &str, key: &str| {
        exec.contains(&OVERRIDE.to_owned())
            .then(|| config.get(table)?.get(key)?.as_str())
            .flatten()
    };
    if set("engine", "cgroup_manager") != Some("cgroupfs") {
        return Some("no systemd bus");
    }
    (set("containers", "netns") != Some("host")).then_some("no name resolution")
}

/// The Portal server the build starts, with a stand-in for the build itself.
fn smoke_backend(host: &str, port: u16, exit: &str) -> Result<(Done, bool), Box<dyn Error>> {
    let script = text(RUNTIME)
        .split_once("<<\"MIOS_PORTAL_RUNTIME\"\n")
        .unwrap()
        .1;
    let script = script.split_once("\nMIOS_PORTAL_RUNTIME\n").unwrap().0;
    let dir = tempfile::tempdir()?;
    let ran = dir.path().join("ran");
    let config = dir.path().join("mios.toml");
    // Nothing listens on the database's port, so the settings come from this file.
    write(
        &config,
        "[portal]\nrequire_login = true\n[ports]\nagent_pipe = 8700\npgvector = 1\n[ci]\nsuite_timeout_s = 20\n",
    );
    let build = stand_in(
        dir.path(),
        "build",
        r#"#!/bin/bash
set -euo pipefail
get() { curl -sS --noproxy '*' --max-time 5 "$@"; }
page="$(get -L -w '%{http_code} %{url_effective}' "$1")"
[[ "$page" == *"200 ${1}login" && "$page" == *'method="POST" action="/portal/login"'* ]]
[[ "$(get -f "${1}portal/icon.svg")" == *'<svg'* ]]
[[ "$(get -o /dev/null -w '%{http_code}' "${1}portal/stats")" == 401 ]]
touch "$2"
exit "$3"
"#,
    );
    let url = format!("http://{host}:{port}/");
    let run = run("python3")
        .args(["-c", script, &url])
        .args([
            &dir.path().join("a lock"),
            &build,
            Path::new(&url),
            &ran,
            Path::new(exit),
        ])
        .env("PYTHONPATH", "usr/lib/mios/agent-pipe:usr/lib/mios")
        .env("MIOS_TOML_ROOT", repo())
        // The backend talks to itself, whatever proxy the runner uses.
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9");
    Ok((only_settings(run, &config).done()?, ran.exists()))
}

const PORTAL_CASES: &[Case] = &[
    ("the Portal build is one bounded container", || {
        let ran = portal(|_| {}).run(BUILD)?;
        assert_eq!(ran.done.code, 0, "{}", ran.done.err);
        assert_eq!(nested_build_problem(&ran), None);
        let (run, exec) = (
            ran.call("podman run").unwrap(),
            ran.call("podman exec").unwrap(),
        );
        for (option, value) in [
            ("--memory", "2G"),
            ("--memory-swap", "2G"),
            ("--cpus", "4"),
            ("--user", "0:0"),
        ] {
            assert_eq!(after(run, option), [value], "{option}");
        }
        assert!(ran.call("podman rm").is_some() && ran.call("chown").is_some());
        // The staging tool is a link to miosd, so the container gets that program.
        assert!(after(run, "-v").iter().any(|mount| mount.ends_with(MIOSD)));
        has(
            exec.last().unwrap(),
            &["./tools/lib/miosd.sh mios-portal-tree stage-run "],
        )?;
        // The nested settings stay inside that one command; the host's files are not touched.
        assert!(exec.contains(&OVERRIDE.to_owned()) && !run.contains(&OVERRIDE.to_owned()));
        assert!(!run
            .iter()
            .any(|word| ["--network", "--net", "--dns"].contains(&word.as_str())));
        let all = ran.calls.concat().join(" ");
        lacks(&all, &["/etc/containers", "/etc/resolv.conf"])
    }),
    ("each nested Portal setting is needed", || {
        #[rustfmt::skip]
        let rows = [
            ("-v \"$state/tmp:/var/tmp:rw\" ", "", "an overlay over an overlay"),
            ("-e CONTAINERS_CONF_OVERRIDE=/var/lib/mios-build/containers.conf ", "", "no systemd bus"),
            ("cgroup_manager = \"cgroupfs\"", "cgroup_manager = \"systemd\"", "no systemd bus"),
            ("'netns = \"host\"'", "", "no name resolution"),
            ("netns = \"host\"", "netns = \"private\"", "no name resolution"),
        ];
        for (from, to, problem) in rows {
            assert_eq!(text(RUNTIME).matches(from).count(), 1, "{from}");
            let helper = text(RUNTIME).replace(from, to);
            let ran = portal(|p| p.helper = helper).run(BUILD)?;
            assert_eq!(nested_build_problem(&ran), Some(problem), "{from}");
        }
        Ok(())
    }),
    ("a failed Portal build removes its container", || {
        let ran = portal(|p| p.fails = ("exec", 43)).run(BUILD)?;
        assert_eq!(ran.done.code, 43);
        assert!(ran.call("podman rm").is_some() && ran.call("chown").is_none());
        let ran = portal(|p| p.taken = true).run(BUILD)?;
        ran.refused_before_start("Portal build state already exists")?;
        assert_eq!(
            fs::read_to_string(ran.dir.path().join("state/owner"))?,
            "theirs"
        );
        Ok(())
    }),
    ("too few CPUs are refused before any start", || {
        const FLOOR: &str = "minimum_cpus must be an integer of at least four";
        const HOST: &str = "effective host CPU capacity";
        const REJECTED: &str = "CPU admission rejected";
        #[rustfmt::skip]
        let rows = [
            ("4", "2", "8", "below required minimum 4"),
            ("4", "4", "2", HOST),
            ("4", "4", "3", HOST),
            ("4", "4", "3999/1000", HOST),
            ("", "4", "4", FLOOR),
            ("true", "4", "4", FLOOR),
            ("\"4\"", "4", "4", FLOOR),
            ("3", "4", "4", FLOOR),
            ("4.5", "4", "4", FLOOR),
            ("\"four\"", "4", "4", FLOOR),
            ("4", "3.999", "4", REJECTED),
            ("4", "nan", "4", REJECTED),
            ("4", "-4", "4", REJECTED),
            ("4", "4;not-a-command", "4", REJECTED),
            ("4", "", "4", REJECTED),
        ];
        for (minimum, requested, cpus, why) in rows {
            let ran = portal(|p| {
                p.minimum = minimum;
                p.requested = requested;
                p.cpus = cpus;
            })
            .run(BUILD)?;
            ran.refused_before_start(why)?;
            assert!(!ran.dir.path().join("state").exists());
        }
        for (minimum, requested, cpus) in [("6", "6", "8"), ("4", "4.0", "4")] {
            let ran = portal(|p| {
                p.minimum = minimum;
                p.requested = requested;
                p.cpus = cpus;
            })
            .run(BUILD)?;
            assert_eq!(ran.done.code, 0, "{}", ran.done.err);
            let run = ran.call("podman run").unwrap();
            assert_eq!(
                [
                    after(run, "--cpus"),
                    after(run, "--memory"),
                    after(run, "--memory-swap")
                ],
                [[requested], ["2G"], ["2G"]]
            );
        }
        Ok(())
    }),
    ("CPUs are checked before storage is reset", || {
        let small = portal(|p| p.cpus = "3");
        small
            .run(STORAGE)?
            .refused_before_start("effective host CPU capacity")?;
        let ran = portal(|_| {}).run(STORAGE)?;
        assert_eq!(ran.done.code, 0, "{}", ran.done.err);
        has(&ran.done.out, &["requested=host-only"])?;
        assert!(ran.call("podman system reset").is_some());
        let admit = step(FORGEJO, "Admit runner CPU capacity");
        small
            .run(&admit)?
            .refused_before_start("effective host CPU capacity")?;
        let ran = portal(|_| {}).run(&admit)?;
        assert_eq!((ran.done.code, ran.calls.len()), (0, 0), "{}", ran.done.err);
        Ok(())
    }),
    ("a downloaded Portal is verified in its image", || {
        let ran = portal(|_| {}).run(VERIFY)?;
        assert_eq!(ran.done.code, 0, "{}", ran.done.err);
        let run = ran.call("podman run --rm").unwrap();
        // A fixed name collided with containers left behind.
        assert!(after(run, "--name")[0].starts_with("podman-MiOS-DEV-portal-verify-"));
        assert_eq!(
            [after(run, "--cpus"), after(run, "--memory")],
            [["4"], ["2G"]]
        );
        let mounts = after(run, "-v");
        assert!(
            mounts.len() == 3
                && mounts[0].ends_with(":/ctx:ro")
                && mounts[1].ends_with(":/run/mios-portal:ro")
                && mounts[2].ends_with(MIOSD),
            "{mounts:?}"
        );
        for word in [
            "example/ci:1",
            "MIOS_PORTAL_VERIFY_PACKAGES=python3 python3-pillow",
            "MIOS_HOST_TOML=/nonexistent",
            "MIOS_USER_TOML=/nonexistent",
        ] {
            assert!(run.iter().any(|given| given == word), "{word}");
        }
        let (install, verify) = run.last().unwrap().split_once("exec ").unwrap();
        has(install, &["dnf install"])?;
        has(
            verify,
            &["./tools/lib/miosd.sh mios-portal-tree verify-run --run /run/mios-portal"],
        )?;
        assert_eq!(portal(|p| p.fails = ("run", 42)).run(VERIFY)?.done.code, 42);
        for (broken, why) in [
            (portal(|p| p.packages = "\"python3\""), "must declare"),
            (portal(|p| p.minimum = "3"), "at least four"),
            (portal(|p| p.cpus = "2"), "effective host CPU capacity"),
        ] {
            broken.run(VERIFY)?.refused_before_start(why)?;
        }
        Ok(())
    }),
    ("the Portal's tools come from a miosd that has them", || {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("source tree");
        let built = "src/mios-rs/target/$(uname -m)-unknown-linux-musl/release/miosd";
        let cargo = format!("#!/bin/bash\necho \"cargo $*\" >>\"$LOG\"\n[ -z \"$BROKEN\" ] || exit 9\nmkdir -p \"{0}\"; rmdir \"{0}\"\nprintf '#!/bin/sh\\necho mios-portal-tree\\n' >\"{0}\"; chmod +x \"{0}\"\n", built);
        stand_in(dir.path(), "bin/cargo", &cargo);
        stand_in(dir.path(), "bin/rustup", "#!/bin/sh\nexit 0\n");
        let old = stand_in(dir.path(), "old/miosd", "#!/bin/sh\necho mios-toml-get\n");
        let new = stand_in(
            dir.path(),
            "new/miosd",
            "#!/bin/sh\necho mios-portal-tree\n",
        );
        fs::create_dir(&root)?;
        let log = dir.path().join("log");
        let ask = |given: &Path, broken: &str| {
            // An installed miosd would answer before the build.
            let script = text(RUNTIME).replace(" /usr/bin/miosd; do", "; do");
            bash(&format!(
                "set -euo pipefail\n{script}\nmios_ci_miosd \"$1\""
            ))
            .args(["ci".as_ref(), root.as_os_str()])
            .path_first(&dir.path().join("bin"))
            .env("MIOS_MIOSD_BIN", given)
            .env("LOG", &log)
            .env("BROKEN", broken)
        };
        let real = |path: &Path| fs::canonicalize(path).map(|p| format!("{}\n", p.display()));
        assert_eq!(ask(&new, "").ok()?, real(&new)?);
        assert!(!log.exists());
        ask(&old, "1").refused("it did not build")?;
        let made = ask(&old, "").ok()?;
        assert!(
            made.ends_with("-musl/release/miosd\n") && made.contains("source tree"),
            "{made}"
        );
        let asked = fs::read_to_string(&log)?;
        has(&asked, &["build --locked --release", "-p miosd"])?;
        // What it built is used again.
        assert_eq!(ask(&old, "1").ok()?, made);
        Ok(())
    }),
    ("every job that downloads the Portal verifies it", || {
        let workflow = text(GITHUB);
        let count = |name: &str| workflow.matches(&format!("      - name: {name}\n")).count();
        let verify = "      - name: Verify the downloaded Portal artifact against this source\n";
        assert_eq!(count("Download the verified Portal build context"), 4);
        assert_eq!(workflow.matches(verify).count(), 4);
        for block in workflow.split(verify).skip(1) {
            let block = block.split("      - ").next().unwrap();
            has(
                block,
                &[
                    "source tools/lib/ci-runtime.sh",
                    "mios_ci_verify_portal . .staged-portal",
                ],
            )?;
            lacks(block, &["/usr/bin/python3"])?;
        }
        lacks(workflow, &["python3-pil\n"])
    }),
    ("the Portal smoke serves the real pages", || {
        if run("python3")
            .args(["-c", "import fastapi, httpx, uvicorn"])
            .done()?
            .code
            != 0
            || !installed("curl")
        {
            return skip("python3 with fastapi, httpx and uvicorn, or curl, is missing");
        }
        for exit in ["0", "43"] {
            let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
            let (done, ran) = smoke_backend("localhost", port, exit)?;
            assert!(ran && done.code.to_string() == exit, "{done:?}");
            has(
                &done.out,
                &[&format!(
                    "Portal smoke backend ready at http://localhost:{port}/"
                )],
            )?;
            assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
        }
        // A port in use is its owner's, and an address elsewhere is nobody's to serve.
        let owner = TcpListener::bind("127.0.0.1:0")?;
        let (done, ran) = smoke_backend("localhost", owner.local_addr()?.port(), "0")?;
        assert!(!ran && done.code != 0);
        lacks(&done.out, &["Portal smoke backend ready"])?;
        TcpStream::connect(owner.local_addr()?)?;
        let (done, ran) = smoke_backend("example.invalid", 43210, "0")?;
        assert!(!ran && done.code != 0);
        has(&done.err, &["configured localhost HTTP endpoint"])
    }),
];

#[test]
fn suites() {
    table(
        &[
            REGISTRY_CASES,
            CAPACITY_CASES,
            RUNNER_CASES,
            STEP_CASES,
            NATIVE_CASES,
            PORTAL_CASES,
        ]
        .concat(),
    );
}
