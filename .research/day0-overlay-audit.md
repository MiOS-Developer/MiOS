<!-- AI-hint: Audit of the mutable state that accumulates on a MiOS node under /etc, /var and user tiers, classified as legitimate config vs drift, plus the design of a dry-run-first "neutralize to vendor Day-0" verb with a receipt. -->
# Day-0 overlay audit: mutable node state and a neutralize verb

- **Run:** 2026-11-29 (UTC). Repository baseline: mios.git `ac3ccbb` (main).
- **Scope:** every place state builds up on a running MiOS node outside the
  immutable image. Each item is classified as legitimate host/user configuration,
  runtime state or drift, and a verb is designed that returns a node to vendor
  Day-0 without breaking USR-OVER-ETC (Law 1) or NATIVE-DROPINS (Law 13).
- **Evidence rules:** repository facts cite paths in this tree. Live-node facts
  (the MiOS-DEV and B550 drop-ins) come from the coordination request, are not
  in the tree, and are marked **unverified**. Design statements are **proposal**.
- **Status:** audit and plan only. Nothing here is implemented.

## 1. Ground facts

- `/usr` is composefs with verity (`usr/lib/ostree/prepare-root.conf`:
  `[composefs] enabled = verity`), so the image half is already Day-0 by
  construction. `bootc upgrade`/`rollback` replace it whole.
- `/etc` is persistent, not transient (`[etc] transient = false`, same file).
  ostree 3-way-merges it on every upgrade, so anything written to `/etc`
  survives indefinitely. That is the main place drift accumulates.
- `/var` is never touched by an upgrade. Every MiOS `/var` path is declared in
  `usr/lib/tmpfiles.d/50-mios.conf` (Law 2), plus `mios-greeter.conf`.
- Config resolves tier-major (`usr/lib/mios/mios_toml.py` `layer_paths`):
  vendor `/usr/share/mios/mios.toml` < `/usr/lib/mios/mios.d/*.toml` <
  `/etc/mios/mios.toml` < `/etc/mios/mios.d/*.toml` < `~/.config/mios/mios.toml`
  < `~/.config/mios/mios.d/*.toml`. Fragments sort by basename within a tier.
  An empty string never overrides a non-empty value below it (`deep_merge`).
  The Rust resolver (`tools/native/mios-resolver/src/layers.rs`) and the
  `userenv.sh` twins agree.
- **Consequence:** removing a host or user fragment always falls back to the
  vendor value. No vendor fragment can outrank it. So "neutralize" can be
  defined as *removing* higher-tier state, never as *editing* vendor state.

## 2. Inventory and classification

Classes:
- **CONFIG:** legitimate host or user choice. Preserve it by default.
- **IDENTITY:** what makes this node this node. Preserve it always, unless the
  operator names it.
- **STATE:** runtime data. Reset only by an explicit scope.
- **DRIFT:** host-tier state no SSOT writer owns, or state that violates an
  SSOT floor. This is the default neutralize target.
- **DERIVED:** regenerated from the SSOT. Safe to delete and re-render.

### 2.1 `/etc/mios` (host tier)

| Path | Writer | Class |
|---|---|---|
| `/etc/mios/mios.toml` | `installation/mios-install.sh:839-841`; `mios-build-driver:277` (promotes `~/Downloads/mios.toml`) | CONFIG |
| `/etc/mios/mios.d/10-identity.toml` | `mios-install.sh:973-985` `write_host_identity` | IDENTITY |
| `/etc/mios/mios.d/50-cloud.toml`, `55-cloud-gce.toml` | cloud entry points (`[deployment.cloud].dropin`, `[deployment.cloud.gce].dropin`) | CONFIG for cloud nodes |
| `/etc/mios/mios.d/<any other>.toml` | **no SSOT writer** | **DRIFT** (see 3) |
| `/etc/mios/secrets.env` (0600) | `sec/rotate-quadlet-secrets.py --init` via `mios-secret-init.service` | IDENTITY (Law 11) |
| `/etc/mios/secrets/` | same | IDENTITY |
| `/etc/mios/install.env` | `system-sync-env.sh` (`mios sync-env`); `mios-build-driver:348` | DERIVED |
| `/etc/mios/role.conf` | tmpfiles `C` from `/usr/share/mios/role.conf.example`; `mios blade set` | CONFIG |
| `/etc/mios/hermes/api.env`, `/etc/mios/owui-admin-password`, `owui-admin.key` | `mios-hermes-firstboot`, `mios-owui-bootstrap-admin` | IDENTITY |
| `/etc/mios/ai/v1/mcp.json` | `mios-mcp-enable-tier0.sh:26` | CONFIG |
| `/etc/mios/ai/system-prompt.md` | `mios-install.sh:1368-1386` | DERIVED (from `/usr/share/mios/ai`) |
| `/etc/mios/cron-rules.toml` | `mios daemon --install-cron` | CONFIG |
| `/etc/mios/gateway/config.yaml`, `searxng/settings.yml` | tmpfiles `C` seed, then edited | CONFIG once edited; DRIFT if identical to the seed |
| image-shipped `/etc/mios/*` (`ai/config.json`, `kb.conf.toml`, `clevis-luks.env`, `ipa-enroll.env`, ...) | the image (3-way merge) | vendor; locally modified copies are DRIFT |

