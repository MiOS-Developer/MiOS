// AI-hint: Integration tests for mios-gate's projection-coverage check against synthetic trees -- the reverse direction of the Law 8 registry.
// AI-related: src/mios-rs/mios-gate/src/projreg.rs, usr/share/mios/mios.toml, automation/98-drift-checks.sh

use std::fs;
use std::path::Path;
use std::process::Command;

const SSOT: &str = "usr/share/mios/mios.toml";
const DRIFT: &str = "automation/98-drift-checks.sh";
const A: &str = "tools/generate-a.py";
const B: &str = "tools/generate-b.py";
const ROW_A: (&str, &str, &str) = (A, "check_a", "usr/share/a");

/// Generators on disk (`tools/generate-a.py` always), registry rows, globs, exemptions.
/// Every row's check is defined in the drift script unless `edits` says otherwise.
#[derive(Clone, Copy)]
struct Tree {
    on_disk: &'static [&'static str],
    surfaces: &'static [(&'static str, &'static str, &'static str)],
    globs: &'static [&'static str],
    exempt: &'static [(&'static str, &'static str)],
    max_exempt: i64,
    /// (file, from, to) replacements made last; an emptied file is removed.
    edits: &'static [(&'static str, &'static str, &'static str)],
}

const TREE: Tree = Tree {
    on_disk: &[A],
    surfaces: &[ROW_A],
    globs: &["tools/generate-*.py"],
    exempt: &[],
    max_exempt: 0,
    edits: &[],
};

impl Tree {
    fn write(&self, dir: &Path) {
        let put = |rel: &str, text: &str| {
            fs::create_dir_all(dir.join(rel).parent().unwrap()).unwrap();
            fs::write(dir.join(rel), text).unwrap();
        };
        self.on_disk
            .iter()
            .for_each(|g| put(g, "#!/usr/bin/env python3\n"));
        // The sync-derived half of the scope: one step, one arm that does its work
        // in the dispatcher itself, registered like any other generator.
        put(
            "gen/main.rs",
            "enum Commands {\n    Inline,\n}\nfn main() { if let Commands::Inline = c {} }\n",
        );
        let surfaces = self
            .surfaces
            .iter()
            .chain(&[("gen/main.rs", "check_sync", "usr/share/s")]);
        let checks: String = surfaces
            .clone()
            .map(|(_, check, _)| format!("{check}() {{\n    true\n}}\n"))
            .collect();
        put(DRIFT, &format!("#!/usr/bin/env bash\n{checks}"));
        let rows: String = surfaces
            .map(|(gen, check, out)| {
                format!("  {{ generator = \"{gen}\", check = \"{check}\", output = \"{out}\" }},\n")
            })
            .collect();
        let exempt: String = self
            .exempt
            .iter()
            .map(|(gen, why)| format!("  {{ generator = \"{gen}\", reason = \"{why}\" }},\n"))
            .collect();
        put(SSOT, &format!(
            "[laws.projection_registry]\nsurfaces = [\n{rows}]\ngenerator_globs = {:?}\nexempt = [\n{exempt}]\nmax_exempt = {}\n\
             sync_tool = \"gen\"\nsync_dispatch = \"gen/main.rs\"\n\
             [[generation.sync.steps]]\nid = \"s\"\ncalls = [{{ tool = \"gen\", args = [\"inline\"] }}]\n",
            self.globs, self.max_exempt
        ));
        for (rel, from, to) in self.edits {
            let old = fs::read_to_string(dir.join(rel)).unwrap();
            assert!(old.contains(from), "{rel} holds no {from:?}");
            match old.replace(from, to) {
                text if from.is_empty() || text.is_empty() => {
                    fs::remove_file(dir.join(rel)).unwrap()
                }
                text => fs::write(dir.join(rel), text).unwrap(),
            }
        }
    }
}

