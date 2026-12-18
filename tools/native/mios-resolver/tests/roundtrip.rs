// AI-hint: Proptest round-trip proof for the resolver -- a generated typed config is serialized to TOML, projected to MIOS_* shell exports, parsed back out of those exports and compared field-for-field with the original.
// AI-related: tools/native/mios-resolver/src/emit.rs, tools/native/mios-resolver/src/names.rs, tests/test-task-2174-proptest-round-trip-typed.py

use mios_resolver::emit::emit_shell::emit_shell;
use mios_resolver::names::canonical_name;
use proptest::prelude::*;
use std::collections::BTreeMap;

/// Typed model of one section. Empty strings are excluded on purpose: the
/// projection drops empty values (an empty field means "unset").
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Svc {
    label: String,
    port: i64,
    enabled: bool,
    ratio: i64,
}

const SECTION: &str = "rtrip";

fn svc_strategy() -> impl Strategy<Value = Svc> {
    (
        // quotes, spaces, unicode and shell metacharacters, but no `${MIOS_`
        // reference (that is deliberately expanded) and no control characters.
        r#"[A-Za-z0-9 _.:/@'"\\;&|<>*?#~%^-]{1,24}|é[a-z]{1,6}|[a-z]+ [a-z]+"#,
        0i64..=65535,
        any::<bool>(),
        -1_000_000i64..=1_000_000,
    )
        .prop_map(|(label, port, enabled, ratio)| Svc { label, port, enabled, ratio })
}

fn to_env(cfg: &Svc) -> BTreeMap<String, String> {
    let mut table = toml::map::Map::new();
    table.insert(SECTION.into(), toml::Value::try_from(cfg).unwrap());
    let merged = toml::Value::Table(table);
    let shell = emit_shell(&merged, 0, None);
    let mut env = BTreeMap::new();
    for line in shell.lines() {
        let rest = line.strip_prefix("export ").expect("export line");
        let words = shlex::split(rest).expect("quoted value must parse");
        assert_eq!(words.len(), 1, "one word per export: {line}");
        let (k, v) = words[0].split_once('=').expect("NAME=value");
        env.insert(k.to_string(), v.to_string());
    }
    env
}

fn from_env(env: &BTreeMap<String, String>) -> Result<Svc, String> {
    let get = |f: &str| {
        let name = canonical_name(&format!("{SECTION}.{f}"));
        env.get(&name).cloned().ok_or(format!("{name} missing"))
    };
    Ok(Svc {
        label: get("label")?,
        port: get("port")?.parse().map_err(|e| format!("port: {e}"))?,
        enabled: get("enabled")?.parse().map_err(|e| format!("enabled: {e}"))?,
        ratio: get("ratio")?.parse().map_err(|e| format!("ratio: {e}"))?,
    })
}

proptest! {
    #[test]
    fn typed_config_survives_the_mios_env_projection(cfg in svc_strategy()) {
        let env = to_env(&cfg);
        let back = from_env(&env).map_err(TestCaseError::fail)?;
        // Field-wise first so a failure shrinks to and names the minimal field.
        prop_assert_eq!(&back.label, &cfg.label, "field label degraded");
        prop_assert_eq!(back.port, cfg.port, "field port degraded");
        prop_assert_eq!(back.enabled, cfg.enabled, "field enabled degraded");
        prop_assert_eq!(back.ratio, cfg.ratio, "field ratio degraded");
        prop_assert_eq!(back, cfg);
    }
}

#[test]
fn a_degraded_projection_is_detected() {
    let cfg = Svc { label: "a b".into(), port: 1, enabled: true, ratio: 0 };
    let mut env = to_env(&cfg);
    env.insert(canonical_name(&format!("{SECTION}.label")), "a_b".into());
    assert_ne!(from_env(&env).unwrap(), cfg);
    env.remove(&canonical_name(&format!("{SECTION}.port")));
    assert!(from_env(&env).is_err());
}