### 2.2 `/etc/systemd`, `/etc/containers/systemd`

| Path | Writer | Class |
|---|---|---|
| `/etc/containers/systemd/mios-llm-light.container.d/30-mios-light-backend.conf` | `mios-gen light-backend --apply` (`[llamacpp.light_runtime].dropin`) | DERIVED |
| `/etc/containers/systemd/mios-llm-heavy.container.d/30-mios-heavy-engine.conf` | `mios-heavy-engine.service` → `mios-gen model-tier --image-dropin --apply` | DERIVED |
| `.../<quadlet>.container.d/20-mios-igpu.conf` | `mios-gpu-passthrough` | DERIVED (hardware-derived) |
| `.../mios-open-webui.container.d/99-enable-signup-once.conf` | **no creator in the tree**; removed by `mios-hermes-firstboot:818-824` | DRIFT if present after an admin exists |
| `/etc/systemd/system/mios-ttyd-*.service.d/10-mios-user.conf` | `mios-hermes-firstboot:922-929` | DERIVED (from `[identity]`) |
| `/etc/systemd/system.conf.d/10-watchdog.conf` | `hw/watchdog_manager.py` | DERIVED |
| `/etc/systemd/system.conf` (in-place CPUAffinity edit) | `tune-performance.sh:852-866` (keeps a backup) | **DRIFT**: an in-place edit of a vendor file, violating Law 1's intent |
| `/etc/systemd/system/mios-fhs-sync.service` | `miosd fhs-sync --install-service` | CONFIG (opt-in) |
| `/etc/systemd/system/*.wants/*` from runtime `systemctl enable` | `gpu-detect:108`, `libvirtd-firstboot:30`, `mios-hermes-firstboot:912-954` | DERIVED where a firstboot owns it; otherwise DRIFT against `usr/lib/systemd/system-preset/90-mios.preset` |
| any other `*.d/*.conf` or unit under `/etc/systemd` or `/etc/containers/systemd` | **no SSOT writer** | **DRIFT** |

### 2.3 `/var`

| Path | Class | Notes |
|---|---|---|
| `/var/lib/mios/pgvector` | STATE | the agent datastore; never in default scope |
| `/var/lib/mios/llamacpp/models`, `/var/lib/mios/vllm/model` | STATE (downloaded weights) | re-fetchable (`mios-models-firstboot`), but large: about 74 GB per the `[[ai.firstboot_models]]` comment |
| `/var/lib/mios/llamacpp/slots`, `heavy/{cache,slots}` | STATE (KV cache) | already aged out after 1 day by tmpfiles `e` |
| `/var/lib/mios/hermes*`, `open-webui`, `agent-pipe`, `daemon`, `ai/*`, `scratch`, `memory` | STATE | what `mios-ai-reset`, `mios-ai-clear`, `mios-day0-reset` and `mios-cache-clear` already target |
| `/var/lib/mios/.*-firstboot-done`, `.mok-enrolled`, `role.active`, `forge/.firstboot-done`, ... | STATE (sentinels) | gate firstboot units through `ConditionPathExists=!` |
| `/var/home/<user>` | IDENTITY + user data | never in scope |
| `/var/log/mios/**` | STATE | |

### 2.4 User tier

| Path | Class |
|---|---|
| `~/.config/mios/mios.toml` | CONFIG. Written by `miosd save_user_tier` and agent-pipe `write_user_config` as a delta against vendor and host. |
| `~/.config/mios/mios.d/*.toml` | CONFIG |
| `~/.config/mios/{system-prompt-user.md, ai/v1/*.json, env}` | CONFIG |
| `~/Downloads/mios.toml`, `mios-configurator.html` | DRIFT (staging leftovers from `mios-configurator-launch`) |

