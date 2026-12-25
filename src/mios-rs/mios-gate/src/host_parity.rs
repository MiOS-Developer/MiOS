// AI-hint: Checks declared and tracked generator sources for non-portable fnmatch usage; unreadable inputs fail.
// AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh

use crate::Report;
use std::collections::BTreeSet;
use std::path::{Component, Path};
use std::process::Command;

const CHECK: &str = "generator-host-parity";

fn inspect(root: &Path) -> Result<Report, String> {
    let policy = mios_resolver::resolve_projection(root).map_err(|e| e.to_string())?;
    let surfaces = policy
        .get("laws")
        .and_then(|v| v.get("projection_registry"))
        .and_then(|v| v.get("surfaces"))
        .and_then(|v| v.as_array())
        .filter(|v| !v.is_empty())
        .ok_or("SSOT projection registry surfaces are absent or empty")?;
    let mut sources = BTreeSet::new();
    for (index, surface) in surfaces.iter().enumerate() {
        let generator = surface
            .get("generator")
            .and_then(|v| v.as_str())
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| format!("projection registry surface {index} has no generator"))?;
        if !Path::new(generator)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(format!(
                "generator path must stay inside the tree: {generator}"
            ));
        }
        sources.insert(generator.to_string());
    }
    if !root.join(".git").exists() {
        return Err("cannot enumerate tracked generators: .git is absent".to_string());
    }
    let listed = Command::new("git")
        .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap_or(root))
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "--", "tools", "automation", "usr/libexec"])
        .output()
        .map_err(|e| format!("cannot enumerate tracked generators: {e}"))?;
    if !listed.status.success() {
        return Err(format!(
            "cannot enumerate tracked generators: {}",
            String::from_utf8_lossy(&listed.stderr).trim()
        ));
    }
    let listed = String::from_utf8(listed.stdout)
        .map_err(|e| format!("tracked generator paths are not UTF-8: {e}"))?;
    for path in listed.split('\0').filter(|path| !path.is_empty()) {
        let name = path.rsplit('/').next().unwrap_or(path);
        if name.starts_with("generate-")
            || name.starts_with("render-")
            || matches!(
                name,
                "mios-manual" | "mios-version-lint" | "mios_var_closure.py"
            )
        {
            sources.insert(path.to_string());
        }
    }
    let mut findings = Vec::new();
    for source in &sources {
        let path = root.join(source);
        // A ported generator is a link to a MiOS program: its source is the module there.
        let text = match crate::port::support::ported_source(root, &path) {
            Some(ported) => ported,
            None => std::fs::read_to_string(&path)
                .map_err(|e| format!("cannot read generator {source}: {e}"))?,
        };
        if text.contains("fnmatch.fnmatch(") {
            findings.push(format!(
                "{source} uses non-portable fnmatch.fnmatch instead of fnmatchcase"
            ));
        }
    }
    Ok(Report {
        check: CHECK.into(),
        ok: findings.is_empty(),
        could_not_run: None,
        summary: format!(
            "{} declared/discovered generator sources free of the non-portable fnmatch.fnmatch idiom",
            sources.len()
        ),
        findings,
    })
}

pub fn check(root: &Path) -> Report {
    inspect(root).unwrap_or_else(|error| Report {
        check: CHECK.into(),
        ok: false,
        could_not_run: Some(error),
        summary: String::new(),
        findings: Vec::new(),
    })
}

pub const FHS_CHECK: &str = "root-fhs-overlay";

pub const REQUIRED_FHS_DIRS: [&str; 18] = [
    "bin", "dev", "etc", "home", "lib", "lib64", "media", "mnt", "opt", "proc", "root", "run",
    "sbin", "srv", "sys", "tmp", "usr", "var",
];

pub const WINDOWS_HOST_NAMESPACES: [&str; 14] = [
    "Windows",
    "Program Files",
    "Program Files (x86)",
    "ProgramData",
    "Users",
    "$Recycle.Bin",
    "Recovery",
    "System Volume Information",
    "Riot Games",
    "XboxGames",
    "TEMP",
    "inetpub",
    "Documents and Settings",
    "PerfLogs",
];

