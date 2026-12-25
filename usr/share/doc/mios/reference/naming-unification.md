<!-- AI-hint: The WS-NAME workflow -- a TRUE GLOBAL minification of MiOS naming: collapse the entire TOML-key/env-var/verb/const surface onto ONE deterministic, capability-matched unified names+keys registry (mios.toml section.key <-> MIOS_SECTION_KEY, 1:1), deleting the hand-maintained translation tables. Convention + registry + phased global migration + drift-gate. -->
<!-- AI-related: tools/lib/userenv.sh, usr/lib/mios/userenv.sh, automation/lib/globals.sh, automation/lib/globals.ps1, usr/share/mios/mios.toml, usr/lib/mios/mios_toml.py, automation/98-drift-checks.sh -->

# WS-NAME — Global Naming Minification → one unified names/keys registry

**Status:** migration under verification · **Source:** operator directives 2026-07-10 and 2026-10-08 · **Effort:** XL (global, phased)

Current implementation uses `tools/native/mios-resolver/src/names.rs` for the
canonical transform and naming metadata. `mios-gen names --root .` exposes this
metadata without configuration values; `mios-gen names-registry` projects the
tracked names artifacts. Generated globals use the same export implementation.
Canonical nonempty inputs win; unique legacy inputs remain supported, with
conflicts rejected before applying any override. Ambiguous aliases and aliases
with different semantics are reported separately and never merged by spelling.

`mios-gen sync --root . --plan` validates the SSOT-declared generation pipeline
before writes. `mios-gen sync --root .` executes all existing stages. The shell
entry point and standalone names generator now delegate to the native command
and library. Compatibility deletion, remaining script ports, installed platform
verification and live configurator synchronization are still open; the phases
below describe the complete target rather than a completion claim.

## Goal

A **true global minification and refactoring** of every name in MiOS — TOML keys,
env vars, verbs, shell/PS constants, configurator data-keys, emitted vars — into
**ONE unified names+keys registry** where every name:

1. **matches its capability** (the name says what it is/does — semantic, not arbitrary),
2. follows **one naming convention** (deterministic, no exceptions), and
3. is **minified**: exactly one canonical name per capability — no synonyms, no
   duplicates, no hand-maintained translation layer, and
4. is **folded**: *similar* capabilities are combined into one unified entry
   (often parametric) rather than N near-duplicate names — e.g. the many
   per-model/per-endpoint/per-tokenizer vars fold into one indexed/typed family;
   the per-color vars are one `colors.<name>` family; per-service ports are one
   `ports.<service>` family. Fold by capability, not by lexical accident.

**Hard invariant: NO loss of functionality.** Folding combines *names*, never
behaviors — every capability reachable today stays reachable (same values, same
effect); a fold that would drop or merge a real behavior is not done. This is a
rename/collapse only.

## The model: ONE registry, no translations

There is **one unified names/keys registry** — the single SSOT for naming. It holds
**one entry per capability** (minimal, combined: duplicates/synonyms merged). Every
surface **sources the same canonical identifier directly from that one entry** —
nothing is mapped, aliased, or translated:

- **No translation layer.** The 418-entry `userenv.sh` key→env table, the
  121-const `globals.sh`/`.ps1` mirror, and every emitter rename are **deleted**.
  There is no per-name authored mapping anywhere — a name exists in exactly one
  place (the registry) and is emitted verbatim to each surface's lexical form.
- **One identifier per capability.** Each registry entry carries the capability's
  canonical token (matching what it *does*). Its TOML key and its `MIOS_*` env name
  are the **same identifier** in the two required lexical forms (dotted-lower for
  TOML, `MIOS_`-UPPER_SNAKE for env) — generated together from the one entry, so
  they can never diverge. No reader-flavored prefixes (`MIOS_VERB_*`,
  `MIOS_AGENT_PIPE_*`), no arbitrary shortenings (`MIOS_USER`, `MIOS_KEYBOARD`), no
  suffix forms (`*_PORT`).
- **Verbs + consts** are entries in the same registry: a verb's name and its backend
  (`mios-<capability>`) come from its entry; a const is just an entry's env form —
  no independently-authored constant for a value the registry already owns.

### Why this is THE minification

Today ~1,290 names are **individually authored** across `userenv.sh` (418),
`globals.sh`/`.ps1` (121×2), emitters, verbs, and configurator — many are synonyms
for the same capability. Collapsing to **one registry, sourced everywhere** removes
every authored mapping and every synonym: the name count drops to the number of
distinct capabilities, and each is defined once.

