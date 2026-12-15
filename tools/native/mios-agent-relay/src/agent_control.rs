// AI-hint: Bounded, audited remote lane control over this node's existing relay; no shell or transcript access.
// AI-related: /usr/libexec/mios/mios-mcp-server, /usr/share/mios/mios.toml [mcp.agents.remote]
// AI-functions: catalog, call, publish
use super::*;

const TOOLS: &[(&str, &str, &[&str])] = &[
    ("lanes_list", "List explicitly shared lanes on this node.", &[]),
    ("lane_status", "Read a lane's published status and presence.", &["lane"]),
    ("lane_output", "Read the tail of output deliberately published for remote readers; never raw terminal or private transcript contents.", &["lane", "tail"]),
    ("lane_send", "Queue text in the lane's existing relay inbox. A received receipt does not mean completion.", &["lane", "text", "request_id"]),
    ("lane_start", "Queue a start request to the configured supervisor. Completion remains unconfirmed; relay acknowledgement and published status are not provider receipts.", &["lane", "request_id"]),
    ("lane_stop", "Queue a cooperative stop request to the configured supervisor; never kills a pane.", &["lane", "request_id"]),
    ("lane_resume", "Queue a resume request to the configured supervisor.", &["lane", "request_id"]),
    ("questions_pending", "List questions deliberately published by shared lanes.", &[]),
    ("question_answer", "Queue an answer to the original lane inbox and notify the configured head.", &["lane", "question_id", "text", "request_id"]),
];

fn limit(cfg: &Value, key: &str) -> Result<u64, String> {
    cfg[key]
        .as_u64()
        .filter(|v| *v > 0)
        .ok_or_else(|| format!("invalid remote limit: {key}"))
}
fn allowed(cfg: &Value, key: &str, value: &str) -> bool {
    cfg[key]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(value)))
}
pub fn catalog(cfg: &Value) -> Value {
    let tools: Vec<Value> = TOOLS.iter().filter(|(name, _, _)| allowed(cfg, "tools", name)).map(|(name, desc, fields)| {
        let mut properties = serde_json::Map::new();
        for field in *fields {
            properties.insert((*field).into(), if *field == "tail" {
                json!({"type":"integer","minimum":1,"maximum":cfg["max_tail_lines"]})
            } else { json!({"type":"string"}) });
        }
        json!({"name":name,"description":desc,"inputSchema":{"type":"object","properties":properties,"required":fields,"additionalProperties":false}})
    }).collect();
    json!({"tools":tools})
}

fn queue(
    state: &mut Value,
    cfg: &Value,
    from: &str,
    to: &str,
    id: &str,
    body: &Value,
    now: u64,
) -> Result<Value, String> {
    identifier(to)?;
    let text = serde_json::to_string(body).map_err(|_| "invalid envelope")?;
    if text.len() as u64 > limit(cfg, "max_message_bytes")? {
        return Err("control message too large".into());
    }
    let online = state["agents"][to]["expires"].as_u64().unwrap_or(0) > now;
    if !state["agents"][to].is_object()
        || state["agents"][to]["closed"] == true
        || (!online && cfg["queue_offline"] != true)
    {
        return Err("recipient is not registered or is offline".into());
    }
    let messages = state["messages"].as_array_mut().ok_or("invalid messages")?;
    if let Some(prior) = messages.iter().find(|m| m["message_id"] == id) {
        if prior["from"] != from || prior["to"] != to || prior["message"] != text {
            return Err("request_id reused with different content".into());
        }
        return Ok(json!({"message_id":id,"to":to,"status":prior["status"],"duplicate":true}));
    }
    if messages.iter().filter(|m| m["status"] == "queued").count() as u64
        >= limit(cfg, "max_pending")?
    {
        return Err("agent message queue is full".into());
    }
    let mut record =
        json!({"message_id":id,"from":from,"to":to,"message":text,"created":now,"status":"queued"});
    // This field belongs to the relay record, never to peer-supplied message text.
    // Supervisors also recheck the current user/lane policy before consuming it.
    if from.starts_with("remote:") && body["object"] == "agent.control" {
        record["authorization"] = json!("remote-policy");
    }
    messages.push(record);
    Ok(json!({"message_id":id,"to":to,"status":"queued","recipient_online":online}))
}

