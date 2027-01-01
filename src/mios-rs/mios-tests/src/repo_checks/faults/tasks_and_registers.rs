// AI-hint: Planted faults for the checks of the drift gate on tasks and registers.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const FAULT_LIST: &str = "src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs";
const FAULT_TOPIC: &str = "src/mios-rs/mios-tests/src/repo_checks/faults/probe.rs";
const SSOT: &str = "usr/share/mios/mios.toml";
const POSTCHECK: &str = "automation/99-postcheck.sh";
const STORE: &str = "tasks.jsonl";
const LIST: &str = "TASKS.md";
const RECORD: &str = "usr/lib/mios/schemas/task-record.schema.json";
const NAMES: &str = "usr/share/mios/names.generated.txt";
const REFERENCED: &str = "usr/share/mios/referenced_names.txt";

const POLICY: Do = Write(
    SSOT,
    "[tasks]\nschema_from = \"task_10\"\nmax_duplicate_ids = 0\n[tasks.store]\npath = \"tasks.jsonl\"\n",
);
const TASK_STORE: &str = r#"[tasks.store]
path = "tasks.jsonl"
schema = "usr/lib/mios/schemas/task-record.schema.json"
doc = "TASKS.md"
retired = [".devloop/tasks.jsonl"]
migrated = 4
migrated_sha256 = "b24618211016e0a29e0d355179e905f1e4e5da5ac988be2d5bc297d5c4920db2"
frozen = [{ source = "MiOS:AGY-TASKS.md", bytes = 30, sha256 = "f2bf936e7940f8273bc4c4bcf93b4e46a896803ab229212e4bd9e177aa12bbd1" }]
numbered = 4
purged = ['T-[0-9]{3,4}']
"#;
const LIMITS: &str = r#"[legibility]
max_automation_phases = 1
max_bootstrap_files = 5
max_directories = 9
max_libexec_verbs = 0
max_ps_lines = 0
max_shell_lines = 1
max_tooling_python_lines = 1
max_top_level_entries = 9
max_tracked_files = 3
max_tracked_mb = 1
max_tree_depth = 5
ratchet_headroom_files = 0
ratchet_headroom_lines_pct = 0
[legibility.file_budget]
target_tracked_files = 9
target_bootstrap_files = 5
order = ["automation", "dependency", "misc"]
[legibility.file_budget.domains.automation]
max_files = 1
target_files = 1
globs = ["automation/*"]
[legibility.file_budget.domains.dependency]
max_files = 0
target_files = 0
globs = ["usr/share/mios/vendored/*"]
[legibility.file_budget.domains.misc]
max_files = 5
target_files = 5
globs = ["*"]
"#;
const SMALL_GATE: &str =
    "check_alpha() { :; }\nmain() {\n    check_alpha\n}\n_alias() {\n    check_alpha\n}\n";
const READER: &str = "#!/usr/bin/env python3\nimport tomllib\nd = tomllib.load(open(\"usr/share/mios/mios.toml\", \"rb\"))\nr = d[\"ssot_tables\"]\nu = d[\"used_tbl\"]\n";
/// A store of one task that owns a retired list; the text is that list as JSON has it.
macro_rules! frozen {
    ($number:literal, $list:literal, $text:literal) => {
        Write(
            STORE,
            concat!(
                "{\"number\": ",
                $number,
                ", \"provenance\": {\"sources\": [{\"file\": \"MiOS:",
                $list,
                "\", \"offset\": 0, \"text\": \"",
                $text,
                "\"}]}}\n"
            ),
        )
    };
}
/// The start of a script that parses the SSOT.
macro_rules! reads {
    ($rest:literal) => {
        Write(
            "tools/more.py",
            concat!("#!/usr/bin/env python3\nimport tomllib\nd = tomllib.load(open(\"usr/share/mios/mios.toml\", \"rb\"))\n", $rest),
        )
    };
}
const DEAD: Do = Append(SSOT, "[dead_tbl]\nunused_key = \"nothing reads this\"\n");
const DEAD_SAID: &str = "SSOT table [dead_tbl] has no access-shaped consumer";

