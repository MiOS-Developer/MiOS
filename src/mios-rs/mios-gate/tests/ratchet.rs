// AI-hint: Integration tests for mios-gate's ratchet-direction check against temporary Git histories and worktrees.
// AI-related: src/mios-rs/mios-gate/src/ratchet.rs, usr/share/mios/mios.toml

use std::fs;
use std::path::Path;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_mios-gate")
}

fn git(dir: &Path, args: &[&str]) {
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
}

/// A repo whose HEAD holds `head_toml`, with `work_toml` in the worktree.
fn repo(dir: &Path, head_toml: &str, work_toml: &str) {
    fs::create_dir_all(dir.join("usr/share/mios")).unwrap();
    let ssot = dir.join("usr/share/mios/mios.toml");
    fs::write(&ssot, head_toml).unwrap();
    git(dir, &["init", "-q", "-b", "topic"]);
    git(dir, &["config", "user.email", "t@example.invalid"]);
    // A caller's global commit signing must not reach the fixture.
    git(dir, &["config", "commit.gpgsign", "false"]);
    git(dir, &["config", "user.name", "t"]);
    git(dir, &["add", "--", "."]);
    git(dir, &["commit", "-qm", "base"]);
    fs::write(&ssot, work_toml).unwrap();
}

fn run(dir: &Path) -> (i32, String) {
    run_with_base(dir, None)
}

fn run_with_base(dir: &Path, baseline: Option<&str>) -> (i32, String) {
    let mut command = Command::new(bin());
    command.args(["ratchet-direction", "--root"]).arg(dir);
    if let Some(base) = baseline {
        command.env("MIOS_RATCHET_BASE", base);
    } else {
        command.env_remove("MIOS_RATCHET_BASE");
    }
    let out = command.output().unwrap();
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.code().unwrap_or(-1), text)
}

const BASE: &str = "[docs]\nmax_a = 5\nmax_b = 9\n";
const TOOLING: &str =
    "[legibility]\nmax_tooling_python_lines = 1\npython_ai_plane_prefixes = [\"ai/\"]\n";

fn tooling_history(dir: &Path) {
    fs::write(dir.join("tool.py"), "one = 1\n").unwrap();
    let ssot = format!("{BASE}{TOOLING}");
    repo(dir, &ssot, &ssot);
    git(dir, &["switch", "-qc", "main"]);
    fs::write(dir.join("tool.py"), "one = 1\ntwo = 2\n").unwrap();
    git(dir, &["commit", "-qam", "upstream adds one tooling line"]);
    git(dir, &["switch", "-q", "topic"]);
}

#[test]
fn base_merge_allows_inherited_lines_but_rejects_one_branch_line() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    tooling_history(root);
    git(root, &["commit", "--allow-empty", "-qm", "topic work"]);
    git(
        root,
        &["merge", "--no-ff", "-qm", "merge base growth", "main"],
    );
    fs::create_dir(root.join("ai")).unwrap();
    for (file, text) in [
        ("test_tool.py", "assert True\n"),
        ("ai/agent.py", "agent = 1\n"),
        ("projection.py", "# GENERATED. DO NOT EDIT.\ndata = 1\n"),
    ] {
        fs::write(root.join(file), text).unwrap();
        git(root, &["add", "--", file]);
    }
    for base in [None, Some("main")] {
        let (code, text) = run_with_base(root, base);
        assert_eq!(code, 0, "{text}");
        assert!(text.contains("2 lines inherited"), "{text}");
    }
    fs::write(root.join("tool.py"), "one = 1\ntwo = 2\nthree = 3\n").unwrap();
    for base in [None, Some("main")] {
        let (code, text) = run_with_base(root, base);
        assert_eq!(code, 1, "{text}");
        assert!(text.contains("3 tooling Python lines"), "{text}");
        assert!(text.contains("2 lines inherited"), "{text}");
        assert!(text.contains("1 added on this branch"), "{text}");
    }
}