## Generated section index

<!-- BEGIN GENERATED: names-registry (mios-gen names-registry; do not hand-edit) -->

Registry total: 15167 keys.

| Section | Keys | Env prefix |
|---|---|---|
| `migration` | 29 | `MIOS_MIGRATION_` |
| `tune` | 3 | `MIOS_TUNE_` |
| `security` | 235 | `MIOS_SECURITY_` |
| `firewall` | 12 | `MIOS_FIREWALL_` |
| `ssot_consumers` | 3 | `MIOS_SSOT_CONSUMERS_` |
| `ssot_tables` | 3 | `MIOS_SSOT_TABLES_` |
| `unit_bases` | 21 | `MIOS_UNIT_BASES_` |
| `unit_projection` | 8 | `MIOS_UNIT_PROJECTION_` |
| `updates` | 9 | `MIOS_UPDATES_` |
| `identity` | 13 | `MIOS_IDENTITY_` |
| `user` | 2 | `MIOS_USER_` |
| `accounts` | 21 | `MIOS_ACCOUNTS_` |
| `mios` | 3 | `MIOS_MIOS_` |
| `agent_passport` | 1 | `MIOS_AGENT_PASSPORT_` |
| `repos` | 41 | `MIOS_REPOS_` |
| `build` | 209 | `MIOS_BUILD_` |
| `ai_tag` | 3 | `MIOS_AI_TAG_` |
| `aihints` | 3 | `MIOS_AIHINTS_` |
| `selfimprove` | 15 | `MIOS_SELFIMPROVE_` |
| `shared_login` | 26 | `MIOS_SHARED_LOGIN_` |
| `portal` | 85 | `MIOS_PORTAL_` |
| `mcp` | 201 | `MIOS_MCP_` |
| `settings_page` | 12 | `MIOS_SETTINGS_PAGE_` |
| `auth` | 6 | `MIOS_AUTH_` |
| `autounattend` | 14 | `MIOS_AUTOUNATTEND_` |
| `network` | 38 | `MIOS_NETWORK_` |
| `registry` | 6 | `MIOS_REGISTRY_` |
| `k3s` | 155 | `MIOS_K3S_` |
| `management_mesh` | 5 | `MIOS_MANAGEMENT_MESH_` |
| `power` | 4 | `MIOS_POWER_` |
| `hardware` | 22 | `MIOS_HARDWARE_` |
| `metal` | 22 | `MIOS_METAL_` |
| `meta` | 4 | `MIOS_META_` |
| `verbs` | 1793 | `MIOS_VERBS_` |
| `install_phases` | 2 | `MIOS_INSTALL_PHASES_` |
| `messages` | 38 | `MIOS_MESSAGES_` |
| `smoke_tests` | 4 | `MIOS_SMOKE_TESTS_` |
| `search` | 8 | `MIOS_SEARCH_` |
| `hermes` | 4 | `MIOS_HERMES_` |
| `gpu` | 38 | `MIOS_GPU_` |
| `sandbox` | 6 | `MIOS_SANDBOX_` |
| `laws` | 45 | `MIOS_LAWS_` |
| `boot_trust` | 13 | `MIOS_BOOT_TRUST_` |
| `pkg` | 2 | `MIOS_PKG_` |
| `ttyd` | 15 | `MIOS_TTYD_` |
| `agents` | 79 | `MIOS_AGENTS_` |
| `gateway` | 11 | `MIOS_GATEWAY_` |
| `blades` | 6 | `MIOS_BLADES_` |
| `nodes` | 30 | `MIOS_NODES_` |
| `lanes` | 20 | `MIOS_LANES_` |
| `cost` | 5 | `MIOS_COST_` |
| `audit` | 1 | `MIOS_AUDIT_` |
| `worker_tools` | 4 | `MIOS_WORKER_TOOLS_` |
| `slo` | 4 | `MIOS_SLO_` |
| `sched` | 13 | `MIOS_SCHED_` |
| `scheduler` | 8 | `MIOS_SCHEDULER_` |
| `admission` | 3 | `MIOS_ADMISSION_` |
| `reflect` | 1 | `MIOS_REFLECT_` |
| `drift_monitor` | 5 | `MIOS_DRIFT_MONITOR_` |
| `schema` | 1 | `MIOS_SCHEMA_` |
| `refactor` | 3 | `MIOS_REFACTOR_` |
| `debt` | 40 | `MIOS_DEBT_` |
| `shell_session` | 10 | `MIOS_SHELL_SESSION_` |
| `powershell` | 8 | `MIOS_POWERSHELL_` |
| `consensus` | 7 | `MIOS_CONSENSUS_` |
| `drift` | 102 | `MIOS_DRIFT_` |
| `dispatch` | 117 | `MIOS_DISPATCH_` |
| `council` | 4 | `MIOS_COUNCIL_` |
| `web_research` | 12 | `MIOS_WEB_RESEARCH_` |
| `knowledge` | 26 | `MIOS_KNOWLEDGE_` |
| `hitl` | 3 | `MIOS_HITL_` |
| `memory` | 16 | `MIOS_MEMORY_` |
| `run_template` | 4 | `MIOS_RUN_TEMPLATE_` |
| `aci` | 2 | `MIOS_ACI_` |
| `dci` | 3 | `MIOS_DCI_` |
| `refine` | 9 | `MIOS_REFINE_` |
| `planner` | 2 | `MIOS_PLANNER_` |
| `polish` | 4 | `MIOS_POLISH_` |
| `passport` | 6 | `MIOS_PASSPORT_` |
| `daemon` | 26 | `MIOS_DAEMON_` |
| `budget` | 4 | `MIOS_BUDGET_` |
| `os_control` | 13 | `MIOS_OS_CONTROL_` |
| `computer_use` | 21 | `MIOS_COMPUTER_USE_` |
| `observability` | 14 | `MIOS_OBSERVABILITY_` |
| `gossip` | 3 | `MIOS_GOSSIP_` |
| `agntcy` | 5 | `MIOS_AGNTCY_` |
| `a2a` | 16 | `MIOS_A2A_` |
| `agent_cli` | 359 | `MIOS_AGENT_CLI_` |
| `ide` | 61 | `MIOS_IDE_` |
| `monitor` | 2 | `MIOS_MONITOR_` |
| `keymap` | 22 | `MIOS_KEYMAP_` |
| `keybindings` | 593 | `MIOS_KEYBINDINGS_` |
| `browser` | 23 | `MIOS_BROWSER_` |
| `owui` | 45 | `MIOS_OWUI_` |
| `recipes` | 90 | `MIOS_RECIPES_` |
| `skills` | 11 | `MIOS_SKILLS_` |
| `reliability` | 3 | `MIOS_RELIABILITY_` |
| `agent_pipe` | 39 | `MIOS_AGENT_PIPE_` |
| `lsfs` | 4 | `MIOS_LSFS_` |
| `offline` | 3 | `MIOS_OFFLINE_` |
| `llamacpp` | 283 | `MIOS_LLAMACPP_` |
| `enhanced_session` | 4 | `MIOS_ENHANCED_SESSION_` |
| `remote` | 282 | `MIOS_REMOTE_` |
| `windows` | 2206 | `MIOS_WINDOWS_` |
| `containers` | 828 | `MIOS_CONTAINERS_` |
| `nanokvm` | 59 | `MIOS_NANOKVM_` |
| `guacamole` | 58 | `MIOS_GUACAMOLE_` |
| `streaming` | 29 | `MIOS_STREAMING_` |
| `flatpak` | 12 | `MIOS_FLATPAK_` |
| `appearance` | 6 | `MIOS_APPEARANCE_` |
| `graphics` | 5 | `MIOS_GRAPHICS_` |
| `ai` | 99 | `MIOS_AI_` |
| `desktop` | 1297 | `MIOS_DESKTOP_` |
| `image` | 32 | `MIOS_IMAGE_` |
| `install` | 4 | `MIOS_INSTALL_` |
| `bootc_install` | 6 | `MIOS_BOOTC_INSTALL_` |
| `deployment` | 64 | `MIOS_DEPLOYMENT_` |
| `edge` | 9 | `MIOS_EDGE_` |
| `hwcaps` | 3 | `MIOS_HWCAPS_` |
| `packages` | 145 | `MIOS_PACKAGES_` |
| `browser_ai` | 5 | `MIOS_BROWSER_AI_` |
| `orchestration` | 3 | `MIOS_ORCHESTRATION_` |
| `virt` | 5 | `MIOS_VIRT_` |
| `gaming` | 18 | `MIOS_GAMING_` |
| `boot` | 38 | `MIOS_BOOT_` |
| `sbom` | 8 | `MIOS_SBOM_` |
| `ports` | 174 | `MIOS_PORTS_` |
| `urls` | 2 | `MIOS_URLS_` |
| `generator` | 1 | `MIOS_GENERATOR_` |
| `services` | 1 | `MIOS_SERVICES_` |
| `pods` | 21 | `MIOS_PODS_` |
| `adguard` | 9 | `MIOS_ADGUARD_` |
| `mios-find` | 75 | `MIOS_MIOS_FIND_` |
| `compliance` | 8 | `MIOS_COMPLIANCE_` |
| `deploy` | 102 | `MIOS_DEPLOY_` |
| `vm` | 29 | `MIOS_VM_` |
| `vfio` | 8 | `MIOS_VFIO_` |
| `cockpit` | 3 | `MIOS_COCKPIT_` |
| `headscale` | 5 | `MIOS_HEADSCALE_` |
| `tailscale` | 228 | `MIOS_TAILSCALE_` |
| `greenboot` | 13 | `MIOS_GREENBOOT_` |
| `aliases` | 2 | `MIOS_ALIASES_` |
| `bootstrap` | 60 | `MIOS_BOOTSTRAP_` |
| `host` | 36 | `MIOS_HOST_` |
| `wsl2` | 58 | `MIOS_WSL2_` |
| `terminal` | 127 | `MIOS_TERMINAL_` |
| `theme` | 558 | `MIOS_THEME_` |
| `branding` | 27 | `MIOS_BRANDING_` |
| `btop` | 61 | `MIOS_BTOP_` |
| `dashboard` | 9 | `MIOS_DASHBOARD_` |
| `apps` | 15 | `MIOS_APPS_` |
| `preflight` | 12 | `MIOS_PREFLIGHT_` |
| `quadlets` | 11 | `MIOS_QUADLETS_` |
| `env` | 11 | `MIOS_ENV_` |
| `finetune` | 54 | `MIOS_FINETUNE_` |
| `artifacts` | 22 | `MIOS_ARTIFACTS_` |
| `storage` | 26 | `MIOS_STORAGE_` |
| `database` | 20 | `MIOS_DATABASE_` |
| `psi` | 7 | `MIOS_PSI_` |
| `logging` | 9 | `MIOS_LOGGING_` |
| `networks` | 5 | `MIOS_NETWORKS_` |
| `images` | 13 | `MIOS_IMAGES_` |
| `editions` | 27 | `MIOS_EDITIONS_` |
| `blade` | 254 | `MIOS_BLADE_` |
| `cat` | 7 | `MIOS_CAT_` |
| `field` | 92 | `MIOS_FIELD_` |
| `dotfiles` | 190 | `MIOS_DOTFILES_` |
| `rde` | 22 | `MIOS_RDE_` |
| `workspace` | 19 | `MIOS_WORKSPACE_` |
| `shell` | 3 | `MIOS_SHELL_` |
| `ssh` | 43 | `MIOS_SSH_` |
| `gitconfig` | 7 | `MIOS_GITCONFIG_` |
| `git_pre_commit` | 12 | `MIOS_GIT_PRE_COMMIT_` |
| `templates_parity` | 4 | `MIOS_TEMPLATES_PARITY_` |
| `template_exclude` | 1 | `MIOS_TEMPLATE_EXCLUDE_` |
| `templates` | 360 | `MIOS_TEMPLATES_` |
| `template_script_rules` | 2 | `MIOS_TEMPLATE_SCRIPT_RULES_` |
| `template_registry` | 2 | `MIOS_TEMPLATE_REGISTRY_` |
| `kargs` | 9 | `MIOS_KARGS_` |
| `testing` | 29 | `MIOS_TESTING_` |
| `pipeline` | 26 | `MIOS_PIPELINE_` |
| `langx` | 3 | `MIOS_LANGX_` |
| `template_validation` | 2 | `MIOS_TEMPLATE_VALIDATION_` |
| `template_gate` | 3 | `MIOS_TEMPLATE_GATE_` |
| `resolver` | 4 | `MIOS_RESOLVER_` |
| `tasks` | 12 | `MIOS_TASKS_` |
| `hostshim` | 2 | `MIOS_HOSTSHIM_` |
| `namespace_census` | 1 | `MIOS_NAMESPACE_CENSUS_` |
| `docs` | 74 | `MIOS_DOCS_` |
| `legibility` | 67 | `MIOS_LEGIBILITY_` |
| `eval` | 5 | `MIOS_EVAL_` |
| `ci` | 146 | `MIOS_CI_` |
| `tests` | 13 | `MIOS_TESTS_` |
| `determinism` | 7 | `MIOS_DETERMINISM_` |
| `layers` | 36 | `MIOS_LAYERS_` |
| `atlas` | 8 | `MIOS_ATLAS_` |
| `variants` | 67 | `MIOS_VARIANTS_` |
| `ps5` | 30 | `MIOS_PS5_` |
| `spec` | 83 | `MIOS_SPEC_` |
| `profiles` | 15 | `MIOS_PROFILES_` |
| `rust` | 110 | `MIOS_RUST_` |
| `tools` | 3 | `MIOS_TOOLS_` |
| `generation` | 12 | `MIOS_GENERATION_` |
| `user_preset` | 2 | `MIOS_USER_PRESET_` |
| `system` | 3 | `MIOS_SYSTEM_` |
| `mons_install` | 9 | `MIOS_MONS_INSTALL_` |
| `mons` | 127 | `MIOS_MONS_` |
| `mons_persistence` | 9 | `MIOS_MONS_PERSISTENCE_` |
| `node` | 13 | `MIOS_NODE_` |
| `open_terminal` | 9 | `MIOS_OPEN_TERMINAL_` |
| `windows_quadlets` | 29 | `MIOS_WINDOWS_QUADLETS_` |
| `testlib` | 3 | `MIOS_TESTLIB_` |
| `repro_gate` | 5 | `MIOS_REPRO_GATE_` |
| `namespace_bijection` | 2 | `MIOS_NAMESPACE_BIJECTION_` |
| `verify_snapshot` | 2 | `MIOS_VERIFY_SNAPSHOT_` |
| `android` | 9 | `MIOS_ANDROID_` |
| `security_enroll` | 3 | `MIOS_SECURITY_ENROLL_` |
| `typing` | 3 | `MIOS_TYPING_` |
| `cli_contract` | 2 | `MIOS_CLI_CONTRACT_` |
| `materialize` | 18 | `MIOS_MATERIALIZE_` |
| `env_alias_guard` | 2 | `MIOS_ENV_ALIAS_GUARD_` |
| `supply_chain` | 5 | `MIOS_SUPPLY_CHAIN_` |
| `snapshots` | 2 | `MIOS_SNAPSHOTS_` |
| `projector_coverage` | 10 | `MIOS_PROJECTOR_COVERAGE_` |
| `selinux` | 46 | `MIOS_SELINUX_` |
| `presets` | 4 | `MIOS_PRESETS_` |
| `devcontainer` | 6 | `MIOS_DEVCONTAINER_` |
| `scripts` | 7 | `MIOS_SCRIPTS_` |
| `user_units` | 561 | `MIOS_USER_UNITS_` |
| `unit_templates` | 6 | `MIOS_UNIT_TEMPLATES_` |

