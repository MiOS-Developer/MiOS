// AI-hint: Native `check` verb of the dotfiles projector (task 2013): drift compare + orphan-template floor.
// AI-related: usr/libexec/mios/mios-dotfiles-render (cmd_check), src/mios-rs/miosd/src/dotfiles/project.rs, automation/98-drift-checks.sh
//! Byte-compat port of the engine's `cmd_check`: every diagnostic line, the FAIL/PASS
//! trailer and the 0/1 exit code match the Python engine. Reads the vendor SSOT tier
//! under `root` only (the same tier `render` uses).

use super::json_merge::{self, Json};
use super::project::{self, Ssot};
use super::registry::{EdgeProp, Registry, Surface, SurfaceKind};
use super::{merge, template};
use regex::Regex;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const TAG: &str = "[mios-dotfiles-render]";

/// Python `repr(str)` for the committed/projected excerpts.
pub fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python `str.splitlines()` (no keepends).
pub fn splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut iter = s.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        let brk = matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}');
        if !brk {
            continue;
        }
        out.push(&s[start..i]);
        let mut end = i + c.len_utf8();
        if c == '\r' {
            if let Some(&(j, '\n')) = iter.peek() {
                iter.next();
                end = j + 1;
            }
        }
        start = end;
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// First differing line (0-based) between projected and committed text.
fn drift_line(want: &str, got: &str) -> String {
    let (wl, gl) = (splitlines(want), splitlines(got));
    let ln = (0..wl.len().max(gl.len()))
        .find(|&i| i >= wl.len() || i >= gl.len() || wl[i] != gl[i])
        .unwrap_or(0);
    let pick = |v: &Vec<&str>| v.get(ln).map(|l| py_repr(l.trim())).unwrap_or_else(|| "'<eof>'".to_string());
    format!("line {}: committed={} projected={}", ln + 1, pick(&gl), pick(&wl))
}

/// `os.path.normpath` for relative registry paths.
fn normpath(p: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." if matches!(parts.last(), Some(l) if *l != "..") => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() { ".".into() } else { parts.join("/") }
}

fn dirname(p: &str) -> &str {
    p.rfind('/').map(|i| &p[..i]).unwrap_or("")
}

fn edge_value_ok(v: &str) -> bool {
    let token = Regex::new(r"@MIOS:[a-z0-9_.-]+@(?:px)?").expect("static token regex");
    let glue = Regex::new(r"!important|calc\(-1 \*|\)|\s").expect("static glue regex");
    token.is_match(v) && glue.replace_all(&token.replace_all(v, ""), "").is_empty()
}

fn edge_scoped(surface: &Surface, ep: &EdgeProp, props: &Regex, scope: &Regex, tmpl: &str) -> Vec<String> {
    let comments = Regex::new(r"(?s)/\*.*?\*/").expect("static comment regex");
    let rule = Regex::new(r"([^{}]+)\{([^{}]*)\}").expect("static rule regex");
    let full = Regex::new(&format!("^(?:{})$", props.as_str())).expect("property alternation regex");
    let (mut drift, mut seen) = (Vec::new(), false);
    for m in rule.captures_iter(&comments.replace_all(tmpl, "")) {
        let sels: Vec<&str> = m[1].split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        let scoped: Vec<&str> = sels.iter().copied().filter(|s| scope.is_match(s)).collect();
        if !scoped.is_empty() || m[2].contains("@MIOS:edge.") {
            for s in sels.iter().filter(|s| !scoped.contains(s)) {
                drift.push(format!("edge-scope {}: {}: {s}", surface.name, ep.name));
            }
        }
        if scoped.is_empty() {
            continue;
        }
        seen = true;
        for decl in m[2].split(';') {
            let (prop, val) = decl.split_once(':').unwrap_or((decl, ""));
            if !val.is_empty() && full.is_match(prop.trim()) && !edge_value_ok(val.trim()) {
                drift.push(format!("edge-literal {}: {}: {}: {}", surface.name, ep.name, prop.trim(), val.trim()));
            }
        }
    }
    if !seen {
        drift.push(format!(
            "edge-literal {}: {}: <absent> (no rule matches its scope in {})",
            surface.name, ep.name, surface.template
        ));
    }
    drift
}

