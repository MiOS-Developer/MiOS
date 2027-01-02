// AI-hint: Tests of the manual: comments moved into it, their anchors and ledger, its generated indexes, and docs that name retired parts.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_manual.rs, src/mios-rs/mios-gate/src/port/docs_checks.rs, usr/share/mios/mios.toml
use crate::support::*;
use regex::Regex;
use std::{fs, path::Path};

const SSOT: &str = "usr/share/mios/mios.toml";
const LEDGER: &str = "usr/share/mios/reference/manual-corpus.tsv";
const PAGES: &str = "usr/share/doc/mios/manual";

fn manual(root: &Path, words: &str) -> Run {
    let args = ["--root", root.to_str().unwrap()];
    miosd("mios-manual").args(args).args(words.split(' '))
}

fn git(root: &Path, words: &str) -> Check {
    run("git").dir(root).args(words.split(' ')).ok().map(drop)
}

/// A ledger column of the first row that matches.
fn cell(root: &Path, column: usize, row: impl Fn(&[&str]) -> bool) -> Option<String> {
    let ledger = fs::read_to_string(root.join(LEDGER)).unwrap();
    let mut rows = ledger.lines().map(|l| l.split('\t').collect::<Vec<_>>());
    rows.find(|r| row(r)).map(|r| r[column].to_owned())
}

/// Lines that name a removed component with no word of its retirement within three lines.
fn removed_names(root: &Path, scan: &[&str], allow: &[&str]) -> Vec<String> {
    let policy = |key| setting(&["docs", "removed_components", key]);
    let words = policy("markers").as_array().unwrap().iter();
    let markers: Vec<_> = words.map(|m| m.as_str().unwrap().to_lowercase()).collect();
    let parts = policy("component").as_array().unwrap().iter();
    let parts: Vec<_> = parts
        .map(|c| Regex::new(c["pattern"].as_str().unwrap()).unwrap())
        .collect();
    assert!(!markers.is_empty() && !parts.is_empty());
    let under = |path: &str, top: &&str| path == *top || path.starts_with(&format!("{top}/"));
    let mut found = Vec::new();
    for path in scan.iter().filter(|p| !allow.iter().any(|a| under(p, a))) {
        let text = fs::read_to_string(root.join(path)).unwrap();
        let lines: Vec<_> = text.lines().collect();
        for (n, line) in lines.iter().enumerate() {
            let near = lines[n.saturating_sub(3)..lines.len().min(n + 4)].join(" ");
            let near = near.to_lowercase();
            if parts.iter().any(|p| p.is_match(line)) && !markers.iter().any(|m| near.contains(m)) {
                found.push(format!("{path}:{}: {line}", n + 1));
            }
        }
    }
    found
}

