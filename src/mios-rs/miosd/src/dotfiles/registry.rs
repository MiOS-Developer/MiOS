// AI-hint: Serde-backed schema for [dotfiles.registry.*], shared by the renderer and drift gate.
// AI-related: usr/share/mios/mios.toml, usr/libexec/mios/mios-dotfiles-render

use mios_config::MiosConfig;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

const MERGE_KINDS: &[SurfaceKind] = &[
    SurfaceKind::JsonMerge,
    SurfaceKind::IniMerge,
    SurfaceKind::Registry,
    SurfaceKind::SshMerge,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceKind {
    Template,
    JsonMerge,
    IniMerge,
    Registry,
    SshMerge,
    ModeSelect,
    KargsFlatten,
}

impl SurfaceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Template => "template",
            Self::JsonMerge => "json-merge",
            Self::IniMerge => "ini-merge",
            Self::Registry => "registry",
            Self::SshMerge => "ssh-merge",
            Self::ModeSelect => "mode-select",
            Self::KargsFlatten => "kargs-flatten",
        }
    }

    pub fn is_merge(self) -> bool {
        MERGE_KINDS.contains(&self)
    }

    fn parse(name: &str, kind: &str) -> Result<Self, String> {
        match kind {
            "template" => Ok(Self::Template),
            "json-merge" => Ok(Self::JsonMerge),
            "ini-merge" => Ok(Self::IniMerge),
            "registry" => Ok(Self::Registry),
            "ssh-merge" => Ok(Self::SshMerge),
            "mode-select" => Ok(Self::ModeSelect),
            "kargs-flatten" => Ok(Self::KargsFlatten),
            _ => Err(format!(
                "[dotfiles.registry.{name}] has unknown kind {kind:?}; supported: ini-merge, json-merge, kargs-flatten, mode-select, registry, ssh-merge, template"
            )),
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Fixture {
    pub base: String,
    pub expected: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeProp {
    pub name: String,
    /// Python-compatible regular-expression source retained for the runtime checker.
    pub regex: String,
    pub pin: Option<String>,
    pub scope: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Surface {
    pub name: String,
    pub template: String,
    pub target: String,
    pub section: Option<String>,
    pub kind: SurfaceKind,
    pub fixture: Option<Fixture>,
    pub policy: Option<String>,
    pub edge_props: Option<Vec<EdgeProp>>,
    pub literals: Option<String>,
    /// Per-platform HOME-relative apply destinations retained for #2037.
    pub apply_targets: BTreeMap<String, String>,
    /// mode-select: dotted SSOT path whose value picks the body in `modes`.
    pub mode_key: Option<String>,
    /// mode-select: mode -> byte-exact body; a mode with no entry (e.g. `off`) projects nothing.
    pub modes: BTreeMap<String, String>,
}

impl Surface {
    /// The committed artifact owned by this surface, matching Python `_committed_path`.
    pub fn committed_path(&self) -> Result<&str, String> {
        if self.kind.is_merge() {
            self.fixture
                .as_ref()
                .map(|fixture| fixture.expected.as_str())
                .ok_or_else(|| {
                    format!("[dotfiles.registry.{}] merge fixture is missing", self.name)
                })
        } else {
            Ok(&self.target)
        }
    }

    /// The unchanged render/capture/apply call-site tuple from Python `_entry`.
    pub fn entry(&self) -> (&str, &str, Option<&str>) {
        (&self.template, &self.target, self.section.as_deref())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Registry {
    surfaces: Vec<Surface>,
}

impl Registry {
    /// Load only the vendor SSOT beneath `root`; no HOME, host, or live apply state is read.
    pub fn from_root(root: &Path) -> Result<Self, String> {
        let path = root.join("usr/share/mios/mios.toml");
        let source = std::fs::read_to_string(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let config: MiosConfig =
            toml::from_str(&source).map_err(|error| format!("{}: {error}", path.display()))?;
        Self::from_config(&config)
    }

    /// Deserialize the layered SSOT's `[dotfiles.registry]` table.
    pub fn from_config(config: &MiosConfig) -> Result<Self, String> {
        // MiosConfig::section resolves only top-level names; get_value walks
        // dotted paths while preserving the same typed toml::Value table.
        let section = config
            .get_value("dotfiles.registry")
            .ok_or_else(empty_registry_error)?;
        Self::from_section(section)
    }

    /// Deserialize a registry table directly. This is also the offline fixture API.
    pub fn from_section(section: &toml::Value) -> Result<Self, String> {
        let entries = section.as_table().ok_or_else(empty_registry_error)?;
        let mut surfaces = Vec::new();
        for (name, value) in entries {
            // The Python loader ignores scalar stubs under the registry table.
            if value.as_table().is_none() {
                continue;
            }
            if name.contains('.') {
                return Err(format!(
                    "[dotfiles.registry] surface name {name:?} contains a '.', which breaks the dotted walk"
                ));
            }
            let raw: RawSurface = value.clone().try_into().map_err(|error| {
                format!("[dotfiles.registry.{name}] malformed surface: {error}")
            })?;
            let template = nonempty(name, "template", raw.template)?;
            let target = nonempty(name, "target", raw.target)?;
            let kind_name = match raw.kind.as_ref() {
                None => "template",
                Some(kind) => kind
                    .as_str()
                    .ok_or_else(|| format!("[dotfiles.registry.{name}].kind must be a string"))?,
            };
            let kind_name = if kind_name.is_empty() {
                "template"
            } else {
                kind_name
            };
            let kind = SurfaceKind::parse(name, kind_name)?;
            let fixture = if kind.is_merge() {
                let value = raw.fixture.ok_or_else(|| merge_fixture_error(name, kind))?;
                let fixture: Fixture = value.try_into().map_err(|error| {
                    format!("[dotfiles.registry.{name}] invalid merge fixture: {error}")
                })?;
                if fixture.base.is_empty() || fixture.expected.is_empty() {
                    return Err(merge_fixture_error(name, kind));
                }
                Some(fixture)
            } else {
                None
            };
            let section = optional_string(name, "section", raw.section)?;
            let policy = optional_string(name, "policy", raw.policy)?;
            let literals = optional_string(name, "literals", raw.literals)?;
            if literals
                .as_deref()
                .is_some_and(|value| !matches!(value, "conf" | "js"))
            {
                return Err(format!(
                    "[dotfiles.registry.{name}].literals must be `conf` or `js`"
                ));
            }
            let edge = raw.edge.as_ref().and_then(toml::Value::as_bool) == Some(true);
            let edge_props = if edge {
                Some(parse_edge_props(name, raw.edge_props.as_ref())?)
            } else {
                None
            };
            let apply_targets = parse_apply_targets(name, raw.apply)?;
            let (mode_key, modes) = if kind == SurfaceKind::ModeSelect {
                let (key, modes) = parse_mode_select(name, raw.mode_key, raw.modes)?;
                (Some(key), modes)
            } else {
                (None, BTreeMap::new())
            };
            surfaces.push(Surface {
                name: name.clone(),
                template,
                target,
                section,
                kind,
                fixture,
                policy,
                edge_props,
                literals,
                apply_targets,
                mode_key,
                modes,
            });
        }
        if surfaces.is_empty() {
            return Err(empty_registry_error());
        }
        Ok(Self { surfaces })
    }

    pub fn surfaces(&self) -> &[Surface] {
        &self.surfaces
    }

    pub fn get(&self, name: &str) -> Option<&Surface> {
        self.surfaces.iter().find(|surface| surface.name == name)
    }

    pub fn entry(&self, name: &str) -> Option<(&str, &str, Option<&str>)> {
        self.get(name).map(Surface::entry)
    }
}

#[derive(Debug, Deserialize)]
struct RawSurface {
    template: Option<toml::Value>,
    target: Option<toml::Value>,
    section: Option<toml::Value>,
    kind: Option<toml::Value>,
    fixture: Option<toml::Value>,
    policy: Option<toml::Value>,
    edge: Option<toml::Value>,
    edge_props: Option<toml::Value>,
    literals: Option<toml::Value>,
    apply: Option<toml::Value>,
    mode_key: Option<toml::Value>,
    modes: Option<toml::Value>,
}

fn nonempty(name: &str, field: &str, value: Option<toml::Value>) -> Result<String, String> {
    let value = value
        .as_ref()
        .and_then(toml::Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("[dotfiles.registry.{name}] is missing a non-empty {field}"))?;
    Ok(value.to_owned())
}

fn optional_string(
    name: &str,
    field: &str,
    value: Option<toml::Value>,
) -> Result<Option<String>, String> {
    value
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("[dotfiles.registry.{name}].{field} must be a string"))
        })
        .transpose()
}

fn parse_mode_select(
    name: &str,
    mode_key: Option<toml::Value>,
    modes: Option<toml::Value>,
) -> Result<(String, BTreeMap<String, String>), String> {
    let invalid = || {
        format!("[dotfiles.registry.{name}] kind=mode-select MUST declare mode_key (dotted SSOT path) + a non-empty modes table of mode -> body strings")
    };
    let key = mode_key
        .as_ref()
        .and_then(toml::Value::as_str)
        .filter(|key| !key.is_empty())
        .ok_or_else(invalid)?
        .to_owned();
    let table = modes
        .as_ref()
        .and_then(toml::Value::as_table)
        .filter(|table| !table.is_empty())
        .ok_or_else(invalid)?;
    let mut bodies = BTreeMap::new();
    for (mode, body) in table {
        bodies.insert(mode.clone(), body.as_str().ok_or_else(invalid)?.to_owned());
    }
    Ok((key, bodies))
}

fn merge_fixture_error(name: &str, kind: SurfaceKind) -> String {
    format!(
        "[dotfiles.registry.{name}] kind={} MUST declare fixture.base + fixture.expected",
        kind.as_str()
    )
}

fn parse_edge_props(name: &str, value: Option<&toml::Value>) -> Result<Vec<EdgeProp>, String> {
    let table = value
        .and_then(toml::Value::as_table)
        .filter(|table| !table.is_empty())
        .ok_or_else(|| {
            format!("[dotfiles.registry.{name}] edge=true needs a non-empty edge_props table")
        })?;
    table
        .iter()
        .map(|(prop, spec)| {
            if let Some(spec) = spec.as_str() {
                return Ok(EdgeProp {
                    name: prop.clone(),
                    regex: spec.to_owned(),
                    pin: None,
                    scope: None,
                });
            }
            let object = spec.as_table().ok_or_else(|| {
                format!("[dotfiles.registry.{name}].edge_props.{prop} must be a regex string or table")
            })?;
            if object.contains_key("scope") {
                let scope = object
                    .get("scope")
                    .and_then(toml::Value::as_str)
                    .ok_or_else(|| format!("[dotfiles.registry.{name}].edge_props.{prop}.scope must be a regex string"))?;
                let regex = object
                    .get("props")
                    .and_then(toml::Value::as_str)
                    .ok_or_else(|| format!("[dotfiles.registry.{name}].edge_props.{prop}.props must be a regex string"))?;
                return Ok(EdgeProp {
                    name: prop.clone(),
                    regex: regex.to_owned(),
                    pin: None,
                    scope: Some(scope.to_owned()),
                });
            }
            let regex = object
                .get("re")
                .and_then(toml::Value::as_str)
                .ok_or_else(|| format!("[dotfiles.registry.{name}].edge_props.{prop}.re must be a regex string"))?;
            let pin = object
                .get("pin")
                .map(|value| {
                    value.as_str().map(str::to_owned).ok_or_else(|| {
                        format!("[dotfiles.registry.{name}].edge_props.{prop}.pin must be a string")
                    })
                })
                .transpose()?;
            Ok(EdgeProp {
                name: prop.clone(),
                regex: regex.to_owned(),
                pin,
                scope: None,
            })
        })
        .collect()
}

fn parse_apply_targets(
    name: &str,
    apply: Option<toml::Value>,
) -> Result<BTreeMap<String, String>, String> {
    let mut targets = BTreeMap::new();
    let Some(apply) = apply else {
        return Ok(targets);
    };
    let Some(apply) = apply.as_table() else {
        return Err(format!("[dotfiles.registry.{name}].apply must be a table"));
    };
    let Some(target) = apply.get("target") else {
        return Ok(targets);
    };
    let target = target.as_table().ok_or_else(|| {
        format!("[dotfiles.registry.{name}].apply.target must map platform names to paths")
    })?;
    for (platform, path) in target {
        let path = path.as_str().ok_or_else(|| {
            format!("[dotfiles.registry.{name}].apply.target.{platform} must be a string")
        })?;
        targets.insert(platform.clone(), path.to_owned());
    }
    Ok(targets)
}

fn empty_registry_error() -> String {
    "mios.toml [dotfiles.registry.*] is empty or absent".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_select_needs_a_mode_key_and_merge_kinds_need_fixtures() {
        let load = |text: &str| Registry::from_section(&text.parse::<toml::Value>().unwrap());
        let registry = load(
            r#"
            [prepare-root]
            template = "t"
            target = "t"
            kind = "mode-select"
            mode_key = "security.composefs_mode"
            [prepare-root.modes]
            verity = "a\n"
            "#,
        )
        .unwrap();
        let modes = &registry.get("prepare-root").unwrap().modes;
        assert_eq!(modes["verity"], "a\n", "mode body");
        assert!(!modes.contains_key("off"), "undeclared mode");
        for (label, text, says) in [
            (
                "mode-select without mode_key",
                r#"
                [prepare-root]
                template = "t"
                target = "t"
                kind = "mode-select"
                "#,
                "mode_key",
            ),
            (
                "ssh-merge without fixture",
                r#"
                [btop]
                template = "template.tmpl"
                target = "target"
                kind = "template"
                [git]
                template = "template.tmpl"
                target = "target"
                kind = "ssh-merge"
                "#,
                "[dotfiles.registry.git]",
            ),
        ] {
            let error = load(text).unwrap_err();
            assert!(error.contains(says), "{label}: {error}");
        }
    }
}
