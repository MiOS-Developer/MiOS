# /ship (alias /sh) Prompt for OpenAI Codex

Execute safe branch reconciliation and trunk integration:
- Run: `python3 .agents/skills/dev-loop/reference/ship.py <source_branch> --target <target_branch>`
- Verifies gates, executes merge, cleans ephemeral worktrees, and updates `CHANGELOG.md`.