fn audit(dir: &Path, cfg: &Value, event: &Value) -> Result<(), String> {
    let path = contained(dir, "control-audit.jsonl")?;
    let max = limit(cfg, "audit_max_bytes")?;
    if path.exists() && fs::metadata(&path).map_err(|_| "audit unavailable")?.len() >= max {
        let previous = contained(dir, "control-audit.previous.jsonl")?;
        fs::rename(&path, previous).map_err(|_| "audit rotation failed")?;
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|_| "audit unavailable")?;
    writeln!(file, "{event}")
        .and_then(|_| file.sync_all())
        .map_err(|_| "audit write failed".into())
}

fn lane<'a>(cfg: &'a Value, name: &str) -> Result<&'a Value, String> {
    cfg["lanes"]
        .as_array()
        .and_then(|a| a.iter().find(|l| l["name"].as_str() == Some(name)))
        .ok_or_else(|| "lane is not shared".into())
}
fn view(state: &Value, l: &Value, now: u64) -> Value {
    let id = l["agent_id"].as_str().unwrap_or("");
    let published = &state["control"]["published"][id];
    json!({"lane":l["name"],"agent_id":id,"online":state["agents"][id]["closed"] != true && state["agents"][id]["expires"].as_u64().unwrap_or(0)>now,
        "state":published["state"],"published_at":published["published_at"]})
}

fn execute(state: &mut Value, request: &Value, now: u64) -> Result<Value, String> {
    let cfg = &request["config"]["remote"];
    let user = string(request, "user")?;
    if cfg["enabled"] != true || !allowed(cfg, "users", user) {
        return Err("remote control denied".into());
    }
    let tool = string(request, "tool")?;
    let (_, _, fields) = TOOLS
        .iter()
        .find(|(name, _, _)| *name == tool)
        .ok_or("tool is not allowed")?;
    if !allowed(cfg, "tools", tool) {
        return Err("tool is not allowed".into());
    }
    let args = request["arguments"]
        .as_object()
        .ok_or("arguments must be an object")?;
    if args.len() != fields.len() || fields.iter().any(|f| !args.contains_key(*f)) {
        return Err("invalid arguments".into());
    }
    for field in *fields {
        if *field != "tail"
            && args[*field].as_str().is_none_or(|v| {
                v.is_empty()
                    || v.len() as u64 > limit(&request["config"], "max_message_bytes").unwrap_or(0)
            })
        {
            return Err("invalid argument value".into());
        }
    }
    let lanes = cfg["lanes"].as_array().ok_or("invalid lane policy")?;
    if tool == "lanes_list" {
        return Ok(json!({"lanes":lanes.iter().map(|l| view(state,l,now)).collect::<Vec<_>>()}));
    }
    if tool == "questions_pending" {
        let rows: Vec<Value> = lanes
            .iter()
            .filter_map(|l| {
                let q = &state["control"]["published"][l["agent_id"].as_str()?]["question"];
                (q.is_object() && q["answered"] != true)
                    .then(|| json!({"lane":l["name"],"question_id":q["id"],"text":q["text"]}))
            })
            .collect();
        return Ok(json!({"questions":rows}));
    }
    let l = lane(cfg, args["lane"].as_str().unwrap())?;
    let id = string(l, "agent_id")?;
    if tool == "lane_status" {
        return Ok(view(state, l, now));
    }
    if tool == "lane_output" {
        let tail = args["tail"]
            .as_u64()
            .filter(|n| *n > 0 && *n <= limit(cfg, "max_tail_lines").unwrap_or(0))
            .ok_or("invalid tail limit")? as usize;
        let output = state["control"]["published"][id]["output"]
            .as_str()
            .unwrap_or("");
        let lines: Vec<_> = output.lines().collect();
        return Ok(
            json!({"lane":l["name"],"source":"published","lines":&lines[lines.len().saturating_sub(tail)..],"published_at":state["control"]["published"][id]["published_at"]}),
        );
    }
    let request_id = args["request_id"].as_str().unwrap();
    identifier(request_id)?;
    let from = format!("remote:{}", digest(user));
    let message_id = format!("control-{}", digest(&format!("{user}\n{request_id}")));
    let head = string(cfg, "head_agent_id")?;
    let destination = if matches!(tool, "lane_start" | "lane_stop" | "lane_resume") {
        string(l, "supervisor")?
    } else {
        id
    };
    let body = json!({"object":"agent.control","operation":tool,"lane":l["name"],"agent_id":id,"request_id":request_id,
        "text":args.get("text"),"question_id":args.get("question_id")});
    if tool == "question_answer" {
        let q = &state["control"]["published"][id]["question"];
        if q["id"] != args["question_id"]
            || (q["answered"] == true && q["request_id"] != request_id)
        {
            return Err("question is not pending".into());
        }
    }
    let receipt = queue(
        state,
        &request["config"],
        &from,
        destination,
        &message_id,
        &body,
        now,
    )?;
    let notification = if head != destination {
        Some(queue(
            state,
            &request["config"],
            &from,
            head,
            &format!("{message_id}-head"),
            &json!({"object":"agent.control.notification","operation":tool,"lane":l["name"],"message_id":message_id}),
            now,
        )?)
    } else {
        None
    };
    if tool == "question_answer" {
        state["control"]["published"][id]["question"]["answered"] = json!(true);
        state["control"]["published"][id]["question"]["request_id"] = json!(request_id);
    }
    Ok(json!({"receipt":receipt,"head_notification":notification,"completion":"unconfirmed"}))
}