const Q17: &str = "Q17 vendor posture must keep all three prompt-injection modes in audit and provenance_taint=true";

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_negative_coverage",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[testing.negative_coverage_exempt]\nmax_exempt = 1\nexempt = [\"check_b\"]\n"),
            Write("automation/98-drift-checks.sh", "main() {\n    _run_check check_a\n    _run_check check_b\n}\n"),
            Write(FAULT_LIST, "\n    probe::FAULTS,\n"),
            Write(FAULT_TOPIC, "pub const FAULTS: &[Fault] = &[Fault { check: \"check_a\", rows: &[(\"x\", &[], &[\"why\"])] }];\n"),
        ],
        rows: &[
            (
                "a check that a row only accepts",
                &[Swap(FAULT_TOPIC, "&[\"why\"]", "&[]")],
                &["check_a: no planted fault in src/mios-rs/mios-tests/src/repo_checks/faults turns it red"],
            ),
            (
                "a topic that is not in the table",
                &[Write(FAULT_LIST, "mod probe;\n")],
                &["faults/probe.rs: its FAULTS are not in the table of mod.rs"],
            ),
            (
                "a longer list of exemptions",
                &[Swap(SSOT, "\"check_b\"", "\"check_b\", \"check_c\"")],
                &["holds 2 checks, above its shrink-only ceiling max_exempt=1", "'check_c' is no check"],
            ),
        ],
    },
    Fault {
        check: "check_task_ids",
        base: Files(&[SSOT, RECORD]),
        setup: &[Write(STORE, "")],
        rows: &[
            (
                "words that only look like an old task id",
                &[Write(
                    "ROADMAP.md",
                    "F-35, UTF-8 and SHA-256 are not task ids; task_1 is one.\n",
                )],
                &[],
            ),
            (
                "an old task id in a tracked file",
                &[Write("ROADMAP.md", concat!("# Roadmap\nsee ", "AGY", "-1601\n"))],
                &[concat!("ROADMAP.md:2: ", "AGY", "-1601 is a purged task id")],
            ),
        ],
    },
    Fault {
        check: "check_task_schema",
        base: Files(&[]),
        setup: &[
            POLICY,
            frozen!(12, "AGY-TASKS.md", r"## task_12 -- a\n**Goal:** x\n**What+How:** x\n**Where:** x\n**Verify:** x\n**Do NOT:** x\n**Done When:** x\n**Why:** x\n**Dep:** task_12\n"),
        ],
        rows: &[(
            "a task without Verify that depends on no task",
            &[
                Swap(STORE, r"**Verify:** x\n", ""),
                Swap(STORE, "**Dep:** task_12", "**Dep:** task_42424242"),
            ],
            &[
                "task_12: missing **Verify:**",
                "task_12: **Dep:** names task_42424242, which does not exist",
            ],
        )],
    },
    Fault {
        check: "check_tasks_status_parity",
        base: Files(&[]),
        setup: &[
            POLICY,
            frozen!(1, "TASKS.md", r"| task_1 | P1 | done |\n## task_1 -- A\n**Status:** done\n"),
        ],
        rows: &[
            (
                "a table that contradicts the task's section",
                &[Swap(STORE, "| P1 | done |", "| P1 | pending |")],
                &["task_1: summary table says 'pending', the task section says 'done'"],
            ),
            (
                "a table that does not know the status",
                &[Swap(STORE, "| P1 | done |", "| P1 | ? |")],
                &["task_1: summary table says '?' while the task section says 'done'"],
            ),
        ],
    },
    Fault {
        check: "check_agy_tasks",
        base: Files(&[]),
        setup: &[
            POLICY,
            frozen!(1, "AGY-TASKS.md", r"## task_1 -- A\n"),
        ],
        rows: &[
            (
                "a second heading for a task",
                &[Swap(STORE, r"-- A\n", r"-- A\n## task_1 -- Again\n")],
                &["task_1 is defined multiple times (line 1, line 2)"],
            ),
            (
                "a task that depends on no task",
                &[Swap(STORE, r"-- A\n", r"-- A\n**Dep:** task_99999999\n")],
                &["line 2 has dangling dependency reference task_99999999"],
            ),
        ],
    },
    Fault {
        check: "check_no_new_task_tests",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[
            (
                "one more test named after a task",
                &[Swap(SSOT, "\nmax_task_test_files = ", "\nmax_task_test_files = 0 # "), Loose("tests/test-task-99999-x.py", "")],
                &["tests/test-task-99999-x.py"],
            ),
            (
                "no ceiling",
                &[Swap(SSOT, "\nmax_task_test_files = ", "\nmax_renamed = ")],
                &["[tests].max_task_test_files is missing"],
            ),
        ],
    },
    Fault {
        check: "check_legibility_ratchet",
        base: Files(&[]),
        setup: &[
            Write(SSOT, LIMITS),
            Write("automation/01-a.sh", "#\n"),
            Write("tools/a.py", "#\n"),
            Env("MIOS_BOOTSTRAP_ROOT", "<root>"),
        ],
        rows: &[
            (
                "one more line of shell",
                &[Append("automation/01-a.sh", "#\n")],
                &["shell_lines = 2, over the floor of 1"],
            ),
            (
                "one more line of tooling Python",
                &[Append("tools/a.py", "#\n")],
                &["tooling_python_lines = 2, over the floor of 1"],
            ),
            (
                "a test beside its tool is no tooling",
                &[
                    Swap(SSOT, "max_tracked_files = 3", "max_tracked_files = 4"),
                    Write("tools/test-a.py", "#\n#\n#\n"),
                ],
                &[],
            ),
            (
                "a new file counts for its domain and for the whole",
                &[Write("automation/a.conf", "")],
                &[
                    "files.automation = 2, over the floor of 1",
                    "tracked_files = 4, over the floor of 3",
                ],
            ),
            (
                "a new vendored file",
                &[Write("usr/share/mios/vendored/a.whl", "")],
                &["files.dependency = 1, over the floor of 0"],
            ),
        ],
    },
    Fault {
        check: "check_law_enforcers",
        base: Files(&[SSOT, GATE, POSTCHECK]),
        setup: &[],
        rows: &[
            (
                "a drift check that does not exist",
                &[Swap(SSOT, ":check_usr_over_etc", ":check_nonexistent_bogus_law")],
                &["enforced_by names check_nonexistent_bogus_law"],
            ),
            (
                "a marker only in a comment after the script's exit",
                &[
                    Swap(SSOT, "99-postcheck.sh:UNIFIED-AI-REDIRECTS", "99-postcheck.sh:item14"),
                    Append(POSTCHECK, "\n# References for laws: item14\n"),
                ],
                &["enforced_by names item14", "only in a comment or after"],
            ),
            (
                "a marker that is nowhere",
                &[Swap(
                    SSOT,
                    "99-postcheck.sh:BARE-SAFE-ENV",
                    "99-postcheck.sh:NO-SUCH-MARKER-ANYWHERE",
                )],
                &["enforced_by names NO-SUCH-MARKER-ANYWHERE"],
            ),
            (
                "the second of two checks does not exist",
                &[Swap(
                    SSOT,
                    "check_dag_integrity,check_firstboot_degrade_open",
                    "check_dag_integrity,check_never_defined_anywhere",
                )],
                &["enforced_by names check_never_defined_anywhere"],
            ),
            (
                "an enforcer of an unknown kind",
                &[Swap(
                    SSOT,
                    "98-drift-checks.sh:check_no_hardcode",
                    "somewhere-else.sh:check_no_hardcode",
                )],
                &["enforcer kind \"somewhere-else.sh\" cannot be verified"],
            ),
        ],
    },
    Fault {
        check: "check_registrations",
        base: Files(&[SSOT]),
        setup: &[Write(
            GATE,
            "check_alpha() { :; }\ncheck_beta() { :; }\nmain() {\n    check_alpha\n    check_beta\n}\n",
        )],
        rows: &[
            (
                "a check that main() no longer calls",
                &[Swap(GATE, "    check_beta\n", "")],
                &["check_beta is defined in automation/98-drift-checks.sh but not dispatched from main()"],
            ),
            (
                "a check tool that nothing calls",
                &[Write("tools/check-fixture.py", "pass\n")],
                &["tools/check-fixture.py is called by nothing"],
            ),
        ],
    },
    Fault {
        check: "check_gate_registry",
        base: Files(&[]),
        setup: &[Write(GATE, SMALL_GATE), Write("tools/a.py", "pass\n")],
        rows: &[
            (
                "a check defined twice",
                &[Append(GATE, "check_alpha() { :; }\n")],
                &["duplicate function definition: check_alpha"],
            ),
            (
                "a check that main() does not call",
                &[Append(GATE, "check_unregistered_dummy() { :; }\n")],
                &["not registered in main(): check_unregistered_dummy"],
            ),
            (
                "a call to no check",
                &[Swap(GATE, "main() {\n", "main() {\n    check_undefined_dummy\n")],
                &["main() calls undefined check: check_undefined_dummy"],
            ),
            (
                "a drift tool the gate does not name",
                &[Write("tools/check-fixture.py", "# AI-hint: A drift check.\npass\n")],
                &["tools/check-fixture.py claims drift-check identity"],
            ),
            (
                "an empty gate",
                &[Write(GATE, "")],
                &["expected one closed column-zero main() function"],
            ),
            (
                "the program that judges is missing",
                &[Env("MIOS_NATIVE_BIN_DIR", "<root>/missing")],
                &["requires native mios-gate"],
            ),
        ],
    },
    Fault {
        check: "check_spec_coverage",
        base: Whole,
        setup: &[],
        rows: &[(
            "a setting of the installer that it never reads",
            &[Swap(
                SSOT,
                "\n[colors]\n",
                "\n[colors]\nspec_probe_unread = \"#010203\"\n",
            )],
            &["colors.spec_probe_unread applies to mios-xbox but its pipeline never reads it"],
        )],
    },
    Fault {
        check: "check_ssot_consumer_keys",
        base: Files(&[]),
        setup: &[
            Write(
                SSOT,
                "[lock_tbl]\nneeds_key = true\n[ssot_consumers]\nunresolved = []\nmax_unresolved = 0\n",
            ),
            Write(
                "usr/lib/mios/a.py",
                "x = (_toml_section(\"lock_tbl\") or {}).get(\"needs_key\")\n",
            ),
        ],
        rows: &[
            (
                "a setting renamed under its reader",
                &[Swap(SSOT, "needs_key", "needs_key_renamed")],
                &["lock_tbl.needs_key is read at usr/lib/mios/a.py:1 and is declared NOWHERE"],
            ),
            (
                "a raised ceiling does not cover it",
                &[
                    Swap(SSOT, "needs_key", "needs_key_renamed"),
                    Swap(SSOT, "max_unresolved = 0", "max_unresolved = 999"),
                ],
                &[
                    "lock_tbl.needs_key is read at usr/lib/mios/a.py:1 and is declared NOWHERE",
                    "max_unresolved is still 999",
                ],
            ),
            (
                "no register",
                &[Write(SSOT, "[lock_tbl]\nneeds_key = true\n")],
                &["[ssot_consumers] is absent"],
            ),
        ],
    },
    Fault {
        check: "check_no_inert_ssot_tables",
        base: Files(&[]),
        setup: &[
            Write(
                SSOT,
                "[ssot_tables]\nmax_unconsumed = 1\nunconsumed = [\n  \"idle_tbl\",\n]\n[idle_tbl]\na = 1\n[used_tbl]\nb = 1\n",
            ),
            Write("tools/read.py", READER),
        ],
        rows: &[
            ("a table nothing reads", &[DEAD], &[DEAD_SAID]),
            (
                "a dictionary of the same name is no reader",
                &[
                    DEAD,
                    Write(
                        "usr/libexec/mios/decoy.py",
                        "#!/usr/bin/env python3\n\"\"\"Reads usr/share/mios/mios.toml elsewhere.\"\"\"\nd = compute()\nif d[\"dead_tbl\"]:\n    pass\n",
                    ),
                ],
                &[DEAD_SAID],
            ),
            (
                "a Rust test is no reader",
                &[DEAD, Write("src/mios-rs/mios-tests/src/a.rs", "fn a() {\n    at(&config, \"dead_tbl\");\n}\n")],
                &[DEAD_SAID],
            ),
            (
                "a raised ceiling does not cover it",
                &[DEAD, Swap(SSOT, "max_unconsumed = 1", "max_unconsumed = 999")],
                &[DEAD_SAID, "[ssot_tables].max_unconsumed = 999 exceeds"],
            ),
            (
                "a registered table that is read",
                &[reads!("y = d[\"idle_tbl\"]\n")],
                &["entry `idle_tbl` has a consumer now"],
            ),
            (
                "a comment and a docstring read nothing",
                &[reads!("# example: d.get(\"idle_tbl\") or d[\"idle_tbl\"] or _toml_section(\"idle_tbl\")\ndef f():\n    \"\"\"Reads d[\"idle_tbl\"] and d.get(\"idle_tbl\").\"\"\"\n    return 0\n")],
                &[],
            ),
            (
                "a key of another table with that name",
                &[reads!("u = d[\"used_tbl\"]\ny = u.get(\"idle_tbl\")\nz = d[\"used_tbl\"][\"idle_tbl\"]\nw = d.get(\"used_tbl\", {}).get(\"idle_tbl\")\n")],
                &[],
            ),
            (
                "a register padded with a table that is read",
                &[Swap(SSOT, "  \"idle_tbl\",", "  \"used_tbl\",")],
                &["entry `used_tbl` has a consumer now"],
            ),
            (
                "a table dropped from the register",
                &[Swap(SSOT, "  \"idle_tbl\",\n", "")],
                &["SSOT table [idle_tbl] has no access-shaped consumer"],
            ),
            (
                "no register",
                &[Write(SSOT, "[idle_tbl]\na = 1\n[used_tbl]\nb = 1\n")],
                &["[ssot_tables] is absent"],
            ),
        ],
    },
    Fault {
        check: "check_mios_toml_integrity",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[
            (
                "a truncated file",
                &[Write(SSOT, "[versions]\na = 1\n")],
                &["usr/share/mios/mios.toml line count (2) is below minimum baseline (9000)"],
            ),
            (
                "a control against prompt injection that ships switched off",
                &[Swap(SSOT, "\nquarantine_mode", "\n# quarantine_mode")],
                &[Q17],
            ),
            (
                "the same, enforcing a rule nobody has measured",
                &[Swap(SSOT, "\nrule_of_two_mode = \"audit\"", "\nrule_of_two_mode = \"enforce\"")],
                &[Q17],
            ),
            (
                "the same, with callers not checked",
                &[Swap(SSOT, "\nprincipal_bind_mode  = \"audit\"", "\nprincipal_bind_mode  = \"\"")],
                &[Q17],
            ),
            (
                "the same, with text from outside not marked",
                &[Swap(SSOT, "\nprovenance_taint = true", "\nprovenance_taint = \"true\"")],
                &[Q17],
            ),
        ],
    },
];

