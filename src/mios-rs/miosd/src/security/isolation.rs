// AI-hint: Container isolation by service cgroup. MiOS pods share the host's network, so there is no bridge between containers to filter; the kernel instead checks which service opens a connection to a MiOS port on this machine. observe logs a connection the matrix does not allow, enforce refuses it. Nothing else on the host is touched.
// AI-related: usr/share/mios/mios.toml [network.firewall.container_matrix], usr/lib/systemd/system/mios-firewall.service

use super::{strings, table, tool};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;

const AT: &str = "network.firewall.container_matrix";
pub const TABLE: &str = "mios_isolation";
/// Where systemd keeps a system service's cgroup; `level 2` below counts this depth.
const SLICE: &str = "system.slice";

#[derive(clap::Subcommand, Debug, Clone, Copy)]
pub enum Action {
    /// Print the nftables rules
    Render,
    /// Load the rules, or remove them when mode is off
    Apply,
    /// Attach the services that run now, keeping the counters. Their units may lack NFTSet=: container
    /// files are written with the image, not by an install onto a running machine.
    Join,
    /// Remove the rules
    Remove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    Observe,
    Enforce,
}

#[derive(Debug)]
pub struct Matrix {
    pub mode: Mode,
    log_rate: String,
    /// MiOS ports that are checked: all of [ports] except the `open` ones.
    guarded: BTreeSet<u16>,
    /// Service (container name without `mios-`, `-` as `_`) to the ports it may reach.
    pub allow: BTreeMap<String, BTreeSet<u16>>,
}

pub fn unit(source: &str) -> String {
    format!("mios-{}.service", source.replace('_', "-"))
}

/// The set systemd fills with the service's cgroup (NFTSet= in its unit).
pub fn set_name(source: &str) -> String {
    format!("svc_{source}")
}

pub fn parse(doc: &toml::Value) -> Result<Matrix, String> {
    let t = table(doc, AT)?;
    let mode = match t.get("mode").and_then(toml::Value::as_str) {
        Some("off") => Mode::Off,
        Some("observe") => Mode::Observe,
        Some("enforce") => Mode::Enforce,
        other => {
            return Err(format!(
                "[{AT}].mode is {other:?}, not off, observe or enforce"
            ))
        }
    };
    let log_rate = t
        .get("log_rate")
        .and_then(toml::Value::as_str)
        .filter(|r| {
            r.split_once('/').is_some_and(|(n, per)| {
                n.parse::<u32>().is_ok_and(|n| n > 0)
                    && ["second", "minute", "hour", "day"].contains(&per)
            })
        })
        .ok_or_else(|| format!("[{AT}].log_rate is not like \"10/minute\""))?
        .to_string();
    let ports = table(doc, "ports")?;
    let port = |key: &str| {
        ports
            .get(key)
            .and_then(toml::Value::as_integer)
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("[{AT}] names {key:?}, which is not a port in [ports]"))
    };
    let resolve = |keys: Vec<String>| keys.iter().map(|k| port(k)).collect::<Result<_, _>>();
    let open: BTreeSet<u16> = resolve(strings(t, AT, "open")?)?;
    let guarded = ports
        .iter()
        .filter(|(key, _)| key.as_str() != "stack_id")
        .filter_map(|(_, v)| v.as_integer().and_then(|n| u16::try_from(n).ok()))
        .filter(|n| *n > 0 && !open.contains(n))
        .collect();
    let at = format!("{AT}.allow");
    let rows = table(doc, &at)?;
    let mut allow = BTreeMap::new();
    for source in rows.keys() {
        if source.is_empty()
            || !source
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(format!("[{at}].{source:?} is not a service name"));
        }
        allow.insert(source.clone(), resolve(strings(rows, &at, source)?)?);
    }
    Ok(Matrix {
        mode,
        log_rate,
        guarded,
        allow,
    })
}

