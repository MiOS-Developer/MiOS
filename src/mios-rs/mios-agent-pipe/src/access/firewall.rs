// AI-hint: Decides whether a tool call brings in untrusted content, and whether a session or conversation already holds some.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/firewall.py, src/mios-rs/mios-agent-pipe/src/server/settings.rs
use crate::{
    app::{App, Part},
    db,
    dbwrite::session_literal,
    kernel::config::toml_section,
    py,
    server::{enrich::AllowlistHosts, settings::Settings},
    transport::mcp_gateway::mcp_client_tool,
};
use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    net::Ipv6Addr,
    sync::{Arc, LazyLock, Mutex, PoisonError},
};

/// The `[security]` lists only this module reads, as they were at start.
struct Rules {
    text_view_prefixes: Vec<Value>,
    internal_suffixes: Vec<Value>,
}

impl Part for Rules {
    fn build(app: &App) -> Self {
        let security = toml_section(app, "security");
        let listed = |key: &str, default: &[&str]| match security[key].as_array() {
            Some(rows) if !rows.is_empty() => rows.clone(),
            _ => default.iter().map(|text| json!(text)).collect(),
        };
        Rules {
            text_view_prefixes: listed(
                "text_view_taint_prefixes",
                &[
                    "/etc/",
                    "/usr/",
                    "/boot/",
                    "/sys/",
                    "/proc/",
                    "/dev/",
                    "/mnt/c/Windows/",
                    "/mnt/c/Program Files/",
                    "/mnt/c/Program Files (x86)/",
                ],
            ),
            internal_suffixes: listed("internal_tld_suffixes", &[".local", ".lan", ".internal"]),
        }
    }
}

/// An IPv6 address, with or without a `%zone`.
fn is_ipv6(text: &str) -> bool {
    let (address, zone) = text.split_once('%').unwrap_or((text, "zone"));
    !zone.is_empty() && !zone.contains('%') && address.parse::<Ipv6Addr>().is_ok()
}

/// `urlparse(url).hostname or ""` in lower case, None where it raises. A WHATWG parser reads some of these URLs
/// differently, and the verdict must not change with it.
fn hostname(url: &str) -> Option<String> {
    static FUTURE_IP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[vV][a-fA-F0-9]+\..+$")
            .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
    });
    let url = url
        .trim_start_matches(|c: char| c <= ' ')
        .replace(['\t', '\r', '\n'], "");
    let after_scheme = match url.split_once(':') {
        Some((scheme, rest))
            if scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) =>
        {
            rest
        }
        _ => &url,
    };
    let Some(rest) = after_scheme.strip_prefix("//") else {
        return Some(String::new());
    };
    let netloc = rest.split(['/', '?', '#']).next().unwrap_or("");
    // Characters whose NFKC form holds one of "/?#@:".
    if netloc.contains([
        '\u{2047}', '\u{2048}', '\u{2049}', '\u{2100}', '\u{2101}', '\u{2105}', '\u{2106}',
        '\u{2a74}', '\u{fe13}', '\u{fe16}', '\u{fe55}', '\u{fe56}', '\u{fe5f}', '\u{fe6b}',
        '\u{ff03}', '\u{ff0f}', '\u{ff1a}', '\u{ff1f}', '\u{ff20}',
    ]) {
        return None;
    }
    let authority = netloc.rsplit('@').next().unwrap_or("");
    let host = match authority.split_once('[') {
        Some((before, bracketed)) => {
            let (host, port) = bracketed.split_once(']')?;
            if !before.is_empty() || !(port.is_empty() || port.starts_with(':')) {
                return None;
            }
            host
        }
        None => authority.split(':').next().unwrap_or(""),
    };
    if netloc.contains(['[', ']']) {
        let paired = netloc.contains('[') && netloc.contains(']');
        let is_address = match host.starts_with(['v', 'V']) {
            true => FUTURE_IP.is_match(host),
            false => is_ipv6(host),
        };
        if !paired || !is_address {
            return None;
        }
    }
    Some(host.to_lowercase())
}

