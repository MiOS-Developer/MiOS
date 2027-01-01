// AI-hint: The MiOS MCP application: which tools each session sees and where every call goes.
// AI-related: usr/libexec/mios/mios-mcp-server
use super::{
    agy, ancestry,
    bridge::for_request,
    catalog,
    common::*,
    dispatch, ext, federation, headctx, mail,
    names::{CONTEXT, SELF, TOOL_NAMES},
    nested::Sessions,
    observe::{workspace_inventory, ObservationCache},
    proto::{valid_resource, Ctx, Handler},
    relay, worker,
};
use crate::{arr, obj};
use mios_runtime::support::Json;
use std::{collections::BTreeSet, path::Path, sync::Arc};

/// Rows of the terminal and workspace tools; "AGENTS" stands for the catalogued CLI names.
const TERMINAL_ROWS: &str = r#"[
 {
  "name": "mios_tmux_session_open",
  "description": "Open a private MiOS terminal session. Over HTTP every terminal tool needs the returned capability as its session argument; keep it private and close the session when finished.",
  "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
 },
 {
  "name": "mios_tmux_session_close",
  "description": "Reclaim an idle private terminal session and its panes.",
  "inputSchema": {
   "type": "object",
   "properties": {"session": {"type": "string"}},
   "required": ["session"],
   "additionalProperties": false
  }
 },
 {
  "name": "mios_tmux_nested_workflow",
  "description": "Run a global SSOT agent in a proven-free private tmux slot; returns exit/timeout receipts and unverified translated frames. Sends no relay message: use mios_agent_send/receive/ack. Its private HOME gets MCP config, no credentials or leases.",
  "inputSchema": {
   "type": "object",
   "properties": {
    "agent": {"type": "string", "enum": ["AGENTS"], "description": "SSOT agent to run."},
    "task": {"type": "string", "description": "Task or command instruction."},
    "branch": {
     "type": "string",
     "description": "Target git branch; cloud agents must match branch_rule (e.g. cloud/<purpose>)."
    },
    "env_id": {"type": "string", "description": "Cloud environment ID (e.g. codex-cloud)."},
    "repo": {"type": "string", "description": "owner/repo for cloud agents with repository-scoped launches (gh-agent-task)."},
    "base": {"type": "string", "description": "Base branch for cloud execution (default: main)."},
    "agent_session": {"type": "string", "description": "Target subagent session identifier."},
    "task_id": {"type": "string", "description": "Target subagent task identifier."},
    "display_title": {
     "type": "string",
     "maxLength": 96,
     "description": "Short safe label for the TeamXOS title ticker; never raw prompt text or secrets."
    },
    "id": {"type": "string", "description": "Target subagent identifier."},
    "slot": {
     "type": "integer",
     "description": "Helper slot; busy or unverified panes are refused. Omit for a proven free slot."
    },
    "worktree": {"type": "string", "description": "Absolute path of this worker's exclusive worktree."},
    "parent_agent_id": {"type": "string", "description": "Head agent_id, exported as MIOS_PARENT_AGENT_ID."},
    "worker_agent_id": {"type": "string", "description": "Worker agent_id, exported as MIOS_WORKER_AGENT_ID."},
    "timeoutSeconds": {"type": "integer", "description": "Execution timeout in seconds (default: [mcp.tmux].timeout_s)."},
    "translate_output": {"type": "boolean", "description": "Normalize output frames via loop_translate (default true)."},
    "session": {"type": "string"}
   },
   "required": ["agent", "task"],
   "additionalProperties": false
  },
  "outputSchema": {
   "type": "object",
   "properties": {
    "agent": {"type": "string"},
    "slot": {"type": "integer"},
    "visible": {"type": "boolean"},
    "paneId": {"type": ["string", "null"]},
    "windowId": {"type": ["string", "null"]},
    "owner": {"type": ["string", "null"]},
    "worktree": {"type": ["string", "null"]},
    "parentAgentId": {"type": ["string", "null"]},
    "workerAgentId": {"type": ["string", "null"]},
    "status": {
     "type": "string",
     "enum": ["completed", "failed"],
     "description": "Process completion only; no task or message delivery certification."
    },
    "exitCode": {"type": ["integer", "null"]},
    "timedOut": {"type": "boolean"},
    "duration_s": {"type": "number", "description": "Execution duration in seconds."},
    "receiptVerified": {"type": "boolean"},
    "output": {"type": "string"},
    "communication": {
     "type": "object",
     "properties": {
      "status": {"type": "string", "enum": ["not_requested"]},
      "message_id": {"type": "null"},
      "acknowledged": {"type": "boolean", "enum": [false]},
      "replyReceived": {"type": "boolean", "enum": [false]}
     },
     "required": ["status", "message_id", "acknowledged", "replyReceived"],
     "additionalProperties": false
    }
   },
   "required": [
    "agent",
    "slot",
    "visible",
    "paneId",
    "windowId",
    "owner",
    "status",
    "exitCode",
    "timedOut",
    "duration_s",
    "receiptVerified",
    "output",
    "communication"
   ]
  }
 },
 {
  "name": "mios_workspace_slots",
  "description": "Read-only view of this head's live MiOS AI workspace: head pane, owned worker slots (fleet parked=true: off canvas, still attached) and reserved empty Agents canvas panes.",
  "inputSchema": {"type": "object", "properties": {"session": {"type": "string"}}, "additionalProperties": false}
 },
 {
  "name": "mios_workspace_release_slot",
  "description": "Release an idle head-owned native worker slot (or 'all' idle slots) via verified owner/PID witness, restoring the empty Agents canvas or collapsing the Fibonacci worker spiral.",
  "inputSchema": {
   "type": "object",
   "properties": {
    "slot": {
     "oneOf": [{"type": "integer"}, {"type": "string", "enum": ["all"]}],
     "description": "Slot number to release, or 'all'."
    },
    "session": {"type": "string"}
   },
   "required": ["slot"],
   "additionalProperties": false
  }
 }
]"#;

