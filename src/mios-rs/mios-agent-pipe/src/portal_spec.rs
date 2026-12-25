// AI-hint: The validated [portal.status] settings, the values a user tier may not move, and the display-text rules the Portal status view shares.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/portal_spec.py, src/mios-rs/mios-agent-pipe/src/portal_status.rs, src/mios-rs/miosd/src/portal_spec.rs, usr/share/mios/mios.toml
use crate::{
    app::App,
    kernel::config::{self, TierDirs},
};
use regex::Regex;
use serde_json::{Map, Value};
use std::{
    path::Path,
    sync::{Arc, LazyLock},
};

pub const SPEC_SCHEMA: &str = "mios.status.spec.v1";

/// The producer units whose cadence and time limit [portal.status] must respect.
const SPEC_TIMER: &str = "mios-podman-ps.timer";
const SPEC_SERVICE: &str = "mios-podman-ps.service";
/// [portal.status] keys a user tier never moves: every producer and reader must agree on them.
const PINNED: [&str; 3] = ["snapshot_dir", "repo_root", "index_dir"];

/// [portal.status] plus the relay budgets it reuses. The writer-only keys (`probe_timeout_s`,
/// `index_dir`) are validated by `cfg` but not kept.
#[derive(Clone, Debug, PartialEq)]
pub struct StatusConfig {
    pub snapshot_dir: String,
    pub repo_root: String,
    pub goal_state: String,
    pub goal_docs: String,
    pub refresh_s: u64,
    pub cache_s: u64,
    pub stale_after_s: u64,
    pub task_rows: usize,
    pub agent_rows: usize,
    pub request_timeout_s: u64,
    pub max_state_bytes: u64,
    pub max_agents: usize,
}

/// What `pin` puts back over a merged configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct Pins {
    /// [units] as the vendor tier declares it; null when it declares none.
    pub units: Value,
    /// snapshot_dir, repo_root and index_dir as vendor and host set them; null where unset.
    pub status: Map<String, Value>,
}

/// Seconds of a plain systemd time span ("15s", "2min") or an integer.
fn span(value: &Value) -> Option<i64> {
    static SPAN: LazyLock<Regex> = LazyLock::new(|| pattern(r"^([0-9]{1,6})\s*(s|sec|min|h)?$"));
    let Some(text) = value.as_str() else {
        return value.as_i64();
    };
    let found = SPAN.captures(text.trim())?;
    let unit = match found.get(2).map(|unit| unit.as_str()) {
        Some("min") => 60,
        Some("h") => 3600,
        _ => 1,
    };
    Some(found[1].parse::<i64>().ok()? * unit)
}