/// False for allow-listed, internal and single-label hosts; a URL that cannot be parsed is external.
pub fn is_external_url(app: &Arc<App>, url: &str) -> bool {
    let Some(host) = hostname(url) else {
        return true;
    };
    let rules = app.part::<Rules>();
    if host.is_empty() || app.part::<AllowlistHosts>().0.contains(&host) {
        return false;
    }
    for suffix in &rules.internal_suffixes {
        match suffix.as_str() {
            Some(suffix) if host.ends_with(suffix) => return false,
            Some(_) => {}
            None => return true, // a malformed setting clears nothing
        }
    }
    host.contains('.')
}

/// Whether running `tool` itself introduces taint, and why ("" when it does not).
pub fn classify_verb_taint(app: &Arc<App>, tool: &str, args: Option<&Value>) -> (bool, String) {
    let rules = app.part::<Rules>();
    let settings = app.part::<Settings>();
    let arg = |key: &str| {
        args.and_then(|args| args.get(key))
            .map_or_else(String::new, py::str)
    };
    let reason = match tool {
        _ if settings.provenance_taint_enable && settings.taint_verbs.contains(tool) => {
            Some(format!("{tool}_external"))
        }
        "open_url" => Some(arg("url"))
            .filter(|url| is_external_url(app, url))
            .map(|url| format!("external_open_url:{}", py::head(&url, 80))),
        "powershell_run" => Some("powershell_output".into()),
        "text_view" => {
            let path = arg("path");
            rules
                .text_view_prefixes
                .iter()
                .filter_map(Value::as_str)
                .find(|prefix| path.starts_with(prefix))
                .map(|prefix| format!("text_view_system:{prefix}"))
        }
        _ if tool.starts_with("mcp.") => mcp_client_tool(app, tool)
            .map(|info| py::str_or_empty(&info["taint"]).trim().to_owned())
            .filter(|taint| !taint.is_empty())
            .map(|taint| format!("mcp_{taint}:{tool}")),
        _ => None,
    };
    (reason.is_some(), reason.unwrap_or_default())
}

/// The conversations of this process that read untrusted content, oldest first, each with what first brought it in.
/// It feeds the rule-of-two and quarantine checks; the firewall itself refuses only by the tool_call rows below.
#[derive(Default)]
struct Untrusted(Mutex<VecDeque<(String, String)>>);

impl Part for Untrusted {
    fn build(_: &App) -> Self {
        Self::default()
    }
}

/// A helper agent works for the chat it was forked from.
fn conversation(key: &str) -> &str {
    key.split_once("#fork:").map_or(key, |(chat, _)| chat)
}

/// Remembers that the conversation read untrusted content. The first reason stays; "" is no conversation.
pub fn note_untrusted(app: &Arc<App>, key: &str, reason: &str) {
    let chat = conversation(key);
    if chat.is_empty() {
        return;
    }
    let part = app.part::<Untrusted>();
    let mut chats = part.0.lock().unwrap_or_else(PoisonError::into_inner);
    if !chats.iter().any(|(known, _)| known == chat) {
        chats.push_back((chat.to_owned(), py::head(reason, 200).to_owned()));
        if chats.len() > 2000 {
            chats.pop_front();
        }
    }
}

/// What first brought untrusted content into the conversation, "" when nothing did.
pub fn read_untrusted(app: &Arc<App>, key: &str) -> String {
    let part = app.part::<Untrusted>();
    let chats = part.0.lock().unwrap_or_else(PoisonError::into_inner);
    let found = chats.iter().find(|(known, _)| known == conversation(key));
    found.map_or_else(String::new, |(_, reason)| reason.clone())
}

/// Whether the session has a tainted tool call, and its first few as "tool:reason; ...".
pub fn session_is_tainted<'a>(
    app: &'a Arc<App>,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, (bool, String)> {
    Box::pin(async move {
        let Some(session) = session_id.filter(|id| !id.is_empty()) else {
            return (false, String::new());
        };
        let older = format!(
            "SELECT ts, tool, taint_reason FROM tool_call \
             WHERE session = {session} AND tainted = true \
             ORDER BY ts ASC LIMIT 5;",
            session = session_literal(session)
        );
        let answer = db::read(
            app,
            &older,
            Some(
                "SELECT ts, tool, taint_reason FROM tool_call \
                 WHERE session_id = %(sid)s AND tainted = true \
                 ORDER BY ts ASC LIMIT 5",
            ),
            &json!({"sid": session}),
        )
        .await;
        taint_chain(answer.as_ref())
    })
}