/// Python's _sdk_server handler; owns the sessions, federation and inventory until `close`.
pub struct App {
    terminal_only: bool,
    http: bool,
    /// None for the remote agent control application, which has no other tools.
    sessions: Option<Arc<Sessions>>,
    federation: Option<Arc<federation::Federation>>,
    inventory: Option<Arc<ObservationCache>>,
    /// Set when a managed AGY client started this server.
    agy: Option<agy::Link>,
    /// Only answers the check before such a client starts.
    preflight: bool,
}

impl App {
    pub fn new(terminal_only: bool, http: bool, agent_control: bool) -> Res<Arc<App>> {
        let mut app = App {
            terminal_only,
            http,
            sessions: None,
            federation: None,
            inventory: None,
            agy: None,
            preflight: !http && agy::preflight(),
        };
        if agent_control {
            return Ok(Arc::new(app));
        }
        let data = config()?;
        let tmux = data.at("mcp.tmux").cloned().unwrap_or(obj! {});
        app.sessions = Some(Sessions::new(tmux)?);
        if !http && !terminal_only {
            app.agy = agy::Link::open();
        }
        // Caller-owned servers run as this caller, never from the agent-pipe's terminal-only child.
        if let Some(members) = (!terminal_only && !app.preflight)
            .then(|| federation::open(http))
            .flatten()
        {
            let (refresh, max) = observation_bounds(&data)?;
            members.start_background();
            if let Some(refresh) = refresh {
                let cache = ObservationCache::new(Some(members.clone()), refresh, max);
                cache.start_background();
                app.inventory = Some(cache);
            }
            app.federation = Some(members);
        }
        Ok(Arc::new(app))
    }

    pub fn close(&self) {
        if let Some(inventory) = &self.inventory {
            inventory.close();
        }
        if let Some(federation) = &self.federation {
            federation.close();
        }
        if let Some(sessions) = &self.sessions {
            sessions.close();
        }
    }

    /// The federation, when it serves this kind of request.
    fn members(&self, ctx: &Ctx) -> Option<&federation::Federation> {
        let members = self.federation.as_deref()?;
        members.serves(ctx.http.is_some()).then_some(members)
    }

    fn local_worker_tools(&self, ctx: &Ctx) -> bool {
        catalog::local_worker_tools(self.terminal_only, self.http, ctx.http.is_some())
    }

    fn listing(&self, ctx: &Ctx, sessions: &Sessions) -> Result<Vec<Json>, RpcError> {
        let catalog = if self.terminal_only || self.preflight {
            Vec::new()
        } else {
            catalog::handle_tools_list()?
        };
        self.rows(ctx, sessions, catalog).map_err(internal)
    }

