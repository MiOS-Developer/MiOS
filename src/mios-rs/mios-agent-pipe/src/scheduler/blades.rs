// AI-hint: The machines of the fleet as [blades.<name>] describes them: this one's name and role, each one's graphics memory and load limit, and which machine an endpoint is on.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/blades.py, src/mios-rs/mios-agent-pipe/src/scheduler/vram.rs, src/mios-rs/mios-agent-pipe/src/routing/participant_display.rs
use crate::{
    app::{App, Part},
    kernel::config::{env_str, toml_section},
    py, vram_scheduler,
};
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    io::Read,
    process::{Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

/// What `machines` found, for the headings of MiOS AI.
#[derive(Clone, Debug, PartialEq)]
pub struct Machines {
    /// `{arch, type, machine}`; `type` is null when no role has a label.
    pub this: Value,
    /// The same for every `[blades.<name>]` table, by name.
    pub others: Value,
    /// The id of this machine's `[[remote.sessions.roles]]` row, or "".
    pub role: String,
}

/// What one machine can hold.
#[derive(Clone, Debug, PartialEq)]
pub struct Capacity {
    pub vram_budget_mb: i64,
    /// None means the global load limit.
    pub load_ceil: Option<f64>,
}

fn system_hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|name| name.trim().to_owned())
        .unwrap_or_default()
}

/// MIOS_IDENTITY_HOSTNAME, else `[identity].hostname`, else the system's host name; "" when none can be read.
pub fn local_blade_name(app: &App) -> String {
    [
        env_str(app, "MIOS_IDENTITY_HOSTNAME", ""),
        py::str_or_empty(&toml_section(app, "identity")["hostname"]),
    ]
    .iter()
    .map(|name| name.trim())
    .find(|name| !name.is_empty())
    .map_or_else(system_hostname, str::to_owned)
}

/// What systemd-detect-virt said the one time it was asked.
#[derive(Default)]
struct Virtualization(OnceLock<String>);

impl Part for Virtualization {
    fn build(_: &App) -> Self {
        Self::default()
    }
}

/// "none" on bare metal; "" when the command is missing or takes longer than `limit`.
fn detect_virtualization(app: &App, limit: Duration) -> String {
    let Ok(mut child) = Command::new("systemd-detect-virt")
        .env_clear()
        .envs(app.env())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return String::new();
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < limit => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return String::new();
            }
        }
    }
    let mut said = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut said);
    }
    said.trim().to_owned()
}

/// The first call runs a command that can take seconds, so call it off the async threads.
pub fn machines(app: &App) -> Machines {
    let roles = match &toml_section(app, "remote")["sessions"]["roles"] {
        Value::Array(roles) => roles.clone(),
        _ => Vec::new(),
    };
    let part = app.part::<Virtualization>();
    let virtualization = part
        .0
        .get_or_init(|| detect_virtualization(app, Duration::from_secs(5)));
    let marked = std::fs::read_dir("/etc/mios/blade.d").is_ok_and(|mut dir| dir.next().is_some());
    describe(
        &roles,
        &toml_section(app, "blades"),
        virtualization,
        marked,
        std::env::consts::ARCH,
        &system_hostname(),
    )
}

/// The role is the first whose `virtualization` and `blade_markers` fit, else the default one (as `miosd sessions` picks it).
fn describe(
    roles: &[Value],
    blades: &Value,
    virtualization: &str,
    marked: bool,
    arch: &str,
    hostname: &str,
) -> Machines {
    let fits = |role: &&Value| {
        role["virtualization"]
            .as_array()
            .is_some_and(|kinds| kinds.iter().any(|kind| kind == virtualization))
            && (role["blade_markers"].is_null() || role["blade_markers"] == marked)
    };
    let role = roles
        .iter()
        .find(fits)
        .or_else(|| roles.iter().find(|role| py::truthy(&role["default"])))
        .unwrap_or(&Value::Null);
    let label = |id: &Value| {
        let held = roles
            .iter()
            .rev()
            .find(|role| !id.is_null() && role["id"] == *id);
        held.map_or(Value::Null, |role| role["label"].clone())
    };
    let arch = if arch.starts_with("aarch") || arch.starts_with("arm") {
        "ARM"
    } else {
        arch
    };
    let others: Map<String, Value> = tables(blades)
        .map(|(name, cfg)| {
            let machine =
                json!({"arch": cfg["arch"], "type": label(&cfg["role"]), "machine": name});
            (name.clone(), machine)
        })
        .collect();
    Machines {
        this: json!({"arch": arch, "type": role["label"], "machine": hostname}),
        others: Value::Object(others),
        role: role["id"].as_str().unwrap_or_default().to_owned(),
    }
}