/// Called only by the HTTP adapter after validating the shared-login resource token.
/// A local process owning the registry already has the same rights as its stdio relay.
pub fn call(dir: &Path, state: &mut Value, request: &Value, now: u64) -> Result<Value, String> {
    let cfg = &request["config"]["remote"];
    let actor = digest(request["user"].as_str().unwrap_or(""));
    let tool = request["tool"]
        .as_str()
        .filter(|t| TOOLS.iter().any(|(n, _, _)| n == t))
        .unwrap_or("denied");
    audit(
        dir,
        cfg,
        &json!({"at":now,"actor":actor,"tool":tool,"phase":"attempt"}),
    )?;
    let mut candidate = state.clone();
    let outcome = (|| {
        if cfg["enabled"] != true || !allowed(cfg, "users", request["user"].as_str().unwrap_or(""))
        {
            return Err("remote control denied".to_string());
        }
        let window = limit(cfg, "rate_window_s")?;
        let bucket = now / window;
        let rate = &state["control"]["rates"][&actor];
        let count = if rate["bucket"] == bucket {
            rate["count"].as_u64().unwrap_or(0)
        } else {
            0
        };
        if count >= limit(cfg, "calls_per_window")? {
            return Err("rate limit exceeded".into());
        }
        state["control"]["rates"][&actor] = json!({"bucket":bucket,"count":count+1});
        candidate = state.clone();
        let value = execute(&mut candidate, request, now)?;
        if !fit_state_budget(
            &mut candidate,
            limit(&request["config"], "max_state_bytes")?,
        ) {
            return Err("agent state budget exceeded".into());
        }
        Ok(value)
    })();
    audit(
        dir,
        cfg,
        &json!({"at":now,"actor":actor,"tool":tool,"phase":if outcome.is_ok(){"prepared"}else{"denied"}}),
    )?;
    match outcome {
        Ok(value) => {
            *state = candidate;
            Ok(value)
        }
        Err(error) => Ok(json!({"error":error})),
    }
}

