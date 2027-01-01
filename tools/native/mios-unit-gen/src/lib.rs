// AI-hint: Unified systemd and deployment projection library: units, blade capabilities, kernel cmdline, Cockpit, and FreeIPA settings from SSOT.
//! MiOS Systemd Unit Generator & Golden Master Deviance Oracle.

// main.rs names this crate by its public name in both builds.
extern crate self as mios_unit_gen;
/// The program itself, for the binary that hosts it ([build.native.folded]).
#[path = "main.rs"]
pub mod cli;

use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub mod ordering;
pub mod preset;
pub mod privilege;
pub mod role_units;
pub mod service_account;
pub mod tmux_desktop;
pub mod tmux_os;
pub mod unit_base;
pub mod unit_bases;
use tmux_os::render_tmux_keys;

#[derive(Error, Debug)]
pub enum UnitGenError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TOML parse error: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("Golden master verification error: {0}")]
    GoldenMaster(String),
    /// A `[units.*]` entry whose shape is not the typed schema. Rendered as a
    /// source-span report (miette's layout: message, `--> line:col`, the
    /// offending line with a caret) without adding a dependency to this crate.
    #[error("{0}")]
    Schema(SchemaError),
    #[error("unit ordering error: {0}")]
    Ordering(String),
}

/// Where and why a `[units.<name>.<Section>]` entry broke the typed schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaError {
    pub unit: String,
    pub message: String,
    /// 1-based line of the offending header or key in the validated text.
    pub line: usize,
    pub column: usize,
    pub source_line: String,
}

impl std::fmt::Display for SchemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pad = self.line.to_string().len();
        write!(
            f,
            "x [units.{unit}] {msg}\n{sp:pad$}--> mios.toml:{line}:{col}\n{sp:pad$} |\n{line} | {src}\n{sp:pad$} | {caret:w$}^",
            unit = self.unit,
            msg = self.message,
            sp = "",
            pad = pad,
            line = self.line,
            col = self.column,
            src = self.source_line,
            caret = "",
            w = self.column.saturating_sub(1),
        )
    }
}

/// One systemd directive value: what `render_units_mode` knows how to emit.
#[derive(Deserialize, Debug, Clone, PartialEq)]
#[serde(untagged)]
pub enum Directive {
    Str(String),
    Int(i64),
    Bool(bool),
    List(Vec<String>),
}

type Extra = BTreeMap<String, Directive>;

/// `[units.<name>.Unit]`; unlisted directives land in `extra`.
#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "PascalCase")]
pub struct UnitSection {
    pub description: Option<Directive>,
    pub after: Option<Directive>,
    pub before: Option<Directive>,
    pub wants: Option<Directive>,
    pub requires: Option<Directive>,
    #[serde(rename = "ConditionVirtualization")]
    pub condition_virtualization: Option<Directive>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// `[units.<name>.Service]`.
#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "PascalCase")]
pub struct ServiceSection {
    #[serde(rename = "Type")]
    pub kind: Option<Directive>,
    pub exec_start: Option<Directive>,
    pub environment: Option<Directive>,
    pub protect_system: Option<Directive>,
    /// `[units.<name>.Service.sandbox]`: per-unit relaxations of
    /// `[security.sandbox_baseline]` (task 1965), read by `push_sandbox_baseline`.
    #[serde(rename = "sandbox")]
    pub sandbox: Option<Extra>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// `[units.<name>.Install]`.
#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "PascalCase")]
pub struct InstallSection {
    pub wanted_by: Option<Directive>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// `[units.<name>.Timer|Path|Socket|Mount|Slice|Scope]`: directives only.
#[derive(Deserialize, Debug, Clone, Default)]
pub struct DirectiveSection {
    #[serde(flatten)]
    pub directives: Extra,
}

/// One `[units.<name>]` table: sections plus `comment` / `comment_<n>` prose.
#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "PascalCase")]
pub struct UnitDef {
    pub unit: Option<UnitSection>,
    pub service: Option<ServiceSection>,
    pub install: Option<InstallSection>,
    pub timer: Option<DirectiveSection>,
    pub path: Option<DirectiveSection>,
    pub socket: Option<DirectiveSection>,
    pub mount: Option<DirectiveSection>,
    pub slice: Option<DirectiveSection>,
    pub scope: Option<DirectiveSection>,
    /// Preset roster keys (task_1992), read by `preset.rs`: the enablement
    /// decision, its scope and comment block; `external` names an upstream unit.
    #[serde(rename = "enable")]
    pub enable: Option<bool>,
    #[serde(rename = "external")]
    pub external: Option<bool>,
    #[serde(rename = "scope")]
    pub preset_scope: Option<String>,
    #[serde(rename = "preset_comment")]
    pub preset_comment: Option<String>,
    /// Blade archetypes the unit belongs to (task_1994), read by `role_units.rs`.
    #[serde(rename = "roles")]
    pub roles: Option<Vec<String>>,
    /// Only prose may sit beside the sections; a stray table fails to parse here.
    #[serde(flatten)]
    pub comments: BTreeMap<String, String>,
}

/// The unit type a `[units.*]` key names: the extension, looking through a
/// drop-in path (`x.service.d/10.conf` is a service).
fn unit_type(name: &str) -> &str {
    let base = name.split('/').next().unwrap_or(name);
    let base = base.strip_suffix(".d").unwrap_or(base);
    base.rsplit('.').next().unwrap_or("")
}

/// Locate `needle` (a header or key) at/after line `from`; (line, column, text).
fn find_span(lines: &[&str], from: usize, needle: &str) -> Option<(usize, usize, String)> {
    for (i, l) in lines.iter().enumerate().skip(from) {
        if let Some(c) = l.find(needle) {
            return Some((i + 1, c + 1, l.to_string()));
        }
    }
    None
}

/// Deserialize every `[units.*]` table into the typed schema. Returns how many
/// units were checked. The first bad shape is reported with its source span.
pub fn validate_units_schema(ssot_toml: &str) -> Result<usize, UnitGenError> {
    let doc: toml::Value = toml::from_str(ssot_toml)?;
    let Some(units) = doc.get("units").and_then(|u| u.as_table()) else {
        return Ok(0);
    };
    let lines: Vec<&str> = ssot_toml.lines().collect();
    let mut checked = 0;
    for (name, val) in units {
        // A bare string is a name alias (`forge = "mios-forge.service"`).
        let Some(table) = val.as_table() else {
            continue;
        };
        let at = |from_header: &str, key: Option<&str>, message: String| {
            let q = format!("[units.\"{name}\"");
            let u = format!("[units.{name}");
            let h0 = find_span(&lines, 0, &q).or_else(|| find_span(&lines, 0, &u));
            let h = h0.clone().and_then(|(l, _, _)| {
                find_span(&lines, l - 1, &format!(".{from_header}]"))
                    .filter(|_| !from_header.is_empty())
            });
            let (hl, hc, ht) = h
                .or(h0)
                .unwrap_or((1, 1, lines.first().unwrap_or(&"").to_string()));
            let (line, column, source_line) = key
                .and_then(|k| {
                    let (_, _, _) = (hl, hc, &ht);
                    let mut i = hl;
                    while i < lines.len() && !(i > hl && lines[i].starts_with('[')) {
                        let t = lines[i].trim_start();
                        if t.starts_with(k) || t.starts_with(&format!("\"{k}\"")) {
                            return Some((
                                i + 1,
                                lines[i].len() - t.len() + 1,
                                lines[i].to_string(),
                            ));
                        }
                        i += 1;
                    }
                    None
                })
                .unwrap_or((hl, hc, ht));
            UnitGenError::Schema(SchemaError {
                unit: name.clone(),
                message,
                line,
                column,
                source_line,
            })
        };
        let def: UnitDef = val.clone().try_into().map_err(|e: toml::de::Error| {
            let msg = e.message().to_string();
            let sec = [
                "Unit", "Service", "Install", "Timer", "Path", "Socket", "Mount", "Slice", "Scope",
            ]
            .into_iter()
            .find(|s| {
                table.get(*s).and_then(|v| v.as_table()).is_some_and(|t| {
                    t.values().any(|v| {
                        !matches!(
                            v,
                            toml::Value::String(_)
                                | toml::Value::Integer(_)
                                | toml::Value::Boolean(_)
                                | toml::Value::Array(_)
                        )
                    })
                })
            })
            .unwrap_or("");
            let key = table.get(sec).and_then(|v| v.as_table()).and_then(|t| {
                t.iter()
                    .find(|(_, v)| {
                        !matches!(
                            v,
                            toml::Value::String(_)
                                | toml::Value::Integer(_)
                                | toml::Value::Boolean(_)
                                | toml::Value::Array(_)
                        )
                    })
                    .map(|(k, _)| k.clone())
            });
            let top = table
                .iter()
                .find(|(k, v)| v.is_table() && !k.chars().next().is_some_and(|c| c.is_uppercase()))
                .map(|(k, _)| k.clone());
            let key = key.or(top);
            at(
                sec,
                key.as_deref(),
                format!("is not a unit definition: {msg}"),
            )
        })?;
        // Each section belongs to exactly one unit type.
        let ty = unit_type(name);
        for (sec, present, owner) in [
            ("Service", def.service.is_some(), "service"),
            ("Timer", def.timer.is_some(), "timer"),
            ("Path", def.path.is_some(), "path"),
            ("Socket", def.socket.is_some(), "socket"),
            ("Mount", def.mount.is_some(), "mount"),
            ("Slice", def.slice.is_some(), "slice"),
            ("Scope", def.scope.is_some(), "scope"),
        ] {
            if present && ty != owner && !ty.is_empty() {
                return Err(at(
                    sec,
                    None,
                    format!("section [{sec}] is only valid in a .{owner} unit, not .{ty}"),
                ));
            }
        }
        // The upstream package supplies triggers for external preset-only rows.
        let preset_only = def.external == Some(true) && !table.values().any(toml::Value::is_table);
        if ty == "path" && !preset_only {
            let path_sec = table
                .get("Path")
                .and_then(|v| v.as_table())
                .ok_or_else(|| {
                    at(
                        "Path",
                        None,
                        "a .path unit must define a [Path] section".to_string(),
                    )
                })?;
            const PATH_TRIGGERS: &[&str] = &[
                "PathExists",
                "PathExistsGlob",
                "PathChanged",
                "PathModified",
                "DirectoryNotEmpty",
            ];
            let mut has_trigger = false;
            for &trigger in PATH_TRIGGERS {
                if let Some(val) = path_sec.get(trigger) {
                    let entries: Vec<&str> = match val {
                        toml::Value::String(s) => vec![s.as_str()],
                        toml::Value::Array(arr) => {
                            arr.iter().filter_map(toml::Value::as_str).collect()
                        }
                        _ => Vec::new(),
                    };
                    for entry in entries {
                        let trimmed = entry.trim();
                        if trimmed.is_empty()
                            || (!trimmed.starts_with('/') && !trimmed.starts_with('%'))
                        {
                            return Err(at(
                                "Path",
                                Some(trigger),
                                format!("[Path] {trigger} must be an absolute or systemd-specifier path, got '{entry}'"),
                            ));
                        }
                        has_trigger = true;
                    }
                }
            }
            if !has_trigger {
                return Err(at(
                    "Path",
                    None,
                    "a .path unit [Path] section must declare at least one PathExists/PathExistsGlob/PathChanged/PathModified/DirectoryNotEmpty trigger".to_string(),
                ));
            }
        }
        // `${MIOS_PORT_*}` placeholders stay text here: they are baked at deploy.
        for (sec, tbl) in table {
            if let Some(t) = tbl.as_table() {
                for (k, v) in t {
                    if let toml::Value::Array(a) = v {
                        if a.iter().any(|i| !i.is_str()) {
                            return Err(at(
                                sec,
                                Some(k),
                                format!("[{sec}] {k} must be an array of strings"),
                            ));
                        }
                    }
                }
            }
        }
        checked += 1;
    }
    Ok(checked)
}

/// First line of every drop-in this projection writes. A projection path that
/// starts with anything else belongs to the administrator.
pub const OPERATOR_IDENTITY_HEADER: &str =
    "# Generated by MiOS operator-identity; edit protected host SSOT instead.\n";
/// Drop-in file name inside the per-unit directory under etc/systemd/system.
pub const OPERATOR_DROPIN: &str = "20-mios-operator.conf";
pub const OPERATOR_UNIT: &str = "mios-operator-identity.service";

/// Outcome of an operator identity projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperatorProjection {
    /// Drop-ins the protected host SSOT declares for this host.
    pub projected: usize,
    /// Owned drop-ins removed because the SSOT no longer selects their unit.
    pub removed: usize,
}

/// Drop-ins this projection owns whose unit the SSOT no longer selects. Left
/// behind they would keep forcing the operator account onto a service that a
/// later release runs as a dedicated account, so they are reported for removal.
/// Only regular files carrying the ownership marker qualify, and nothing is
/// followed through a symbolic link.
fn stale_operator_identity(
    root: &Path,
    rendered: &BTreeMap<String, String>,
) -> Result<Vec<PathBuf>, UnitGenError> {
    let mut stale = Vec::new();
    let entries = match fs::read_dir(root.join("etc/systemd/system")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(stale),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        let Ok(directory) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !directory.is_dir() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !name.ends_with(".d") {
            continue;
        }
        let relative = format!("etc/systemd/system/{name}/{OPERATOR_DROPIN}");
        if rendered.contains_key(&relative) {
            continue;
        }
        let path = root.join(&relative);
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.file_type().is_file() => continue,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        }
        if fs::read_to_string(&path)?.starts_with(OPERATOR_IDENTITY_HEADER) {
            stale.push(path);
        }
    }
    Ok(stale)
}

/// Host-owned operator identity overrides keep a common image compatible with
/// existing login names. Dedicated system service accounts are not selected.
pub fn render_operator_identity(ssot: &str) -> Result<BTreeMap<String, String>, UnitGenError> {
    let doc: toml::Value = toml::from_str(ssot)?;
    let fail = |m: &str| UnitGenError::GoldenMaster(m.into());
    let user = doc
        .get("identity")
        .and_then(|v| v.get("username"))
        .and_then(toml::Value::as_str)
        .ok_or_else(|| fail("identity.username is required"))?;
    if user.is_empty()
        || user == "root"
        || user.len() > 64
        || !user.bytes().enumerate().all(|(i, b)| {
            b.is_ascii_alphabetic()
                || b == b'_'
                || (i > 0 && (b.is_ascii_digit() || b == b'-' || b == b'.'))
        })
    {
        return Err(fail(
            "identity.username must name an unprivileged login account",
        ));
    }
    let mut out = BTreeMap::new();
    let units = doc
        .get("units")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| fail("units table is required"))?;
    for (name, unit) in units {
        let Some(service) = unit.get("Service") else {
            continue;
        };
        if service.get("User").and_then(toml::Value::as_str) != Some("${MIOS_IDENTITY_USERNAME}") {
            continue;
        }
        if !name.ends_with(".service")
            || name.contains("..")
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.@".contains(&b))
        {
            return Err(fail("operator unit name is unsafe"));
        }
        let mut body = format!("{OPERATOR_IDENTITY_HEADER}[Service]\nUser={user}\n");
        if service.get("Group").and_then(toml::Value::as_str) == Some("${MIOS_IDENTITY_USERNAME}") {
            // Reset the vendor group to the account's actual primary group.
            body.push_str("Group=\n");
        }
        out.insert(
            format!("etc/systemd/system/{name}.d/{OPERATOR_DROPIN}"),
            body,
        );
    }
    if out.is_empty() {
        return Err(fail("no SSOT operator units are declared"));
    }
    Ok(out)
}