pub const CASES: &[Case] = &[
    (
        "check_task_store: a list that lost or changed a task",
        task_store,
    ),
    (
        "check_legacy_archive: a stray file in the store",
        legacy_archive,
    ),
    (
        "check_legibility_ratchet: the shipped domains",
        shipped_domains,
    ),
    (
        "check_names_registry: stale projections and a lost reader",
        || names_registry("check_names_registry"),
    ),
    (
        "check_names_registry_equivalence: stale projections and a lost reader",
        || names_registry("check_names_registry_equivalence"),
    ),
];

/// Name, file, how it changes, and every text the check must say.
type Plant = (
    &'static str,
    &'static str,
    fn(&str) -> String,
    &'static [&'static str],
);

/// Makes each change on a tree the check accepts, takes it back, and names every plant that was not refused for its reason.
/// The check must not write into the tree either.
fn plants(tree: &Tree, check: &str, plants: &[Plant]) -> Check {
    let clean = tree.gate(check)?;
    if clean.code != 0 {
        return Err(format!("red on a clean tree:\n{}", clean.out).into());
    }
    let before = lines(&clean.out);
    let mut wrong = Vec::new();
    for (name, path, change, says) in plants {
        let file = tree.root().join(path);
        let was = fs::read_to_string(&file).ok();
        let now = change(was.as_deref().unwrap_or_default());
        if was.as_deref() == Some(&*now) {
            return Err(format!("[{name}] nothing to change in {path}").into());
        }
        tree.put(path, &now)?;
        let done = tree.gate(check)?;
        let why = judge(&done, &before, clean.code, says)
            .or((tree.text(path) != now).then(|| format!("{check} changed {path}")));
        wrong.extend(why.map(|why| format!("[{name}] {why}")));
        match was {
            Some(was) => tree.put(path, &was)?,
            None => fs::remove_file(&file)?,
        }
    }
    match wrong.is_empty() {
        true => Ok(()),
        false => Err(wrong.join("\n").into()),
    }
}

