// AI-hint: Offline parity fixtures for the typed dotfiles registry loader.
// AI-doc: usr/share/doc/mios/manual/tests.md

use mios_config::MiosConfig;
use miosd::dotfiles::registry::{Registry, Surface};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn registry_value(toml_text: &str) -> toml::Value {
    let document: toml::Value = toml_text.parse().expect("synthetic TOML is valid");
    document
        .get("dotfiles")
        .and_then(|dotfiles| dotfiles.get("registry"))
        .cloned()
        .unwrap_or_else(|| toml::Value::Table(toml::map::Map::new()))
}

fn registry_json(registry: &toml::Value) -> String {
    serde_json::to_string(registry).expect("registry TOML values serialize to JSON")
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

fn python_loader(root: &Path, registry: &toml::Value) -> Output {
    const SCRIPT: &str = r#"
import json, runpy, sys, types
registry = json.loads(sys.argv[2])
shim = types.ModuleType("mios_toml")
shim.layer_paths = lambda: []
shim.load_merged = lambda layers: {}
shim.section = lambda merged, name: registry if name == "dotfiles.registry" else None
sys.modules["mios_toml"] = shim
surfaces = runpy.run_path(sys.argv[1])["SURFACES"]
rows = []
for name, surface in surfaces.items():
    fixture = None if surface.fixture is None else [surface.fixture.base, surface.fixture.expected]
    edge_props = None if surface.edge_props is None else [
        [prop.name, prop.regex.pattern, prop.pin, None if prop.scope is None else prop.scope.pattern]
        for prop in surface.edge_props
    ]
    rows.append([name, surface.template, surface.target, surface.section, surface.kind, fixture,
                 surface.policy, edge_props, surface.literals])
rows.sort(key=lambda row: row[0])
print(json.dumps(rows, separators=(",", ":")))
"#;
    Command::new("python3")
        .arg("-c")
        .arg(SCRIPT)
        .arg(root.join("usr/libexec/mios/mios-dotfiles-render"))
        .arg(registry_json(registry))
        .env("MIOS_THEME_ROOT", root)
        .env("MIOS_TOML_ROOT", root)
        .output()
        .expect("python3 runs the current dotfiles loader")
}

fn assert_python_parity(root: &Path, registry: &toml::Value, parsed: &Registry) {
    let output = python_loader(root, registry);
    assert!(
        output.status.success(),
        "Python loader failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let python_rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    let rust_rows = surface_rows(parsed);
    assert_eq!(rust_rows.len(), python_rows.len(), "registry surface count");
    for (rust, python) in rust_rows.iter().zip(&python_rows) {
        assert_eq!(rust, python, "registry surface {:?}", rust[0]);
    }
}

#[test]
fn current_vendor_registry_matches_python_loader() {
    let root = root();
    let source = std::fs::read_to_string(root.join("usr/share/mios/mios.toml")).unwrap();
    let registry = Registry::from_root(&root).expect("all committed vendor surfaces load");
    let value = registry_value(&source);

    assert!(!registry.surfaces().is_empty());
    assert_python_parity(&root, &value, &registry);
    let document: toml::Value = source.parse().unwrap();
    let vendor_surfaces = document
        .get("dotfiles")
        .and_then(|dotfiles| dotfiles.get("registry"))
        .and_then(toml::Value::as_table)
        .unwrap();
    for surface in registry.surfaces() {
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
fn synthetic_surface_kinds_and_optional_fields_match_python_loader() {
    let root = root();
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
    let value = registry_value(source);
    assert_eq!(parsed.surfaces().len(), 6);
    assert_python_parity(&root, &value, &parsed);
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
fn python_exit_three_guards_are_preserved_by_typed_loader() {
    let root = root();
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
        let value = registry_value(source);
        let output = python_loader(&root, &value);
        assert_eq!(output.status.code(), Some(3), "Python {label} guard");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "Python {label} diagnostic: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let config = synthetic_config(source);
        assert!(
            Registry::from_config(&config)
                .unwrap_err()
                .contains(expected),
            "Rust {label} guard"
        );
    }

    let empty = toml::Value::Table(toml::map::Map::new());
    let output = python_loader(&root, &empty);
    assert_eq!(output.status.code(), Some(3), "Python empty-registry guard");
    let config = synthetic_config("[dotfiles]\n");
    assert!(Registry::from_config(&config)
        .unwrap_err()
        .contains("empty or absent"));
}
