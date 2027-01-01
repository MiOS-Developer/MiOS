<!-- AI-hint: How a MiOS owner opts supported new workspace workers into the provider's Remote Control from the host mios.toml override, and what the workspace still owns. -->
<!-- AI-related: tools/native/mios-agent-relay/src/front/mod.rs, /etc/mios/mios.toml -->
# Per-worker Remote Control

The MiOS Workspace owns worker launch and lifecycle. Remote Control is an
optional capability of the provider's existing account, not an alternative
worker launcher.

A MiOS owner can set the following in the machine's root-owned host override at '/etc/mios/mios.toml' to request Remote Control for every **supported new worker**:

~~~toml
[mcp.tmux.workspace.dispatch]
remote_control_owner_opt_in = true
~~~

The shipped default is off. User config and worker environment overrides cannot grant this authority. The first supported route is an interactive
Antigravity CLI 1.5.30 worker launched through the native workspace from its
signed-in local desktop account. MiOS does not perform sign-in. It attaches
the provider's single-session option to the native process; it does not run a
background daemon, open a native network listener, or modify workspace guard
permissions. The provider still controls account/organization eligibility. An
existing worker is not restarted or altered by changing this setting.

The public worker receipt reports intent, not reachability:
* 'owner_opt_in_required' ? no owner authorization on this deployment.
* 'unsupported' ? requested provider/execution mode is not verified.
* 'signed_in_supported_provider_unverified' ? local executable, version or
  current account status did not pass the read-only check.
* 'requested_unverified' ? the process started with a supported option; browser
  access still needs a same-account provider dashboard check.

Headless AGY Remote Control is not enabled: the provider's headless daemon has
a machine-wide lifecycle and is not a per-worker control surface. Codex 0.178.0
exposes an experimental App Server Remote Control request, but the RPC's
presence does not prove that remote clients are restricted to the existing
MiOS worker identity, thread, and permissions. No experimental RPC is sent.
Other providers stay local until each has a verified process-bound contract;
this does not switch a headless worker to interactive or drop its task.

Provider references: [Antigravity Remote Control](https://antigravity.google/docs/remote-control/),
[Codex App Server](https://developers.openai.com/codex/app-server).
