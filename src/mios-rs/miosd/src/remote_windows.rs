// AI-hint: miosd placement for remote displays ([desktop.remote_windows]): an app started from a dock or the app menu opens on that dock's display, and the windows of a remote display go to the main display when its client disconnects and back to it when the client reconnects.
// AI-related: usr/share/mios/mios.toml, src/mios-rs/miosd/src/placement.rs, usr/share/mios/quickshell/DockLamp.qml, usr/share/mios/quickshell/AppLaunch.qml, usr/share/doc/mios/remote-desktop.md
//! Windows of remote displays.
//!
//! A remote display is a Hyprland output whose name starts with one of `[desktop.mobile].remote_name_prefixes` (the
//! RDP display of the live session, `HEADLESS-MIOS-RDP`, and the display of a desktop of one's own, `HEADLESS-MIOS`).
//!
//! - **Opening.** The dock and the app menu write every launch with the display they were used on into the dock's
//!   launch record (`$XDG_RUNTIME_DIR/<launch_file>`, DockLamp.recordLaunch). A new window of that app, mapped within
//!   `launch_match_ms`, is moved to that display when it opened on another one. Hyprland opens a window on the focused
//!   display, and the focus is where the last pointer was: the person at the machine's screen or the one connected.
//! - **Belonging.** A window that is on a remote display (opened there, moved there by its launch, or moved there by
//!   the person) belongs to it. Moved by the person to a local display while the remote one is there, it does not
//!   any more.
//! - **Away.** When a remote display goes (the client disconnected and the server removed it), its windows move to the
//!   main display: `[desktop.hyprland.monitors.<name>].primary`, else the local display at 0,0, else the first one.
//!   They still belong to the remote display.
//! - **Back.** When a display of that name comes again within `return_within_min` of going (wall clock, kept across
//!   restarts of this service), its windows return to it after `return_settle_ms` (the server sets its size and
//!   workspace first). Later than that, they stay where they are and belong to the display they are on.
//!
//! A desktop of one's own has one display, which is never removed (it is switched off while nobody watches), so its
//! windows wait on it. Windows on a special workspace (the minimized ones) are left to the dock lamp.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use serde_json::{json, Value as Json};
use toml::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub enabled: bool,
    pub prefixes: Vec<String>,
    pub primary: Option<String>,
    pub launch_match: Duration,
    pub return_settle: Duration,
    /// A display that comes again later than this after it went gets no windows back.
    pub return_within: Duration,
    pub launch_file: String,
    pub state_file: String,
}

const CTX: &str = "desktop.remote_windows";

fn file_name(t: &Value, key: &str) -> Result<String, String> {
    t.get(key)
        .and_then(Value::as_str)
        .filter(|s| {
            !s.is_empty()
                && *s != "."
                && *s != ".."
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        })
        .map(str::to_owned)
        .ok_or_else(|| {
            format!("{CTX}.{key} must be a file name in $XDG_RUNTIME_DIR ([A-Za-z0-9._-])")
        })
}

impl Config {
    /// None without a `[desktop.remote_windows]` table.
    pub fn from_ssot(doc: &Value) -> Result<Option<Self>, String> {
        let Some(t) = doc.get("desktop").and_then(|d| d.get("remote_windows")) else {
            return Ok(None);
        };
        if !t.is_table() {
            return Err(format!("{CTX} must be a table"));
        }
        let enabled = t
            .get("enabled")
            .and_then(Value::as_bool)
            .ok_or(format!("{CTX}.enabled must be a boolean"))?;
        let ms = |key: &str, hi: i64| {
            t.get(key)
                .and_then(Value::as_integer)
                .filter(|v| (0..=hi).contains(v))
                .map(|v| Duration::from_millis(v as u64))
                .ok_or(format!("{CTX}.{key} must be 0..{hi} ms"))
        };
        let prefixes: Vec<String> = doc
            .get("desktop")
            .and_then(|d| d.get("mobile"))
            .and_then(|m| m.get("remote_name_prefixes"))
            .and_then(Value::as_array)
            .ok_or("desktop.mobile.remote_name_prefixes must list the names of remote displays")?
            .iter()
            .map(|p| p.as_str().filter(|s| !s.is_empty()).map(str::to_owned))
            .collect::<Option<_>>()
            .ok_or("desktop.mobile.remote_name_prefixes entries must be nonempty strings")?;
        let mut primary: Vec<String> = doc
            .get("desktop")
            .and_then(|d| d.get("hyprland"))
            .and_then(|h| h.get("monitors"))
            .and_then(Value::as_table)
            .map(|m| {
                m.iter()
                    .filter(|(_, v)| v.get("primary").and_then(Value::as_bool) == Some(true))
                    .map(|(k, _)| k.clone())
                    .collect()
            })
            .unwrap_or_default();
        primary.sort();
        Ok(Some(Config {
            enabled,
            prefixes,
            primary: primary.into_iter().next(),
            launch_match: ms("launch_match_ms", 600_000)?,
            return_settle: ms("return_settle_ms", 60_000)?,
            launch_file: file_name(t, "launch_file")?,
            state_file: file_name(t, "state_file")?,
            return_within: t
                .get("return_within_min")
                .and_then(Value::as_integer)
                .filter(|v| (1..=525_600).contains(v))
                .map(|v| Duration::from_secs(v as u64 * 60))
                .ok_or(format!("{CTX}.return_within_min must be 1..525600 minutes"))?,
        }))
    }

