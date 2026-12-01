<!-- AI-hint: Thin redirector entry stub for mios.git — the MiOS system FHS overlay and OCI/bootc image source, where the repo root IS the deployed system root. Defers all agent identity and system rules to AGENTS.md -> /usr/share/mios/ai/system.md.
     AI-related: AGENTS.md, /usr/share/mios/ai/system.md, /etc/mios/ai/system-prompt.md, ~/.config/mios/system-prompt.md, usr/share/mios/mios.toml, usr/share/mios/ai/INDEX.md, MIOS_AI_ENDPOINT -->
# CLAUDE.md

> Canonical agent entry point: [`AGENTS.md`](AGENTS.md) → `/usr/share/mios/ai/system.md`.
> This stub defers all runtime identity, architecture, and workflow policy to `AGENTS.md` and records only the essential loading order, endpoint contract, and `mios.git` repo working rules.

## Loading order

1. Load `/usr/share/mios/ai/system.md` (vendor canonical, shipped in the image).
2. Apply `/etc/mios/ai/system-prompt.md` if present (host/admin override, deployed by bootstrap).
3. Apply `~/.config/mios/system-prompt.md` if present (per-user override, seeded from `etc/skel/`).

## Endpoint contract (Architectural Law 5)

Every agent and tool routes strictly through **`MIOS_AI_ENDPOINT`** using the OpenAI-API-compatible surface (`/v1/chat/completions`, `/v1/responses`, `/v1/embeddings`, `/v1/models`, function-calling, structured outputs, MCP via Responses API). No vendor-cloud URLs, no proprietary protocols, no retired local-lane ports (`[docs].retired_ports`), and no vendor-specific agent or dev-tool product names in any AI file.

## Repo working rules (`mios.git`)

- **Scope:** `mios.git` owns the FHS overlay (`usr/`, `etc/`, `srv/`, `var/`), `Containerfile`, `automation/NN-*.sh`, `justfile`, systemd units, Quadlets, kernel args, and `usr/share/mios/ai/`; `mios-bootstrap.git` owns the interactive installer and user profile overlay. Never double-track paths across the two repos (Law 15).
- **`cwd`:** `/` IS both the repo root and the deployed system root. Files under `usr/`, `etc/`, `srv/`, `var/` map directly to FHS destinations, and root agent files (`MiOS.md`, `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`) are baked into the image.
- **Build & verification:** `Containerfile` executes `automation/NN-*.sh` in numeric order; use `just drift-gate`, `just build`, and `just lint` (`bootc container lint`, Law 4).
- **Confirm before:** `git push`, `bootc switch`, `bootc upgrade`, `dnf install`, `systemctl daemon-reload`, `rm -rf`, `git reset --hard`, `git clean -fd`, `wsl --unregister`, `podman machine rm`, `Remove-Partition`.
- **Deliverables:** complete replacement files only — no diffs, no `# ... rest unchanged ...` placeholders.
- **TOML-first:** lift operator-tunable values into `usr/share/mios/mios.toml` and read from the 3-layer overlay (`~/.config/mios/mios.toml` > `/etc/mios/mios.toml` > `/usr/share/mios/mios.toml`).
- **Persistence sanitization:** before writing to `/var/lib/mios/ai/memory/` or `/var/lib/mios/ai/scratch/`, strip vendor-specific names and chat metadata (`user-id`, `session-id`), reduce paths to FHS canonicals, and never persist secrets.