fn edge_literals(surface: &Surface, tmpl: &str) -> Vec<String> {
    let mut drift = Vec::new();
    for ep in surface.edge_props.iter().flatten() {
        let Ok(rx) = Regex::new(&ep.regex) else {
            drift.push(format!("edge-literal {}: {}: <bad regex {}>", surface.name, ep.name, ep.regex));
            continue;
        };
        if let Some(scope) = &ep.scope {
            match Regex::new(scope) {
                Ok(sc) => drift.extend(edge_scoped(surface, ep, &rx, &sc, tmpl)),
                Err(_) => drift.push(format!("edge-literal {}: {}: <bad scope {scope}>", surface.name, ep.name)),
            }
            continue;
        }
        let values: Vec<String> = rx
            .captures_iter(tmpl)
            .filter_map(|c| c.get(1).map(|g| g.as_str().trim().to_string()))
            .collect();
        if values.is_empty() {
            drift.push(format!(
                "edge-literal {}: {}: <absent> (edge_props regex matches nothing in {})",
                surface.name, ep.name, surface.template
            ));
        }
        for v in values {
            let ok = match &ep.pin {
                Some(pin) => &v == pin,
                None => edge_value_ok(&v),
            };
            if !ok {
                drift.push(format!("edge-literal {}: {}: {v}", surface.name, ep.name));
            }
        }
    }
    drift
}