    pub fn is_remote(&self, output: &str) -> bool {
        self.prefixes.iter().any(|p| output.starts_with(p.as_str()))
    }
}

/// One display as `j/monitors` reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    pub id: i64,
    pub name: String,
    pub x: i64,
    pub y: i64,
    pub disabled: bool,
}

pub fn monitors(v: &Json) -> Vec<Monitor> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            Some(Monitor {
                id: m.get("id")?.as_i64()?,
                name: m.get("name")?.as_str()?.to_owned(),
                x: m.get("x").and_then(Json::as_i64).unwrap_or(0),
                y: m.get("y").and_then(Json::as_i64).unwrap_or(0),
                disabled: m.get("disabled").and_then(Json::as_bool).unwrap_or(false),
            })
        })
        .collect()
}

/// One window as `j/clients` reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct Client {
    pub address: String,
    pub monitor: i64,
    pub workspace: String,
    pub class: String,
    pub initial_class: String,
}

pub fn clients(v: &Json) -> Vec<Client> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let s = |k: &str| c.get(k).and_then(Json::as_str).unwrap_or("").to_owned();
            Some(Client {
                address: c.get("address")?.as_str()?.to_owned(),
                monitor: c.get("monitor").and_then(Json::as_i64).unwrap_or(-1),
                workspace: c
                    .pointer("/workspace/name")
                    .and_then(Json::as_str)
                    .unwrap_or("")
                    .to_owned(),
                class: s("class"),
                initial_class: s("initialClass"),
            })
        })
        .collect()
}

/// One launch of the dock's launch record (DockLamp.recordLaunch).
#[derive(Clone, Debug, PartialEq)]
pub struct Launch {
    pub id: String,
    pub time_ms: f64,
    pub output: String,
    pub keys: Vec<String>,
}

pub fn launches(text: &str) -> Vec<Launch> {
    let Ok(v) = serde_json::from_str::<Json>(text) else {
        return Vec::new();
    };
    v.get("pending")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let mut keys: Vec<String> = p
                .get("classes")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .filter_map(Json::as_str)
                .chain(p.get("app_id").and_then(Json::as_str))
                .map(str::to_lowercase)
                .filter(|k| !k.is_empty())
                .collect();
            keys.sort_unstable();
            keys.dedup();
            Some(Launch {
                id: p.get("id")?.as_str()?.to_owned(),
                time_ms: p.get("time_ms")?.as_f64()?,
                output: p
                    .get("output")
                    .and_then(Json::as_str)
                    .unwrap_or("")
                    .to_owned(),
                keys,
            })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Move {
    pub address: String,
    pub output: String,
}

impl Move {
    /// To the active workspace of that display; the focus stays where the person is.
    pub fn lua(&self) -> String {
        format!(
            "hl.dispatch(hl.dsp.window.move({{monitor = {}, window = {}, follow = false}}))",
            crate::placement::lua_str(&self.output),
            crate::placement::lua_str(&format!("address:{}", self.address))
        )
    }
}

fn enabled_named<'a>(mons: &'a [Monitor], name: &str) -> Option<&'a Monitor> {
    mons.iter().find(|m| m.name == name && !m.disabled)
}

