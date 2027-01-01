// AI-hint: `miosd healthcheck`: the typed boot-health SLA greenboot runs as a warn-only wanted.d check -- core Quadlet units active and the Hermes gateway answering on /v1 -- driven by [greenboot.healthcheck] in mios.toml; absent units degrade open, a loaded-but-dead one makes the check fail (greenboot warns).
// AI-related: usr/lib/greenboot/check/wanted.d/45-mios-healthcheck.sh, automation/78-greenboot.sh, usr/share/mios/mios.toml, src/mios-rs/mios-tests/src/units_and_boot/greenboot.rs
//
// Follow-on: greenboot-rs (Fedora 43) replaces the shell runner; this binary stays
// the check body, so only the wanted.d entry point changes.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::Command;
use std::time::{Duration, Instant};

/// What `systemctl show` says about one unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitState {
    /// No unit file: the role or archetype does not ship it.
    NotInstalled,
    Active,
    Inactive,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub core_units: Vec<String>,
    pub hermes_unit: String,
    pub hermes_port: u16,
    pub hermes_path: String,
    pub wait_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Pass(String),
    Skip(String),
    Fail(String),
}

pub trait Probe {
    fn unit(&self, name: &str) -> UnitState;
    /// True once `GET path` on loopback `port` answers 2xx within `wait`.
    fn http_ok(&self, port: u16, path: &str, wait: Duration) -> bool;
}

