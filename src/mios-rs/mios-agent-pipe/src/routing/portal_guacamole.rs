// AI-hint: Decides which remote desktops the Portal may open in the browser: the roles a peer can serve, the connections this host's Guacamole has, and the links to them.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_guacamole.py, src/mios-rs/mios-agent-pipe/src/routing/portal_home.rs
use crate::{app::App, py};
use base64::{
    alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
    Engine,
};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::HashSet,
    io::Read,
    path::Path,
    sync::{Arc, LazyLock},
};

/// The largest catalog that is read.
const MAX_CATALOG: u64 = 1 << 20;

pub(super) fn whole(pattern: &str) -> Regex {
    Regex::new(&format!("^(?:{pattern})$")).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

/// `urllib.parse.quote(text, safe="")`
pub(super) fn quote(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `urllib.parse.unquote(text)`
fn unquote(text: &str) -> String {
    let bytes = text.as_bytes();
    let hex = |at: usize| char::from(*bytes.get(at)?).to_digit(16);
    let (mut out, mut at) = (Vec::with_capacity(bytes.len()), 0);
    while let Some(&byte) = bytes.get(at) {
        match (byte, hex(at + 1), hex(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                at += 3;
            }
            _ => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The held roles this host can serve in the browser; a Windows peer keeps only its native ones.
pub fn guacamole_target_roles(catalogue: &Value, host: &Value, held: &[String]) -> Vec<String> {
    if py::truthy(&host["self"]) || py::str_or_empty(&host["os"]).to_lowercase() != "windows" {
        return held.to_vec();
    }
    let native: HashSet<&str> = catalogue["roles"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|role| match &role["tailscale_os"] {
            Value::Array(systems) => systems.iter().any(|os| os == "windows"),
            Value::String(systems) => systems.contains("windows"),
            _ => false,
        })
        .filter_map(|role| role["id"].as_str())
        .collect();
    let mut roles = held.to_vec();
    roles.retain(|role| native.contains(role.as_str()));
    roles
}

/// The connection id and data source inside Guacamole's client id, base64 of `<id>\0c\0<data source>`.
fn client_binding(cid: &str) -> Option<(String, String)> {
    static CID: LazyLock<Regex> = LazyLock::new(|| whole("[A-Za-z0-9+/]{1,510}={0,2}"));
    // Python accepts leftover bits in the last character.
    const BASE64: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::RequireCanonical),
    );
    if !CID.is_match(cid) {
        return None;
    }
    let padding = "=".repeat(cid.len().wrapping_neg() % 4);
    let text = String::from_utf8(BASE64.decode(format!("{cid}{padding}")).ok()?).ok()?;
    match text.split('\0').collect::<Vec<_>>()[..] {
        [id, "c", source] if !id.is_empty() && !source.is_empty() => {
            Some((id.into(), source.into()))
        }
        _ => None,
    }
}

/// (connection id, data source) pairs from the secret-free catalog under `runtime_root` ("/run" on a host).
pub fn guacamole_bindings(
    _app: &Arc<App>,
    merged: &Value,
    runtime_root: &str,
) -> HashSet<(String, String)> {
    catalog(&merged["guacamole"], runtime_root).unwrap_or_default()
}

fn catalog(guacamole: &Value, runtime_root: &str) -> Option<HashSet<(String, String)>> {
    static FOLDER: LazyLock<Regex> = LazyLock::new(|| whole("[a-z0-9][a-z0-9_-]{0,63}"));
    let folder = guacamole["runtime_dir"].as_str()?;
    let source = guacamole["data_source"]
        .as_str()
        .filter(|s| !s.is_empty())?;
    if !FOLDER.is_match(folder) {
        return None;
    }
    let path = Path::new(runtime_root)
        .join(folder)
        .join("connections.json");
    let mut raw = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_CATALOG + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_CATALOG {
        return None;
    }
    let doc: Value =
        serde_json::from_slice(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw)).ok()?;
    if doc["data_source"] != source {
        return None;
    }
    let ids = doc["data"].as_array()?.iter().filter_map(|row| {
        let id = row["id"].as_str().filter(|id| !id.is_empty())?;
        Some((id.to_owned(), source.to_owned()))
    });
    Some(ids.collect())
}

/// The address of a Linux peer's own Portal for its private desktop, or "" when it does not apply.
pub fn private_browser_host_portal(target: &Value, host: &Value, facts: &Value) -> String {
    static SUFFIX: LazyLock<Regex> = LazyLock::new(|| whole(r"[a-z0-9-]{1,100}\.ts\.net"));
    static NAME: LazyLock<Regex> = LazyLock::new(|| whole("[a-z0-9][a-z0-9-]{0,62}"));
    let lower = |value: &Value| py::str_or_empty(value).to_lowercase();
    if target["entry"] != "mios"
        || target["transport"] != "guacamole-browser"
        || py::truthy(&host["self"])
        || host["online"] == false
        || lower(&host["os"]) != "linux"
    {
        return String::new();
    }
    let suffix = lower(&facts["probes"]["tailnet"]["suffix"]);
    let suffix = suffix.trim_end_matches('.');
    let dns = lower(&host["dns_name"]);
    let dns = dns.trim_end_matches('.');
    let name = lower(&host["name"]);
    // Only a current tailnet peer's exact DNS name, never an arbitrary address.
    if !SUFFIX.is_match(suffix) || !NAME.is_match(&name) || dns != format!("{name}.{suffix}") {
        return String::new();
    }
    // The person's second click is on that Portal itself, so its cross-site guard stays intact.
    format!("https://{dns}/#/@{name}/desktops")
}

/// Guacamole's client id in the address of a browser target, still to be checked by `client_binding`.
fn browser_cid(target: &Value) -> Option<String> {
    let url = target["browser"].as_str()?.replace(['\t', '\r', '\n'], "");
    let (address, fragment) = url.split_once('#')?;
    let host = address.split_once("//").map_or("", |(_, rest)| rest);
    let host = host.split(['/', '?']).next().unwrap_or_default();
    if host.contains('[') != host.contains(']') {
        return None;
    }
    let cid = fragment.strip_prefix("/client/")?;
    (!cid.is_empty() && !cid.contains(['?', '/'])).then(|| unquote(cid))
}

/// False for a browser row whose connection is not in `bindings`; true for every other transport.
pub fn guacamole_target_available(target: &Value, bindings: &HashSet<(String, String)>) -> bool {
    target["transport"] != "guacamole-browser"
        || browser_cid(target)
            .and_then(|cid| client_binding(&cid))
            .is_some_and(|binding| bindings.contains(&binding))
}

/// The Portal's full-screen page for a local browser stream, or "".
pub fn portal_desktop_href(target: &Value) -> String {
    if target["transport"] != "guacamole-browser" {
        return String::new();
    }
    browser_cid(target)
        .filter(|cid| client_binding(cid).is_some())
        .map_or_else(String::new, |cid| {
            format!("/portal/desktop?c={}", quote(&cid))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;
    use serde_json::json;

    fn stream(raw: &str) -> Value {
        let cid = quote(&STANDARD.encode(raw));
        json!({"transport": "guacamole-browser", "browser": format!("https://b550/guacamole/#/client/{cid}")})
    }

    #[test]
    fn a_stream_opens_only_with_its_exact_connection() {
        let allowed = HashSet::from([("gnome@x570-dev".to_owned(), "default".to_owned())]);
        let good = "gnome@x570-dev\0c\0default";
        for (raw, want) in [
            (good, true),
            ("gnome@x570-dev\0c\0postgresql", false),
            ("gnome@x570-dev\0g\0default", false),
            ("gnome@x570\0c\0default", false),
            ("gnome@x570-dev\0c\0default\0extra", false),
        ] {
            assert_eq!(
                guacamole_target_available(&stream(raw), &allowed),
                want,
                "{raw:?}"
            );
        }
        assert!(guacamole_target_available(
            &json!({"transport": "rdp"}),
            &allowed
        ));
        assert_eq!(
            portal_desktop_href(&stream(good)),
            "/portal/desktop?c=Z25vbWVAeDU3MC1kZXYAYwBkZWZhdWx0"
        );
        for bad in [
            json!({"transport": "rdp", "browser": stream(good)["browser"]}),
            json!({"transport": "guacamole-browser", "browser": "https://h/guacamole/#/settings"}),
            json!({"transport": "guacamole-browser", "browser": "https://h/guacamole/#/client/bm90LWEtY2xpZW50"}),
            json!({"transport": "guacamole-browser", "browser": "https://[h/#/client/Z25vbWVAeDU3MC1kZXYAYwBkZWZhdWx0"}),
            json!({"transport": "guacamole-browser"}),
        ] {
            assert_eq!(portal_desktop_href(&bad), "", "{bad}");
        }
    }

    #[test]
    fn client_ids_decode_as_strictly_as_python() {
        let want = Some(("a".to_owned(), "b".to_owned()));
        // The third has leftover bits in its last character.
        for good in ["YQBjAGI=", "YQBjAGI", "YQBjAGJ="] {
            assert_eq!(client_binding(good), want, "{good}");
        }
        for bad in [
            "YQBjAGI==",
            "YQBjAGIAAAA=",
            "YQBj AGI=",
            "YQBjAGI=\n",
            "A",
            "",
        ] {
            assert_eq!(client_binding(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn only_this_guacamoles_own_catalog_counts() {
        let app = App::for_test("", &[]);
        let root = tempfile::tempdir().unwrap();
        let at = root.path().to_str().unwrap();
        let merged =
            json!({"guacamole": {"runtime_dir": "mios-guacamole", "data_source": "default"}});
        assert!(guacamole_bindings(&app, &merged, at).is_empty());
        let folder = root.path().join("mios-guacamole");
        std::fs::create_dir(&folder).unwrap();
        let write = |text: String| std::fs::write(folder.join("connections.json"), text).unwrap();
        write(
            json!({"data_source": "default", "data": [{"id": "windows@x570"}, {"id": ""}, 3],
                   "unavailable": [{"id": "mios@x570"}]})
            .to_string(),
        );
        assert_eq!(
            guacamole_bindings(&app, &merged, at),
            HashSet::from([("windows@x570".to_owned(), "default".to_owned())])
        );
        for other in [
            json!({"guacamole": "not a table"}),
            json!({"guacamole": {"runtime_dir": "../mios-guacamole", "data_source": "default"}}),
            json!({"guacamole": {"runtime_dir": "mios-guacamole", "data_source": "postgresql"}}),
        ] {
            assert!(guacamole_bindings(&app, &other, at).is_empty(), "{other}");
        }
        let row = r#"{"data_source": "default", "data": [{"id": "a"}]}"#;
        write(format!("\u{feff}{row}"));
        assert_eq!(guacamole_bindings(&app, &merged, at).len(), 1);
        write(format!("{row}{}", " ".repeat((1 << 20) - row.len())));
        assert_eq!(guacamole_bindings(&app, &merged, at).len(), 1);
        write(format!("{row}{}", " ".repeat((1 << 20) + 1 - row.len())));
        assert!(guacamole_bindings(&app, &merged, at).is_empty());
    }

    #[test]
    fn a_private_desktop_opens_on_its_own_tailnet_portal() {
        let facts = json!({"probes": {"tailnet": {"suffix": "tail1234.ts.net"}}});
        let host = json!({"name": "mios-b550", "dns_name": "mios-b550.tail1234.ts.net.", "os": "linux", "online": true});
        let target = json!({"entry": "mios", "transport": "guacamole-browser"});
        assert_eq!(
            private_browser_host_portal(&target, &host, &facts),
            "https://mios-b550.tail1234.ts.net/#/@mios-b550/desktops"
        );
        for (key, value) in [
            ("dns_name", json!("mios-b550.example.net")),
            ("dns_name", json!("different.tail1234.ts.net")),
            ("self", json!(true)),
            ("online", json!(false)),
            ("os", json!("windows")),
        ] {
            let mut altered = host.clone();
            altered[key] = value;
            assert_eq!(
                private_browser_host_portal(&target, &altered, &facts),
                "",
                "{altered}"
            );
        }
        let live = json!({"entry": "mios-live", "transport": "guacamole-browser"});
        assert_eq!(private_browser_host_portal(&live, &host, &facts), "");
        assert_eq!(private_browser_host_portal(&target, &host, &json!({})), "");
    }

    #[test]
    fn a_windows_peer_serves_only_its_native_desktops() {
        let catalogue = json!({"roles": [{"id": "windows", "tailscale_os": ["windows"]},
            {"id": "dev", "tailscale_tag": "tag:mios-dev"}, {"id": "node", "default": true}]});
        let held = ["windows".to_owned(), "dev".to_owned()];
        let roles = |host: Value| guacamole_target_roles(&catalogue, &host, &held);
        assert_eq!(roles(json!({"os": "Windows"})), ["windows"]);
        assert_eq!(roles(json!({"os": "windows", "self": true})), held);
        assert_eq!(roles(json!({"os": "linux"})), held);
    }
}