fn list(ports: &BTreeSet<u16>) -> String {
    ports
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The whole table. `running(service)` says whether its cgroup exists now:
/// systemd adds a service that starts later, not one that already runs.
pub fn render(m: &Matrix, running: &dyn Fn(&str) -> bool) -> String {
    let mut out = format!("table inet {TABLE}\ndelete table inet {TABLE}\n");
    if m.mode == Mode::Off {
        return out;
    }
    let verdict = if m.mode == Mode::Enforce {
        " reject with tcp reset"
    } else {
        ""
    };
    let _ = writeln!(out, "table inet {TABLE} {{");
    for source in m.allow.keys() {
        let _ = write!(out, "  set {} {{ type cgroupsv2;", set_name(source));
        if running(source) {
            let _ = write!(out, " elements = {{ \"{SLICE}/{}\" }}", unit(source));
        }
        let _ = writeln!(out, " }}");
    }
    for (source, ports) in &m.allow {
        let _ = writeln!(out, "  chain from_{source} {{");
        if !ports.is_empty() {
            let _ = writeln!(out, "    tcp dport {{ {} }} return", list(ports));
        }
        let _ = writeln!(
            out,
            "    limit rate {} log prefix \"mios-isolation {source} \"\n    counter{verdict}\n  }}",
            m.log_rate
        );
    }
    let _ = writeln!(out, "  chain services {{");
    for source in m.allow.keys() {
        let _ = writeln!(
            out,
            "    socket cgroupv2 level 2 @{} jump from_{source}",
            set_name(source)
        );
    }
    let _ = writeln!(
        out,
        "  }}\n  chain output {{\n    type filter hook output priority filter; policy accept;\n    \
         tcp flags & (syn | ack) == syn tcp dport {{ {} }} fib daddr type local jump services\n  }}\n}}",
        list(&m.guarded)
    );
    out
}

/// Puts exactly the running services in their sets, in one step.
fn join(m: &Matrix, running: &dyn Fn(&str) -> bool) -> String {
    let mut out = String::new();
    for source in m.allow.keys() {
        let set = format!("inet {TABLE} {}", set_name(source));
        let _ = writeln!(out, "flush set {set}");
        if running(source) {
            let _ = writeln!(out, "add element {set} {{ \"{SLICE}/{}\" }}", unit(source));
        }
    }
    out
}

fn is_running(source: &str) -> bool {
    Path::new("/sys/fs/cgroup")
        .join(SLICE)
        .join(unit(source))
        .is_dir()
}

fn remove() -> Result<(), String> {
    // Declaring the table first makes the delete succeed when it is absent.
    let rules = format!("table inet {TABLE}\ndelete table inet {TABLE}\n");
    tool("nft", &["-f", "-"], &rules).map(drop)
}

/// Why no rule can be loaded on this machine at all, or None when the kernel can tell which service
/// opens a connection. The WSL kernel is built without that check (CONFIG_NFT_SOCKET).
pub fn impossible() -> Option<&'static str> {
    let accepts = |rule: &str| {
        let rules =
            format!("table inet {TABLE}_probe {{\n  chain c {{\n    {rule} counter\n  }}\n}}\n");
        tool("nft", &["-c", "-f", "-"], &rules).is_ok()
    };
    // Without the first test, a missing right to use nft would read as a missing kernel feature.
    (accepts("tcp dport 1") && !accepts("socket transparent 1"))
        .then_some("not possible here: this kernel cannot tell which service opens a connection")
}