pub fn publish(state: &mut Value, request: &Value, now: u64) -> Result<Value, String> {
    let id = authenticate(state, request)?.to_string();
    let cfg = &request["config"]["remote"];
    let mut candidate = state.clone();
    let output = request["output"].as_str().unwrap_or("");
    if output.len() as u64 > limit(cfg, "max_output_bytes")? {
        return Err("published output too large".into());
    }
    let status = request["state"].as_str().unwrap_or("unknown");
    identifier(status)?;
    candidate["control"]["published"][&id] = json!({"output":output,"state":status,"published_at":now,"question":state["control"]["published"][&id]["question"]});
    if let Some(question_id) = request["question_id"].as_str() {
        identifier(question_id)?;
        let text = string(request, "question")?;
        if text.len() as u64 > limit(cfg, "max_output_bytes")? {
            return Err("question too large".into());
        }
        let old = &state["control"]["published"][&id]["question"];
        if old["id"] == question_id && old["text"] != text {
            return Err("question identifier reused".into());
        }
        if old["id"] != question_id {
            if old.is_object() && old["answered"] != true {
                return Err("previous question is still pending".into());
            }
            candidate["control"]["published"][&id]["question"] =
                json!({"id":question_id,"text":text,"answered":false});
            let head = string(cfg, "head_agent_id")?;
            queue(
                &mut candidate,
                &request["config"],
                &id,
                head,
                &format!("question-{}", digest(&format!("{id}\n{question_id}"))),
                &json!({"object":"agent.question","agent_id":id,"question_id":question_id,"text":text}),
                now,
            )?;
        }
    }
    if !fit_state_budget(
        &mut candidate,
        limit(&request["config"], "max_state_bytes")?,
    ) {
        return Err("agent state budget exceeded".into());
    }
    *state = candidate;
    Ok(json!({"published":true,"agent_id":id}))
}