pub(crate) fn pattern(text: &str) -> Regex {
    Regex::new(text).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

/// None (fail closed) when a key is missing or out of range, or a cadence relation breaks: stale_after_s must exceed
/// both producer cadences, cache_s and the three request-path probes must fit inside one poll, and the writer's two
/// probes inside its unit's TimeoutStopSec.
pub fn cfg(doc: &Value) -> Option<StatusConfig> {
    let section = doc.get("portal")?.get("status")?;
    let relay = doc.get("mcp")?.get("agents")?;
    let whole = |table: &Value, key: &str, low: u64, high: u64| {
        let value = table.get(key)?.as_u64()?;
        (low..=high).contains(&value).then_some(value)
    };
    let text = |key: &str, accept: fn(&str) -> bool| {
        let value = section.get(key)?.as_str()?;
        accept(value).then(|| value.to_owned())
    };
    let absolute = |path: &str| Path::new(path).is_absolute();
    if section.get("index_dir").is_some_and(|dir| !dir.is_null()) {
        text("index_dir", absolute)?;
    }
    let config = StatusConfig {
        snapshot_dir: text("snapshot_dir", absolute)?,
        repo_root: text("repo_root", absolute)?,
        goal_state: text("goal_state", safe_rel)?,
        goal_docs: text("goal_docs", safe_rel)?,
        refresh_s: whole(section, "refresh_s", 1, 3600)?,
        cache_s: whole(section, "cache_s", 0, 3600)?,
        stale_after_s: whole(section, "stale_after_s", 1, 86400)?,
        task_rows: whole(section, "task_rows", 1, 64)? as usize,
        agent_rows: whole(section, "agent_rows", 1, 256)? as usize,
        request_timeout_s: whole(section, "request_timeout_s", 1, 60)?,
        max_state_bytes: whole(relay, "max_state_bytes", 1, 1 << 30)?,
        max_agents: whole(relay, "max_agents", 1, 1 << 16)? as usize,
    };
    let probe_timeout_s = whole(section, "probe_timeout_s", 1, 300)?;
    let units = doc.get("units")?;
    let observe = relay.get("observation")?.get("refresh_s")?.as_i64()?;
    let cadence = span(
        units
            .get(SPEC_TIMER)?
            .get("Timer")?
            .get("OnUnitActiveSec")?,
    )?;
    let budget = span(
        units
            .get(SPEC_SERVICE)?
            .get("Service")?
            .get("TimeoutStopSec")?,
    )?;
    let holds = config.stale_after_s as i64 > cadence.max(observe)
        && config.cache_s < config.refresh_s
        && 3 * config.request_timeout_s < config.refresh_s
        && 2 * (probe_timeout_s as i64) < budget;
    holds.then_some(config)
}

/// The pins half of `_file_layers`: [units] as the vendor tier declares it, because the booted units are rendered
/// from that, and the pinned keys as vendor and host set them. Reads the configuration files, so call it off the
/// async threads.
pub fn pins(app: &Arc<App>) -> Pins {
    match app.test_toml() {
        Some(doc) => pins_of(doc.get("units"), doc),
        None => file_pins(&TierDirs::of(app)),
    }
}

fn file_pins(tiers: &TierDirs) -> Pins {
    let paths = tiers.layer_paths();
    let next = |from: usize, file: &Path| {
        let rest = paths.iter().skip(from);
        from + rest.take_while(|path| *path != file).count()
    };
    let host = next(1, &tiers.host);
    let user = next(host + 1, &tiers.user);
    let mut doc = config::merge_layers(paths[..host].to_vec());
    let units = doc.get("units").cloned();
    for path in &paths[host..user.min(paths.len())] {
        if let Ok(Some(layer)) = config::read_layer(path) {
            config::deep_merge(&mut doc, layer);
        }
    }
    pins_of(units.as_ref(), &doc)
}

fn pins_of(units: Option<&Value>, doc: &Value) -> Pins {
    let status = &doc["portal"]["status"];
    Pins {
        units: units.cloned().unwrap_or_default(),
        status: PINNED
            .map(|key| (key.to_owned(), status[key].clone()))
            .into_iter()
            .collect(),
    }
}

/// A copy of `doc` with the pinned values in place.
pub fn pin(doc: &Value, pins: &Pins) -> Value {
    let table = |value: Option<&Value>| {
        value
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    let mut doc = table(Some(doc));
    let mut portal = table(doc.get("portal"));
    let mut status = table(portal.get("status"));
    status.extend(pins.status.clone());
    portal.insert("status".into(), status.into());
    doc.insert("units".into(), pins.units.clone());
    doc.insert("portal".into(), portal.into());
    doc.into()
}

/// Display text: control and bidi characters stripped, home paths folded to ~, at most `limit`
/// characters (the Python default is 160); empty for anything but a string.
pub fn text(value: &Value, limit: usize) -> String {
    static HIDDEN: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"[\x00-\x1f\x7f-\x{9f}\x{200b}-\x{200f}\x{202a}-\x{202e}\x{2066}-\x{2069}]")
    });
    static HOME: LazyLock<Regex> = LazyLock::new(|| pattern(r"/(?:var/)?home/[^/\s]+"));
    let shown = HIDDEN.replace_all(value.as_str().unwrap_or_default(), "");
    let shown = HOME.replace_all(&shown, "~");
    crate::py::head(shown.trim(), limit).to_owned()
}

/// `text`, with None for empty.
pub fn opt(value: &Value, limit: usize) -> Option<String> {
    Some(text(value, limit)).filter(|t| !t.is_empty())
}

