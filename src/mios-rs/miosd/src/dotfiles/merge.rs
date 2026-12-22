// AI-hint: Native derive for the ini-merge, ssh-merge and registry dotfile kinds (byte-parity with mios-dotfiles-render).
// AI-related: usr/libexec/mios/mios-dotfiles-render, src/mios-rs/miosd/src/dotfiles/template.rs, usr/share/mios/theme/fixtures
//! Offline derive for the three non-JSON merge kinds. Foreign lines are kept
//! byte-for-byte; only the keys the surface template emits are upserted.
//!
//! The `*_text` functions are pure (text in, text out) and serve both the
//! offline gate (`fixture.base`) and a live apply (the current file content).

use super::registry::{Surface, SurfaceKind};
use super::template::{colors, render_text, LiteralStyle};
use mios_config::MiosConfig;
use regex::Regex;
use std::collections::HashMap;
use std::fmt;
use std::path::Path;

/// A derive failure; `exit_code` mirrors the Python renderer's exit status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeError {
    pub exit_code: i32,
    pub message: String,
}

impl MergeError {
    fn fatal(message: String) -> Self {
        Self {
            exit_code: 3,
            message,
        }
    }
}

impl fmt::Display for MergeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MergeError {}

type Res<T> = Result<T, MergeError>;

/// Write policy for a PRESENT owned key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    SeedOrEnforce,
    Enforce,
    SeedOnly,
}

impl Policy {
    pub fn parse(policy: Option<&str>) -> Self {
        match policy {
            Some("enforce") => Self::Enforce,
            Some("seed-only") => Self::SeedOnly,
            _ => Self::SeedOrEnforce,
        }
    }
}

#[derive(Debug, Clone)]
enum Kind {
    Other,
    /// INI `[section "sub"]` header, or an ssh `Host` line (section = host).
    Header {
        section: String,
        sub: Option<String>,
    },
    Kv {
        section: String,
        sub: Option<String>,
        key: String,
        lead: String,
        sep: String,
        eol: String,
    },
}

#[derive(Debug, Clone)]
struct Rec {
    raw: String,
    kind: Kind,
}

type GKey = (String, Option<String>, String);

