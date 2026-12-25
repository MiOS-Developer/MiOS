// AI-hint: Projects [user_preset] from the SSOT onto usr/lib/systemd/user-preset/90-mios.preset, the preset of the per-user systemd instance, and refuses user units that would install into a system-scope target.
// AI-related: usr/share/mios/mios.toml, usr/lib/systemd/user-preset/90-mios.preset, usr/share/containers/systemd/users/
// AI-functions: render_user_preset, user_scope_violations, USER_PRESET
//! The user manager is its own scope: its preset file is not the system one, and a user unit is
//! wanted by `default.target` or `graphical-session.target`, never `multi-user.target`.

use crate::UnitGenError;
use serde::Deserialize;
use std::path::Path;

pub const USER_PRESET: &str = "usr/lib/systemd/user-preset/90-mios.preset";
/// Targets only the system manager reaches; a user unit installed there never starts.
const SYSTEM_ONLY_TARGETS: [&str; 4] =
    ["multi-user.target", "sysinit.target", "basic.target", "network-online.target"];

#[derive(Deserialize)]
struct Entry {
    #[serde(default)]
    join: bool,
    comment: Option<String>,
    #[serde(default)]
    enable: Vec<String>,
}

#[derive(Deserialize)]
struct UserPreset {
    header: String,
    #[serde(default)]
    entry: Vec<Entry>,
}

fn fail(msg: String) -> UnitGenError {
    UnitGenError::GoldenMaster(msg)
}

/// Why a user unit or the user preset must not be projected, one line each. `root` (when given)
/// is the tree whose `usr/lib/systemd/user` must ship every preset unit.
pub fn user_scope_violations(ssot: &str, root: Option<&Path>) -> Result<Vec<String>, UnitGenError> {
    let doc: toml::Value = toml::from_str(ssot)?;
    let mut bad = Vec::new();
    let declared = doc.get("user_units").and_then(|v| v.as_table());
    if let Some(units) = declared {
        for (name, unit) in units {
            let wanted = unit.get("Install").and_then(|i| i.get("WantedBy"));
            let targets: Vec<&str> = match wanted {
                Some(toml::Value::String(s)) => s.split_whitespace().collect(),
                Some(toml::Value::Array(a)) => a.iter().filter_map(|v| v.as_str()).collect(),
                _ => Vec::new(),
            };
            for t in targets {
                if SYSTEM_ONLY_TARGETS.contains(&t) {
                    bad.push(format!("[user_units.\"{name}\"] installs into {t}; use default.target or graphical-session.target"));
                }
            }
        }
    }
    if let (Some(root), Some(preset)) = (root, doc.get("user_preset")) {
        let preset: UserPreset = preset.clone().try_into().map_err(|e| fail(format!("[user_preset]: {e}")))?;
        for unit in preset.entry.iter().flat_map(|e| &e.enable) {
            let shipped = root.join("usr/lib/systemd/user").join(unit).is_file()
                || declared.is_some_and(|d| d.contains_key(unit));
            if !shipped {
                bad.push(format!("[user_preset] enables {unit}, which ships no file under usr/lib/systemd/user"));
            }
        }
    }
    Ok(bad)
}

/// The preset file: the SSOT header, then each entry's comment and `enable` lines in order.
pub fn render_user_preset(ssot: &str) -> Result<String, UnitGenError> {
    let doc: toml::Value = toml::from_str(ssot)?;
    let table = doc.get("user_preset").ok_or_else(|| fail("[user_preset] is not declared in the SSOT".into()))?;
    let preset: UserPreset = table.clone().try_into().map_err(|e| fail(format!("[user_preset]: {e}")))?;
    let mut out = preset.header.clone();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    for entry in &preset.entry {
        for unit in &entry.enable {
            if !unit.contains('.') || unit.contains(char::is_whitespace) || unit.contains('/') {
                return Err(fail(format!("[user_preset] unit name {unit:?} is not a unit")));
            }
        }
        if !entry.join {
            out.push('\n');
        }
        if let Some(c) = &entry.comment {
            out.push_str(c);
            out.push('\n');
        }
        for unit in &entry.enable {
            out.push_str(&format!("enable {unit}\n"));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SSOT: &str = "[user_preset]\nheader = \"# h\\n\"\n[[user_preset.entry]]\njoin = true\ncomment = \"# c\"\nenable = [\"a.service\"]\n[[user_preset.entry]]\nenable = [\"b.timer\"]\n";

    #[test]
    fn renders_header_comment_and_enable_lines() {
        assert_eq!(render_user_preset(SSOT).unwrap(), "# h\n# c\nenable a.service\n\nenable b.timer\n");
    }

    #[test]
    fn refuses_bad_unit_names_and_system_targets() {
        assert!(render_user_preset(&SSOT.replace("a.service", "a b")).is_err());
        let bad = "[user_units.\"x.service\".Install]\nWantedBy = \"multi-user.target\"\n";
        assert_eq!(user_scope_violations(bad, None).unwrap().len(), 1);
        let ok = "[user_units.\"x.service\".Install]\nWantedBy = \"default.target\"\n";
        assert!(user_scope_violations(ok, None).unwrap().is_empty());
        let empty = tempfile::tempdir().unwrap();
        let missing = user_scope_violations(SSOT, Some(empty.path())).unwrap();
        assert!(
            missing.len() == 2 && missing[0].contains("enables a.service, which ships no file"),
            "{missing:?}"
        );
    }

    #[test]
    fn the_shipped_user_units_stay_in_the_user_scope() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let ssot = std::fs::read_to_string(root.join("usr/share/mios/mios.toml")).unwrap();
        assert_eq!(
            user_scope_violations(&ssot, Some(&root)).unwrap(),
            Vec::<String>::new()
        );
    }
}