### 2.5 sysext, confext, overlays

- `systemd-sysext` and `systemd-confext` are preset-enabled (`90-mios.preset:89-90`).
  `tools/mios-sysext-pack.sh` builds `/usr/lib/extensions/mios-accelerator.raw`.
- Nothing in the tree writes `/etc/extensions`, `/var/lib/extensions` or
  confexts. **Any extension image found there is DRIFT.**
- A writable `/usr` (`bootc usr-overlay`, `ostree admin unlock`) is already
  fatal to greenboot through `verify-root.sh:30`. Neutralize reports it and
  leaves the fix to `bootc`. A reboot drops a transient overlay; an unlock needs
  `bootc rollback` or `upgrade`.

## 3. The named drift cases

All three drop-ins below are **unverified**: the names come from the
coordination request, the files exist only on the live nodes, and none of the
names occurs anywhere in this tree, mios.toml included.

| Node, file | Class | Why |
|---|---|---|
| MiOS-DEV `/etc/mios/mios.d/56-owui-tool-visibility.toml` | DRIFT | no SSOT writer emits a `56-*` fragment. If the setting is wanted fleet-wide it belongs in the vendor `[owui]` table; otherwise it is a host CONFIG choice the operator must re-declare on purpose. |
| MiOS-DEV `/etc/mios/mios.d/70-mios-heavy-recovery.toml` (q4_0 KV) | **DRIFT, floor violation** | `[llamacpp.tool_safe] chat_kv = ["q8_0", "f16"]` (mios.toml): "A 4-bit KV cache flips tool-call decisions ... q4_0 is never the fix" (also `mios-llm-light.yaml:24-26`). A host fragment that sets `heavy_cache_type = "q4_0"` silently wins over the vendor `q8_0` because of tier-major precedence. `check_tool_safe_floor` gates only the source tree and never sees `/etc`. |
| MiOS-DEV `/etc/mios/mios.d/99-mios-dev-resource-gate.toml` | DRIFT, or CONFIG if re-declared | a `99-` fragment outranks every other host fragment. Resource limits are legitimate host choices, but only through a declared key (for example `[preflight]` or `[bootstrap.dev_vm]`), not an untracked late-sorting override. |
| B550 lanes running `q4_0` KV | **DRIFT, floor violation** | same floor. Could be a host fragment, a `[llamacpp.tier_pin]` pin to a non-vendor row, or a hand-edited `30-mios-heavy-engine.conf`. The last is DERIVED and is re-rendered by `mios-gen model-tier --apply` on the next start, so a persisting q4_0 implies a host TOML source. |

**Generalisation:** a host fragment can override any SSOT floor because the
floors are enforced only in the source tree. The neutralize verb needs a
**floor check on the resolved live config** (see 4.4). Otherwise neutralizing
just waits for the next drift.

## 4. Design: `mios neutralize` (proposal)

### 4.1 Shape

- **Backend:** a Rust subcommand, `miosd neutralize`, per Law 14 and the
  "Rust static binaries" directive. The verb is `mios neutralize`, registered
  as `[verbs.neutralize]` and scaffolded with `mios new` (Law 16).
- **Mode:** plan first, always. Default is `--dry-run`. `--apply` requires a
  plan hash, `--apply --plan <sha256>`, so the operator applies exactly the plan
  they reviewed and a changed node refuses.
- **Scopes:** `--scope drift|derived|state:<name>|all-config`.
  - Default is `drift` plus `derived`.
  - `state:` scopes delegate to the existing reset scripts (4.5) and are never
    implied.
  - `all-config` also removes CONFIG. It needs `--yes-remove-config` and lists
    every key it drops.
- **Never in any scope:** `/usr` (immutable; reported only), IDENTITY,
  `/var/home`, and `pgvector` data. The last is only reachable through the
  existing `mios-ai-clear` with its own flags.

### 4.2 What it resets (scope `drift` + `derived`)

1. **Host fragments with no SSOT writer.** Each `/etc/mios/mios.d/*.toml` is
   classified against a registry of allowed host fragments, the new
   `[neutralize.host_fragments]` table in mios.toml, which lists
   `10-identity.toml`, `50-cloud.toml`, `55-cloud-gce.toml` and the writer of
   each. Unlisted fragments are moved aside, not deleted (4.3).