/// Wanted: a phrase of the summary, a phrase of every finding in order, or of why
/// the check could not run.
enum Want {
    Clean(&'static str),
    Finds(&'static [&'static [&'static str]]),
    CannotRun(&'static str),
}
use Want::{CannotRun, Clean, Finds};

#[test]
fn the_registry_covers_exactly_the_generators_in_scope() {
    const EXEMPT_B: Tree = Tree {
        on_disk: &[A, B],
        max_exempt: 1,
        ..TREE
    };
    const TWO_GLOBS: Tree = Tree {
        on_disk: &[A, "tools/render-b.py"],
        surfaces: &[ROW_A, ("tools/render-b.py", "check_b", "usr/share/b")],
        globs: &["tools/generate-*.py", "tools/render-*.py"],
        ..TREE
    };
    let rows: &[(&str, Tree, Want)] = &[
        // The two globbed generators and the fixture's sync dispatcher.
        (
            "a fully registered tree",
            Tree {
                on_disk: &[A, B],
                surfaces: &[ROW_A, (B, "check_b", "usr/share/b")],
                ..TREE
            },
            Clean("3 generator(s) in scope"),
        ),
        (
            "an unregistered generator",
            Tree {
                on_disk: &[A, B],
                ..TREE
            },
            Finds(&[&[B, "is on neither"]]),
        ),
        (
            "a raised ceiling does not cover it",
            Tree {
                on_disk: &[A, B],
                max_exempt: 999,
                ..TREE
            },
            Finds(&[&[B, "is on neither"]]),
        ),
        (
            "an itemised exemption",
            Tree {
                exempt: &[(B, "prints to stdout, projects nothing tracked")],
                ..EXEMPT_B
            },
            Clean("1 exempt (ceiling 1)"),
        ),
        (
            "an exemption with no reason",
            Tree {
                exempt: &[(B, "")],
                ..EXEMPT_B
            },
            Finds(&[&[B, "carries no `reason`"]]),
        ),
        (
            "an exemption naming nothing",
            Tree {
                exempt: &[("", "why")],
                max_exempt: 1,
                ..TREE
            },
            Finds(&[&["exempt[0] has no `generator`"]]),
        ),
        (
            "more exemptions than the ceiling",
            Tree {
                on_disk: &[A, B, "tools/generate-c.py"],
                surfaces: &[("tools/generate-c.py", "check_c", "usr/share/c")],
                exempt: &[(A, "why a"), (B, "why b")],
                max_exempt: 1,
                ..TREE
            },
            Finds(&[&["2 exempt generator(s)", "ceiling of 1"]]),
        ),
        (
            "both registered and exempt",
            Tree {
                exempt: &[(A, "also exempt somehow")],
                max_exempt: 1,
                ..TREE
            },
            Finds(&[&[A, "both registered and exempt"]]),
        ),
        (
            "a check that is not defined",
            Tree {
                edits: &[(DRIFT, "check_a()", "check_something_else()")],
                ..TREE
            },
            Finds(&[&["names check 'check_a'", DRIFT]]),
        ),
        (
            "a row with no check",
            Tree {
                surfaces: &[(A, "", "usr/share/a")],
                ..TREE
            },
            Finds(&[&[A, "names no `check`"]]),
        ),
        (
            "a row with no output",
            Tree {
                surfaces: &[(A, "check_a", "")],
                ..TREE
            },
            Finds(&[&[A, "declares no `output`"]]),
        ),
        (
            "a row with no generator",
            Tree {
                surfaces: &[ROW_A, ("", "check_b", "x")],
                ..TREE
            },
            Finds(&[&["surfaces[1] has no `generator`"]]),
        ),
        (
            "a registered generator that is not on disk",
            Tree {
                surfaces: &[ROW_A, (B, "check_b", "usr/share/b")],
                ..TREE
            },
            Finds(&[&[B, "is not on disk"], &[B, "the glob did not find it"]]),
        ),
        (
            "a sync step the dispatcher does not have",
            Tree {
                edits: &[(SSOT, "args = [\"inline\"]", "args = [\"gone\"]")],
                ..TREE
            },
            Finds(&[&["step 's' calls `gen gone`", "does not dispatch"]]),
        ),
        // The scope is the check's own allowlist, so narrowing it must not buy a pass.
        ("two globs", TWO_GLOBS, Clean("3 generator(s) in scope")),
        (
            "one of them deleted",
            Tree {
                globs: &["tools/generate-*.py"],
                ..TWO_GLOBS
            },
            Finds(&[&["tools/render-b.py", "the scope has narrowed"]]),
        ),
        (
            "no glob",
            Tree { globs: &[], ..TREE },
            CannotRun("generator_globs is absent or empty"),
        ),
        (
            "a glob that matches nothing",
            Tree {
                globs: &["tools/nothing-*.py"],
                ..TREE
            },
            CannotRun("matched no file"),
        ),
        (
            "a glob over a missing directory",
            Tree {
                globs: &["none/a-*.py"],
                ..TREE
            },
            CannotRun("none is not readable"),
        ),
        (
            "a pattern the matcher cannot express",
            Tree {
                globs: &["tools/*-*.py"],
                ..TREE
            },
            CannotRun("single-`*`"),
        ),
        (
            "no max_exempt",
            Tree {
                edits: &[(SSOT, "max_exempt = 0\n", "")],
                ..TREE
            },
            CannotRun("max_exempt"),
        ),
        (
            "no sync_dispatch",
            Tree {
                edits: &[(SSOT, "sync_dispatch = \"gen/main.rs\"\n", "")],
                ..TREE
            },
            CannotRun("sync_dispatch"),
        ),
        (
            "a missing dispatcher",
            Tree {
                edits: &[("gen/main.rs", "", "")],
                ..TREE
            },
            CannotRun("sync_dispatch gen/main.rs could not be read"),
        ),
        (
            "no registry",
            Tree {
                edits: &[(SSOT, "[laws.projection_registry]", "[laws.other]")],
                ..TREE
            },
            CannotRun("declares no [laws.projection_registry]"),
        ),
        (
            "no surfaces",
            Tree {
                edits: &[(SSOT, "surfaces = [", "others = [")],
                ..TREE
            },
            CannotRun("surfaces is absent or empty"),
        ),
        (
            "no drift script",
            Tree {
                edits: &[(DRIFT, "", "")],
                ..TREE
            },
            CannotRun("98-drift-checks.sh could not be read"),
        ),
        (
            "an SSOT that does not parse",
            Tree {
                edits: &[(SSOT, "[laws.", "[[laws.")],
                ..TREE
            },
            CannotRun("mios.toml did not parse"),
        ),
        (
            "no SSOT",
            Tree {
                edits: &[(SSOT, "", "")],
                ..TREE
            },
            CannotRun("mios.toml could not be read"),
        ),
    ];
    let mut failed = Vec::new();
    for (name, tree, want) in rows {
        let d = tempfile::tempdir().unwrap();
        tree.write(d.path());
        let out = Command::new(env!("CARGO_BIN_EXE_mios-gate"))
            .args(["projection-coverage", "--root"])
            .arg(d.path())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).to_string();
        let lines: Vec<&str> = text.lines().collect();
        let (code, says): (i32, Vec<&[&str]>) = match want {
            Clean(summary) => (0, vec![std::slice::from_ref(summary)]),
            Finds(findings) => (1, findings.to_vec()),
            CannotRun(why) => (2, vec![std::slice::from_ref(why)]),
        };
        let named = lines.len() == says.len()
            && lines
                .iter()
                .zip(&says)
                .all(|(l, words)| words.iter().all(|w| l.contains(w)));
        if out.status.code() != Some(code) || !named {
            failed.push(format!(
                "{name}: want {code} {says:?}, got {:?} {lines:?}",
                out.status.code()
            ));
        }
    }
    assert!(failed.is_empty(), "\n{}", failed.join("\n"));
}

/// A row whose `self_check` names a native tool: the binary lists the tools it
/// needs, takes their paths from MIOS_PROJECTION_TOOLS, and a tool the drift
/// script could not resolve is a violation, never a pass.
#[test]
fn self_checks_resolve_tools_from_the_drift_script() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    fs::create_dir_all(d.path().join("usr/share/mios")).unwrap();
    fs::write(
        d.path().join(SSOT),
        "[laws.projection_registry]\nsurfaces = [\n  { generator = \"g\", check = \"check_projection_self_checks\", output = \"o\", \
         self_check = { tool = \"fake-gen\", args = [\"--root\", \"{root}\", \"--check\"] } },\n]\n",
    )
    .unwrap();
    let tool = |exit: i32| {
        let path = d.path().join(format!("fake-gen-{exit}"));
        fs::write(
            &path,
            format!("#!/bin/sh\necho 'output is stale' >&2\nexit {exit}\n"),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        format!("fake-gen={}", path.display())
    };
    let rows: &[(&str, &[&str], String, i32, &str)] = &[
        (
            "the tools are listed",
            &["--list-tools"],
            String::new(),
            0,
            "fake-gen\n",
        ),
        (
            "an unresolved tool",
            &[],
            String::new(),
            1,
            "tool 'fake-gen' is not built",
        ),
        (
            "a tool that agrees",
            &[],
            tool(0),
            0,
            "1 registry self-check(s)",
        ),
        (
            "a tool that does not",
            &[],
            tool(1),
            1,
            "exit 1: output is stale",
        ),
    ];
    let mut failed = Vec::new();
    for (name, args, tools, code, says) in rows {
        let out = Command::new(env!("CARGO_BIN_EXE_mios-gate"))
            .arg("projection-self-checks")
            .args(*args)
            .arg("--root")
            .arg(d.path())
            .env("MIOS_PROJECTION_TOOLS", tools)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).to_string();
        let good = if args.is_empty() {
            text.contains(says)
        } else {
            text == *says
        };
        if out.status.code() != Some(*code) || !good {
            failed.push(format!(
                "{name}: want {code} {says:?}, got {:?} {text:?}",
                out.status.code()
            ));
        }
    }
    assert!(failed.is_empty(), "\n{}", failed.join("\n"));
}
