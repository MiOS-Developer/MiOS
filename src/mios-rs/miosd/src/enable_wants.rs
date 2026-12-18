// AI-hint: Native build-phase handler `enable-wants`: links the systemd units a [build.phases].list row names in `units` into that row's `wants_target` .wants directory, the same `ln -sf ../<unit>` an enable script ran. A missing unit file is a warning, not a failure. Replaces automation/47-init-service.sh and automation/53-enable-log-copy-service.sh.
// AI-related: usr/share/mios/mios.toml [build.phases].list, src/mios-rs/miosd/src/main.rs run_registered_phase, tools/native/mios-resolver/src/lib.rs phases::NativeHandler, tests/test-task-3669-m9-f7-automation-phases.py

use std::path::Path;

/// The systemd unit directory the build writes into; `SYSTEMD_UNIT_DIR` redirects it for a scratch tree.
pub const DEFAULT_UNIT_DIR: &str = "/usr/lib/systemd/system";

/// Units a row enables and the target whose .wants directory receives them.
#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    pub target: String,
    pub units: Vec<String>,
}

/// Read the `units` / `wants_target` of the row whose `script` is `script`.
pub fn plan(toml_text: &str, script: &str) -> Result<Plan, String> {
    let doc: toml::Value = toml::from_str(toml_text).map_err(|e| format!("mios.toml: {e}"))?;
    let rows = doc
        .get("build")
        .and_then(|b| b.get("phases"))
        .and_then(|p| p.get("list"))
        .and_then(|l| l.as_array())
        .ok_or("mios.toml has no [build.phases].list")?;
    let row = rows
        .iter()
        .find(|r| r.get("script").and_then(|s| s.as_str()) == Some(script))
        .ok_or_else(|| format!("no [build.phases] row for {script}"))?;
    let target = row
        .get("wants_target")
        .and_then(|t| t.as_str())
        .unwrap_or("multi-user.target")
        .to_string();
    let units: Vec<String> = row
        .get("units")
        .and_then(|u| u.as_array())
        .ok_or_else(|| format!("{script}: enable-wants row declares no units"))?
        .iter()
        .map(|u| u.as_str().map(str::to_string))
        .collect::<Option<_>>()
        .ok_or_else(|| format!("{script}: units must be strings"))?;
    if units.is_empty() {
        return Err(format!("{script}: enable-wants row declares no units"));
    }
    for name in units.iter().chain(std::iter::once(&target)) {
        if name.is_empty() || name.contains('/') || name.starts_with('.') {
            return Err(format!("{script}: unit name {name:?} is not a bare unit name"));
        }
    }
    Ok(Plan { target, units })
}

/// Link each present unit into `<unit_dir>/<target>.wants`; returns the names it linked.
#[cfg(unix)]
pub fn apply(plan: &Plan, unit_dir: &Path) -> Result<Vec<String>, String> {
    let wants = unit_dir.join(format!("{}.wants", plan.target));
    std::fs::create_dir_all(&wants).map_err(|e| format!("{}: {e}", wants.display()))?;
    let mut linked = Vec::new();
    for unit in &plan.units {
        if !unit_dir.join(unit).is_file() {
            eprintln!("[WARN] {unit} not found, skipping enablement");
            continue;
        }
        let link = wants.join(unit);
        match std::fs::remove_file(&link) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", link.display())),
        }
        std::os::unix::fs::symlink(format!("../{unit}"), &link)
            .map_err(|e| format!("{}: {e}", link.display()))?;
        println!("[OK] Enabled {unit}");
        linked.push(unit.clone());
    }
    Ok(linked)
}

#[cfg(not(unix))]
pub fn apply(_plan: &Plan, _unit_dir: &Path) -> Result<Vec<String>, String> {
    Err("enable-wants links units on a Linux image build only".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: &str = r#"[build.phases]
list = [{ script = "47-x.sh", units = ["a.service", "b.timer"] }, { script = "53-y.sh", units = [] }, { script = "54-z.sh", units = ["../etc/x"] }]"#;

    #[test]
    fn reads_units_and_default_target() {
        let p = plan(ROW, "47-x.sh").unwrap();
        assert_eq!(p.target, "multi-user.target");
        assert_eq!(p.units, ["a.service", "b.timer"]);
    }

    #[test]
    fn rejects_empty_missing_and_path_units() {
        assert!(plan(ROW, "53-y.sh").is_err());
        assert!(plan(ROW, "54-z.sh").is_err());
        assert!(plan(ROW, "nope.sh").is_err());
    }
}