/// The display windows of a remote display wait on: the primary local one, else the local one at 0,0, else the
/// local one with the lowest id. None without an enabled local display.
pub fn main_display<'a>(cfg: &Config, mons: &'a [Monitor]) -> Option<&'a Monitor> {
    let local: Vec<&Monitor> = mons
        .iter()
        .filter(|m| !m.disabled && !cfg.is_remote(&m.name))
        .collect();
    cfg.primary
        .as_deref()
        .and_then(|p| local.iter().find(|m| m.name == p))
        .or_else(|| local.iter().find(|m| (m.x, m.y) == (0, 0)))
        .or_else(|| local.iter().min_by_key(|m| m.id))
        .copied()
}

fn name_of(mons: &[Monitor], id: i64) -> Option<&str> {
    mons.iter().find(|m| m.id == id).map(|m| m.name.as_str())
}

fn special(c: &Client) -> bool {
    c.workspace.starts_with("special")
}

/// What belongs where, and what is to be done when.
#[derive(Debug, Default)]
pub struct Homes {
    /// Window address -> the remote display it belongs to.
    pub home: BTreeMap<String, String>,
    /// Displays that came back, and when their windows return.
    returns: Vec<(String, Instant)>,
    /// Until then, a window seen on another display after a display came or went does not change where it belongs.
    quiet_until: Option<Instant>,
    /// Remote displays that went, and when (wall clock, ms since the epoch): kept across restarts of this service.
    pub gone: BTreeMap<String, u64>,
    consumed: VecDeque<String>,
}

impl Homes {
    pub fn has_due(&self) -> bool {
        !self.returns.is_empty()
    }

    fn quiet(&self, now: Instant) -> bool {
        self.quiet_until.is_some_and(|q| now < q)
    }

    /// A window was mapped. `now_ms`: wall clock in ms since the epoch (the launch record's clock).
    pub fn opened(
        &mut self,
        cfg: &Config,
        c: &Client,
        mons: &[Monitor],
        pending: &[Launch],
        now_ms: f64,
    ) -> Option<Move> {
        let on = name_of(mons, c.monitor)?.to_owned();
        let (cls, init) = (c.class.to_lowercase(), c.initial_class.to_lowercase());
        let hit = pending.iter().find(|l| {
            let age = now_ms - l.time_ms;
            (-2000.0..=cfg.launch_match.as_millis() as f64).contains(&age)
                && !self.consumed.contains(&l.id)
                && l.keys
                    .iter()
                    .any(|k| (!cls.is_empty() && *k == cls) || (!init.is_empty() && *k == init))
        });
        let mut target = on.clone();
        if let Some(l) = hit {
            self.consumed.push_back(l.id.clone());
            while self.consumed.len() > 256 {
                self.consumed.pop_front();
            }
            if enabled_named(mons, &l.output).is_some() {
                target = l.output.clone();
            }
        }
        if cfg.is_remote(&target) && !special(c) {
            self.home.insert(c.address.clone(), target.clone());
        }
        (target != on && !special(c)).then(|| Move {
            address: c.address.clone(),
            output: target,
        })
    }

    /// A window changed workspace (or display). Moved by the person to another display while its remote display is
    /// there, it belongs to the display it is on now.
    pub fn moved(&mut self, cfg: &Config, c: &Client, mons: &[Monitor], now: Instant) {
        if special(c) || self.quiet(now) {
            return;
        }
        let Some(on) = name_of(mons, c.monitor) else {
            return;
        };
        match self.home.get(&c.address) {
            Some(home) if home == on => {}
            Some(home) if enabled_named(mons, home).is_none() => {} // away: it still belongs there
            // back, and its return not done yet (the quiet time may end a poll before the return runs)
            Some(home) if self.returns.iter().any(|(o, _)| o == home) => {}
            _ if cfg.is_remote(on) => {
                self.home.insert(c.address.clone(), on.to_owned());
            }
            _ => {
                self.home.remove(&c.address);
            }
        }
    }

    /// Every window: the ones on a remote display belong to it; closed windows are forgotten.
    pub fn adopt(&mut self, cfg: &Config, all: &[Client], mons: &[Monitor]) {
        self.home.retain(|a, _| all.iter().any(|c| c.address == *a));
        for c in all {
            if let Some(on) = name_of(mons, c.monitor) {
                if cfg.is_remote(on) && !special(c) && enabled_named(mons, on).is_some() {
                    self.home.insert(c.address.clone(), on.to_owned());
                }
            }
        }
    }