fn str_list(merged: &toml::Value, key: &str) -> Vec<String> {
    merged
        .get("dotfiles")
        .and_then(|d| d.get("vscode"))
        .and_then(|v| v.get(key))
        .and_then(toml::Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

fn vscode_settings_path(rel: &str) -> Option<&'static [&'static str]> {
    if rel.ends_with(".code-workspace") {
        Some(&["settings"])
    } else if rel.rsplit('/').next() == Some("devcontainer.json") {
        Some(&["customizations", "vscode", "settings"])
    } else {
        None
    }
}

fn obj_get<'a>(j: &'a Json, key: &str) -> Option<&'a Json> {
    match j {
        Json::Obj(kv) => kv.iter().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

/// ADR-0024: a `[dotfiles.vscode]` banned key on a client-portable surface is drift.
fn check_vscode_client_surfaces(root: &Path, merged: &toml::Value, drift: &mut Vec<String>) {
    let mut banned: HashMap<String, &str> = HashMap::new();
    for (list, why) in [
        ("unregistered_keys", "unregistered"),
        ("user_only_keys", "User-settings-only"),
        ("desktop_only_keys", "desktop-only"),
    ] {
        for k in str_list(merged, list) {
            banned.insert(k, why);
        }
    }
    if banned.is_empty() {
        return;
    }
    let canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let bootstrap: PathBuf = std::env::var_os("MIOS_BOOTSTRAP_ROOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| canon.join("../mios-bootstrap"));
    let mut surfaces: Vec<(PathBuf, String)> = str_list(merged, "client_portable_surfaces")
        .into_iter()
        .map(|r| (canon.clone(), r))
        .collect();
    surfaces.extend(str_list(merged, "bootstrap_client_portable_surfaces").into_iter().map(|r| (bootstrap.clone(), r)));
    for (base, rel) in surfaces {
        let path = base.join(&rel);
        let Some(key_path) = vscode_settings_path(&rel) else { continue };
        if !path.is_file() {
            continue;
        }
        let norm = normpath(&base.to_string_lossy().replace('\\', "/"));
        let label = format!("{}/{rel}", norm.rsplit('/').next().unwrap_or(""));
        let text = fs::read_to_string(&path).unwrap_or_default();
        let doc = match json_merge::parse(&json_merge::jsonc_to_json(&text)) {
            Ok(d) => d,
            Err(e) => {
                drift.push(format!("vscode-client-surface {label}: did not parse as JSON ({e})"));
                continue;
            }
        };
        let mut cur = Some(&doc);
        for part in key_path {
            cur = cur.and_then(|c| obj_get(c, part));
        }
        if let Some(Json::Obj(kv)) = cur {
            for (k, _) in kv {
                if let Some(why) = banned.get(k) {
                    drift.push(format!(
                        "vscode-client-surface {label}: {why} key {k} must not reach a client-portable surface (ADR-0024, mios.toml [dotfiles.vscode]) -- re-run mios-gen sync-dotfiles"
                    ));
                }
            }
        }
    }
}

fn orphan_templates(root: &Path, registry: &Registry, drift: &mut Vec<String>) {
    let registered: BTreeSet<String> = registry.surfaces().iter().map(|s| normpath(&s.template)).collect();
    let dirs: BTreeSet<&str> = registered.iter().map(|p| dirname(p)).collect();
    for td in dirs {
        let abs = root.join(td);
        let Ok(rd) = fs::read_dir(&abs) else { continue };
        let mut names: Vec<String> = rd.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect();
        names.sort();
        for fn_ in names.into_iter().filter(|n| n.ends_with(".tmpl")) {
            let rel = normpath(&format!("{td}/{fn_}"));
            if !registered.contains(&rel) {
                drift.push(format!(
                    "ORPHAN TEMPLATE {rel}: no [dotfiles.registry.*] surface references it -- a surface was de-registered (silent de-gate)"
                ));
            }
        }
    }
}

/// The committed bytes of any surface kind; `None` = the mode projects nothing.
fn derive_any(root: &Path, ssot: &Ssot, surface: &Surface) -> Result<Option<String>, String> {
    match surface.kind {
        SurfaceKind::Template => project::derive(root, ssot, surface).map(Some),
        SurfaceKind::ModeSelect => {
            let mut cur = Some(&ssot.merged);
            for part in surface.mode_key.as_deref().unwrap_or("").split('.') {
                cur = cur.and_then(|c| c.get(part));
            }
            Ok(cur.and_then(toml::Value::as_str).and_then(|m| surface.modes.get(m)).cloned())
        }
        SurfaceKind::JsonMerge => {
            let tmpl = fs::read_to_string(root.join(&surface.template)).map_err(|e| format!("{}: {e}", surface.template))?;
            let resolved: HashMap<String, String> =
                project::resolved_for(ssot, surface.section.as_deref())?.into_iter().collect();
            let owned = template::render_text(&tmpl, &resolved, &ssot.merged, template::LiteralStyle::Conf)
                .map_err(|e| format!("{}: {e}", surface.name))?;
            let fx = surface.fixture.as_ref().ok_or_else(|| format!("{}: merge fixture is missing", surface.name))?;
            let base = fs::read_to_string(root.join(&fx.base)).map_err(|e| format!("{}: {e}", fx.base))?;
            json_merge::json_merge(&owned, &base).map(Some).map_err(|e| e.message)
        }
        _ => merge::derive_merge(root, surface, &ssot.config, Some(&ssot.merged))
            .map(Some)
            .map_err(|e| e.message),
    }
}

/// A trailing `*` selects every registered surface with that prefix; no hit is exit 2.
fn expand_names(registry: &Registry, names: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for name in names {
        if let Some(prefix) = name.strip_suffix('*') {
            let hit: Vec<_> = registry.surfaces().iter().filter(|s| s.name.starts_with(prefix)).collect();
            if hit.is_empty() {
                return Err(format!("{} selects no registered surface", py_repr(name)));
            }
            out.extend(hit.iter().map(|s| s.name.clone()));
        } else {
            out.push(name.clone());
        }
    }
    Ok(out)
}

/// Drift lines the Python engine reports for one surface (surfaces with Python-only tokens).
fn engine_drift(root: &Path, name: &str) -> Result<Vec<String>, String> {
    let local = root.join("usr/libexec/mios/mios-dotfiles-render");
    let engine = if local.is_file() { local } else { super::engine_path().map_err(|e| e.to_string())? };
    // The engine's ROOT is $MIOS_THEME_ROOT, else its own location: pin it, or an engine found
    // outside `root` (the installed copy) would report on its own tree instead of this one.
    let output = std::process::Command::new(&engine)
        .args(["check", name])
        .env("MIOS_THEME_ROOT", root)
        .output()
        .map_err(|e| format!("cannot exec {}: {e}", engine.display()))?;
    Ok(String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter_map(|l| l.strip_prefix("    ").map(str::to_owned))
        .collect())
}

/// `check [names...]`: 0 clean, 1 drift, 2 bad selector.
pub fn check(root: &Path, names: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let loaded = Ssot::from_root(root).and_then(|s| Registry::from_root(root).map(|r| (s, r)));
    let (ssot, registry) = match loaded {
        Ok(v) => v,
        Err(e) => {
            let _ = writeln!(err, "{TAG} FATAL: {e}");
            return 3;
        }
    };
    let names = match expand_names(&registry, names) {
        Ok(n) => n,
        Err(e) => {
            let _ = writeln!(err, "{TAG} FATAL: {e}");
            return 2;
        }
    };
    let mut drift: Vec<String> = Vec::new();
    if names.is_empty() {
        check_vscode_client_surfaces(root, &ssot.merged, &mut drift);
        orphan_templates(root, &registry, &mut drift);
    }
    let enforce = ssot
        .merged
        .get("theme")
        .and_then(|t| t.get("edge"))
        .and_then(|e| e.get("enforce"))
        .and_then(toml::Value::as_bool)
        == Some(true);
    let selected: Vec<&Surface> = if names.is_empty() {
        registry.surfaces().iter().collect()
    } else {
        let mut v = Vec::new();
        for n in &names {
            match registry.get(n) {
                Some(s) => v.push(s),
                None => {
                    let _ = writeln!(err, "{TAG} FATAL: unknown surface {}", py_repr(n));
                    return 1;
                }
            }
        }
        v
    };
    for surface in selected {
        let name = &surface.name;
        let tmpl_abs = root.join(&surface.template);
        let art_rel = match surface.committed_path() {
            Ok(p) => p,
            Err(e) => {
                let _ = writeln!(err, "{TAG} FATAL: {e}");
                return 3;
            }
        };
        let art_abs = root.join(art_rel);
        if !tmpl_abs.is_file() {
            if surface.edge_props.is_some() {
                drift.push(format!("{name}: edge surface template missing ({})", surface.template));
            }
            continue;
        }
        // Python-only regex syntax (lookaround) is not in the regex crate: delegate the whole surface.
        let py_only = enforce
            && surface.edge_props.iter().flatten().any(|ep| {
                Regex::new(&ep.regex).is_err() || ep.scope.as_deref().is_some_and(|sc| Regex::new(sc).is_err())
            });
        if py_only {
            match engine_drift(root, name) {
                Ok(lines) => drift.extend(lines),
                Err(e) => {
                    let _ = writeln!(err, "{TAG} FATAL: {name}: {e}");
                    return 1;
                }
            }
            continue;
        }
        if enforce {
            drift.extend(edge_literals(surface, &fs::read_to_string(&tmpl_abs).unwrap_or_default()));
        }
        if !art_abs.is_file() {
            drift.push(format!("{name}: artifact missing ({art_rel})"));
            continue;
        }
        let want = match derive_any(root, &ssot, surface) {
            Ok(Some(w)) => w,
            Ok(None) => continue,
            Err(e) if e.contains("unknown theme/dotfile token") => {
                // bridge.* / json.* tokens resolve in the Python engine only: delegate this surface.
                match engine_drift(root, name) {
                    Ok(lines) => drift.extend(lines),
                    Err(e) => {
                        let _ = writeln!(err, "{TAG} FATAL: {name}: {e}");
                        return 1;
                    }
                }
                continue;
            }
            Err(e) => {
                let _ = writeln!(err, "{TAG} FATAL: {name}: {e}");
                return 1;
            }
        };
        let got = fs::read_to_string(&art_abs).unwrap_or_default();
        if want != got {
            drift.push(format!(
                "{name}: {art_rel} drifted from SSOT projection ({})",
                drift_line(&want, &got)
            ));
        }
    }
    for d in &drift {
        let _ = writeln!(err, "    {d}");
    }
    if !drift.is_empty() {
        let _ = writeln!(
            err,
            "{TAG} FAIL: {} surface(s) drifted -- re-run `mios-sync-theme` / `mios-gen sync-dotfiles` (or fix the template) so every surface projects from the SSOT",
            drift.len()
        );
        return 1;
    }
    let n = registry.surfaces().iter().filter(|s| root.join(&s.template).is_file()).count();
    let _ = writeln!(out, "{TAG} PASS: {n} theme surface(s) match the SSOT projection");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repr_and_splitlines_match_python() {
        assert_eq!(py_repr("a'b"), "\"a'b\"");
        assert_eq!(py_repr("it's \"x\""), "'it\\'s \"x\"'");
        assert_eq!(py_repr("nope-*"), "'nope-*'", "a selector is quoted the way the engine's FATAL line quotes it");
        assert_eq!(splitlines("a\r\nb\rc\n"), ["a", "b", "c"]);
        assert_eq!(normpath("a/./b/../c.tmpl"), "a/c.tmpl");
    }

    #[test]
    fn drift_line_reports_first_difference_and_eof() {
        assert_eq!(drift_line("a\nb\n", "a\nc\n"), "line 2: committed='c' projected='b'");
        assert_eq!(drift_line("a\nb\n", "a\n"), "line 2: committed='<eof>' projected='b'");
    }
}
