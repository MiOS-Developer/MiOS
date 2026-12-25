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
    collections::{BTreeSet, HashSet},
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

/// This machine's own MiOS desktop (mios@<one of its names>) in its catalog. Two matches, or none, pick nothing.
pub(super) fn guacamole_own_binding<'a>(
    bindings: &'a HashSet<(String, String)>,
    names: &BTreeSet<String>,
) -> Option<&'a (String, String)> {
    let own = |id: &str| {
        let id = id.to_lowercase();
        let machine = id.strip_prefix("mios@");
        machine.is_some_and(|machine| {
            let mut names = names.iter().map(|name| py::strip(name).to_lowercase());
            names.any(|name| !name.is_empty() && name == machine)
        })
    };
    let mut found = bindings.iter().filter(|(id, _)| own(id));
    found.next().filter(|_| found.next().is_none())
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

    fn table<T: serde::de::DeserializeOwned>(rows: Value) -> Vec<T> {
        serde_json::from_value(rows).unwrap()
    }

    #[test]
    fn the_own_desktop_is_one_connection_or_none() {
        let pair = |id: &str| (id.to_owned(), "mios".to_owned());
        let ids = [
            "mios@b550",
            "MIOS@X570",
            "gnome@b550",
            "mios@",
            "mios@two",
            "Mios@two",
        ];
        let bindings = HashSet::from(ids.map(pair));
        for (names, want) in [
            (&["b550"][..], Some("mios@b550")),
            (&[" B550 ", "", "b550"], Some("mios@b550")),
            (&["x570", "nobody"], Some("MIOS@X570")),
            (&["b550", "x570"], None),
            (&["two"], None),
            (&["55"], None),
            (&["", " "], None),
            (&[], None),
        ] {
            let names = names.iter().map(|name| name.to_string()).collect();
            let found = guacamole_own_binding(&bindings, &names);
            assert_eq!(found, want.map(pair).as_ref(), "{names:?}");
        }
    }

    #[test]
    fn only_this_machines_own_desktops_open_in_the_browser() {
        let stream = |raw: &str| {
            let cid = quote(&STANDARD.encode(raw));
            json!({"transport": "guacamole-browser", "browser": format!("https://b550/guacamole/#/client/{cid}")})
        };
        let good = stream("gnome@x570-dev\0c\0default");
        let page = "/portal/desktop?c=Z25vbWVAeDU3MC1kZXYAYwBkZWZhdWx0";
        let at = |url: &str| json!({"transport": "guacamole-browser", "browser": url});
        let allowed = HashSet::from([("gnome@x570-dev".to_owned(), "default".to_owned())]);
        // Whether the row stays, and the page that shows its stream.
        let rows = json! {[
            [good, true, page],
            [stream("gnome@x570-dev\0c\0postgresql"), false, "/portal/desktop?c=Z25vbWVAeDU3MC1kZXYAYwBwb3N0Z3Jlc3Fs"],
            [stream("gnome@x570-dev\0g\0default"), false, ""],
            [stream("gnome@x570\0c\0default"), false, "/portal/desktop?c=Z25vbWVAeDU3MABjAGRlZmF1bHQ%3D"],
            [stream("gnome@x570-dev\0c\0default\0extra"), false, ""],
            [{"transport": "rdp"}, true, ""], [{"transport": "rdp", "browser": good["browser"]}, true, ""],
            [at("https://h/guacamole/#/settings"), false, ""],
            [at("https://h/guacamole/#/client/bm90LWEtY2xpZW50"), false, ""],
            [at("https://[h/#/client/Z25vbWVAeDU3MC1kZXYAYwBkZWZhdWx0"), false, ""],
            [{"transport": "guacamole-browser"}, false, ""],
        ]};
        for (target, kept, href) in table::<(Value, bool, String)>(rows) {
            let got = guacamole_target_available(&target, &allowed);
            assert_eq!(got, kept, "{target}");
            assert_eq!(portal_desktop_href(&target), href, "{target}");
        }
        assert!(guacamole_target_available(
            &json!({"transport": "rdp"}),
            &HashSet::new()
        ));

        // Client ids decode as strictly as Python does it. The third has leftover bits in its last character.
        for cid in ["YQBjAGI=", "YQBjAGI", "YQBjAGJ="] {
            let want = Some(("a".into(), "b".into()));
            assert_eq!(client_binding(cid), want, "{cid}");
        }
        for cid in "YQBjAGI==|YQBjAGIAAAA=|YQBj AGI=|YQBjAGI=\n|A|".split('|') {
            assert_eq!(client_binding(cid), None, "{cid:?}");
        }

        let app = App::for_test("", &[]);
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("mios-guacamole");
        std::fs::create_dir(&folder).unwrap();
        let guacamole =
            |folder: &str, source: &str| json!({"runtime_dir": folder, "data_source": source});
        let own = guacamole("mios-guacamole", "default");
        let catalog = json!({"data_source": "default", "data": [{"id": "windows@x570"}, {"id": ""}, 3],
                             "unavailable": [{"id": "mios@x570"}]});
        let row = r#"{"data_source": "default", "data": [{"id": "a"}]}"#;
        let sized = |size: usize| format!("{row}{}", " ".repeat(size - row.len()));
        for (label, text, guacamole, want) in [
            ("no catalog", None, &own, None),
            (
                "its catalog",
                Some(catalog.to_string()),
                &own,
                Some("windows@x570"),
            ),
            ("no table", None, &json!("not a table"), None),
            (
                "a folder elsewhere",
                None,
                &guacamole("../mios-guacamole", "default"),
                None,
            ),
            (
                "another data source",
                None,
                &guacamole("mios-guacamole", "postgresql"),
                None,
            ),
            (
                "a byte order mark",
                Some(format!("\u{feff}{row}")),
                &own,
                Some("a"),
            ),
            ("the largest catalog", Some(sized(1 << 20)), &own, Some("a")),
            ("one byte more", Some(sized((1 << 20) + 1)), &own, None),
        ] {
            if let Some(text) = text {
                std::fs::write(folder.join("connections.json"), text).unwrap();
            }
            let merged = json!({"guacamole": guacamole});
            let got = guacamole_bindings(&app, &merged, root.path().to_str().unwrap());
            let want = want.map(|id| (id.to_owned(), "default".to_owned()));
            assert_eq!(got, HashSet::from_iter(want), "{label}");
        }

        let own = "https://mios-b550.tail1234.ts.net/#/@mios-b550/desktops";
        let changed: Vec<(usize, String, Value, String)> = table(json! {[
            [1, "online", true, own], [1, "dns_name", "mios-b550.example.net", ""],
            [1, "dns_name", "different.tail1234.ts.net", ""], [1, "self", true, ""], [1, "online", false, ""],
            [1, "os", "windows", ""], [0, "entry", "mios-live", ""], [0, "transport", "rdp", ""], [2, "probes", {}, ""],
        ]});
        for (at, key, value, want) in changed {
            let mut asked = [
                json!({"entry": "mios", "transport": "guacamole-browser"}),
                json!({"name": "mios-b550", "dns_name": "mios-b550.tail1234.ts.net.", "os": "linux", "online": true}),
                json!({"probes": {"tailnet": {"suffix": "tail1234.ts.net"}}}),
            ];
            asked[at][&key] = value;
            let [target, host, facts] = &asked;
            let got = private_browser_host_portal(target, host, facts);
            assert_eq!(got, want, "private desktop: {asked:?}");
        }

        let catalogue = json!({"roles": [{"id": "windows", "tailscale_os": ["windows"]},
            {"id": "dev", "tailscale_tag": "tag:mios-dev"}, {"id": "node", "default": true}]});
        let held = ["windows".to_owned(), "dev".to_owned()];
        for (host, want) in [
            (json!({"os": "Windows"}), &held[..1]),
            (json!({"os": "windows", "self": true}), &held),
            (json!({"os": "linux"}), &held),
        ] {
            let got = guacamole_target_roles(&catalogue, &host, &held);
            assert_eq!(got, want, "roles of {host}");
        }
    }
}