pub const RUNTIME_WAYLAND_STACK: [&str; 3] = [
    "usr/share/wayland-sessions/hyprland.desktop",
    "usr/share/mios/sway/config",
    "usr/share/mios/quickshell",
];

pub const RUNTIME_NEURAL_PLANE: [&str; 5] = [
    "usr/lib/mios/agent-pipe/server.py",
    "usr/libexec/mios/gpu_arbiter.py",
    "usr/share/mios/llamacpp/mios-llm-light.yaml",
    "usr/share/containers/systemd/mios-llm-heavy.container",
    "usr/share/containers/systemd/mios-pgvector.container",
];

pub const RUNTIME_HARDWARE_STACK: [&str; 5] = [
    "usr/lib/udev/rules.d/99-kvmfr.rules",
    "usr/lib/systemd/system/system.slice.d/cpuset.conf",
    "usr/lib/systemd/zram-generator.conf.d/10-mios.conf",
    "usr/libexec/mios/launch-sovereign-hypervisor.sh",
    "usr/libexec/mios/usb-release.sh",
];

pub const BUILDTIME_STACK: [&str; 3] = ["Containerfile", "Containerfile.hummingbird", "Justfile"];

pub const INSTALLATION_STACK: [&str; 4] = [
    "field/autounattend/MiOS-Provision.lib.ps1",
    "field/autounattend/New-MiOSAutounattend.ps1",
    "field/autounattend/New-MiOSISO.ps1",
    "field/autounattend/Build-MiOSXboxISO.ps1",
];

pub const PIPELINE_CI_STACK: [&str; 3] =
    ["tools/ci-suites.py", "tools/sync-generated.sh", "VERSION"];