<!-- END GENERATED: names-registry -->

## Registry artifact

The registry is an authored SSOT — `usr/share/mios/names.toml` (or a `[names]` tree
in `mios.toml`): one entry per capability = `{ token, kind, description }`. From it,
generators emit every surface: the env exports (replacing `userenv.sh`), the
`globals.*` consts, the verb→backend bindings, the configurator `data-key`s. A
committed `names.generated.txt` mirror is the auditable flat list; the drift-gate
regenerates and diffs it. This file/tree **is** the unified names/keys list.

## Global fix categories (what the migration collapses)

From the 2026-07-10 ultracode inventory (418 userenv + 121 globals + 635 misc +
117 verbs):

- **Reader-flavored prefixes** → capability prefix: `MIOS_VERB_EMBED_MODEL`,
  `MIOS_AGENT_PIPE_VISION_MODEL`, `MIOS_STACK_MODEL`, `MIOS_MICRO_*`,
  `MIOS_TOKENIZER_*` → `MIOS_AI_*` (their key lives under `[ai]`).
- **Short/native aliases** → deterministic key form: `MIOS_USER` →
  `MIOS_IDENTITY_USERNAME`, `MIOS_HOSTNAME` → `MIOS_IDENTITY_HOSTNAME`,
  `MIOS_KEYBOARD` → `MIOS_LOCALE_KEYBOARD_LAYOUT`, `MIOS_TIMEZONE` →
  `MIOS_LOCALE_TIMEZONE`, `MIOS_AI_KEY` → `MIOS_AI_API_KEY`, `MIOS_COLOR_*` →
  `MIOS_COLORS_*`, etc. (These were the "translations"; now 1:1 with the key.)