const MANUAL: &[Case] = &[
    (
        "a comment leaves the source only once a page holds it",
        || {
            // The shipped settings decide what is a story, so this runs with them.
            const STORY: &str = "# The reason this phase exists at all is a long account of a historical incident,\n# written as prose and not as a terse note, so that it comfortably exceeds both\n# the line floor and the word floor that decide whether a block belongs in the\n# documentation. It rambles deliberately, because this test needs a block that\n# is marked for migration every single time it is read, whatever tuning changes\n# are made to the surrounding thresholds in the shipped policy tables, which an\n# operator may still adjust at any point without having to think of this file.\n";
            const PAGE: &str = "usr/share/doc/mios/harvested.md";
            let source = format!("#!/usr/bin/env bash\n# AI-hint: Example phase.\n# AI-related: none\nset -euo pipefail\n\n{STORY}echo \"phase\"\n");
            let dir = tree(&[SSOT]);
            let root = dir.path();
            let get = |rel: &str| fs::read_to_string(root.join(rel)).unwrap();
            let stories = || -> Result<i64, Box<dyn std::error::Error>> {
                let counts = manual(root, "coverage --json").ok()?;
                let counts: serde_json::Value = serde_json::from_str(&counts)?;
                Ok(counts["unmigrated_narrative"].as_i64().unwrap())
            };
            write(&root.join("a.sh"), &source);
            git(root, "init -q")?;
            git(root, "add -A")?;

            manual(root, "ledger --write").ok()?;
            let hash =
                cell(root, 5, |r| r[0] == "a.sh" && r[6] == "MIGRATE").ok_or("not a story")?;
            manual(root, "prune --path a.sh").refused("not landed in a doc")?;
            assert_eq!(get("a.sh"), source);

            let before = stories()?;
            let harvest = format!("harvest --path a.sh --to {PAGE}");
            for _ in 0..2 {
                manual(root, &harvest).ok()?;
                let page = get(PAGE);
                has(&page, &["a long account of a historical incident"])?;
                assert_eq!(page.matches(&format!("mios-src:{hash}")).count(), 1);
            }
            assert_eq!(cell(root, 10, |r| r[5] == hash).as_deref(), Some(PAGE));
            assert_eq!(get("a.sh"), source);
            manual(root, "prune --path a.sh").ok()?;
            assert_eq!(get("a.sh"), source.replace(STORY, ""));
            assert_eq!(stories()?, before - 1);

            // The ledger still proves the deletion, and says so when the page loses the text.
            git(root, "add -A")?;
            manual(root, "ledger --write").ok()?;
            assert_eq!(cell(root, 13, |r| r[5] == hash).as_deref(), Some("1"));
            manual(root, "landing --check").ok()?;
            write(&root.join(PAGE), "");
            manual(root, "landing --check").refused(&format!("lost: pruned block {hash}"))?;
            Ok(())
        },
    ),
    ("distill lands every story that coverage counts", || {
        const POLICY: &str = "\n# The operator rejected the alternative after an incident, so the rationale is\n# kept where the next reader looks. This block sits in mios.toml itself,\n# which distill once skipped while the ratchet still counted it.\n";
        const NEW: &str = "# Previously this was reverted after a regression; the invariant is that the\n# ledger has no row for this block yet, and distill must still land it rather\n# than skip it while the ratchet counts it as unmigrated narrative here.\necho b\n";
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        write(&root.join(SSOT), &format!("{}{POLICY}", text(SSOT)));
        write(&root.join("a.sh"), "#!/bin/sh\necho a\n");
        git(root, "init -q")?;
        git(root, "add -A")?;
        manual(root, "ledger --write").ok()?;
        write(&root.join("new.sh"), NEW);
        git(root, "add -A")?;
        let none = || has(&manual(root, "coverage --json").ok()?, &["narrative\": 0,"]);
        assert!(none().is_err(), "the planted stories were not counted");
        manual(root, "distill").ok()?;
        none()?;
        assert!(cell(root, 10, |r| r[0] == "new.sh").is_some_and(|page| !page.is_empty()));

        // A landing the ledger forgot is found again, not written twice.
        let planted = |r: &[&str]| r[0] == SSOT && r[6] == "MIGRATE" && r[7] == "midsize-narrative";
        let ledger = fs::read_to_string(root.join(LEDGER))?;
        let rows = ledger.lines().map(|l| l.split('\t').collect::<Vec<_>>());
        let hash = rows.clone().rfind(|r| planted(r)).ok_or("no row")?[5];
        let forgot = rows.map(|mut r| {
            if r[5] == hash {
                r[10] = "";
            }
            r.join("\t") + "\n"
        });
        write(&root.join(LEDGER), &forgot.collect::<String>());
        assert!(none().is_err(), "a story without a landing counts again");
        manual(root, "distill").ok()?;
        none()?;
        let pages = fs::read_dir(root.join(PAGES))?.map(|page| page.unwrap().path());
        let pages = pages.filter(|page| page.is_file());
        let anchors = pages.map(|page| {
            let page = fs::read_to_string(page).unwrap();
            page.matches(&format!("mios-src:{hash}")).count()
        });
        assert_eq!(anchors.sum::<usize>(), 1);
        Ok(())
    }),
    ("coverage reads a tree with mios.toml at its top", || {
        let dir = tempfile::tempdir()?;
        write(&dir.path().join("mios.toml"), text(SSOT));
        write(&dir.path().join("src/x.sh"), "#!/bin/sh\necho hi\n");
        git(dir.path(), "init -q")?;
        git(dir.path(), "add -A")?;
        manual(dir.path(), "coverage --json").ok().map(drop)
    }),
    ("an anchor names one passage in one page", || {
        const COLUMNS: &str = "# path\tstart_line\tend_line\tlines\twords\tsha12\tclass\treason\tas\tstale\tlanded_doc\tlanded_anchor\tlanded_words\tpruned\n";
        let row = format!("{COLUMNS}x.sh\t\t\t\t10\taaaaaaaaaaaa\t\t\t\t\t{PAGES}/a.md\tmios-src:aaaaaaaaaaaa\t10\t1\n");
        let a = "<!-- mios-src:aaaaaaaaaaaa from x.sh:1-5 -->\nbody\n";
        let (twice, other) = (a.repeat(2), a.replace("x.sh:1-5", "y.sh:9-12"));
        let known = "\"aaaaaaaaaaaa x.sh:1-5\"";
        for (pages, known, code, says) in [
            (&[("a", a)][..], "", 0, "0 moved"),
            (&[("a", a), ("b", a)], "", 1, "duplicate anchor"),
            (&[("a", &twice)], "", 1, "duplicate anchor"),
            (&[("a", a), ("b", a)], known, 0, "landing proofs intact"),
            // The same text from another source is another passage.
            (&[("a", a), ("b", &other)], "", 0, "landing proofs intact"),
            (&[("b", a)], "", 0, "moved: block aaaaaaaaaaaa"),
            (&[("b", "nothing\n")], "", 1, "lost: pruned block"),
        ] {
            let dir = tempfile::tempdir()?;
            let ssot = format!("[docs]\nanchor_duplicates_grandfathered = [{known}]\n");
            write(&dir.path().join(SSOT), &ssot);
            write(&dir.path().join(LEDGER), &row);
            for (page, body) in pages {
                write(&dir.path().join(format!("{PAGES}/{page}.md")), body);
            }
            let done = manual(dir.path(), "landing --check").done()?;
            assert_eq!(done.code, code, "{pages:?} {done:?}");
            let (said, silent) = if code == 0 {
                (done.out, done.err)
            } else {
                (done.err, String::new())
            };
            has(&said, &[says])?;
            assert_eq!(silent, "", "{pages:?}");
        }
        let shipped = manual(repo(), "landing --check").done()?;
        assert_eq!((shipped.code, shipped.err.as_str()), (0, ""));
        has(&shipped.out, &["landing proofs intact"])
    }),
    (
        "the ledger follows comments, not the lines they stand on",
        || {
            const A: &str = "def alpha():\n# This function folds the heredoc into a single printf so the caller\n# never sees a partial write when the disk fills; keep it atomic.\n    return 1\n";
            const B: &str = "def beta():\n    return 2\n";
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let put = |code: &str| write(&root.join("mod.py"), code);
            let ledger = || -> Result<String, Box<dyn std::error::Error>> {
                manual(root, "ledger --write").ok()?;
                Ok(fs::read_to_string(root.join(LEDGER))?)
            };
            write(&root.join(SSOT), "[docs]\n");
            put(&format!("{A}\n{B}"));
            git(root, "init -q")?;
            git(root, "add -A")?;
            let first = ledger()?;
            let hash = cell(root, 5, |r| r[0] == "mod.py").ok_or("the comment has no row")?;
            let locate = format!("locate {hash}");
            let here = manual(root, &locate).ok()?;
            has(&here, &["mod.py:"])?;
            manual(root, "locate 000000000000").refused("000000000000")?;

            put(&format!("\n\n\n{B}\n\n{A}"));
            assert_eq!(ledger()?, first, "moved code changed the ledger");
            let there = manual(root, &locate).ok()?;
            has(&there, &["mod.py:"])?;
            assert_ne!(there, here);
            for changed in [
                format!("{A}\n{B}").replace("atomic", "atomic and synced"),
                format!("{A}\n# a brand new design note about beta ordering\n{B}"),
            ] {
                put(&changed);
                assert_ne!(ledger()?, first, "{changed}");
            }
            Ok(())
        },
    ),
    ("the harvest folder is an appendix with a ceiling", || {
        let harvest = setting(&["docs", "harvest"]);
        assert_eq!(harvest["end_state"].as_str(), Some("appendix"));
        assert!(harvest["max_files"].as_integer() > Some(0));
        let args = ["ratchet-monotone", "--root", "."];
        native("mios-gate").args(args).ok().map(drop)
    }),
    ("indexes that the build renders are not tracked", || {
        let budget = [
            "legibility",
            "file_budget",
            "domains",
            "projections",
            "rendered_untracked",
        ];
        let indexes = setting(&budget).as_array().unwrap();
        let steps = setting(&["generation", "sync", "steps"])
            .as_array()
            .unwrap();
        let calls = steps.iter().filter_map(|step| step.get("calls"));
        let calls: Vec<_> = calls.flat_map(|c| c.as_array().unwrap()).collect();
        let dir = tree(&[".gitignore"]);
        git(dir.path(), "init -q")?;
        for (path, step) in [
            (
                "usr/share/mios/reference/drift-gate-index.tsv",
                "gate-index",
            ),
            (
                "usr/share/mios/reference/pipeline-index.tsv",
                "pipeline-index",
            ),
            (
                "usr/share/mios/pipe-boundaries.manifest.json",
                "pipe-boundaries",
            ),
        ] {
            assert!(indexes.iter().any(|i| i.as_str() == Some(path)), "{path}");
            let renders = |call: &&toml::Value| {
                call["tool"].as_str() == Some("mios-gen") && call["args"][0].as_str() == Some(step)
            };
            assert!(calls.iter().any(renders), "no mios-gen call for {step}");
            git(dir.path(), &format!("check-ignore -q {path}"))?;
            assert!(files(&format!("^{path}$")).is_empty(), "{path} is tracked");
        }
        assert_eq!(indexes.len(), 3, "a new index needs its row here");
        assert!(git(
            dir.path(),
            "check-ignore -q usr/share/mios/names.generated.txt"
        )
        .is_err());
        Ok(())
    }),
    ("docs do not present a removed component as current", || {
        let policy = |key| setting(&["docs", "removed_components", key]);
        let allow = policy("allow").as_table().unwrap();
        for (path, why) in allow {
            assert!(
                !why.as_str().unwrap().trim().is_empty(),
                "{path}: no reason"
            );
            assert!(repo().join(path).exists(), "{path} is gone");
        }
        let mut scan = Vec::new();
        for top in policy("scan").as_array().unwrap() {
            let top = regex::escape(top.as_str().unwrap());
            let pages = files(&format!(r"^{top}(/.*\.md)?$"));
            assert!(!pages.is_empty(), "{top} matches no page");
            scan.extend(pages);
        }
        let allow: Vec<_> = allow.keys().map(String::as_str).collect();
        let shipped = removed_names(repo(), &scan, &allow);
        assert!(shipped.is_empty(), "{}", shipped.join("\n"));

        let dir = tempfile::tempdir()?;
        for (page, allow, found) in [
            (
                "Models are served by Ollama on localhost:11434.\n",
                &[][..],
                1,
            ),
            ("Ollama is retired; only API-compat remains.\n", &[], 0),
            ("Run it.\n\n\nOllama serves it.\nIt was retired.\n", &[], 0),
            ("Run ollama pull.\n\n\n\nIt is retired.\n", &[], 1),
            ("Run ollama pull.\n", &["old"], 0),
            ("Run ollama pull.\n", &["ol"], 1),
        ] {
            write(&dir.path().join("old/a.md"), page);
            let names = removed_names(dir.path(), &["old/a.md"], allow);
            assert_eq!(names.len(), found, "{page} {names:?}");
        }
        Ok(())
    }),
    (
        "the design page of MiOS-Metal only points at the shipped one",
        || {
            let page = text("docs/design/doc-mios-metal.md");
            let shipped = "usr/share/doc/mios/concepts/mios-metal-architecture.md";
            assert!(page.lines().count() < 20 && repo().join(shipped).is_file());
            has(page, &[shipped])
        },
    ),
    (
        "the tool index describes a link by the source that registers it",
        || {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            write(&root.join(SSOT), "[docs]\n");
            let page = root.join("usr/share/doc/mios/tools.md");
            let marker = "MIOS-GEN:index:bin/tool-*";
            write(&page, &format!("<!-- {marker} -->\n<!-- /{marker} -->\n"));
            let source = |hint: &str, rest: &str| format!("// AI-hint: {hint}\n{rest}\n");
            let literal = "pub const TOOLS: &[crate::Tool] = &[\n    (\"tool-a\", a),\n];";
            write(&root.join("src/a.rs"), &source("Does A.", literal));
            let named = "const NAME: &str = \"tool-b\";\nconst TOOLS: &[Tool] = &[(NAME, main)];";
            write(&root.join("src/b.rs"), &source("Does B.", named));
            write(&root.join("bin/tool-c"), "#!/bin/sh\n# AI-hint: Does C.\n");
            write(
                &root.join("src/tool-d-program/src/main.rs"),
                &source("Does D.", ""),
            );
            std::os::unix::fs::symlink("tool-d-program", root.join("bin/tool-d"))?;
            for name in ["tool-a", "tool-b", "tool-host"] {
                std::os::unix::fs::symlink("/usr/libexec/miosd", root.join("bin").join(name))?;
            }
            git(root, "init -q")?;
            git(root, "add .")?;
            manual(root, "render").ok()?;
            let page = fs::read_to_string(page)?;
            for row in [
                "tool-d` | Does D.",
                "tool-a` | Does A.",
                "tool-b` | Does B.",
                "tool-c` | Does C.",
            ] {
                assert!(page.contains(&format!("| `bin/{row} |")), "{page}");
            }
            assert!(!page.contains("tool-host"), "{page}");
            Ok(())
        },
    ),
    ("recovered sources keep the header the tagger reads", || {
        if !installed("python3") {
            return skip("no python3");
        }
        const TAGGER: &str = "import sys; sys.path.insert(0, 'usr/lib/mios')\nfrom mios_tools.ai_tag import existing_hint\nprint(bool(existing_hint(sys.stdin.read())))";
        for (path, line) in [
            ("tools/ps5-inventory.sh", 1),
            ("usr/libexec/mios/mios-dev-agents", 1),
            ("usr/lib/mios/agent-pipe/test_mios_conductor.py", 0),
            ("usr/share/mios/ventoy/autorun/mios-stage-icons.ps1", 0),
        ] {
            let source = text(path).trim_start_matches('\u{feff}');
            let lines: Vec<_> = source.lines().take(100).collect();
            assert!(lines[line].starts_with("# AI-hint"), "{path}");
            assert!(line == 0 || lines[0].starts_with("#!"), "{path}");
            let headers = source.lines().filter(|l| l.starts_with("# AI-hint"));
            assert_eq!(headers.count(), 1, "{path}: the header is repeated");
            let bare = lines
                .iter()
                .filter(|l| !l.contains("AI-hint") && !l.contains("AI-related"));
            let bare = bare.copied().collect::<Vec<_>>().join("\n");
            for (head, tagged) in [(lines.join("\n"), "True\n"), (bare, "False\n")] {
                let tagger = run("python3").args(["-Bc", TAGGER]).input(&head);
                assert_eq!(tagger.ok()?, tagged, "{path}");
            }
        }
        Ok(())
    }),
];

#[test]
fn the_manual_and_its_sources() {
    table(MANUAL);
}
