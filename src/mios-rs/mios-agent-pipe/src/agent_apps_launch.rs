// AI-hint: The list of optional graphical agent apps from the settings; none is reported as installed or startable, and nothing is built or opened.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/agent_apps_launch.py, usr/share/mios/mios.toml [agent_cli.desktop_apps], usr/share/doc/mios/guides/agent-apps.md
use crate::{
    app::App,
    dock_pins::{self, identity, row_of, Outcome},
    py,
    routing::portal_home::{self, blocking, str_of},
};
use axum::{extract::State, http::request::Parts, response::Response, routing::get};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock},
};

pub const PATH: &str = "/portal/agent-apps";
const READ: &str = concat!("SELECT uid, name FROM account WHERE ", identity!());

/// The apps in their order, without the path of any program. No image is attested here, so each app counts as absent
/// and none may start; settings that contradict themselves are an error, not a shorter list.
fn catalog(merged: &Value) -> Result<Value, String> {
    static ID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[a-z][a-z0-9-]{0,62}$")
            .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
    });
    let table = &merged["agent_cli"]["desktop_apps"];
    if !table.is_object() {
        return Ok(
            json!({"schema_version": 1, "optional": true, "declared": false, "present": false,
                         "installation_verified": false, "apps": []}),
        );
    }
    let apps = table["apps"].as_object();
    let apps = apps.ok_or("agent_cli.desktop_apps.apps must be a table")?;
    let order = table["default_apps"].as_array().cloned();
    let order = order.unwrap_or_else(|| {
        let mut names: Vec<_> = apps.keys().cloned().collect();
        names.sort_unstable();
        names.into_iter().map(Value::from).collect()
    });
    let (mut seen, mut listed) = (HashSet::new(), Vec::new());
    for name in &order {
        let name = name
            .as_str()
            .filter(|name| ID.is_match(name) && seen.insert(*name));
        let name = name.ok_or("invalid optional GUI app id")?;
        let spec = apps.get(name).filter(|spec| spec.is_object());
        let spec = spec.ok_or("optional GUI app is not declared")?;
        let quarantined = str_of(&spec["status"]).starts_with("quarantined-");
        let label = str_of(&spec["label"]);
        if label.is_empty() || !quarantined && !str_of(&spec["entrypoint"]).starts_with('/') {
            return Err("optional GUI app needs a label and admitted entrypoint".into());
        }
        let icon = match py::str_or_empty(&spec["dock_icon"]) {
            none if none.is_empty() => "application-x-executable-symbolic".to_owned(),
            icon => icon,
        };
        let reason = if quarantined {
            "publisher/package admission pending"
        } else {
            "no verified local image membership"
        };
        listed.push(json!({
            "id": name, "desktop_id": format!("mios-agent-apps.{name}.desktop"), "app": name, "name": label,
            "icon": icon, "payload_present": false, "launch_admitted": false, "quarantined": quarantined,
            "reason": reason,
        }));
    }
    if seen.len() < apps.len() {
        return Err("optional GUI catalog order omitted declared apps".into());
    }
    Ok(
        json!({"schema_version": 1, "optional": true, "declared": true, "present": false,
                 "installation_verified": false, "auto_start": table["auto_start"] == true, "apps": listed}),
    )
}

async fn read(app: &Arc<App>, who: &(u32, String)) -> Outcome {
    let (status, person) = row_of(app, READ, who).await?;
    if person.is_none() {
        return Ok((status, None));
    }
    let app = app.clone();
    let found = blocking(move || catalog(&portal_home::merged(&app))).await?;
    Ok((200, Some(found)))
}

async fn agent_apps_catalog(
    State(app): State<Arc<App>>,
    request: Parts,
) -> Result<Response, Response> {
    let who = dock_pins::person(&app, &request).await?;
    Ok(dock_pins::answer(read(&app, &who).await))
}

pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new().route(PATH, get(agent_apps_catalog))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared_login::{
        fake::{self, Does},
        SharedLogin,
    };

    #[test]
    fn lists_what_is_declared_and_refuses_what_contradicts_itself() {
        let of = |table: Value| catalog(&json!({"agent_cli": {"desktop_apps": table}}));
        for none in [json!({}), json!({"agent_cli": {"desktop_apps": []}})] {
            assert_eq!(
                catalog(&none).unwrap().to_string(),
                r#"{"schema_version":1,"optional":true,"declared":false,"present":false,"installation_verified":false,"apps":[]}"#
            );
        }
        let apps = json!({
            "editor": {"label": "Editor", "entrypoint": "/usr/bin/editor", "dock_icon": "text-editor"},
            "chat": {"label": "Chat", "entrypoint": "chat", "status": "quarantined-publisher"},
        });
        let got = of(json!({"apps": apps, "auto_start": 1})).unwrap();
        assert_eq!(
            got.to_string(),
            concat!(
                r#"{"schema_version":1,"optional":true,"declared":true,"present":false,"installation_verified":false,"#,
                r#""auto_start":false,"apps":[{"id":"chat","desktop_id":"mios-agent-apps.chat.desktop","app":"chat","#,
                r#""name":"Chat","icon":"application-x-executable-symbolic","payload_present":false,"#,
                r#""launch_admitted":false,"quarantined":true,"reason":"publisher/package admission pending"},"#,
                r#"{"id":"editor","desktop_id":"mios-agent-apps.editor.desktop","app":"editor","name":"Editor","#,
                r#""icon":"text-editor","payload_present":false,"launch_admitted":false,"quarantined":false,"#,
                r#""reason":"no verified local image membership"}]}"#
            )
        );
        let one = json!({"label": "A", "entrypoint": "/a"});
        const ID: &str = "invalid optional GUI app id";
        const SPEC: &str = "optional GUI app needs a label and admitted entrypoint";
        for (table, why) in [
            (json!({}), "agent_cli.desktop_apps.apps must be a table"),
            (json!({"default_apps": ["a", "a"], "apps": {"a": one}}), ID),
            (json!({"default_apps": [1], "apps": {}}), ID),
            (json!({"apps": {"1a": one}}), ID),
            (
                json!({"default_apps": ["b"], "apps": {"a": one}}),
                "optional GUI app is not declared",
            ),
            (
                json!({"apps": {"a": {"label": "A", "entrypoint": "a"}}}),
                SPEC,
            ),
            (
                json!({"apps": {"a": {"label": "", "entrypoint": "/a"}}}),
                SPEC,
            ),
            (
                json!({"default_apps": ["a"], "apps": {"a": one, "b": one}}),
                "optional GUI catalog order omitted declared apps",
            ),
        ] {
            assert_eq!(of(table), Err(why.into()));
        }
    }

    #[tokio::test]
    async fn only_a_person_the_database_knows_gets_the_list() {
        for known in [true, false] {
            let server = fake::server(&[Does::SayYes], move |_| {
                let person = json!({"uid": 1000, "name": "owner"});
                known.then_some(person).into_iter().collect()
            })
            .await;
            let toml =
                "[agent_cli.desktop_apps.apps]\na = {label = 'A', entrypoint = '/opt/secret'}";
            let app = App::for_test(toml, &[]);
            assert!(app.preset(SharedLogin {
                servers: vec![server.url.clone()].into(),
            }));
            let (status, body) = read(&app, &(1000, "owner".into())).await.unwrap();
            assert_eq!(status, if known { 200 } else { 403 });
            let body = body.map(|body| body.to_string());
            assert_eq!(body.is_some(), known);
            assert!(body.is_none_or(|text| !text.contains("/opt/secret")));
        }
    }
}