- **Suffix-form ports** → prefix form: `MIOS_K3S_API_PORT` → `MIOS_PORTS_K3S_API`
  (section is `[ports]` → `MIOS_PORTS_*`, uniformly).
- **Emitter/synonym collapse**: any var emitted under a second name
  (`MIOS_AI_BACKEND`, `MIOS_AI_HEAVY_ENDPOINT`, …) → drop the synonym; keep the one
  key-derived name.
- **De-dup**: two keys/consts for one capability → one canonical key; delete the rest.

> Decision to confirm during Phase 0: `[ports]` → `MIOS_PORTS_*` (pure determinism)
> vs the entrenched `MIOS_PORT_*` (12/16 already). Pick ONE and apply globally; the
> drift-gate then enforces it. (Deterministic-from-section favors `MIOS_PORTS_`.)

## Phased global migration (surface-shrinking)

- **Phase 0 — freeze the convention + generator.** Land the `section.key ->
  MIOS_SECTION_KEY` transform in `mios_toml.py` + a generator that emits
  `naming.generated.txt`. Resolve the `[ports]` prefix decision. No renames yet.
- **Phase 1 — resolver becomes deterministic.** Replace the 418-entry `userenv.sh`
  table with the generic transform (both parity copies; drift-check 27 `check_bootstrap_sync` / `check_userenv_parity`). Emit BOTH
  the new canonical name AND the legacy name (compat shim) for one release.