pub fn check_fhs_overlay(root: &Path) -> Report {
    let mut findings = Vec::new();

    // 1. Verify .git exists directly and is not a symlink/junction
    match std::fs::symlink_metadata(root.join(".git")) {
        Err(_) => findings.push("root .git metadata directory is absent".to_string()),
        Ok(meta) if meta.file_type().is_symlink() => findings.push(
            "root .git is a symlink or junction instead of a native root directory".to_string(),
        ),
        Ok(_) => {}
    }

    // 2. Verify .archive bare store
    let archive_dir = root.join(".archive");
    if !archive_dir.is_dir() || !archive_dir.join("HEAD").exists() {
        findings.push("root .archive bare store is absent or invalid beside .git".to_string());
    }

    // 3. Verify all 18 Linux FHS root directories
    let mut verified_fhs = 0;
    for dir in REQUIRED_FHS_DIRS {
        let p = root.join(dir);
        if p.is_dir() {
            verified_fhs += 1;
        } else {
            findings.push(format!("missing standard Linux FHS root directory: /{dir}"));
        }
    }

    // 4. Verify Windows Host Namespaces isolation via .gitignore
    match std::fs::read_to_string(root.join(".gitignore")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            findings.push("root .gitignore is absent".to_string());
        }
        Err(e) => findings.push(format!("root .gitignore could not be read: {e}")),
        Ok(content) => {
            if !content.lines().any(|l| l.trim() == "/*") {
                findings.push(
                    "root .gitignore lacks mandatory '/*' block-all root boundary".to_string(),
                );
            }
            for ns in WINDOWS_HOST_NAMESPACES {
                let pat = format!("/{ns}");
                if !content.lines().any(|l| l.trim() == pat || l.trim() == ns) {
                    findings.push(format!(
                        "root .gitignore does not explicitly isolate Windows host namespace: {ns}"
                    ));
                }
            }
        }
    }

    // 5. Verify Platform Parity across Lifecycle Domains
    let mut verified_runtime = 0;
    for file in RUNTIME_WAYLAND_STACK {
        if root.join(file).exists() {
            verified_runtime += 1;
        } else {
            findings.push(format!("missing runtime Wayland desktop component: {file}"));
        }
    }
    for file in RUNTIME_NEURAL_PLANE {
        if root.join(file).exists() {
            verified_runtime += 1;
        } else {
            findings.push(format!("missing cognitive neural plane component: {file}"));
        }
    }
    for file in RUNTIME_HARDWARE_STACK {
        if root.join(file).exists() {
            verified_runtime += 1;
        } else {
            findings.push(format!(
                "missing hardware/systemd integration component: {file}"
            ));
        }
    }

    let mut verified_build = 0;
    for file in BUILDTIME_STACK {
        if root.join(file).exists() {
            verified_build += 1;
        } else {
            findings.push(format!("missing buildtime root component: {file}"));
        }
    }

    let mut verified_install = 0;
    for file in INSTALLATION_STACK {
        if root.join(file).exists() {
            verified_install += 1;
        } else {
            findings.push(format!(
                "missing install-time autounattend/DISM servicing component: {file}"
            ));
        }
    }

    let mut verified_pipeline = 0;
    for file in PIPELINE_CI_STACK {
        if root.join(file).exists() {
            verified_pipeline += 1;
        } else {
            findings.push(format!("missing pipeline/CI integrity component: {file}"));
        }
    }

    Report {
        check: FHS_CHECK.to_string(),
        ok: findings.is_empty(),
        could_not_run: None,
        summary: format!(
            "{verified_fhs}/18 FHS dirs, {verified_runtime} runtime, {verified_build} build, {verified_install} install, {verified_pipeline} pipeline components verified in native root overlay"
        ),
        findings,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::fs;

    const SSOT: &str = "usr/share/mios/mios.toml";
    const NATIVE: &str = "tools/native/fixture/src/main.rs";
    const SCRIPT: &str = "tools/render-fixture.py";
    const PORTED: &str = "src/mios-rs/mios-runtime/src/port/fixture.rs";
    const IDIOM: &str = "import fnmatch\nfnmatch.fnmatch('x', 'x')\n";

    fn write(root: &Path, rel: &str, text: impl AsRef<[u8]>) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn remove(root: &Path, rel: &str) {
        fs::remove_file(root.join(rel)).unwrap();
    }

    fn git(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn surfaces(generators: &str) -> String {
        format!("[laws.projection_registry]\nsurfaces = [{generators}]\n")
    }

    type Change = fn(&Path);
    /// Ok = every finding (none: clean, with this summary start); Err = what the
    /// could-not-run reason says.
    type Want = Result<(&'static str, &'static [&'static str]), &'static str>;

    #[test]
    fn generator_sources() {
        let rows: &[(&str, Change, Want)] = &[
            ("a native and a script generator", |_| {}, Ok(("2 declared/discovered", &[]))),
            (
                "no script generator is required",
                |r| {
                    remove(r, SCRIPT);
                    git(r, &["rm", "-q", "--cached", "--", SCRIPT]);
                },
                Ok(("1 declared/discovered", &[])),
            ),
            (
                "a tracked generator uses the idiom",
                |r| write(r, SCRIPT, IDIOM),
                Ok(("", &["tools/render-fixture.py uses non-portable fnmatch.fnmatch instead of fnmatchcase"])),
            ),
            (
                "a declared generator with another kind of name uses it",
                |r| {
                    write(r, "tools/sync.py", IDIOM);
                    write(r, SSOT, surfaces("{ generator = 'tools/sync.py' }"));
                },
                Ok(("", &["tools/sync.py uses non-portable fnmatch.fnmatch instead of fnmatchcase"])),
            ),
            (
                "a declared generator is a link to a ported tool",
                |r| {
                    remove(r, SCRIPT);
                    std::os::unix::fs::symlink("../usr/bin/miosd", r.join(SCRIPT)).unwrap();
                    write(r, PORTED, "pub const TOOLS: &[Tool] = &[(\"render-fixture.py\", main)];");
                },
                Ok(("2 declared/discovered", &[])),
            ),
            (
                "a link to miosd that no module answers to",
                |r| {
                    remove(r, SCRIPT);
                    std::os::unix::fs::symlink("../usr/bin/miosd", r.join(SCRIPT)).unwrap();
                },
                Err("cannot read generator tools/render-fixture.py: "),
            ),
            (
                "a tracked generator is absent",
                |r| remove(r, SCRIPT),
                Err("cannot read generator tools/render-fixture.py: "),
            ),
            (
                "every listed generator is absent",
                |r| {
                    for i in 1..=25 {
                        write(r, &format!("tools/generate-probe-{i:02}.py"), "");
                    }
                    git(r, &["add", "--", "tools"]);
                    fs::remove_dir_all(r.join("tools")).unwrap();
                },
                Err("cannot read generator tools/generate-probe-01.py: "),
            ),
            (
                "a generator that is not text",
                |r| write(r, SCRIPT, [0xff]),
                Err("cannot read generator tools/render-fixture.py: "),
            ),
            ("no declared surface", |r| write(r, SSOT, surfaces("")), Err("surfaces are absent or empty")),
            ("a surface without a generator", |r| write(r, SSOT, surfaces("{ output = 'x' }")), Err("surface 0 has no generator")),
            (
                "a generator outside the tree",
                |r| write(r, SSOT, surfaces("{ generator = '../x.py' }")),
                Err("generator path must stay inside the tree: ../x.py"),
            ),
            (
                "no repository",
                |r| fs::remove_dir_all(r.join(".git")).unwrap(),
                Err("cannot enumerate tracked generators: .git is absent"),
            ),
            (
                "a repository git refuses",
                |r| remove(r, ".git/HEAD"),
                Err("cannot enumerate tracked generators: "),
            ),
            (
                "a higher layer declares a source that is absent",
                |r| write(r, "etc/mios/mios.toml", surfaces("{ generator = 'tools/native/missing.rs' }")),
                Err("cannot read generator tools/native/missing.rs: "),
            ),
            (
                "a higher layer declares a source that is there",
                |r| {
                    write(r, "etc/mios/mios.toml", surfaces("{ generator = 'tools/native/missing.rs' }"));
                    write(r, "tools/native/missing.rs", "fn main() {}\n");
                },
                Ok(("2 declared/discovered", &[])),
            ),
        ];
        let mut failed = Vec::new();
        for (name, change, want) in rows {
            let tree = tempfile::tempdir().unwrap();
            let root = tree.path();
            git(root, &["init", "-q"]);
            git(root, &["config", "core.autocrlf", "false"]);
            write(root, NATIVE, "fn main() {}\n");
            write(root, SCRIPT, "print('fixture')\n");
            write(
                root,
                SSOT,
                surfaces(&format!("{{ generator = '{NATIVE}' }}")),
            );
            git(root, &["add", "--", SCRIPT]);
            change(root);
            let before = fs::read(root.join(SCRIPT)).ok();
            let report = check(root);
            let why = report.could_not_run.as_deref();
            let met = match want {
                Ok((says, findings)) => {
                    why.is_none()
                        && report.findings == *findings
                        && report.ok == findings.is_empty()
                        && report.summary.starts_with(says)
                }
                Err(says) => report.code() == 2 && why.is_some_and(|w| w.contains(says)),
            };
            if !met || fs::read(root.join(SCRIPT)).ok() != before {
                failed.push(format!(
                    "{name}: {}{}",
                    report.render_text(),
                    report.summary
                ));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    #[test]
    fn fhs_overlay() {
        // (case, change to a complete root, every finding)
        let rows: &[(&str, Change, &[&str])] = &[
            ("a complete root", |_| {}, &[]),
            (
                "no repository",
                |r| fs::remove_dir(r.join(".git")).unwrap(),
                &["root .git metadata directory is absent"],
            ),
            #[cfg(unix)]
            (
                "a linked repository",
                |r| {
                    fs::remove_dir(r.join(".git")).unwrap();
                    std::os::unix::fs::symlink(".archive", r.join(".git")).unwrap();
                },
                &["root .git is a symlink or junction instead of a native root directory"],
            ),
            (
                "no legacy store",
                |r| remove(r, ".archive/HEAD"),
                &["root .archive bare store is absent or invalid beside .git"],
            ),
            (
                "a root directory missing",
                |r| fs::remove_dir(r.join("dev")).unwrap(),
                &["missing standard Linux FHS root directory: /dev"],
            ),
            (
                "two defects at once",
                |r| {
                    fs::remove_dir(r.join("proc")).unwrap();
                    fs::remove_dir(r.join(".git")).unwrap();
                },
                &["root .git metadata directory is absent", "missing standard Linux FHS root directory: /proc"],
            ),
            ("no ignore file", |r| remove(r, ".gitignore"), &["root .gitignore is absent"]),
            (
                "an ignore file that cannot be read",
                |r| write(r, ".gitignore", [0xff]),
                &["root .gitignore could not be read: stream did not contain valid UTF-8"],
            ),
            (
                "a host directory not isolated",
                |r| {
                    let text = fs::read_to_string(r.join(".gitignore")).unwrap();
                    write(r, ".gitignore", text.replace("/Users\n", ""));
                },
                &["root .gitignore does not explicitly isolate Windows host namespace: Users"],
            ),
            (
                "no block-all line",
                |r| {
                    let text = fs::read_to_string(r.join(".gitignore")).unwrap();
                    write(r, ".gitignore", text.replace("/*\n", ""));
                },
                &["root .gitignore lacks mandatory '/*' block-all root boundary"],
            ),
            ("a desktop component missing", |r| remove(r, RUNTIME_WAYLAND_STACK[1]), &["missing runtime Wayland desktop component: usr/share/mios/sway/config"]),
            ("an AI component missing", |r| remove(r, RUNTIME_NEURAL_PLANE[0]), &["missing cognitive neural plane component: usr/lib/mios/agent-pipe/server.py"]),
            ("a hardware component missing", |r| remove(r, RUNTIME_HARDWARE_STACK[0]), &["missing hardware/systemd integration component: usr/lib/udev/rules.d/99-kvmfr.rules"]),
            ("a build component missing", |r| remove(r, "Containerfile"), &["missing buildtime root component: Containerfile"]),
            ("an install component missing", |r| remove(r, INSTALLATION_STACK[2]), &["missing install-time autounattend/DISM servicing component: field/autounattend/New-MiOSISO.ps1"]),
            ("a pipeline component missing", |r| remove(r, "VERSION"), &["missing pipeline/CI integrity component: VERSION"]),
        ];
        let mut failed = Vec::new();
        let mut run = |name: &str, change: &dyn Fn(&Path), want: &[String]| {
            let tree = tempfile::tempdir().unwrap();
            let root = tree.path();
            fs::create_dir_all(root.join(".git")).unwrap();
            write(root, ".archive/HEAD", "ref: refs/heads/legacy\n");
            for dir in REQUIRED_FHS_DIRS {
                fs::create_dir_all(root.join(dir)).unwrap();
            }
            let isolated = WINDOWS_HOST_NAMESPACES
                .map(|ns| format!("/{ns}\n"))
                .concat();
            write(root, ".gitignore", format!("/*\n{isolated}"));
            for file in RUNTIME_WAYLAND_STACK
                .iter()
                .chain(&RUNTIME_NEURAL_PLANE)
                .chain(&RUNTIME_HARDWARE_STACK)
                .chain(&BUILDTIME_STACK)
                .chain(&INSTALLATION_STACK)
                .chain(&PIPELINE_CI_STACK)
            {
                write(root, file, "# stub\n");
            }
            change(root);
            let report = check_fhs_overlay(root);
            let clean = "18/18 FHS dirs, 13 runtime, 3 build, 4 install, 3 pipeline components verified in native root overlay";
            if report.findings != want
                || report.code() != u8::from(!want.is_empty())
                || (want.is_empty() && report.summary != clean)
            {
                failed.push(format!(
                    "{name}: {}{}",
                    report.render_text(),
                    report.summary
                ));
            }
        };
        for (name, change, want) in rows {
            run(
                name,
                change,
                &want.iter().map(|f| f.to_string()).collect::<Vec<_>>(),
            );
        }
        let every: Vec<String> = WINDOWS_HOST_NAMESPACES
            .iter()
            .map(|ns| {
                format!("root .gitignore does not explicitly isolate Windows host namespace: {ns}")
            })
            .collect();
        run(
            "no host directory isolated",
            &|r| write(r, ".gitignore", "/*\n"),
            &every,
        );
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }
}
