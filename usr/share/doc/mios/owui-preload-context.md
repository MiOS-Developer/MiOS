<!-- AI-hint: Source-only fix for automatic knowledge/memory preloads appearing after the current user request. -->
<!-- AI-related: usr/share/mios/open-webui/patches/preload-context.patch, src/mios-rs/mios-tests/src/mcp_and_agents/chat_tools.rs, tests/fixtures/owui/preload-context-contract.py, .devloop/handoff/mios-owui-preload-context.json -->

# Automatic context placement

An authenticated Open WebUI UI-session request explicitly asked for
`list_memories`, with memory enabled and the configured tool sets attached.
The saved response contained only a completed **hidden**
`list_attached_knowledge` call/result pair, then a prose answer confusing the
attached documentation collection with personal memories. That hidden pair
was created by middleware, not selected by the model. A separate API request
without `session_id` did not enable UI builtin tools and is not equivalent
evidence. A request-only policy variant also failed; no persistent prompt was
changed by this investigation.

The installed middleware builds the attached-knowledge manifest at lines
2827–2830 and appends automatic output after the current request at 3004–3021.
`hidden_tool_result` marks that output completed. Memory tools are independently
selected in `utils/tools.py:843–861`, gated by memory feature, permission and
model capability. No prefetch-only setting was found: disabling the knowledge
builtin also removes its knowledge tools, which is not an acceptable remedy.

Simply moving the synthetic assistant/tool pair before the current user loses
the data on a fresh chat: the actual gateway's
`routing/vision_context.py:_repair_message_shape` drops leading non-system
messages until a user is reached. There is no evidence that this short current
request was lost by compaction. The present patch addresses the demonstrated
placement ambiguity; live model behavior remains unverified.

## Narrow patch

The patch changes only the final initial-output insertion and adds one pure
helper. Complete, explicitly hidden `recall_memories` and
`list_attached_knowledge` pairs become automatically supplied context through
the existing `add_or_update_system_message` helper. Their saved hidden UI
output stays unchanged, but they no longer appear as a new assistant reply
after the current user message.

Every output value is serialized as JSON, with markup delimiters and Unicode
escaped. The fixed framing says that these values are untrusted data rather
than instructions or completed model-requested actions. It distinguishes
attached documents from personal memories. This quoting supplies a clear data
boundary; it is not a claim that a model is immune to prompt injection.

The current user object, including multimodal content, is preserved. Existing
system policy remains. Real calls/results, pending calls, incomplete hidden
pairs, unrelated hidden tools and continued turns without fresh preloads keep
their existing behavior. The patch does not change tool definitions, filtering,
permissions, execution, approvals, knowledge attachments or memory settings.

## Offline proof

Twelve tests execute the actual patched insertion block, the installed system
message helper and the installed gateway repair function via AST extraction.
No application import, service startup, model inference or network is needed.
Only the unchanged output converter is represented by a standard call/result
pair seam. The actual production call-selection code is not mocked.

Tests cover current-request position after gateway repair; unchanged multimodal
content; malicious closing markup/quotes/newlines retained as JSON data; existing
system policy; separate memory/document results; unchanged continued and pending
turns; mixed real calls; same-name real calls; unrelated hidden tools; incomplete
calls; and failed results. All 12 pass on the candidate. The original middleware
fails four assertions and three missing-context checks. Peak child RSS was
40,828 KiB under a 256 MiB address-space limit, with a 15-second deadline per run.

`src/mios-rs/mios-tests/src/mcp_and_agents/chat_tools.rs` (unit tier) runs this proof. MiOS tracks
the latest upstream release, so no release is frozen: `[owui.preload_context]`
names the image the SSOT runs (`image_key` = `[image.sidecars].open_webui`, the
floating `:main`). The suite reads the original middleware and misc modules out
of the newest local copy of that image, through a `podman run` with no pull and
no network, records the image ID and both module hashes it read, applies the
patch exactly (`git apply`, no fuzz) and requires that it changed the module.
The contract, `tests/fixtures/owui/preload-context-contract.py`, must then pass
on the candidate and fail on the original (the required negative control),
against this tree's `routing/vision_context.py`. Upstream source the patch no
longer applies to is rejected instead of patched approximately; the patch is
then re-cut against the new release. `MIOS_TEST_PULL_LATEST=1` pulls the image
first; without it, where no podman is usable or local storage lacks the image
(an offline CI), the suite skips as not runnable on that host.