- **Phase 2 — repoint every reader**, domain by domain, lowest-blast-radius first
  (AI-plane ~3-4 readers each; ports 5-16; identity/colors moderate). Update
  `globals.*`, emitters, configurator data-keys, code, units, docs to the canonical.
- **Phase 3 — delete the shims + legacy names.** Remove every legacy alias so only
  the unified registry ships. `grep` of any legacy name = 0.

Each phase: `just drift-gate` green + `test_mios_*` pass + byte-parity held.

## Drift-gate (make it self-enforcing)

New `automation/98-drift-checks.sh` check: regenerate `naming.generated.txt` and
FAIL if (a) it differs from the committed copy, (b) any exported `MIOS_*` var is not
a deterministic image of a `mios.toml` key, or (c) a second name maps to a key that
already has a canonical env name. This makes the minimal unified surface permanent.

## Blast radius & risks

- **Scope:** global — ~1,290 authored names collapse to the SSOT key tree (one name
  per capability). Highest-reader migrations: `MIOS_PORT_PGVECTOR` (16),
  `MIOS_PORT_HERMES` (14), `MIOS_PORT_AGENT_PIPE`/`LLM_LIGHT` (12),
  `MIOS_IDENTITY_USERNAME` (27), `MIOS_DESKTOP_FLATPAKS` (10), `MIOS_IMAGE_BASE` (10).
