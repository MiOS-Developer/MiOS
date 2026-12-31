// AI-hint: Generates the system and user 90-mios.preset rosters from [units.<name>].enable/.scope/.preset_comment/.external and the [presets.<scope>] layout tables.
//! `mios-unit-gen --emit-preset`: the enablement roster is data in the SSOT.
//!
//! Per unit (`[units."<name>"]`): `enable` (bool, required for a rostered unit),
//! `scope` (`system` default | `user`), `preset_comment` (the comment block that
//! sits above the decision; `comment` is already the unit file's own header),
//! `external` (true: the unit is shipped by an upstream package, MiOS only
//! toggles it, so no unit body is authored).
//! Layout (`[presets.<scope>]`): `header` (text before the first decision),
//! `order` (unit names; a name may repeat, a `|text` item is emitted verbatim,
//! `|` alone is a blank line), `footer` (text after the last decision).
//! The HA backend block stays owned by `render_ha_backend_preset`.

use crate::{render_ha_backend_preset, UnitGenError};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const SCOPES: [(&str, &str); 2] = [
    ("system", "usr/lib/systemd/system-preset/90-mios.preset"),
    ("user", "usr/lib/systemd/user-preset/90-mios.preset"),
];

fn fail<T>(msg: String) -> Result<T, UnitGenError> {
    Err(UnitGenError::GoldenMaster(msg))
}

/// Targets only the system manager reaches; a user unit installed there never starts.
const SYSTEM_ONLY_TARGETS: [&str; 4] = [
    "multi-user.target",
    "sysinit.target",
    "basic.target",
    "network-online.target",
];

/// Why the user manager could not start what the settings give it: a unit installed into a target
/// only the system reaches, or an enabled one that `root` neither ships nor declares.
fn user_scope_faults(doc: &toml::Value, root: &Path) -> Vec<String> {
    let table = |key: &str| doc.get(key).and_then(toml::Value::as_table);
    let declared = table("user_units");
    let mut bad = Vec::new();
    for (name, unit) in declared.into_iter().flatten() {
        let wanted = unit.get("Install").and_then(|i| i.get("WantedBy"));
        let targets: Vec<&str> = match wanted {
            Some(toml::Value::Array(a)) => a.iter().filter_map(toml::Value::as_str).collect(),
            other => other.and_then(toml::Value::as_str).into_iter().collect(),
        };
        for target in targets.iter().flat_map(|t| t.split_whitespace()) {
            if SYSTEM_ONLY_TARGETS.contains(&target) {
                bad.push(format!("[user_units.\"{name}\"] installs into {target}; use default.target or graphical-session.target"));
            }
        }
    }
    for (name, unit) in table("units").into_iter().flatten() {
        let on = |key: &str| unit.get(key).and_then(toml::Value::as_bool) == Some(true);
        let user = unit.get("scope").and_then(toml::Value::as_str) == Some("user");
        let known = declared.is_some_and(|d| d.contains_key(name))
            || root.join("usr/lib/systemd/user").join(name).is_file();
        if user && on("enable") && !on("external") && !known {
            bad.push(format!("[units.\"{name}\"] is enabled for users, but ships no file under usr/lib/systemd/user"));
        }
    }
    bad
}

