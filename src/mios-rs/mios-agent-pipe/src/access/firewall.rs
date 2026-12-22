// AI-hint: Decides whether a tool call brings in untrusted content, and whether a session already holds some.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/firewall.py, src/mios-rs/mios-agent-pipe/src/access/secset.rs
use crate::{
    access::secset,
    app::{App, Part},
    db,
    kernel::config::{env_set, env_str, toml_section},
    py,
    transport::mcp_gateway::mcp_client_tool,
};
use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv6Addr},
    sync::{Arc, LazyLock},
};

/// The `[security]` settings of this module, as they were at start.
struct Rules {
    taint_verbs: BTreeSet<String>,
    provenance_taint: bool,
    allowlist_hosts: BTreeSet<String>,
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
        let hosts = env_str(app, "MIOS_SECURITY_ALLOWLIST_HOSTS", "");
        Rules {
            taint_verbs: secset::taint_verb_set(
                &["web_search", "web_extract", "crawl", "web_scrape"],
                &security["taint_verbs"],
            ),
            provenance_taint: matches!(
                env_set(app, "MIOS_SECURITY_PROVENANCE_TAINT")
                    .unwrap_or_else(|| py::str(&security["provenance_taint"]))
                    .trim()
                    .to_lowercase()
                    .as_str(),
                "1" | "true" | "yes"
            ),
            allowlist_hosts: match hosts.trim() {
                "" => allowed_hosts(&security["allowlist_hosts"]),
                hosts => allowed_hosts(&json!(hosts)),
            },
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

/// The hosts of a list or a comma-separated text; one malformed entry empties the whole set.
fn allowed_hosts(value: &Value) -> BTreeSet<String> {
    let entries: Option<Vec<&str>> = match value {
        Value::String(text) => Some(text.split(',').filter(|e| !e.trim().is_empty()).collect()),
        Value::Array(rows) => rows.iter().map(Value::as_str).collect(),
        _ => None,
    };
    entries
        .into_iter()
        .flatten()
        .map(|entry| Some(entry.trim().to_lowercase()).filter(|host| is_host(host)))
        .collect::<Option<_>>()
        .unwrap_or_default()
}

fn is_host(host: &str) -> bool {
    static LABEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$")
            .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
    });
    if host.contains(|c: char| c.is_whitespace() || c == '/' || c == '@') {
        return false;
    }
    if host.parse::<IpAddr>().is_ok() || is_ipv6(host) {
        return true;
    }
    let labels: Vec<&str> = host.trim_end_matches('.').split('.').collect();
    host.len() <= 253
        && labels.iter().all(|l| l.len() <= 63 && LABEL.is_match(l))
        && !(labels.len() == 4 && labels.iter().all(|l| l.bytes().all(|b| b.is_ascii_digit())))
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
    if host.is_empty() || rules.allowlist_hosts.contains(&host) {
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
    let arg = |key: &str| {
        args.and_then(|args| args.get(key))
            .map_or_else(String::new, py::str)
    };
    let reason = match tool {
        _ if rules.provenance_taint && rules.taint_verbs.contains(tool) => {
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
             ORDER BY ts ASC LIMIT 5;"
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

    fn external(app: &Arc<App>, urls: &[&str]) -> Vec<bool> {
        urls.iter().map(|url| is_external_url(app, url)).collect()
    }

    #[test]
    fn hosts_are_read_as_the_python_url_parser_reads_them() {
        for (url, host) in HOSTS {
            assert_eq!(hostname(url).as_deref(), *host, "{url:?}");
        }
    }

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
    fn only_public_hosts_are_external() {
        let app = App::for_test(
            r#"[security]
            allowlist_hosts = ["Search.Example.com", "127.0.0.1"]"#,
            &[],
        );
        let internal = [
            "http://SEARCH.example.com:88/x",
            "http://127.0.0.1:1/v1",
            "http://buildbox.local/x",
            "http://plainhost/x",
            "evil.example.com/no-scheme",
            "",
        ];
        assert_eq!(external(&app, &internal), [false; 6]);
        let public = [
            "https://evil.example.com/path",
            "http://search.example.com@evil.example.com/",
            "http://[broken/",
            "http://10.0.0.1/",
        ];
        assert_eq!(external(&app, &public), [true; 4]);

        let app = App::for_test(
            "[security]\ninternal_tld_suffixes = ['.corp', 7, '.late']",
            &[],
        );
        let urls = ["http://box.corp/", "http://box.late/", "http://box.local/"];
        assert_eq!(external(&app, &urls), [false, true, true]);
    }

    #[test]
    fn one_bad_entry_empties_the_allow_list() {
        let hosts = |value: Value| allowed_hosts(&value).into_iter().collect::<Vec<_>>();
        assert_eq!(
            hosts(json!(" A.example. ,, fe80::1%eth0,10.0.0.1")),
            ["10.0.0.1", "a.example.", "fe80::1%eth0"]
        );
        for bad in [
            json!(["ok.example", "https://x"]),
            json!(["ok.example", 5]),
            json!(["ok.example", ""]),
            json!(["ok.example", "-a.example"]),
            json!(["ok.example", "999.1.1.1"]),
            json!(["ok.example", "a..b"]),
            json!({"ok.example": 1}),
        ] {
            assert_eq!(hosts(bad.clone()), [""; 0], "{bad}");
        }
        let app = App::for_test(
            "[security]\nallowlist_hosts = ['a.example']",
            &[("MIOS_SECURITY_ALLOWLIST_HOSTS", "b.example")],
        );
        let urls = ["http://a.example/", "http://b.example/"];
        assert_eq!(external(&app, &urls), [true, false]);
    }

    #[test]
    fn tools_taint_by_what_they_read() {
        let app = App::for_test(
            r#"[security]
            provenance_taint = true
            taint_verbs = ["scrape_site"]"#,
            &[],
        );
        let reason = |tool: &str, args: Value| {
            let (tainted, reason) = classify_verb_taint(&app, tool, Some(&args));
            assert_eq!(tainted, !reason.is_empty());
            reason
        };
        assert_eq!(reason("web_search", json!({})), "web_search_external");
        assert_eq!(reason("scrape_site", json!({})), "scrape_site_external");
        assert_eq!(reason("powershell_run", Value::Null), "powershell_output");
        let long = format!("https://evil.example.com/{}", "é".repeat(80));
        assert_eq!(
            reason("open_url", json!({"url": long})),
            format!(
                "external_open_url:https://evil.example.com/{}",
                "é".repeat(55)
            )
        );
        assert_eq!(reason("open_url", json!({"url": "http://box/"})), "");
        assert_eq!(
            reason("text_view", json!({"path": "/etc/shadow"})),
            "text_view_system:/etc/"
        );
        assert_eq!(reason("text_view", json!({"path": "/home/mios/n"})), "");
        assert_eq!(reason("mcp.absent.tool", json!({})), "");
        assert_eq!(reason("recall", json!({})), "");

        let app = App::for_test(
            "[security]\ntext_view_taint_prefixes = ['/srv/']",
            &[("MIOS_SECURITY_PROVENANCE_TAINT", "on")],
        );
        let tainted = |tool: &str, path: &str| {
            classify_verb_taint(&app, tool, Some(&json!({"path": path}))).0
        };
        assert!(!tainted("web_search", ""));
        assert!(tainted("text_view", "/srv/x") && !tainted("text_view", "/etc/shadow"));
    }

    #[test]
    fn a_session_is_tainted_by_the_rows_of_the_last_statement() {
        let answer = json!([{"result": [{"tool": "older"}]}, {"result": [
            {"ts": "t0", "tool": "powershell_run", "taint_reason": "powershell_output"},
            {"tool": "open_url", "taint_reason": null},
            {},
        ]}]);
        assert_eq!(
            taint_chain(Some(&answer)),
            (
                true,
                "powershell_run:powershell_output; open_url:None; ?:".into()
            )
        );
        let long = json!([{"result": [{"tool": "x".repeat(400)}]}]);
        assert_eq!(taint_chain(Some(&long)).1.len(), 300);
        for clean in [json!([]), json!([{"result": []}]), json!([null])] {
            assert_eq!(taint_chain(Some(&clean)), (false, String::new()));
        }
        assert_eq!(taint_chain(None), (false, String::new()));
        for failed in [
            json!([{"status": "ERR", "result": "Parse error"}]),
            json!({"code": 400}),
            json!([7]),
            json!([{"result": ["odd"]}]),
        ] {
            assert!(taint_chain(Some(&failed)).0, "{failed}");
        }
    }

    #[tokio::test]
    async fn no_session_is_not_tainted() {
        let app = App::for_test("", &[]);
        assert!(!session_is_tainted(&app, None).await.0);
        assert!(!session_is_tainted(&app, Some("")).await.0);
    }
}
