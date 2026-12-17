---
name: mios-workspace
description: Start, monitor or stop a MiOS workspace team, assign workers and nested tasks, or check a relay inbox. Accept plain language or /dev-loop in the head pane.
---

# MiOS AI workspace

**MiOS workspace routing:** in a verified MiOS workspace, follow `/usr/share/mios/ai/system.md` § "MiOS workspace routing"; it takes precedence over generic terminal, detached or succession examples.

A plain-language MiOS workspace request is enough; do not require the operator to name a skill, CLI flag, MCP tool, or JSON fields. Native client session lists cannot verify MiOS worker activity (in Codex, native `/agents` and `/subagents` manage Codex sessions, not MiOS workers). The MiOS shell entry points are `mios ai` (workspace), `mios agent NAME` (a catalogued CLI), and `mios agents --watch` (monitor).

1. Determine whether the request is monitor-only or head orchestration. Inspect the scoped MiOS MCP inventory. Use `mios_agent_observe` for registration, process, and pane evidence. Missing or denied tools are a blocker, not permission to fall back to raw terminal or a different identity.
2. For head actions, read the launcher-supplied `MIOS_HEAD_BRIEF_FILE` and `MIOS_WORKSPACE_HEAD_SKILL` from the canonical installed MiOS tree. Verify that the current pane, workspace, and authenticated head lease agree. If there is no verified head, report what can be observed without acquiring someone else's role.
3. For a verified head, check the authenticated inbox before dispatch and at each work checkpoint or wake. Read and acknowledge each delivered message with its actual message ID, then reply over the relay when asked. A queued message is not an acknowledgment. Keep leases and credentials out of transcripts.
4. For an explicitly authorized MiOS task, use the head's typed native launch path to bind the task, isolated worktree and visible pane in one call. Verify the actual CLI and worker registration before calling it active. Do not count an internal subagent or an empty pane as a MiOS worker. Do not start work, install, merge or reboot just because the skill was invoked.
5. Always set a wake timer (e.g. `schedule` for 45-90s, never a shell `sleep` loop) whenever you have spawned active workers or pending background tasks, so you wake to check `mios_tmux_worker_status`, read/acknowledge `mios_agent_receive`, inspect worker worktree diffs, handle blockers, and report progress until all assigned work reaches quiescence.
