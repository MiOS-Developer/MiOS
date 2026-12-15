---
name: mios-workspace
description: Spawn, launch, or assign agents in the MiOS AI workspace or Agents pane, and check its workers, monitor, and relay inbox. Use the existing MiOS MCP tools from the verified head; not for Codex's internal subagents.
---

# MiOS AI workspace

A plain-language MiOS workspace request is enough; do not require the operator to name a skill, CLI flag, MCP tool, or JSON fields. Native `/agents` and `/subagents` still manage Codex sessions, not MiOS workers. The MiOS shell entry points are `mios ai` (workspace), `mios agent NAME` (a catalogued CLI), and `mios agents --watch` (monitor).

1. Determine whether the request is monitor-only or head orchestration. Inspect the scoped MiOS MCP inventory. Use `mios_agent_observe` for registration, process, and pane evidence. Missing or denied tools are a blocker, not permission to fall back to raw terminal or a different identity.
2. For head actions, read the launcher-supplied `MIOS_HEAD_BRIEF_FILE` and `MIOS_WORKSPACE_HEAD_SKILL` from the canonical installed MiOS tree. Verify that the current pane, workspace, and authenticated head lease agree. If there is no verified head, report what can be observed without acquiring someone else's role.
3. For a verified head, check the authenticated inbox before dispatch and at each work checkpoint or wake. Read and acknowledge each delivered message with its actual message ID, then reply over the relay when asked. A queued message is not an acknowledgment. Keep leases and credentials out of transcripts.
4. For an explicitly authorized MiOS task, use the head's typed native launch path to bind the task, isolated worktree and visible pane in one call. Verify the actual CLI and worker registration before calling it active. Do not count a Codex-internal subagent or an empty pane as a MiOS worker. Do not start work, install, merge or reboot just because the skill was invoked.