#[cfg(test)]
mod tests {
    use super::*;
    const TOKEN: &str = "test-fixture-lease-not-a-credential";
    fn fixture() -> (tempfile::TempDir, Value, Value) {
        let dir = tempfile::tempdir().unwrap();
        let state = json!({"agents":{
            "lane-a":{"expires":1000,"token_hash":digest(TOKEN)},
            "lane-b":{"expires":1000},"head":{"expires":1000},"supervisor":{"expires":1000}},"messages":[]});
        let cfg = json!({"max_message_bytes":4096,"max_pending":32,"max_state_bytes":65536,"queue_offline":true,
            "remote":{"enabled":true,"users":["operator"],"head_agent_id":"head",
                "lanes":[{"name":"a","agent_id":"lane-a","supervisor":"supervisor"}],
                "tools":TOOLS.iter().map(|(n,_,_)| *n).collect::<Vec<_>>(),
                "rate_window_s":60,"calls_per_window":60,"max_tail_lines":4,"max_output_bytes":1024,"audit_max_bytes":4096}});
        (dir, state, cfg)
    }
    fn request(cfg: &Value, tool: &str, arguments: Value) -> Value {
        json!({"config":cfg,"user":"operator","tool":tool,"arguments":arguments})
    }
    #[test]
    fn authorization_allowlist_and_private_fields() {
        let (dir, mut state, cfg) = fixture();
        let mut req = request(&cfg, "lanes_list", json!({}));
        req["user"] = json!("stranger");
        assert!(call(dir.path(), &mut state, &req, 100).unwrap()["error"].is_string());
        req["user"] = json!("operator");
        let result = call(dir.path(), &mut state, &req, 100).unwrap();
        assert_eq!(result["lanes"].as_array().unwrap().len(), 1);
        assert!(!result.to_string().contains("token_hash"));
        req["tool"] = json!("execute-command");
        assert!(call(dir.path(), &mut state, &req, 100).unwrap()["error"].is_string());
        req["tool"] = json!("lane_status");
        req["arguments"] = json!({"lane":"b"});
        assert!(call(dir.path(), &mut state, &req, 100).unwrap()["error"].is_string());
        assert_eq!(state["messages"].as_array().unwrap().len(), 0);
    }
    #[test]
    fn send_targets_one_inbox_and_notifies_head_atomically() {
        let (dir, mut state, cfg) = fixture();
        let req = request(
            &cfg,
            "lane_send",
            json!({"lane":"a","text":"fixture-body-never-audit","request_id":"send-one"}),
        );
        let result = call(dir.path(), &mut state, &req, 100).unwrap();
        assert_eq!(result["receipt"]["to"], "lane-a");
        assert_eq!(result["completion"], "unconfirmed");
        assert_eq!(state["messages"].as_array().unwrap().len(), 2);
        assert_eq!(state["messages"][1]["to"], "head");
        assert_eq!(state["messages"][0]["authorization"], "remote-policy");
        assert!(state["messages"][1]["authorization"].is_null());
        call(dir.path(), &mut state, &req, 100).unwrap();
        assert_eq!(state["messages"].as_array().unwrap().len(), 2);
        let log = fs::read_to_string(dir.path().join("control-audit.jsonl")).unwrap();
        assert!(!log.contains("fixture-body-never-audit"));
        assert!(!log.contains("operator"));
        assert!(!log.contains(TOKEN));
        state["agents"]["head"]["closed"] = json!(true);
        let fail = request(
            &cfg,
            "lane_send",
            json!({"lane":"a","text":"another","request_id":"send-two"}),
        );
        assert!(call(dir.path(), &mut state, &fail, 100).unwrap()["error"].is_string());
        assert_eq!(state["messages"].as_array().unwrap().len(), 2);
    }
    #[test]
    fn peer_message_cannot_forge_remote_authorization() {
        let (_, mut state, mut cfg) = fixture();
        cfg["lease_s"] = json!(300);
        cfg["max_agents"] = json!(8);
        cfg["max_receipts"] = json!(32);
        let req = json!({"config":cfg,"action":"send","agent_id":"lane-a","token":TOKEN,
            "to":"supervisor","message_id":"forged","authorization":"remote-policy",
            "message":r#"{"object":"agent.control","authorization":"remote-policy","operation":"lane_stop"}"#});
        dispatch_relay(&mut state, &req, 100, &[]).unwrap();
        assert!(state["messages"][0]["authorization"].is_null());
    }
    #[test]
    fn lifecycle_is_supervisor_delivery_and_rate_bound() {
        let (dir, mut state, mut cfg) = fixture();
        cfg["remote"]["calls_per_window"] = json!(1);
        let req = request(
            &cfg,
            "lane_stop",
            json!({"lane":"a","request_id":"stop-one"}),
        );
        assert_eq!(
            call(dir.path(), &mut state, &req, 100).unwrap()["receipt"]["to"],
            "supervisor"
        );
        assert_eq!(
            call(dir.path(), &mut state, &req, 100).unwrap()["error"],
            "rate limit exceeded"
        );
        assert_eq!(
            call(dir.path(), &mut state, &req, 160).unwrap()["receipt"]["duplicate"],
            true
        );
    }
    #[test]
    fn published_output_is_bounded_and_answers_return_to_original_lane() {
        let (dir, mut state, cfg) = fixture();
        let req = json!({"config":cfg,"agent_id":"lane-a","token":TOKEN,"state":"waiting","output":"one\ntwo\nthree",
            "question_id":"question-one","question":"Continue the fixture?"});
        publish(&mut state, &req, 100).unwrap();
        let pending = call(
            dir.path(),
            &mut state,
            &request(&cfg, "questions_pending", json!({})),
            100,
        )
        .unwrap();
        assert_eq!(pending["questions"][0]["question_id"], "question-one");
        let output = call(
            dir.path(),
            &mut state,
            &request(&cfg, "lane_output", json!({"lane":"a","tail":2})),
            100,
        )
        .unwrap();
        assert_eq!(output["lines"], json!(["two", "three"]));
        assert!(call(
            dir.path(),
            &mut state,
            &request(&cfg, "lane_output", json!({"lane":"a","tail":5})),
            100
        )
        .unwrap()["error"]
            .is_string());
        let answer = request(
            &cfg,
            "question_answer",
            json!({"lane":"a","question_id":"question-one","text":"approved fixture","request_id":"answer-one"}),
        );
        assert_eq!(
            call(dir.path(), &mut state, &answer, 100).unwrap()["receipt"]["to"],
            "lane-a"
        );
        assert_eq!(
            call(
                dir.path(),
                &mut state,
                &request(&cfg, "questions_pending", json!({})),
                100
            )
            .unwrap()["questions"],
            json!([])
        );
    }
}
