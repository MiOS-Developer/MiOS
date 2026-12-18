---
name: dev-loop
description: Coordinate coding teams from a roadmap or backlog, keep workers supplied, verify changes and ship authorized releases. Use for /dev-loop or a plain-English team request.
---

# MiOS development loop

Use `/dev-loop` or a direct instruction to the MiOS head. Load
`/usr/share/mios/ai/skills/mios-workspace-head/SKILL.md` for the full workflow.
The head chooses workers from verified capabilities and capacity. The
operator's requested concurrency and authority apply for this run.
A monitor reports evidence. Workers and their children use the full task
toolset and skills under their own identities in the assigned worktree.

**Workspace routing:** in a verified MiOS workspace, follow
`/usr/share/mios/ai/system.md` § "MiOS workspace routing"; it overrides the
generic examples here and in `references/`.

Paths below are relative to the repository root (`/` on an installed host).
The full protocol, with every rule and diagram, is
`.agents/skills/dev-loop/references/protocol.md`; read the section you need.

## Iteration lifecycle (protocol §1)

1. Research upstream documentation before architectural choices.
2. Sync the plan and contracts (`TODO.md`, `ROADMAP.md`, `TASKS.md`, `DOD.md`, `GOALS.md`, `AGENTS.md`).
3. Work only in the worktree the head assigned.
4. Make minimal root-cause edits; write files atomically (`.tmp` then rename).
5. Verify two-sided: the positive control passes, a planted negative control fails for the named reason, and item counts are non-zero.
6. Triage phantoms (paths, caches, `.git` pointer files) before touching code.
7. Run tests and diff audits inside the worktree before merging; abort a conflicted merge with `git merge --abort`.
8. Register deliverables with SHA-256 in `.devloop_artifacts/manifest.json`; stage explicit paths; write commit messages that say what broke and how it was proved fixed.
9. Ask the operator about high-impact forks with 2 to 4 concrete options.

## Hard rules

- Never `git add -A`, `git add .` or `git add <directory>`; stage named files (§2.6).
- Check a branch exists before `git worktree add -b`; in a linked worktree `.git` is a file, so use `git rev-parse --git-dir` (§2.2, §2.3).
- Partition concurrent agents into disjoint file sets; never revert another agent's files (§2.5, §2.7).
- Exit code 0 is not proof: check non-empty output and syntax (`bash -n`, `python3 -m py_compile`, `cargo check`, `tsc --noEmit`) (§3.1).
- A missing tracked deliverable, SSOT file or fixture fails with exit 1, never a skip (§3.4).
- Ratchets only go down; never widen a threshold, budget or exemption list to pass (§3.5).
- Negative tests clean up with `trap` / `try ... finally` and leave `git status --porcelain` clean (§3.6).

## Where to look in references/protocol.md

| Need | Section |
| --- | --- |
| Worktree hygiene, lock backoff, disjoint lanes | §2 |
| Verification discipline, atomic writes, path normalization | §3 |
| A failing test or build: five-step phantom triage | §4 |
| Merging a lane: dirty check, test gate, `--no-ff`, teardown | §5 |
| Asking the operator; the turn status report format | §6 |
| Artifact manifest and hashing | §7 |
| Contract templates (`reference/templates/`) | §8 |
| `/goal` and `/goal dev` stopping conditions | §9 |
| The 7-phase state machine (`issue_intake` ... `merge`) | §10 |
| Fast-clock recovery and the slow-clock ratchet (`HARNESS.md`) | §11 |
| Role-based MCP profiles per phase | §12 |
| MiOS and upstream conformance invariants | §13 |

## Helpers

All helpers live in `.agents/skills/dev-loop/reference/` and run from the
repository root:

```bash
python3 .agents/skills/dev-loop/reference/artifacts.py register src/api/queue.py --type code
python3 .agents/skills/dev-loop/reference/artifacts.py verify
python3 .agents/skills/dev-loop/reference/goal.py init "<objective>" --stop "<shell condition>"
python3 .agents/skills/dev-loop/reference/goal.py eval      # all stopping conditions
python3 .agents/skills/dev-loop/reference/goal.py status
python3 .agents/skills/dev-loop/reference/ratchet.py rollback
```

Other helpers there: `lifecycle.py` (deterministic phase router), `provenance.py`
(value provenance), `critic.py` and `review.py` (critic panel), `triage.py`,
`research.py`, `ship.py`, `audit.py`, `sync.py` (docs reconciliation),
`devloop_worker.py`, `devloop.sh`, `install.sh`, plus `lane-schema.json`,
`lanes.example.json`, `mcp_profiles.json` and `openai-tools.json`.
Per-harness command shims are in `commands/codex/` and `commands/spark/`.
