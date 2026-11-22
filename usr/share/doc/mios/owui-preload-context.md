<!-- AI-hint: Source-only fix for automatic knowledge/memory preloads appearing after the current user request. -->
<!-- AI-related: usr/share/mios/open-webui/patches/preload-context.patch, usr/lib/mios/agent-pipe/test_mios_owui-preload-context.py, .devloop/handoff/mios-owui-preload-context.json -->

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

Use copies of the exact versions recorded in the handoff receipt:

```sh
python3 usr/lib/mios/agent-pipe/test_mios_owui-preload-context.py \
  --middleware /private-stage/middleware.after.py \
  --misc /private-stage/misc.py \
  --gateway /private-stage/vision_context.py
```

Repeat against `middleware.before.py` as the required negative control.
The complete candidate module parses, and applying the patch to the pinned
original must produce the recorded candidate hash. Reject mismatched upstream
source instead of applying an approximate patch.

## Delivery boundary

This is an isolated source candidate. No installed middleware, container,
Quadlet, service, API setting or database has been changed. No live inference
or browser acceptance has been performed for the patch.

The current MiOS native SSOT selects the upstream Open WebUI image through
`images.open_webui` and `[containers.mios-open-webui.Container]`; existing OWUI
helpers configure supported APIs. No middleware patch hook or custom OWUI image
build was found. A reviewed future image can apply this version-pinned patch.
For a reversible host trial, the existing native `Volume` projection can add
one read-only mount of the patched module into its exact container path, while
preserving every existing mount and the immutable image digest. That would need
a separately reviewed source/hash backup, native projection and Open WebUI-only
restart; no such deployment is included here. Do not overlay the entire app,
replace existing Volume entries, or silently patch a newer image.

After an authorized activation, one authenticated UI-session acceptance must
show an actual non-hidden `list_memories` call plus its matching output. Hidden
manifest records or prose alone do not count. Delete only the owned test chat
and preserve compute identities. The full knowledge and memory tool surfaces
must remain available during that check.