- **Risks:** `userenv.sh` byte-parity; `install.env` emitters read on both Windows
  and Linux; configurator data-keys (598, already key-shaped — low risk); the
  compat-shim phase guarantees no functional gap. Do it domain-by-domain, verify each.

## Phase 1 — Kept Legacy Compatibility Mappings (Shims)

During Phase 1, the following legacy non-canonical environment variable mappings are preserved as compat shims in the `userenv.sh` translation slots to guarantee backward compatibility:

- **Identity & Accounts:**
  - `identity.username` maps to `MIOS_USER` and `MIOS_DEFAULT_USER` (canonical: `MIOS_IDENTITY_USERNAME`)
  - `identity.fullname` maps to `MIOS_USER_FULLNAME` (canonical: `MIOS_IDENTITY_FULLNAME`)
  - `identity.hostname` maps to `MIOS_HOSTNAME` and `MIOS_DEFAULT_HOST` (canonical: `MIOS_IDENTITY_HOSTNAME`)
  - `identity.shell` maps to `MIOS_USER_SHELL` and `MIOS_DEFAULT_SHELL` (canonical: `MIOS_IDENTITY_SHELL`)
  - `identity.groups` maps to `MIOS_USER_GROUPS` and `MIOS_DEFAULT_GROUPS` (canonical: `MIOS_IDENTITY_GROUPS`)
  - `identity.default_password` maps to `MIOS_DEFAULT_PASSWORD` (canonical: `MIOS_IDENTITY_DEFAULT_PASSWORD`)
  - `accounts.db_backed` maps to `MIOS_ACCOUNTS_DB_BACKED` (canonical: `MIOS_ACCOUNTS_DB_BACKED`)

