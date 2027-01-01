<!-- AI-hint: Manual pages distilled from the source comments of support, sanitized, each passage anchored to the comment it came from. -->

# support

### AI-facing doc genericity audit. Walks every doc that gets...

AI-facing doc genericity audit.

Walks every doc that gets loaded into an LLM's context window and
flags content bound to a single deployment / operator / project
state. Covers:

  * /usr/share/mios/hermes/skills/*/SKILL.md   (per-skill guidance)
  * /usr/share/mios/ai/*.md                    (system + SOUL docs)

Findings:
  * conversational tone in body prose ("operator-flagged YYYY-MM-DD")
  * hardcoded paths bound to a single user (/mnt/c/Users/<name>,
    /var/home/<name>); operator name is an SSOT variable
    ([identity].username -> MIOS_IDENTITY_USERNAME)
  * hardcoded hostnames (MiOS-955, mios-ec377, ...)
  * project-internal phase jargon in YAML frontmatter description
    (descriptions get surfaced to LLM context; jargon noise wastes
    tokens + leaks implementation detail)

These are LLM-guidance docs, so prose in the body is EXPECTED.
The check is for guidance bound to a specific operator / machine
/ project state vs. guidance portable to any MiOS deployment.

Exits 0 (clean) / 1 (findings).

<!-- mios-src:65a0b7c0f706 from automation/support/audit-hermes-skills.py:5-29 -->

### Idempotent patch

Idempotent patch: give Hermes' BACKGROUND REVIEW the full global tool
surface ("make sure MiOS-Hermes can use all global
tools!! ... and all Global MiOS tools for Hermes too").

Upstream `agent/background_review.py` runs the post-turn self-improvement
pass under a thread-local tool whitelist built from ONLY the ["memory",
"skills"] toolsets -- everything else is denied at runtime. That made the
review agent's `patch` call fail ("Background review denied non-whitelisted
tool: patch. Only memory/skill tools are allowed."), so when its skill_manage
edit missed it had no working file-edit fallback, looped on a malformed
recreate, and burned the tool-turn budget ("agent may appear stuck").

This patch UNIONS the parent agent's full tool surface (`agent.valid_tool_names`
-- the same global tools the main loop has, MiOS verbs included) into the
review whitelist, so the background pass is no longer denied any tool. It also
softens the now-false "other tools will be denied" instruction. Memory/skill
tools remain first-class via the existing prompt; this only REMOVES the cap.

Idempotent: re-runs are no-ops once the marker is present (survives image
rebuilds; re-applied by automation/72-hermes-agent.sh over each site-packages).
Run: python3 hermes-background-review-tools-patch.py <path/to/background_review.py>

<!-- mios-src:195f18162af7 from automation/support/hermes-background-review-tools-patch.py:4-25 -->

### In-place patch of hermes_cli/web_server.py so the /api/pty...

In-place patch of hermes_cli/web_server.py so the /api/pty endpoint
honors HERMES_PTY_SHELL env var.

Upstream hermes-agent hardcodes `_resolve_chat_argv` to spawn
`hermes --tui` (the Node-built TUI chat). MiOS-DEV wants a plain bash
shell in the dashboard's /chat tab (operator directive
"do we have a react window for terminal(s)?" -> chose "plain bash").
Setting `HERMES_PTY_SHELL=/bin/bash` (or any shell binary) replaces
the hardcoded TUI spawn with the requested shell.

Idempotent: rerunning is a no-op once the marker comment is present.
Safe: leaves the upstream fallback when HERMES_PTY_SHELL is unset.

Usage:
    hermes-dashboard-shell-patch.py /path/to/hermes_cli/web_server.py

<!-- mios-src:89f7c843cfc6 from automation/support/hermes-dashboard-shell-patch.py:4-19 -->

### Strip externally-hosted asset URLs from the built Hermes...

Strip externally-hosted asset URLs from the built Hermes dashboard.

Runs after `npm run build` against `<repo>/hermes_cli/web_dist`. The
upstream React bundle ships five OPTIONAL theme stylesheets that
reference `fonts.googleapis.com` for typography (Inter, JetBrains Mono,
Spectral, IBM Plex, Share Tech Mono, Fraunces, DM Mono). The DEFAULT
theme uses the @nous-research/ui bundled woff2 fonts (in `web/public/
fonts/`) and works offline. Patching the optional-theme URLs to an
inert `data:text/css,` URI keeps the theme switcher's UI alive but
turns the non-default themes into a no-op rather than a Google Fonts
fetch.

Architectural Law 7 (OFFLINE-FIRST): the runtime must never reach out
to an external service. Build-time deps (npm install from registry)
happen once during image build; runtime is offline.

Usage:
    hermes-dashboard-strip-externals.py /path/to/hermes_cli/web_dist

<!-- mios-src:f28ea281a9e5 from automation/support/hermes-dashboard-strip-externals.py:4-22 -->

### Locate the contiguous on_processing_start +...

Locate the contiguous on_processing_start + on_processing_complete
    method pair by line-scanning. Returns (start_idx, end_idx) as half-
    open slice indices into `lines`. (-1, -1) if not found.

    Line-by-line scanning avoids the catastrophic backtracking that a
    nested-quantifier regex hits on this 5500-line file (the upstream
    discord.py has dozens of `async def` at 4-space indent, and the
    regex explores every alignment).

<!-- mios-src:e413ead8f7a4 from usr/libexec/mios/mios-hermes-discord-reactions-patch:105-113 -->

### !/usr/bin/env python3 AI-hint: Audit script to identify and...

!/usr/bin/env python3
AI-hint: Audit script to identify and flag non-portable, environment-specific data (hardcoded paths, hostnames, or project-specific jargon) in LLM-facing documentation within the hermes/skills and ai directories.
AI-related: /usr/share/mios/hermes/skills/, /usr/share/mios/ai/, /usr/share/mios/hermes/skills, /usr/share/mios/ai, mios-ec377
AI-functions: split_frontmatter, audit_one, audit_ai_doc, main

<!-- mios-src:161b30da3816 from automation/support/audit-hermes-skills.py:1-4 -->

### !/bin/bash AI-hint: Executes targeted Day-0 cleanup of...

!/bin/bash
AI-hint: Executes targeted Day-0 cleanup of PostgreSQL/pgvector tables, daemon states, skills catalogs, agent passports, and audit logs to purge persistent state when standard cache clearing is insufficient.
AI-related: mios-cache-clear, mios-daemon, mios-skills-miner, mios-passport-provision, mios-skills-miner.timer, mios-passport-provision.service
AI-functions: pgvector, daemon, skills, passports, agentpipe, audit, ttyd, pycache

<!-- mios-src:dcbf79267239 from automation/support/day0-extras.sh:1-4 -->

### !/bin/bash AI-hint: Removes pre-LLM RAG knowledge...

!/bin/bash
AI-hint: Removes pre-LLM RAG knowledge attachments from Open WebUI models in the database to disable automatic search-query decomposition, ensuring the agent-pipe handles all logic via tool calls.
AI-related: mios-agent, mios-open-webui, mios-open-webui.service

<!-- mios-src:e6c6ffba7626 from automation/support/detach-knowledge-from-model.sh:1-3 -->

### !/usr/bin/env python3 AI-hint: Post-build build script that...

!/usr/bin/env python3
AI-hint: Post-build build script that enforces Architectural Law 7 (OFFLINE-FIRST) by scanning the Hermes dashboard web distribution and replacing all googleapis.com font URLs with inert data URIs to prevent runtime external network requests.
AI-functions: main

<!-- mios-src:b93c52820ca1 from automation/support/hermes-dashboard-strip-externals.py:1-3 -->

### !/usr/bin/env bash AI-hint: Build-time script that fetches...

!/usr/bin/env bash
AI-hint: Build-time script that fetches and installs the OpenUI generative-UI bundle (JS/CSS) into /usr/share/mios/openui to ensure offline-first availability for the OWUI Tool.
AI-related: /usr/share/mios/openui, /usr/share/mios/openui/., /usr/share/mios/vendored/, mios-vendor-openui

<!-- mios-src:50c4c4b13d0c from automation/support/mios-vendor-openui.sh:1-3 -->

### !/bin/bash AI-hint: A smoke-test script to verify the MCP...

!/bin/bash
AI-hint: A smoke-test script to verify the MCP server's health by validating HTTP endpoints (/v1/verbs, /v1/dispatch) and stdio JSON-RPC interactions (initialize, tools/list, tools/call) for integration testing.
AI-related: /usr/libexec/mios/mios-mcp-server, mios-mcp-server, localhost (port key `agent_pipe`)

<!-- mios-src:5820bb8a4fd3 from automation/support/smoke-mcp-server.sh:1-3 -->