    fn rows(&self, ctx: &Ctx, sessions: &Sessions, catalog: Vec<Json>) -> Res<Vec<Json>> {
        let mut rows = catalog::with_output_schema(catalog);
        if !self.preflight && !catalog::scope_uses_workspace_only() {
            sessions.default.start()?;
            rows.extend(sessions.default.tools().into_iter().map(with_session));
        }
        if sessions.enabled() {
            rows.extend(terminal_rows(&agent_cli_config()?)?);
        }
        rows.extend(relay::agent_relay_tools()?);
        if !self.terminal_only {
            rows.extend(relay::translation_tools());
        }
        let local = self.local_worker_tools(ctx);
        if local {
            rows.extend(worker::tool_rows());
        }
        if let Some(members) = self.members(ctx) {
            let native: BTreeSet<String> = rows.iter().map(|row| row.s("name").into()).collect();
            rows.extend(members.tool_rows(&native, false));
        }
        if local {
            rows = mail::project_relay_rows(rows)?;
        }
        rows.retain(|row| catalog::scope_allows(row.s("name")));
        relay::annotate_static(&mut rows);
        rows.sort_by(|a, b| a.s("name").cmp(b.s("name")));
        Ok(rows)
    }

    fn agent_tool(&self, ctx: &Ctx, name: &str, args: &Json) -> Res<Json> {
        let mut data = if self.local_worker_tools(ctx) {
            let external = !self.terminal_only
                && catalog::active_scopes().is_empty()
                && verified_workspace().is_none();
            dispatch::relay_call(name, args, external)?
        } else {
            relay::agent_relay_call(name, args)?
        };
        let global = !args.has("scope") || args.s("scope") == "global";
        if name == "mios_agent_observe" && global {
            if let Some(inventory) = &self.inventory {
                data = inventory.snapshot(&data);
            }
            data = workspace_inventory(data, &relay::agent_relay_directory()?, None);
        }
        if name == "mios_agent_list" {
            let merged = workspace_inventory(data.clone(), &relay::agent_relay_directory()?, None);
            for key in [
                "agents",
                "workspace_workers",
                "workspace_total",
                "workspace_partial",
                "workspace_peer_status",
            ] {
                if let Some(value) = merged.get(key) {
                    data.put(key, value);
                }
            }
        }
        Ok(answer(data.compact(false, false), data, false))
    }
}

/// Seconds between observations of the members and the largest answer. Bad values cost only the
/// observation: the relay call refuses such a refresh_s by itself, and no answer fits a bad size.
fn observation_bounds(data: &Json) -> Res<(Option<u64>, usize)> {
    let refresh = match need(data, "mcp.agents.observation.refresh_s")? {
        Json::Int(seconds @ 1..) => Some(*seconds as u64),
        _ => None,
    };
    let max = need(data, "mcp.agents.max_state_bytes")?;
    Ok((refresh, max.number().unwrap_or_default() as usize))
}

/// Terminal calls; the capability they need over HTTP is described once, by mios_tmux_session_open.
fn terminal_tool(sessions: &Arc<Sessions>, name: &str, args: &Json, http: bool) -> Res<Json> {
    let data = match name {
        "mios_tmux_session_open" if args.truthy() => {
            return fail("session_open accepts no arguments")
        }
        "mios_tmux_session_open" => sessions.open()?,
        "mios_tmux_session_close" => {
            if args.rows().len() != 1 || !args.has("session") {
                return fail("session_close requires only session");
            }
            sessions.retire(args.s("session"))?;
            obj! { "closed" => true }
        }
        "mios_tmux_nested_workflow" => sessions.nested_workflow(args, http)?,
        "mios_workspace_slots" => sessions.workspace_slots(args, http)?,
        "mios_workspace_release_slot" => sessions.release_workspace_slot(args, http)?,
        _ => return sessions.call(name, args, http),
    };
    let failed = name == "mios_tmux_nested_workflow" && data.s("status") == "failed";
    Ok(told(data, failed))
}