/// The entries of a table that are tables themselves.
fn tables(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, cfg)| cfg.is_object())
}

/// This machine with the given limits, then every `[blades.<name>]` table over it.
pub fn load_blade_pool(
    app: &App,
    local_blade: &str,
    local_vram_budget_mb: i64,
    local_load_ceil: Option<f64>,
) -> HashMap<String, Capacity> {
    let local = Capacity {
        vram_budget_mb: local_vram_budget_mb,
        load_ceil: local_load_ceil,
    };
    let mut pool = HashMap::from([(local_blade.to_owned(), local)]);
    for (name, cfg) in tables(&toml_section(app, "blades")) {
        let entry = pool.entry(name.clone()).or_insert(Capacity {
            vram_budget_mb: local_vram_budget_mb,
            load_ceil: None,
        });
        if let Some(mb) = py::float(&cfg["vram_budget_mb"]).filter(|mb| mb.is_finite()) {
            entry.vram_budget_mb = mb as i64;
        }
        if let Some(ceil) = py::float(&cfg["load_ceil"]) {
            entry.load_ceil = Some(ceil);
        }
    }
    pool
}

/// The machine of each registry entry's endpoint, by `vram_scheduler::endpoint_key`.
pub fn endpoint_blade_map(registry: &Value, local_blade: &str) -> HashMap<String, String> {
    tables(registry)
        .filter_map(|(_, cfg)| {
            let endpoint = py::str_or_empty(&cfg["endpoint"]);
            let key = vram_scheduler::endpoint_key(endpoint.trim());
            let blade = py::str_or_empty(&cfg["blade"]);
            let blade = Some(blade.trim()).filter(|blade| !blade.is_empty());
            (!key.is_empty()).then(|| (key, blade.unwrap_or(local_blade).to_owned()))
        })
        .collect()
}

/// An unknown endpoint is on this machine.
pub fn blade_for_endpoint(
    ep_blade_map: &HashMap<String, String>,
    ep: &str,
    local_blade: &str,
) -> String {
    ep_blade_map
        .get(&vram_scheduler::endpoint_key(ep))
        .filter(|blade| !blade.is_empty())
        .map_or(local_blade, String::as_str)
        .to_owned()
}

