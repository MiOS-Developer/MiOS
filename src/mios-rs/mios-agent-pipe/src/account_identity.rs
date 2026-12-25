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
pub(crate) mod tests {
    use super::*;
    use crate::{
        memory::pg::{self, testing::Database},
        shared_login::fake::{self, Does},
    };
    use tower::ServiceExt;

    /// An account every machine has, so that a request can come from it.
    pub(crate) const PEER: (u32, &str) = (65534, "nobody");

    pub(crate) fn shipped() -> String {
        let root = env!("CARGO_MANIFEST_DIR");
        std::fs::read_to_string(format!("{root}/../../../usr/share/mios/mios.toml")).unwrap()
    }

    /// What `PEER` gets from a page of the desktop; its headers name somebody else.
    pub(crate) async fn page(
        app: &Arc<App>,
        routes: axum::Router<Arc<App>>,
        path: &str,
    ) -> (u16, String) {
        let scope = auth::Scope {
            peercred: Some((1, PEER.0, PEER.0)),
            ..Default::default()
        };
        let request = axum::http::Request::builder().uri(path).extension(scope);
        let request = request.header("x-uid", "2000").header("x-user", "owner");
        let request = request.body(axum::body::Body::empty()).unwrap();
        let answer = routes.with_state(app.clone()).oneshot(request);
        let (parts, body) = answer.await.unwrap().into_parts();
        assert_eq!(parts.headers["cache-control"], "no-store", "{path}");
        let body = axum::body::to_bytes(body, 99999).await.unwrap();
        (
            parts.status.as_u16(),
            String::from_utf8(body.into()).unwrap(),
        )
    }

    #[tokio::test]
    async fn only_a_whole_row_of_the_authority_is_an_identity() {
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
            row[key] = value.clone();
            assert_eq!(snapshot(&row), Err(why.into()), "{key} = {value}");
        }
        // An unknown person, and an outage.
        for (does, status) in [(Does::SayYes, 403), (Does::HaveEnded, 503)] {
            let server = fake::server(&[does], |_| Vec::new()).await;
            let got = read(&fake::app(&[&server]), &(1000, "owner".into())).await;
            assert_eq!(got, Ok((status, None)), "{does:?}");
        }
    }

    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn the_connection_and_the_login_database_name_the_person() {
        let database = Database::empty("identity").await;
        let table = "CREATE TABLE account (name text, uid integer, kind text DEFAULT 'user', display text, enabled boolean DEFAULT true, identity_revision bigint);
            INSERT INTO account (name, uid, display, identity_revision) VALUES ('nobody', 65534, 'N', 4), ('owner', 2000, 'O', 1)";
        database.client.batch_execute(table).await.unwrap();
        let app = database.app("", &[]);
        app.preset(crate::shared_login::SharedLogin {
            servers: vec![pg::dsn(&app).unwrap()].into(),
        });
        let known = r#"{"revision":4,"uid":65534,"name":"nobody","display":"N","enabled":true}"#;
        let unknown = r#"{"error":"the login database does not know this person"}"#;
        for (change, want) in [
            ("SELECT 1", (200, known.to_owned())),
            (
                "UPDATE account SET enabled = false",
                (403, unknown.to_owned()),
            ),
        ] {
            database.client.batch_execute(change).await.unwrap();
            assert_eq!(page(&app, router(), PATH).await, want, "{change}");
        }
    }
}
