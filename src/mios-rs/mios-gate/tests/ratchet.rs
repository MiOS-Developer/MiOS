// AI-hint: Integration tests for mios-gate's ratchet-direction check against temporary Git histories and worktrees.
// AI-related: src/mios-rs/mios-gate/src/ratchet.rs, usr/share/mios/mios.toml

use std::fs;
use std::path::Path;
use std::process::Command;

const SSOT: &str = "usr/share/mios/mios.toml";
const BASE: &str = "[docs]\nmax_a = 5\nmax_b = 9\n";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git must be available for these tests");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn write(dir: &Path, rel: &str, text: &str) {
    fs::create_dir_all(dir.join(rel).parent().unwrap()).unwrap();
    fs::write(dir.join(rel), text).unwrap();
}

/// Commit everything `dir` holds as the first commit of branch `topic`.
fn init(dir: &Path) {
    git(dir, &["init", "-q", "-b", "topic"]);
    // A caller's identity and global commit signing must not reach the fixture.
    for (key, value) in [
        ("user.email", "t@example.invalid"),
        ("user.name", "t"),
        ("commit.gpgsign", "false"),
    ] {
        git(dir, &["config", key, value]);
    }
    git(dir, &["add", "--", "."]);
    git(dir, &["commit", "-qm", "base"]);
}

/// The exit code and the output, the check's name stripped from each line.
fn run(dir: &Path, baseline: Option<&str>, path: Option<&str>) -> (i32, Vec<String>) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mios-gate"));
    command
        .args(["ratchet-direction", "--root"])
        .arg(dir)
        .env_remove("MIOS_RATCHET_BASE");
    command
        .envs(baseline.map(|b| ("MIOS_RATCHET_BASE", b)))
        .envs(path.map(|p| ("PATH", p)));
    let out = command.output().unwrap();
    let text = [out.stdout, out.stderr].concat();
    let lines = String::from_utf8_lossy(&text)
        .lines()
        .map(|l| {
            l.trim()
                .trim_start_matches("[ratchet-direction] ")
                .to_string()
        })
        .collect();
    (out.status.code().unwrap_or(-1), lines)
}

fn capacity(limit: &str, reason: &str) -> String {
    format!("[drift.bounded_capacities.\"mcp.agents.max_agents\"]\nlimit={limit}\nreason=\"{reason}\"\n")
}