#[test]
fn base_merge_growth_does_not_spend_a_saturated_branch_ceiling() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    fs::write(root.join("tool.py"), "base = 1\n").unwrap();
    let ssot = format!(
        "{BASE}[legibility]\nmax_tooling_python_lines = 3\npython_ai_plane_prefixes = [\"ai/\"]\n"
    );
    repo(root, &ssot, &ssot);

    git(root, &["switch", "-qc", "upstream-pr"]);
    fs::write(root.join("upstream-pr.py"), "upstream_pr = 1\n").unwrap();
    git(root, &["add", "--", "upstream-pr.py"]);
    git(root, &["commit", "-qm", "upstream PR adds a tooling line"]);

    git(root, &["switch", "-qc", "main", "topic"]);
    git(
        root,
        &[
            "merge",
            "--no-ff",
            "-qm",
            "main's earlier merge",
            "upstream-pr",
        ],
    );
    git(root, &["switch", "-q", "topic"]);
    git(root, &["merge", "--ff-only", "main"]);

    fs::write(root.join("branch.py"), "branch = 1\n").unwrap();
    git(root, &["add", "--", "branch.py"]);
    git(root, &["commit", "-qm", "topic reaches its ceiling"]);

    git(root, &["switch", "-q", "main"]);
    fs::write(root.join("upstream.py"), "upstream = 1\n").unwrap();
    git(root, &["add", "--", "upstream.py"]);
    git(root, &["commit", "-qm", "upstream adds one tooling line"]);
    let base_commit = String::from_utf8(
        Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["rev-parse", "main"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();

    git(root, &["switch", "-q", "topic"]);
    git(
        root,
        &["merge", "--no-ff", "-qm", "merge upstream growth", "main"],
    );

    for baseline in [None, Some("main")] {
        let (code, text) = run_with_base(root, baseline);
        assert_eq!(code, 0, "{text}");
        assert!(
            text.contains(&format!("the merge base {}", &base_commit[..12])),
            "ratchet provenance did not name the base commit {base_commit}: {text}"
        );
        assert!(text.contains("effective allowance 4"), "{text}");
        assert!(text.contains("3 lines inherited from the merge base"), "{text}");
    }

    fs::write(root.join("branch-over.py"), "extra = 1\n").unwrap();
    git(root, &["add", "--", "branch-over.py"]);
    git(
        root,
        &["commit", "-qm", "topic exceeds its ceiling by one line"],
    );
    for baseline in [None, Some("main")] {
        let (code, text) = run_with_base(root, baseline);
        assert_eq!(code, 1, "{text}");
        assert!(text.contains("effective allowance 4"), "{text}");
        assert!(text.contains("2 added on this branch"), "{text}");
    }
}

#[test]
fn unmerged_upstream_lines_do_not_mask_a_branch_line() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    tooling_history(root);
    fs::write(root.join("tool.py"), "one = 1\nbranch = 2\n").unwrap();
    git(root, &["commit", "-qam", "topic adds one tooling line"]);
    let (code, text) = run_with_base(root, Some("main"));
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("1 lines inherited"), "{text}");
    assert!(text.contains("1 added on this branch"), "{text}");
}

#[test]
fn overage_without_a_comparison_branch_has_unresolved_provenance() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    fs::write(root.join("tool.py"), "one = 1\ntwo = 2\n").unwrap();
    let ssot = format!("{BASE}{TOOLING}");
    repo(root, &ssot, &ssot);
    let (code, text) = run(root);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("no merge base is available"), "{text}");
}

#[test]
fn an_earlier_committed_ceiling_raise_still_fails_after_base_merge() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    tooling_history(root);
    fs::write(
        root.join("usr/share/mios/mios.toml"),
        format!("{}{TOOLING}", BASE.replace("max_a = 5", "max_a = 6")),
    )
    .unwrap();
    git(root, &["commit", "-qam", "raise a branch ceiling"]);
    git(
        root,
        &["merge", "--no-ff", "-qm", "merge base growth", "main"],
    );
    git(
        root,
        &["commit", "--allow-empty", "-qm", "later topic work"],
    );
    for base in [None, Some("main")] {
        let (code, text) = run_with_base(root, base);
        assert_eq!(code, 1, "{text}");
        assert!(
            text.contains("'docs.max_a' INCREASED from 5 to 6"),
            "{text}"
        );
        assert!(!text.contains("added on this branch"), "{text}");
    }
}

