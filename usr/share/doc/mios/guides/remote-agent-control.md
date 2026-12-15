<!-- AI-hint: Operator setup and authorization boundary for this node's remote lane-control MCP endpoint. -->
<!-- AI-related: /usr/share/mios/mios.toml [mcp.agents.remote], /usr/libexec/mios/mios-mcp-gateway, /usr/libexec/mios/mios-mcp-server -->

# Remote lane control

The Streamable HTTP resource is `/mcp/agents` under the existing `ai`
service. It uses the shared Portal identity provider and resource-bound OAuth
2.1 authorization with PKCE. A missing or invalid bearer token returns 401;
authenticated users outside the explicit operator allowlist return 403.
Forwarded identity headers do not authorize a request. The gateway forwards
the bearer only to the dedicated agent-control backend, which validates it
again for the exact resource. No connector receives a relay lease token.

This feature ships disabled. Each node controls only its own relay. Cross-mesh
MCP relay, automatic head takeover and desktop conversation transfer are not
implemented. An endpoint running as a system service must not be pointed at a
desktop user's private relay by loosening file permissions. Deployment needs
an approved backend running with the relay owner's identity.

## Operator configuration

In the layered `mios.toml`, set `[mcp.agents.remote]` only after deployment is
verified. `users` contains the exact shared-login account names approved to
operate these lanes; they must also pass the shared-login administrator gate.
`head_agent_id` is the existing local head's mailbox. Each item in `lanes`
contains `name`, `agent_id`, and `supervisor`, referring to existing local
participants. Do not invent accounts or automatically register replacements
for occupied identities. Keep `enabled = false` until these bindings and the
backend service identity are approved.

`[mcp.gateway.backends].agents` points to the dedicated local `/mcp/agents`
backend. The configurator carries the same default as the vendor TOML.
Existing `svc:ai` routing avoids consuming another mesh service name.

The explicit tool allowlist contains:

- `lanes_list`, `lane_status`, `lane_output`.
- `lane_send`, `lane_start`, `lane_stop`, `lane_resume`.
- `questions_pending`, `question_answer`.

There is no remote shell, arbitrary tool dispatch, raw pane capture, or access
to private agent transcripts. `lane_output` returns only output deliberately
published through the participant's authenticated local publish tool. Default
limits are 80 tail lines, 16 KiB of published output, and 60 authorized calls
per user per 60-second window. Relay message and state budgets also apply.
Audit files contain time, a hashed actor, tool name and phase; never message
bodies, arguments, bearer tokens or relay capabilities. Files are private to
the relay owner and rotate at the configured one-MiB threshold. Gateway
HTTP authentication failures do not enter the relay's per-call audit.

## Delivery and supervision

Messages and answers reach the selected existing local inbox; the configured
head receives a notification. A queued receipt is not proof of execution or
completion. Lifecycle requests go to the configured existing supervisor.
Stopping is cooperative and never kills an agent pane. Starting requires a
registered supervisor provisioned by the local head; remote control does not
create a replacement head or a supervisor from arbitrary command text.

Dispatch accepts only the named tools and their strict argument schemas. Text
is relay message data, never a shell command or an executable argument. A
supervisor must durably claim a request before acknowledging it and use the
existing native lifecycle contract. Detaching a viewer is distinct from
cancelling a task; neither viewing output nor disconnecting authorizes a
lifecycle transition.

Supervisors authenticate the actual relay record, not JSON embedded in a peer
message. Require relay-owned `authorization = "remote-policy"`, the configured
recipient, a `remote:` sender matching the SHA-256 of an allowed user, enabled
remote policy, and the exact configured lane/child/supervisor mapping. A peer
cannot supply that record field through ordinary relay send. Recheck policy
when consuming a queued request. Completion reports go to `head_agent_id`
using the supervisor's own lease and an `agent.control.completion` envelope
with operation, lane, agent_id, request_id, state and sanitized error.

A relay acknowledgement proves message consumption only. Success requires a
provider receipt for the matching operation and request, authenticated through
the supervising participant. This remote adapter does not yet verify or expose
provider receipts: its mutation responses therefore report completion as
`unconfirmed`, including when an idempotent retry returns an acknowledged relay
receipt. Published lane state is participant-reported information, not verified
provider completion. Do not display it as proof of successful execution.

Only participants holding their existing lease publish status, bounded output
and questions. Viewing is limited to configured shared lanes and their
deliberately published fields, with the current caller, lane and tool policy
checked on every call. No raw terminal or private transcript viewing is granted.
Review published text before sharing it: private transcripts
and secrets must never be copied into the publication fields. An answer uses
the pending question identifier and reaches its original participant inbox.

## Tailnet and public clients

On-tailnet, the connector URL is `https://ai.<approved-tailnet>/mcp/agents`.
Substitute the real approved service hostname; this example is not a deployed
address. Use the existing Portal authorization flow. Do not paste an API key,
relay capability or password into the connector URL.

Off-tailnet clients require a separately approved public HTTPS ingress. No
public ingress is enabled by this feature. The endpoint, authorization issuer
reachability, allowed routes and advertised resource URL must be reviewed as
one deployment: publishing only the MCP path while leaving the authorization
issuer unreachable cannot complete sign-in. The current Portal rejects Funnel
requests in its tailnet-only gate; do not remove that gate to make a connector
work. Kabu must approve the public transport and an appropriately scoped
public authorization deployment first.

For a web client's custom MCP connector setup, use its custom-app/connector
creation form, enter the approved HTTPS URL ending in `/mcp/agents`, select
OAuth authorization, save, then open its Connect/Authorize action. Kabu signs
in to the shared Portal and approves the requested resource. Exact navigation
labels depend on the deployed client interface and must be verified by Kabu
before this is treated as a completed setup. Repeat independently for each
client and node endpoint; do not reuse a token issued for another resource.

A native application's remote-control enablement is a separate operator-only
step on each node. The operator enables its local application server and the
head provisions compatible supervised sessions. An agent must not enable this
on the operator's behalf. Native application control does not replace this
MCP endpoint's authorization or notification path.

## Kill switch and acceptance

Set `mcp.agents.remote.enabled = false` in the active policy and withdraw the
approved public ingress if present. Revoke the relevant shared-login grants
when credentials or access are withdrawn. Supervisors must reject previously
queued remote requests once policy is disabled. Do not stop the local inference
backbone or kill lane panes to disable remote access.

Before enablement, run both nodes' isolated HTTP tests for missing token 401,
wrong user 403, exact nine-tool catalog, unlisted-tool rejection, and delivery
only to the selected lane plus head. Also run native relay policy, budget,
idempotency, publication and forged-record tests. On an enforcing execution
policy host, obtain approval for the artifact SHA-256 before executing a binary
that needs a trust entry; agents must never add trust themselves. Back up old
binaries before an approved install. Keep the endpoint disabled until the
actual operator and supervisor bindings are verified.
