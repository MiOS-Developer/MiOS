// AI-hint: Tests of the file templates, their gate and the golden snapshots.
// AI-related: src/mios-rs/mios-tests/src/repo_checks.rs, src/mios-rs/mios-tests/src/support.rs
use crate::repo_checks::faults::programs;
use crate::support::*;
use std::{fs, os::unix::fs::symlink, path::Path};

const SSOT: &str = "usr/share/mios/mios.toml";
const CONFORMS: &str = "template conformance: all new files conform";

/// One check of the drift gate over another tree.
fn drift(check: &str, root: &Path) -> Run {
    run("bash")
        .args(["automation/98-drift-checks.sh", check])
        .env("MIOS_DRIFT_CHECK_ROOT", root)
}

fn git_init(root: &Path) -> Check {
    run("git").args(["init", "-q"]).dir(root).ok().map(drop)
}

fn guard(root: &Path) -> Run {
    run("bash")
        .args(["tools/template-gate.sh", "--guard-only", "--root"])
        .args([root])
}

fn recipe(name: &str) -> &'static str {
    let from = text("Justfile").split_once(&format!("\n{name}:\n"));
    let (_, body) = from.unwrap_or_else(|| panic!("the Justfile has no {name}"));
    body.split("\n\n").next().unwrap()
}