/// An unknown machine, or one with a budget of 0, gets the local budget.
pub fn blade_vram_budget(
    blade_pool: &HashMap<String, Capacity>,
    blade_name: &str,
    local_vram_budget_mb: i64,
) -> i64 {
    blade_pool
        .get(blade_name)
        .map(|blade| blade.vram_budget_mb)
        .filter(|mb| *mb != 0)
        .unwrap_or(local_vram_budget_mb)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_machine_is_named_and_its_kind_is_told_from_the_shipped_roles() {
        let identity = "[identity]\nhostname = ' from-toml '";
        let system = system_hostname();
        assert!(!system.is_empty());
        for (toml, env, name) in [
            (
                identity,
                &[("MIOS_IDENTITY_HOSTNAME", "'from-env'")][..],
                "from-env",
            ),
            (identity, &[], "from-toml"),
            ("", &[], &system),
        ] {
            assert_eq!(
                local_blade_name(&App::for_test(toml, env)),
                name,
                "{env:?} {toml}"
            );
        }

        let shipped = include_str!("../../../../../usr/share/mios/mios.toml");
        let remote = toml_section(&App::for_test(shipped, &[]), "remote");
        let roles = remote["sessions"]["roles"].as_array().unwrap();
        let blades = json!({"max_nodes": 6, "far": {"arch": "ARM", "role": "device"}, "unknown": {"vram_budget_mb": 1}});
        for (virtualization, marked, arch, role, label, shown) in [
            ("wsl", true, "x86_64", "dev", "MiOS-DEV", "x86_64"),
            ("none", true, "x86_64", "blade", "MiOS Blade", "x86_64"),
            ("none", false, "aarch64", "device", "MiOS Node", "ARM"),
            ("kvm", false, "x86_64", "node", "Hosted node", "x86_64"),
        ] {
            let found = describe(roles, &blades, virtualization, marked, arch, "ws");
            let expected = Machines {
                this: json!({"arch": shown, "type": label, "machine": "ws"}),
                others: json!({
                    "far": {"arch": "ARM", "type": "MiOS Node", "machine": "far"},
                    "unknown": {"arch": null, "type": null, "machine": "unknown"},
                }),
                role: role.into(),
            };
            assert_eq!(found, expected, "{virtualization}, marked: {marked}");
        }

        let dir = tempfile::tempdir().unwrap();
        let path = format!("{}:/usr/bin:/bin", dir.path().display());
        let command = dir.path().join("systemd-detect-virt");
        for (script, path, said) in [
            ("echo none; exit 1", path.as_str(), "none"),
            ("echo none; exec sleep 20", &path, ""),
            ("echo none", "/nonexistent", ""),
        ] {
            std::fs::write(&command, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&command, PermissionsExt::from_mode(0o755)).unwrap();
            let app = App::for_test("", &[("PATH", path)]);
            let found = detect_virtualization(&app, Duration::from_millis(500));
            assert_eq!(found, said, "{script} in {path}");
        }
    }

    #[test]
    fn an_endpoint_has_the_limits_of_its_machine() {
        let capacity = |vram_budget_mb, load_ceil| Capacity {
            vram_budget_mb,
            load_ceil,
        };
        let pool = |toml: &str, load_ceil| {
            load_blade_pool(&App::for_test(toml, &[]), "ws", 23000, load_ceil)
        };
        let far =
            "[blades]\nmax_nodes = 6\nbad = 'text'\nvague = {}\nbig = {vram_budget_mb = 80000}\n\
                   far = {vram_budget_mb = 8000, load_ceil = 12}\n";
        let odd = "[blades]\nws = {load_ceil = 'x'}\nr = {vram_budget_mb = ' '}\n\
                   p = {vram_budget_mb = '8000.9', load_ceil = '12'}\nq = {vram_budget_mb = 'lots'}";
        let far_rows = [
            ("ws", capacity(24000, None)),
            ("far", capacity(8000, Some(12.0))),
            ("big", capacity(80000, None)),
            ("vague", capacity(23000, None)),
        ];
        for (label, toml, load_ceil, expected) in [
            (
                "nothing declared",
                "",
                Some(16.0),
                &[("ws", capacity(23000, Some(16.0)))][..],
            ),
            (
                "each table lies over the local limits",
                &format!("{far}ws = {{vram_budget_mb = 24000}}"),
                None,
                &far_rows,
            ),
            (
                "text and unreadable numbers",
                odd,
                Some(16.0),
                &[
                    ("ws", capacity(23000, Some(16.0))),
                    ("p", capacity(8000, Some(12.0))),
                    ("q", capacity(23000, None)),
                    ("r", capacity(23000, None)),
                ],
            ),
        ] {
            let expected = expected.iter().cloned();
            let expected: HashMap<_, _> = expected.map(|(k, v)| (k.to_owned(), v)).collect();
            assert_eq!(pool(toml, load_ceil), expected, "{label}");
        }

        let registry = json!({
            "node:a": {"endpoint": "http://10.0.0.9:11434/v1", "blade": "far"},
            "node:b": {"endpoint": "http://10.0.0.9:11435/v1", "blade": "far"},
            "node:zero": {"endpoint": "http://10.0.0.8:1/v1", "blade": "zero"},
            "node:ghost": {"endpoint": "http://10.0.0.7:1/v1", "blade": "ghost"},
            "node:here": {"endpoint": "http://localhost:11441/v1"},
            "inert": {"endpoint": ""},
            "bad": "text",
        });
        let map = endpoint_blade_map(&registry, "ws");
        assert_eq!(map.len(), 5, "{map:?}");
        let pool = pool(&format!("{far}zero = {{vram_budget_mb = 0}}"), None);
        // Whether 9000 MB and 7000 MB fit.
        for (ep, blade, budget, fits) in [
            ("http://10.0.0.9:11434/other", "far", 8000, [false, true]),
            ("http://10.0.0.9:11435/v1", "far", 8000, [false, true]),
            ("http://localhost:11441/v1", "ws", 23000, [true, true]),
            ("http://1.2.3.4:9/v1", "ws", 23000, [true, true]),
            ("http://10.0.0.8:1/v1", "zero", 23000, [true, true]),
            ("http://10.0.0.7:1/v1", "ghost", 23000, [true, true]),
        ] {
            let on = blade_for_endpoint(&map, ep, "ws");
            let mb = blade_vram_budget(&pool, &on, 23000);
            let found = (on.as_str(), mb, [9000, 7000].map(|need| need <= mb));
            assert_eq!(found, (blade, budget, fits), "{ep}");
        }
    }
}
