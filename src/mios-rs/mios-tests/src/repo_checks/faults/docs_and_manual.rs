// AI-hint: Planted faults for the checks of the drift gate on docs and manual.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;
use regex::Regex;

const SSOT: &str = "usr/share/mios/mios.toml";
const FLOOR: &str = "usr/share/mios/reference/doc-ratchet-floor.tsv";
const LEDGER: &str = "usr/share/mios/reference/manual-corpus.tsv";
const PORTS: &str = "usr/share/doc/mios/reference/ports-and-laws.md";
const SPEC: &str = "specs/engineering/2026-04-26-Artifact-ENG-002-Scripts-Index.md";
const MIOSD: &str = "tools/lib/miosd.sh";
const UNTAGGED: &str = "#!/bin/bash\ntrue\n";

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_docs_ratchet_monotone",
        base: Files(&[SSOT, FLOOR]),
        setup: &[],
        rows: &[
            (
                "a raised ceiling",
                &[Swap(SSOT, "\nmax_unmigrated_narrative = 0 ", "\nmax_unmigrated_narrative = 99999 ")],
                &["ceiling for 'max_unmigrated_narrative' in mios.toml (99999) exceeds recorded monotone floor in doc-ratchet-floor.tsv (0)"],
            ),
            (
                "a ceiling above the lowest one ever recorded",
                &[Swap(FLOOR, "max_unmigrated_narrative\t0", "max_unmigrated_narrative\t-1")],
                &["ceiling for 'max_unmigrated_narrative' in mios.toml (0) exceeds recorded monotone floor in doc-ratchet-floor.tsv (-1)"],
            ),
        ],
    },
    Fault {
        check: "check_doc_refs_resolve",
        base: Files(&[]),
        setup: &[Write(SSOT, "[docs]\nmax_stale_doc_refs = 0\n")],
        rows: &[
            (
                "a header that names a missing file",
                &[Write("automation/probe.sh", "#!/bin/sh\n# AI-hint: probe.\n# AI-related: automation/no-such.sh\ntrue\n")],
                &["1 stale reference(s) across 2 tracked file(s)", "automation/probe.sh: automation/no-such.sh"],
            ),
            (
                "a header that names settings and a ported tool",
                &[
                    Write("src/mios-rs/mios-runtime/src/port/probe.rs", "pub const TOOLS: &[crate::Tool] = &[(\"probe.py\", main)];\n"),
                    Link("usr/libexec/mios/probe.py", "../../bin/miosd"),
                    Write("automation/probe.sh", "#!/bin/sh\n# AI-related: usr/share/mios/mios.toml [docs] [a.b].c, usr/libexec/mios/probe.py\ntrue\n"),
                ],
                &[],
            ),
            (
                "settings of a missing file and a link that no program answers to",
                &[
                    Link("usr/libexec/mios/gone.py", "../../bin/miosd"),
                    Write("automation/probe.sh", "#!/bin/sh\n# AI-related: usr/share/mios/gone.toml [docs] [a.b].c, usr/libexec/mios/gone.py\ntrue\n"),
                ],
                &["2 stale reference(s)", "automation/probe.sh: usr/share/mios/gone.toml", "automation/probe.sh: usr/libexec/mios/gone.py"],
            ),
        ],
    },
    Fault {
        check: "check_doc_near_duplicates",
        base: Files(&[
            SSOT,
            "docs/design/operating-agreement.md",
            "usr/share/doc/mios/controls.md",
        ]),
        setup: &[],
        rows: &[(
            "a design document that is a copy of a shipped one",
            &[Link("docs/design/copy.md", "../../usr/share/doc/mios/controls.md")],
            &["near-duplicate docs (100% of the smaller file's lines are shared", "docs/design/copy.md and usr/share/doc/mios/controls.md"],
        )],
    },
    Fault {
        check: "check_manual_generated",
        base: Files(&[SSOT, MIOSD, PORTS]),
        setup: &[],
        rows: &[
            (
                "a changed cell in a derived table",
                &[Swap(PORTS, "| admin | ssh | ", "| admin | ssh | 9")],
                &["derived sections are stale", "check_manual_generated:   usr/share/doc/mios/reference/ports-and-laws.md"],
            ),
            (
                "prose outside the markers",
                &[Append(PORTS, "\nAuthored paragraph the generator must never touch.\n")],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_manual_generated",
        base: Rendered,
        setup: &[],
        rows: &[
            (
                "a missing chapter",
                &[Lost("usr/share/doc/mios/manual/ch01-introduction-and-core-concepts.md")],
                &["check_manual_generated:   usr/share/doc/mios/manual.md"],
            ),
            (
                "a design document without a hint",
                &[Swap("docs/design/operating-agreement.md", "AI-hint:", "Hint:")],
                &["index-strict: 1 tracked file(s) matching 'docs/design/*.md' have no AI-hint header, so the index would omit them: docs/design/operating-agreement.md"],
            ),
        ],
    },
    Fault {
        check: "check_manual_links",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a contents entry for no chapter",
                &[Append("usr/share/doc/mios/manual.md", "[gone](manual/ch01-does-not-exist.md#x)\n")],
                &["manual.md -> missing chapter file: manual/ch01-does-not-exist.md#x"],
            ),
            (
                "a chapter the contents never name",
                &[Write("usr/share/doc/mios/manual/ch99-orphan.md", "<!-- AI-hint: orphan. -->\n\n# Chapter 99\n")],
                &["chapter unreachable from the ToC: manual/ch99-orphan.md"],
            ),
        ],
    },
    Fault {
        check: "check_comment_landing",
        base: Files(&[MIOSD]),
        setup: &[
            Write(SSOT, "[docs]\n"),
            Write("usr/share/doc/mios/manual.md", "<!-- mios-src:0123456789ab from a.sh:1-2 -->\n"),
            Write(LEDGER, "a.sh\t1\t2\t2\t40\t0123456789ab\tMIGRATE\tmidsize-narrative\t\t0\tusr/share/doc/mios/manual.md\tmios-src:0123456789ab\t40\t1\n"),
        ],
        rows: &[(
            "a pruned comment its document does not hold",
            &[Append(LEDGER, "gone.sh\t1\t2\t2\t40\tfeedfacecafe\tMIGRATE\tmidsize-narrative\t\t0\tusr/share/doc/mios/manual.md\tmios-src:feedfacecafe\t40\t1\n")],
            &["lost: pruned block feedfacecafe (gone.sh) no longer lands in usr/share/doc/mios/manual.md"],
        )],
    },
    Fault {
        check: "check_header_integrity",
        base: Files(&[]),
        setup: &[Write("probe.sh", "true\n")],
        rows: &[
            (
                "a hint that swallowed the shebang",
                &[Write("automation/probe.sh", "# AI-hint: !/usr/bin/env bash A probe.\ntrue\n")],
                &["automation/probe.sh: the shebang was absorbed into the AI-hint"],
            ),
            (
                "no tracked file can be read",
                &[Lost("probe.sh")],
                &["git listed 1 tracked file(s) but not one could be read"],
            ),
        ],
    },
    Fault {
        check: "check_hint_coverage",
        base: Files(&[SSOT, MIOSD, "usr/libexec/mios/mios-ai-hint-coverage"]),
        setup: &[Write("automation/a.sh", "#!/bin/bash\n# AI-hint: A probe.\n")],
        rows: &[
            (
                "a file without a header",
                &[Write("automation/b.sh", UNTAGGED)],
                &[
                    "1 untagged > [ai_tag].max_untagged 0",
                    "automation/b.sh:1: taggable file has no AI-hint header",
                ],
            ),
            (
                "files beside expected test output and rendered agents",
                &[
                    Write("a/tests/snapshots/x.snap", "true\n"),
                    Write(".claude/agents/worker.md", "Work.\n"),
                    Write("a/tests/run.sh", UNTAGGED),
                    Write(".claude/hooks/x.sh", UNTAGGED),
                ],
                &[
                    "2 untagged > [ai_tag].max_untagged 0",
                    "a/tests/run.sh:1: taggable file has no AI-hint header",
                    ".claude/hooks/x.sh:1: taggable file has no AI-hint header",
                ],
            ),
            (
                "a ceiling above the count",
                &[Swap(SSOT, "\nmax_untagged = 0\n", "\nmax_untagged = 1\n")],
                &["max_untagged 1 leaves 1 file(s) of slack over the measured 0 untagged"],
            ),
        ],
    },
    Fault {
        check: "check_standardize_docs",
        base: Files(&["VERSION", SPEC]),
        setup: &[],
        rows: &[(
            "a line after the standard footer",
            &[Append(SPEC, "\n<!-- unstandardized line -->\n")],
            &["UNSTANDARDIZED: specs/engineering/2026-04-26-Artifact-ENG-002-Scripts-Index.md does not match"],
        )],
    },
    Fault {
        check: "check_sync_wiki",
        base: Files(&["VERSION", SPEC]),
        setup: &[],
        rows: &[(
            "a stale version",
            &[Swap(SPEC, "\"version\": \"", "\"version\": \"9")],
            &["embeds are STALE (1 files require sync: specs/engineering/2026-04-26-Artifact-ENG-002-Scripts-Index.md)"],
        )],
    },
    Fault {
        check: "check_adr_index",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a hand-written row",
                &[Append("ADR.md", "\n| 9999 | hand-edited row | accepted | | | |\n")],
                &["ADR.md is stale -- run mios-gen adr-index"],
            ),
            (
                "a decision that cites a setting nobody has",
                &[Swap("usr/share/doc/mios/adr/0016-blade-node-topology.md", ", security.luks]", ", security.none]")],
                &["0016-blade-node-topology.md: ssot_keys entry `security.none` resolves to no table or key"],
            ),
        ],
    },
    Fault {
        check: "check_fluff_tokens",
        base: Files(&[]),
        setup: &[Write("automation/a.sh", "#!/bin/bash\necho \"build finished\"\n")],
        rows: &[
            (
                "a commented-out line",
                &[Write("automation/b.sh", "#!/bin/bash\n# echo \"build successfully\"\n")],
                &[],
            ),
            (
                "praise",
                &[Write("automation/b.sh", "#!/bin/bash\necho \"build finished successfully\"\n")],
                &["<root>/automation/b.sh:2: contains 'successfully'"],
            ),
            (
                "a bare Done",
                &[Write("automation/b.sh", "#!/bin/bash\n\nlog \"Done\"\n")],
                &["<root>/automation/b.sh:3: contains bare 'Done'"],
            ),
            (
                "a cheer",
                &[Write("automation/b.sh", "#!/bin/bash\nwarn \"it worked!\"\n")],
                &["<root>/automation/b.sh:2: contains trailing '!'"],
            ),
        ],
    },
];