/// Four migrated tasks: two own the frozen list, one archived an edge to the first, one came from an unfrozen list.
fn task_store() -> Check {
    let slices = [
        (
            "MiOS:AGY-TASKS.md",
            "section",
            0,
            "",
            "## task_1 -- a\n",
            "78355b14d461541426ade5253567e1161731000401a10545228df3021f441818",
        ),
        (
            "MiOS:AGY-TASKS.md",
            "section",
            15,
            "task_1",
            "## task_2 -- b\n",
            "824c114f9d312c92f30ab743177cd454bc41e4034afce44cccd7857c266ab44b",
        ),
        (
            "MiOS:lane.jsonl",
            "jsonl",
            0,
            "",
            "{\"id\": \"task_3\", \"archived_dependencies\": [\"task_1\"]}\n",
            "99361d63a13595eca74a3c6720f10b84a2a20f124ed4373226ebde4f251d8bd3",
        ),
        (
            "other:ROADMAP.md",
            "list-item",
            0,
            "",
            "- moved\n",
            "4f79ba89a5abee643951b05943505f9da3680fa4297192c870e19873016e3dc2",
        ),
    ];
    let mut store = String::new();
    for (n, (file, kind, offset, after, text, sha256)) in (1..).zip(slices) {
        store += &serde_json::json!({
            "id": format!("task_0000000000000000000000000{n}"), "object": "task", "number": n,
            "type": "task", "title": format!("task {n}"), "status": "pending",
            "provenance": {
                "origin": file, "also_in": [], "conflicts": [], "classification": "mios-source",
                "sources": [{"file": file, "kind": kind, "offset": offset, "length": text.len(),
                    "sha256": sha256, "after": after, "text": text}],
            },
        })
        .to_string();
        store.push('\n');
    }
    let tree = Tree::new(&Files(&[RECORD]), &[&[Write(SSOT, TASK_STORE)]])?;
    tree.put(STORE, &store)?;
    for step in ["fmt", "render"] {
        let run = run(programs().join("mios-task")).args([step, "--root"]);
        run.args([tree.root()]).ok()?;
    }
    plants(
        &tree,
        "check_task_store",
        &[
            (
                "a task twice",
                STORE,
                |t| t.to_owned() + t.lines().nth(1).unwrap() + "\n",
                &["duplicate id task_00000000000000000000000002"],
            ),
            (
                "a task line of TASKS.md edited by hand",
                LIST,
                |t| t.replacen("- `task_1` ", "- `task_1` HAND-EDITED ", 1),
                &["HAND-EDITED"],
            ),
            (
                "a dropped task",
                STORE,
                |t| t.split_once('\n').unwrap().1.to_owned(),
                &["record task_1 was dropped"],
            ),
            (
                "a retired store",
                ".devloop/tasks.jsonl",
                |_| "{\"id\": \"task_1\"}\n".to_owned(),
                &["retired task store present: .devloop/tasks.jsonl"],
            ),
            (
                "an edited slice of a retired list",
                STORE,
                |t| t.replace("## task_2 -- ", "## task_2 rewritten history -- "),
                &["MiOS:AGY-TASKS.md: the slice task_2 owns at offset 15 was edited"],
            ),
            (
                "an archived edge that blocks again",
                STORE,
                |t| {
                    let (before, third) = t.split_at(
                        t.find("{\"id\": \"task_00000000000000000000000003\"")
                            .unwrap(),
                    );
                    before.to_owned()
                        + &third.replacen(
                            "\"depends_on\": []",
                            "\"depends_on\": [\"task_00000000000000000000000001\"]",
                            1,
                        )
                },
                &["task_3: depends_on task_1 is an edge the lane file archived"],
            ),
            (
                "a task swapped for one without a source",
                STORE,
                |t| {
                    let (before, fourth) = t.split_at(
                        t.find("{\"id\": \"task_00000000000000000000000004\"")
                            .unwrap(),
                    );
                    let (head, _) = fourth.split_once("\"sources\": ").unwrap();
                    let head = head.replace(
                        "task_00000000000000000000000004",
                        "task_7ZZZZZZZZZZZZZZZZZZZZZZZZZ",
                    );
                    before.to_owned()
                        + &head.replace("\"number\": 4", "\"number\": 999999")
                        + "\"sources\": []}}\n"
                },
                &["task_999999: a migrated record with no provenance.sources"],
            ),
            (
                "a number given twice",
                STORE,
                |t| t.replace("\"number\": 4", "\"number\": 3"),
                &["duplicate number 3"],
            ),
            (
                "a renumbered task",
                STORE,
                |t| t.replace("\"number\": 1", "\"number\": 5"),
                &["not [tasks.store].migrated_sha256"],
            ),
            (
                "an old task id in a record",
                STORE,
                |t| {
                    t.replacen(
                        "\"notes\": \"\"",
                        concat!("\"notes\": \"see T", "-1169\""),
                        1,
                    )
                },
                &[concat!("carries the purged id T", "-1169")],
            ),
            (
                "a carriage return",
                STORE,
                |t| t.replacen('\n', "\r\n", 1),
                &["tasks.jsonl:1: carriage return"],
            ),
        ],
    )
}

