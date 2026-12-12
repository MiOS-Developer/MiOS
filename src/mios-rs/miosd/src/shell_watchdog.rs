// AI-hint: `miosd shell-watchdog serve`: restarts the desktop shell (mios-shell.service, Quickshell) when its event loop hangs. The shell owns org.freedesktop.Notifications, so a GetServerInformation call that times out [desktop.shell_watchdog].failures times in a row means the HUD is frozen while the compositor still runs. Settings come from mios.toml.
// AI-related: usr/share/mios/mios.toml [desktop.shell_watchdog], usr/lib/systemd/user/mios-shell-watchdog.service, usr/lib/systemd/user/mios-shell.service, usr/share/mios/quickshell/Config.qml
//
// b550, Dec 12 19:03-19:06Z: Quickshell hung after fast drawer toggles under load (every thread parked in futex
// waits, nothing logged); the mouse still moved, the HUD was dead, and nothing noticed because the process never
// exited. It came back only when mios-shell was restarted by hand.

use std::path::PathBuf;
use std::time::Duration;

use clap::Subcommand;
use toml::Value;
use zbus::Connection;

#[derive(Subcommand, Debug, Clone)]
pub enum ShellWatchdogCommand {
    /// Watch the shell and restart it when it stops answering
    Serve,
    /// Print the [desktop.shell_watchdog] settings in force
    Show,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub enabled: bool,
    pub interval: Duration,
    pub timeout: Duration,
    pub failures: u32,
    pub unit: String,
}

impl Config {
    pub fn from_ssot(doc: &Value) -> Result<Self, String> {
        let t = doc
            .get("desktop")
            .and_then(|d| d.get("shell_watchdog"))
            .and_then(Value::as_table)
            .ok_or("[desktop.shell_watchdog] is missing")?;
        let int = |k: &str, max: i64| -> Result<u64, String> {
            match t.get(k).and_then(Value::as_integer) {
                Some(v) if (1..=max).contains(&v) => Ok(v as u64),
                _ => Err(format!(
                    "[desktop.shell_watchdog].{k} must be a whole number 1..={max}"
                )),
            }
        };
        let unit = t
            .get("unit")
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty() && u.ends_with(".service") && !u.contains('/'))
            .ok_or("[desktop.shell_watchdog].unit must name a .service")?
            .to_owned();
        Ok(Self {
            enabled: t.get("enabled").and_then(Value::as_bool) == Some(true),
            interval: Duration::from_secs(int("interval_s", 3600)?),
            timeout: Duration::from_secs(int("timeout_s", 60)?),
            failures: int("failures", 100)? as u32,
            unit,
        })
    }

    pub fn load() -> Result<Self, String> {
        let root = std::env::var_os("MIOS_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let doc = mios_resolver::resolve_merged(Some(&root), false).map_err(|e| e.to_string())?;
        Self::from_ssot(&doc)
    }
}

/// One look at the shell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Probe {
    /// It answered in time.
    Answered,
    /// It owns org.freedesktop.Notifications and did not answer in time.
    Missed,
    /// Nothing to judge: no shell running, or the name belongs to another notification daemon (not ours to restart).
    NotOurs,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Wait,
    Restart,
}

/// Counts misses in a row; `failures` of them restart the shell and start the count again.
#[derive(Clone, Debug)]
pub struct Watch {
    failures: u32,
    misses: u32,
}

impl Watch {
    pub fn new(failures: u32) -> Self {
        Self {
            failures: failures.max(1),
            misses: 0,
        }
    }
    pub fn misses(&self) -> u32 {
        self.misses
    }
    pub fn observe(&mut self, probe: Probe) -> Action {
        match probe {
            Probe::Answered | Probe::NotOurs => {
                self.misses = 0;
                Action::Wait
            }
            Probe::Missed => {
                self.misses += 1;
                if self.misses >= self.failures {
                    self.misses = 0;
                    Action::Restart
                } else {
                    Action::Wait
                }
            }
        }
    }
}

fn log(msg: &str) {
    eprintln!("[miosd shell-watchdog] {msg}");
}