#[test]
fn total_file_migration_counts_the_immutable_tree_and_still_rejects_growth() {
    let d = tempfile::tempdir().unwrap();
    fs::write(d.path().join("generated-output"), "tracked too\n").unwrap();
    let old = "[legibility]\nmax_tracked_files=1\n[drift.generated_ceilings]\n\"legibility.max_tracked_files\"=\"legacy generated budget\"\n";
    let total =
        "[legibility]\nmax_tracked_files=2\n[legibility.file_budget]\ntarget_tracked_files=500\n";
    repo(d.path(), old, total);
    let (code, text) = run(d.path());
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("TOTAL file baseline measured from Git: 2"),
        "{text}"
    );

    // A new tracked output cannot inflate the immutable baseline.
    fs::write(d.path().join("new-output"), "new\n").unwrap();
    git(d.path(), &["add", "new-output"]);
    fs::write(
        d.path().join("usr/share/mios/mios.toml"),
        total.replace("files=2", "files=3"),
    )
    .unwrap();
    let (code, text) = run(d.path());
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("INCREASED from 2 to 3"), "{text}");

    // Reintroducing the generated exemption must not silence TOTAL growth.
    fs::write(
        d.path().join("usr/share/mios/mios.toml"),
        format!("{total}[drift.generated_ceilings]\n\"legibility.max_tracked_files\"=\"bypass\"\n"),
    )
    .unwrap();
    let (code, text) = run(d.path());
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("cannot be a generated-budget exemption"),
        "{text}"
    );
}

#[test]
fn a_total_baseline_or_nonexempt_legacy_ceiling_never_gets_remeasured() {
    for base in [
        "[legibility]\nmax_tracked_files=1\n",
        "[legibility]\nmax_tracked_files=1\n[legibility.file_budget]\ntarget_tracked_files=500\n",
    ] {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("extra"), "tracked\n").unwrap();
        repo(d.path(), base, "[legibility]\nmax_tracked_files=2\n[legibility.file_budget]\ntarget_tracked_files=500\n");
        let (code, text) = run(d.path());
        assert_eq!(code, 1, "{text}");
        assert!(text.contains("INCREASED from 1 to 2"), "{text}");
        assert!(!text.contains("TOTAL file baseline measured"), "{text}");
    }
}

#[test]
fn a_lowered_ceiling_is_clean_and_a_raised_one_is_not() {
    let d = tempfile::tempdir().unwrap();
    repo(d.path(), BASE, "[docs]\nmax_a = 4\nmax_b = 9\n");
    let (code, text) = run(d.path());
    assert_eq!(code, 0, "{text}");

    let d2 = tempfile::tempdir().unwrap();
    repo(d2.path(), BASE, "[docs]\nmax_a = 6\nmax_b = 9\n");
    let (code, text) = run(d2.path());
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("docs.max_a"), "{text}");
}

#[test]
fn a_generated_budget_may_rise_only_when_itemised_with_a_reason() {
    let raised = "[docs]\nmax_a = 6\nmax_b = 9\n";
    let exempt_ok = format!(
        "{raised}[drift.generated_ceilings]\n\"docs.max_a\" = \"emitted by a generator\"\n"
    );
    let exempt_bare = format!("{raised}[drift.generated_ceilings]\n\"docs.max_a\" = \"\"\n");

    let d = tempfile::tempdir().unwrap();
    repo(d.path(), BASE, &exempt_ok);
    let (code, text) = run(d.path());
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("1 declared generated budget(s) of which 1 rose"),
        "{text}"
    );

    let d2 = tempfile::tempdir().unwrap();
    repo(d2.path(), BASE, &exempt_bare);
    let (code, text) = run(d2.path());
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("carries no `reason`"), "{text}");
}

#[test]
fn an_exemption_for_something_that_is_not_a_ceiling_is_a_finding() {
    let work = format!("{BASE}[drift.generated_ceilings]\n\"docs.no_such\" = \"stale\"\n");
    let d = tempfile::tempdir().unwrap();
    repo(d.path(), BASE, &work);
    let (code, text) = run(d.path());
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("is not a ceiling"), "{text}");
}