fn terminal_rows(clis: &Json) -> Res<Vec<Json>> {
    let mut names: Vec<&str> = clis.list("tools").iter().map(|row| row.s("name")).collect();
    names.sort_unstable();
    let names = names.to_json().dumps(false, true);
    match strict_json(&TERMINAL_ROWS.replace(r#"["AGENTS"]"#, &names))? {
        Json::List(rows) => Ok(rows),
        _ => fail("terminal tool rows are not a list"),
    }
}

/// The row with the optional session capability among its arguments.
fn with_session(mut row: Json) -> Json {
    let mut schema = row.get("inputSchema").cloned().unwrap_or(obj! {});
    let mut properties = schema.get("properties").cloned().unwrap_or(obj! {});
    properties.put("session", obj! { "type" => "string" });
    schema.put("properties", properties);
    row.put("inputSchema", schema);
    row
}

fn answer(text: String, data: Json, failed: bool) -> Json {
    said(&text, failed).with(&obj! { "structuredContent" => data })
}
fn told(data: Json, failed: bool) -> Json {
    answer(data.dumps(false, true), data, failed)
}
fn said(text: &str, failed: bool) -> Json {
    obj! { "content" => arr![obj! { "type" => "text", "text" => text }], "isError" => failed }
}
fn refused(error: impl std::fmt::Display) -> Json {
    said(&error.to_string(), true)
}
/// The client learns only that the request failed; the reason goes to stderr.
fn internal(error: Fail) -> RpcError {
    eprintln!("[mios-mcp] request failed: {error}");
    rpc_error(-32603, "Internal server error")
}

impl Handler for App {
    fn list_tools(&self, ctx: &Ctx) -> Result<Json, RpcError> {
        let Some(sessions) = &self.sessions else {
            let found = relay::agent_control_call("control_catalog", obj! {}).map_err(internal)?;
            return Ok(obj! { "tools" => found.list("tools") });
        };
        let mut rows = self.listing(ctx, sessions)?;
        if let Some(agy) = &self.agy {
            rows = agy.list(rows).map_err(internal)?;
        }
        Ok(obj! { "tools" => rows })
    }

    fn call_tool(&self, ctx: &Ctx, name: &str, arguments: Json) -> Result<Json, RpcError> {
        let args = if arguments.truthy() {
            arguments
        } else {
            obj! {}
        };
        let routed = ctx.http.as_ref().is_none_or(|http| http.routes_to(name));
        let Some(sessions) = &self.sessions else {
            let user = ctx
                .http
                .as_ref()
                .and_then(|http| http.control_user.as_ref());
            let Some(user) = user.filter(|user| !user.is_empty() && routed) else {
                return Ok(refused("remote control denied"));
            };
            let fields = obj! { "user" => user, "tool" => name, "arguments" => args };
            return Ok(match relay::agent_control_call("control", fields) {
                Ok(data) => {
                    let failed = data.has("error");
                    told(data, failed)
                }
                Err(_) => refused("remote control backend unavailable"),
            });
        };
        if verified_workspace().is_some_and(|held| workspace_witness() != Some(held)) {
            return Ok(refused("Workspace identity changed"));
        }
        let read_only = name == CONTEXT || name == SELF;
        if !routed || self.preflight && !read_only || !catalog::scope_allows(name) {
            return Ok(refused(
                "tool is outside scope or MCP routing headers do not match",
            ));
        }
        if TOOL_NAMES.contains(&name) {
            if !self.local_worker_tools(ctx) {
                return Ok(refused("Native worker tools require local witnessed stdio"));
            }
            let data = worker::call(name, &args);
            let failed = data.s("state") == "blocked";
            return Ok(told(data, failed));
        }
        if let Some(members) = self.members(ctx).filter(|members| members.may_own(name)) {
            if !members.owns(name) {
                // Called before a listing: list now, so the routes exist and a native name wins.
                self.listing(ctx, sessions)?;
            }
            if members.owns(name) {
                return Ok(members.call(name, &args, &ctx.cancelled));
            }
        }
        if name == "translate_frames" {
            return Ok(ext::translate(&args).map_or_else(refused, |data| told(data, false)));
        }
        if name.starts_with("mios_agent_") {
            return Ok(self.agent_tool(ctx, name, &args).unwrap_or_else(refused));
        }
        if name.starts_with("mios_tmux_")
            || ["mios_workspace_slots", "mios_workspace_release_slot"].contains(&name)
        {
            let done = for_request(&ctx.cancelled, || {
                terminal_tool(sessions, name, &args, ctx.http.is_some())
            });
            return Ok(done.unwrap_or_else(refused));
        }
        if self.terminal_only {
            return Ok(refused("unknown terminal tool"));
        }
        let confirm = catalog::elicit_confirm_tools();
        if let Some(refusal) = catalog::elicit_gate(ctx.elicit.as_deref(), name, &confirm) {
            return Ok(refused(refusal));
        }
        let without = ctx.http.as_ref().map_or("", |http| &http.without);
        Ok(catalog::handle_tools_call(name, &args, without)
            .unwrap_or_else(|error| refused(error.message)))
    }

    fn has_resources(&self) -> bool {
        !self.terminal_only && self.sessions.is_some()
    }

    fn list_resources(&self, _ctx: &Ctx) -> Result<Json, RpcError> {
        let mut rows = catalog::handle_resources_list()?;
        rows.retain(|row| {
            let valid = valid_resource(row);
            if !valid {
                eprintln!("[mios-mcp] skipped invalid resource: {:?}", row.s("uri"));
            }
            valid
        });
        rows.sort_by(|a, b| a.s("uri").cmp(b.s("uri")));
        Ok(obj! { "resources" => rows })
    }

    fn read_resource(&self, _ctx: &Ctx, uri: &str) -> Result<Json, RpcError> {
        Ok(obj! { "contents" => catalog::handle_resources_read(uri)? })
    }
}

/// The --federation-status receipt: every member is started once and listed, which also refreshes its cached catalog.
pub fn federation_status() -> Json {
    let Some(members) = federation::open(false) else {
        return obj! { "enabled" => false, "servers" => arr![], "tools" => arr![] };
    };
    let rows = members.tool_rows(&BTreeSet::new(), true);
    let mut names: Vec<&str> = rows.iter().map(|row| row.s("name")).collect();
    names.sort_unstable();
    let status = obj! { "enabled" => true }.with(&members.status());
    members.close();
    status.with(&obj! { "tools" => names })
}

/// "workspace_head", "workspace_worker" or None, from kernel and tmux evidence.
/// A scope only restricts access; it never proves an identity.
pub fn workspace_witness() -> Option<String> {
    let worker = headctx::find_worker().ok()?.map(|found| found.1);
    if let Some(row) = worker.or_else(headctx::slot_worker) {
        let root = Path::new(row.s("worktree"));
        let inside =
            root.canonicalize().ok()? == root && std::env::current_dir().ok()?.starts_with(root);
        return inside.then(|| "workspace_worker".into());
    }
    let head = headctx::head_context(false).ok()?;
    let bound = head.get("head_worktree").is_some_and(Json::truthy);
    bound.then(|| "workspace_head".into())
}

/// PLAIN: the ordinary local command without arguments, whose head may be found by process ancestry.
pub fn bind_workspace_stdio(http: bool, plain: bool) {
    ancestry::allow(plain, http);
    bind_workspace(http, workspace_witness);
}
pub(super) fn bind_workspace(http: bool, witness: impl FnOnce() -> Option<String>) {
    set_verified_workspace(None);
    if http {
        return;
    }
    let add = |scope: &str| {
        if !catalog::active_scopes().iter().any(|held| held == scope) {
            catalog::add_scope(scope);
        }
    };
    let role = env("MIOS_AGENT_ROLE").filter(|role| role == "worker" || role == "head");
    if env("MIOS_WORKER_LAUNCH_ID").is_some() {
        add("workspace_worker");
    } else if let Some(role) = role {
        add(&format!("workspace_{role}"));
    }
    let scopes = catalog::active_scopes();
    let scoped = scopes
        .iter()
        .any(|scope| scope == "workspace_head" || scope == "workspace_worker");
    let pane = env("TMUX_PANE").or_else(|| env("MIOS_TMUX_UI_PANE"));
    if !scoped
        && pane.is_none()
        && ancestry::head_context().is_none()
        && ancestry::worker_context().is_none()
    {
        return;
    }
    let witness = witness();
    set_verified_workspace(witness.clone());
    if let Some(role) = witness {
        add(&role);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ledger, proto::HttpInfo};
    use super::*;

    fn app(terminal_only: bool) -> App {
        App {
            terminal_only,
            http: false,
            sessions: None,
            federation: None,
            inventory: None,
            agy: None,
            preflight: false,
        }
    }
    fn ctx(http: Option<HttpInfo>) -> Ctx {
        Ctx {
            http,
            elicit: None,
            cancelled: Default::default(),
        }
    }

    #[test]
    fn rows_bounds_and_answers_are_the_ones_the_python_gives() {
        let clis = obj! { "tools" => arr![obj! { "name" => "b" }, obj! { "name" => "a" }] };
        let bare = obj! { "name" => "t", "inputSchema" => obj! { "type" => "object" } };
        let held = obj! { "inputSchema" => obj! {
            "properties" => obj! { "slot" => obj! {} }, "required" => arr!["slot"],
        } };
        let failed = obj! { "status" => "failed", "output" => "é" };
        let unnamed = HttpInfo {
            control_user: Some(String::new()),
            ..Default::default()
        };
        let control = |http| {
            let reply = app(false).call_tool(&ctx(http), "x", obj! {});
            reply.unwrap().dumps(false, false)
        };
        let denied =
            r#"{"content": [{"type": "text", "text": "remote control denied"}], "isError": true}"#;
        for (name, got, want) in [
            (
                "terminal rows",
                ledger::digest(&Json::List(terminal_rows(&clis).unwrap())),
                "b6e50986dc65dda7712b57dac0057a3c4c1b795e2d8fbc760d4203d0a72c5fda",
            ),
            (
                "session argument, bare",
                with_session(bare).dumps(false, true),
                r#"{"name": "t", "inputSchema": {"type": "object", "properties": {"session": {"type": "string"}}}}"#,
            ),
            (
                "session argument, held",
                with_session(held).dumps(false, true),
                r#"{"inputSchema": {"properties": {"slot": {}, "session": {"type": "string"}}, "required": ["slot"]}}"#,
            ),
            (
                "answer",
                told(failed, true).dumps(false, false),
                r#"{"content": [{"type": "text", "text": "{\"status\": \"failed\", \"output\": \"\\u00e9\"}"}], "isError": true, "structuredContent": {"status": "failed", "output": "é"}}"#,
            ),
            ("control, no gateway", control(None), denied),
            (
                "control, no user",
                control(Some(HttpInfo::default())),
                denied,
            ),
            ("control, empty user", control(Some(unnamed)), denied),
        ] {
            assert_eq!(got, want, "{name}");
        }
        // The routing headers of an older client may be missing, but never say something else.
        let given = |values: &[&str]| {
            values
                .iter()
                .map(|x| Some(x.to_string()))
                .collect::<Vec<_>>()
        };
        for (methods, names, routed) in [
            (given(&[]), given(&[]), true),
            (given(&["tools/call"]), given(&["x"]), true),
            (given(&["tools/list"]), given(&["x"]), false),
            (given(&["tools/call"]), given(&["y"]), false),
            (given(&["tools/call"]), given(&["x", "y"]), false),
            (given(&[]), vec![None], false),
        ] {
            let http = HttpInfo {
                methods,
                names,
                control_user: Some("u".into()),
                ..Default::default()
            };
            assert_eq!(
                http.routes_to("x"),
                routed,
                "{:?} {:?}",
                http.methods,
                http.names
            );
            if !routed {
                assert_eq!(control(Some(http)), denied);
            }
        }
        assert!(!app(false).has_resources());

        for (refresh, max, want) in [
            (Json::Int(2), 9, (Some(2), 9)),
            (Json::Int(0), -1, (None, 0)),
            (Json::Float(1.5), -1, (None, 0)),
            ("x".to_json(), -1, (None, 0)),
        ] {
            let name = format!("{refresh:?}");
            let cfg = obj! { "mcp" => obj! { "agents" => obj! {
                "observation" => obj! { "refresh_s" => refresh }, "max_state_bytes" => Json::Int(max),
            } } };
            assert_eq!(observation_bounds(&cfg), Ok(want), "{name}");
        }
        assert!(observation_bounds(&obj! {}).is_err());
    }

    /// A federation member that never answers a call and keeps the reason it was cancelled for.
    const MEMBER: &str = r#"while IFS= read -r line; do
  id=${line#*'"id":'}; id=${id%%[,\}]*}
  case $line in
  *'"initialize"'*) result='{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"m","version":"1"}}' ;;
  *'"tools/list"'*) result='{"tools":[{"name":"wait","inputSchema":{"type":"object"}}]}' ;;
  *'"tools/call"'*) : > "$TOP/asked"; continue ;;
  *notifications/cancelled*) printf '%s' "$line" > "$TOP/withdrawn"; continue ;;
  *) continue ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;

    /// Runs in a child with its own environment: a call whose request is cancelled does not go on.
    #[test]
    #[ignore = "started by a_cancelled_call_ends"]
    fn cancelled_call() {
        let policy = obj! {
            "enabled" => true, "max_slots" => 1, "timeout_s" => 30, "history_limit" => 900,
            "max_sessions" => 1, "session_idle_s" => 60, "helper_prompt" => "> ",
            "helper_term" => "tmux-256color", "binary" => "", "allowed_tools" => ["execute-command", "close-pane"],
        };
        let mut app = app(true);
        app.sessions = Some(Sessions::new(policy).unwrap());
        app.federation = federation::open(false);
        let members = app.federation.as_ref().unwrap();
        assert_eq!(members.tool_rows(&BTreeSet::new(), true).len(), 1);
        let run = |ctx: &Ctx, name: &str, command: &str| {
            let reply = app.call_tool(ctx, name, obj! { "command" => command });
            reply.unwrap().list("content")[0].s("text").to_owned()
        };
        let execute = "mios_tmux_execute_command";
        assert!(run(&ctx(None), execute, "echo on").contains(r#""output": "on""#));
        for (name, command, sign) in [
            (execute, "touch began; sleep 25", "began"),
            ("fx_wait", "", "asked"),
        ] {
            let (stopped, since) = (ctx(None), std::time::Instant::now());
            std::thread::scope(|scope| {
                let call = scope.spawn(|| run(&stopped, name, command));
                while !Path::new(sign).exists() {
                    assert!(!call.is_finished());
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                stopped
                    .cancelled
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                assert_eq!(call.join().unwrap(), "Request cancelled");
            });
            assert!(since.elapsed().as_secs() < 20);
        }
        let member = members.status().list("servers")[0].clone();
        assert_eq!(member.s("status"), "ready");
        assert_eq!(member.get("failures"), Some(&Json::Int(0)));
        app.close();
    }

    #[test]
    fn a_cancelled_call_ends() {
        let top = tempfile::Builder::new().prefix("sv").tempdir().unwrap();
        let arch = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "amd64"
        };
        let share = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../usr/share/mios");
        let script = format!(
            "mkdir run; tar xOf {share}/vendored/bin.tar tmux-mcp/tmux-mcp_linux_{arch}.tar.gz | tar xz tmux-mcp
             printf '%s\n' '#!/bin/sh' 'for d; do :; done; : > \"$d/tmux.conf\"' > mios-gen; chmod +x mios-gen
             exec \"$0\" --ignored --exact --nocapture front::server::tests::cancelled_call"
        );
        let file = |name: &str, text: &str| std::fs::write(top.path().join(name), text).unwrap();
        file("member.sh", MEMBER);
        file(
            "user.toml",
            &format!(
                "[mcp.servers.one]\ncommand = \"/bin/bash\"\nargs = [{:?}]\nnamespace = \"fx_\"\nenv = {{ TOP = {:?} }}\n",
                top.path().join("member.sh"),
                top.path(),
            ),
        );
        let mut child = std::process::Command::new("sh");
        child.args(["-c", &script]).current_dir(top.path());
        child.arg(std::env::current_exe().unwrap());
        for (name, file) in [
            ("HOME", ""),
            ("MIOS_TMUX_RUNTIME_DIR", "run"),
            ("MIOS_AGENT_RELAY_STATE", "relay"),
            ("XDG_STATE_HOME", "state"),
            ("MIOS_USER_TOML", "user.toml"),
            ("MIOS_GEN", "mios-gen"),
            ("MIOS_TMUX_MCP_BINARY", "tmux-mcp"),
        ] {
            child.env(name, top.path().join(file));
        }
        for name in [
            "MIOS_TMUX_UI_SOCKET",
            "MIOS_TMUX_UI_PANE",
            "MIOS_MCP_TOOL_SCOPE",
            "TMUX",
            "TMUX_PANE",
        ] {
            child.env_remove(name);
        }
        child.env("MIOS_TOML", format!("{share}/mios.toml"));
        child.env("LC_ALL", "C.UTF-8").env("MIOS_AI_MODEL", "m");
        child.env("MIOS_AI_ENDPOINT", "http://127.0.0.1:1/v1");
        let done = capture(child, None, std::time::Duration::from_secs(90)).unwrap();
        let told = text(&done.stdout) + &text(&done.stderr);
        assert!(done.code == 0 && told.contains("1 passed"), "{told}");
        // Written before the member saw its input end.
        let withdrawn = std::fs::read_to_string(top.path().join("withdrawn")).unwrap();
        assert!(withdrawn.contains("caller cancelled"), "{withdrawn}");
    }
}