fn legacy_archive() -> Check {
    let policy = |since: &str| {
        format!("[legibility.archive]\npath = \".archive\"\nref = \"legacy\"\nobject_format = \"sha256\"\nsince = \"{since}\"\nauthor = \"A <a@localhost>\"\nexclude = []\n")
    };
    let tree = Tree::new(
        &Files(&[]),
        &[&[Write("old.txt", "old\n"), Write("kept.txt", "kept\n")]],
    )?;
    commit(&tree)?;
    let since = tree.git(&["rev-parse", "HEAD"])?;
    fs::remove_file(tree.root().join("old.txt"))?;
    tree.put(SSOT, &policy(since.trim()))?;
    commit(&tree)?;
    let build = run(programs().join("mios-gen")).args(["archive", "--root"]);
    build.args([tree.root()]).ok()?;
    commit(&tree)?;
    plants(
        &tree,
        "check_legacy_archive",
        &[(
            "a stray file",
            ".archive/hooks/neg-probe",
            |_| "x".to_owned(),
            &[".archive/hooks/neg-probe"],
        )],
    )
}

/// Phases and vendored packages are charged to the domains the shipped budget has for them.
fn shipped_domains() -> Check {
    let tree = Tree::new(
        &Files(&[SSOT]),
        &[&[
            Write("automation/a.sh", "#\n"),
            Write("usr/share/mios/vendored/a.whl", ""),
            Env("MIOS_BOOTSTRAP_ROOT", "<root>"),
        ]],
    )?;
    let done = tree.gate("check_legibility_ratchet")?;
    has(&done.out, &["files.automation=1/", "files.dependency=1/"])
}

