<!-- AI-hint: How the code-server IDE carries the MiOS agent catalog: the [ide.agents] selection, the Day-N prefix and `mios agents --update`, the [ide.extensions] list and the rows that stay terminal-only, the local-AI wiring, sign-in persistence, and the one hook an IDE entrypoint calls. -->
<!-- AI-related: /usr/share/mios/mios.toml, /usr/libexec/mios/mios-ide-agents, /usr/libexec/mios/mios-mcp-server, /usr/lib/tmpfiles.d/50-mios.conf -->

# Agents in the IDE

The code-server IDE carries every agent CLI in the SSOT catalog (`[agent_cli].tools`)
in its integrated terminal, the editor extensions that front them, and the local
MiOS AI preconfigured against `MIOS_AI_ENDPOINT`. Everything is declared in
`usr/share/mios/mios.toml` and implemented by `mios-gen ide-agents`
(`tools/native/mios-gen/src/ide_agents.rs`); the IDE reaches it through one hook,
`/usr/libexec/mios/mios-ide-agents`.

## SSOT

| Key | Meaning |
|---|---|
| `[ide.agents].tools` | Catalog rows the IDE carries. `["*"]` (the default) is every row. |
| `[ide.agents].exclude` | Rows dropped from that selection. |
| `[ide.agents].prefix` | The Day-N prefix, `${MIOS_VAR_DIR}/agent-cli` (exported as `MIOS_IDE_AGENTS_PREFIX`). |
| `[ide.agents].channel` | The npm dist-tag each npm row installs: `latest`, the newest stable release. |
| `[ide.agents].install_on_first_start` | Fill a missing CLI in the background when the IDE starts. |
| `[ide.agents].export` | Resolved SSOT names handed to the IDE terminal. |
| `[ide.agents].local` | Rows preconfigured against `MIOS_AI_ENDPOINT`, each with its `mios-ai-config` projection. |
| `[ide.agents.recipes]` | The install method for a row that has no package: `uv-tool`, `script` or `image`. Keys name `[agent_cli]` values; nothing is restated. |
| `[ide.agents.state]` | Each row's home-relative sign-in and config paths (a trailing `/` is a directory). |
| `[ide.extensions].install` | Extensions code-server installs from Open VSX, each with the catalog row it fronts. |
| `[ide.extensions].terminal_only` | Rows with no extension, and why. |
| `[ide.extensions].refresh_on_start` | Refresh the extensions to their newest release at each IDE start. |
| `[agent_cli].tools[].env` | A row's own terminal settings. The `claude` rows set `DISABLE_AUTOUPDATER`, so updates come only from `mios agents --update`. |

`mios-gen sync` runs `mios-gen ide-agents check`, which fails when a catalog row
has neither an extension nor a `terminal_only` reason, or when any table names a
row the catalog lacks.

## The hook

The IDE entrypoint runs the IDE server through the hook:

```sh
exec /usr/libexec/mios/mios-ide-agents start -- code-server "$@"
```

`start` never blocks the IDE. Every failure is logged and the server still starts.
As the IDE user, it does this:

