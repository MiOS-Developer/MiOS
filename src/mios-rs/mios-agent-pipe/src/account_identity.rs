// AI-hint: Who the person at this desktop is, and at which version, as the login database the machines share has it; no local copy counts.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/account_identity.py, src/mios-rs/mios-agent-pipe/src/dock_pins.rs, usr/share/mios/mios.toml [shared_login].additions
use crate::{
    app::App,
    auth,
    dock_pins::{self, identity, row_of, Outcome, MAX_REVISION},
};
use axum::{extract::State, http::request::Parts, response::Response, routing::get};
use serde_json::{json, Value};
use std::sync::Arc;

pub const PATH: &str = "/portal/account";
const READ: &str = concat!(
    "SELECT uid, name, COALESCE(display, name) AS display, enabled, ",
    "COALESCE(identity_revision, 1) AS revision FROM account WHERE ",
    identity!()
);

fn snapshot(row: &Value) -> Result<Value, String> {
    let is_text = |value: &Value| value.as_str().is_some_and(|text| !text.is_empty());
    let number = |value: &Value, least: i64| value.as_i64().filter(|n| *n >= least);
    let uid = number(&row["uid"], auth::OWNER_UID.into()).ok_or("invalid identity uid")?;
    if !is_text(&row["name"]) {
        return Err("invalid identity name".into());
    }
    if !is_text(&row["display"]) {
        return Err("invalid identity display".into());
    }
    if row["enabled"] != true {
        return Err("identity is not enabled".into());
    }
    let revision = number(&row["revision"], 1).filter(|n| *n <= MAX_REVISION);
    let revision = revision.ok_or("invalid identity revision")?;
    Ok(
        json!({"revision": revision, "uid": uid, "name": row["name"], "display": row["display"], "enabled": true}),
    )
}

async fn read(app: &Arc<App>, who: &(u32, String)) -> Outcome {
    let (status, row) = row_of(app, READ, who).await?;
    Ok((status, row.map(|row| snapshot(&row)).transpose()?))
}

async fn account_identity(
    State(app): State<Arc<App>>,
    request: Parts,
) -> Result<Response, Response> {
    let who = dock_pins::person(&app, &request).await?;
    Ok(dock_pins::answer(read(&app, &who).await))
}

pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new().route(PATH, get(account_identity))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared_login::fake::{self, Does};

    #[test]
    fn what_the_authority_says_is_checked() {
        let good = json!({"uid": 1000, "name": "owner", "display": "Owner", "enabled": true, "revision": 2});
        let wanted = r#"{"revision":2,"uid":1000,"name":"owner","display":"Owner","enabled":true}"#;
        assert_eq!(snapshot(&good).unwrap().to_string(), wanted);
        for (key, value, why) in [
            ("uid", json!(999), "invalid identity uid"),
            ("uid", json!(1000.0), "invalid identity uid"),
            ("uid", json!(true), "invalid identity uid"),
            ("name", json!(""), "invalid identity name"),
            ("display", Value::Null, "invalid identity display"),
            ("enabled", json!(false), "identity is not enabled"),
            ("enabled", json!(1), "identity is not enabled"),
            ("revision", json!(0), "invalid identity revision"),
            ("revision", json!(1i64 << 53), "invalid identity revision"),
        ] {
            let mut row = good.clone();
            row[key] = value;
            assert_eq!(snapshot(&row), Err(why.into()));
        }
    }

    #[tokio::test]
    async fn an_unknown_person_and_an_outage_are_told_apart() {
        for (does, status) in [(Does::SayYes, 403), (Does::HaveEnded, 503)] {
            let server = fake::server(&[does], |_| Vec::new()).await;
            let app = fake::app(&[&server]);
            let got = read(&app, &(1000, "owner".into())).await;
            assert_eq!(got, Ok((status, None)), "{does:?}");
        }
    }
}