fn str_list(v: Option<&toml::Value>) -> Vec<String> {
    v.and_then(toml::Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Read the SLA from the merged SSOT text. `env_port` is `MIOS_PORT_HERMES`
/// (the AI-endpoint canon); it beats `[ports].hermes`, which beats 8642.
pub fn parse_config(ssot: &str, env_port: Option<&str>) -> Result<Config, String> {
    let doc: toml::Value = ssot.parse().map_err(|e| format!("SSOT unparsable: {e}"))?;
    let hc = doc.get("greenboot").and_then(|g| g.get("healthcheck"));
    let hc = hc.ok_or("SSOT has no [greenboot.healthcheck]")?;
    let port = env_port
        .and_then(|p| p.trim().parse::<u16>().ok())
        .or_else(|| {
            doc.get("ports")
                .and_then(|p| p.get("hermes"))
                .and_then(toml::Value::as_integer)
                .and_then(|n| u16::try_from(n).ok())
        })
        .unwrap_or(8642);
    Ok(Config {
        core_units: str_list(hc.get("core_units")),
        hermes_unit: hc
            .get("hermes_unit")
            .and_then(toml::Value::as_str)
            .unwrap_or("hermes-worker.service")
            .to_string(),
        hermes_port: port,
        hermes_path: hc
            .get("hermes_path")
            .and_then(toml::Value::as_str)
            .unwrap_or("/v1/models")
            .to_string(),
        wait_secs: hc
            .get("wait_secs")
            .and_then(toml::Value::as_integer)
            .and_then(|n| u64::try_from(n).ok())
            .unwrap_or(60),
    })
}

pub fn evaluate(cfg: &Config, probe: &dyn Probe) -> Vec<Outcome> {
    let mut out = Vec::new();
    for u in &cfg.core_units {
        out.push(match probe.unit(u) {
            UnitState::Active => Outcome::Pass(format!("{u} active")),
            UnitState::NotInstalled => Outcome::Skip(format!("{u} not installed on this node")),
            UnitState::Inactive => Outcome::Fail(format!("{u} installed but not active")),
        });
    }
    out.push(match probe.unit(&cfg.hermes_unit) {
        UnitState::NotInstalled => Outcome::Skip(format!("{} not installed", cfg.hermes_unit)),
        UnitState::Inactive => {
            Outcome::Fail(format!("{} installed but not active", cfg.hermes_unit))
        }
        UnitState::Active => {
            let wait = Duration::from_secs(cfg.wait_secs);
            if probe.http_ok(cfg.hermes_port, &cfg.hermes_path, wait) {
                Outcome::Pass(format!(
                    "Hermes answers on :{}{}",
                    cfg.hermes_port, cfg.hermes_path
                ))
            } else {
                Outcome::Fail(format!(
                    "Hermes did not answer on :{}{} within {}s",
                    cfg.hermes_port, cfg.hermes_path, cfg.wait_secs
                ))
            }
        }
    });
    out
}

pub struct SystemProbe;

impl Probe for SystemProbe {
    fn unit(&self, name: &str) -> UnitState {
        let bin =
            std::env::var("MIOS_HEALTHCHECK_SYSTEMCTL").unwrap_or_else(|_| "systemctl".into());
        let Ok(o) = Command::new(bin)
            .args([
                "show",
                "-p",
                "LoadState",
                "-p",
                "ActiveState",
                "--value",
                name,
            ])
            .output()
        else {
            return UnitState::NotInstalled;
        };
        let text = String::from_utf8_lossy(&o.stdout);
        let mut lines = text.lines();
        let (load, active) = (lines.next().unwrap_or(""), lines.next().unwrap_or(""));
        if load == "not-found" || load.is_empty() {
            UnitState::NotInstalled
        } else if active == "active" {
            UnitState::Active
        } else {
            UnitState::Inactive
        }
    }

    fn http_ok(&self, port: u16, path: &str, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        loop {
            if let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
                let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
                let req = format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n");
                let mut head = [0u8; 12];
                if s.write_all(req.as_bytes()).is_ok() && s.read_exact(&mut head).is_ok() {
                    // "HTTP/1.x 2xx"
                    if head.starts_with(b"HTTP/1.") && head[9] == b'2' {
                        return true;
                    }
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }
}

/// Run the check against the layered SSOT; Err means the check fails (greenboot warns).
pub fn run() -> Result<(), String> {
    let path = std::env::var("MIOS_HEALTHCHECK_SSOT")
        .ok()
        .or_else(|| {
            ["/etc/mios/mios.toml", "/usr/share/mios/mios.toml"]
                .iter()
                .find(|p| std::path::Path::new(p).exists())
                .map(|p| p.to_string())
        })
        .ok_or("no mios.toml found")?;
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    let cfg = parse_config(&text, std::env::var("MIOS_PORT_HERMES").ok().as_deref())?;
    let mut red = 0;
    for o in evaluate(&cfg, &SystemProbe) {
        match o {
            Outcome::Pass(m) => println!("[healthcheck] ok   {m}"),
            Outcome::Skip(m) => println!("[healthcheck] skip {m}"),
            Outcome::Fail(m) => {
                eprintln!("[healthcheck] FAIL {m}");
                red += 1;
            }
        }
    }
    if red > 0 {
        Err(format!("{red} SLA check(s) failed"))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(UnitState, bool);
    impl Probe for Fake {
        fn unit(&self, _: &str) -> UnitState {
            self.0
        }
        fn http_ok(&self, _: u16, _: &str, _: Duration) -> bool {
            self.1
        }
    }

    fn cfg() -> Config {
        parse_config(
            "[ports]\nhermes=8720\n[greenboot.healthcheck]\ncore_units=[\"a.service\"]\nwait_secs=0\n",
            None,
        )
        .expect("cfg")
    }

    #[test]
    fn hermes_down_is_red_and_port_precedence_holds() {
        assert_eq!(cfg().hermes_port, 8720);
        assert_eq!(
            parse_config("[greenboot.healthcheck]\n", None)
                .expect("c")
                .hermes_port,
            8642
        );
        let c = parse_config("[ports]\nhermes=1\n[greenboot.healthcheck]\n", Some("9")).expect("c");
        assert_eq!(c.hermes_port, 9);
        let r = evaluate(&cfg(), &Fake(UnitState::Active, false));
        assert!(matches!(r.last(), Some(Outcome::Fail(_))));
        let r = evaluate(&cfg(), &Fake(UnitState::Active, true));
        assert!(r.iter().all(|o| matches!(o, Outcome::Pass(_))));
        let r = evaluate(&cfg(), &Fake(UnitState::NotInstalled, false));
        assert!(r.iter().all(|o| matches!(o, Outcome::Skip(_))));
    }
}