1. It creates the selected rows' sign-in directories with mode 0700.
2. It writes the local provider into each `[ide.agents].local` row's client file.
3. If an executable is missing from the prefix, it starts the install in the background. The log goes to `<prefix>/.mios/install.log`.
4. It installs or refreshes the extensions in the background, into the `--user-data-dir` and `--extensions-dir` the server command names (code-server's defaults otherwise). The log goes to `~/.local/state/mios/ide-extensions.log`.
5. It runs the server with the agent environment: the prefix ahead of `PATH`, the `[ide.agents].export` names, and each row's `env`. The integrated terminal inherits this environment.

An entrypoint that execs the server itself can run
`eval "$(/usr/libexec/mios/mios-ide-agents start)"` instead.

The IDE service needs one line, which mounts the prefix that tmpfiles declares on
the host:

```ini
Volume=/var/lib/mios/agent-cli:/var/lib/mios/agent-cli:rw
```

In a `podman run` ExecStart, the same line is
`--volume /var/lib/mios/agent-cli:/var/lib/mios/agent-cli:rw`.

Without that mount, `start` logs that the prefix is missing. The image payload
under `[agent_cli].linux_prefix` (the `/usr/bin` wrappers) stays on `PATH`.

## The Day-N prefix

`usr/lib/tmpfiles.d/50-mios.conf` declares `/var/lib/mios/agent-cli` (0755) for
the operator account, UID 1000, which is the IDE user (Law 2). The prefix has
this layout:

- `npm/` holds the npm rows. Their executables are in `npm/bin`.
- `uv/`, `tools/` and `bin/` hold the uv-tool rows.
- `native/` holds the script rows.
- `.mios/` holds the lock, `state.json` and the install log.

The install runs as the prefix owner and refuses root. Several things can only
change with the operator's OK:

- `mios agents --update` shows the plan and asks before it installs the newest
  release of every selected row and extension.
- `mios agents --update --yes` is the same OK, given on the command line.
- `mios agents --update --dry-run` prints the plan and changes nothing.

`mios-gen ide-agents plan` prints the same plan as JSON. Its `--update` flag plans
every row, not only the missing ones.

The global `/usr/bin` wrappers (`mios agent NAME`) keep running the immutable image
payload. The prefix is writable by the operator account, and a wrapper may run as
another user. The prefix is therefore reached only through the IDE terminal `PATH`
of its owner.

Rows that run from the image are not reinstalled:

- `zcode` is a pinned source build (`[agent_cli.zcode]`). Its newest release is the
  pin.
- `gh-agent-task` is a command of the system `gh` package.

## Extensions

code-server installs extensions from Open VSX. `[ide.extensions].install` covers
the `claude`, `codex`, `gemini` and `opencode` rows. The other rows run from the
terminal, and `terminal_only` records why:

- `copilot` has no extension on Open VSX. The marketplace that carries it licenses
  it to the vendor's own editors only, so code-server cannot use it.
- `agy`, `zcode`, `aider` and `jules` have no extension on Open VSX.
- `gh-agent-task` is a command of the system `gh` CLI.
- `claude-cloud` and `codex-cloud` are served by the extension and CLI of their base
  row.

## Endpoints and sign-in

The local MiOS AI is preconfigured from the SSOT through the resolver's exports:

- The IDE terminal gets `MIOS_AI_ENDPOINT`, `MIOS_AI_MODEL` and
  `MIOS_AI_AGENT_MODEL`. A value already in the IDE's environment wins.
- The `opencode` row gets the owned local provider. It is written by
  `mios-ai-config --opencode-stdin`, with the front door's advertised model
  (`MIOS_AI_AGENT_MODEL`).
- The MiOS shell (`mios`) reads the same exports.
- `mios agent NAME` routes any catalog row through the local endpoint.

The IDE wires no model of its own. It takes `MIOS_AI_AGENT_MODEL` from the SSOT,
so the lane tiers' tool-safe floor applies unchanged: q8_0+ KV cache, Q4_K_M+
weights, and Q8_0 below 4B parameters, reasoning models included.

Vendor rows keep their own sign-in. The terminal never receives
`OPENAI_BASE_URL` or any credential. Agents never handle, print or store the
operator's credentials, and no SSOT value the IDE exports may name one.

The `[ide.agents.state]` paths hold each row's sign-in. They live in the IDE home,
which the IDE service mounts as its user volume:

| Row | Paths |
|---|---|
| `claude`, `claude-cloud` | `~/.claude/`, `~/.claude.json` |
| `codex`, `codex-cloud` | `~/.codex/` |
| `gemini` | `~/.gemini/` |
| `agy` | `~/.gemini/antigravity-cli/` |
| `copilot` | `~/.copilot/` |
| `opencode` | `~/.config/opencode/`, `~/.local/share/opencode/` |
| `zcode` | `~/.zcode/` |
| `jules` | `~/.config/jules/` |
| `gh-agent-task` | `~/.config/gh/` |

## Install steps

1. Build the image. tmpfiles creates `/var/lib/mios/agent-cli` on the host at boot.
2. Wire the hook into the IDE entrypoint, and add the `Volume=` line to the IDE service.
3. Start the IDE. The first start fills the prefix in the background, and the image payload serves until it finishes.
4. **Operator:** in the IDE terminal, sign in once per host to each vendor row you use. Run its own login command (for example `claude`, `codex login`, `gemini`, `copilot`, `gh auth login`, `jules login`, `opencode auth login`). The credentials land in the paths above and persist with the IDE home.
5. **Operator:** sign in to each editor extension that asks, in the extension's own view.
6. Later, run `mios agents --update` and approve it to take the newest releases.
