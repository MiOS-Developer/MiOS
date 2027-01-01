// AI-hint: The pure decision whether a caller's rules permit one tool: denied and allowed names, and a ceiling on the permission tier.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/pdp.py, src/mios-rs/mios-agent-pipe/src/access/policy.rs
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub allow: bool,
    /// The clause that decided.
    pub rule: &'static str,
    /// Why it was refused; "" when allowed.
    pub reason: String,
}

/// One tool and the rules of one caller.
#[derive(Clone, Copy, Debug)]
pub struct Check<'a> {
    pub name: &'a str,
    pub in_catalog: bool,
    pub verb_perm: &'a str,
    pub denied: &'a BTreeSet<String>,
    /// Empty permits every name.
    pub allowed: &'a BTreeSet<String>,
    /// From `resolve_ceiling`.
    pub ceiling_rank: Option<usize>,
    pub tiers: &'a [String],
    /// Refuse a tool outside the catalogue instead of letting it pass.
    pub catalog_only: bool,
}

fn normal(tier: &str) -> String {
    tier.trim().to_lowercase()
}

fn known(tiers: &[String]) -> impl Iterator<Item = String> + Clone + '_ {
    tiers
        .iter()
        .map(|tier| normal(tier))
        .filter(|tier| !tier.is_empty())
}

/// Position of `perm` in `tiers` (safest first); an unknown tier ranks above them all.
pub fn permission_rank(perm: &str, tiers: &[String]) -> usize {
    let mut tiers = known(tiers);
    let count = tiers.clone().count();
    tiers.position(|tier| tier == normal(perm)).unwrap_or(count)
}

/// None when no ceiling is set; an unknown one restricts to the safest tier.
pub fn resolve_ceiling(max_perm: &str, tiers: &[String]) -> Option<usize> {
    let ceiling = normal(max_perm);
    if ceiling.is_empty() {
        return None;
    }
    Some(known(tiers).position(|tier| tier == ceiling).unwrap_or(0))
}