    pub fn closed(&mut self, address: &str) {
        self.home.remove(address);
    }

    /// A display went (`mons` and `all` as they are after it). Its windows go to the main display. `wall_ms`: the
    /// wall clock in ms since the epoch.
    pub fn removed(
        &mut self,
        cfg: &Config,
        output: &str,
        mons: &[Monitor],
        all: &[Client],
        now: Instant,
        wall_ms: u64,
    ) -> Vec<Move> {
        if !cfg.is_remote(output) {
            return Vec::new();
        }
        self.gone.insert(output.to_owned(), wall_ms);
        self.quiet_until = Some(now + cfg.return_settle);
        self.returns.retain(|(o, _)| o != output);
        let Some(main) = main_display(cfg, mons) else {
            return Vec::new();
        };
        all.iter()
            .filter(|c| self.home.get(&c.address).is_some_and(|h| h == output) && !special(c))
            .filter(|c| name_of(mons, c.monitor) != Some(main.name.as_str()))
            .map(|c| Move {
                address: c.address.clone(),
                output: main.name.clone(),
            })
            .collect()
    }

    /// A display came. When windows belong to it, they return after `return_settle`, provided it went no longer
    /// than `return_within` ago; otherwise they stay where they are and no longer belong to it.
    pub fn added(&mut self, cfg: &Config, output: &str, now: Instant, wall_ms: u64) {
        if !cfg.is_remote(output) {
            return;
        }
        self.quiet_until = Some(now + cfg.return_settle);
        self.returns.retain(|(o, _)| o != output);
        if let Some(went) = self.gone.remove(output) {
            if wall_ms.saturating_sub(went) > cfg.return_within.as_millis() as u64 {
                self.home.retain(|_, h| h != output);
            }
        }
        if self.home.values().any(|h| h == output) {
            self.returns
                .push((output.to_owned(), now + cfg.return_settle));
        }
    }

    /// The returns that are due: every window that belongs to a display that is there again goes back to it.
    pub fn due(&mut self, mons: &[Monitor], all: &[Client], now: Instant) -> Vec<Move> {
        let (ready, later): (Vec<_>, Vec<_>) =
            self.returns.drain(..).partition(|(_, at)| now >= *at);
        self.returns = later;
        let mut out = Vec::new();
        for (output, _) in ready {
            if enabled_named(mons, &output).is_none() {
                continue;
            }
            out.extend(
                all.iter()
                    .filter(|c| self.home.get(&c.address) == Some(&output) && !special(c))
                    .filter(|c| name_of(mons, c.monitor) != Some(output.as_str()))
                    .map(|c| Move {
                        address: c.address.clone(),
                        output: output.clone(),
                    }),
            );
        }
        out
    }

    /// What survives a restart of miosd placement (not of the compositor: addresses belong to one instance).
    pub fn to_json(&self, instance: &str) -> Json {
        json!({"version": 1, "instance": instance, "home": self.home, "gone": self.gone})
    }