/// Render `[(scope, bytes)]` for every preset scope from the SSOT text.
pub fn render_presets(ssot: &str) -> Result<Vec<(&'static str, String)>, UnitGenError> {
    let doc: toml::Value = toml::from_str(ssot)?;
    let units = doc.get("units").and_then(toml::Value::as_table);
    for (name, unit) in units.into_iter().flatten() {
        let s = unit.get("scope").and_then(toml::Value::as_str);
        if unit.get("scope").is_some() && !s.is_some_and(|s| SCOPES.iter().any(|(k, _)| *k == s)) {
            return fail(format!(
                "[units.\"{name}\"].scope must be system or user, not {:?}",
                unit.get("scope")
            ));
        }
    }
    let mut out = Vec::new();
    for (scope, _) in SCOPES {
        let layout = doc
            .get("presets")
            .and_then(|p| p.get(scope))
            .ok_or_else(|| UnitGenError::GoldenMaster(format!("[presets.{scope}] is required")))?;
        let text = |key: &str| layout.get(key).and_then(toml::Value::as_str).unwrap_or("");
        let order = layout
            .get("order")
            .and_then(toml::Value::as_array)
            .ok_or_else(|| {
                UnitGenError::GoldenMaster(format!("[presets.{scope}].order must be an array"))
            })?;
        let mut body = String::from(text("header"));
        let mut seen = HashSet::new();
        for item in order {
            let item = item.as_str().ok_or_else(|| {
                UnitGenError::GoldenMaster(format!("[presets.{scope}].order holds a non-string"))
            })?;
            if let Some(raw) = item.strip_prefix('|') {
                body.push_str(raw);
                body.push('\n');
                continue;
            }
            let unit = units.and_then(|u| u.get(item)).ok_or_else(|| {
                UnitGenError::GoldenMaster(format!(
                    "[presets.{scope}].order names {item:?} with no [units.\"{item}\"]"
                ))
            })?;
            let unit_scope = unit
                .get("scope")
                .and_then(toml::Value::as_str)
                .unwrap_or("system");
            if !SCOPES.iter().any(|(s, _)| *s == unit_scope) {
                return fail(format!(
                    "[units.\"{item}\"].scope must be system or user, not {unit_scope:?}"
                ));
            }
            if unit_scope != scope {
                return fail(format!(
                    "[units.\"{item}\"] has scope {unit_scope} but is ordered in [presets.{scope}]"
                ));
            }
            let enable = unit
                .get("enable")
                .and_then(toml::Value::as_bool)
                .ok_or_else(|| {
                    UnitGenError::GoldenMaster(format!(
                        "[units.\"{item}\"].enable must be a boolean"
                    ))
                })?;
            if item.is_empty() || item.contains(char::is_whitespace) {
                return fail(format!("unit name {item:?} is not a preset token"));
            }
            if seen.insert(item) {
                if let Some(c) = unit.get("preset_comment").and_then(toml::Value::as_str) {
                    body.push_str(c);
                    if !c.ends_with('\n') {
                        body.push('\n');
                    }
                }
            }
            body.push_str(if enable { "enable " } else { "disable " });
            body.push_str(item);
            body.push('\n');
        }
        body.push_str(text("footer"));
        // A rostered unit with no [presets] placement would silently vanish
        // (the mios-ai-firstboot incident): reject it.
        if let Some(units) = units {
            for (name, unit) in units {
                if unit.get("enable").is_some()
                    && unit
                        .get("scope")
                        .and_then(toml::Value::as_str)
                        .unwrap_or("system")
                        == scope
                    && !order.iter().any(|o| o.as_str() == Some(name))
                {
                    return fail(format!(
                        "[units.\"{name}\"].enable is set but [presets.{scope}].order omits it"
                    ));
                }
            }
        }
        if scope == "system" {
            body = render_ha_backend_preset(ssot, &body)?;
        }
        out.push((scope, body));
    }
    Ok(out)
}

fn first_diff(a: &str, b: &str) -> String {
    for (i, (x, y)) in a.lines().zip(b.lines()).enumerate() {
        if x != y {
            return format!("line {}: committed {x:?} != generated {y:?}", i + 1);
        }
    }
    format!(
        "line count: committed {} != generated {}",
        a.lines().count(),
        b.lines().count()
    )
}

/// CLI: `--emit-preset [--root R] (--out DIR | --check)`. Returns the exit code.
pub fn run(args: &[String], root: &Path) -> i32 {
    let value = |opt: &str| {
        args.iter()
            .position(|a| a == opt)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let ssot = match fs::read_to_string(root.join("usr/share/mios/mios.toml")) {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "mios-unit-gen: cannot read SSOT under {}: {e}",
                root.display()
            );
            return 1;
        }
    };
    let rendered = match render_presets(&ssot) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("mios-unit-gen --emit-preset: {e}");
            return 1;
        }
    };
    let faults = toml::from_str(&ssot).map_or_else(
        |e: toml::de::Error| vec![e.to_string()],
        |doc| user_scope_faults(&doc, root),
    );
    if !faults.is_empty() {
        eprintln!("mios-unit-gen --emit-preset: {}", faults.join("\n"));
        return 1;
    }
    if args.iter().any(|a| a == "--check") {
        let mut bad = 0;
        for ((scope, text), (_, rel)) in rendered.iter().zip(SCOPES) {
            match fs::read_to_string(root.join(rel)) {
                Ok(c) if c == *text => println!("preset {scope}: in sync"),
                Ok(c) => {
                    eprintln!("preset {scope} DRIFTED ({rel}): {}", first_diff(&c, text));
                    bad = 1;
                }
                Err(e) => {
                    eprintln!("preset {scope}: cannot read {rel}: {e}");
                    bad = 1;
                }
            }
        }
        return bad;
    }
    // --write regenerates the committed rosters in place (the build step); --out DIR is the scratch form.
    let write = args.iter().any(|a| a == "--write");
    let Some(out) = value("--out").or_else(|| write.then(|| root.display().to_string())) else {
        eprintln!("mios-unit-gen --emit-preset: pass --out DIR, --write or --check");
        return 2;
    };
    for (scope, text) in &rendered {
        let target = match SCOPES.iter().find(|(s, _)| s == scope) {
            Some((_, rel)) if write => PathBuf::from(&out).join(rel),
            _ => PathBuf::from(&out).join(scope).join("90-mios.preset"),
        };
        let dir = target.parent().map(Path::to_path_buf).unwrap_or_default();
        let written = fs::create_dir_all(&dir).and_then(|_| fs::write(&target, text));
        if let Err(e) = written {
            eprintln!("mios-unit-gen --emit-preset: {}: {e}", dir.display());
            return 1;
        }
    }
    0
}