- **Locale:**
  - `locale.timezone` maps to `MIOS_TIMEZONE` and `MIOS_DEFAULT_TIMEZONE` (canonical: `MIOS_LOCALE_TIMEZONE`)
  - `locale.keyboard_layout` maps to `MIOS_KEYBOARD` and `MIOS_DEFAULT_KEYBOARD` (canonical: `MIOS_LOCALE_KEYBOARD_LAYOUT`)
  - `locale.language` maps to `MIOS_LOCALE` and `MIOS_DEFAULT_LOCALE` (canonical: `MIOS_LOCALE_LANGUAGE`)

- **Auth:**
  - `auth.ssh_key_action` maps to `MIOS_SSH_KEY_ACTION` (canonical: `MIOS_AUTH_SSH_KEY_ACTION`)
  - `auth.password_policy` maps to `MIOS_PASSWORD_POLICY` (canonical: `MIOS_AUTH_PASSWORD_POLICY`)

- **Network:**
  - `network.firewalld_default_zone` maps to `MIOS_FIREWALLD_ZONE` (canonical: `MIOS_NETWORK_FIREWALLD_DEFAULT_ZONE`)

- **AI Platform:**
  - `ai.endpoint` maps to `MIOS_AI_ENDPOINT` (canonical: `MIOS_AI_ENDPOINT`)
  - `ai.model` maps to `MIOS_AI_MODEL` (canonical: `MIOS_AI_MODEL`)
  - `ai.api_key` maps to `MIOS_AI_KEY` (canonical: `MIOS_AI_API_KEY`)
  - `ai.key` maps to `MIOS_AI_KEY` (canonical: `MIOS_AI_KEY`)
  - `ai.embed_model` maps to `MIOS_VERB_EMBED_MODEL` and `MIOS_AI_EMBED_MODEL` (canonical: `MIOS_AI_EMBED_MODEL`)
  - `ai.stack_model` maps to `MIOS_STACK_MODEL` (canonical: `MIOS_AI_STACK_MODEL`)
  - `ai.chat_vision_model` maps to `MIOS_AGENT_PIPE_VISION_MODEL` (canonical: `MIOS_AI_CHAT_VISION_MODEL`)
  - `ai.system_prompt_file` maps to `MIOS_SYSTEM_PROMPT_FILE` (canonical: `MIOS_AI_SYSTEM_PROMPT_FILE`)
  - `ai.tokenizer_backend` maps to `MIOS_TOKENIZER_BACKEND` (canonical: `MIOS_AI_TOKENIZER_BACKEND`)
  - `ai.tokenizer_encoding` maps to `MIOS_TOKENIZER_ENCODING` (canonical: `MIOS_AI_TOKENIZER_ENCODING`)
  - `ai.tokenizer_cache_dir` maps to `MIOS_TOKENIZER_CACHE_DIR` (canonical: `MIOS_AI_TOKENIZER_CACHE_DIR`)
  - `ai.tokenizer_path` maps to `MIOS_TOKENIZER_PATH` (canonical: `MIOS_AI_TOKENIZER_PATH`)
  - `ai.hermes_agent_repo` maps to `MIOS_HERMES_AGENT_REPO` (canonical: `MIOS_AI_HERMES_AGENT_REPO`)
  - `ai.hermes_agent_ref` maps to `MIOS_HERMES_AGENT_REF` (canonical: `MIOS_AI_HERMES_AGENT_REF`)
  - `ai.hermes_backend_url` maps to `MIOS_HERMES_BACKEND_URL` (canonical: `MIOS_AI_HERMES_BACKEND_URL`)
  - `ai.mcp_registry` maps to `MIOS_MCP_REGISTRY` (canonical: `MIOS_AI_MCP_REGISTRY`)
  - `ai.agent_venv` maps to `MIOS_HERMES_VENV` (canonical: `MIOS_AI_AGENT_VENV`)
  - `ai.agent_install_dir` maps to `MIOS_HERMES_DIR` (canonical: `MIOS_AI_AGENT_INSTALL_DIR`)