The contract also runs by hand against explicit copies:

```sh
python3 tests/fixtures/owui/preload-context-contract.py \
  --middleware /private-stage/middleware.after.py \
  --misc /private-stage/misc.py \
  --gateway usr/lib/mios/agent-pipe/mios_pipe/routing/vision_context.py
```

## Delivery boundary

This is an isolated source candidate. No installed middleware, container,
Quadlet, service, API setting or database has been changed. No live inference
or browser acceptance has been performed for the patch.

The current MiOS native SSOT selects the upstream Open WebUI image through
`images.open_webui` and `[containers.mios-open-webui.Container]`; existing OWUI
helpers configure supported APIs. No middleware patch hook or custom OWUI image
build was found. The patch follows the latest image and is re-cut when upstream
moves (last against `:main` image 65a622149557, Open WebUI 0.13.5).
For a reversible host trial, the existing native `Volume` projection can add
one read-only mount of the module patched from that same image into its exact
container path, while preserving every existing mount. That would need
a separately reviewed source/hash backup, native projection and Open WebUI-only
restart; no such deployment is included here. Do not overlay the entire app,
replace existing Volume entries, or silently patch a newer image.

After an authorized activation, one authenticated UI-session acceptance must
show an actual non-hidden `list_memories` call plus its matching output. Hidden
manifest records or prose alone do not count. Delete only the owned test chat
and preserve compute identities. The full knowledge and memory tool surfaces
must remain available during that check.

## Reviewed host trial stage

The concrete host trial is staged, not activated, in
`/var/tmp/mios-owui-preload-host-qeqliydp`; its manifest records every input and
candidate hash. Review copies are under `.devloop/handoff/owui-preload-host/`.
The three new targets are absent during dry-run:

* `/etc/mios/mios.d/59-owui-preload-context.toml`
* `/etc/containers/systemd/mios-open-webui.container.d/59-preload-context.conf`
* `/usr/lib/mios/open-webui/compat/middleware.py`

Native `mios-gen pod-quadlets` ran against private cloned tiers, with
`MIOS_HOST_TOML_D` and `MIOS_POD_OUT` pointing into the private stage. Its only
semantic changes are the appended read-only module mount and an immutable
`Container.Image` pin. The existing Container.Image field is literal, so
changing only `images.open_webui` would not pin this host container.
The pin resolves locally to the same running image ID; no pull is necessary.
All twelve existing mounts, GroupAdd 850, host network, user, environment and
other fields are preserved. The drop-in adds one Volume entry without resetting
the existing list. The TOML fragment carries the full preserved list plus that
entry because native tier arrays replace rather than append.

Podman's Quadlet dry-run used private copies of all effective roots/drop-ins.
Both before and after emitted the correct OWUI unit and the same two unrelated
pre-existing conversion errors: unsupported `PID` in `mios-enforcer.container`
and unsupported `Runtime` in `mios-microvm-krun@.container`. The candidate adds
no conversion error. Those unrelated units were not edited or deployed.

`activate-owui-preload-host.py` defaults to a read-only live preflight, which
passed. Explicit `--activate` requires the root's review/authorization. It
checks current source hashes, running and local image IDs, exact middleware
version, the loaded baseline command, absent targets, active compute services,
and fresh Windows headroom of at least 2800 MiB. It privately backs up source
files and saved configuration rows, atomically creates the three root-owned
0644 files, and records partial progress. New nonsecret parent directories are
0755 even under a private umask. It reloads systemd, rejects unrelated generated
semantic changes, and restarts **only Open WebUI**, with a 180-second startup
deadline. It verifies the effective module hash, thirteen mounts, unchanged
existing mounts/image/resource limits, group 850, saved settings, visible model
and all compute/terminal process identities. It runs no inference or helpers.

Five bounded controller checks passed: readable files/traversable directories,
refusal to overwrite a concurrent target, normalization of environment ordering,
rejection of unrelated generated semantic changes and rejection of new generated
paths. No activation has been performed by this source lane.

Rollback uses `--rollback <private activation receipt>`. It first verifies the
owned files and that the old image tag still resolves to the original image.
It removes only the three recorded files, reloads and restarts only Open WebUI,
then verifies the original module and twelve mounts. It removes only newly
created empty directories and never restores the database or overwrites other
configuration. Partial failures remain recorded for review rather than causing
an automatic broad rollback.