pub fn run(doc: &toml::Value, action: Action) -> Result<i32, String> {
    match action {
        Action::Remove => {
            remove()?;
            println!("[isolation] removed");
        }
        Action::Render => print!("{}", render(&parse(doc)?, &is_running)),
        Action::Apply | Action::Join => {
            let m = parse(doc)?;
            // Rules that are missing or name other services are loaded whole instead.
            if matches!(action, Action::Join)
                && (m.mode == Mode::Off
                    || tool("nft", &["-f", "-"], &join(&m, &is_running)).is_ok())
            {
                return Ok(0);
            }
            if let Err(e) = tool("nft", &["-f", "-"], &render(&m, &is_running)) {
                return match impossible() {
                    Some(why) if m.mode == Mode::Observe => {
                        println!("[isolation] {why}; nothing is logged");
                        Ok(0)
                    }
                    Some(why) => Err(why.into()),
                    None => Err(e),
                };
            }
            let n = m.allow.len();
            println!(
                "[isolation] {}",
                match m.mode {
                    Mode::Off => "off ([network.firewall.container_matrix].mode)".to_string(),
                    Mode::Observe => format!(
                        "logging connections {n} services should not make; nothing is blocked"
                    ),
                    Mode::Enforce => format!("refusing connections {n} services should not make"),
                }
            );
        }
    }
    Ok(0)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Loaded {
    pub enforcing: bool,
    /// Services with a cgroup in their set, so their connections are checked.
    pub covered: usize,
    /// Connections outside the matrix since the rules were loaded, per service.
    pub outside: BTreeMap<String, u64>,
}

/// What the kernel holds, from `nft -j list table`; Ok(None) when not loaded.
pub fn loaded() -> Result<Option<Loaded>, String> {
    match tool("nft", &["-j", "list", "table", "inet", TABLE], "") {
        Ok(text) => parse_loaded(&text).map(Some),
        Err(e) if e.contains("No such file") => Ok(None),
        Err(e) => Err(e),
    }
}

fn parse_loaded(text: &str) -> Result<Loaded, String> {
    let doc: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("nft: {e}"))?;
    let items = doc["nftables"].as_array().ok_or("nft printed no rules")?;
    let mut r = Loaded {
        enforcing: false,
        covered: 0,
        outside: BTreeMap::new(),
    };
    for item in items {
        if item["set"]["elem"]
            .as_array()
            .is_some_and(|e| !e.is_empty())
        {
            r.covered += 1;
        }
        let rule = &item["rule"];
        let Some(source) = rule["chain"].as_str().and_then(|c| c.strip_prefix("from_")) else {
            continue;
        };
        for e in rule["expr"].as_array().into_iter().flatten() {
            if let Some(n) = e["counter"]["packets"].as_u64().filter(|n| *n > 0) {
                r.outside.insert(source.to_string(), n);
            }
            r.enforcing |= e.get("reject").is_some();
        }
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(mode: &str, allow: &str) -> toml::Value {
        format!(
            "[ports]\nstack_id = 0\nweb = 8200\ndb = 8600\nai = 8700\ndns = 53\n\
             [network.firewall.container_matrix]\nmode = \"{mode}\"\nlog_rate = \"10/minute\"\nopen = [\"dns\"]\n\
             [network.firewall.container_matrix.allow]\n{allow}\n"
        )
        .parse()
        .expect("toml")
    }

    #[test]
    fn observe_logs_and_never_blocks_enforce_refuses() {
        let render_mode = |mode| {
            render(
                &parse(&doc(mode, "open_webui = [\"web\", \"ai\"]")).expect("m"),
                &|_| true,
            )
        };
        let observe = render_mode("observe");
        assert!(observe.contains("tcp dport { 8200, 8700 } return"));
        assert!(
            observe.contains("tcp dport { 8200, 8600, 8700 } fib daddr type local jump services")
        );
        assert!(observe.contains("\"system.slice/mios-open-webui.service\""));
        assert!(observe.contains("policy accept"));
        assert!(!observe.contains("reject") && !observe.contains("drop"));
        assert!(render_mode("enforce").contains("counter reject with tcp reset"));
        assert!(!render_mode("off").contains("chain"));
    }

    #[test]
    fn join_attaches_what_runs_and_drops_what_stopped() {
        let m = parse(&doc("observe", "db_a = [\"db\"]\nweb = []")).expect("m");
        assert_eq!(
            join(&m, &|s| s == "db_a"),
            "flush set inet mios_isolation svc_db_a\n\
             add element inet mios_isolation svc_db_a { \"system.slice/mios-db-a.service\" }\n\
             flush set inet mios_isolation svc_web\n"
        );
    }

    #[test]
    fn a_bad_matrix_is_refused() {
        for (mode, allow) in [
            ("on", ""),
            ("observe", "a = [\"nope\"]"),
            ("observe", "a = \"web\""),
            ("observe", "\"a b\" = []"),
        ] {
            assert!(parse(&doc(mode, allow)).is_err(), "{mode} {allow}");
        }
    }

    #[test]
    fn counters_come_from_the_kernel() {
        let l = parse_loaded(
            r#"{"nftables":[{"set":{"name":"svc_a","elem":["x"]}},{"set":{"name":"svc_b"}},
            {"rule":{"chain":"from_a","expr":[{"counter":{"packets":3,"bytes":1}},{"reject":{"type":"tcp reset"}}]}},
            {"rule":{"chain":"from_b","expr":[{"counter":{"packets":0,"bytes":0}}]}}]}"#,
        )
        .expect("loaded");
        assert_eq!(
            l,
            Loaded {
                enforcing: true,
                covered: 1,
                outside: [("a".to_string(), 3)].into()
            }
        );
    }

    /// Each listed service joins its set when it starts, may reach its own
    /// ports, and may reach every MiOS port its own settings point it at.
    #[test]
    fn the_shipped_matrix_fits_the_shipped_containers() {
        let ssot = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../usr/share/mios/mios.toml");
        let doc: toml::Value = std::fs::read_to_string(ssot)
            .expect("ssot")
            .parse()
            .expect("toml");
        let m = parse(&doc).expect("matrix");
        assert!(!m.allow.is_empty());
        let ports = table(&doc, "ports").expect("ports");
        let uses = regex::Regex::new(r"MIOS_PORTS?_([A-Z0-9_]+)").expect("re");
        for (source, allowed) in &m.allow {
            let name = format!("mios-{}", source.replace('_', "-"));
            let c = doc
                .get("containers")
                .and_then(|c| c.get(&name))
                .unwrap_or_else(|| panic!("no [containers.{name}]"));
            assert_eq!(
                c.get("Service")
                    .and_then(|s| s.get("NFTSet"))
                    .and_then(toml::Value::as_str),
                Some(format!("cgroup:inet:{TABLE}:{}", set_name(source)).as_str()),
                "[containers.{name}.Service].NFTSet"
            );
            for hit in uses.captures_iter(&c.to_string()) {
                let key = hit[1].to_lowercase();
                if let Some(n) = ports
                    .get(&key)
                    .and_then(toml::Value::as_integer)
                    .and_then(|n| u16::try_from(n).ok())
                {
                    assert!(
                        allowed.contains(&n) || !m.guarded.contains(&n),
                        "{name} uses {key} ({n}), which its row leaves out"
                    );
                }
            }
        }
    }
}