pub const CASES: &[Case] = &[
    ("the shipped templates match their registry", || {
        miosd("check-template-registry")
            .args(["--root".as_ref(), repo()])
            .ok()
            .map(drop)
    }),
    ("a native conformance checker takes over", || {
        let dir = tree(&[SSOT]);
        let native = "#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 3\n";
        let root = dir.path().to_str().unwrap();
        let done = miosd("check-template-conformance")
            .args(["--root", root, "--max-unconforming", "7"])
            .env("MIOS_CONFORM_BIN", stand_in(dir.path(), "native", native))
            .done()?;
        let given = format!("--root\n{root}\n--max-unconforming\n7\n");
        assert_eq!((done.code, done.out), (3, given), "{}", done.err);
        Ok(())
    }),
    ("the conformance gate judges a tree", || {
        let (dir, link) = (tree(&[SSOT]), "usr/libexec/mios/check-template-conformance");
        let gate = |strict| {
            drift("check_template_conformance", dir.path())
                .env("MIOS_CONFORM_BIN", "/none")
                .env("CI", strict)
        };
        gate("true").refused("check-template-conformance not found")?;
        let body = "#!/usr/bin/env python3\n# AI-hint: Test tool\ndef main(): pass\n";
        let tool = stand_in(dir.path(), "usr/libexec/mios/mios-test-tool.py", body);
        symlink("../../bin/miosd", dir.path().join(link))?;
        has(&gate("true").ok()?, &[CONFORMS])?;
        fs::set_permissions(&tool, fs::metadata(repo().join(SSOT))?.permissions())?;
        gate("").refused("mios-test-tool.py: Missing executable bit")?;
        // Git tracks nothing here, and a gate that checked nothing has not passed.
        git_init(dir.path())?;
        for strict in ["true", ""] {
            lacks(&gate(strict).refused("no files to check")?, &[CONFORMS])?;
        }
        Ok(())
    }),
    ("a generated template names a generator that agrees", || {
        let check = "check_generated_templates";
        let shipped = setting(&["templates"]).as_table().unwrap();
        let mut paths = vec![SSOT];
        paths.extend(
            shipped
                .values()
                .filter_map(|t| t.get("generator")?.as_str()),
        );
        let (dir, bin) = (tree(&paths), tempfile::tempdir()?);
        stand_in(bin.path(), "cargo", "#!/bin/sh\n");
        stand_in(bin.path(), "mios-gen", "#!/bin/sh\n");
        let out = drift(check, dir.path()).path_first(bin.path()).ok()?;
        for kind in ["", "-container", "-pod", "-network", "-volume"] {
            has(&out, &[&format!("'quadlet{kind}' matches its generator")])?;
        }

        let dir = tempfile::tempdir()?;
        let root = dir.path();
        write(&root.join("gen.sh"), "cd ${0%/*} && cmp shipped golden");
        write(&root.join("golden"), "Image=x@sha256:abc\n");
        let on = "generated = true\ngenerator = 'gen.sh'";
        let diff = format!("{on}\ngenerator_check = 'sh {{root}}/gen.sh --check'");
        let weak = diff.replace(" --check", "");
        let gone = diff.replace("= 'gen.sh", "= 'gone.sh");
        for (template, shipped, refusal) in [
            (diff.as_str(), "Image=x@sha256:abc\n", ""),
            (&diff, "Image=x\n", "[templates.x] generated=true diverges"),
            (&gone, "", "generator missing or not a file"),
            (on, "", "generator_check must be a"),
            (&weak, "", "generator_check must be a"),
            ("generated = false", "", ""),
        ] {
            write(&root.join(SSOT), &format!("[templates.x]\n{template}\n"));
            write(&root.join("shipped"), shipped);
            match refusal {
                "" => drift(check, root).ok()?,
                why => drift(check, root).refused(why)?,
            };
        }
        Ok(())
    }),
    (
        "no template producer goes before its replacement agrees",
        || {
            let bin = tempfile::tempdir()?;
            symlink(
                programs().join("mios-toml-get"),
                bin.path().join("mios-toml-get"),
            )?;
            for (name, body) in [
                ("mios-red", "exit 1"),
                // It reads its input, which must not be the list of the other producers.
                (
                    "mios-green",
                    "cat >/dev/null; echo test_skipped_files ... ok",
                ),
                ("mios-skips", "echo 'OK (skipped=1)'"),
            ] {
                stand_in(bin.path(), name, &format!("#!/bin/sh\n{body}\n"));
            }
            let unproven = "tools/gone is deleted but has no golden byte-parity command";
            for (producers, refusal) in [
                (&[("tools/kept", "")][..], ""),
                (&[("tools/gone", "mios-green {root}")], ""),
                (&[("tools/gone", "")], unproven),
                (
                    &[("tools/a", "mios-green {root}"), ("tools/gone", "")],
                    unproven,
                ),
                (
                    &[("tools/link", "")],
                    "tools/link is deleted but has no golden",
                ),
                (
                    &[("tools/dangling", "")],
                    "tools/dangling is deleted but has no golden",
                ),
                (
                    &[("tools/gone", "mios-absent {root}")],
                    "'mios-absent' is not built",
                ),
                (
                    &[("tools/gone", "mios-red {root}")],
                    "parity command is not green",
                ),
                (
                    &[("tools/gone", "mios-skips {root}")],
                    "parity command skipped",
                ),
            ] {
                let dir = tempfile::tempdir()?;
                let root = dir.path();
                write(&root.join("tools/kept"), "");
                write(&root.join("bin/miosd"), "");
                symlink("../bin/miosd", root.join("tools/link"))?;
                symlink("../none/miosd", root.join("tools/dangling"))?;
                let rows = producers.iter();
                let rows =
                    rows.map(|(path, parity)| format!("{{path='{path}', parity='{parity}'}}"));
                let rows = rows.collect::<Vec<_>>().join(",");
                write(
                    &root.join(SSOT),
                    &format!("[template_gate]\nproducers = [{rows}]\n"),
                );
                let run = guard(root).env("MIOS_NATIVE_BIN_DIR", bin.path());
                match refusal {
                    "" => run.ok()?,
                    why => run.refused(why)?,
                };
            }
            let bogus = run("bash").args(["tools/template-gate.sh", "--bogus"]);
            assert_eq!(bogus.done()?.code, 2);
            Ok(())
        },
    ),
    ("the template gate runs over this checkout", || {
        let config = setting(&["template_gate"]);
        let stages: Vec<_> = config["stages"].as_array().unwrap().iter().collect();
        let stages: Vec<_> = stages.iter().filter_map(|stage| stage.as_str()).collect();
        assert_eq!(stages, ["compile", "scaffold", "conform", "parity"]);
        has(recipe("template-gate"), &["bash ./tools/template-gate.sh"])?;
        let done = guard(repo()).limit(300).done()?;
        let refusals = done.err.lines().filter(|line| line.contains("FAIL"));
        let refusals: Vec<_> = refusals.collect();
        let unbuilt = |line: &&str| line.ends_with("is not built");
        if !refusals.is_empty() && refusals.iter().all(unbuilt) {
            return skip(done.err);
        }
        assert_eq!(done.code, 0, "{}", done.err);
        for tool in [
            "tools/compile-templates.py",
            "usr/libexec/mios/mios-new",
            "usr/libexec/mios/check-template-conformance",
        ] {
            has(
                &done.out,
                &[&format!("retired with green parity: {tool}\n")],
            )?;
        }
        Ok(())
    }),
    ("no snapshot waits to be accepted", || {
        let (dir, check) = (tree(&[SSOT]), "check_no_pending_snapshots");
        git_init(dir.path())?;
        write(&dir.path().join("t/x.snap"), "");
        drift(check, dir.path()).ok()?;
        for name in [
            "a/tests/snapshots/x.snap.new",
            "y.pending-snap",
            "t/case.stdout.new",
        ] {
            let pending = dir.path().join(name);
            write(&pending, "");
            drift(check, dir.path()).refused(&format!("artifact: {name} -- accept"))?;
            fs::remove_file(pending)?;
        }
        let accept = recipe(setting(&["snapshots", "accept_recipe"]).as_str().unwrap());
        has(
            accept,
            &[
                "cargo insta accept",
                "TRYCMD=overwrite",
                "UPDATE_GOLDENFILES=1",
            ],
        )
    }),
    (
        "the settings lint step passes on what the lint says",
        || {
            let bin = tempfile::tempdir()?;
            let step = || {
                run("bash")
                    .args(["automation/97-ssot-lint.sh"])
                    .env("MIOS_NATIVE_BIN_DIR", bin.path())
                    .env("MIOS_SSOT_LINT_ROOT", "/some/tree")
            };
            let done = step().done()?;
            assert_eq!(done.code, 2);
            has(&done.err, &["mios-ssot-lint is unavailable"])?;
            for code in 0..3 {
                let lint =
                    format!("#!/bin/sh\necho $MIOS_SSOT_LINT_ROOT; echo why >&2; exit {code}\n");
                stand_in(bin.path(), "mios-ssot-lint", &lint);
                let done = step().done()?;
                let got = (done.code, done.out.as_str(), done.err.as_str());
                assert_eq!(got, (code, "/some/tree\n", "why\n"));
            }
            Ok(())
        },
    ),
];
