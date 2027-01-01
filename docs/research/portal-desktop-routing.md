<!-- AI-hint: Research note: how the native Portal client finds the agent-pipe port and signs in. -->
# Native Portal endpoint resolution

The Quickshell client reads the session projection `MIOS_PORTS_AGENT_PIPE`. If it is absent, the client asks `mios-toml-get ports agent_pipe` for the layered value. The address stays on loopback. Until a valid port is available, the client declines requests before constructing a login URL or attaching a token.

[Quickshell.env](https://quickshell.org/docs/v0.2.1/types/Quickshell/Quickshell/) returns null for missing variables. [Process](https://quickshell.org/docs/v0.2.1/types/Quickshell.Io/Process/) accepts an argument list, and [StdioCollector](https://quickshell.org/docs/v0.2.1/types/Quickshell.Io/StdioCollector/) buffers the output. This follows the resolver pattern already used in the desktop shell.

For a focused check, instantiate `PortalData` under Quickshell with the port export unset. Compare the resulting URL with the resolver and request the sign-in page without credentials. In a separate process set the export to a different valid port and inspect the URL without sending a request. The one-entry-point test also inserts a copied default and requires the port check to catch it.
