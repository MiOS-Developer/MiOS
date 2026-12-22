// AI-hint: Answers one agent-to-agent JSON-RPC call: sending a message, reading, listing and cancelling tasks, and push notification settings.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/a2a_rpc.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a_msg.rs
use crate::{
    app::App,
    federation::{
        a2a::{
            a2a_dispatch_send, a2a_fire_push_notifications, a2a_principal_audit, a2a_task_record,
            a2a_verify_principal, A2a, PrincipalMode,
        },
        a2a_msg::{
            a2a_make_task, a2a_now, a2a_reply_format, a2a_rpc_err, a2a_rpc_ok,
            a2a_text_from_message, A2A_ERR_TASK_NOT_CANCELABLE, A2A_ERR_TASK_NOT_FOUND,
            A2A_ERR_UNSUPPORTED_OP, A2A_REASON_INVALID_ARGUMENT, A2A_REASON_TASK_NOT_CANCELABLE,
            A2A_REASON_TASK_NOT_FOUND, A2A_REASON_UNSUPPORTED_OP, A2A_TERMINAL, TS_CANCELED,
        },
    },
    py,
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::sync::Arc;

const INVALID_REQUEST: i64 = -32600;
const UNKNOWN_METHOD: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// The JSON-RPC response object; failures are `error` members in it. `msg` must be an object.
pub fn jsonrpc_dispatch<'a>(app: &'a Arc<App>, msg: &'a Value) -> BoxFuture<'a, Value> {
    Box::pin(async move {
        let mid = &msg["id"];
        let method = py::str_or_empty(&msg["method"]);
        let params = &msg["params"];
        let reply = match method.as_str() {
            "message/send" | "message:send" | "SendMessage" => send(app, params).await,
            "tasks/get" | "GetTask" => get(app, params).await,
            "tasks/cancel" | "CancelTask" => cancel(app, params).await,
            "tasks/list" | "ListTasks" => Ok(list(app, params).await),
            "tasks/pushNotificationConfig/set"
            | "tasks.pushNotificationConfig.set"
            | "SetTaskPushNotificationConfig"
            | "CreateTaskPushNotificationConfig" => push_set(app, params).await,
            "tasks/pushNotificationConfig/get"
            | "tasks.pushNotificationConfig.get"
            | "GetTaskPushNotificationConfig" => push_get(app, params).await,
            "tasks/pushNotificationConfig/list"
            | "tasks.pushNotificationConfig.list"
            | "ListTaskPushNotificationConfig" => push_list(app, params).await,
            "tasks/pushNotificationConfig/delete"
            | "tasks.pushNotificationConfig.delete"
            | "DeleteTaskPushNotificationConfig" => push_delete(app, params).await,
            "message/stream" | "tasks/resubscribe" | "SubscribeToTask" => Err(Failure {
                code: A2A_ERR_UNSUPPORTED_OP,
                message: format!("{method} not supported (no resubscribe token bus)"),
                reason: Some(A2A_REASON_UNSUPPORTED_OP),
                metadata: Vec::new(),
            }),
            _ => Err(Failure::bare(
                UNKNOWN_METHOD,
                format!("unknown method: {method}"),
            )),
        };
        match reply {
            Ok(result) => a2a_rpc_ok(mid, result),
            Err(why) => {
                let metadata: Vec<_> = why.metadata.iter().map(|(k, v)| (*k, v.as_str())).collect();
                a2a_rpc_err(mid, why.code, &why.message, why.reason, &metadata)
            }
        }
    })
}

struct Failure {
    code: i64,
    message: String,
    reason: Option<&'static str>,
    metadata: Vec<(&'static str, String)>,
}

impl Failure {
    fn bare(code: i64, message: impl Into<String>) -> Failure {
        Failure {
            code,
            message: message.into(),
            reason: None,
            metadata: Vec::new(),
        }
    }

    fn argument(message: &str) -> Failure {
        Failure {
            reason: Some(A2A_REASON_INVALID_ARGUMENT),
            ..Failure::bare(INVALID_PARAMS, message)
        }
    }

    fn no_task(id: &str) -> Failure {
        Failure {
            reason: Some(A2A_REASON_TASK_NOT_FOUND),
            metadata: vec![("taskId", id.to_owned())],
            ..Failure::bare(A2A_ERR_TASK_NOT_FOUND, "task not found")
        }
    }
}

type Reply = Result<Value, Failure>;

/// The first of these parameters that is set, as trimmed text.
pub(super) fn param(params: &Value, keys: &[&str]) -> String {
    let set = keys.iter().map(|key| &params[*key]).find(|v| py::truthy(v));
    set.map_or_else(String::new, |v| py::str(v).trim().to_owned())
}

/// `int(params.get(key) or default)`, and `default` for what is no number.
fn number(params: &Value, key: &str, default: i64) -> i64 {
    Some(&params[key])
        .filter(|v| py::truthy(v))
        .and_then(py::int)
        .unwrap_or(default)
}

async fn send(app: &Arc<App>, params: &Value) -> Reply {
    let state = app.part::<A2a>();
    let in_msg = &params["message"];
    if py::truthy(in_msg) && !in_msg.is_object() {
        return Err(Failure::argument("params.message must be an object"));
    }
    if a2a_text_from_message(in_msg, state.payload_semantic_frame).is_empty() {
        return Err(Failure::argument("params.message has no text Parts"));
    }
    let (verdict, reason, claims) = a2a_verify_principal(app, in_msg);
    let (outcome, why) = match verdict {
        Some(true) => {
            let named = |key: &str, none: &str| match py::str_or_empty(&claims[key]) {
                name if name.is_empty() => none.to_owned(),
                name => name,
            };
            crate::info!(
                "a2a inbound: principal verified (agent={} on behalf of {})",
                named("agent", "?"),
                named("principal", "-")
            );
            ("", "")
        }
        Some(false) => {
            crate::warning!("a2a inbound: principal verify FAILED ({reason})");
            ("verify_failed", reason.as_str())
        }
        None if reason.is_empty() => ("absent", "absent"),
        None => ("absent", reason.as_str()),
    };
    if verdict != Some(true) {
        match state.principal_mode {
            PrincipalMode::Off => {}
            PrincipalMode::Verify => a2a_principal_audit(outcome, why, &claims),
            PrincipalMode::Enforce => {
                let why = verdict.map_or("absent", |_| why);
                return Err(Failure::bare(
                    INVALID_REQUEST,
                    format!("signed principal required: {why}"),
                ));
            }
        }
    }
    let task = a2a_make_task(in_msg);
    a2a_task_record(app, &task).await;
    let format = a2a_reply_format(params, state.payload_semantic_frame);
    Ok(json!({"task": a2a_dispatch_send(app, task, format).await}))
}

async fn get(app: &Arc<App>, params: &Value) -> Reply {
    let id = param(params, &["id"]);
    if id.is_empty() {
        return Err(Failure::argument("missing task id"));
    }
    let state = app.part::<A2a>();
    let mut tasks = state.tasks.lock().await;
    let task = tasks
        .shift_remove(&id)
        .ok_or_else(|| Failure::no_task(&id))?;
    let mut shown = task.clone();
    tasks.insert(id, task);
    drop(tasks);
    let wanted = usize::try_from(number(params, "historyLength", 0)).unwrap_or(0);
    if let Some(history) = shown["history"].as_array_mut().filter(|_| wanted > 0) {
        history.drain(..history.len().saturating_sub(wanted));
    }
    Ok(shown)
}

async fn cancel(app: &Arc<App>, params: &Value) -> Reply {
    let id = param(params, &["id"]);
    if id.is_empty() {
        return Err(Failure::argument("missing task id"));
    }
    let state = app.part::<A2a>();
    let mut tasks = state.tasks.lock().await;
    let task = tasks.get_mut(&id).ok_or_else(|| Failure::no_task(&id))?;
    let now = py::str_or_empty(&task["status"]["state"]);
    if !A2A_TERMINAL.contains(&now.as_str()) {
        task["status"] = json!({"state": TS_CANCELED, "timestamp": a2a_now()});
        a2a_fire_push_notifications(app, task).await;
    } else if now != TS_CANCELED {
        return Err(Failure {
            reason: Some(A2A_REASON_TASK_NOT_CANCELABLE),
            message: format!("task already {now}"),
            metadata: vec![("taskId", id), ("state", now)],
            code: A2A_ERR_TASK_NOT_CANCELABLE,
        });
    }
    Ok(task.clone())
}

/// The newest tasks first, of one context when it is named.
async fn list(app: &Arc<App>, params: &Value) -> Value {
    let context = param(params, &["contextId"]);
    let page_size = number(params, "pageSize", 50).clamp(1, 200);
    let state = app.part::<A2a>();
    let tasks = state.tasks.lock().await;
    let found: Vec<&Value> = tasks
        .values()
        .filter(|task| context.is_empty() || task["contextId"] == context.as_str())
        .collect();
    let page: Vec<&Value> = found
        .iter()
        .rev()
        .take(page_size as usize)
        .copied()
        .collect();
    json!({"tasks": page, "nextPageToken": "", "pageSize": page_size, "totalSize": found.len()})
}

/// The task and the push setting a request names.
fn push_names(params: &Value) -> Result<(String, String), Failure> {
    let id = param(params, &["taskId", "id"]);
    let config = param(params, &["pushNotificationConfigId", "configId"]);
    if id.is_empty() || config.is_empty() {
        let why = "taskId + pushNotificationConfigId required";
        return Err(Failure::bare(INVALID_PARAMS, why));
    }
    Ok((id, config))
}

async fn push_set(app: &Arc<App>, params: &Value) -> Reply {
    let id = param(params, &["taskId", "id"]);
    if id.is_empty() {
        return Err(Failure::bare(INVALID_PARAMS, "missing taskId"));
    }
    let given = Some(&params["pushNotificationConfig"])
        .filter(|v| py::truthy(v))
        .unwrap_or(&params["config"]);
    if !py::truthy(&given["url"]) {
        let why = "pushNotificationConfig.url required";
        return Err(Failure::bare(INVALID_PARAMS, why));
    }
    let state = app.part::<A2a>();
    if !state.tasks.lock().await.contains_key(&id) {
        return Err(Failure::bare(A2A_ERR_TASK_NOT_FOUND, "task not found"));
    }
    let config_id = match py::str_or_empty(&given["id"]) {
        name if name.is_empty() => py::uuid_hex(),
        name => name,
    };
    let entry = json!({
        "id": config_id,
        "url": py::str(&given["url"]),
        "token": given["token"],
        "authentication": given["authentication"],
    });
    let mut configs = state.push_configs.lock().await;
    let of_task = configs.entry(id.clone()).or_default();
    of_task.insert(config_id, entry.clone());
    Ok(json!({"taskId": id, "pushNotificationConfig": entry}))
}

async fn push_get(app: &Arc<App>, params: &Value) -> Reply {
    let (id, config) = push_names(params)?;
    let state = app.part::<A2a>();
    let configs = state.push_configs.lock().await;
    let entry = configs
        .get(&id)
        .and_then(|of_task| of_task.get(&config))
        .ok_or_else(|| Failure::bare(A2A_ERR_TASK_NOT_FOUND, "push config not found"))?;
    Ok(json!({"taskId": id, "pushNotificationConfig": entry}))
}

async fn push_list(app: &Arc<App>, params: &Value) -> Reply {
    let id = param(params, &["taskId", "id"]);
    if id.is_empty() {
        return Err(Failure::bare(INVALID_PARAMS, "taskId required"));
    }
    let state = app.part::<A2a>();
    let configs = state.push_configs.lock().await;
    let entries: Vec<&Value> = configs
        .get(&id)
        .into_iter()
        .flat_map(|of_task| of_task.values())
        .collect();
    Ok(json!({"taskId": id, "pushNotificationConfigs": entries}))
}

async fn push_delete(app: &Arc<App>, params: &Value) -> Reply {
    let (id, config) = push_names(params)?;
    let state = app.part::<A2a>();
    let mut configs = state.push_configs.lock().await;
    let mut deleted = false;
    if let Some(of_task) = configs.get_mut(&id) {
        deleted = of_task.shift_remove(&config).is_some();
        if of_task.is_empty() {
            configs.remove(&id);
        }
    }
    Ok(json!({"taskId": id, "deleted": deleted}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::a2a_msg::A2A_ERRINFO_TYPE;

    async fn rpc(app: &Arc<App>, method: &str, params: Value) -> Value {
        let msg = json!({"id": 1, "method": method, "params": params});
        jsonrpc_dispatch(app, &msg).await
    }

    fn detail(reason: &str) -> Value {
        json!({"@type": A2A_ERRINFO_TYPE, "reason": reason, "domain": "a2a-protocol.org"})
    }

    async fn with_tasks() -> Arc<App> {
        let app = App::for_test("", &[]);
        for (id, state) in [("a", "TASK_STATE_WORKING"), ("b", "TASK_STATE_COMPLETED")] {
            let task = json!({"id": id, "contextId": "c", "status": {"state": state}, "history": [1, 2, 3]});
            a2a_task_record(&app, &task).await;
        }
        app
    }

    #[tokio::test]
    async fn bad_calls_get_the_errors_peers_expect() {
        let app = App::for_test("", &[]);
        let task_id = Some(detail("INVALID_ARGUMENT"));
        for (method, params, code, message, data) in [
            (
                "message/send",
                json!({}),
                -32602,
                "params.message has no text Parts",
                task_id.clone(),
            ),
            (
                "SendMessage",
                json!({"message": 3}),
                -32602,
                "params.message must be an object",
                task_id.clone(),
            ),
            (
                "tasks/get",
                json!(7),
                -32602,
                "missing task id",
                task_id.clone(),
            ),
            ("CancelTask", json!({}), -32602, "missing task id", task_id),
            (
                "tasks/pushNotificationConfig/set",
                json!({}),
                -32602,
                "missing taskId",
                None,
            ),
            (
                "tasks.pushNotificationConfig.get",
                json!({"id": "a"}),
                -32602,
                "taskId + pushNotificationConfigId required",
                None,
            ),
            (
                "ListTaskPushNotificationConfig",
                json!({}),
                -32602,
                "taskId required",
                None,
            ),
            (
                "SubscribeToTask",
                json!({}),
                -32004,
                "SubscribeToTask not supported (no resubscribe token bus)",
                Some(detail("UNSUPPORTED_OPERATION")),
            ),
            (
                "no/such",
                json!({}),
                -32601,
                "unknown method: no/such",
                None,
            ),
        ] {
            let mut error = json!({"code": code, "message": message});
            if let Some(data) = data {
                error["data"] = json!([data]);
            }
            assert_eq!(
                rpc(&app, method, params).await,
                json!({"jsonrpc": "2.0", "id": 1, "error": error})
            );
        }
        let missing = &rpc(&app, "GetTask", json!({"id": "nope"})).await["error"];
        assert_eq!(missing["code"], -32001);
        assert_eq!(missing["data"][0]["metadata"], json!({"taskId": "nope"}));
    }

    #[tokio::test]
    async fn tasks_are_read_listed_and_cancelled() {
        let app = with_tasks().await;
        let page = rpc(
            &app,
            "ListTasks",
            json!({"contextId": "c", "pageSize": "1"}),
        )
        .await;
        assert_eq!(page["result"]["tasks"][0]["id"], "b");
        assert_eq!(
            (&page["result"]["totalSize"], &page["result"]["pageSize"]),
            (&json!(2), &json!(1))
        );
        let none = rpc(
            &app,
            "tasks/list",
            json!({"contextId": "x", "pageSize": 900}),
        )
        .await;
        assert_eq!(
            none["result"].to_string(),
            r#"{"tasks":[],"nextPageToken":"","pageSize":200,"totalSize":0}"#
        );

        let short = rpc(&app, "tasks/get", json!({"id": "a", "historyLength": "2"})).await;
        assert_eq!(short["result"]["history"], json!([2, 3]));
        let whole = rpc(&app, "tasks/get", json!({"id": "a", "historyLength": []})).await;
        assert_eq!(whole["result"]["history"], json!([1, 2, 3]));
        // Reading a task makes it the newest.
        let page = rpc(&app, "tasks/list", json!({})).await;
        assert_eq!(page["result"]["tasks"][0]["id"], "a");

        for _ in 0..2 {
            let cancelled = rpc(&app, "tasks/cancel", json!({"id": "a"})).await;
            assert_eq!(cancelled["result"]["status"]["state"], TS_CANCELED);
        }
        assert_eq!(
            rpc(&app, "tasks/cancel", json!({"id": "b"})).await["error"].to_string(),
            r#"{"code":-32002,"message":"task already TASK_STATE_COMPLETED","data":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"TASK_NOT_CANCELABLE","domain":"a2a-protocol.org","metadata":{"taskId":"b","state":"TASK_STATE_COMPLETED"}}]}"#
        );
    }

    #[tokio::test]
    async fn push_settings_are_kept_per_task() {
        let app = with_tasks().await;
        let set = "tasks/pushNotificationConfig/set";
        for (params, message) in [
            (
                json!({"taskId": "a", "config": {"id": "x"}}),
                "pushNotificationConfig.url required",
            ),
            (
                json!({"taskId": "q", "config": {"url": "x"}}),
                "task not found",
            ),
        ] {
            assert_eq!(rpc(&app, set, params).await["error"]["message"], message);
        }
        let entry = json!({"id": "x", "url": "http://h", "token": "s", "authentication": null});
        let config = json!({"id": "x", "url": "http://h", "token": "s"});
        let saved = rpc(
            &app,
            set,
            json!({"id": "a", "pushNotificationConfig": config}),
        )
        .await;
        assert_eq!(
            saved["result"],
            json!({"taskId": "a", "pushNotificationConfig": entry})
        );
        let named = json!({"taskId": "a", "configId": "x"});
        let read = rpc(&app, "tasks/pushNotificationConfig/get", named.clone()).await;
        assert_eq!(read["result"], saved["result"]);
        let all = rpc(
            &app,
            "tasks/pushNotificationConfig/list",
            json!({"id": "a"}),
        )
        .await;
        assert_eq!(all["result"]["pushNotificationConfigs"], json!([entry]));
        for deleted in [true, false] {
            let gone = rpc(&app, "tasks/pushNotificationConfig/delete", named.clone()).await;
            assert_eq!(gone["result"], json!({"taskId": "a", "deleted": deleted}));
        }
        let gone = rpc(&app, "tasks/pushNotificationConfig/get", named).await;
        assert_eq!(
            gone["error"],
            json!({"code": -32001, "message": "push config not found"})
        );
    }
}