- **Ports:**
  - `ports.ssh` maps to `MIOS_PORT_SSH` and `MIOS_SSH_PORT` (canonical: `MIOS_PORTS_SSH`)
  - `ports.forge_http` maps to `MIOS_PORT_FORGE_HTTP` and `MIOS_FORGE_HTTP_PORT` (canonical: `MIOS_PORTS_FORGE_HTTP`)
  - `ports.forge_ssh` maps to `MIOS_PORT_FORGE_SSH` and `MIOS_FORGE_SSH_PORT` (canonical: `MIOS_PORTS_FORGE_SSH`)
  - `ports.cockpit` maps to `MIOS_PORT_COCKPIT` and `MIOS_COCKPIT_PORT` (canonical: `MIOS_PORTS_COCKPIT`)
  - `ports.searxng` maps to `MIOS_PORT_SEARXNG` and `MIOS_SEARXNG_PORT` (canonical: `MIOS_PORTS_SEARXNG`)
  - `ports.hermes` maps to `MIOS_PORT_HERMES` and `MIOS_HERMES_PORT` (canonical: `MIOS_PORTS_HERMES`)
  - `ports.adguard_dns` maps to `MIOS_PORT_ADGUARD_DNS` (canonical: `MIOS_PORTS_ADGUARD_DNS`)
  - `ports.adguard_ui` maps to `MIOS_PORT_ADGUARD_UI` (canonical: `MIOS_PORTS_ADGUARD_UI`)

- **Image & Sidecars:**
  - `image.base` maps to `MIOS_BASE_IMAGE` (canonical: `MIOS_IMAGE_BASE`)
  - `image.bib` maps to `MIOS_BIB_IMAGE` (canonical: `MIOS_IMAGE_BIB`)
  - `image.branch` maps to `MIOS_BRANCH` (canonical: `MIOS_IMAGE_BRANCH`)
  - `image.local_tag` maps to `MIOS_LOCAL_TAG` (canonical: `MIOS_IMAGE_LOCAL_TAG`)
  - `image.sidecars.*` map to `MIOS_*` without `IMAGE_SIDECARS` prefix (e.g., `image.sidecars.k3s` maps to `MIOS_K3S_IMAGE`)

- **Services:**
  - `services.forge.user/uid/gid` map to `MIOS_FORGE_USER/UID/GID` (canonical: `MIOS_SERVICES_FORGE_USER/UID/GID`)
  - `services.searxng.user/uid/gid` map to `MIOS_SEARXNG_USER/UID/GID` (canonical: `MIOS_SERVICES_SEARXNG_USER/UID/GID`)
  - `services.ceph.user/uid/gid` map to `MIOS_CEPH_USER/UID/GID` (canonical: `MIOS_SERVICES_CEPH_USER/UID/GID`)
  - `services.hermes.user/uid/gid` map to `MIOS_HERMES_USER/UID/GID` (canonical: `MIOS_SERVICES_HERMES_USER/UID/GID`)
  - `services.open_webui.user/uid/gid` map to `MIOS_OPEN_WEBUI_USER/UID/GID` (canonical: `MIOS_SERVICES_OPEN_WEBUI_USER/UID/GID`)
  - `services.pgvector.user/uid/gid` map to `MIOS_PGVECTOR_USER/UID/GID` (canonical: `MIOS_SERVICES_PGVECTOR_USER/UID/GID`)
  - `services.llamacpp.user/uid/gid` map to `MIOS_LLAMACPP_USER/UID/GID` (canonical: `MIOS_SERVICES_LLAMACPP_USER/UID/GID`)
  - `services.agent_pipe.user/uid/gid` map to `MIOS_AGENT_PIPE_USER/UID/GID` (canonical: `MIOS_SERVICES_AGENT_PIPE_USER/UID/GID`)
  - `services.webtools.user/uid/gid` map to `MIOS_WEBTOOLS_USER/UID/GID` and legacy `MIOS_CRAWL4AI_USER/UID/GID`
  - `services.adguard.user/uid/gid` map to `MIOS_ADGUARD_USER/UID/GID` (canonical: `MIOS_SERVICES_ADGUARD_USER/UID/GID`)

- **Storage & CephFS:**
  - `storage.cephfs.xdg_cache_home_override` maps to `MIOS_XDG_CACHE_LOCAL_PATH` (canonical: `MIOS_STORAGE_CEPHFS_XDG_CACHE_HOME_OVERRIDE`)
  - `storage.cephfs.*` map to `MIOS_CEPHFS_*` prefix instead of `MIOS_STORAGE_CEPHFS_*`

- **WSL2:**
  - `wsl2.desktop_compat.gdk_backend` maps to `MIOS_WSLG_GDK_BACKEND` (canonical: `MIOS_WSL2_DESKTOP_COMPAT_GDK_BACKEND`)
  - `wsl2.desktop_compat.moz_wayland` maps to `MIOS_WSLG_MOZ_WAYLAND`
  - `wsl2.desktop_compat.qt_platform` maps to `MIOS_WSLG_QT_PLATFORM`
  - `wsl2.dev_vm.quadlet_network_mode` maps to `MIOS_QUADLET_DEV_NETWORK_MODE`