    pub fn from_json(v: &Json, instance: &str) -> Self {
        let mut h = Homes::default();
        if v.get("version").and_then(Json::as_i64) == Some(1)
            && v.get("instance").and_then(Json::as_str) == Some(instance)
        {
            for (a, o) in v
                .get("home")
                .and_then(Json::as_object)
                .into_iter()
                .flatten()
            {
                if let Some(o) = o.as_str() {
                    h.home.insert(a.clone(), o.to_owned());
                }
            }
            for (o, t) in v
                .get("gone")
                .and_then(Json::as_object)
                .into_iter()
                .flatten()
            {
                if let Some(t) = t.as_u64() {
                    h.gone.insert(o.clone(), t);
                }
            }
        }
        h
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const RDP: &str = "HEADLESS-MIOS-RDP";

    fn cfg() -> Config {
        let doc: Value = toml::from_str(
            r#"
[desktop.mobile]
remote_name_prefixes = ["HEADLESS-"]
[desktop.hyprland.monitors.DP-2]
primary = true
[desktop.remote_windows]
enabled = true
launch_match_ms = 30000
return_settle_ms = 1500
return_within_min = 1440
launch_file = "mios-lamp-launch.json"
state_file = "mios-remote-windows.json"
"#,
        )
        .unwrap();
        Config::from_ssot(&doc).unwrap().unwrap()
    }

    fn mon(id: i64, name: &str, x: i64) -> Monitor {
        Monitor {
            id,
            name: name.into(),
            x,
            y: 0,
            disabled: false,
        }
    }

    /// The machine's two screens and, when connected, the RDP display.
    fn screens(rdp: bool) -> Vec<Monitor> {
        let mut m = vec![mon(0, "DP-1", 0), mon(1, "DP-2", 1920)];
        if rdp {
            m.push(mon(2, RDP, 0));
        }
        m
    }

    fn win(a: &str, monitor: i64, class: &str) -> Client {
        Client {
            address: a.into(),
            monitor,
            workspace: "1".into(),
            class: class.into(),
            initial_class: class.into(),
        }
    }

    fn launch(id: &str, t: f64, output: &str, keys: &[&str]) -> Launch {
        Launch {
            id: id.into(),
            time_ms: t,
            output: output.into(),
            keys: keys.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn the_settings_come_from_the_ssot_and_the_table_is_optional() {
        let c = cfg();
        assert_eq!(c.primary.as_deref(), Some("DP-2"));
        assert!(c.is_remote(RDP) && c.is_remote("HEADLESS-MIOS") && !c.is_remote("DP-1"));
        assert_eq!(c.launch_match, Duration::from_secs(30));
        assert_eq!(
            Config::from_ssot(&toml::from_str("[desktop]\n").unwrap()).unwrap(),
            None
        );
        let bad: Value = toml::from_str("[desktop.mobile]\nremote_name_prefixes = [\"HEADLESS-\"]\n[desktop.remote_windows]\nenabled = true\nlaunch_match_ms = 1\nreturn_settle_ms = 1\nlaunch_file = \"../x\"\nstate_file = \"s\"\n").unwrap();
        assert!(Config::from_ssot(&bad).unwrap_err().contains("launch_file"));
    }

    #[test]
    fn the_dock_record_is_read_as_the_lamp_reads_it() {
        let text = r#"{"version":1,"pending":[{"id":"1-1-firefox","time_ms":1000,"app_id":"firefox","desktop_id":"firefox.desktop","classes":["firefox","Firefox"],"output":"HEADLESS-MIOS-RDP","rect":[0,0,48,48]}]}"#;
        let l = launches(text);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].output, RDP);
        assert!(l[0].keys.contains(&"firefox".to_string()));
        assert!(launches("not json").is_empty());
    }

    #[test]
    fn an_app_started_from_the_remote_dock_opens_on_the_remote_display() {
        let (c, mons) = (cfg(), screens(true));
        let mut h = Homes::default();
        // Hyprland mapped it on the focused display: the machine's screen, where somebody moved the mouse.
        let w = win("0xa", 1, "org.gnome.Nautilus");
        let m = h.opened(
            &c,
            &w,
            &mons,
            &[launch(
                "l1",
                10_000.0,
                RDP,
                &["org.gnome.nautilus", "nautilus"],
            )],
            12_000.0,
        );
        assert_eq!(
            m,
            Some(Move {
                address: "0xa".into(),
                output: RDP.into()
            })
        );
        assert_eq!(h.home.get("0xa").map(String::as_str), Some(RDP));
        assert!(m
            .unwrap()
            .lua()
            .contains("monitor = 'HEADLESS-MIOS-RDP', window = 'address:0xa', follow = false"));
        // One launch, one window: the second window of the app opens where Hyprland puts it.
        assert_eq!(
            h.opened(
                &c,
                &win("0xb", 1, "org.gnome.Nautilus"),
                &mons,
                &[launch("l1", 10_000.0, RDP, &["org.gnome.nautilus"])],
                12_100.0
            ),
            None
        );
        assert!(!h.home.contains_key("0xb"));
    }

    #[test]
    fn an_app_started_from_the_screen_dock_opens_on_the_screen() {
        let (c, mons) = (cfg(), screens(true));
        let mut h = Homes::default();
        let m = h.opened(
            &c,
            &win("0xa", 2, "foot"),
            &mons,
            &[launch("l1", 0.0, "DP-1", &["foot"])],
            500.0,
        );
        assert_eq!(
            m,
            Some(Move {
                address: "0xa".into(),
                output: "DP-1".into()
            })
        );
        assert!(h.home.is_empty());
    }

    #[test]
    fn a_window_without_a_launch_belongs_where_it_opened() {
        let (c, mons) = (cfg(), screens(true));
        let mut h = Homes::default();
        // Started by MiOS AI or a terminal while the remote client had the focus.
        assert_eq!(h.opened(&c, &win("0xa", 2, "foot"), &mons, &[], 0.0), None);
        assert_eq!(h.home.get("0xa").map(String::as_str), Some(RDP));
        // Stale, foreign, or for a display that is gone: no move.
        let old = [launch("o", 0.0, RDP, &["foot"])];
        assert_eq!(
            h.opened(&c, &win("0xb", 0, "foot"), &mons, &old, 31_000.0),
            None
        );
        let gone = [launch("g", 0.0, "HEADLESS-MIOS-RDP-2", &["foot"])];
        assert_eq!(
            h.opened(&c, &win("0xc", 0, "foot"), &mons, &gone, 10.0),
            None
        );
        let other = [launch("x", 0.0, RDP, &["firefox"])];
        assert_eq!(
            h.opened(&c, &win("0xd", 0, "foot"), &mons, &other, 10.0),
            None
        );
        assert_eq!(h.home.len(), 1);
    }

    #[test]
    fn windows_go_to_the_main_display_on_disconnect_and_come_back_on_reconnect() {
        let c = cfg();
        let t0 = Instant::now();
        let mut h = Homes::default();
        let _ = h.opened(&c, &win("0xa", 2, "foot"), &screens(true), &[], 0.0);
        let _ = h.opened(&c, &win("0xb", 2, "nautilus"), &screens(true), &[], 0.0);
        let _ = h.opened(&c, &win("0xc", 0, "steam"), &screens(true), &[], 0.0);
        // The server removed the display: Hyprland put its workspace on DP-1, a hidden one.
        let after = vec![
            win("0xa", 0, "foot"),
            win("0xb", 0, "nautilus"),
            win("0xc", 0, "steam"),
        ];
        let away = h.removed(&c, RDP, &screens(false), &after, t0, 0);
        let to: Vec<_> = away
            .iter()
            .map(|m| (m.address.as_str(), m.output.as_str()))
            .collect();
        assert_eq!(
            to,
            [("0xa", "DP-2"), ("0xb", "DP-2")],
            "to the primary display, the screen's own window stays"
        );
        // Our own moves (and the person's, while it is away) do not change where they belong.
        let moved = vec![
            win("0xa", 1, "foot"),
            win("0xb", 0, "nautilus"),
            win("0xc", 0, "steam"),
        ];
        h.moved(&c, &moved[0], &screens(false), t0 + Duration::from_secs(5));
        h.moved(&c, &moved[1], &screens(false), t0 + Duration::from_secs(5));
        assert_eq!(h.home.len(), 2);
        // The client connects again: the server adds the display, sets its size and workspace, then they return.
        let t1 = t0 + Duration::from_secs(60);
        h.added(&c, RDP, t1, 60_000);
        assert!(h.has_due());
        assert!(
            h.due(&screens(true), &moved, t1 + Duration::from_millis(100))
                .is_empty(),
            "not before the settle time"
        );
        let back = h.due(&screens(true), &moved, t1 + Duration::from_secs(2));
        let to: Vec<_> = back
            .iter()
            .map(|m| (m.address.as_str(), m.output.as_str()))
            .collect();
        assert_eq!(to, [("0xa", RDP), ("0xb", RDP)]);
        assert!(!h.has_due());
    }

    #[test]
    fn windows_come_back_only_to_a_display_that_returns_within_the_set_time() {
        let c = cfg();
        assert_eq!(c.return_within, Duration::from_secs(24 * 3600));
        let day = 24 * 3600 * 1000;
        let t0 = Instant::now();
        let after = [win("0xa", 0, "foot")];
        // Back within 24 hours: the window returns.
        let mut h = Homes::default();
        let _ = h.opened(&c, &win("0xa", 2, "foot"), &screens(true), &[], 0.0);
        let _ = h.removed(&c, RDP, &screens(false), &after, t0, 1_000);
        h.added(&c, RDP, t0, 1_000 + day);
        assert!(h.has_due());
        assert_eq!(
            h.due(&screens(true), &after, t0 + Duration::from_secs(2))
                .len(),
            1
        );
        // Back a minute later than that: it stays on the main display and no longer belongs to the remote one.
        let mut h = Homes::default();
        let _ = h.opened(&c, &win("0xa", 2, "foot"), &screens(true), &[], 0.0);
        let _ = h.removed(&c, RDP, &screens(false), &after, t0, 1_000);
        h.added(&c, RDP, t0, 1_000 + day + 60_000);
        assert!(!h.has_due());
        assert!(h
            .due(&screens(true), &after, t0 + Duration::from_secs(2))
            .is_empty());
        assert!(h.home.is_empty());
        // When it went survives a restart of the service, so the time counts across it.
        let mut h = Homes::default();
        let _ = h.opened(&c, &win("0xa", 2, "foot"), &screens(true), &[], 0.0);
        let _ = h.removed(&c, RDP, &screens(false), &after, t0, 1_000);
        let mut h = Homes::from_json(&h.to_json("sig-1"), "sig-1");
        assert_eq!(h.gone.get(RDP), Some(&1_000));
        h.added(&c, RDP, t0, 1_000 + 2 * day);
        assert!(!h.has_due() && h.home.is_empty());
        // The time is a setting of its own.
        let mut doc: Value = toml::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../../usr/share/mios/mios.toml"),
            )
            .unwrap(),
        )
        .unwrap();
        doc["desktop"]["remote_windows"]
            .as_table_mut()
            .unwrap()
            .remove("return_within_min");
        assert!(Config::from_ssot(&doc)
            .unwrap_err()
            .contains("return_within_min"));
    }

    #[test]
    fn a_move_seen_after_the_quiet_time_but_before_the_return_keeps_the_window_home() {
        let c = cfg();
        let t0 = Instant::now();
        let mut h = Homes::default();
        let _ = h.opened(&c, &win("0xa", 2, "foot"), &screens(true), &[], 0.0);
        let _ = h.removed(&c, RDP, &screens(false), &[win("0xa", 0, "foot")], t0, 0);
        let t1 = t0 + Duration::from_secs(60);
        h.added(&c, RDP, t1, 60_000);
        // quiet is over, the tick that returns it has not run yet
        h.moved(
            &c,
            &win("0xa", 1, "foot"),
            &screens(true),
            t1 + c.return_settle,
        );
        assert_eq!(h.home.get("0xa").map(String::as_str), Some(RDP));
        let back = h.due(
            &screens(true),
            &[win("0xa", 1, "foot")],
            t1 + c.return_settle,
        );
        assert_eq!(back.len(), 1);
    }

    #[test]
    fn a_display_that_left_again_before_the_return_returns_nothing() {
        let c = cfg();
        let t0 = Instant::now();
        let mut h = Homes::default();
        let _ = h.opened(&c, &win("0xa", 2, "foot"), &screens(true), &[], 0.0);
        h.added(&c, RDP, t0, 0);
        assert!(h
            .due(
                &screens(false),
                &[win("0xa", 1, "foot")],
                t0 + Duration::from_secs(2)
            )
            .is_empty());
        assert_eq!(
            h.home.get("0xa").map(String::as_str),
            Some(RDP),
            "it still belongs there"
        );
    }

    #[test]
    fn the_person_decides_where_a_window_belongs_while_the_display_is_there() {
        let c = cfg();
        let later = Instant::now() + Duration::from_secs(10);
        let mut h = Homes::default();
        let _ = h.opened(&c, &win("0xa", 2, "foot"), &screens(true), &[], 0.0);
        // dragged to the machine's screen: it stays there when the client goes
        h.moved(&c, &win("0xa", 0, "foot"), &screens(true), later);
        assert!(h.home.is_empty());
        assert!(h
            .removed(&c, RDP, &screens(false), &[win("0xa", 0, "foot")], later, 0)
            .is_empty());
        // dragged from the screen to the remote display: it belongs there now
        let mut h = Homes::default();
        let _ = h.opened(&c, &win("0xb", 0, "foot"), &screens(true), &[], 0.0);
        h.moved(&c, &win("0xb", 2, "foot"), &screens(true), later);
        assert_eq!(h.home.get("0xb").map(String::as_str), Some(RDP));
    }

    #[test]
    fn minimized_windows_and_local_displays_are_left_alone() {
        let c = cfg();
        let t0 = Instant::now();
        let mut h = Homes::default();
        let mut min = win("0xm", 2, "foot");
        min.workspace = "special:minimized".into();
        assert_eq!(
            h.opened(
                &c,
                &min,
                &screens(true),
                &[launch("l", 0.0, "DP-1", &["foot"])],
                1.0
            ),
            None
        );
        h.home.insert("0xm".into(), RDP.into());
        assert!(h
            .removed(&c, RDP, &screens(false), &[min], t0, 0)
            .is_empty());
        // a local screen unplugged is Hyprland's business
        h.home.insert("0xa".into(), RDP.into());
        assert!(h
            .removed(&c, "DP-1", &screens(false), &[win("0xa", 2, "foot")], t0, 0)
            .is_empty());
        h.added(&c, "DP-1", t0, 0);
        assert!(!h.has_due());
    }

    #[test]
    fn a_desktop_of_ones_own_keeps_its_windows_on_its_one_display() {
        let c = cfg();
        // The desktop's own compositor: its parent window is switched off, its display is never removed.
        let mons = vec![
            Monitor {
                id: 0,
                name: "WAYLAND-1".into(),
                x: 0,
                y: 0,
                disabled: true,
            },
            mon(1, "HEADLESS-MIOS", 0),
        ];
        let mut h = Homes::default();
        let m = h.opened(
            &c,
            &win("0xa", 1, "foot"),
            &mons,
            &[launch("l", 0.0, "HEADLESS-MIOS", &["foot"])],
            5.0,
        );
        assert_eq!(m, None);
        assert_eq!(h.home.get("0xa").map(String::as_str), Some("HEADLESS-MIOS"));
        assert_eq!(main_display(&c, &mons), None, "nothing else to go to");
        assert!(h
            .removed(
                &c,
                "HEADLESS-MIOS",
                &mons,
                &[win("0xa", 1, "foot")],
                Instant::now(),
                0
            )
            .is_empty());
    }

    #[test]
    fn the_main_display_is_the_primary_then_the_one_at_the_origin() {
        let mut c = cfg();
        assert_eq!(
            main_display(&c, &screens(true)).map(|m| m.name.as_str()),
            Some("DP-2")
        );
        c.primary = Some("HDMI-A-9".into());
        assert_eq!(
            main_display(&c, &screens(true)).map(|m| m.name.as_str()),
            Some("DP-1")
        );
        let shifted = vec![mon(4, "DP-3", 1920), mon(3, "DP-4", 3840), mon(2, RDP, 0)];
        assert_eq!(
            main_display(&c, &shifted).map(|m| m.name.as_str()),
            Some("DP-4")
        );
    }

    #[test]
    fn what_belongs_where_survives_a_restart_of_the_same_compositor_only() {
        let c = cfg();
        let mut h = Homes::default();
        let _ = h.opened(&c, &win("0xa", 2, "foot"), &screens(true), &[], 0.0);
        let saved = h.to_json("sig-1");
        assert_eq!(Homes::from_json(&saved, "sig-1").home, h.home);
        assert!(Homes::from_json(&saved, "sig-2").home.is_empty());
        // adopt: closed windows are forgotten, windows on a remote display belong to it
        let mut back = Homes::from_json(&saved, "sig-1");
        back.adopt(&c, &[win("0xz", 2, "foot")], &screens(true));
        assert_eq!(back.home.keys().collect::<Vec<_>>(), ["0xz"]);
    }

    #[test]
    fn the_vendor_settings_are_valid_and_reach_the_placement_service() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../usr/share/mios/mios.toml");
        let doc: Value = toml::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
        let c = Config::from_ssot(&doc).unwrap().unwrap();
        assert!(
            c.enabled
                && c.is_remote(RDP)
                && c.is_remote("HEADLESS-MIOS")
                && !c.is_remote("HDMI-A-1")
        );
        assert_eq!(
            crate::placement::Config::from_ssot(&doc).unwrap().remote,
            Some(c)
        );
    }

    #[test]
    fn hyprland_json_is_read() {
        let m = monitors(
            &json!([{"id": 0, "name": "DP-1", "x": 0, "y": 0, "disabled": false}, {"id": 2, "name": RDP, "x": 400, "y": 1080}]),
        );
        assert_eq!(
            m[1],
            Monitor {
                id: 2,
                name: RDP.into(),
                x: 400,
                y: 1080,
                disabled: false
            }
        );
        let c = clients(
            &json!([{"address": "0xa", "monitor": 2, "workspace": {"id": 7, "name": "remote"}, "class": "foot", "initialClass": "foot"}]),
        );
        assert_eq!(
            c[0],
            Client {
                address: "0xa".into(),
                monitor: 2,
                workspace: "remote".into(),
                class: "foot".into(),
                initial_class: "foot".into()
            }
        );
    }
}