fn main_pid(unit: &str) -> u32 {
    std::process::Command::new("systemctl")
        .args(["--user", "show", "-p", "MainPID", "--value", unit])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

async fn probe(conn: &Connection, cfg: &Config) -> Probe {
    let pid = main_pid(&cfg.unit);
    if pid == 0 {
        return Probe::NotOurs;
    }
    let owner = async {
        let dbus = zbus::fdo::DBusProxy::new(conn).await.ok()?;
        let name = zbus::names::BusName::try_from("org.freedesktop.Notifications").ok()?;
        dbus.get_connection_unix_process_id(name).await.ok()
    };
    match tokio::time::timeout(cfg.timeout, owner).await {
        Ok(Some(owner)) if owner == pid => {}
        _ => return Probe::NotOurs,
    }
    let call = conn.call_method(
        Some("org.freedesktop.Notifications"),
        "/org/freedesktop/Notifications",
        Some("org.freedesktop.Notifications"),
        "GetServerInformation",
        &(),
    );
    match tokio::time::timeout(cfg.timeout, call).await {
        Ok(Ok(_)) => Probe::Answered,
        _ => Probe::Missed,
    }
}

async fn serve(cfg: Config) -> Result<(), String> {
    if !cfg.enabled {
        log("[desktop.shell_watchdog] enabled is not true: nothing to watch");
        return Ok(());
    }
    let conn = Connection::session()
        .await
        .map_err(|e| format!("session bus: {e}"))?;
    log(&format!(
        "watching {} every {} s (restart after {} answers missing {} s)",
        cfg.unit,
        cfg.interval.as_secs(),
        cfg.failures,
        cfg.timeout.as_secs()
    ));
    let mut watch = Watch::new(cfg.failures);
    loop {
        let p = probe(&conn, &cfg).await;
        if p == Probe::Missed {
            log(&format!(
                "the shell did not answer within {} s ({}/{})",
                cfg.timeout.as_secs(),
                watch.misses() + 1,
                cfg.failures
            ));
        }
        if watch.observe(p) == Action::Restart {
            log(&format!("the shell is hung: restarting {}", cfg.unit));
            let ok = std::process::Command::new("systemctl")
                .args(["--user", "restart", &cfg.unit])
                .status()
                .is_ok_and(|s| s.success());
            if !ok {
                log(&format!("restart of {} failed", cfg.unit));
            }
        }
        tokio::time::sleep(cfg.interval).await;
    }
}

pub async fn run(cmd: &ShellWatchdogCommand) -> Result<(), String> {
    let cfg = Config::load()?;
    match cmd {
        ShellWatchdogCommand::Show => {
            println!(
                "{}",
                serde_json::json!({"enabled": cfg.enabled, "interval_s": cfg.interval.as_secs(),
                    "timeout_s": cfg.timeout.as_secs(), "failures": cfg.failures, "unit": cfg.unit})
            );
            Ok(())
        }
        // miosd's main already runs on a tokio runtime (#[tokio::main]); building a
        // second one here panics with "Cannot start a runtime from within a runtime".
        ShellWatchdogCommand::Serve => serve(cfg).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restarts_only_after_failures_misses_in_a_row() {
        let mut w = Watch::new(3);
        assert_eq!(w.observe(Probe::Missed), Action::Wait);
        assert_eq!(w.observe(Probe::Missed), Action::Wait);
        assert_eq!(w.observe(Probe::Missed), Action::Restart);
        // the count starts again after a restart
        assert_eq!(w.observe(Probe::Missed), Action::Wait);
    }

    #[test]
    fn an_answer_or_another_owner_resets_the_count() {
        let mut w = Watch::new(3);
        w.observe(Probe::Missed);
        w.observe(Probe::Missed);
        assert_eq!(w.observe(Probe::Answered), Action::Wait);
        assert_eq!(w.observe(Probe::Missed), Action::Wait);
        assert_eq!(w.observe(Probe::Missed), Action::Wait);
        assert_eq!(w.observe(Probe::NotOurs), Action::Wait);
        for _ in 0..10 {
            assert_eq!(w.observe(Probe::NotOurs), Action::Wait);
        }
    }

    #[test]
    fn vendor_settings_read_and_bad_ones_are_refused() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        ))
        .unwrap();
        let doc: Value = toml::from_str(&text).unwrap();
        let c = Config::from_ssot(&doc).unwrap();
        assert!(c.enabled);
        assert_eq!(c.unit, "mios-shell.service");
        assert!(c.failures >= 1 && c.timeout < c.interval);
        for bad in [
            "[desktop.shell_watchdog]\nenabled = true\ninterval_s = 0\ntimeout_s = 5\nfailures = 3\nunit = \"mios-shell.service\"\n",
            "[desktop.shell_watchdog]\nenabled = true\ninterval_s = 20\ntimeout_s = 5\nfailures = 3\nunit = \"../x\"\n",
            "[desktop.shell_watchdog]\nenabled = true\ninterval_s = 20\ntimeout_s = 5\nfailures = \"3\"\nunit = \"mios-shell.service\"\n",
            "[desktop]\n",
        ] {
            let doc: Value = toml::from_str(bad).unwrap();
            assert!(Config::from_ssot(&doc).is_err(), "{bad}");
        }
    }
}
