// AI-hint: Tests the typed dotfiles registry loader on the shipped mios.toml and on made-up registries.
// AI-doc: usr/share/doc/mios/manual/tests.md

use mios_config::MiosConfig;
use miosd::dotfiles::registry::{Registry, Surface};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn synthetic_config(source: &str) -> MiosConfig {
    let source = format!("[versions]\nfedora = '44'\n{source}");
    toml::from_str(&source).expect("synthetic SSOT has required version metadata")
}

fn surface_rows(registry: &Registry) -> Vec<Value> {
    let mut rows: Vec<_> = registry.surfaces().iter().map(surface_row).collect();
    rows.sort_by(|left, right| left[0].as_str().cmp(&right[0].as_str()));
    rows
}

fn surface_row(surface: &Surface) -> Value {
    let fixture = surface
        .fixture
        .as_ref()
        .map(|fixture| vec![fixture.base.clone(), fixture.expected.clone()]);
    let edge_props = surface.edge_props.as_ref().map(|props| {
        props
            .iter()
            .map(|prop| json!([prop.name, prop.regex, prop.pin, prop.scope]))
            .collect::<Vec<_>>()
    });
    json!([
        surface.name,
        surface.template,
        surface.target,
        surface.section,
        surface.kind.as_str(),
        fixture,
        surface.policy,
        edge_props,
        surface.literals
    ])
}

#[test]
fn vendor_registry_loads_as_mios_toml_says() {
    let root = root();
    let source = std::fs::read_to_string(root.join("usr/share/mios/mios.toml")).unwrap();
    let registry = Registry::from_root(&root).expect("all committed vendor surfaces load");
    assert!(!registry.surfaces().is_empty());
    let document: toml::Value = source.parse().unwrap();
    let vendor_surfaces = document
        .get("dotfiles")
        .and_then(|dotfiles| dotfiles.get("registry"))
        .and_then(toml::Value::as_table)
        .unwrap();
    let listed = vendor_surfaces.values().filter(|entry| entry.is_table());
    assert_eq!(registry.surfaces().len(), listed.count());
    for surface in registry.surfaces() {
        let entry = &vendor_surfaces[&surface.name];
        let said = |key: &str| entry.get(key).and_then(toml::Value::as_str);
        assert_eq!(
            (
                Some(surface.template.as_str()),
                Some(surface.target.as_str())
            ),
            (said("template"), said("target")),
            "{}",
            surface.name
        );
        let mut expected = BTreeMap::new();
        if let Some(targets) = vendor_surfaces
            .get(&surface.name)
            .and_then(|entry| entry.get("apply"))
            .and_then(|apply| apply.get("target"))
            .and_then(toml::Value::as_table)
        {
            for (platform, target) in targets {
                expected.insert(platform.clone(), target.as_str().unwrap().to_owned());
            }
        }
        assert_eq!(
            surface.apply_targets, expected,
            "apply targets for {}",
            surface.name
        );
    }
    let committed = registry
        .get("windows-terminal")
        .unwrap()
        .committed_path()
        .unwrap();
    assert_eq!(
        committed,
        "usr/share/mios/theme/fixtures/windows-terminal-settings.expected.json"
    );
    assert_eq!(
        registry.entry("btop"),
        Some((
            "usr/share/mios/theme/templates/btop-mios.theme.tmpl",
            "etc/btop/themes/mios.theme",
            None
        ))
    );
    assert_eq!(
        registry
            .get("btop")
            .unwrap()
            .apply_targets
            .get("linux")
            .map(String::as_str),
        Some("~/.config/btop/themes/mios.theme")
    );
}