/// Python `str.splitlines(keepends=True)` for the separators a config can carry.
fn split_lines(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => {
                out.push(&text[start..=i]);
                start = i + 1;
            }
            b'\r' => {
                let end = if bytes.get(i + 1) == Some(&b'\n') {
                    i + 1
                } else {
                    i
                };
                out.push(&text[start..=end]);
                i = end;
                start = end + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

fn eol_of(raw: &str) -> String {
    raw[raw.trim_end_matches(['\r', '\n']).len()..].to_string()
}

fn default_eol(model: &[Rec]) -> String {
    model
        .iter()
        .map(|rec| eol_of(&rec.raw))
        .find(|eol| !eol.is_empty())
        .unwrap_or_else(|| "\n".to_string())
}

fn is_blank(raw: &str) -> bool {
    raw.trim_end_matches(['\r', '\n']).trim().is_empty()
}

fn render(model: &[Rec]) -> String {
    model.iter().map(|rec| rec.raw.as_str()).collect()
}

struct IniRx {
    section: Regex,
    kv: Regex,
}

fn ini_rx() -> Res<IniRx> {
    let build = |p: &str| Regex::new(p).map_err(|e| MergeError::fatal(format!("regex: {e}")));
    Ok(IniRx {
        section: build(r#"^\s*\[\s*([A-Za-z0-9.-]+)\s*(?:"(.*)")?\s*\]\s*$"#)?,
        kv: build(r"^(\s*)([A-Za-z][A-Za-z0-9-]*)(\s*=\s*)(.*)$")?,
    })
}

/// Parse into the line-model plus an ordered owned-key list (key -> last idx).
fn parse_ini(text: &str, rx: &IniRx) -> (Vec<Rec>, Vec<(GKey, usize)>) {
    let mut model = Vec::new();
    let mut index: Vec<(GKey, usize)> = Vec::new();
    let mut cur: Option<(String, Option<String>)> = None;
    for raw in split_lines(text) {
        let content = raw.trim_end_matches(['\r', '\n']);
        if let Some(m) = rx.section.captures(content) {
            let section = m[1].to_lowercase();
            let sub = m.get(2).map(|s| s.as_str().to_string());
            cur = Some((section.clone(), sub.clone()));
            model.push(Rec {
                raw: raw.to_string(),
                kind: Kind::Header { section, sub },
            });
            continue;
        }
        let stripped = content.trim_start();
        if let (Some(m), Some((sec, sub))) = (rx.kv.captures(content), cur.as_ref()) {
            if !stripped.starts_with(['#', ';']) {
                let key = m[2].to_string();
                let gkey = (sec.clone(), sub.clone(), key.to_lowercase());
                match index.iter_mut().find(|(k, _)| *k == gkey) {
                    Some(slot) => slot.1 = model.len(),
                    None => index.push((gkey, model.len())),
                }
                model.push(Rec {
                    raw: raw.to_string(),
                    kind: Kind::Kv {
                        section: sec.clone(),
                        sub: sub.clone(),
                        key,
                        lead: m[1].to_string(),
                        sep: m[3].to_string(),
                        eol: eol_of(raw),
                    },
                });
                continue;
            }
        }
        model.push(Rec {
            raw: raw.to_string(),
            kind: Kind::Other,
        });
    }
    (model, index)
}

fn find_kv(model: &[Rec], gkey: &GKey) -> Option<usize> {
    let mut found = None;
    for (i, rec) in model.iter().enumerate() {
        if let Kind::Kv {
            section, sub, key, ..
        } = &rec.kind
        {
            if *section == gkey.0 && *sub == gkey.1 && key.to_lowercase() == gkey.2 {
                found = Some(i);
            }
        }
    }
    found
}

fn kv_value(rec: &Rec) -> String {
    match &rec.kind {
        Kind::Kv { lead, sep, key, .. } => {
            let head = format!("{lead}{key}{sep}");
            rec.raw
                .trim_end_matches(['\r', '\n'])
                .strip_prefix(&head)
                .unwrap_or("")
                .to_string()
        }
        _ => String::new(),
    }
}

fn replace_value(rec: &mut Rec, value: &str) {
    if let Kind::Kv {
        lead,
        sep,
        key,
        eol,
        ..
    } = &rec.kind
    {
        rec.raw = format!("{lead}{key}{sep}{value}{eol}");
    }
}

/// Insert after the last non-blank line of the block `[start, end)`.
fn seed_into_block(model: &mut Vec<Rec>, start: usize, end: usize, rec: Rec) {
    let mut at = start + 1;
    for (j, r) in model.iter().enumerate().take(end).skip(start + 1) {
        if !is_blank(&r.raw) {
            at = j + 1;
        }
    }
    model.insert(at, rec);
}

fn block_bounds(model: &[Rec], pred: impl Fn(&Kind) -> bool) -> Option<(usize, usize)> {
    let start = model.iter().position(|r| pred(&r.kind))?;
    let end = (start + 1..model.len())
        .find(|&j| matches!(model[j].kind, Kind::Header { .. }))
        .unwrap_or(model.len());
    Some((start, end))
}

/// Terminate an unterminated last line and add the blank separator.
fn open_new_block(model: &mut Vec<Rec>, eol: &str) {
    if let Some(last) = model.last_mut() {
        if eol_of(&last.raw).is_empty() {
            last.raw.push_str(eol);
        }
        model.push(Rec {
            raw: eol.to_string(),
            kind: Kind::Other,
        });
    }
}

/// One owned key: the rendered value, the template's key spelling, and the
/// SSOT (section, key) that fed it (None for a literal).
#[derive(Debug, Clone)]
pub struct Owned {
    value: String,
    key: String,
    ssot: Option<(String, String)>,
    host_spelling: String,
}

/// What the write policy needs from the settings layers.
pub struct Ctx<'a> {
    pub merged: &'a toml::Value,
    pub vendor: Option<&'a toml::Value>,
    pub resolved: HashMap<String, String>,
    pub section: Option<String>,
}

fn scalar_text(tree: &toml::Value, section: &str, key: &str) -> String {
    let token = format!("{section}.{key}");
    let none = HashMap::new();
    render_text(&format!("@MIOS:{token}@"), &none, tree, LiteralStyle::Conf).unwrap_or_default()
}

impl Ctx<'_> {
    fn operator_set(&self, section: &str, key: &str) -> bool {
        let merged = scalar_text(self.merged, section, key);
        let vendor = self
            .vendor
            .map(|v| scalar_text(v, section, key))
            .unwrap_or_default();
        !merged.is_empty() && merged != vendor
    }

    fn should_write_present(&self, policy: Policy, entry: &Owned) -> bool {
        match policy {
            Policy::Enforce => true,
            Policy::SeedOnly => false,
            Policy::SeedOrEnforce => entry
                .ssot
                .as_ref()
                .is_some_and(|(sec, key)| self.operator_set(sec, key)),
        }
    }

    fn token_to_ssot(&self, token: &str) -> Option<(String, String)> {
        let identity = Some("identity".to_string());
        for sec in [identity, self.section.clone()].into_iter().flatten() {
            if let Some(key) = token.strip_prefix(&format!("{sec}_")) {
                let has = self
                    .merged
                    .get(&sec)
                    .and_then(toml::Value::as_table)
                    .is_some_and(|t| t.contains_key(key));
                if !key.is_empty() && has {
                    return Some((sec, key.to_string()));
                }
            }
        }
        None
    }
}

fn single_token(text: &str) -> Option<String> {
    let rx = Regex::new(r"@MIOS:([a-z0-9_.-]+)@").ok()?;
    let found: Vec<_> = rx.captures_iter(text).collect();
    (found.len() == 1).then(|| found[0][1].to_string())
}

/// The full merged settings tree: typed sections (identity, meta, ...) plus the raw remainder.
pub fn merged_tree(config: &MiosConfig) -> toml::Value {
    let mut table = config.raw.clone();
    if let Ok(toml::Value::Table(full)) = toml::Value::try_from(config) {
        for (key, value) in full {
            table.entry(key).or_insert(value);
        }
    }
    toml::Value::Table(table)
}

/// Token map for a surface: palette, `bg_alpha`, `identity_*`, `<section>_*`.
pub fn resolved_for(config: &MiosConfig, section: Option<&str>) -> Res<HashMap<String, String>> {
    let merged = merged_tree(config);
    let mut map: HashMap<String, String> = colors(config)
        .map_err(|e| MergeError::fatal(e.to_string()))?
        .into_iter()
        .collect();
    let theme = merged.get("theme").and_then(toml::Value::as_table);
    let acrylic = theme
        .and_then(|t| t.get("acrylic"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    let opacity = theme
        .and_then(|t| t.get("opacity"))
        .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
        .unwrap_or(100.0);
    let alpha = if acrylic {
        (opacity.clamp(0.0, 100.0) * 255.0 / 100.0).round_ties_even() as i64
    } else {
        255
    };
    let bg = map.get("bg").cloned().unwrap_or_default();
    map.insert("bg_alpha".into(), format!("{bg}{alpha:02X}"));
    for sec in ["identity"].into_iter().chain(section) {
        let Some(table) = merged.get(sec).and_then(toml::Value::as_table) else {
            continue;
        };
        for (key, value) in table {
            if value.is_table() || value.is_array() {
                continue;
            }
            map.insert(format!("{sec}_{key}"), scalar_text(&merged, sec, key));
        }
    }
    Ok(map)
}

fn render_template(ctx: &Ctx, template: &str) -> Res<String> {
    render_text(template, &ctx.resolved, ctx.merged, LiteralStyle::Conf)
        .map_err(|e| MergeError::fatal(format!("[mios-dotfiles-render] {e}")))
}

// ---------------------------------------------------------------- ini-merge

fn build_owned_ini(ctx: &Ctx, template: &str, rx: &IniRx) -> Res<Vec<(GKey, Owned)>> {
    let rendered = render_template(ctx, template)?;
    let (rmodel, rindex) = parse_ini(&rendered, rx);
    let (tmodel, tindex) = parse_ini(template, rx);
    Ok(rindex
        .into_iter()
        .map(|(gkey, idx)| {
            let key = match &rmodel[idx].kind {
                Kind::Kv { key, .. } => key.clone(),
                _ => String::new(),
            };
            let ssot = tindex
                .iter()
                .find(|(k, _)| *k == gkey)
                .and_then(|(_, ti)| single_token(&kv_value(&tmodel[*ti])))
                .and_then(|t| ctx.token_to_ssot(&t));
            let value = kv_value(&rmodel[idx]);
            (
                gkey,
                Owned {
                    value,
                    key,
                    ssot,
                    host_spelling: String::new(),
                },
            )
        })
        .collect())
}

/// Upsert the surface's owned git keys into `base` (a foreign gitconfig).
pub fn merge_ini_text(ctx: &Ctx, template: &str, base: &str, policy: Policy) -> Res<String> {
    let rx = ini_rx()?;
    let owned = build_owned_ini(ctx, template, &rx)?;
    let (mut model, _) = parse_ini(base, &rx);
    let eol = default_eol(&model);
    for ((section, sub, _), entry) in &owned {
        match find_kv(
            &model,
            &(section.clone(), sub.clone(), entry.key.to_lowercase()),
        ) {
            None => {
                let rec = Rec {
                    raw: format!("\t{} = {}{eol}", entry.key, entry.value),
                    kind: Kind::Kv {
                        section: section.clone(),
                        sub: sub.clone(),
                        key: entry.key.clone(),
                        lead: "\t".into(),
                        sep: " = ".into(),
                        eol: eol.clone(),
                    },
                };
                let bounds = block_bounds(
                    &model,
                    |k| matches!(k, Kind::Header { section: s, sub: u } if s == section && u == sub),
                );
                match bounds {
                    Some((start, end)) => seed_into_block(&mut model, start, end, rec),
                    None => {
                        open_new_block(&mut model, &eol);
                        let header = match sub {
                            Some(s) => format!("[{section} \"{s}\"]{eol}"),
                            None => format!("[{section}]{eol}"),
                        };
                        model.push(Rec {
                            raw: header,
                            kind: Kind::Header {
                                section: section.clone(),
                                sub: sub.clone(),
                            },
                        });
                        model.push(rec);
                    }
                }
            }
            Some(idx) => {
                if ctx.should_write_present(policy, entry) {
                    replace_value(&mut model[idx], &entry.value);
                }
            }
        }
    }
    Ok(render(&model))
}

// ---------------------------------------------------------------- ssh-merge

fn parse_ssh(text: &str) -> (Vec<Rec>, Vec<(GKey, usize)>) {
    let mut model = Vec::new();
    let mut index: Vec<(GKey, usize)> = Vec::new();
    let mut host: Option<String> = None;
    for raw in split_lines(text) {
        let content = raw.trim_end_matches(['\r', '\n']).trim();
        let other = |raw: &str| Rec {
            raw: raw.to_string(),
            kind: Kind::Other,
        };
        if content.is_empty() || content.starts_with(['#', ';']) {
            model.push(other(raw));
            continue;
        }
        let mut parts = content.splitn(2, char::is_whitespace);
        let first = parts.next().unwrap_or("");
        let rest = parts.next().map(str::trim_start);
        if first.eq_ignore_ascii_case("host") {
            let name = rest.map(|r| r.trim().to_lowercase()).unwrap_or_default();
            host = Some(name.clone());
            model.push(Rec {
                raw: raw.to_string(),
                kind: Kind::Header {
                    section: name,
                    sub: None,
                },
            });
            continue;
        }
        if let Some(h) = host.as_ref() {
            let lead_len = raw.len() - raw.trim_start().len();
            let gkey = (h.clone(), None, first.to_lowercase());
            match index.iter_mut().find(|(k, _)| *k == gkey) {
                Some(slot) => slot.1 = model.len(),
                None => index.push((gkey, model.len())),
            }
            model.push(Rec {
                raw: raw.to_string(),
                kind: Kind::Kv {
                    section: h.clone(),
                    sub: None,
                    key: first.to_string(),
                    lead: raw[..lead_len].to_string(),
                    sep: " ".into(),
                    eol: eol_of(raw),
                },
            });
            continue;
        }
        model.push(other(raw));
    }
    (model, index)
}

fn ssh_value(rec: &Rec) -> String {
    let content = rec.raw.trim_end_matches(['\r', '\n']).trim();
    content
        .split_once(char::is_whitespace)
        .map(|(_, v)| v.trim().to_string())
        .unwrap_or_default()
}

fn build_owned_ssh(ctx: &Ctx, template: &str) -> Res<Vec<(GKey, Owned)>> {
    let rendered = render_template(ctx, template)?;
    let (rmodel, rindex) = parse_ssh(&rendered);
    let (tmodel, tindex) = parse_ssh(template);
    Ok(rindex
        .into_iter()
        .map(|(gkey, idx)| {
            let key = match &rmodel[idx].kind {
                Kind::Kv { key, .. } => key.clone(),
                _ => String::new(),
            };
            let ssot = tindex
                .iter()
                .find(|(k, _)| *k == gkey)
                .and_then(|(_, ti)| single_token(&ssh_value(&tmodel[*ti])))
                .and_then(|t| ctx.token_to_ssot(&t));
            let host_spelling = rmodel[..=idx]
                .iter()
                .rev()
                .find(|r| matches!(r.kind, Kind::Header { .. }))
                .and_then(|r| {
                    r.raw
                        .trim_end_matches(['\r', '\n'])
                        .split_whitespace()
                        .nth(1)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| gkey.0.clone());
            let value = ssh_value(&rmodel[idx]);
            (
                gkey,
                Owned {
                    value,
                    key,
                    ssot,
                    host_spelling,
                },
            )
        })
        .collect())
}

/// Upsert the surface's owned ssh keys into `base` (a foreign ssh config).
pub fn merge_ssh_text(ctx: &Ctx, template: &str, base: &str, policy: Policy) -> Res<String> {
    let owned = build_owned_ssh(ctx, template)?;
    let (mut model, _) = parse_ssh(base);
    let eol = default_eol(&model);
    for ((host, _, keyl), entry) in &owned {
        let present = find_kv(&model, &(host.clone(), None, keyl.clone()));
        match present {
            None => {
                let rec = Rec {
                    raw: format!("\t{} {}{eol}", entry.key, entry.value),
                    kind: Kind::Kv {
                        section: host.clone(),
                        sub: None,
                        key: entry.key.clone(),
                        lead: "\t".into(),
                        sep: " ".into(),
                        eol: eol.clone(),
                    },
                };
                let bounds = block_bounds(
                    &model,
                    |k| matches!(k, Kind::Header { section: s, .. } if s == host),
                );
                match bounds {
                    Some((start, end)) => seed_into_block(&mut model, start, end, rec),
                    None => {
                        open_new_block(&mut model, &eol);
                        model.push(Rec {
                            raw: format!("Host {}{eol}", entry.host_spelling),
                            kind: Kind::Header {
                                section: host.clone(),
                                sub: None,
                            },
                        });
                        model.push(rec);
                    }
                }
            }
            Some(idx) => {
                if ctx.should_write_present(policy, entry) {
                    if let Kind::Kv { lead, key, eol, .. } = model[idx].kind.clone() {
                        model[idx].raw = format!("{lead}{key} {}{eol}", entry.value);
                    }
                }
            }
        }
    }
    Ok(render(&model))
}

// ----------------------------------------------------------------- registry

fn sorted(value: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            let mut pairs: Vec<_> = map.into_iter().collect();
            pairs.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(pairs.into_iter().map(|(k, v)| (k, sorted(v))).collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        other => other,
    }
}

/// Canonicalise the rendered registry manifest: drop `//` keys, require HKCU,
/// emit sorted keys, 2-space indent, trailing newline.
pub fn registry_text(surface_name: &str, rendered: &str) -> Res<String> {
    let parsed: serde_json::Value = serde_json::from_str(rendered).map_err(|e| {
        MergeError::fatal(format!(
            "[mios-dotfiles-render] FATAL: Registry json manifest did not parse: {e}"
        ))
    })?;
    let serde_json::Value::Object(mut map) = parsed else {
        return Err(MergeError::fatal(
            "[mios-dotfiles-render] FATAL: Registry json manifest did not parse: not an object"
                .into(),
        ));
    };
    map.retain(|key, _| !key.starts_with("//"));
    for key in map.keys() {
        let upper = key.to_uppercase();
        if !(upper.starts_with("HKCU\\") || upper.starts_with("HKEY_CURRENT_USER\\")) {
            return Err(MergeError::fatal(format!(
                "[mios-dotfiles-render] FATAL: [dotfiles.registry.{surface_name}] registry path {key:?} is not under HKCU -- only HKCU paths allowed"
            )));
        }
    }
    let text = serde_json::to_string_pretty(&sorted(serde_json::Value::Object(map)))
        .map_err(|e| MergeError::fatal(e.to_string()))?;
    Ok(text + "\n")
}

// ------------------------------------------------------------------- derive

fn read(root: &Path, rel: &str) -> Res<String> {
    std::fs::read_to_string(root.join(rel))
        .map_err(|e| MergeError::fatal(format!("[mios-dotfiles-render] cannot read {rel}: {e}")))
}

/// Derive one ini-merge, ssh-merge or registry surface against its committed
/// fixture base. `vendor` is the vendor-only tree (for operator-set tests).
pub fn derive_merge(
    root: &Path,
    surface: &Surface,
    config: &MiosConfig,
    vendor: Option<&toml::Value>,
) -> Res<String> {
    let merged = merged_tree(config);
    let ctx = Ctx {
        merged: &merged,
        vendor,
        resolved: resolved_for(config, surface.section.as_deref())?,
        section: surface.section.clone(),
    };
    let template = read(root, &surface.template)?;
    let policy = Policy::parse(surface.policy.as_deref());
    let base = |surface: &Surface| -> Res<String> {
        let fixture = surface.fixture.as_ref().ok_or_else(|| {
            MergeError::fatal(format!(
                "[mios-dotfiles-render] FATAL: [dotfiles.registry.{}] kind={} MUST declare fixture.base + fixture.expected",
                surface.name,
                surface.kind.as_str()
            ))
        })?;
        read(root, &fixture.base)
    };
    match surface.kind {
        SurfaceKind::IniMerge => merge_ini_text(&ctx, &template, &base(surface)?, policy),
        SurfaceKind::SshMerge => merge_ssh_text(&ctx, &template, &base(surface)?, policy),
        SurfaceKind::Registry => registry_text(&surface.name, &render_template(&ctx, &template)?),
        other => Err(MergeError::fatal(format!(
            "[mios-dotfiles-render] kind {} is not handled by dotfiles::merge",
            other.as_str()
        ))),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

    use super::*;
    use crate::dotfiles::registry::Registry;
    use std::path::PathBuf;

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
    }

    fn load() -> (Registry, MiosConfig, toml::Value) {
        let path = root().join("usr/share/mios/mios.toml");
        // Hermetic: the vendor file alone, never the host MIOS_* environment layer.
        let text = std::fs::read_to_string(&path).unwrap();
        let vendor: toml::Value = text.parse().expect("vendor SSOT parses");
        // The committed fixtures were generated before the palette and operator
        // name moved on in the vendor SSOT; pin the values they were built from.
        let mut pinned = vendor.clone();
        pinned["identity"]["fullname"] = "MiOS Operator".into();
        pinned["colors"]["bg"] = "#282262".into();
        let config: MiosConfig = pinned.try_into().expect("vendor SSOT loads");
        let registry = Registry::from_config(&config).expect("registry loads");
        (registry, config, vendor)
    }

    fn derive_named(name: &str) -> (String, String) {
        let (registry, config, vendor) = load();
        let surface = registry.get(name).expect("surface registered");
        let got = derive_merge(&root(), surface, &config, Some(&vendor)).expect("derive");
        let expected =
            std::fs::read_to_string(root().join(&surface.fixture.as_ref().unwrap().expected))
                .unwrap();
        (got, expected)
    }

    #[test]
    fn fixtures_byte_match() {
        for name in ["gitconfig-live", "ssh-config", "windows-registry"] {
            let (got, expected) = derive_named(name);
            assert_eq!(got, expected, "{name} diverges from fixture.expected");
        }
    }

    #[test]
    fn registry_rejects_non_hkcu_and_bad_json() {
        let err = registry_text("x", r#"{"HKLM\\Software\\X": {"a": 1}}"#).unwrap_err();
        assert_eq!(err.exit_code, 3);
        assert!(err.message.contains("only HKCU paths allowed"));
        assert!(registry_text("x", "{not json").is_err());
        let ok = registry_text("x", r#"{"//c": 1, "HKCU\\B": {"z": 1, "a": 2}}"#).unwrap();
        assert_eq!(
            ok,
            "{\n  \"HKCU\\\\B\": {\n    \"a\": 2,\n    \"z\": 1\n  }\n}\n"
        );
    }

    #[test]
    fn enforce_overwrites_but_seed_only_keeps_foreign_and_lines_survive() {
        let (_, config, _) = load();
        let merged = merged_tree(&config);
        let ctx = Ctx {
            merged: &merged,
            vendor: None,
            resolved: resolved_for(&config, Some("gitconfig")).unwrap(),
            section: Some("gitconfig".into()),
        };
        let tmpl =
            std::fs::read_to_string(root().join("usr/share/mios/theme/templates/gitconfig.tmpl"))
                .unwrap();
        let base = "[core]\r\n\teditor = emacs\r\n[credential]\r\n\thelper = store\r\n";
        let enforced = merge_ini_text(&ctx, &tmpl, base, Policy::Enforce).unwrap();
        assert!(!enforced.contains("emacs"));
        assert!(enforced.contains("[credential]\r\n\thelper = store\r\n"));
        let kept = merge_ini_text(&ctx, &tmpl, base, Policy::SeedOnly).unwrap();
        assert!(kept.contains("editor = emacs\r\n"));
        assert!(kept.contains("[user]"));
    }

    #[test]
    fn merge_kind_without_fixture_is_refused() {
        let section: toml::Value = r#"
[a]
template = "t"
target = "x"
kind = "ini-merge"
"#
        .parse()
        .unwrap();
        assert!(Registry::from_section(&section).is_err());
    }

    #[test]
    fn from_test_task_2016_port_ini_merge_ssh() {
        let (registry, config, vendor) = load();
        for name in ["gitconfig-live", "ssh-config"] {
            let mut surface = registry.get(name).unwrap().clone();
            surface.fixture = None;
            let err = derive_merge(&root(), &surface, &config, Some(&vendor)).unwrap_err();
            assert_eq!(err.exit_code, 3, "{name}: fixture guard");
            assert!(
                err.message.contains("MUST declare fixture.base"),
                "{name}: fixture guard: {}",
                err.message
            );
        }
        // load() changes identity.fullname from the vendor value and leaves the editor alone.
        let base = "[user]\n\tname = Bob\n[core]\n\teditor = emacs\n";
        let template = "[user]\n\tname = @MIOS:identity_fullname@\n[core]\n\teditor = @MIOS:gitconfig_core_editor@\n";
        let merged = merged_tree(&config);
        let ctx = Ctx {
            merged: &merged,
            vendor: Some(&vendor),
            resolved: resolved_for(&config, Some("gitconfig")).unwrap(),
            section: Some("gitconfig".into()),
        };
        for (policy, name, editor) in [
            (Policy::Enforce, "MiOS Operator", "nano"),
            (Policy::SeedOnly, "Bob", "emacs"),
            (Policy::SeedOrEnforce, "MiOS Operator", "emacs"),
        ] {
            assert_eq!(
                merge_ini_text(&ctx, template, base, policy).unwrap(),
                format!("[user]\n\tname = {name}\n[core]\n\teditor = {editor}\n"),
                "{policy:?}"
            );
        }
    }
}