/// Project the operator identity drop-ins under `root`. Check mode fails when
/// any owned drop-in differs from the protected host SSOT or is stale; write
/// mode validates every destination first, then replaces changed drop-ins
/// atomically and removes stale ones. Write mode against the live root also
/// requires the selected account to exist as an unprivileged login.
pub fn project_operator_identity(
    root: &Path,
    write: bool,
) -> Result<OperatorProjection, UnitGenError> {
    // Explicit root paths; user tiers and process loader pointers are excluded.
    let doc = mios_resolver::resolve_projection(root)
        .map_err(|e| UnitGenError::GoldenMaster(e.to_string()))?;
    let ssot = toml::to_string(&doc).map_err(|e| UnitGenError::GoldenMaster(e.to_string()))?;
    let rendered = render_operator_identity(&ssot)?;
    if write && root.canonicalize()? == Path::new("/") {
        let user = doc["identity"]["username"].as_str().unwrap_or_default();
        let output = std::process::Command::new("/usr/bin/id")
            .args(["-u", user])
            .output()?;
        let uid = std::str::from_utf8(&output.stdout)
            .unwrap_or_default()
            .trim()
            .parse::<u32>();
        if !output.status.success() || !uid.is_ok_and(|uid| (1000..65534).contains(&uid)) {
            return Err(UnitGenError::GoldenMaster(
                "operator identity must resolve to an existing non-system account".into(),
            ));
        }
    }
    let mut changes = Vec::new();
    for (relative, body) in &rendered {
        let path = root.join(relative);
        let mut part = root.to_path_buf();
        for component in Path::new(relative).components() {
            part.push(component);
            match fs::symlink_metadata(&part) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(UnitGenError::GoldenMaster(format!(
                            "operator projection refuses symlink: {}",
                            part.display()
                        )));
                    }
                    if (part != path && !meta.is_dir()) || (part == path && !meta.is_file()) {
                        return Err(UnitGenError::GoldenMaster(
                            "operator projection destination has an invalid file type".into(),
                        ));
                    }
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        let owner = fs::metadata(root)?.uid();
                        if meta.uid() != owner || meta.mode() & 0o022 != 0 {
                            return Err(UnitGenError::GoldenMaster(
                                "operator projection destination is not privately controlled"
                                    .into(),
                            ));
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        match fs::read_to_string(&path) {
            Ok(old) if old == *body => continue,
            Ok(old) if old.starts_with(OPERATOR_IDENTITY_HEADER) => {}
            Ok(_) => {
                return Err(UnitGenError::GoldenMaster(format!(
                    "operator projection preserves administrator file: {}",
                    path.display()
                )))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        changes.push((path, body));
    }
    let stale = stale_operator_identity(root, &rendered)?;
    if !write && !(changes.is_empty() && stale.is_empty()) {
        return Err(UnitGenError::GoldenMaster(format!(
            "{} operator identity drop-ins require projection and {} stale drop-ins require removal",
            changes.len(),
            stale.len()
        )));
    }
    for (path, body) in &changes {
        use std::io::Write;
        let parent = path
            .parent()
            .ok_or_else(|| UnitGenError::GoldenMaster("missing projection parent".into()))?;
        fs::create_dir_all(parent)?;
        let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o644);
        }
        let mut file = options.open(&temporary)?;
        let result = (|| -> std::io::Result<()> {
            file.write_all(body.as_bytes())?;
            file.sync_all()?;
            fs::rename(&temporary, path)?;
            #[cfg(unix)]
            fs::File::open(parent)?.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result?;
    }
    for path in &stale {
        // Decide again on the path itself: nothing is removed unless it is
        // still a regular file that carries the ownership marker.
        if !fs::symlink_metadata(path)?.file_type().is_file()
            || !fs::read_to_string(path)?.starts_with(OPERATOR_IDENTITY_HEADER)
        {
            return Err(UnitGenError::GoldenMaster(format!(
                "operator projection preserves replaced stale drop-in: {}",
                path.display()
            )));
        }
        let parent = path
            .parent()
            .ok_or_else(|| UnitGenError::GoldenMaster("missing projection parent".into()))?;
        fs::remove_file(path)?;
        #[cfg(unix)]
        fs::File::open(parent)?.sync_all()?;
        // A drop-in directory this projection emptied carries no meaning. One
        // that still holds administrator drop-ins is left exactly as it is.
        if fs::read_dir(parent)?.next().is_none() {
            fs::remove_dir(parent)?;
        }
    }
    Ok(OperatorProjection {
        projected: rendered.len(),
        removed: stale.len(),
    })
}

pub const BLADE_KARG: &str = "usr/lib/bootc/kargs.d/05-mios-blade.toml";
pub const UKI_CMDLINE: &str = "usr/lib/kernel/cmdline";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuMitigationsPolicy {
    pub required: Vec<String>,
    pub forbidden: Vec<String>,
}

impl CpuMitigationsPolicy {
    pub fn from_ssot_str(ssot: &str) -> Result<Self, UnitGenError> {
        let doc: toml::Value = toml::from_str(ssot)?;
        let kargs_tbl = doc
            .get("kargs")
            .ok_or_else(|| UnitGenError::GoldenMaster("mios.toml missing [kargs] table".into()))?;
        let cpu_tbl = kargs_tbl.get("cpu_mitigations").ok_or_else(|| {
            UnitGenError::GoldenMaster("mios.toml missing [kargs.cpu_mitigations] table".into())
        })?;
        let required = cpu_tbl
            .get("required")
            .and_then(|v| v.as_array())
            .ok_or_else(|| {
                UnitGenError::GoldenMaster(
                    "[kargs.cpu_mitigations].required must be a string array".into(),
                )
            })?
            .iter()
            .map(|v| {
                v.as_str().map(str::to_owned).ok_or_else(|| {
                    UnitGenError::GoldenMaster(
                        "[kargs.cpu_mitigations].required elements must be strings".into(),
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let forbidden = cpu_tbl
            .get("forbidden")
            .and_then(|v| v.as_array())
            .ok_or_else(|| {
                UnitGenError::GoldenMaster(
                    "[kargs.cpu_mitigations].forbidden must be a string array".into(),
                )
            })?
            .iter()
            .map(|v| {
                v.as_str().map(str::to_owned).ok_or_else(|| {
                    UnitGenError::GoldenMaster(
                        "[kargs.cpu_mitigations].forbidden elements must be strings".into(),
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            required,
            forbidden,
        })
    }
}

pub fn load_cpu_mitigations_policy(
    root: &Path,
    toml_override: Option<&Path>,
) -> Result<CpuMitigationsPolicy, UnitGenError> {
    if let Some(p) = toml_override {
        let s = fs::read_to_string(p)?;
        return CpuMitigationsPolicy::from_ssot_str(&s);
    }
    let local = root.join(SSOT);
    if local.is_file() {
        let s = fs::read_to_string(&local)?;
        return CpuMitigationsPolicy::from_ssot_str(&s);
    }
    if let Ok(m) = std::env::var("MIOS_ROOT") {
        let p = Path::new(&m).join(SSOT);
        if p.is_file() {
            let s = fs::read_to_string(&p)?;
            return CpuMitigationsPolicy::from_ssot_str(&s);
        }
    }
    let cur = Path::new(SSOT);
    if cur.is_file() {
        let s = fs::read_to_string(cur)?;
        return CpuMitigationsPolicy::from_ssot_str(&s);
    }
    if let Ok(manifest_dir) = std::env::var("CARGO_MANIFEST_DIR") {
        let p = Path::new(&manifest_dir).join("../../..").join(SSOT);
        if p.is_file() {
            let s = fs::read_to_string(&p)?;
            return CpuMitigationsPolicy::from_ssot_str(&s);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors() {
            let cand = ancestor.join(SSOT);
            if cand.is_file() {
                let s = fs::read_to_string(&cand)?;
                return CpuMitigationsPolicy::from_ssot_str(&s);
            }
        }
    }
    Err(UnitGenError::GoldenMaster(
        "cannot locate usr/share/mios/mios.toml SSOT".into(),
    ))
}

pub const COCKPIT_CONF: &str = "etc/cockpit/cockpit.conf";
pub const HA_BACKEND_PRESET: &str = "usr/lib/systemd/system-preset/90-mios.preset";
const HA_PRESET_BEGIN: &str = "# MIOS-GEN: HA-BACKEND-PRESET BEGIN";
const HA_PRESET_END: &str = "# MIOS-GEN: HA-BACKEND-PRESET END";
pub const IPA_ENROLL_ENV: &str = "etc/mios/ipa-enroll.env";
pub const BOOTC_INSTALL_CONF: &str = "usr/lib/bootc/install/00-mios.toml";
pub const REPART_ROOT_CONF: &str = "usr/lib/repart.d/50-root.conf";
pub const BIB_DISK_YAML: &str = "usr/lib/image-builder/bootc/disk.yaml";
const SSOT: &str = "usr/share/mios/mios.toml";
const DROPINS: &str = "usr/share/mios/dropins";
const HARDWARE_ROLE_DROPIN: &str = "50-blade-hardware-role.conf";

#[derive(Clone, Copy, Debug)]
pub enum DeploymentKind {
    BladeDropins,
    BladeKarg,
    UkiCmdline,
    Cockpit,
    HaBackendPreset,
    IpaEnroll,
    BootcInstall,
    Keybindings,
    RoleUnits,
}

/// Project only the management daemon policy. Cluster membership daemons keep
/// their existing role-gated rules, and other roster owners retain their bytes.
pub fn render_ha_backend_preset(ssot: &str, roster: &str) -> Result<String, UnitGenError> {
    let doc: toml::Value = toml::from_str(ssot)?;
    let enabled = doc
        .get("packages")
        .and_then(|v| v.get("ha"))
        .and_then(|v| v.get("enable"))
        .and_then(toml::Value::as_bool)
        .ok_or_else(|| UnitGenError::GoldenMaster("packages.ha.enable must be a boolean".into()))?;
    if roster
        .lines()
        .filter(|line| *line == HA_PRESET_BEGIN)
        .count()
        != roster.matches(HA_PRESET_BEGIN).count()
        || roster.lines().filter(|line| *line == HA_PRESET_END).count()
            != roster.matches(HA_PRESET_END).count()
    {
        return Err(UnitGenError::GoldenMaster(
            "HA backend preset markers must occupy complete lines".into(),
        ));
    }
    let unmanaged = match (
        roster.matches(HA_PRESET_BEGIN).count(),
        roster.matches(HA_PRESET_END).count(),
    ) {
        (0, 0) => roster.to_owned(),
        (1, 1) => {
            let (Some(begin), Some(end)) =
                (roster.find(HA_PRESET_BEGIN), roster.find(HA_PRESET_END))
            else {
                return Err(UnitGenError::GoldenMaster(
                    "HA backend preset markers are missing".into(),
                ));
            };
            if end < begin {
                return Err(UnitGenError::GoldenMaster(
                    "HA backend preset markers are out of order".into(),
                ));
            }
            let mut after = end + HA_PRESET_END.len();
            while roster[after..].starts_with('\n') {
                after += 1;
            }
            format!("{}{}", &roster[..begin], &roster[after..])
        }
        _ => {
            return Err(UnitGenError::GoldenMaster(
                "HA backend preset requires exactly one complete managed block".into(),
            ))
        }
    };
    for line in unmanaged.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() >= 2
            && matches!(fields[0], "enable" | "disable" | "ignore")
            && fields[1] == "pcsd.service"
        {
            return Err(UnitGenError::GoldenMaster(
                "pcsd.service policy belongs in the SSOT-managed HA backend block".into(),
            ));
        }
    }
    let action = if enabled { "enable" } else { "disable" };
    let block = format!(
        "{HA_PRESET_BEGIN}\n# Projected from [packages.ha].enable; regenerate with mios-unit-gen ha-backend-preset.\n# Management only: Ruby follows pcsd's package dependency; cluster member daemons stay role-gated.\n{action} pcsd.service\n{HA_PRESET_END}\n\n"
    );
    // Keep the roster's AI header first, before the generated management block.
    let insert = unmanaged.find("\n\n").map_or(0, |i| i + 2);
    Ok(format!(
        "{}{}{}",
        &unmanaged[..insert],
        block,
        &unmanaged[insert..]
    ))
}

/// Shared mobile keyboard contract. Reject collisions before writing any file;
/// the same table drives SSH/tmux, compositor, desktop, and editor surfaces.
pub fn render_keybindings(ssot: &str) -> Result<BTreeMap<String, String>, UnitGenError> {
    render_keybindings_for(ssot, "linux")
}

/// `platform` is `linux` (the image, the runtime projection) or `windows` (the native host tmux render, which
/// drops every row and menu item whose `platforms` omits it and every Linux-only MiOS-Tmux helper).
pub fn render_keybindings_for(
    ssot: &str,
    platform: &str,
) -> Result<BTreeMap<String, String>, UnitGenError> {
    if !matches!(platform, "linux" | "windows") {
        return Err(UnitGenError::GoldenMaster(format!(
            "keybindings platform must be linux or windows, not {platform:?}"
        )));
    }
    let doc: toml::Value = toml::from_str(ssot)?;
    let config = config_value(&doc, "root", "keybindings")?;
    let string = |table: &toml::Value, key: &str| -> Result<String, UnitGenError> {
        config_value(table, "keybindings", key)?
            .as_str()
            .filter(|v| !v.is_empty() && !v.contains(['\n', '\r', '\0']))
            .map(str::to_owned)
            .ok_or_else(|| {
                UnitGenError::GoldenMaster(format!("[keybindings].{key}: invalid string"))
            })
    };
    let number = |key: &str| -> Result<i64, UnitGenError> {
        config_value(config, "keybindings", key)?
            .as_integer()
            .filter(|v| *v > 0)
            .ok_or_else(|| {
                UnitGenError::GoldenMaster(format!(
                    "[keybindings].{key}: positive integer required"
                ))
            })
    };
    let enabled = config_bool(config, "keybindings", "enabled")?;
    let prefix = string(config, "tmux_prefix")?;
    if !prefix.starts_with("C-") || prefix.len() != 3 || !prefix.as_bytes()[2].is_ascii_lowercase()
    {
        return Err(UnitGenError::GoldenMaster(
            "[keybindings].tmux_prefix must be C- plus one lowercase ASCII letter".into(),
        ));
    }
    let editor_prefix = string(config, "vscode_prefix")?;
    if editor_prefix != format!("ctrl+{}", &prefix[2..]) {
        return Err(UnitGenError::GoldenMaster(
            "[keybindings].vscode_prefix must match tmux_prefix".into(),
        ));
    }
    let modifier = string(config, "desktop_modifier")?;
    let direct_modifier = string(config, "vscode_direct_modifier")?;
    if direct_modifier != "ctrl+alt" {
        return Err(UnitGenError::GoldenMaster(
            "vscode_direct_modifier must preserve the mobile-safe Ctrl+Alt pair".into(),
        ));
    }
    let desktop_editor_modifier = modifier
        .split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join("+");
    let accelerator = string(config, "desktop_accelerator")?;
    let header =
        "# AI-hint: Generated from mios.toml [keybindings] by mios-unit-gen keybindings.\n";
    let mut tmux = header.to_owned();
    let mut hypr = header.to_owned();
    let mut sway = header.to_owned();
    let mut desktop = header.to_owned();
    let mut editor = Vec::new();
    let mut mobile = Vec::new();
    let mut keys = BTreeSet::new();
    if enabled {
        tmux += &format!("unbind-key -a -T prefix\nset -g prefix {prefix}\nset -g prefix2 None\nbind-key {prefix} send-prefix\nset -s escape-time {}\nset -g repeat-time {}\nset -g history-limit {}\nset -g mouse {}\n", number("escape_time_ms")?, number("repeat_time_ms")?, number("history_limit")?, if config_bool(config, "keybindings", "mouse")? { "on" } else { "off" });
        let actions = config_value(config, "keybindings", "actions")?
            .as_array()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                UnitGenError::GoldenMaster("[keybindings].actions must not be empty".into())
            })?;
        let mut paths = Vec::new();
        let mut tmux_actions = Vec::new();
        for action in actions {
            let key = string(action, "key")?;
            let id = string(action, "id")?;
            if key.len() != 1
                || !key.as_bytes()[0].is_ascii_lowercase()
                || !keys.insert(key.clone())
            {
                return Err(UnitGenError::GoldenMaster(format!(
                    "[keybindings].actions duplicate or non-mobile key: {key}"
                )));
            }
            if !id.bytes().all(|v| v.is_ascii_lowercase() || v == b'-') {
                return Err(UnitGenError::GoldenMaster(format!(
                    "[keybindings].actions invalid id: {id}"
                )));
            }
            let command = string(action, "command")?;
            let desktop_command = string(action, "desktop_command")?;
            let label = string(action, "label")?;
            if [command.as_str(), desktop_command.as_str(), label.as_str()]
                .iter()
                .any(|v| v.contains('\''))
            {
                return Err(UnitGenError::GoldenMaster(format!(
                    "[keybindings].actions {id}: GVariant quote is unsupported"
                )));
            }
            tmux_actions.push((key.clone(), string(action, "tmux_command")?, label.clone()));
            hypr += &format!("bind = {modifier}, {key}, exec, {desktop_command}\n");
            let sway_modifier = modifier
                .split_whitespace()
                .map(|m| match m {
                    "CTRL" => "Ctrl",
                    "ALT" => "Mod1",
                    "SHIFT" => "Shift",
                    "SUPER" => "Mod4",
                    other => other,
                })
                .collect::<Vec<_>>()
                .join("+");
            sway += &format!("bindsym {sway_modifier}+{key} exec {desktop_command}\n");
            let path = format!(
                "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/mios-{id}/"
            );
            paths.push(format!("'{path}'"));
            desktop += &format!("\n[org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/mios-{id}]\nname='{label}'\ncommand='{desktop_command}'\nbinding='{accelerator}{key}'\n");
            let mut row = serde_json::json!({"key": format!("{editor_prefix} {key}"), "command": string(action, "vscode_command")?, "when": "!terminalFocus"});
            if let Some(shell) = action.get("vscode_shell").and_then(toml::Value::as_str) {
                row["args"] = serde_json::json!({"commands": ["workbench.action.terminal.new", {"command": "workbench.action.terminal.sendSequence", "args": {"text": format!("{shell}\r")}}]});
            }
            editor.push(row.clone());
            // The existing Ctrl+B chords remain editor-only so focused tmux
            // continues receiving its prefix. Direct aliases work at any focus.
            for direct in [&direct_modifier, &desktop_editor_modifier] {
                let mut alias = row.clone();
                alias["key"] = serde_json::json!(format!("{direct}+{key}"));
                if let Some(map) = alias.as_object_mut() {
                    map.remove("when");
                }
                // The workspace extension owns Ctrl+Alt+T; the generic editor
                // fallback is only active when that extension is not ready.
                if id == "terminal" && direct == &direct_modifier {
                    alias["when"] = serde_json::json!("!mios.workspaceReady");
                }
                editor.push(alias);
            }
            mobile.push(
                serde_json::json!({"name":label,"prefix":prefix,"key":key,"command":command}),
            );
        }
        let mut direct_keys = keys.clone();
        for binding in config_value(config, "keybindings", "vscode_direct_commands")?
            .as_array()
            .ok_or_else(|| UnitGenError::GoldenMaster("invalid vscode_direct_commands".into()))?
        {
            let key = string(binding, "key")?;
            let command = string(binding, "command")?;
            if key.len() != 1
                || !key.as_bytes()[0].is_ascii_lowercase()
                || !direct_keys.insert(key.clone())
                || !command.starts_with("workbench.")
            {
                return Err(UnitGenError::GoldenMaster(format!(
                    "invalid or duplicate direct IDE shortcut: {key} {command}"
                )));
            }
            editor.push(
                serde_json::json!({"key":format!("{direct_modifier}+{key}"),"command":command}),
            );
        }
        // Global workspace keys lead the list: VS Code evaluates keybindings
        // bottom-up, so the later `!mios.workspaceReady` Ctrl+Alt+T fallback
        // wins only while the extension is not ready.
        let mut workspace_rows = Vec::new();
        for binding in config_value(config, "keybindings", "vscode_workspace")?
            .as_array()
            .ok_or_else(|| UnitGenError::GoldenMaster("invalid vscode_workspace".into()))?
        {
            workspace_rows.push(serde_json::json!({
                "command": string(binding, "command")?,
                "key": string(binding, "key")?.to_lowercase(),
            }));
        }
        editor.splice(0..0, workspace_rows);
        desktop += &format!(
            "\n[org/gnome/settings-daemon/plugins/media-keys]\ncustom-keybindings=[{}]\n",
            paths.join(", ")
        );
        tmux += &render_tmux_keys(&doc, config, platform, &mut keys, &tmux_actions)?;
        if platform == "linux" {
            tmux += &tmux_desktop::render(&doc)?;
        }
    }
    let mut passthrough = config_value(config, "keybindings", "vscode_passthrough_commands")?
        .as_array()
        .ok_or_else(|| {
            UnitGenError::GoldenMaster("vscode_passthrough_commands must be an array".into())
        })?
        .iter()
        .map(|v| {
            v.as_str()
                .map(|v| format!("-{v}"))
                .ok_or_else(|| UnitGenError::GoldenMaster("invalid passthrough command".into()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    for command in config_value(config, "keybindings", "vscode_capture_commands")?
        .as_array()
        .ok_or_else(|| UnitGenError::GoldenMaster("invalid vscode_capture_commands".into()))?
    {
        let value = command
            .as_str()
            .filter(|value| !value.is_empty() && !value.starts_with('-'))
            .ok_or_else(|| UnitGenError::GoldenMaster("invalid IDE capture command".into()))?;
        if !passthrough.contains(&value.to_owned()) {
            passthrough.push(value.to_owned());
        }
    }
    let settings = serde_json::json!({"terminal.integrated.allowChords": config_bool(config,"keybindings","vscode_allow_chords")?, "terminal.integrated.allowMnemonics": config_bool(config,"keybindings","vscode_allow_mnemonics")?, "terminal.integrated.commandsToSkipShell": passthrough});
    let encode = |value: &serde_json::Value| {
        // Cargo can unify mios-task's preserve_order feature into a CI build.
        // Canonicalize nested maps so standalone/runtime and workspace builds
        // project the same bytes regardless of that unrelated feature.
        let mut canonical = value.clone();
        canonical.sort_all_objects();
        serde_json::to_string_pretty(&canonical).expect("JSON value serializes") + "\n"
    };
    let mut manifest: serde_json::Value =
        serde_json::from_str(include_str!("workspace-extension.json"))
            .expect("valid bundled workspace extension manifest");
    let mut shortcuts = Vec::new();
    let mut seen = BTreeSet::new();
    let mut assigned = BTreeSet::new();
    if enabled {
        for binding in config_value(config, "keybindings", "vscode_workspace")?
            .as_array()
            .ok_or_else(|| UnitGenError::GoldenMaster("invalid vscode_workspace".into()))?
        {
            let key = string(binding, "key")?.to_lowercase();
            let command = string(binding, "command")?;
            if !seen.insert(key.clone())
                || !assigned.insert(command.clone())
                || !manifest["contributes"]["commands"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|row| row["command"] == command))
            {
                return Err(UnitGenError::GoldenMaster(format!(
                    "invalid or duplicate workspace shortcut: {key} {command}"
                )));
            }
            shortcuts.push(
                serde_json::json!({"command":command,"key":key,"when":"mios.workspaceReady"}),
            );
        }
    }
    manifest["contributes"]["keybindings"] = serde_json::Value::Array(shortcuts);
    Ok(BTreeMap::from([
        ("usr/share/mios/extensions/mios-workspace/package.json".into(), encode(&manifest)),
        ("usr/share/mios/tmux/mios-keys.tmux.conf".into(), tmux),
        ("etc/tmux.conf".into(), format!("{header}source-file /usr/share/mios/tmux/mios-theme.tmux.conf\nsource-file /usr/share/mios/tmux/mios-keys.tmux.conf\n")),
        // The retired hand-written Blink layer: every mobile key now lives in [keybindings.tmux]; legacy
        // `source-file` references keep working by loading the one global profile.
        ("usr/share/mios/tmux/blink-mobile-keys.tmux.conf".into(), format!("{header}# Retired Blink mobile layer: the global MiOS-Tmux profile carries every mobile key ([keybindings.tmux]).\nsource-file /etc/tmux.conf\n")),
        ("usr/share/mios/hyprland/mios-keys.conf".into(), hypr),
        ("usr/share/mios/sway/mios-keys.conf".into(), sway),
        ("etc/dconf/db/local.d/10-mios-keybindings".into(), desktop),
        ("usr/share/mios/keybindings/vscode-keybindings.json".into(), encode(&serde_json::Value::Array(editor.clone()))),
        ("usr/share/mios/keybindings/vscode-settings.json".into(), encode(&settings)),
        ("usr/share/mios/keybindings/mobile-shortcuts.json".into(), encode(&serde_json::Value::Array(mobile))),
        ("etc/skel/.config/Code/User/keybindings.json".into(), encode(&serde_json::Value::Array(editor.clone()))),
        ("etc/skel/.local/share/code-server/User/keybindings.json".into(), encode(&serde_json::Value::Array(editor))),
    ]))
}

fn config_value<'a>(
    table: &'a toml::Value,
    section: &str,
    key: &str,
) -> Result<&'a toml::Value, UnitGenError> {
    table.get(key).ok_or_else(|| {
        UnitGenError::GoldenMaster(format!("[{section}].{key} is missing from SSOT"))
    })
}

fn config_bool(table: &toml::Value, section: &str, key: &str) -> Result<bool, UnitGenError> {
    config_value(table, section, key)?
        .as_bool()
        .ok_or_else(|| UnitGenError::GoldenMaster(format!("[{section}].{key} must be a boolean")))
}

pub fn render_cockpit(ssot: &str) -> Result<String, UnitGenError> {
    let doc: toml::Value = toml::from_str(ssot)?;
    let config = config_value(&doc, "root", "cockpit")?;
    let allow = config_bool(config, "cockpit", "allow_unencrypted")?;
    let login = config_bool(config, "cockpit", "login_to")?;
    let idle = config_value(config, "cockpit", "idle_timeout")?
        .as_integer()
        .filter(|v| *v >= 0)
        .ok_or_else(|| {
            UnitGenError::GoldenMaster(
                "[cockpit].idle_timeout must be a nonnegative integer".into(),
            )
        })?;
    Ok(format!("# AI-hint: Cockpit web console settings projected from mios.toml [cockpit]; regenerate with mios-unit-gen cockpit, never edit.\n# Cockpit configuration file\n[WebService]\nAllowUnencrypted = {allow}\nLoginTo = {login}\n\n[Session]\nIdleTimeout = {idle}\n"))
}

fn install_fs(install: &toml::Value) -> Result<&str, UnitGenError> {
    let fs = config_value(install, "bootc_install", "root_fs_type")?
        .as_str()
        .ok_or_else(|| {
            UnitGenError::GoldenMaster("[bootc_install].root_fs_type must be a string".into())
        })?;
    if !matches!(fs, "xfs" | "ext4" | "btrfs") {
        return Err(UnitGenError::GoldenMaster(format!(
            "[bootc_install].root_fs_type = {fs:?} is not one of bootc's xfs | ext4 | btrfs"
        )));
    }
    Ok(fs)
}

fn install_gb(install: &toml::Value, key: &str) -> Result<i64, UnitGenError> {
    config_value(install, "bootc_install", key)?
        .as_integer()
        .filter(|v| *v > 0)
        .ok_or_else(|| {
            UnitGenError::GoldenMaster(format!("[bootc_install].{key} must be a positive integer"))
        })
}

/// bootc's install configuration ([install] in a usr/lib/bootc/install/*.toml
/// drop-in), from mios.toml [bootc_install]. bootc parses that table with
/// deny_unknown_fields, so only keys bootc documents are emitted.
pub fn render_bootc_install(ssot: &str) -> Result<String, UnitGenError> {
    let doc: toml::Value = toml::from_str(ssot)?;
    let fs = install_fs(config_value(&doc, "root", "bootc_install")?)?;
    Ok(format!("# AI-hint: bootc install configuration projected from mios.toml [bootc_install]; regenerate with mios-unit-gen bootc-install, never edit.\n[install]\nroot-fs-type = \"{fs}\"\n"))
}

/// The root partition for systemd-repart, from the same [bootc_install] table, so
/// the filesystem bootc formats and the one repart declares cannot disagree.
pub fn render_repart_root(ssot: &str) -> Result<String, UnitGenError> {
    let doc: toml::Value = toml::from_str(ssot)?;
    let install = config_value(&doc, "root", "bootc_install")?;
    let fs = install_fs(install)?;
    let min = install_gb(install, "root_min_gb")?;
    let pad = install_gb(install, "root_padding_gb")?;
    Ok(format!("# AI-hint: Root partition for systemd-repart projected from mios.toml [bootc_install]; regenerate with mios-unit-gen bootc-install, never edit.\n[Partition]\nType=root\n# Grows to fill the disk: no SizeMaxBytes.\nSizeMinBytes={min}G\nPaddingMinBytes={pad}G\nFormat={fs}\n"))
}

/// The partition table bootc-image-builder reads from the image
/// (usr/lib/image-builder/bootc/disk.yaml): the CoreOS layout and labels, with the
/// root filesystem and its verity feature taken from [bootc_install]. No
/// `mkfs_options` map is emitted (the builder cannot parse one), so --rootfs and
/// this table cannot disagree.
pub fn render_disk_yaml(ssot: &str) -> Result<String, UnitGenError> {
    let doc: toml::Value = toml::from_str(ssot)?;
    let install = config_value(&doc, "root", "bootc_install")?;
    let fs = install_fs(install)?;
    let label = config_value(install, "bootc_install", "root_label")?
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            UnitGenError::GoldenMaster(
                "[bootc_install].root_label must be a non-empty string".into(),
            )
        })?;
    let verity = config_value(install, "bootc_install", "root_verity")?
        .as_bool()
        .ok_or_else(|| {
            UnitGenError::GoldenMaster("[bootc_install].root_verity must be a boolean".into())
        })?;
    if verity && fs != "ext4" {
        return Err(UnitGenError::GoldenMaster(format!(
            "[bootc_install].root_verity needs root_fs_type = \"ext4\", not {fs:?}"
        )));
    }
    let features = if verity {
        "\n        features: [verity]"
    } else {
        ""
    };
    Ok(format!("# AI-hint: bootc-image-builder partition table projected from mios.toml [bootc_install]; regenerate with mios-unit-gen bootc-install, never edit.\nmount_configuration: systemd\npartition_table:\n  type: gpt\n  uuid: \"00000000-0000-4000-a000-000000000000\"\n  partitions:\n    - size: 1 MiB\n      bootable: true\n      type: 21686148-6449-6E6F-744E-656564454649\n      uuid: FAC7F1FB-3E8D-4137-A512-961DE09A5549\n    - size: 501 MiB\n      type: C12A7328-F81F-11D2-BA4B-00A0C93EC93B\n      uuid: 68B2905B-DF3E-4FB3-80FA-49D1E773AA33\n      payload_type: filesystem\n      payload:\n        type: vfat\n        mountpoint: /boot/efi\n        label: EFI-SYSTEM\n        fstab_options: umask=0077,shortname=winnt\n        fstab_freq: 0\n        fstab_passno: 2\n    - size: 1 GiB\n      type: 0FC63DAF-8483-4772-8E79-3D69D8477DE4\n      uuid: CB07C243-BC44-4717-853E-28852021225B\n      payload_type: filesystem\n      payload:\n        type: ext4\n        mountpoint: /boot\n        label: boot\n        fstab_options: defaults\n        fstab_freq: 1\n        fstab_passno: 2\n    - type: 0FC63DAF-8483-4772-8E79-3D69D8477DE4\n      uuid: 6264D520-3FB9-423F-8AB8-7A0A8E3D3562\n      payload_type: filesystem\n      payload:\n        type: {fs}\n        mountpoint: /\n        label: {label}{features}\n        fstab_options: defaults\n        fstab_freq: 0\n        fstab_passno: 0\n"))
}

/// The enrollment consumer sources this file in Bash. Escape double-quote
/// syntax rather than letting a TOML value become a shell expansion.
pub fn render_ipa_enroll(ssot: &str) -> Result<String, UnitGenError> {
    let doc: toml::Value = toml::from_str(ssot)?;
    let identity = config_value(&doc, "root", "identity")?;
    let config = config_value(identity, "identity", "ipa")?;
    let enabled = config_bool(config, "identity.ipa", "enabled")?;
    let mut out = format!("# AI-hint: FreeIPA zero-touch enrollment settings projected from mios.toml [identity.ipa]; regenerate with mios-unit-gen ipa-enroll, never edit.\n# FreeIPA Zero-Touch Enrollment Config\nMIOS_IPA_ENABLED=\"{enabled}\"\n");
    for (key, variable) in [
        ("realm", "MIOS_IPA_REALM"),
        ("server", "MIOS_IPA_SERVER"),
        ("domain", "MIOS_IPA_DOMAIN"),
        ("enroll_principal", "MIOS_IPA_ENROLL_PRINCIPAL"),
        ("otp_file", "MIOS_IPA_OTP_FILE"),
        ("otp_key", "MIOS_IPA_OTP_KEY"),
    ] {
        let raw = config_value(config, "identity.ipa", key)?
            .as_str()
            .ok_or_else(|| {
                UnitGenError::GoldenMaster(format!("[identity.ipa].{key} must be a string"))
            })?;
        // A value that is wholly one `${MIOS_*}` reference names the key that declares it
        // (otp_file is the machine's one root-only secrets file, [remote.gnome].credentials_file)
        // and projects that key's value. Anything else is projected literally, `$` escaped below.
        let resolved;
        let value = match mios_resolver::expand::sole_reference(raw) {
            Some(name) => {
                resolved = ssot_reference(&doc, name, &Exports::new()).ok_or_else(|| {
                    UnitGenError::GoldenMaster(format!(
                        "[identity.ipa].{key} = {raw:?} names a key the SSOT does not resolve"
                    ))
                })?;
                resolved.as_str()
            }
            None => raw,
        };
        if value.chars().any(char::is_control) {
            return Err(UnitGenError::GoldenMaster(format!(
                "[identity.ipa].{key} must not contain control characters"
            )));
        }
        if key == "otp_key"
            && (value.is_empty()
                || !value.bytes().enumerate().all(|(i, c)| {
                    c.is_ascii_alphabetic() || c == b'_' || (i > 0 && c.is_ascii_digit())
                }))
        {
            return Err(UnitGenError::GoldenMaster(
                "[identity.ipa].otp_key must be a shell variable name".into(),
            ));
        }
        out.push_str(variable);
        out.push_str("=\"");
        for c in value.chars() {
            if matches!(c, '\\' | '"' | '$' | '`') {
                out.push('\\');
            }
            out.push(c);
        }
        out.push_str("\"\n");
    }
    Ok(out)
}

/// A capability name is a drop-in file stem and a path component: nothing else.
fn blade_cap_check(table: &str, key: &str, cap: &str) -> Result<(), UnitGenError> {
    if cap.is_empty()
        || !cap
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err(UnitGenError::GoldenMaster(format!(
            "blade.{table}.{key}: unsafe capability {cap:?}"
        )));
    }
    Ok(())
}

/// `[blade.<table>]`: unit -> string | string array, trimmed, blanks dropped.
fn blade_cap_table(
    doc: &toml::Value,
    table: &str,
) -> Result<BTreeMap<String, Vec<String>>, UnitGenError> {
    let mut out = BTreeMap::new();
    let Some(t) = doc.get("blade").and_then(|b| b.get(table)) else {
        return Ok(out);
    };
    let t = t
        .as_table()
        .ok_or_else(|| UnitGenError::GoldenMaster(format!("[blade.{table}] must be a table")))?;
    for (service, value) in t {
        let values = match value {
            toml::Value::String(s) => vec![s.clone()],
            toml::Value::Array(values) => values
                .iter()
                .map(|v| {
                    v.as_str().map(str::to_owned).ok_or_else(|| {
                        UnitGenError::GoldenMaster(format!(
                            "blade.{table}.{service}: capabilities must be strings"
                        ))
                    })
                })
                .collect::<Result<Vec<_>, _>>()?,
            _ => {
                return Err(UnitGenError::GoldenMaster(format!(
                    "blade.{table}.{service}: expected a string or string array"
                )))
            }
        };
        let caps: Vec<String> = values
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        for cap in &caps {
            blade_cap_check(table, service, cap)?;
        }
        out.insert(service.clone(), caps);
    }
    Ok(out)
}

/// `[blade].<key>`: a plain string array of capabilities.
fn blade_cap_list(doc: &toml::Value, key: &str) -> Result<Vec<String>, UnitGenError> {
    let Some(v) = doc.get("blade").and_then(|b| b.get(key)) else {
        return Ok(Vec::new());
    };
    let arr = v.as_array().ok_or_else(|| {
        UnitGenError::GoldenMaster(format!("[blade].{key} must be a string array"))
    })?;
    let mut out = Vec::new();
    for item in arr {
        let cap = item
            .as_str()
            .ok_or_else(|| {
                UnitGenError::GoldenMaster(format!("[blade].{key}: entries must be strings"))
            })?
            .trim();
        blade_cap_check(key, "-", cap)?;
        out.push(cap.to_owned());
    }
    Ok(out)
}

/// Render only the capability files this projection owns; service drop-ins
/// maintained elsewhere under the same directory remain untouched.
pub fn render_blade_dropins(ssot: &str) -> Result<BTreeMap<String, String>, UnitGenError> {
    let doc: toml::Value = toml::from_str(ssot)?;
    let requires = blade_cap_table(&doc, "requires")?;
    let any_of = blade_cap_table(&doc, "any_of")?;
    let opt_in: BTreeSet<String> = blade_cap_list(&doc, "opt_in_caps")?.into_iter().collect();
    let unique: BTreeSet<&String> = requires.values().flatten().collect();
    let mut out = BTreeMap::new();
    for cap in unique {
        out.insert(format!("{DROPINS}/blade-{cap}.conf"), format!(
            "# AI-hint: GENERATED systemd capability drop-in for MiOS (WS-BLADE). DO NOT EDIT -- regenerate via mios-unit-gen blade-dropins.\n[Unit]\nConditionPathExists=/etc/mios/blade.d/{cap}\n"
        ));
    }
    // An OR cannot be one file per capability: systemd ANDs unprefixed
    // conditions, so each any_of unit gets its own drop-in whose `|`-prefixed
    // lines are ORed (and ANDed with any unprefixed capability on the unit).
    for (service, caps) in &any_of {
        if caps.is_empty() {
            return Err(UnitGenError::GoldenMaster(format!(
                "blade.any_of.{service}: lists no capability"
            )));
        }
        if requires.contains_key(service) {
            return Err(UnitGenError::GoldenMaster(format!(
                "{service} is in both [blade.requires] and [blade.any_of]"
            )));
        }
        let mut body = format!(
            "# AI-hint: GENERATED systemd any-of capability drop-in for {service} (WS-BLADE). DO NOT EDIT -- regenerate via mios-unit-gen blade-dropins.\n[Unit]\n"
        );
        for cap in caps {
            body.push_str(&format!("ConditionPathExists=|/etc/mios/blade.d/{cap}\n"));
        }
        out.insert(format!("{DROPINS}/blade-any-{service}.conf"), body);
    }
    // [blade.hardware_roles]: the drop-in sits on the unit itself, so a hardware-facing
    // unit is gated the day it lands. Both lines are false on a hosted node.
    let marker = doc
        .get("blade")
        .and_then(|b| b.get("bare_metal_marker"))
        .and_then(|v| v.as_str());
    for (unit, roles) in blade_cap_table(&doc, "hardware_roles")? {
        let marker = marker
            .filter(|m| m.starts_with('/') && m.bytes().all(|c| c.is_ascii_graphic()))
            .ok_or_else(|| UnitGenError::GoldenMaster(
                "[blade].bare_metal_marker must be an absolute path: [blade.hardware_roles] units wait for it".into(),
            ))?;
        let [role] = roles.as_slice() else {
            return Err(UnitGenError::GoldenMaster(format!(
                "blade.hardware_roles.{unit}: expected exactly one role"
            )));
        };
        blade_cap_check("hardware_roles", "unit", &unit)?;
        out.insert(format!("usr/lib/systemd/system/{unit}.service.d/{HARDWARE_ROLE_DROPIN}"), format!(
            "# AI-hint: GENERATED hardware-role drop-in for {unit} (role {role}). DO NOT EDIT -- regenerate via mios-unit-gen blade-dropins.\n[Unit]\nConditionPathExists={marker}\nConditionVirtualization=no\n"
        ));
    }
    // k3s/Pacemaker placement is an AND of node labels; it cannot express the
    // opt-in alternative, so an any_of unit places by its archetype-granted caps.
    let mut placement = requires.clone();
    for (service, caps) in &any_of {
        let granted: Vec<String> = caps
            .iter()
            .filter(|c| !opt_in.contains(*c))
            .cloned()
            .collect();
        placement.insert(service.clone(), granted);
    }
    let mut selectors = String::from(
        "# AI-hint: GENERATED k3s nodeSelectors/tolerations from mios.toml [blade.requires] SSOT (task_2236). DO NOT EDIT.\n# Rendered by mios-unit-gen blade-dropins.\nservices:\n"
    );
    let mut pcs = String::from(
        "# AI-hint: GENERATED Pacemaker location constraint rules from mios.toml [blade.requires] SSOT (task_2236). DO NOT EDIT.\n# Rendered by mios-unit-gen blade-dropins.\n"
    );
    for (service, caps) in &placement {
        selectors.push_str(&format!("  {service}:\n    nodeSelector:\n"));
        for cap in caps {
            selectors.push_str(&format!("      mios.capability/{cap}: \"true\"\n"));
        }
        selectors.push_str("    tolerations:\n");
        for cap in caps {
            selectors.push_str(&format!("      - key: \"mios.capability/{cap}\"\n        operator: \"Exists\"\n        effect: \"NoSchedule\"\n"));
        }
        if !caps.is_empty() {
            let conditions = caps
                .iter()
                .map(|c| format!("mios-cap-{c} eq true"))
                .collect::<Vec<_>>()
                .join(" and ");
            pcs.push_str(&format!(
                "pcs constraint location {service} rule score=100 {conditions}\n"
            ));
        }
    }
    out.insert(format!("{DROPINS}/k3s-node-selectors.yaml"), selectors);
    out.insert(format!("{DROPINS}/pcs-location-rules.pcs"), pcs);
    Ok(out)
}

pub fn render_blade_karg(ssot: &str) -> Result<String, UnitGenError> {
    let doc: toml::Value = toml::from_str(ssot)?;
    let blade = doc.get("blade");
    let kind = blade
        .and_then(|b| b.get("type"))
        .and_then(toml::Value::as_str)
        .unwrap_or("")
        .trim();
    if kind.is_empty() {
        return Err(UnitGenError::GoldenMaster(
            "[blade].type is empty -- refusing to emit an empty blade karg".into(),
        ));
    }
    if !blade
        .and_then(|b| b.get("archetypes"))
        .and_then(toml::Value::as_table)
        .is_some_and(|a| a.contains_key(kind))
    {
        return Err(UnitGenError::GoldenMaster(format!(
            "[blade].type = {kind:?} names no archetype in [blade.archetypes]"
        )));
    }
    let token = toml::Value::String(format!("mios.blade={kind}"));
    Ok(format!(
        "# AI-hint: GENERATED from mios.toml [blade].type. DO NOT EDIT; regenerate via mios-unit-gen blade-karg. Installer, Butane kernel_arguments and `mios blade set` override it on the cmdline, where role-apply reads the LAST mios.blade= token.\n# AI-related: usr/share/mios/mios.toml, usr/libexec/mios/role-apply, tools/native/mios-unit-gen/src/lib.rs\n# bootc kargs.d: bare `kargs = [...]` only. NO [kargs] table header.\n\nkargs = [\n    {token}\n]\n"
    ))
}

fn collect_kargs_conflicts(tokens: &[String]) -> Vec<String> {
    let mut conflicts = Vec::new();
    let mut lockdown_vals: Vec<&str> = Vec::new();
    let mut iommu_vals: Vec<&str> = Vec::new();
    let mut iommu_passthrough_vals: Vec<&str> = Vec::new();
    let mut iommu_strict_vals: Vec<&str> = Vec::new();
    for tok in tokens {
        if let Some((k, v)) = tok.split_once('=') {
            match k {
                "lockdown" if !lockdown_vals.contains(&v) => lockdown_vals.push(v),
                "iommu" if !iommu_vals.contains(&v) => iommu_vals.push(v),
                "iommu.passthrough" if !iommu_passthrough_vals.contains(&v) => {
                    iommu_passthrough_vals.push(v)
                }
                "iommu.strict" if !iommu_strict_vals.contains(&v) => iommu_strict_vals.push(v),
                _ => {}
            }
        }
    }
    if lockdown_vals.len() > 1 {
        conflicts.push(format!(
            "contradictory kernel lockdown values: {}",
            lockdown_vals
                .iter()
                .map(|v| format!("lockdown={v}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if iommu_vals.len() > 1 {
        conflicts.push(format!(
            "contradictory IOMMU mode values: {}",
            iommu_vals
                .iter()
                .map(|v| format!("iommu={v}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if iommu_vals.contains(&"pt") && iommu_passthrough_vals.contains(&"0") {
        conflicts.push(
            "contradictory IOMMU arguments: iommu=pt alongside iommu.passthrough=0".to_owned(),
        );
    }
    if iommu_vals.contains(&"pt") && iommu_strict_vals.contains(&"1") {
        conflicts
            .push("contradictory IOMMU arguments: iommu=pt alongside iommu.strict=1".to_owned());
    }
    conflicts
}

/// Preserve drop-in filename ordering and each file's token ordering. A bad
/// drop-in aborts the projection before the existing command line is written.
pub fn render_uki_cmdline(root: &Path) -> Result<String, UnitGenError> {
    render_uki_cmdline_with_toml(root, None)
}

pub fn render_uki_cmdline_with_toml(
    root: &Path,
    toml_override: Option<&Path>,
) -> Result<String, UnitGenError> {
    let policy = load_cpu_mitigations_policy(root, toml_override)?;
    let directory = root.join("usr/lib/bootc/kargs.d");
    let mut files = Vec::new();
    for entry in fs::read_dir(&directory)? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "toml") {
            files.push(path);
        }
    }
    files.sort();
    let mut tokens = Vec::new();
    let mut last_values: BTreeMap<String, String> = BTreeMap::new();
    for file in files {
        let doc: toml::Value = fs::read_to_string(&file)?
            .parse()
            .map_err(|e| UnitGenError::GoldenMaster(format!("{}: {e}", file.display())))?;
        if let Some(value) = doc.get("kargs") {
            let args = value.as_array().ok_or_else(|| {
                UnitGenError::GoldenMaster(format!(
                    "{}: kargs must be a string array",
                    file.display()
                ))
            })?;
            for arg in args {
                let token = arg.as_str().ok_or_else(|| {
                    UnitGenError::GoldenMaster(format!(
                        "{}: kargs must contain strings",
                        file.display()
                    ))
                })?;
                if policy.forbidden.iter().any(|f| f == token) {
                    return Err(UnitGenError::GoldenMaster(format!(
                        "{}: contradictory CPU mitigation argument forbidden: {token}",
                        file.display()
                    )));
                }
                tokens.push(token.to_owned());
                if let Some((k, v)) = token.split_once('=') {
                    last_values.insert(k.to_string(), v.to_string());
                }
            }
        }
    }
    for req in &policy.required {
        let (req_key, req_val) = req.split_once('=').ok_or_else(|| {
            UnitGenError::GoldenMaster(format!("required CPU mitigation must be key=value: {req}"))
        })?;
        match last_values.get(req_key) {
            None => {
                return Err(UnitGenError::GoldenMaster(format!(
                    "missing required CPU mitigation: {req}"
                )));
            }
            Some(actual_val) if actual_val != req_val => {
                return Err(UnitGenError::GoldenMaster(format!(
                    "contradictory CPU mitigation argument forbidden: {req_key}={actual_val}"
                )));
            }
            _ => {}
        }
    }
    let conflicts = collect_kargs_conflicts(&tokens);
    if !conflicts.is_empty() {
        return Err(UnitGenError::GoldenMaster(conflicts.join("; ")));
    }
    Ok(tokens.join(" ").trim().to_owned() + "\n")
}

/// Both the CLI and the daemon use this comparison, so neither can certify a
/// different destination or a check that never renders its subject.
pub fn project_deployment(
    root: &Path,
    kind: DeploymentKind,
    check: bool,
    toml_override: Option<&Path>,
) -> Result<usize, UnitGenError> {
    let files = match kind {
        DeploymentKind::Keybindings => render_keybindings(&fs::read_to_string(
            toml_override.unwrap_or(&root.join(SSOT)),
        )?)?,
        DeploymentKind::RoleUnits => BTreeMap::from([(
            role_units::ROLE_UNITS_JSON.to_owned(),
            role_units::render_role_units(&fs::read_to_string(
                toml_override.unwrap_or(&root.join(SSOT)),
            )?)?,
        )]),
        DeploymentKind::BladeDropins => render_blade_dropins(&fs::read_to_string(
            toml_override.unwrap_or(&root.join(SSOT)),
        )?)?,
        DeploymentKind::BladeKarg => BTreeMap::from([(
            BLADE_KARG.to_owned(),
            render_blade_karg(&fs::read_to_string(
                toml_override.unwrap_or(&root.join(SSOT)),
            )?)?,
        )]),
        DeploymentKind::UkiCmdline => BTreeMap::from([(
            UKI_CMDLINE.to_owned(),
            render_uki_cmdline_with_toml(root, toml_override)?,
        )]),
        DeploymentKind::Cockpit => BTreeMap::from([(
            COCKPIT_CONF.to_owned(),
            render_cockpit(&fs::read_to_string(
                toml_override.unwrap_or(&root.join(SSOT)),
            )?)?,
        )]),
        DeploymentKind::HaBackendPreset => BTreeMap::from([(
            HA_BACKEND_PRESET.to_owned(),
            render_ha_backend_preset(
                &fs::read_to_string(toml_override.unwrap_or(&root.join(SSOT)))?,
                &fs::read_to_string(root.join(HA_BACKEND_PRESET))?,
            )?,
        )]),
        DeploymentKind::IpaEnroll => BTreeMap::from([(
            IPA_ENROLL_ENV.to_owned(),
            render_ipa_enroll(&fs::read_to_string(
                toml_override.unwrap_or(&root.join(SSOT)),
            )?)?,
        )]),
        DeploymentKind::BootcInstall => {
            let ssot = fs::read_to_string(toml_override.unwrap_or(&root.join(SSOT)))?;
            BTreeMap::from([
                (BOOTC_INSTALL_CONF.to_owned(), render_bootc_install(&ssot)?),
                (REPART_ROOT_CONF.to_owned(), render_repart_root(&ssot)?),
                (BIB_DISK_YAML.to_owned(), render_disk_yaml(&ssot)?),
            ])
        }
    };
    let mut drift = Vec::new();
    for (relative, body) in &files {
        let path = root.join(relative);
        if check {
            match fs::read_to_string(&path) {
                Ok(have) => {
                    if matches!(kind, DeploymentKind::UkiCmdline) {
                        let policy = load_cpu_mitigations_policy(root, toml_override)?;
                        let tokens: Vec<&str> = have.split_whitespace().collect();
                        let mut disk_kargs: BTreeMap<&str, &str> = BTreeMap::new();
                        for token in &tokens {
                            if policy.forbidden.iter().any(|f| f == token) {
                                drift.push(format!(
                                    "{relative}: contradictory CPU mitigation argument forbidden: {token}"
                                ));
                            }
                            if let Some((k, v)) = token.split_once('=') {
                                disk_kargs.insert(k, v);
                            }
                        }
                        for req in &policy.required {
                            if let Some((k, v)) = req.split_once('=') {
                                match disk_kargs.get(k) {
                                    None => drift.push(format!(
                                        "{relative}: missing required CPU mitigation: {req}"
                                    )),
                                    Some(actual) if *actual != v => drift.push(format!(
                                        "{relative}: contradictory CPU mitigation argument forbidden: {k}={actual}"
                                    )),
                                    _ => {}
                                }
                            }
                        }
                        let disk_tokens: Vec<String> =
                            tokens.iter().map(|t| (*t).to_owned()).collect();
                        for conflict in collect_kargs_conflicts(&disk_tokens) {
                            drift.push(format!("{relative}: {conflict}"));
                        }
                    }
                    if have != *body {
                        drift.push(format!("{relative}: drifted from SSOT"));
                    }
                }
                Err(e) => drift.push(format!("{relative}: cannot read projection: {e}")),
            }
        } else {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, body)?;
        }
    }
    if !drift.is_empty() {
        return Err(UnitGenError::GoldenMaster(drift.join("\n")));
    }
    Ok(files.len())
}

#[derive(Deserialize, Debug, Clone)]
pub struct SsotRoot {
    pub security: Option<SecurityTable>,
    pub units: Option<BTreeMap<String, toml::Value>>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct SecurityTable {
    pub privileged_units: Option<PrivilegedUnitsRoster>,
    pub sandbox_baseline: Option<SandboxBaseline>,
}

/// `[security.sandbox_baseline]`: deny-by-default directives baked into every
/// long-running `.service` the generator renders. `enabled = false` (the
/// vendor default until the shipped units are regenerated) keeps the renderer
/// a pure projection; the unconfined roster and `[units.<n>.Service.sandbox]`
/// are the two exits.
#[derive(Deserialize, Debug, Clone, Default)]
pub struct SandboxBaseline {
    pub enabled: Option<bool>,
    /// `Key=Value` lines, emitted in this order; an empty value is legal
    /// (`CapabilityBoundingSet=` drops every capability).
    pub directives: Option<Vec<String>>,
}

/// Append the baseline to a `[Service]` body: skip keys the unit already
/// declares, apply `sandbox` overrides (string = replace, `""`/false = omit,
/// array = repeated lines), then emit overrides naming keys outside the
/// baseline (e.g. `ReadWritePaths`) after it.
fn push_sandbox_baseline(
    out: &mut String,
    baseline: &SandboxBaseline,
    declared: &BTreeMap<&str, &toml::Value>,
    sandbox: Option<&toml::value::Table>,
) {
    let empty = toml::value::Table::new();
    let sandbox = sandbox.unwrap_or(&empty);
    let mut seen: Vec<&str> = Vec::new();
    let emit = |out: &mut String, k: &str, v: &toml::Value| match v {
        toml::Value::String(s) if !s.is_empty() => out.push_str(&format!("{k}={s}\n")),
        toml::Value::Array(a) => {
            for i in a.iter().filter_map(|i| i.as_str()) {
                out.push_str(&format!("{k}={i}\n"));
            }
        }
        toml::Value::Boolean(true) => out.push_str(&format!("{k}=yes\n")),
        _ => {}
    };
    for line in baseline.directives.iter().flatten() {
        let (k, default) = line.split_once('=').unwrap_or((line.as_str(), ""));
        seen.push(k);
        if declared.contains_key(k) {
            continue;
        }
        match sandbox.get(k) {
            Some(v) => emit(out, k, v),
            None if default.is_empty() => out.push_str(&format!("{k}=\n")),
            None => out.push_str(&format!("{k}={default}\n")),
        }
    }
    for (k, v) in sandbox {
        if !seen.contains(&k.as_str()) && !declared.contains_key(k.as_str()) {
            emit(out, k, v);
        }
    }
}

#[derive(Deserialize, Debug, Clone)]
pub struct PrivilegedUnitsRoster {
    pub unconfined: Option<Vec<String>>,
    pub root: Option<Vec<String>>,
    pub legacy_root: Option<Vec<String>>,
}

/// systemd expands `${VAR}` only in Exec*= command lines, and `${VAR:-default}`
/// nowhere at all (it is shell syntax). So the projection resolves, from SSOT:
///   * `${NAME}` outside Exec*= -- systemd would hand the daemon the literal;
///   * `${NAME:-default}` ANYWHERE -- systemd never expands it, Exec*= included;
///
/// where NAME is `MIOS_PORTS_<key>` / `MIOS_PORT_<key>` ([ports].<key> +
/// stack_id * 10000), `MIOS_NETWORK_<key>` ([network].<key>), or
/// `MIOS_IDENTITY_USERNAME` ([identity].username), or
/// `MIOS_REMOTE_RDP_OPERATOR_UID` ([remote.rdp].operator_uid). A bare `${NAME}`
/// on an Exec*= line stays: that is a runtime reference systemd expands from
/// the unit's environment. A name the SSOT does not declare is left as written,
/// and `unexpandable_placeholders` turns what survives into a gate failure.
///
/// `keep_bake` is the tracked projection's mode: `MIOS_PORTS_*`, `MIOS_PORT_*`
/// and `MIOS_NETWORK_*` stay as written, exactly as main ships them, because
/// the bake renderer (automation/34-render-quadlets.sh, mios-render-quadlets)
/// substitutes them in the image and mios-pull runs the same renderer on a
/// git-root host, both from the layered SSOT of the host being built. Only the
/// account names (`MIOS_IDENTITY_USERNAME`, `MIOS_REMOTE_RDP_OPERATOR_UID`) are
/// still resolved into the tracked file.
fn resolve_port_placeholders(
    key: &str,
    value: &str,
    ssot: Option<&toml::Value>,
    keep_bake: bool,
    exports: &Exports,
) -> String {
    let Some(ssot) = ssot else {
        return value.to_owned();
    };
    let exec = key.starts_with("Exec");
    let ports = ssot.get("ports");
    let offset = ports
        .and_then(|p| p.get("stack_id"))
        .and_then(|v| {
            v.as_integer()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .unwrap_or(0)
        * 10000;
    let lookup = |name: &str| -> Option<String> {
        if let Some(key) = name.strip_prefix("MIOS_AI_ENGINE_POLICY_") {
            let value = ssot
                .get("ai")?
                .get("engine_policy")?
                .get(key.to_ascii_lowercase())?
                .as_integer()?;
            return (value > 0).then(|| value.to_string());
        }
        // Typed inference budgets and lease refresh intervals are projected before
        // shipping units; systemd cannot interpolate its resource/timer directives.
        for (prefix, table) in [
            ("MIOS_LLAMACPP_DISTRIBUTED_", "distributed"),
            ("MIOS_LLAMACPP_SHARING_", "sharing"),
        ] {
            if let Some(key) = name.strip_prefix(prefix) {
                let value = ssot
                    .get("llamacpp")?
                    .get(table)?
                    .get(key.to_ascii_lowercase())?
                    .as_integer()?;
                return (value > 0).then(|| value.to_string());
            }
        }
        if name == "MIOS_REMOTE_RDP_OPERATOR_UID" {
            let uid = ssot
                .get("remote")?
                .get("rdp")?
                .get("operator_uid")?
                .as_integer()?;
            // Root and the reserved invalid UID cannot own the desktop broker.
            return (uid > 0 && uid < i64::from(u32::MAX)).then(|| uid.to_string());
        }
        if name == "MIOS_IDENTITY_USERNAME" {
            let username = ssot.get("identity")?.get("username")?.as_str()?;
            return (!username.trim().is_empty() && !username.chars().any(char::is_control))
                .then(|| username.to_owned());
        }
        if keep_bake
            && (name.starts_with("MIOS_PORTS_")
                || name.starts_with("MIOS_PORT_")
                || name.starts_with("MIOS_NETWORK_"))
        {
            return None;
        }
        if let Some(k) = name
            .strip_prefix("MIOS_PORTS_")
            .or_else(|| name.strip_prefix("MIOS_PORT_"))
        {
            let key = k.to_ascii_lowercase();
            let port = ports?.get(&key)?.as_integer()?;
            let pinned = ports
                .and_then(|p| p.get("categories"))
                .and_then(toml::Value::as_table)
                .is_some_and(|categories| {
                    categories.values().any(|category| {
                        category
                            .get("pinned")
                            .and_then(toml::Value::as_table)
                            .is_some_and(|pins| pins.contains_key(&key))
                    })
                });
            return Some((port + if pinned { 0 } else { offset }).to_string());
        }
        let k = name.strip_prefix("MIOS_NETWORK_")?.to_ascii_lowercase();
        match ssot.get("network")?.get(k)? {
            toml::Value::String(s) => Some(s.clone()),
            toml::Value::Integer(i) => Some(i.to_string()),
            _ => None,
        }
    };
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let Some(len) = rest[start..].find('}') else {
            break;
        };
        let placeholder = &rest[start..start + len + 1];
        // `$${...}` is systemd's escaped dollar: a literal, never a placeholder.
        if rest[..start].ends_with('$') {
            out.push_str(&rest[..start + len + 1]);
            rest = &rest[start + len + 1..];
            continue;
        }
        let inner = &placeholder[2..placeholder.len() - 1];
        let (name, has_default) = match inner.split_once(":-") {
            Some((n, _)) => (n, true),
            None => (inner, false),
        };
        out.push_str(&rest[..start]);
        let bakeable = has_default || !exec;
        let resolved = if bakeable {
            lookup(name).or_else(|| ssot_reference(ssot, name, exports))
        } else {
            None
        };
        match resolved {
            Some(v) => out.push_str(&v),
            None => out.push_str(placeholder),
        }
        rest = &rest[start + len + 1..];
    }
    out.push_str(rest);
    out
}

/// Any other `${MIOS_*}` a directive systemd cannot expand names: the value the resolver emits
/// for it (install.env's rendering). A unit's `ConditionPathExists` or `Documentation` that is the
/// same fact as another key -- its own `ExecStart`, a sibling unit's `Documentation` -- names that
/// key instead of restating its value. Only reached for a placeholder the generator must bake (not
/// a bare Exec*= runtime reference), and never for a name the specific lookup owns. None when the
/// name is unknown or still unresolved: the UNEXPANDABLE gate then reports the placeholder.
/// `exports` is the resolver's map for `ssot`, built on the first reference of a render and
/// shared by every directive after it.
fn ssot_reference(ssot: &toml::Value, name: &str, exports: &Exports) -> Option<String> {
    // The names `resolve_port_placeholders` validates itself (a uid that must be a real
    // operator, a positive budget, an account name, a port with its stack offset) never
    // fall through to the plain export: an invalid value there must stay unresolved.
    if name == "MIOS_REMOTE_RDP_OPERATOR_UID"
        || name == "MIOS_IDENTITY_USERNAME"
        || [
            "MIOS_PORTS_",
            "MIOS_PORT_",
            "MIOS_NETWORK_",
            "MIOS_AI_ENGINE_POLICY_",
            "MIOS_LLAMACPP_DISTRIBUTED_",
            "MIOS_LLAMACPP_SHARING_",
        ]
        .iter()
        .any(|p| name.starts_with(p))
    {
        return None;
    }
    exports
        .get_or_init(|| {
            let mut map =
                mios_resolver::emit::build_exports_map(ssot, mios_resolver::stack_offset_of(ssot));
            mios_resolver::emit::resolve_cross_references(&mut map);
            map
        })
        .get(name)
        .filter(|v| !v.is_empty() && !v.contains("${"))
        .cloned()
}

/// The resolver's export map for one SSOT document, built at most once per render.
type Exports = std::cell::OnceCell<BTreeMap<String, String>>;

/// What systemd would leave unexpanded in a rendered unit: any `${...:-...}`
/// (shell syntax, on every line) and any `${...}` outside an Exec*= command
/// line. Comments are documentation and are skipped; an Exec*= continuation
/// keeps its Exec-ness. Returns (line number, offending line).
pub fn unexpandable_placeholders(body: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    let mut in_exec = false;
    let mut continued = false;
    for (i, line) in body.lines().enumerate() {
        let t = line.trim_start();
        if !continued {
            if t.starts_with('#') || t.starts_with(';') {
                continue;
            }
            in_exec = t.starts_with("Exec");
        }
        continued = line.trim_end().ends_with('\\');
        let mut rest = line;
        while let Some(start) = rest.find("${") {
            let tail = &rest[start + 2..];
            let end = tail.find('}').unwrap_or(tail.len());
            let inner = &tail[..end];
            let escaped = rest[..start].ends_with('$');
            if !escaped && (inner.contains(":-") || !in_exec) {
                found.push((i + 1, line.to_owned()));
                break;
            }
            rest = &tail[end..];
        }
    }
    found
}

/// `comment_<anything>` inside a section table: an interior comment block.
/// The bare `comment` key is the block ABOVE the section header.
fn is_inline_comment(key: &str) -> bool {
    key != "comment" && key.starts_with("comment")
}

/// `Environment#2` -> `Environment`. Only a purely numeric suffix is stripped:
/// `#` is not legal in a systemd directive name, so nothing real is shadowed.
fn directive_name(key: &str) -> &str {
    match key.rsplit_once('#') {
        Some((name, n))
            if !name.is_empty() && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) =>
        {
            name
        }
        _ => key,
    }
}

/// Render units from SSOT TOML string. Returns map of relative path -> rendered content.
/// Render unprivileged session units through the same canonical systemd renderer.
pub fn render_user_units(ssot_toml: &str) -> Result<BTreeMap<String, String>, UnitGenError> {
    render_user_units_mode(ssot_toml, false)
}

/// The tracked projection of `[user_units.*]`: bake-time placeholders kept.
pub fn project_user_units(ssot_toml: &str) -> Result<BTreeMap<String, String>, UnitGenError> {
    render_user_units_mode(ssot_toml, true)
}

fn render_user_units_mode(
    ssot_toml: &str,
    keep_bake: bool,
) -> Result<BTreeMap<String, String>, UnitGenError> {
    let mut doc: toml::Value = toml::from_str(ssot_toml)?;
    let users = doc
        .get("user_units")
        .cloned()
        .unwrap_or(toml::Value::Table(Default::default()));
    doc.as_table_mut()
        .ok_or_else(|| UnitGenError::GoldenMaster("SSOT must be a table".into()))?
        .insert("units".into(), users);
    // A user manager's unit runs as that user, so a missing `User=` is not root:
    // the root roster (`privilege.rs`) covers system units only.
    if let Some(roster) = doc
        .get_mut("security")
        .and_then(|s| s.get_mut("privileged_units"))
        .and_then(toml::Value::as_table_mut)
    {
        roster.remove("root");
    }
    render_units_mode(
        &toml::to_string(&doc).map_err(|e| UnitGenError::GoldenMaster(e.to_string()))?,
        keep_bake,
    )
}

/// Every placeholder systemd cannot expand resolved from the SSOT: what a unit
/// is once installed (`--render`, the bake, and the UNEXPANDABLE gate).
pub fn render_units(ssot_toml: &str) -> Result<BTreeMap<String, String>, UnitGenError> {
    render_units_mode(ssot_toml, false)
}

/// What the tree tracks (`--write`, `--check`): port and network placeholders
/// stay for the bake renderer, as on main; see `resolve_port_placeholders`.
pub fn project_units(ssot_toml: &str) -> Result<BTreeMap<String, String>, UnitGenError> {
    render_units_mode(ssot_toml, true)
}

fn render_units_mode(
    ssot_toml: &str,
    keep_bake: bool,
) -> Result<BTreeMap<String, String>, UnitGenError> {
    validate_units_schema(ssot_toml)?;
    // `base = "<name>"` (task 1979) expands first so the derivations and the
    // ordering check see every directive; `extends` (task 1973) resolves below.
    let expanded = unit_bases::expand(ssot_toml)?;
    let ssot_toml = &role_units::with_derived_wants(expanded.as_str())?;
    let bound = service_account::bind(ssot_toml)?;
    let ssot_toml = bound.as_str();
    let order = ordering::check_ordering(ssot_toml, None)?;
    if order.failed() {
        return Err(UnitGenError::Ordering(order.errors().join("; ")));
    }
    let root: SsotRoot = toml::from_str(ssot_toml)?;
    let doc: toml::Value = toml::from_str(ssot_toml)?;
    let ports = Some(&doc);
    let exports = Exports::new();
    let mut rendered = BTreeMap::new();

    let roster = root
        .security
        .as_ref()
        .and_then(|s| s.privileged_units.as_ref());
    let unconfined_units: Vec<String> = root
        .security
        .as_ref()
        .and_then(|s| s.privileged_units.as_ref())
        .and_then(|p| p.unconfined.clone())
        .unwrap_or_default();

    let privilege_roster = privilege::PrivilegeRoster {
        root: roster.and_then(|p| p.root.clone()),
        unconfined: None,
        legacy_root: roster.and_then(|p| p.legacy_root.clone()),
    };
    let privilege_roster = privilege::PrivilegeRoster {
        unconfined: Some(unconfined_units.clone()),
        ..privilege_roster
    };
    let baseline: Option<SandboxBaseline> = root
        .security
        .as_ref()
        .and_then(|s| s.sandbox_baseline.clone())
        .filter(|b| b.enabled.unwrap_or(false));

    if let Some(mut units) = root.units {
        unit_base::apply(&mut units, doc.get("unit_bases")).map_err(UnitGenError::GoldenMaster)?;
        for (filename, val) in units {
            if let Some(sections) = val.as_table() {
                // Roster-only tables (external=true, preset keys) author no unit body.
                if !sections.values().any(toml::Value::is_table) {
                    continue;
                }
                privilege::check_root_service(&filename, sections, &privilege_roster)?;
                let mut out = String::new();
                if let Some(comment_val) = sections.get("comment").and_then(|v| v.as_str()) {
                    out.push_str(comment_val);
                    if !comment_val.ends_with('\n') {
                        out.push('\n');
                    }
                }
                fn section_rank(sec: &str) -> (usize, &str) {
                    match sec.to_lowercase().as_str() {
                        "unit" => (0, sec),
                        "service" | "path" | "timer" | "socket" | "mount" | "automount"
                        | "swap" | "slice" | "scope" => (1, sec),
                        "install" => (2, sec),
                        _ => (3, sec),
                    }
                }
                let mut sec_keys: Vec<&String> = sections.keys().collect();
                sec_keys.sort_by_key(|k| section_rank(k));
                for sec_name in sec_keys {
                    if sec_name == "comment" {
                        continue;
                    }
                    let sec_kv = &sections[sec_name];
                    if let Some(table) = sec_kv.as_table() {
                        // Blank line before each header, above the comment
                        // block: the tree separates sections 208:16 and glues
                        // comment-to-header 94:23.
                        if !out.is_empty() && !out.ends_with("\n\n") {
                            out.push('\n');
                        }
                        // A section's `comment` is the block ABOVE its header;
                        // the SSOT nests it, so a top-level-only hoist emitted a
                        // bogus `comment=` key.
                        if let Some(c) = table.get("comment").and_then(|v| v.as_str()) {
                            out.push_str(c);
                            if !c.ends_with('\n') {
                                out.push('\n');
                            }
                        }
                        out.push_str(&format!("[{}]\n", sec_name));
                        let is_service = sec_name == "Service";
                        let is_unconfined = unconfined_units.contains(&filename);

                        let mut existing_keys = BTreeMap::new();
                        for (k, v) in table {
                            if k == "comment" {
                                continue;
                            }
                            // `comment_<n>` is a comment block INSIDE the
                            // section, emitted where the table places it, so
                            // a directive keeps the prose that explains it.
                            if let (true, Some(c)) = (is_inline_comment(k), v.as_str()) {
                                out.push_str(c);
                                if !c.ends_with('\n') {
                                    out.push('\n');
                                }
                                continue;
                            }
                            // `Key#<n>`: the n-th run of a directive the unit
                            // repeats after something else (another key or a
                            // comment). TOML forbids a duplicate key; systemd
                            // keeps the order, so the run is its own entry.
                            let k = directive_name(k);
                            existing_keys.insert(k, v);
                            match v {
                                toml::Value::String(s) => {
                                    let s =
                                        resolve_port_placeholders(k, s, ports, keep_bake, &exports);
                                    out.push_str(&format!("{}={}\n", k, s));
                                }
                                toml::Value::Array(arr) => {
                                    for item in arr {
                                        if let Some(s) = item.as_str() {
                                            let s = resolve_port_placeholders(
                                                k, s, ports, keep_bake, &exports,
                                            );
                                            out.push_str(&format!("{}={}\n", k, s));
                                        }
                                    }
                                }
                                toml::Value::Boolean(b) => {
                                    // systemd's own spelling; `true`/`false`
                                    // parse but are not what the tree ships.
                                    out.push_str(&format!(
                                        "{}={}\n",
                                        k,
                                        if *b { "yes" } else { "no" }
                                    ));
                                }
                                toml::Value::Integer(i) => {
                                    out.push_str(&format!("{}={}\n", k, i));
                                }
                                _ => {}
                            }
                        }

                        // Baseline only when [security.sandbox_baseline] is
                        // enabled (task_267: off = pure projection; task 1965).
                        if let (true, false, true, Some(b)) = (
                            is_service,
                            is_unconfined,
                            filename.ends_with(".service")
                                && existing_keys.get("Type").and_then(|v| v.as_str())
                                    != Some("oneshot"),
                            baseline.as_ref(),
                        ) {
                            push_sandbox_baseline(
                                &mut out,
                                b,
                                &existing_keys,
                                table.get("sandbox").and_then(|v| v.as_table()),
                            );
                        }
                    }
                }
                if !out.is_empty() {
                    rendered.insert(filename, out);
                }
            }
        }
    }

    Ok(rendered)
}

/// Compare unit bodies on content, not on byte-exactness: line endings differ
/// between a Windows checkout and the Linux build, and a trailing newline is
/// not drift. Anything else is.
pub fn normalize(s: &str) -> String {
    let mut out: Vec<&str> = s.lines().map(|l| l.trim_end()).collect();
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

/// What `[units.*]` projects onto `usr/lib/systemd/system`, in four buckets.
#[derive(Debug, Default, Clone)]
pub struct Projection {
    /// Declared in `[units.*]` and rendering byte-equal (after `normalize`).
    pub faithful: Vec<String>,
    /// Declared in `[units.*]` but rendering something else than the file.
    pub drifted: Vec<String>,
    /// Declared in `[units.*]` with no file on disk at all.
    pub missing: Vec<String>,
    /// Shipped units the SSOT does not describe -- outside the projection.
    pub undeclared: Vec<String>,
}

const UNIT_SUFFIXES: [&str; 7] = [
    ".service", ".target", ".timer", ".path", ".socket", ".mount", ".slice",
];

/// The shrink-only drift register: `[unit_projection].drift` in the SSOT.
///
/// It exists because `[units.*]` describes 68 of the tree's units and most of
/// those descriptions are stale. The register makes that debt COUNTED rather
/// than absent, so the projection can be gated today and drained unit by unit.
pub fn drift_register(ssot_toml: &str) -> Result<Vec<String>, UnitGenError> {
    let root: toml::Value = toml::from_str(ssot_toml)?;
    Ok(root
        .get("unit_projection")
        .and_then(|t| t.get("drift"))
        .and_then(|d| d.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default())
}

fn is_unit_name(name: &str) -> bool {
    UNIT_SUFFIXES.iter().any(|sfx| name.ends_with(sfx))
}

/// Top-level units plus their drop-ins (`<unit>.d/<name>.conf`): a drop-in
/// changes what boots exactly as much as the unit it extends, so leaving it out
/// of the inventory would let one be hand-authored outside the projection.
fn shipped_units(unit_dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(unit_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if path.is_file() {
                if is_unit_name(name) {
                    out.push(name.to_string());
                }
                continue;
            }
            let Some(unit) = name.strip_suffix(".d") else {
                continue;
            };
            if !path.is_dir() || !is_unit_name(unit) {
                continue;
            }
            if let Ok(dropins) = fs::read_dir(&path) {
                for d in dropins.flatten() {
                    let dp = d.path();
                    if let Some(conf) = dp.file_name().and_then(|n| n.to_str()) {
                        if dp.is_file() && conf.ends_with(".conf") {
                            out.push(format!("{name}/{conf}"));
                        }
                    }
                }
            }
        }
    }
    out.sort();
    out
}

/// A `[unit_projection]` ceiling (`max_drift`, `max_undeclared`, ...), when set.
pub fn projection_list(ssot_toml: &str, key: &str) -> Result<Vec<String>, UnitGenError> {
    let root: toml::Value = toml::from_str(ssot_toml)?;
    Ok(root
        .get("unit_projection")
        .and_then(|t| t.get(key))
        .and_then(toml::Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default())
}

/// Directives that let a `ProtectSystem=strict` unit write anything at all.
const WRITE_GRANTS: [&str; 6] = [
    "ReadWritePaths",
    "StateDirectory",
    "RuntimeDirectory",
    "CacheDirectory",
    "LogsDirectory",
    "ConfigurationDirectory",
];

/// 6S2G69Q2: units whose rendering sets `ProtectSystem=strict` (the whole file
/// system read-only) and grants no writable path. Each is either genuinely
/// read-only or a "Read-only file system" failure waiting for its first write,
/// so `[unit_projection].strict_no_write` must list exactly these -- a new one
/// fails the gate until its grant is declared or it is listed deliberately.
pub fn strict_without_write_grant(rendered: &BTreeMap<String, String>) -> Vec<String> {
    // A unit and its drop-ins are one effective unit: a drop-in may set the
    // strictness or grant the path.
    let mut effective: BTreeMap<&str, String> = BTreeMap::new();
    for (name, body) in rendered {
        let base = name.split_once(".d/").map_or(name.as_str(), |(u, _)| u);
        let e = effective.entry(base).or_default();
        e.push_str(body);
        e.push('\n');
    }
    effective
        .into_iter()
        .filter(|(_, body)| {
            let kv: Vec<(&str, &str)> = body
                .lines()
                .filter_map(|l| l.split_once('='))
                .map(|(k, v)| (k.trim(), v.trim()))
                .collect();
            // The last ProtectSystem= wins, as in systemd.
            kv.iter()
                .rev()
                .find(|(k, _)| *k == "ProtectSystem")
                .is_some_and(|(_, v)| *v == "strict")
                && !kv
                    .iter()
                    .any(|(k, v)| WRITE_GRANTS.contains(k) && !v.is_empty())
        })
        .map(|(n, _)| n.to_owned())
        .collect()
}

pub fn projection_ceiling(ssot_toml: &str, key: &str) -> Result<Option<usize>, UnitGenError> {
    let root: toml::Value = toml::from_str(ssot_toml)?;
    Ok(root
        .get("unit_projection")
        .and_then(|t| t.get(key))
        .and_then(toml::Value::as_integer)
        .and_then(|n| usize::try_from(n).ok()))
}

/// Write every declared unit the drift register does not exempt, so the tree
/// IS the projection rather than a copy someone keeps in step by hand. Returns
/// the paths whose content changed. A registered (drifting) unit is left alone:
/// its declaration is the stale side, and the file on disk is what boots.
pub fn write_projection(root: &Path, user: bool) -> Result<Vec<String>, UnitGenError> {
    let ssot = fs::read_to_string(root.join("usr/share/mios/mios.toml"))?;
    let rendered = if user {
        project_user_units(&ssot)?
    } else {
        project_units(&ssot)?
    };
    let register = if user {
        Vec::new()
    } else {
        drift_register(&ssot)?
    };
    let unit_dir = root.join(if user {
        "usr/lib/systemd/user"
    } else {
        "usr/lib/systemd/system"
    });
    let mut changed = Vec::new();
    for (name, body) in &rendered {
        if register.contains(name) || name.contains("..") || name.starts_with('/') {
            continue;
        }
        let path = unit_dir.join(name);
        let mut body = body.clone();
        if !body.ends_with('\n') {
            body.push('\n');
        }
        if fs::read_to_string(&path).is_ok_and(|cur| cur == body) {
            continue;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("mios-unit-gen.tmp");
        fs::write(&tmp, &body)?;
        fs::rename(&tmp, &path)?;
        changed.push(name.clone());
    }
    Ok(changed)
}

/// A TOML key: bare when it may be, quoted otherwise (`"Environment#2"`).
fn toml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        key.to_owned()
    } else {
        format!("\"{}\"", key.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// A TOML string: a literal string when the value allows one (no quote, no
/// control character), so an ExecStart reads as written; else a basic string.
fn toml_string(value: &str) -> String {
    if !value.contains('\'') && !value.chars().any(char::is_control) {
        return format!("'{value}'");
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[derive(Default)]
struct ImportSection {
    name: String,
    /// The block above the header (the renderer's section `comment`).
    above: Vec<String>,
    /// (toml key, values, is_comment) in file order.
    entries: Vec<(String, Vec<String>, bool)>,
}

/// The inverse of `render_units` for ONE shipped unit or drop-in: the
/// `[<table>."<name>".<Section>]` declaration that renders `body` again.
/// Comment blocks become `comment` (above a header) and `comment_<n>` (inside a
/// section); a directive repeated after something else becomes `Key#<n>`. The
/// result is proven, not assumed: rendered on its own it must give back `body`
/// (the bool is true when the SSOT's `[ports]`/`[network]` then resolve a
/// placeholder, i.e. the projection rewrites the file), and a unit the renderer
/// cannot reproduce (a header
/// with no blank line above it, `Key = value` spacing, a duplicated section,
/// an unresolved port placeholder) is an error naming the first difference.
pub fn import_unit(
    ssot: &toml::Value,
    table: &str,
    name: &str,
    body: &str,
) -> Result<(String, bool), UnitGenError> {
    let fail = |why: String| UnitGenError::GoldenMaster(format!("{name}: {why}"));
    let text = body.replace("\r\n", "\n");
    let mut lines: Vec<&str> = text.split('\n').collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    let mut sections: Vec<ImportSection> = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        i += 1;
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            pending.push(if trimmed.is_empty() {
                String::new()
            } else {
                line.to_owned()
            });
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let sec_name = trimmed[1..trimmed.len() - 1].to_owned();
            if sections.iter().any(|s| s.name == sec_name) {
                return Err(fail(format!("[{sec_name}] appears twice")));
            }
            let mut above = std::mem::take(&mut pending);
            if let Some(prev) = sections.last_mut() {
                // The renderer puts exactly one blank line before a header.
                // Lines before the first blank belong to the previous section.
                match above.iter().position(String::is_empty) {
                    Some(blank) => {
                        let tail: Vec<String> = above.drain(..blank).collect();
                        if !tail.is_empty() {
                            prev.entries.push((String::new(), tail, true));
                        }
                        above.remove(0);
                    }
                    None => {
                        return Err(fail(format!(
                        "[{sec_name}] has no blank line above it (the projection always emits one)"
                    )))
                    }
                }
            }
            sections.push(ImportSection {
                name: sec_name,
                above,
                entries: Vec::new(),
            });
            continue;
        }
        let Some(sec) = sections.last_mut() else {
            return Err(fail(format!("directive before any section: {line:?}")));
        };
        let Some((key, first)) = line.split_once('=') else {
            return Err(fail(format!("not a directive: {line:?}")));
        };
        if key.is_empty() || key != key.trim() {
            return Err(fail(format!(
                "directive key {key:?} is not written as Key="
            )));
        }
        let mut value = first.to_owned();
        while value.ends_with('\\') && i < lines.len() {
            value.push('\n');
            value.push_str(lines[i]);
            i += 1;
        }
        if !pending.is_empty() {
            sec.entries
                .push((String::new(), std::mem::take(&mut pending), true));
        }
        match sec.entries.last_mut() {
            Some((k, vals, false)) if directive_name(k) == key => vals.push(value),
            _ => {
                let used = sec
                    .entries
                    .iter()
                    .filter(|(k, _, c)| !c && directive_name(k) == key)
                    .count();
                let k = if used == 0 {
                    key.to_owned()
                } else {
                    format!("{key}#{}", used + 1)
                };
                sec.entries.push((k, vec![value], false));
            }
        }
    }
    if !pending.is_empty() {
        match sections.last_mut() {
            Some(sec) => sec.entries.push((String::new(), pending, true)),
            None => return Err(fail("no section at all".into())),
        }
    }

    let mut out = String::new();
    for sec in &sections {
        out.push_str(&format!(
            "[{table}.{}.{}]\n",
            toml_key(name),
            toml_key(&sec.name)
        ));
        if !sec.above.is_empty() {
            out.push_str(&format!(
                "comment = {}\n",
                toml_string(&comment_block(&sec.above))
            ));
        }
        let mut n = 0;
        for (key, vals, is_comment) in &sec.entries {
            if *is_comment {
                n += 1;
                out.push_str(&format!(
                    "comment_{n} = {}\n",
                    toml_string(&comment_block(vals))
                ));
            } else if vals.len() == 1 {
                out.push_str(&format!("{} = {}\n", toml_key(key), toml_string(&vals[0])));
            } else {
                let items: Vec<String> = vals.iter().map(|v| toml_string(v)).collect();
                out.push_str(&format!("{} = [{}]\n", toml_key(key), items.join(", ")));
            }
        }
        out.push('\n');
    }

    // Prove it. Rendered WITHOUT the SSOT's tables the declaration must give
    // back the file exactly (structure, comments, order); rendered WITH them
    // it may differ only where a placeholder resolves -- the projection then
    // owns that difference, and `--write` puts the resolved unit on disk.
    let mut doc: toml::Value = toml::from_str(&out)
        .map_err(|e| fail(format!("generated declaration does not parse: {e}")))?;
    let tbl = doc
        .as_table_mut()
        .ok_or_else(|| fail("declaration is not a table".into()))?;
    if table != "units" {
        let v = tbl
            .remove(table)
            .unwrap_or(toml::Value::Table(Default::default()));
        tbl.insert("units".into(), v);
    }
    let identity = render_units(&toml::to_string(&doc).map_err(|e| fail(e.to_string()))?)?;
    let got = identity.get(name).map(String::as_str).unwrap_or("");
    let (want, have) = (normalize(&text), normalize(got));
    if want != have {
        let line = want
            .lines()
            .zip(have.lines())
            .position(|(a, b)| a != b)
            .unwrap_or_else(|| want.lines().count().min(have.lines().count()));
        return Err(fail(format!(
            "declaration does not render the file (first difference at line {}: file {:?}, rendered {:?})",
            line + 1,
            want.lines().nth(line).unwrap_or(""),
            have.lines().nth(line).unwrap_or("")
        )));
    }
    let tbl = doc.as_table_mut().expect("checked above");
    // Whatever the tracked projection resolves (the account names); port and
    // network placeholders stay for the bake renderer, so they are no rewrite.
    for t in ["ports", "network", "identity", "remote"] {
        if let Some(v) = ssot.get(t) {
            tbl.insert(t.into(), v.clone());
        }
    }
    let resolved = project_units(&toml::to_string(&doc).map_err(|e| fail(e.to_string()))?)?;
    let changes = resolved.get(name).is_none_or(|r| normalize(r) != want);
    Ok((out, changes))
}

/// A comment block as the renderer re-emits it: it appends a newline only when
/// the value lacks one, so a block ending in a blank line keeps every newline
/// and one ending in text drops its last (the renderer's) newline.
fn comment_block(lines: &[String]) -> String {
    let mut s: String = lines.iter().map(|l| format!("{l}\n")).collect();
    if lines.last().is_some_and(|l| !l.is_empty()) {
        s.pop();
    }
    s
}

/// Render `[units.*]` from the SSOT at `root` and compare it to the shipped tree.
pub fn project(root: &Path) -> Result<Projection, UnitGenError> {
    project_scope(root, false)
}
pub fn project_user(root: &Path) -> Result<Projection, UnitGenError> {
    project_scope(root, true)
}
fn project_scope(root: &Path, user: bool) -> Result<Projection, UnitGenError> {
    let ssot = fs::read_to_string(root.join("usr/share/mios/mios.toml"))?;
    let rendered = if user {
        project_user_units(&ssot)?
    } else {
        project_units(&ssot)?
    };
    let unit_dir = root.join(if user {
        "usr/lib/systemd/user"
    } else {
        "usr/lib/systemd/system"
    });

    let mut p = Projection::default();
    for (filename, body) in &rendered {
        match fs::read_to_string(unit_dir.join(filename)) {
            Err(_) => p.missing.push(filename.clone()),
            Ok(actual) => {
                if normalize(&actual) == normalize(body) {
                    p.faithful.push(filename.clone());
                } else {
                    p.drifted.push(filename.clone());
                }
            }
        }
    }
    let doc: toml::Value = toml::from_str(&ssot)?;
    for name in shipped_units(&unit_dir) {
        if !rendered.contains_key(&name) && !is_blade_fanout(root, &doc, user, &name) {
            p.undeclared.push(name);
        }
    }
    Ok(p)
}

/// A drop-in the bake itself fans out (automation/48-mios-dropin-fanout.sh), so `[blade.requires]` is its
/// declaration: the SSOT asks for that capability on that service, the file sits in the service's own scope
/// (`[quadlets.scope].user`), and it is the capability's template byte for byte. Anything else stays undeclared.
fn is_blade_fanout(root: &Path, doc: &toml::Value, user: bool, name: &str) -> bool {
    let Some((unit, capability)) = name
        .strip_suffix(".conf")
        .and_then(|n| n.split_once(".d/50-blade-"))
    else {
        return false;
    };
    let names = [unit, unit.strip_suffix(".service").unwrap_or(unit)];
    let in_list = |v: Option<&toml::Value>, wanted: &str| match v {
        Some(toml::Value::String(s)) => s.trim() == wanted,
        Some(toml::Value::Array(a)) => a
            .iter()
            .any(|x| x.as_str().is_some_and(|s| s.trim() == wanted)),
        _ => false,
    };
    let requires = doc.get("blade").and_then(|b| b.get("requires"));
    let Some(service) = names
        .iter()
        .find(|n| in_list(requires.and_then(|r| r.get(**n)), capability))
    else {
        return false;
    };
    let user_scope = doc
        .get("quadlets")
        .and_then(|q| q.get("scope"))
        .and_then(|s| s.get("user"));
    if in_list(user_scope, service) != user {
        return false;
    }
    let scope = if user { "user" } else { "system" };
    let shipped = fs::read(root.join("usr/lib/systemd").join(scope).join(name));
    let template = fs::read(root.join(DROPINS).join(format!("blade-{capability}.conf")));
    matches!((shipped, template), (Ok(a), Ok(b)) if a == b)
}

#[cfg(test)]
mod blade_fanout_tests {
    use super::*;

    const SSOT: &str = "[blade.requires]\nmios-ide = \"service-plane\"\nmios-sys = [\"service-plane\"]\n[quadlets.scope]\nuser = [\"mios-ide\"]\n";

    fn tree(tag: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("mios-fanout-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (path, body) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        root
    }

    #[test]
    fn only_the_declared_fan_out_of_a_template_counts_as_declared() {
        const USER: &str = "usr/lib/systemd/user";
        let template = (
            "usr/share/mios/dropins/blade-service-plane.conf",
            "[Unit]\n",
        );
        let ide = "mios-ide.service.d/50-blade-service-plane.conf";
        let undeclared = |tag: &str, scope_user: bool, path: String, body: &str| {
            let root = tree(
                tag,
                &[("usr/share/mios/mios.toml", SSOT), template, (&path, body)],
            );
            let found = project_scope(&root, scope_user).unwrap().undeclared;
            fs::remove_dir_all(&root).unwrap();
            found
        };
        assert!(undeclared("ok", true, format!("{USER}/{ide}"), "[Unit]\n").is_empty());
        let system = "mios-sys.service.d/50-blade-service-plane.conf";
        let path = format!("usr/lib/systemd/system/{system}");
        assert!(undeclared("sys", false, path, "[Unit]\n").is_empty());
        // Negative controls: edited, wrong scope, not required, and an ordinary undeclared unit.
        assert_eq!(
            undeclared("edit", true, format!("{USER}/{ide}"), "[Unit]\nX=1\n"),
            [ide]
        );
        assert_eq!(
            undeclared("scope", true, format!("{USER}/{system}"), "[Unit]\n"),
            [system]
        );
        let other = "mios-other.service.d/50-blade-service-plane.conf";
        assert_eq!(
            undeclared("req", true, format!("{USER}/{other}"), "[Unit]\n"),
            [other]
        );
        assert_eq!(
            undeclared("unit", true, format!("{USER}/x.service"), "[Unit]\n"),
            ["x.service"]
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn workspace_shortcuts_follow_ssot() {
        let ssot = include_str!("../../../../usr/share/mios/mios.toml");
        let path = "usr/share/mios/extensions/mios-workspace/package.json";
        let edited = ssot.replacen("ctrl+alt+h", "ctrl+alt+f8", 1);
        assert!(super::render_keybindings(&edited).unwrap()[path].contains("ctrl+alt+f8"));
        let duplicate = ssot.replacen("ctrl+alt+h", "ctrl+alt+t", 1);
        assert!(super::render_keybindings(&duplicate).is_err());
    }

    #[test]
    fn mobile_keybindings_project_all_surfaces() {
        let ssot = include_str!("../../../../usr/share/mios/mios.toml");
        let profiles = super::render_keybindings(ssot).unwrap();
        assert_eq!(profiles.len(), 12);
        assert!(
            profiles["usr/share/mios/tmux/mios-keys.tmux.conf"].contains(" Tab send-keys BTab\n")
        );
        assert!(profiles["usr/share/mios/hyprland/mios-keys.conf"]
            .contains("bind = CTRL ALT SHIFT, a, exec,"));
        let editor: serde_json::Value =
            serde_json::from_str(&profiles["usr/share/mios/keybindings/vscode-keybindings.json"])
                .unwrap();
        // One editor row per SSOT action, plus the global workspace keys.
        let doc: toml::Value = toml::from_str(ssot).unwrap();
        let actions = doc["keybindings"]["actions"].as_array().unwrap().len();
        let workspace = doc["keybindings"]["vscode_workspace"].as_array().unwrap();
        assert!(actions > 0);
        let direct = doc["keybindings"]["vscode_direct_commands"]
            .as_array()
            .unwrap()
            .len();
        let rows = editor.as_array().unwrap();
        assert_eq!(rows.len(), workspace.len() + actions * 3 + direct);
        for (row, binding) in rows.iter().zip(workspace) {
            assert_eq!(row["command"], binding["command"].as_str().unwrap());
            assert_eq!(row["key"], binding["key"].as_str().unwrap().to_lowercase());
            assert!(row.get("when").is_none());
        }
        assert_eq!(
            rows.iter()
                .filter(|row| row["when"] == "!terminalFocus")
                .count(),
            actions
        );
        for key in [
            "ctrl+alt+t",
            "ctrl+alt+a",
            "ctrl+alt+g",
            "ctrl+alt+m",
            "ctrl+alt+p",
            "ctrl+alt+o",
            "ctrl+alt+shift+t",
        ] {
            assert!(rows.iter().any(|row| row["key"] == key), "{key}");
        }
        let fallback = rows
            .iter()
            .position(|row| row["key"] == "ctrl+alt+t" && row["when"] == "!mios.workspaceReady")
            .unwrap();
        let global = rows
            .iter()
            .position(|row| row["key"] == "ctrl+alt+t" && row.get("when").is_none())
            .unwrap();
        assert!(
            global < fallback,
            "the not-ready fallback must follow the global workspace key"
        );
        let settings: serde_json::Value =
            serde_json::from_str(&profiles["usr/share/mios/keybindings/vscode-settings.json"])
                .unwrap();
        assert!(settings["terminal.integrated.commandsToSkipShell"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row == "mios.terminal"));
        assert!(settings["terminal.integrated.commandsToSkipShell"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row == "runCommands"));
        let duplicate = ssot.replacen(
            "{ key = \"p\", command = \"workbench.action.showCommands\" }",
            "{ key = \"a\", command = \"workbench.action.showCommands\" }",
            1,
        );
        assert!(super::render_keybindings(&duplicate).is_err());
    }

    #[test]
    fn mobile_keybindings_mouse_menu_respects_application_tracking() {
        let ssot = include_str!("../../../../usr/share/mios/mios.toml");
        let profiles = super::render_keybindings(ssot).unwrap();
        let tmux = &profiles["usr/share/mios/tmux/mios-keys.tmux.conf"];
        // Right-click passes through when the application tracks the mouse (stock tmux 3.7c rule; copy and
        // view mode keep the menu) and otherwise opens the generated pane menu alias.
        assert!(tmux
            .contains("MouseDown3Pane select-pane -t = \\; if-shell -F '#{||:#{mouse_any_flag},"));
        assert!(tmux.contains("'send-keys -M' \"if-shell -F '#{e|<:#{client_height},"));
        assert!(tmux.contains("mios-menu-pane=display-menu"));
        let root = tmux
            .lines()
            .find(|line| line.contains("mios-menu-root=display-menu"))
            .unwrap();
        assert!(root.contains("#[align=centre]#{?#{e|>=:#{client_width},60}"));
        assert!(
            root.contains("#{l:MiOS}}"),
            "narrow clients retain the original title"
        );
        // The master toggle must disable menu interception as well as mouse capture.
        let mut doc: toml::Value = toml::from_str(ssot).unwrap();
        doc["keybindings"]["mouse"] = toml::Value::Boolean(false);
        let disabled = super::render_keybindings(&toml::to_string(&doc).unwrap()).unwrap();
        let disabled_tmux = &disabled["usr/share/mios/tmux/mios-keys.tmux.conf"];
        assert!(!disabled_tmux.contains("set -g mouse on"));
        assert!(!disabled_tmux.contains("-T root MouseDown3Pane select-pane"));
        assert!(!disabled_tmux.contains("-T root MouseUp3Pane select-pane"));
        assert!(!disabled_tmux.contains("-T root MouseDown3Status \"if-shell"));
    }

    fn tmux_conf(doc: &toml::Value) -> Result<String, String> {
        super::render_keybindings(&toml::to_string(doc).unwrap())
            .map(|p| p["usr/share/mios/tmux/mios-keys.tmux.conf"].clone())
            .map_err(|e| e.to_string())
    }

    /// U1 C-18: mouse_terms gives the Linux VT the tmux mouse feature; without it (or with mouse off) nothing changes.
    #[test]
    fn mouse_terms_add_the_mouse_terminal_feature() {
        let doc: toml::Value =
            toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        assert!(tmux_conf(&doc)
            .unwrap()
            .contains("set -s terminal-features[130] 'linux:mouse'\n"));
        let mut none = doc.clone();
        none["keybindings"]["tmux"]
            .as_table_mut()
            .unwrap()
            .remove("mouse_terms");
        assert!(!tmux_conf(&none).unwrap().contains(":mouse'"));
        let mut off = doc.clone();
        off["keybindings"]["mouse"] = toml::Value::Boolean(false);
        let off_conf = tmux_conf(&off).unwrap();
        assert!(
            !off_conf.contains(":mouse'"),
            "the mouse master toggle wins"
        );
        assert!(
            off_conf.contains("set -su terminal-features[130]\n"),
            "the owned slots are still cleared on reload"
        );
        let mut bad = doc.clone();
        bad["keybindings"]["tmux"]["mouse_terms"] =
            toml::Value::Array(vec![toml::Value::String("linux\" ; run-shell x".into())]);
        assert!(tmux_conf(&bad)
            .unwrap_err()
            .contains("invalid terminal pattern"));
        let mut overlap = doc.clone();
        overlap["keybindings"]["tmux"]["mouse_features_index"] = toml::Value::Integer(125);
        assert!(
            tmux_conf(&overlap)
                .unwrap_err()
                .contains("overlaps the extended-keys"),
            "never clobber the extkeys slots"
        );
    }

    #[test]
    fn mobile_keybindings_reject_duplicate() {
        let mut doc: toml::Value =
            toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        doc["keybindings"]["actions"][1]["key"] = toml::Value::String("t".into());
        let error = super::render_keybindings(&toml::to_string(&doc).unwrap())
            .unwrap_err()
            .to_string();
        assert!(error.contains("duplicate or non-mobile key: t"), "{error}");
    }

    #[test]
    fn mobile_keybindings_negative_projection_names_planted_file() {
        let root = tempfile::tempdir().unwrap();
        let ssot = root.path().join("usr/share/mios/mios.toml");
        std::fs::create_dir_all(ssot.parent().unwrap()).unwrap();
        std::fs::write(&ssot, include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        assert_eq!(
            super::project_deployment(root.path(), super::DeploymentKind::Keybindings, false, None)
                .unwrap(),
            12
        );
        super::project_deployment(root.path(), super::DeploymentKind::Keybindings, true, None)
            .unwrap();
        std::fs::write(
            root.path().join("usr/share/mios/tmux/mios-keys.tmux.conf"),
            "DEVLOOP-PLANTED-KEYBIND",
        )
        .unwrap();
        let error =
            super::project_deployment(root.path(), super::DeploymentKind::Keybindings, true, None)
                .unwrap_err()
                .to_string();
        assert!(
            error.contains("usr/share/mios/tmux/mios-keys.tmux.conf: drifted from SSOT"),
            "{error}"
        );
    }
    use super::*;

    /// The renderer is a PROJECTION: only what `[units.*]` declares comes
    /// out. It used to inject a hardening baseline. See tasks.jsonl task_267.
    #[test]
    fn test_render_invents_no_directives() {
        let toml_str = r#"
[units."sample.service".Service]
Type = "simple"
ExecStart = "/usr/bin/sample"
"#;
        let rendered = render_units(toml_str).unwrap();
        let sample = rendered.get("sample.service").unwrap();
        assert_eq!(
            sample,
            "[Service]\nType=simple\nExecStart=/usr/bin/sample\n"
        );
        for invented in [
            "NoNewPrivileges",
            "ProtectSystem",
            "ProtectHome",
            "PrivateTmp",
            "SystemCallFilter",
        ] {
            assert!(
                !sample.contains(invented),
                "renderer invented {invented}, which the SSOT never declared"
            );
        }
    }

    /// Being on the unconfined roster must not change the output either: with
    /// no injection there is nothing left for the roster to suppress.
    #[test]
    fn test_unconfined_roster_changes_nothing() {
        let body = r#"
[units."sample.service".Service]
Type = "simple"
ExecStart = "/usr/bin/sample"
"#;
        let with_roster =
            format!("[security.privileged_units]\nunconfined = [\"sample.service\"]\n{body}");
        assert_eq!(
            render_units(body).unwrap().get("sample.service"),
            render_units(&with_roster).unwrap().get("sample.service")
        );
    }

    /// A section's `comment` is the block ABOVE its header -- for the first
    /// section that is the file's AI-hint. Hoisting only a top-level `comment`
    /// emitted a literal `comment=` line, which is not a systemd key at all.
    #[test]
    fn test_section_comment_is_hoisted_above_the_header() {
        let toml_str = r##"
[units."sample.service".Unit]
comment = "# AI-hint: sample\n"
Description = "sample"

[units."sample.service".Service]
ExecStart = "/usr/bin/sample"
"##;
        let out = render_units(toml_str).unwrap();
        let sample = out.get("sample.service").unwrap();
        assert_eq!(
            sample,
            "# AI-hint: sample\n[Unit]\nDescription=sample\n\n[Service]\nExecStart=/usr/bin/sample\n"
        );
        assert!(
            !sample.contains("comment="),
            "comment leaked as a directive"
        );
    }

    /// systemd's own spelling. `true`/`false` parse, but they are not what the
    /// tree ships, so a bool rendered that way is drift on every boolean key.
    #[test]
    fn test_booleans_render_as_yes_no() {
        let toml_str = r#"
[units."sample.service".Service]
RemainAfterExit = true
PrivateTmp = false
"#;
        let out = render_units(toml_str).unwrap();
        assert_eq!(
            out.get("sample.service").unwrap(),
            "[Service]\nRemainAfterExit=yes\nPrivateTmp=no\n"
        );
    }

    /// systemd repeats a key rather than joining values, so an array is N lines.
    #[test]
    fn test_arrays_repeat_the_key() {
        let toml_str = r#"
[units."sample.service".Service]
ExecStartPre = ["/usr/bin/a", "/usr/bin/b"]
"#;
        let out = render_units(toml_str).unwrap();
        assert_eq!(
            out.get("sample.service").unwrap(),
            "[Service]\nExecStartPre=/usr/bin/a\nExecStartPre=/usr/bin/b\n"
        );
    }

    /// systemd leaves `${VAR}` unexpanded outside Exec*= lines, so those values
    /// must ship resolved; Exec lines keep the placeholder systemd expands, and
    /// a name [ports] does not declare is not invented.
    #[test]
    fn test_port_placeholders_resolve_only_where_systemd_cannot() {
        let toml_str = r#"
[ports]
stack_id = 1
node = 8650
[units."sample.socket".Socket]
ListenStream = "0.0.0.0:${MIOS_PORTS_NODE}"
[units."sample.service".Service]
ExecStart = "/usr/bin/x --port ${MIOS_PORTS_NODE}"
Environment = ["A=${MIOS_PORTS_NODE:-8650}/v1", "B=${MIOS_PORTS_ABSENT:-9}", "C=${MIOS_OTHER}"]
"#;
        let out = render_units(toml_str).unwrap();
        assert_eq!(
            out.get("sample.socket").unwrap(),
            "[Socket]\nListenStream=0.0.0.0:18650\n"
        );
        assert_eq!(
            out.get("sample.service").unwrap(),
            "[Service]\nExecStart=/usr/bin/x --port ${MIOS_PORTS_NODE}\n\
             Environment=A=18650/v1\nEnvironment=B=${MIOS_PORTS_ABSENT:-9}\nEnvironment=C=${MIOS_OTHER}\n"
        );
    }

    /// XW51B8MG: `${X:-d}` is shell syntax systemd never expands, Exec*= lines
    /// included, so the projection resolves it everywhere; `[network]` and the
    /// Law 9 singular `MIOS_PORT_` resolve too; `$${...}` stays a literal.
    #[test]
    fn test_default_forms_resolve_on_exec_lines_and_network_keys() {
        let toml_str = r#"
[ports]
stack_id = 0
agent_pipe = 8700
igpu = 11436
[network]
loopback = "127.0.0.1"
[units."s.socket".Socket]
ListenStream = "${MIOS_NETWORK_LOOPBACK:-127.0.0.1}:${MIOS_PORTS_AGENT_PIPE:-8700}"
[units."s.service".Service]
ExecStart = "/usr/bin/socat TCP:${MIOS_NETWORK_LOOPBACK:-x}:${MIOS_PORTS_AGENT_PIPE:-8700} ${MIOS_RUNTIME}"
Environment = ["H=${MIOS_PORT_IGPU:-11436}", "E=$${MIOS_PORTS_AGENT_PIPE}"]
"#;
        let out = render_units(toml_str).unwrap();
        assert_eq!(out["s.socket"], "[Socket]\nListenStream=127.0.0.1:8700\n");
        assert_eq!(
            out["s.service"],
            "[Service]\nExecStart=/usr/bin/socat TCP:127.0.0.1:8700 ${MIOS_RUNTIME}\n\
             Environment=H=11436\nEnvironment=E=$${MIOS_PORTS_AGENT_PIPE}\n"
        );
        for body in out.values() {
            assert!(unexpandable_placeholders(body).is_empty(), "{body}");
        }
    }

    /// The gate half: what systemd leaves unexpanded is named with its line;
    /// an Exec runtime reference, a comment and an escaped `$$` are not.
    #[test]
    fn test_unexpandable_placeholders_names_each_survivor() {
        let body = "# ${DOC:-ok}\n[Service]\nExecStart=/bin/x ${RUNTIME} \\\n  --p ${MIOS_PORTS_X:-1}\n\
                    Environment=A=${MIOS_ABSENT}\nEnvironment=B=$${LITERAL}\nExecStop=/bin/y ${Z}\n";
        let found: Vec<usize> = unexpandable_placeholders(body)
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert_eq!(found, vec![4, 5]);
    }

    /// 6S2G69Q2: strict with no grant is named; a grant in the unit or in its
    /// drop-in clears it; an empty ReadWritePaths= (a reset) grants nothing.
    #[test]
    fn test_strict_without_write_grant() {
        let r = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect::<BTreeMap<_, _>>()
        };
        let units = r(&[
            ("a.service", "[Service]\nProtectSystem=strict\n"),
            (
                "b.service",
                "[Service]\nProtectSystem=strict\nStateDirectory=b\n",
            ),
            ("c.service", "[Service]\nProtectSystem=strict\n"),
            (
                "c.service.d/10-rw.conf",
                "[Service]\nReadWritePaths=/var/lib/c\n",
            ),
            (
                "d.service",
                "[Service]\nProtectSystem=strict\nReadWritePaths=\n",
            ),
            ("e.service", "[Service]\nProtectSystem=full\n"),
        ]);
        assert_eq!(
            strict_without_write_grant(&units),
            vec!["a.service", "d.service"]
        );
    }

    /// The importer is the renderer's inverse: comments above and inside
    /// sections, repeated runs, continuations and blank-line gaps all survive.
    #[test]
    fn test_import_round_trips_layout() {
        let unit = "# AI-hint: x\n\n[Unit]\nDescription=x\nAfter=a.service\nAfter=b.service\n# why c\nAfter=c.service\n\n\n# above service\n[Service]\nExecStart=/bin/x \\\n  --flag 'q'\nEnvironment=\n# tail\n\n[Install]\nWantedBy=multi-user.target\n";
        let (decl, changes) = import_unit(
            &toml::Value::Table(toml::Table::new()),
            "units",
            "x.service",
            unit,
        )
        .unwrap();
        assert!(!changes);
        assert!(
            decl.contains("After = ['a.service', 'b.service']"),
            "{decl}"
        );
        assert!(decl.contains("\"After#2\" = 'c.service'"), "{decl}");
        let rendered = render_units(&decl).unwrap();
        assert_eq!(rendered["x.service"], unit);
    }

    /// Negative control: layouts the renderer cannot emit are refused, never
    /// silently imported as something else.
    #[test]
    fn test_import_refuses_what_it_cannot_reproduce() {
        for bad in [
            "[Unit]\nA=1\n[Service]\nB=2\n",
            "[Service]\nEnvironment = X=1\n",
            "[Unit]\nA=1\n\n[Unit]\nB=2\n",
            "A=1\n",
        ] {
            assert!(
                import_unit(
                    &toml::Value::Table(toml::Table::new()),
                    "units",
                    "bad.service",
                    bad
                )
                .is_err(),
                "{bad:?}"
            );
        }
        // A port placeholder is the tracked form (the bake renderer resolves it),
        // so importing it is no rewrite ...
        let (_, changes) = import_unit(
            &"[ports]\nhermes = 8720\n".parse().unwrap(),
            "units",
            "p.service",
            "[Service]\nEnvironment=PORT=${MIOS_PORTS_HERMES:-8720}\n",
        )
        .unwrap();
        assert!(
            !changes,
            "a bake-time port placeholder must stay as the tracked form"
        );
        // ... while an account placeholder the projection resolves is one.
        let (_, changes) = import_unit(
            &"[identity]\nusername = \"operator\"\n".parse().unwrap(),
            "units",
            "p.service",
            "[Service]\nUser=${MIOS_IDENTITY_USERNAME}\n",
        )
        .unwrap();
        assert!(
            changes,
            "a resolving placeholder must be reported as a rewrite"
        );
    }

    /// The tracked projection keeps the bake-time placeholders that the
    /// installed render resolves.
    #[test]
    fn test_projection_keeps_bake_placeholders_that_the_render_resolves() {
        let ssot = r#"
[ports]
node = 8650
[network]
loopback = "127.0.0.1"
[identity]
username = "operator"

[units."x.service".Service]
User = "${MIOS_IDENTITY_USERNAME}"
Environment = ["A=http://${MIOS_NETWORK_LOOPBACK:-127.0.0.1}:${MIOS_PORTS_NODE}/v1"]
ExecStart = "/usr/bin/x --port ${MIOS_PORTS_NODE}"
"#;
        let tracked = &project_units(ssot).unwrap()["x.service"];
        assert!(tracked.contains("User=operator\n"), "{tracked}");
        assert!(
            tracked.contains(
                "Environment=A=http://${MIOS_NETWORK_LOOPBACK:-127.0.0.1}:${MIOS_PORTS_NODE}/v1\n"
            ),
            "{tracked}"
        );
        let installed = &render_units(ssot).unwrap()["x.service"];
        assert!(
            installed.contains("Environment=A=http://127.0.0.1:8650/v1\n"),
            "{installed}"
        );
        assert!(
            installed.contains("ExecStart=/usr/bin/x --port ${MIOS_PORTS_NODE}\n"),
            "{installed}"
        );
        assert!(
            unexpandable_placeholders(installed).is_empty(),
            "{installed}"
        );
    }

    /// `normalize` must forgive line endings and a trailing newline, and NOTHING
    /// else -- an interior blank line is real drift.
    #[test]
    fn test_normalize_forgives_only_eol_and_trailing_blanks() {
        assert_eq!(normalize("[Unit]\r\nX=1\r\n"), normalize("[Unit]\nX=1"));
        assert_eq!(normalize("[Unit]\nX=1\n\n\n"), normalize("[Unit]\nX=1"));
        assert_ne!(normalize("[Unit]\n\nX=1"), normalize("[Unit]\nX=1"));
    }

    #[test]
    fn test_drift_register_reads_the_ssot_table() {
        let toml_str = r#"
[unit_projection]
drift = ["a.service", "b.timer"]
"#;
        assert_eq!(
            drift_register(toml_str).unwrap(),
            vec!["a.service".to_string(), "b.timer".to_string()]
        );
        assert!(drift_register("").unwrap().is_empty());
    }
}

#[cfg(test)]
mod native_distributed_tests {
    use super::*;
    #[test]
    fn projects_native_worker_memory_from_ssot() {
        let ssot: toml::Value = r#"[llamacpp.distributed]
worker_memory_mib = 3072
"#
        .parse()
        .unwrap();
        assert_eq!(
            resolve_port_placeholders(
                "MemoryMax",
                "${MIOS_LLAMACPP_DISTRIBUTED_WORKER_MEMORY_MIB}M",
                Some(&ssot),
                true,
                &Exports::new()
            ),
            "3072M"
        );
        assert_eq!(
            resolve_port_placeholders(
                "MemoryMax",
                "${MIOS_LLAMACPP_DISTRIBUTED_MISSING}M",
                Some(&ssot),
                true,
                &Exports::new()
            ),
            "${MIOS_LLAMACPP_DISTRIBUTED_MISSING}M"
        );
    }
    #[test]
    fn projects_shared_lease_interval_from_ssot() {
        let ssot: toml::Value = "[llamacpp.sharing]\nprobe_interval_s=25\n".parse().unwrap();
        assert_eq!(
            resolve_port_placeholders(
                "OnUnitActiveSec",
                "${MIOS_LLAMACPP_SHARING_PROBE_INTERVAL_S}s",
                Some(&ssot),
                true,
                &Exports::new()
            ),
            "25s"
        );
    }
}

#[cfg(test)]
mod units_schema_tests {
    use super::*;

    const GOOD: &str = r#"[units."a.service".Unit]
Description = "A"
[units."a.service".Service]
Type = "oneshot"
ExecStart = "/usr/bin/a --port ${MIOS_PORT_X}"
[units."a.service".Install]
WantedBy = "multi-user.target"
"#;

    #[test]
    fn typed_schema_accepts_good_and_keeps_port_placeholders() {
        assert_eq!(validate_units_schema(GOOD).unwrap(), 1);
        assert!(render_units(GOOD).unwrap()["a.service"].contains("${MIOS_PORT_X}"));
    }

    #[test]
    fn typed_schema_reports_a_span_for_bad_shapes() {
        let bad_type = GOOD.replace("\"oneshot\"", "{ a = 1 }");
        let e = validate_units_schema(&bad_type).unwrap_err().to_string();
        assert!(e.contains("--> mios.toml:4:1") && e.contains("Type"), "{e}");
        let wrong_section = GOOD.replace("a.service", "a.timer");
        let e = validate_units_schema(&wrong_section)
            .unwrap_err()
            .to_string();
        assert!(e.contains("only valid in a .service unit"), "{e}");
        assert!(render_units(&wrong_section).is_err());
    }

    #[test]
    fn shipped_ssot_validates() {
        let ssot = include_str!("../../../../usr/share/mios/mios.toml");
        assert!(validate_units_schema(ssot).unwrap() > 60);
    }
}