fn names_registry(check: &str) -> Check {
    let consumer = Write("consumer.sh", concat!("echo ${MIOS", "_PORTS_HTTP}\n"));
    let tree = Tree::new(
        &Files(&[]),
        &[&[
            Write(SSOT, "[ports]\nhttp=80\n"),
            Write(REFERENCED, "EXTERNAL_NAME\n"),
            consumer,
        ]],
    )?;
    let build = run(programs().join("mios-gen")).args(["names-registry", "--root"]);
    build.args([tree.root()]).ok()?;
    let more = |text: &str| text.to_owned() + concat!("MIOS", "_READONLY_PROBE\n");
    plants(
        &tree,
        check,
        &[
            (
                "a stale list of names",
                NAMES,
                more,
                &["stale names-registry projection:", "names.generated.txt"],
            ),
            (
                "a stale list of references",
                REFERENCED,
                more,
                &["stale names-registry projection:", "referenced_names.txt"],
            ),
        ],
    )?;
    let kept = [NAMES, REFERENCED].map(|path| tree.text(path));
    fs::remove_file(tree.root().join("consumer.sh"))?;
    let done = tree.gate(check)?;
    if done.code == 0 {
        return Err("a lost reader was accepted".into());
    }
    has(&done.out, &["cannot read tracked consumer consumer.sh"])?;
    match kept == [NAMES, REFERENCED].map(|path| tree.text(path)) {
        true => Ok(()),
        false => Err("checking changed the lists".into()),
    }
}