pub fn decide(check: Check<'_>) -> Decision {
    let name = check.name;
    let refuse = |rule, reason| Decision {
        allow: false,
        rule,
        reason,
    };
    let permit = |rule| Decision {
        allow: true,
        rule,
        reason: String::new(),
    };
    if check.denied.contains(name) {
        return refuse(
            "denied_verbs",
            format!("'{name}' is in the caller's denied_verbs"),
        );
    }
    if !check.in_catalog {
        if check.catalog_only {
            return refuse(
                "catalog_only",
                format!("'{name}' is no verb of the catalogue, and the caller may use only those"),
            );
        }
        return permit("non_verb");
    }
    if !check.allowed.is_empty() && !check.allowed.contains(name) {
        return refuse(
            "allowed_verbs",
            format!("'{name}' is not in the caller's allowed_verbs"),
        );
    }
    let perm = check.verb_perm;
    match check.ceiling_rank {
        Some(ceiling) if permission_rank(perm, check.tiers) > ceiling => refuse(
            "max_permission",
            format!("'{name}' ({perm}-tier) exceeds the caller's max_permission ceiling"),
        ),
        _ => permit("ok"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        access::authn,
        app::App,
        auth::{inbound_auth_mw, peercred_auth_mw, usage_completeness_mw, Scope},
    };
    use axum::{body::Body, extract::Request, middleware::from_fn_with_state, Router};
    use serde_json::{json, Value};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tower::ServiceExt;

    #[test]
    fn an_unknown_tier_is_the_riskiest_and_the_first_rule_that_applies_decides() {
        let tiers = ["Read ", "", "write", "interactive"].map(String::from);
        for (tier, rank, ceiling) in [
            ("read", 0, Some(0)),
            ("  WRITE ", 1, Some(1)),
            ("interactive", 2, Some(2)),
            ("supervisor", 3, Some(0)),
            ("writ", 3, Some(0)),
            ("", 3, None),
            (" ", 3, None),
        ] {
            let got = (permission_rank(tier, &tiers), resolve_ceiling(tier, &tiers));
            assert_eq!(got, (rank, ceiling), "{tier:?}");
        }

        let one = |name: &str| BTreeSet::from_iter((!name.is_empty()).then(|| name.to_owned()));
        // Whether 'tool' is a verb and its tier; the caller's denied and allowed names, ceiling, and `catalog_only`.
        for (in_catalog, verb_perm, denied, allowed, ceiling, catalog_only, rule, reason) in [
            (true, "write", "", "", "", false, "ok", ""),
            (true, "write", "", "tool", "write", false, "ok", ""),
            (true, "read", "", "", "read", false, "ok", ""),
            (true, "read", "", "", "typo", false, "ok", ""),
            (
                true,
                "read",
                "tool",
                "tool",
                "",
                false,
                "denied_verbs",
                "'tool' is in the caller's denied_verbs",
            ),
            (
                true,
                "read",
                "",
                "other",
                "",
                false,
                "allowed_verbs",
                "'tool' is not in the caller's allowed_verbs",
            ),
            (
                true,
                "write",
                "",
                "",
                "read",
                false,
                "max_permission",
                "'tool' (write-tier) exceeds the caller's max_permission ceiling",
            ),
            (
                true,
                "write",
                "",
                "",
                "typo",
                false,
                "max_permission",
                "'tool' (write-tier) exceeds the caller's max_permission ceiling",
            ),
            (false, "write", "", "other", "read", false, "non_verb", ""),
            (
                false,
                "read",
                "tool",
                "",
                "",
                false,
                "denied_verbs",
                "'tool' is in the caller's denied_verbs",
            ),
            (
                false,
                "write",
                "",
                "other",
                "read",
                true,
                "catalog_only",
                "'tool' is no verb of the catalogue, and the caller may use only those",
            ),
        ] {
            let decided = decide(Check {
                name: "tool",
                in_catalog,
                verb_perm,
                denied: &one(denied),
                allowed: &one(allowed),
                ceiling_rank: resolve_ceiling(ceiling, &tiers),
                tiers: &tiers,
                catalog_only,
            });
            let (allow, reason) = (reason.is_empty(), reason.to_owned());
            assert_eq!(
                decided,
                Decision {
                    allow,
                    rule,
                    reason
                },
                "{in_catalog} {verb_perm} {rule}"
            );
        }
    }

    /// The layers in front of every route: who is calling, and the usage a completion must carry.
    #[tokio::test]
    async fn the_layers_name_the_caller_and_complete_the_usage() {
        let mut keys = tempfile::NamedTempFile::new().unwrap();
        let text = r#"{"keys": {"good": {"principal": "worker_agent", "scope": "read"}}}"#;
        std::io::Write::write_all(&mut keys, text.as_bytes()).unwrap();
        let env = [
            ("MIOS_CALLER_KEYS_PATH", keys.path().to_str().unwrap()),
            ("MIOS_AGENT_PIPE_BACKEND", "http://127.0.0.1:8000/v1"),
            ("MIOS_AGENT_PIPE_BACKEND_KEY", "backend"),
            ("MIOS_TOKENIZER_BACKEND", "heuristic"),
        ];
        let ran = Arc::new(AtomicUsize::new(0));
        let counted = ran.clone();
        // The route answers with the principal, or with the body it was sent.
        let route = move |request: Request| async move {
            counted.fetch_add(1, Ordering::Relaxed);
            let (parts, body) = request.into_parts();
            let scope = parts.extensions.get::<Scope>().cloned().unwrap_or_default();
            let kind = parts.headers.get("x-kind").cloned();
            let body = match kind {
                // With the length of what it sends, as a backend's answer has it.
                Some(_) => axum::body::to_bytes(body, usize::MAX).await.unwrap(),
                None => scope.principal.unwrap_or_default().to_string().into(),
            };
            let status = parts
                .headers
                .get("x-status")
                .map_or("200", |status| status.to_str().unwrap());
            let mut reply = axum::http::Response::builder().status(status);
            if let Some(kind) = kind {
                reply = reply.header("content-type", kind);
                reply = reply.header("content-length", body.len());
            }
            reply.body(Body::from(body)).unwrap()
        };
        let [open, gated] = ["false", "true"].map(|on| {
            let app = App::for_test(&format!("[security]\napi_require_auth = {on}"), &env);
            let layers = Router::new()
                .fallback(route.clone())
                .layer(from_fn_with_state(app.clone(), usage_completeness_mw))
                .layer(from_fn_with_state(app.clone(), inbound_auth_mw))
                .layer(from_fn_with_state(app.clone(), peercred_auth_mw));
            (app, layers)
        });
        let ask =
            |router: &Router, scope: Scope, path: &str, headers: &[(&str, &str)], body: &str| {
                let mut request = Request::post(path).extension(scope);
                for (name, value) in headers {
                    request = request.header(*name, *value);
                }
                let answer = router
                    .clone()
                    .oneshot(request.body(Body::from(body.to_owned())).unwrap());
                async move {
                    let (head, body) = answer.await.unwrap().into_parts();
                    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                    let length = head.headers["content-length"].to_str().unwrap();
                    assert_eq!(length, body.len().to_string(), "{}", head.status);
                    (
                        head.status.as_u16(),
                        String::from_utf8(body.to_vec()).unwrap(),
                    )
                }
            };
        let chat = "/v1/chat/completions";
        let worker = r#"{"principal":"worker_agent","via":"caller-key","scope":"read"}"#;
        let refused = r#"{"error":{"message":"unauthorized: a valid credential is required","type":"invalid_request_error","code":"unauthorized"}}"#;
        // The names a program once could claim a unix socket's caller with.
        let forged = [("x-mock-unix-socket", "1"), ("x-mock-peercred-uid", "0")];
        let stranger = |uid: &str| {
            format!(
                r#"{{"error":{{"message":"unauthorized caller: uid {uid} not permitted on unix domain socket","type":"peercred_auth_error","code":401}}}}"#
            )
        };
        let tcp = Scope::default;
        let unix = |uid: Option<u32>| Scope {
            is_unix_socket: true,
            peercred: uid.map(|uid| (42, uid, uid)),
            ..Scope::default()
        };
        for (router, scope, path, headers, status, seen) in [
            (&open.1, tcp(), chat, &[][..], 200, "null"),
            (&gated.1, tcp(), "/health", &[], 200, "null"),
            (&gated.1, tcp(), "/portal", &[], 200, "null"),
            (&gated.1, tcp(), "/portal/skills", &[], 200, "null"),
            (&gated.1, tcp(), "/v1/models", &[], 200, "null"),
            (&gated.1, tcp(), chat, &[], 401, refused),
            (&gated.1, tcp(), "/v1", &[], 401, refused),
            (&gated.1, tcp(), "/iostest", &[], 401, refused),
            (&gated.1, tcp(), "/skills", &[], 401, refused),
            (&gated.1, tcp(), "/skills/x/run", &[], 401, refused),
            (&gated.1, tcp(), "/dci/search", &[], 401, refused),
            (&gated.1, tcp(), "/kg/query", &[], 401, refused),
            (&open.1, tcp(), "/skills", &[], 200, "null"),
            (
                &gated.1,
                tcp(),
                "/skills",
                &[("authorization", "Bearer good")],
                200,
                worker,
            ),
            (
                &gated.1,
                tcp(),
                "/a2a/tasks",
                &[("authorization", "Bearer good")],
                200,
                worker,
            ),
            (
                &gated.1,
                tcp(),
                chat,
                &[("authorization", "Bearer bad")],
                401,
                refused,
            ),
            (&gated.1, tcp(), chat, &forged, 401, refused),
            (&gated.1, tcp(), "/a2a", &forged, 401, refused),
            (
                &gated.1,
                unix(Some(0)),
                chat,
                &[],
                200,
                r#""peercred:uid=0""#,
            ),
            (
                &gated.1,
                unix(Some(1000)),
                chat,
                &[],
                200,
                r#""peercred:uid=1000""#,
            ),
            (
                &gated.1,
                unix(Some(4242)),
                chat,
                &[],
                401,
                &stranger("4242"),
            ),
            (&gated.1, unix(None), chat, &[], 401, &stranger("unknown")),
        ] {
            let label = format!("{path} {headers:?} {:?}", scope.peercred);
            ran.store(0, Ordering::Relaxed);
            let answer = ask(router, scope, path, headers, "").await;
            assert_eq!(answer, (status, seen.to_owned()), "{label}");
            // Who is refused has no effect: the route never ran.
            let runs = ran.load(Ordering::Relaxed);
            assert_eq!(runs, usize::from(status == 200), "{label}");
        }

        let bare =
            r#"{"object": "chat.completion", "choices": [{"message": {"content": "two words"}}]}"#;
        let usage = r#""usage": {"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3, "prompt_tokens_details": {"cached_tokens": 0}, "completion_tokens_details": {"reasoning_tokens": 0}}"#;
        // Reading an answer that lacks something lifts its text to the top.
        let filled = format!(
            "{}, \"content\": \"two words\", {usage}, \"mios_mode\": \"single-agent\"}}",
            &bare[..bare.len() - 1]
        );
        let whole = format!(
            "{}, \"mios_mode\": \"solo\",  {usage}}}",
            &bare[..bare.len() - 1]
        );
        let json = "application/json";
        for (path, kind, status, body, wanted) in [
            (chat, json, "200", bare, filled.as_str()),
            (chat, json, "200", &whole, &whole),
            (
                chat,
                json,
                "502",
                r#"{"error": {"message":  "backend down"}}"#,
                r#"{"error": {"message":  "backend down"}}"#,
            ),
            ("/v1/models", json, "200", bare, bare),
            (chat, "text/event-stream", "200", bare, bare),
        ] {
            let headers = [("x-kind", kind), ("x-status", status)];
            let answer = ask(&open.1, tcp(), path, &headers, body).await;
            assert_eq!(
                answer,
                (status.parse().unwrap(), wanted.to_owned()),
                "{path} {kind} {status}"
            );
        }

        let app = &gated.0;
        assert_eq!(
            authn::probe_auth_headers(app, "http://127.0.0.1:8000/v1/models"),
            [("Authorization".to_owned(), "Bearer backend".to_owned())]
        );
        let principal = |token| {
            authn::check_inbound_principal(app, token).unwrap_or(Value::Null)["principal"].clone()
        };
        assert_eq!(
            ["backend", "good", "bad"].map(principal),
            [json!("operator"), json!("worker_agent"), json!(null)]
        );
        assert_eq!(authn::bind_host(false, "10.0.0.5"), "10.0.0.5");
    }
}