#[test]
fn surface_kinds_and_optional_fields() {
    let source = r#"
[dotfiles.registry]
legacy_scalar_stub = "ignored"

[dotfiles.registry.simple]
template = "templates/simple.tmpl"
target = "etc/simple.conf"
[dotfiles.registry.simple.apply.target]
linux = "~/.config/simple.conf"
windows = "%USERPROFILE%/simple.conf"

[dotfiles.registry.json]
template = "templates/json.tmpl"
target = "fixtures/json.expected"
kind = "json-merge"
[dotfiles.registry.json.fixture]
base = "fixtures/json.base"
expected = "fixtures/json.expected"

[dotfiles.registry.ini]
template = "templates/ini.tmpl"
target = "fixtures/ini.expected"
kind = "ini-merge"
section = "gitconfig"
policy = "enforce"
[dotfiles.registry.ini.fixture]
base = "fixtures/ini.base"
expected = "fixtures/ini.expected"

[dotfiles.registry.registry]
template = "templates/registry.json.tmpl"
target = "fixtures/registry.expected"
kind = "registry"
section = "colors"
[dotfiles.registry.registry.fixture]
base = "fixtures/registry.base"
expected = "fixtures/registry.expected"

[dotfiles.registry.ssh]
template = "templates/ssh.tmpl"
target = "fixtures/ssh.expected"
kind = "ssh-merge"
section = "ssh"
[dotfiles.registry.ssh.fixture]
base = "fixtures/ssh.base"
expected = "fixtures/ssh.expected"

[dotfiles.registry.edge]
template = "templates/edge.css.tmpl"
target = "etc/edge.css"
edge = true
literals = "js"
[dotfiles.registry.edge.edge_props]
value = 'value\s*=\s*"([^"]+)"'
"#;
    let config = synthetic_config(source);
    let parsed = Registry::from_config(&config).expect("synthetic registry loads");
    let expected = json!([
        [
            "edge",
            "templates/edge.css.tmpl",
            "etc/edge.css",
            null,
            "template",
            null,
            null,
            [["value", "value\\s*=\\s*\"([^\"]+)\"", null, null]],
            "js"
        ],
        [
            "ini",
            "templates/ini.tmpl",
            "fixtures/ini.expected",
            "gitconfig",
            "ini-merge",
            ["fixtures/ini.base", "fixtures/ini.expected"],
            "enforce",
            null,
            null
        ],
        [
            "json",
            "templates/json.tmpl",
            "fixtures/json.expected",
            null,
            "json-merge",
            ["fixtures/json.base", "fixtures/json.expected"],
            null,
            null,
            null
        ],
        [
            "registry",
            "templates/registry.json.tmpl",
            "fixtures/registry.expected",
            "colors",
            "registry",
            ["fixtures/registry.base", "fixtures/registry.expected"],
            null,
            null,
            null
        ],
        [
            "simple",
            "templates/simple.tmpl",
            "etc/simple.conf",
            null,
            "template",
            null,
            null,
            null,
            null
        ],
        [
            "ssh",
            "templates/ssh.tmpl",
            "fixtures/ssh.expected",
            "ssh",
            "ssh-merge",
            ["fixtures/ssh.base", "fixtures/ssh.expected"],
            null,
            null,
            null
        ],
    ]);
    assert_eq!(json!(surface_rows(&parsed)), expected);
    let edge = parsed.get("edge").unwrap();
    assert_eq!(edge.literals.as_deref(), Some("js"));
    assert_eq!(edge.edge_props.as_ref().unwrap()[0].name, "value");
    assert_eq!(
        parsed
            .get("simple")
            .unwrap()
            .apply_targets
            .get("linux")
            .map(String::as_str),
        Some("~/.config/simple.conf")
    );
    assert_eq!(
        parsed
            .get("simple")
            .unwrap()
            .apply_targets
            .get("windows")
            .map(String::as_str),
        Some("%USERPROFILE%/simple.conf")
    );
}

#[test]
fn a_bad_registry_is_refused() {
    let cases = [
        (
            "unknown kind",
            "[dotfiles.registry.bad]\ntemplate=\"a\"\ntarget=\"b\"\nkind=\"unknown\"\n",
            "unknown kind",
        ),
        (
            "merge fixture",
            "[dotfiles.registry.bad]\ntemplate=\"a\"\ntarget=\"b\"\nkind=\"ssh-merge\"\n",
            "fixture.base + fixture.expected",
        ),
        (
            "dotted name",
            "[dotfiles.registry.\"bad.name\"]\ntemplate=\"a\"\ntarget=\"b\"\n",
            "contains a '.'",
        ),
        (
            "missing target",
            "[dotfiles.registry.bad]\ntemplate=\"a\"\n",
            "target",
        ),
    ];
    for (label, source, expected) in cases {
        let config = synthetic_config(source);
        assert!(
            Registry::from_config(&config)
                .unwrap_err()
                .contains(expected),
            "{label}"
        );
    }

    let config = synthetic_config("[dotfiles]\n");
    assert!(Registry::from_config(&config)
        .unwrap_err()
        .contains("empty or absent"));
}