/// The committed SSOT against the worktree's. Every finding is matched whole. The
/// tree also tracks one other file, and has a second one staged since the commit.
#[test]
fn a_worktree_ceiling_only_comes_down() {
    let raised = |key: &str, from: u32, to: u32| {
        format!(
            "ratchet ceiling '{key}' INCREASED from {from} to {to} -- this ceiling only comes down"
        )
    };
    let agents = "mcp.agents.max_agents";
    let out_of_range = |n: u32| {
        format!("capacity '{agents}' value {n} exceeds its approved integer range 1..=256")
    };
    let malformed =
        format!("bounded capacity '{agents}' requires a positive integer limit and a reason");
    let generated =
        |key: &str, reason: &str| format!("[drift.generated_ceilings]\n\"{key}\" = \"{reason}\"\n");
    let a6 = "[docs]\nmax_a = 6\nmax_b = 9\n";

    let pool = "[mcp.agents]\nmax_agents=64\n[docs]\nmax_a=5\n";
    let grown = format!(
        "[mcp.agents]\nmax_agents=256\n[docs]\nmax_a=5\n{}",
        capacity("256", "Global relay sessions and subagents")
    );
    let approved = format!(
        "[mcp.agents]\nmax_agents=256\n{}",
        capacity("256", "Reviewed capacity")
    );
    let policy = |policy: String| format!("{pool}{policy}");

    // The tracked-file ceiling: once a generated budget, now a TOTAL.
    let files = "legibility.max_tracked_files";
    let counted = "[legibility]\nmax_tracked_files=1\n";
    let total =
        "[legibility]\nmax_tracked_files=2\n[legibility.file_budget]\ntarget_tracked_files=500\n";
    let lower_total = total.replace("files=2", "files=1");
    let legacy = format!("{counted}{}", generated(files, "legacy generated budget"));

    // Wanted: findings, `Err((0, phrase of the summary))` or `Err((2, phrase of the reason))`.
    type Want = Result<Vec<String>, (i32, &'static str)>;
    let rows: Vec<(&str, &str, String, Want)> = vec![
        ("a lowered ceiling", BASE, BASE.replace("max_a = 5", "max_a = 4"), Err((0, "2 ceiling(s) checked"))),
        ("a raised ceiling", BASE, a6.into(), Ok(vec![raised("docs.max_a", 5, 6)])),
        ("a generated budget with a reason may rise", BASE, format!("{a6}{}", generated("docs.max_a", "emitted by a generator")),
            Err((0, "1 declared generated budget(s) of which 1 rose"))),
        ("one with no reason", BASE, format!("{a6}{}", generated("docs.max_a", "")), Ok(vec![
            "[drift.generated_ceilings] 'docs.max_a' carries no `reason` -- an exemption without one is a silent skip".into(),
        ])),
        ("an exemption for what is not a ceiling", BASE, format!("{BASE}{}", generated("docs.no_such", "stale")), Ok(vec![
            format!("[drift.generated_ceilings] 'docs.no_such' is not a ceiling in {SSOT} -- drop the exemption rather than leaving it to cover a future key"),
        ])),
        ("no ceiling in the worktree", BASE, "[docs]\nenabled = true\n".into(), Err((2, "declares no shrink-only ceiling"))),
        ("no ceiling in the commit", "[docs]\nenabled = true\n", BASE.into(), Err((2, "HEAD:usr/share/mios/mios.toml declares no shrink-only ceiling"))),
        ("a committed SSOT that does not parse", "[docs\nmax_a = 5\n", BASE.into(), Err((2, "does not parse"))),
        ("a worktree SSOT that does not parse", BASE, "[docs\nmax_a = 5\n".into(), Err((2, "does not parse"))),
        // Operational capacities scale inside an approved bound.
        ("a capacity within its bound", pool, grown.clone(), Err((0, "1 explicitly bounded capacity"))),
        ("a capacity over its bound", pool, grown.replace("max_agents=256", "max_agents=257"), Ok(vec![out_of_range(257), raised(agents, 64, 257)])),
        ("a capacity of nothing", pool, grown.replace("max_agents=256", "max_agents=0"), Ok(vec![out_of_range(0)])),
        ("another ceiling beside a capacity", pool, grown.replace("max_a=5", "max_a=6"), Ok(vec![raised("docs.max_a", 5, 6)])),
        ("the bound itself", &approved, approved.replace("limit=256", "limit=512"),
            Ok(vec![format!("approved capacity bound '{agents}' INCREASED -- the bound itself only comes down")])),
        ("a bound with no reason", pool, policy(capacity("256", "")), Ok(vec![malformed.clone()])),
        ("a fractional bound", pool, policy(capacity("1.5", "Reviewed capacity")), Ok(vec![malformed.clone()])),
        ("a negative bound", pool, policy(capacity("-1", "Reviewed capacity")), Ok(vec![malformed])),
        ("a bound on an unknown key", pool, policy(capacity("256", "Reviewed capacity").replace("max_agents", "max_missing")),
            Ok(vec![format!("bounded capacity 'mcp.agents.max_missing' is not a ceiling in {SSOT}")])),
        ("a bound that is also a generated budget", pool, policy(capacity("256", "Reviewed capacity") + &generated(agents, "overlap")),
            Ok(vec![format!("bounded capacity '{agents}' conflicts with the existing ratchet policy")])),
        // The old generated number measured another set, so the committed tree is counted.
        ("the move to a TOTAL counts the committed tree", &legacy, total.into(), Err((0, "TOTAL file baseline measured from Git: 2"))),
        ("a staged file does not raise that count", &legacy, total.replace("files=2", "files=3"), Ok(vec![raised(files, 2, 3)])),
        ("a TOTAL cannot be a generated budget again", &legacy, format!("{total}{}", generated(files, "bypass")),
            Ok(vec![format!("{files} counts every tracked file and cannot be a generated-budget exemption")])),
        ("a ceiling never exempted is not recounted", counted, total.into(), Ok(vec![raised(files, 1, 2)])),
        ("nor is a TOTAL", &lower_total, total.into(), Ok(vec![raised(files, 1, 2)])),
    ];
    let mut failed = Vec::new();
    for (name, head, work, want) in &rows {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "generated-output", "tracked too\n");
        write(d.path(), SSOT, head);
        init(d.path());
        write(d.path(), "new-output", "new\n");
        git(d.path(), &["add", "new-output"]);
        write(d.path(), SSOT, work);
        let (code, lines) = run(d.path(), None, None);
        let good = match want {
            Ok(findings) => code == 1 && lines == *findings,
            Err((wanted, says)) => code == *wanted && lines.len() == 1 && lines[0].contains(says),
        };
        if !good {
            failed.push(format!("{name}: want {want:#?}, got {code} {lines:#?}"));
        }
    }
    assert!(failed.is_empty(), "\n{}", failed.join("\n"));
}