/// A non-empty relative path with no `..` part.
pub fn safe_rel(rel: &str) -> bool {
    !rel.is_empty() && !rel.starts_with('/') && !rel.split(['/', '\\']).any(|part| part == "..")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// The shipped values, cut to the tables this view reads.
    pub(crate) const VENDOR: &str = r#"
[meta]
mios_version = "9.8.7"
[portal.status]
snapshot_dir = "/run/mios/status"
repo_root = "/"
goal_state = ".devloop/goal_state.json"
goal_docs = ".devloop/GOALS*.md"
refresh_s = 15
cache_s = 10
stale_after_s = 120
task_rows = 8
agent_rows = 12
probe_timeout_s = 20
index_dir = "/run/mios/status-index"
request_timeout_s = 4
[mcp.agents]
max_state_bytes = 4194304
max_agents = 128
[mcp.agents.observation]
refresh_s = 15
[units."mios-podman-ps.timer".Timer]
OnUnitActiveSec = "15s"
[units."mios-podman-ps.service".Service]
TimeoutStopSec = "60s"
"#;

    pub(crate) fn vendor() -> Value {
        crate::py::from_toml(&toml::from_str(VENDOR).unwrap())
    }

    #[test]
    fn a_broken_cadence_or_range_fails_closed() {
        assert_eq!(cfg(&vendor()).unwrap().request_timeout_s, 4);
        let cases = [
            ("/portal/status/cache_s", json!(14), true),
            ("/portal/status/probe_timeout_s", json!(29), true),
            ("/portal/status/stale_after_s", json!(16), true),
            ("/portal/status/index_dir", Value::Null, true),
            ("/portal/status/stale_after_s", json!(15), false),
            ("/portal/status/probe_timeout_s", json!(30), false),
            ("/portal/status/request_timeout_s", json!(5), false),
            ("/portal/status/cache_s", json!(15), false),
            ("/portal/status/refresh_s", json!(0), false),
            ("/portal/status/refresh_s", json!(15.0), false),
            ("/portal/status/refresh_s", json!(true), false),
            ("/portal/status/agent_rows", json!(257), false),
            ("/portal/status/index_dir", json!("relative"), false),
            ("/portal/status/snapshot_dir", json!("run"), false),
            ("/portal/status/goal_state", json!("a/../../etc"), false),
            ("/portal/status/goal_docs", json!("/etc/*"), false),
            ("/mcp/agents/max_agents", json!(0), false),
            ("/mcp/agents/observation/refresh_s", json!(600), false),
            (
                "/units/mios-podman-ps.timer/Timer/OnUnitActiveSec",
                json!("5min"),
                false,
            ),
            (
                "/units/mios-podman-ps.timer/Timer/OnUnitActiveSec",
                json!(119),
                true,
            ),
            (
                "/units/mios-podman-ps.service/Service/TimeoutStopSec",
                json!("1min 30s"),
                false,
            ),
            ("/units/mios-podman-ps.service", Value::Null, false),
        ];
        for (at, value, holds) in cases {
            let mut doc = vendor();
            *doc.pointer_mut(at).unwrap() = value.clone();
            assert_eq!(cfg(&doc).is_some(), holds, "{at} = {value}");
        }
    }

    #[test]
    fn a_person_cannot_move_the_pinned_values() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::write(at("vendor.toml"), VENDOR).unwrap();
        for tier in ["v.d", "h.d", "u.d"] {
            std::fs::create_dir(at(tier)).unwrap();
        }
        let timeout = |s: &str| {
            format!("[units.\"mios-podman-ps.service\".Service]\nTimeoutStopSec = \"{s}\"\n")
        };
        std::fs::write(at("v.d/10.toml"), timeout("50s")).unwrap();
        std::fs::write(
            at("host.toml"),
            format!(
                "[portal.status]\nsnapshot_dir = \"/host/one\"\n{}",
                timeout("70s")
            ),
        )
        .unwrap();
        std::fs::write(
            at("h.d/10.toml"),
            "[portal.status]\nsnapshot_dir = \"/host/two\"\nrepo_root = \"\"\n",
        )
        .unwrap();
        let user = format!("[portal.status]\nsnapshot_dir = \"/user\"\nrepo_root = \"/user\"\nprobe_timeout_s = 100\n{}", timeout("600s"));
        std::fs::write(at("user.toml"), user).unwrap();
        let tiers = TierDirs {
            vendor: at("vendor.toml"),
            vendor_d: at("v.d"),
            host: at("host.toml"),
            host_d: at("h.d"),
            user: at("user.toml"),
            user_d: at("u.d"),
        };
        let raw = config::merge_layers(tiers.layer_paths());
        assert!(
            cfg(&raw).is_some(),
            "unpinned, the person's 600s would be accepted"
        );
        let doc = pin(&raw, &file_pins(&tiers));
        let status = &doc["portal"]["status"];
        assert_eq!(status["snapshot_dir"], "/host/two");
        assert_eq!(status["repo_root"], "/");
        assert_eq!(status["index_dir"], "/run/mios/status-index");
        assert_eq!(status["probe_timeout_s"], 100);
        assert_eq!(
            doc["units"]["mios-podman-ps.service"]["Service"]["TimeoutStopSec"],
            "50s"
        );
        assert_eq!(cfg(&doc), None);
        assert_eq!(
            pin(
                &json!({"portal": 1}),
                &file_pins(&TierDirs {
                    vendor: at("none"),
                    vendor_d: at("none"),
                    host: at("none"),
                    host_d: at("none"),
                    user: at("none"),
                    user_d: at("none")
                })
            ),
            json!({"portal": {"status": {"snapshot_dir": null, "repo_root": null, "index_dir": null}}, "units": null})
        );
    }

    #[test]
    fn text_shows_no_control_characters_or_home_names() {
        let shown = |text: &str, limit| super::text(&json!(text), limit);
        assert_eq!(
            shown(" a\u{202e}b\u{0}\u{9f}\n /var/home/me/x /home/you ", 160),
            "ab ~/x ~"
        );
        assert_eq!(shown("/ho\u{200b}me/me/x", 160), "~/x");
        assert_eq!(shown("ééé", 2), "éé");
        assert_eq!(super::text(&json!(5), 9), "");
        assert_eq!(opt(&json!(" \t"), 9), None);
        assert!(
            safe_rel("a/b")
                && !safe_rel("/a")
                && !safe_rel("a/../b")
                && !safe_rel("a\\..")
                && !safe_rel("")
        );
    }
}