pub const CASES: &[Case] = &[
    (
        "check_docs_ratchet: a story in a comment and a stale reference",
        || {
            // The shipped limits alone: the comments of mios.toml would be counted too.
            let mut limits = settings().clone();
            limits.retain(|table, _| ["docs", "ai_tag"].contains(&table));
            let tree = Tree::new(&Files(&[]), &[])?;
            let with = |changes: &[(&str, &str)]| -> Check {
                tree.put(SSOT, &toml::to_string(&limits)?)?;
                changes
                    .iter()
                    .try_for_each(|(path, text)| tree.put(path, text))?;
                tree.git(&["add", "-A"]).map(drop)
            };
            with(&[])?;
            green(&tree, "check_docs_ratchet", "documentation ratchet holding")?;
            let story = "#!/usr/bin/env bash
# The operator hit a regression here previously and the root cause was a race.
# This was reverted once, then reinstated with a different invariant entirely.
# See ADR-0004 and Law 8 for why the projection must never be bypassed here.
# Previously the alternative was rejected because it degraded the serving lane.
# The rationale is recorded so the next reader does not repeat the experiment.
# An incident followed and the operator asked for this guard to remain in place.
true
";
            with(&[("automation/a.sh", story)])?;
            red(
                &tree,
                "check_docs_ratchet",
                &[
                    "narrative=1/0",
                    "unmigrated narrative comment blocks 1 > ceiling 0",
                ],
            )?;
            with(&[(
                "automation/a.sh",
                "#!/usr/bin/env bash\n# AI-related: automation/no-such.sh\ntrue\n",
            )])?;
            red(
                &tree,
                "check_docs_ratchet",
                &[
                    "narrative=0/0",
                    "stale-refs=1/0",
                    "stale references 1 > ceiling 0",
                ],
            )
        },
    ),
    ("check_manual_ledger: a hand-edited word count", || {
        let tree = Tree::new(
            &Files(&[MIOSD, "tools/lib/native.sh"]),
            &[&[Write(SSOT, "[docs]\n")]],
        )?;
        let write = miosd("mios-manual").env("MIOS_NATIVE_BIN_DIR", programs());
        write
            .args([
                "--root".as_ref(),
                tree.root(),
                "ledger".as_ref(),
                "--write".as_ref(),
            ])
            .ok()?;
        tree.git(&["add", "-A"])?;
        green(
            &tree,
            "check_manual_ledger",
            "manual-corpus.tsv up to date (",
        )?;
        let ledger = tree.text(LEDGER);
        let mut lines: Vec<String> = ledger.lines().map(str::to_owned).collect();
        let mut cells: Vec<&str> = lines[1].split('\t').collect();
        let words = (cells[4].parse::<u32>()? + 1).to_string();
        cells[4] = &words;
        lines[1] = cells.join("\t");
        tree.put(LEDGER, &(lines.join("\n") + "\n"))?;
        red(
            &tree,
            "check_manual_ledger",
            &["usr/share/mios/reference/manual-corpus.tsv is stale"],
        )
    }),
    ("check_manpages: pages that differ from mios.toml", || {
        const PAGE: &str = "usr/share/man/man1/mios.1";
        let tree = Tree::new(&Files(&[SSOT]), &[])?;
        green(&tree, "check_manpages", "usr/share/man matches the SSOT")?;
        assert!(
            !tree.root().join("usr/share/man").exists(),
            "the check wrote pages"
        );
        mios_gen(&tree, "render-manpages")?;
        green(&tree, "check_manpages", "usr/share/man matches the SSOT")?;
        let page = tree.text(PAGE);
        let differs = [
            "man pages out of sync with the SSOT",
            "check_manpages:   usr/share/man/man1/mios.1",
        ];
        tree.put(
            PAGE,
            &(page.clone() + ".PP\nan edit the SSOT does not describe\n"),
        )?;
        red(&tree, "check_manpages", &differs)?;
        fs::remove_file(tree.root().join(PAGE))?;
        red(&tree, "check_manpages", &differs)?;
        tree.put(PAGE, &page)?;
        let lowered = Regex::new("(?m)^max_stub_verb_pages *=.*$")?;
        tree.put(
            SSOT,
            &lowered.replace(&tree.text(SSOT), "max_stub_verb_pages = 0"),
        )?;
        red(&tree, "check_manpages", &["1 verb man page(s) carry only the stub description, over the [docs].max_stub_verb_pages ceiling of 0"])
    }),
    (
        "check_comment_lex_equivalence: a lexer that finds no comment, and none at all",
        || {
            let mut tree = Tree::new(&Files(&["tools/lib/native.sh"]), &[])?;
            const CHECK: &str = "check_comment_lex_equivalence";
            green(&tree, CHECK, "both comment lexers agree on 1 ")?;
            let bin = tree.root().join("bin");
            fs::create_dir(&bin)?;
            symlink(programs().join("mios-gate"), bin.join("mios-gate"))?;
            tree.env
                .push(("MIOS_NATIVE_BIN_DIR", bin.display().to_string()));
            green(&tree, CHECK, "SKIPPED: mios-comment-lex")?;
            tree.make(
                &Program("bin/mios-comment-lex", "#!/bin/sh\necho '[]'\n"),
                false,
            )?;
            let says = [
                "1 files lex differently:",
                "tools/lib/native.sh: ",
                " vs 0 native blocks",
            ];
            red(&tree, CHECK, &says)?;
            tree.make(
                &Program("bin/mios-comment-lex", "#!/bin/sh\nexit 3\n"),
                false,
            )?;
            red(
                &tree,
                CHECK,
                &["native lexer execution failed: exit status: 3"],
            )?;
            fs::remove_file(bin.join("mios-comment-lex"))?;
            // Not Tree::gate, which skips a case when a program is not built.
            let gate = run("bash")
                .args([GATE, CHECK])
                .env("MIOS_DRIFT_CHECK_ROOT", tree.root())
                .env("MIOS_NATIVE_BIN_DIR", bin)
                .env("MIOS_DRIFT_REQUIRE_TOOLS", "1");
            let said =
                gate.refused("mios-comment-lex is not built, so the lexers were never compared")?;
            has(&said, &["VIOLATION: check_comment_lex_equivalence"])
        },
    ),
    (
        "check_roadmap_index: a wrong count of finished work",
        || {
            let tree = Tree::new(&Files(&["ROADMAP.md", SSOT]), &[])?;
            for decision in files("^usr/share/doc/mios/adr/") {
                tree.put(decision, text(decision))?;
            }
            mios_gen(&tree, "roadmap-index")?;
            green(&tree, "check_roadmap_index", "roadmap index in sync")?;
            let count = Regex::new(r"\*\*Done\*\*: [0-9]+")?;
            let roadmap = tree.text("ROADMAP.md");
            assert!(
                count.is_match(&roadmap),
                "ROADMAP.md counts no finished work"
            );
            tree.put(
                "ROADMAP.md",
                &count.replace_all(&roadmap, "**Done**: 99999"),
            )?;
            red(
                &tree,
                "check_roadmap_index",
                &[
                    "DRIFT detected: ROADMAP.md index is stale",
                    "roadmap index is STALE",
                ],
            )
        },
    ),
];

fn green(tree: &Tree, check: &str, says: &str) -> Check {
    let done = tree.gate(check)?;
    if done.code != 0 {
        return Err(format!("was refused:\n{}", done.out).into());
    }
    has(&done.out, &[says])
}

fn red(tree: &Tree, check: &str, says: &[&str]) -> Check {
    let wrong = judge(&tree.gate(check)?, &HashSet::new(), 0, says);
    wrong.map_or(Ok(()), |why| Err(why.into()))
}

fn mios_gen(tree: &Tree, command: &str) -> Check {
    let program = programs().join("mios-gen");
    if !program.is_file() {
        return skip("mios-gen is not built");
    }
    run(program)
        .args([command, "--root"])
        .args([tree.root()])
        .ok()
        .map(drop)
}