enum Step {
    Write(&'static str, String),
    Remove(&'static str),
    /// Commit everything the tree holds as the first commit of `topic`.
    Init,
    Git(&'static [&'static str]),
    /// Write one Python line to a new file and commit it.
    Adds(&'static str),
    /// Run the check, once per baseline: the exit code, then phrases its only line holds.
    /// `{main}` is main's short commit.
    Check(
        &'static [Option<&'static str>],
        i32,
        &'static [&'static str],
    ),
    CheckWithoutGit(i32, &'static str),
}
use Step::{Adds, Check, CheckWithoutGit, Git, Init, Remove, Write};

/// Do the step, and say what each check in it got wrong.
fn play(step: &Step, dir: &Path) -> Vec<String> {
    let mut runs = Vec::new();
    let (mut code, mut says): (i32, &[&str]) = (0, &[]);
    match step {
        Write(rel, text) => write(dir, rel, text),
        Remove(rel) => fs::remove_file(dir.join(rel)).unwrap(),
        Init => init(dir),
        Git(args) => drop(git(dir, args)),
        Adds(rel) => {
            write(dir, rel, "line = 1\n");
            git(dir, &["add", "--", rel]);
            git(dir, &["commit", "-qm", rel]);
        }
        Check(bases, want, phrases) => {
            (code, says) = (*want, phrases);
            runs = bases.iter().map(|b| run(dir, *b, None)).collect();
        }
        CheckWithoutGit(want, phrase) => {
            (code, says) = (*want, std::slice::from_ref(phrase));
            runs = vec![run(dir, None, Some(""))];
        }
    }
    let main = |s: &str| match s.contains("{main}") {
        true => s.replace("{main}", &git(dir, &["rev-parse", "main"])[..12]),
        false => s.to_string(),
    };
    runs.into_iter()
        .filter(|(got, lines)| {
            let named = lines.len() == 1 && says.iter().all(|s| lines[0].contains(&main(s)));
            *got != code || !named
        })
        .map(|(got, lines)| format!("want {code} {says:?}, got {got} {lines:?}"))
        .collect()
}

/// Which commit is compared, and whose tooling Python growth is whose.
#[test]
fn growth_is_judged_against_the_merge_base() {
    const BOTH: &[Option<&str>] = &[None, Some("main")];
    const ALONE: &[Option<&str>] = &[None];
    const MERGE: Step = Git(&["merge", "--no-ff", "-qm", "merge main", "main"]);
    const TOPIC: Step = Git(&["switch", "-q", "topic"]);
    let tooling = |cap: u32| {
        format!("[legibility]\nmax_tooling_python_lines = {cap}\npython_ai_plane_prefixes = [\"ai/\"]\n")
    };
    let ssot = |cap: u32| Write(SSOT, format!("{BASE}{}", tooling(cap)));
    let tool = |lines: &str| Write("tool.py", lines.into());
    // Main adds one tooling line that topic does not have yet.
    let upstream = |rest: Vec<Step>| {
        let mut steps = vec![
            tool("one = 1\n"),
            ssot(1),
            Init,
            Git(&["switch", "-qc", "main"]),
            tool("one = 1\ntwo = 2\n"),
            Git(&["commit", "-qam", "upstream adds one tooling line"]),
            TOPIC,
        ];
        steps.extend(rest);
        steps
    };
    let rows: Vec<(&str, Vec<Step>)> = vec![
        (
            "inherited lines are allowed and one branch line is not",
            upstream(vec![
                Git(&["commit", "--allow-empty", "-qm", "topic work"]),
                MERGE,
                // Tests, the AI plane and generated files are not tooling lines.
                Write("test_tool.py", "assert True\n".into()),
                Write("ai/agent.py", "agent = 1\n".into()),
                Write(
                    "projection.py",
                    "# GENERATED. DO NOT EDIT.\ndata = 1\n".into(),
                ),
                Git(&["add", "--", "test_tool.py", "ai/agent.py", "projection.py"]),
                Check(BOTH, 0, &["2 lines inherited"]),
                tool("one = 1\ntwo = 2\nthree = 3\n"),
                Check(
                    BOTH,
                    1,
                    &[
                        "3 tooling Python lines",
                        "2 lines inherited",
                        "1 added on this branch",
                    ],
                ),
            ]),
        ),
        (
            "main's growth does not spend a branch's full ceiling",
            vec![
                Write("tool.py", "base = 1\n".into()),
                ssot(3),
                Init,
                Git(&["switch", "-qc", "upstream-pr"]),
                Adds("upstream-pr.py"),
                Git(&["switch", "-qc", "main", "topic"]),
                Git(&[
                    "merge",
                    "--no-ff",
                    "-qm",
                    "main's earlier merge",
                    "upstream-pr",
                ]),
                TOPIC,
                Git(&["merge", "-q", "--ff-only", "main"]),
                Adds("branch.py"),
                Git(&["switch", "-q", "main"]),
                Adds("upstream.py"),
                TOPIC,
                MERGE,
                Check(
                    BOTH,
                    0,
                    &[
                        "the merge base {main}",
                        "effective allowance 4",
                        "3 lines inherited from the merge base",
                    ],
                ),
                Adds("branch-over.py"),
                Check(
                    BOTH,
                    1,
                    &["effective allowance 4", "2 added on this branch"],
                ),
            ],
        ),
        (
            "upstream lines not merged yet do not mask a branch line",
            upstream(vec![
                tool("one = 1\nbranch = 2\n"),
                Git(&["commit", "-qam", "topic adds one tooling line"]),
                Check(
                    &[Some("main")],
                    1,
                    &["1 lines inherited", "1 added on this branch"],
                ),
            ]),
        ),
        (
            "a ceiling raise committed earlier still fails after a merge",
            upstream(vec![
                Write(
                    SSOT,
                    format!("{}{}", BASE.replace("max_a = 5", "max_a = 6"), tooling(1)),
                ),
                Git(&["commit", "-qam", "raise a branch ceiling"]),
                MERGE,
                Git(&["commit", "--allow-empty", "-qm", "later topic work"]),
                // The only finding: no tooling line is laid at this branch's door.
                Check(BOTH, 1, &["'docs.max_a' INCREASED from 5 to 6"]),
            ]),
        ),
        (
            "growth nobody can be named for",
            vec![
                tool("one = 1\ntwo = 2\n"),
                ssot(1),
                Init,
                Check(ALONE, 2, &["no merge base is available"]),
            ],
        ),
        (
            "a baseline git does not know",
            vec![
                ssot(1),
                Init,
                Check(
                    &[Some("no-such-ref")],
                    2,
                    &["git could not read no-such-ref"],
                ),
            ],
        ),
        (
            "not a checkout",
            vec![ssot(1), Check(ALONE, 2, &["not a checkout"])],
        ),
        (
            "git is not installed",
            vec![ssot(1), Init, CheckWithoutGit(2, "git could not be run")],
        ),
        (
            "a tracked SSOT gone from the worktree",
            vec![
                ssot(1),
                Init,
                Remove(SSOT),
                Check(ALONE, 2, &["missing from the worktree"]),
            ],
        ),
        (
            "a tree that never had one",
            vec![Check(ALONE, 2, &["missing from the worktree"])],
        ),
    ];
    let mut failed = Vec::new();
    for (name, steps) in &rows {
        let d = tempfile::tempdir().unwrap();
        for (i, step) in steps.iter().enumerate() {
            failed.extend(
                play(step, d.path())
                    .into_iter()
                    .map(|m| format!("{name}, step {i}: {m}")),
            );
        }
    }
    assert!(failed.is_empty(), "\n{}", failed.join("\n"));
}
