// AI-hint: The pool of long-lived connections to the configured MCP servers, and the tools those servers offer.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/gateway_queue.py, src/mios-rs/mios-agent-pipe/src/transport/mcp_transport.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs
use crate::{
    app::{App, Part},
    error, info,
    kernel::config,
    py,
    transport::mcp_transport::McpClient,
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

type Clients = Vec<(String, Arc<McpClient>)>;

/// `MCPClientPool` and server.py's `_MCP_POOL`. Where Python has no pool, this one is empty.
#[derive(Default)]
pub struct McpClientPool {
    clients: Mutex<Clients>,
    tools: RwLock<Vec<Value>>,
}

impl Part for McpClientPool {
    fn build(_: &App) -> Self {
        Self::default()
    }
}

impl McpClientPool {
    /// Connect the enabled `[tools].mcp_servers` and list their tools; a server that fails is logged
    /// and skipped. Does nothing unless `MIOS_CONVERGE_IMAGE_MCP_POOL_ENABLE` is on.
    pub fn startup<'a>(&'a self, app: &'a Arc<App>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let enable = config::env_str(app, "MIOS_CONVERGE_IMAGE_MCP_POOL_ENABLE", "false");
            if !matches!(enable.to_lowercase().as_str(), "true" | "1" | "yes" | "on") {
                return;
            }
            let clients = connections(&config::toml_section(app, "tools")["mcp_servers"]);
            // Held before the first connection, so shutdown also closes a start-up that was cut short.
            self.clients
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone_from(&clients);
            let mut tools = Vec::new();
            for (sid, client) in &clients {
                let reply = client.list_tools(app, None).await;
                if let Err(why) = collect_tools(sid, &reply, &mut tools) {
                    error!("Failed to connect MCP client {sid}: {why}");
                }
            }
            *self.tools.write().unwrap_or_else(PoisonError::into_inner) = tools;
        })
    }

    /// Close every connection and forget the tools.
    pub fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let clients =
                std::mem::take(&mut *self.clients.lock().unwrap_or_else(PoisonError::into_inner));
            self.tools
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
            if !clients.is_empty() {
                info!("MCP Client Pool shutting down...");
            }
            for (_, client) in clients {
                client.close().await;
            }
        })
    }

    /// Each tool as `{"name": "mcp.<server>.<tool>", "description", "inputSchema"}`.
    pub fn get_tools(&self) -> Vec<Value> {
        self.tools
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// `value or None`
fn set(value: &Value) -> Option<&Value> {
    Some(value).filter(|value| py::truthy(value))
}

/// A connection, not yet opened, for each enabled server.
fn connections(servers: &Value) -> Clients {
    let mut clients = Clients::new();
    for (sid, server) in servers.as_object().into_iter().flatten() {
        if !server.is_object() {
            error!("Failed to connect MCP client {sid}: its configuration is not a table");
            continue;
        }
        if !server.get("enabled").is_none_or(py::truthy) {
            continue;
        }
        let transport = server.get("transport").map_or("stdio".into(), py::str);
        let client = if transport == "stdio" {
            McpClient::stdio(
                &py::str_or_empty(&server["command"]),
                set(&server["args"]).unwrap_or(&Value::Null),
                set(&server["env"]).unwrap_or(&Value::Null),
                server["cwd"].as_str(),
            )
        } else {
            let url = set(&server["url"]).unwrap_or(&server["server_url"]);
            McpClient::http(
                &py::str_or_empty(url),
                set(&server["headers"]).unwrap_or(&Value::Null),
                &transport,
            )
        };
        clients.push((sid.clone(), Arc::new(client)));
    }
    clients
}

/// Adds the tools of one `tools/list` reply; those before an unusable entry are kept.
fn collect_tools(sid: &str, reply: &Value, tools: &mut Vec<Value>) -> Result<(), String> {
    if let Some(why) = set(&reply["error"]) {
        return Err(why
            .get("message")
            .map_or("MCP discovery failed".into(), py::str));
    }
    for tool in reply["result"]["tools"].as_array().into_iter().flatten() {
        let name = tool.get("name").ok_or("a tool has no name")?;
        tools.push(json!({
            "name": format!("mcp.{sid}.{}", py::str(name)),
            "description": tool["description"],
            "inputSchema": set(&tool["inputSchema"]).cloned().unwrap_or_else(|| json!({})),
        }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_servers_connect_and_name_their_tools() {
        let clients = connections(&json!({
            "playwright": {"enabled": true, "command": "npx", "args": ["-y"], "env": {"A": "b"}},
            "disabled_srv": {"enabled": false, "transport": "stdio"},
            "zero": {"enabled": 0},
            "web": {"transport": "http", "server_url": "http://127.0.0.1:9/mcp"},
            "bad": "npx",
            "bare": {},
        }));
        let ids: Vec<_> = clients.iter().map(|(sid, _)| sid.as_str()).collect();
        assert_eq!(ids, ["playwright", "web", "bare"]);
        assert!(connections(&Value::Null).is_empty());

        let schema = json!({"type": "object", "properties": {"url": {"type": "string"}}, "required": ["url"]});
        let listed = json!({"result": {"tools": [
            {"name": "navigate", "description": "Navigate to URL", "inputSchema": schema},
            {"name": "bare"},
            {"description": "nameless"},
            {"name": "after"},
        ]}});
        let expected = json!([
            {"name": "mcp.playwright.navigate", "description": "Navigate to URL", "inputSchema": schema},
            {"name": "mcp.playwright.bare", "description": null, "inputSchema": {}},
        ]);
        let mut tools = Vec::new();
        for (reply, outcome) in [
            (listed, Err("a tool has no name")),
            (
                json!({"error": {"code": -32000, "message": "refused"}}),
                Err("refused"),
            ),
            (
                json!({"error": {"code": -32000}}),
                Err("MCP discovery failed"),
            ),
            (json!({"result": {}}), Ok(())),
        ] {
            let got = collect_tools("playwright", &reply, &mut tools);
            assert_eq!(got, outcome.map_err(String::from), "{reply}");
            assert_eq!(json!(tools), expected, "{reply}");
        }
    }

    /// The Python pool gives the same tool for this server and configuration.
    #[tokio::test]
    async fn the_pool_opens_when_switched_on_and_survives_a_failing_server() {
        const SWITCH: &str = "MIOS_CONVERGE_IMAGE_MCP_POOL_ENABLE";
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("server.sh");
        std::fs::write(&script, SERVER).unwrap();
        let servers = format!(
            "[tools.mcp_servers.gone]\ncommand = \"/nonexistent/server\"\n\
             [tools.mcp_servers.here]\ncommand = \"sh\"\nargs = [{:?}]\n",
            script.to_str().unwrap()
        );
        let echo = json!([{"name": "mcp.here.echo", "description": "Say it back", "inputSchema": {"type": "object"}}]);
        for (switch, toml, connected, tools) in [
            (None, servers.as_str(), 0, json!([])),
            (Some(""), &servers, 0, json!([])),
            (Some("off"), &servers, 0, json!([])),
            (Some("Yes"), "", 0, json!([])),
            (Some("Yes"), &servers, 2, echo),
        ] {
            let mut env = vec![("PATH", "/usr/bin:/bin")];
            env.extend(switch.map(|value| (SWITCH, value)));
            let app = App::for_test(toml, &env);
            let pool = app.part::<McpClientPool>();
            let open = || pool.clients.lock().unwrap().len();
            pool.startup(&app).await;
            assert_eq!(
                (open(), json!(pool.get_tools())),
                (connected, tools),
                "{switch:?}"
            );
            pool.shutdown().await;
            assert_eq!(
                (open(), pool.get_tools().len()),
                (0, 0),
                "{switch:?} after shutdown"
            );
        }
    }

    const SERVER: &str = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id": *\("[^"]*"\|[0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case $line in
    *'"initialize"'*) body='"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"t","version":"1"}}' ;;
    *'"tools/list"'*) body='"result":{"tools":[{"name":"echo","description":"Say it back","inputSchema":{"type":"object"}}]}' ;;
    *) body='"error":{"code":-32601,"message":"Method not found"}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$body"
done
"#;
}