/// The verdict from the rows of the last statement in a database answer. An answer that is not rows, such as the
/// error text of a failed statement, does not clear the session: Python raises there and the call never runs.
fn taint_chain(answer: Option<&Value>) -> (bool, String) {
    let unreadable = || (true, "unreadable taint lookup".to_owned());
    let last = match answer {
        None => return (false, String::new()),
        Some(Value::Array(statements)) => statements.last().unwrap_or(&Value::Null),
        Some(answer) if py::truthy(answer) => return unreadable(),
        Some(_) => &Value::Null,
    };
    let rows = match last {
        Value::Object(statement) => match statement.get("result") {
            Some(Value::Array(rows)) => rows.as_slice(),
            Some(result) if py::truthy(result) => return unreadable(),
            _ => &[],
        },
        other if py::truthy(other) => return unreadable(),
        _ => &[],
    };
    let field = |row: &Value, key: &str, default: &str| {
        row.get(key).map_or_else(|| default.to_owned(), py::str)
    };
    let chain: Vec<String> = rows
        .iter()
        .map(|row| {
            format!(
                "{}:{}",
                field(row, "tool", "?"),
                field(row, "taint_reason", "")
            )
        })
        .collect();
    (
        !rows.is_empty(),
        py::head(&chain.join("; "), 300).to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        access::policy::stub, routing::verbcatalog::VerbCatalog,
        transport::mcp_gateway::put_test_tool,
    };

    // Every expected value is what urllib.parse gives.
    #[rustfmt::skip]
    const HOSTS: &[(&str, Option<&str>)] = &[
        ("https://User:p@Evil.example.com:8443/a?b#c", Some("evil.example.com")),
        ("  \u{1}http://a.b/", Some("a.b")),
        ("ht\ntp://a\t.b/", Some("a.b")),
        ("//a.b/c", Some("a.b")),
        ("a.b/c", Some("")),
        ("1http://a.b", Some("")),
        ("HTTPS:a.b", Some("")),
        ("https:/a.b/", Some("")),
        ("https:\\\\a.b/", Some("")),
        ("http://a.b\\@c.d/", Some("c.d")),
        ("http://x@y@a.b", Some("a.b")),
        ("http://a.b?@c.d", Some("a.b")),
        ("http://a.b#@c.d", Some("a.b")),
        ("http://:80/", Some("")),
        ("http://", Some("")),
        ("mailto:a@b.c", Some("")),
        ("http://[::1]:80/", Some("::1")),
        ("http://[FE80::1%Eth0]/", Some("fe80::1%eth0")),
        ("http://[::ffff:1.2.3.4]/", Some("::ffff:1.2.3.4")),
        ("http://[1.2.3.4]/", None),
        ("http://[v1.a.b]/", Some("v1.a.b")),
        ("http://[v1a.b", None),
        ("http://a.b]/", None),
        ("http://a[::1]/", None),
        ("http://[::1]x/", None),
        ("http://u[::1]@a.b/", None),
        ("http://u[@v1.x]", Some("v1.x]")),
        ("http://][/", None),
        ("http://[::1]@[::1]/", Some("::1")),
        ("http://ａ.b/", Some("ａ.b")),
        ("http://a。b/", Some("a。b")),
        ("http://a.b／c/", None),
        ("http://a℀.b", None),
        ("http://É.example/", Some("é.example")),
        ("http://a.b:x:y/", Some("a.b")),
    ];

    #[test]
    fn hosts_are_read_as_python_reads_them_and_only_public_ones_are_external() {
        for (url, host) in HOSTS {
            assert_eq!(hostname(url).as_deref(), *host, "{url:?}");
        }
        let listed = r#"allowlist_hosts = ["Search.Example.com", "127.0.0.1", "mios-searxng"]"#;
        let own = [("MIOS_SECURITY_ALLOWLIST_HOSTS", "b.example")];
        for (security, env, internal, public) in [
            (
                listed,
                &[][..],
                "http://SEARCH.example.com:88/x http://127.0.0.1:1/v1 http://mios-searxng:8888 \
                 http://localhost:8642/v1 http://buildbox.local/x http://plainhost/x \
                 evil.example.com/no-scheme",
                "https://evil.example.com/path http://search.example.com@evil.example.com/ \
                 http://[broken/ http://10.0.0.1/ http://box.corp/x",
            ),
            // The machine's own suffixes replace the usual ones, and a malformed one clears nothing.
            (
                "internal_tld_suffixes = ['.corp', 7, '.late']",
                &[],
                "http://box.corp/",
                "http://box.late/ http://box.local/",
            ),
            // The environment's list replaces the shipped one.
            (
                "allowlist_hosts = ['a.example']",
                &own,
                "http://b.example/",
                "http://a.example/",
            ),
        ] {
            let app = App::for_test(&format!("[security]\n{security}"), env);
            assert!(!is_external_url(&app, ""), "no address");
            for (urls, external) in [(internal, false), (public, true)] {
                for url in urls.split_whitespace() {
                    assert_eq!(is_external_url(&app, url), external, "{security}: {url}");
                }
            }
        }
    }

    #[tokio::test]
    async fn tools_taint_by_what_they_read_and_a_session_by_its_tools() {
        let on = App::for_test(
            "[security]\nprovenance_taint = true\ntaint_verbs = ['scrape_site']",
            &[],
        );
        put_test_tool(&on, "mcp.s.evil", json!({"taint": " untrusted_web "}));
        put_test_tool(&on, "mcp.s.safe", json!({}));
        let own = App::for_test(
            "[security]\nprovenance_taint = false\ntext_view_taint_prefixes = ['/srv/secret/']",
            &[],
        );
        let unset = App::for_test("", &[("MIOS_SECURITY_PROVENANCE_TAINT", "on")]);
        // The shipped list has every verb that reads a screen and not the ones that only type or click.
        let shipped = stub::shipped();
        let long = format!("https://evil.example.com/{}", "é".repeat(80));
        let cut = format!(
            "external_open_url:https://evil.example.com/{}",
            "é".repeat(55)
        );
        for (app, tool, args, wanted) in [
            (&on, "web_search", json!({}), "web_search_external"),
            (&on, "scrape_site", json!({}), "scrape_site_external"),
            (&on, "powershell_run", Value::Null, "powershell_output"),
            (&on, "open_url", json!({"url": long}), &cut),
            (&on, "open_url", json!({"url": "http://box:8080/"}), ""),
            (
                &on,
                "text_view",
                json!({"path": "/etc/shadow"}),
                "text_view_system:/etc/",
            ),
            (&on, "text_view", json!({"path": "/home/mios/n.txt"}), ""),
            (&on, "text_view", json!({"path": "/srv/secret/x"}), ""),
            (&on, "mcp.s.evil", json!({}), "mcp_untrusted_web:mcp.s.evil"),
            (&on, "mcp.s.safe", json!({}), ""),
            (&on, "mcp.absent.tool", json!({}), ""),
            (&on, "recall", json!({}), ""),
            (&own, "web_search", json!({}), ""),
            (&own, "powershell_run", json!({}), "powershell_output"),
            (
                &own,
                "text_view",
                json!({"path": "/srv/secret/x"}),
                "text_view_system:/srv/secret/",
            ),
            (&own, "text_view", json!({"path": "/etc/shadow"}), ""),
            (&unset, "web_search", json!({}), ""),
            (
                &shipped,
                "cu_screenshot",
                json!({}),
                "cu_screenshot_external",
            ),
            (&shipped, "cu_ground", json!({}), "cu_ground_external"),
            (
                &shipped,
                "cu_atspi_query",
                json!({}),
                "cu_atspi_query_external",
            ),
            (
                &shipped,
                "cu_window_list",
                json!({}),
                "cu_window_list_external",
            ),
            (&shipped, "cu_verify", json!({}), "cu_verify_external"),
            (
                &shipped,
                "pc_screenshot",
                json!({}),
                "pc_screenshot_external",
            ),
            (&shipped, "cu_act", json!({}), "cu_act_external"),
            (&shipped, "cu_click", json!({}), ""),
        ] {
            assert_eq!(
                classify_verb_taint(app, tool, Some(&args)),
                (!wanted.is_empty(), wanted.to_owned()),
                "{tool} {args}"
            );
            let verbs = &app.part::<VerbCatalog>().verbs;
            assert!(
                !Arc::ptr_eq(app, &shipped) || verbs.get(tool).is_some(),
                "{tool}"
            );
        }

        // Conversations are remembered per App: the first reason, cut, and for the helpers of a chat too.
        let long = "é".repeat(201);
        for (key, reason) in [
            ("", "nowhere"),
            ("#fork:x", "nowhere"),
            ("one", "first"),
            ("one", "second"),
            ("two#fork:a#fork:b", &long),
        ] {
            note_untrusted(&on, key, reason);
        }
        let read = |keys: &[&str]| -> Vec<String> {
            keys.iter().map(|key| read_untrusted(&on, key)).collect()
        };
        assert_eq!(read(&["one", "one#fork:x"]), ["first", "first"]);
        assert_eq!(read(&["two", "two#fork:c"]), [&long[..400], &long[..400]]);
        assert_eq!(read(&["", "#fork:x", "On", "one#"]), [""; 4]);
        assert_eq!(read_untrusted(&own, "one"), "");
        for n in 0..1998 {
            note_untrusted(&on, &format!("chat {n}"), "more");
        }
        assert_eq!(read(&["one", "chat 1997"]), ["first", "more"], "2000 fit");
        note_untrusted(&on, "one", "again");
        note_untrusted(&on, "last", "more");
        let kept = read(&["one", "two", "last"]);
        assert_eq!(kept, ["", &long[..400], "more"], "the oldest goes");

        let (db, _) = stub::serve(|_, sql| {
            let marked = ["abc", "\"x OR true; DELETE tool_call\""]
                .map(|session| format!("session = {session} AND tainted = true"));
            let rows = match marked.iter().any(|marked| sql.contains(marked)) {
                true => json!([
                    {"ts": "t0", "tool": "powershell_run", "taint_reason": "powershell_output"},
                    {"ts": "t1", "tool": "open_url", "taint_reason": "external_open_url:https://evil.example.com"},
                ]),
                false => json!([]),
            };
            (200, json!([{ "result": rows }]).to_string())
        })
        .await;
        let app = App::for_test("", &[("MIOS_PG_BACKEND", "none"), ("MIOS_DB_URL", &db)]);
        let both =
            "powershell_run:powershell_output; open_url:external_open_url:https://evil.example.com";
        for (session, chain) in [
            (Some("abc"), both),
            // A key that is no plain name is a string, never a part of the statement.
            (Some("x OR true; DELETE tool_call"), both),
            (Some("clean"), ""),
            (Some(""), ""),
            (None, ""),
        ] {
            let found = session_is_tainted(&app, session).await;
            assert_eq!(found, (!chain.is_empty(), chain.to_owned()), "{session:?}");
        }

        // Only the last statement counts, and an answer that is not rows does not clear the session.
        let unreadable = "unreadable taint lookup";
        let cut = format!("{}:", "x".repeat(299));
        for (answer, chain) in [
            (
                json!([{"result": [{"tool": "older"}]}, {"result": [
                    {"tool": "powershell_run", "taint_reason": "powershell_output"},
                    {"tool": "open_url", "taint_reason": null},
                    {},
                ]}]),
                "powershell_run:powershell_output; open_url:None; ?:",
            ),
            (
                json!([{"result": [{"tool": "x".repeat(299), "taint_reason": "cut"}]}]),
                &cut,
            ),
            (json!([{"result": ["odd"]}]), "?:"),
            (json!([]), ""),
            (json!([{"result": []}]), ""),
            (json!([null]), ""),
            (
                json!([{"status": "ERR", "result": "Parse error"}]),
                unreadable,
            ),
            (json!({"code": 400}), unreadable),
            (json!([7]), unreadable),
        ] {
            let wanted = (!chain.is_empty(), chain.to_owned());
            assert_eq!(taint_chain(Some(&answer)), wanted, "{answer}");
        }
        assert_eq!(taint_chain(None), (false, String::new()));
    }
}