/// Both guards the predecessor carried, because a comparison over an empty set
/// is true for every input.
#[test]
fn an_empty_ceiling_set_on_either_side_cannot_run() {
    let d = tempfile::tempdir().unwrap();
    repo(d.path(), BASE, "[docs]\nenabled = true\n");
    assert_eq!(run(d.path()).0, 2);

    let d2 = tempfile::tempdir().unwrap();
    repo(d2.path(), "[docs]\nenabled = true\n", BASE);
    assert_eq!(run(d2.path()).0, 2);
}

#[test]
fn a_tree_that_is_not_a_checkout_has_no_head_to_compare() {
    let d = tempfile::tempdir().unwrap();
    fs::create_dir_all(d.path().join("usr/share/mios")).unwrap();
    fs::write(d.path().join("usr/share/mios/mios.toml"), BASE).unwrap();
    let (code, text) = run(d.path());
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("not a checkout"), "{text}");
}

#[test]
fn a_head_ssot_that_does_not_parse_cannot_run() {
    let d = tempfile::tempdir().unwrap();
    repo(d.path(), "[docs\nmax_a = 5\n", BASE);
    let (code, text) = run(d.path());
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("does not parse"), "{text}");
}

fn capacity_policy(limit: u32, reason: &str) -> String {
    format!("[drift.bounded_capacities.\"mcp.agents.max_agents\"]\nlimit={limit}\nreason=\"{reason}\"\n")
}

#[test]
fn capacity_expansion_is_bounded_and_other_ratchets_hold() {
    let d = tempfile::tempdir().unwrap();
    let base = "[mcp.agents]\nmax_agents=64\n[docs]\nmax_a=5\n";
    let policy = capacity_policy(256, "Global relay sessions and subagents");
    let expanded = format!("[mcp.agents]\nmax_agents=256\n[docs]\nmax_a=5\n{policy}");
    repo(d.path(), base, &expanded);
    let (code, text) = run(d.path());
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("1 explicitly bounded capacity"), "{text}");
    for (work, expected) in [
        (
            expanded.replace("max_agents=256", "max_agents=257"),
            "approved integer range",
        ),
        (expanded.replace("max_a=5", "max_a=6"), "docs.max_a"),
        (
            expanded.replace("max_agents=256", "max_agents=0"),
            "approved integer range",
        ),
    ] {
        fs::write(d.path().join("usr/share/mios/mios.toml"), work).unwrap();
        let (code, text) = run(d.path());
        assert_eq!(code, 1, "{text}");
        assert!(text.contains(expected), "{text}");
    }
}

#[test]
fn capacity_approval_bound_itself_cannot_expand_silently() {
    let d = tempfile::tempdir().unwrap();
    let base = format!(
        "[mcp.agents]\nmax_agents=256\n{}",
        capacity_policy(256, "Reviewed capacity")
    );
    repo(d.path(), &base, &base.replace("limit=256", "limit=512"));
    let (code, text) = run(d.path());
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("approved capacity bound"), "{text}");
}

#[test]
fn capacity_policies_require_known_integer_ceiling_and_reason() {
    let base = "[mcp.agents]\nmax_agents=64\n";
    for policy in [
        capacity_policy(256, ""),
        capacity_policy(256, "Reviewed capacity").replace("max_agents", "max_missing"),
        capacity_policy(256, "Reviewed capacity").replace("limit=256", "limit=1.5"),
        capacity_policy(256, "Reviewed capacity").replace("limit=256", "limit=-1"),
        format!(
            "{}[drift.generated_ceilings]\n\"mcp.agents.max_agents\"=\"overlap\"\n",
            capacity_policy(256, "Reviewed capacity")
        ),
    ] {
        let d = tempfile::tempdir().unwrap();
        repo(d.path(), base, &format!("{base}{policy}"));
        let (code, text) = run(d.path());
        assert_eq!(code, 1, "{text}");
        assert!(text.contains("capacity"), "{text}");
    }
}