2. **Host fragments that break an SSOT floor.** Example: KV type outside
   `[llamacpp.tool_safe].chat_kv`, or a weight quant below its floor rank. Only
   the offending keys are removed; the rest of the fragment is kept. This is the
   one in-place edit the verb makes.
3. **`/etc` files that differ from the image.** Read from
   `ostree admin config-diff`, which no code calls today:
   - image-shipped files that were modified are restored to the image copy
     (`/usr/etc` in the deployment);
   - added files with no SSOT writer are moved aside;
   - files with a writer (2.1, 2.2) are left alone.
4. **systemd and quadlet drop-ins without a writer** under `/etc/systemd` and
   `/etc/containers/systemd` are moved aside. `.wants` symlinks that contradict
   `90-mios.preset` are re-applied with `systemctl preset`.
5. **DERIVED files are deleted and re-rendered by their generator.** The plan
   lists each generator command:
   - `install.env` ← `mios sync-env`;
   - light and heavy drop-ins ← `mios-gen light-backend`, `model-tier --apply`;
   - ttyd drop-ins ← the firstboot step.

   Regeneration happens after removal, so any surviving host CONFIG is applied.
6. **Extension images** under `/etc/extensions` and `/var/lib/extensions`:
   moved aside, then `systemd-sysext refresh` and `systemd-confext refresh`.

### 4.3 What it preserves, and how it undoes

- Nothing is deleted outright. Each removed file moves to
  `/var/lib/mios/neutralize/<receipt-id>/` with its original path and mode
  preserved. That directory is declared in tmpfiles (Law 2), with an `e` age
  from a new `[neutralize].quarantine_days` key.
- `mios neutralize --undo <receipt-id>` restores those files byte for byte and
  then re-runs the same generators.
- The user tier is out of scope by default. `--user` runs the same algorithm
  over `~/.config/mios/mios.d` and the staging leftovers (2.4), as that user,
  with no root.

### 4.4 Floors on the live node

- `mios neutralize --check` runs the resolved live config (`mios-resolver
  --emit=json` over the real layers) through the same `tool_safe` and floor
  logic `mios-gen tool-safe --check` applies to the tree. It exits non-zero
  naming the tier and file that set each offending key.
- It is wired as a greenboot **wanted** check (advisory, never rolls back), so
  the q4_0 class of drift is reported at every boot instead of found by hand.
- `cfg/drift_reconciler.py` is a stub: it returns a hard-coded "0 drift" and
  has no callers. It is retired in favour of this check rather than extended.

### 4.5 How it relates to the existing resets

`mios-day0-reset`, `mios-ai-reset`, `mios-ai-clear` and `mios-cache-clear`
already reset AI runtime **state** (pgvector tables, OWUI sqlite, hermes
homes, caches), each with its own preserve list.

`neutralize` does not duplicate them:
- a `state:<name>` scope calls the matching script with `--dry-run` during
  planning and for real during apply, and records its output in the receipt;
- `mios-day0-reset` keeps its name and becomes `neutralize --scope state:ai`
  plus a wrapper.

Firstboot sentinels are reset only with `--scope state:firstboot`, which
re-arms the `ConditionPathExists=!` units. That scope re-pulls models only if
`.models-firstboot-done` is in it, and the plan states the download size.

### 4.6 Dry-run output and receipt (OpenAI-format schema)

The plan and the receipt are one JSON document validated by a strict
`response_format`-style schema, per the global OpenAI-format directive. It
ships as `usr/share/mios/schemas/neutralize-receipt.json`:

```json
{"type": "json_schema", "json_schema": {"name": "mios_neutralize_receipt", "strict": true, "schema": {
  "type": "object", "additionalProperties": false,
  "required": ["receipt_id", "mode", "node", "image", "scopes", "plan_sha256", "actions", "floors", "result"],
  "properties": {
    "receipt_id": {"type": "string"},
    "mode": {"type": "string", "enum": ["dry-run", "apply", "undo", "check"]},
    "node": {"type": "object", "additionalProperties": false, "required": ["hostname", "role"],
             "properties": {"hostname": {"type": "string"}, "role": {"type": "string"}}},
    "image": {"type": "object", "additionalProperties": false, "required": ["ref", "digest", "booted"],
              "properties": {"ref": {"type": "string"}, "digest": {"type": "string"}, "booted": {"type": "boolean"}}},
    "scopes": {"type": "array", "items": {"type": "string"}},
    "plan_sha256": {"type": "string"},
    "actions": {"type": "array", "items": {"type": "object", "additionalProperties": false,
      "required": ["path", "class", "action", "reason", "writer", "quarantine_path", "regenerate"],
      "properties": {
        "path": {"type": "string"},
        "class": {"type": "string", "enum": ["drift", "derived", "config", "state", "identity", "vendor"]},
        "action": {"type": "string", "enum": ["move-aside", "restore-image-copy", "strip-keys", "regenerate", "preset", "delegate", "report-only", "keep"]},
        "reason": {"type": "string"},
        "writer": {"type": ["string", "null"]},
        "quarantine_path": {"type": ["string", "null"]},
        "regenerate": {"type": ["string", "null"]}}}},
    "floors": {"type": "array", "items": {"type": "object", "additionalProperties": false,
      "required": ["key", "value", "allowed", "tier", "file"],
      "properties": {"key": {"type": "string"}, "value": {"type": "string"},
                     "allowed": {"type": "array", "items": {"type": "string"}},
                     "tier": {"type": "string", "enum": ["vendor", "host", "user"]}, "file": {"type": "string"}}}},
    "result": {"type": "string", "enum": ["planned", "applied", "partial", "refused", "undone", "clean", "violations"]}}}}}
```

- **Dry run:** prints the human table (path, class, action, reason) and writes
  the JSON to stdout with `--json`.
- **Apply:** writes the receipt to
  `/var/lib/mios/neutralize/<receipt-id>/receipt.json` and records it in the
  pgvector `event` table, where the hash chain covers it (`mios-chain-verify`).

### 4.7 Laws

- **Law 1 (USR-OVER-ETC):** never writes `/usr`. Restoring a modified `/etc`
  file uses the deployment's own `/usr/etc` copy.
- **Law 2 (NO-MKDIR-IN-VAR):** the quarantine directory is declared in tmpfiles.
- **Law 7 (NO-HARDCODE):** the allowed-fragment registry, quarantine age and
  floor tables are SSOT keys.
- **Laws 8 and 9:** the registry and schema are projected; the verb's `MIOS_*`
  references are emitted.
- **Law 13 (NATIVE-DROPINS):** classification works per tier and per fragment.
  It never flattens tiers and never moves a higher-tier fragment into a lower
  tier.
- **Laws 14 and 16:** Rust backend, scaffolded verb.
- **Law 11:** secrets are never read into the plan or receipt. `secrets.env` is
  listed by path and class only.

## 5. Lanes (proposal; for the post-merge roadmap)

| Lane | Owned paths | Positive control | Negative control |
|---|---|---|---|
| N1 registry + schema | `usr/share/mios/mios.toml` (`[neutralize]`, `[verbs.neutralize]`), `usr/share/mios/schemas/neutralize-receipt.json`, tmpfiles line | `check_mios_toml_integrity`; the schema validates a sample receipt | a receipt with an extra key fails strict validation |
| N2 live floor check | `src/mios-rs/miosd/src/neutralize/check.rs`, greenboot wanted check | a fixture `/etc` with vendor KV exits 0 | a fixture host fragment with `heavy_cache_type = "q4_0"` exits 1, naming the file and tier |
| N3 plan/apply/undo | `src/mios-rs/miosd/src/neutralize/{plan,apply}.rs` | dry-run on a fixture root lists the planted unowned fragment as `move-aside` | `--apply` with a stale `--plan` hash refuses; `--undo` restores the fixture byte for byte |
| N4 state delegation | wrappers around `mios-day0-reset` / `mios-ai-*` | `--scope state:ai --dry-run` lists the same tables the script does | an unknown `state:` scope is refused |
| N5 retire stub | delete `usr/libexec/mios/cfg/drift_reconciler.py` | indexes regenerate clean | none |

## 6. Open questions for the operator

1. Should the three MiOS-DEV fragments be promoted, re-declared or dropped?
   - `56-owui-tool-visibility` → a vendor `[owui]` key, or dropped?
   - `99-mios-dev-resource-gate` → a declared `[bootstrap.dev_vm]` key, or dropped?
   - `70-mios-heavy-recovery`: the q4_0 KV part must go per `tool_safe`. Does it
     carry anything else worth keeping?
2. Is `restore-image-copy` for modified vendor `/etc` files acceptable by
   default, or report-only until reviewed?
3. Should the floor check fail greenboot (`required.d`, rollback) instead of
   only warning (`wanted.d`)? This audit assumes warn.
