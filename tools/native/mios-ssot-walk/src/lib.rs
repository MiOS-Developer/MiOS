// AI-hint: Reads the SSOT walk rules ([generation.walk]: excluded_sections, mostly_dead_sections, emit_keep) from the tree being projected, so every MIOS_* export projection and both resolver twins apply one copy of them.
// AI-related: usr/share/mios/mios.toml [generation.walk], usr/lib/mios/mios_toml.py (walk_rules), tools/native/mios-resolver/src/emit.rs, src/mios-rs/mios-tests/src/ssot_and_config/resolver.rs
//
// The lists used to be compiled in here AND restated in mios_toml.py, with a
// test that parsed the Python source to keep the two copies equal. They live
// in the SSOT now and nowhere else; this crate only reads them. A tree with no
// [generation.walk] has no walk rules: every section is walked and nothing is
// suppressed, in both twins alike.
//
// Malformed shapes are read identically by mios_toml.walk_rules(): a value that
// is not a table or not an array contributes nothing, and a non-string member is
// skipped. src/mios-rs/mios-tests/src/ssot_and_config/resolver.rs fuzzes those shapes across both.

pub mod ingest;
pub use ingest::normalize_text;

use std::collections::BTreeSet;
use toml::Value;

/// The SSOT table, as a path from the document root.
pub const TABLE: [&str; 2] = ["generation", "walk"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WalkRules {
    excluded_sections: BTreeSet<String>,
    mostly_dead_sections: BTreeSet<String>,
    emit_keep: BTreeSet<String>,
}

fn strings(table: Option<&toml::Table>, key: &str) -> BTreeSet<String> {
    table
        .and_then(|t| t.get(key))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

impl WalkRules {
    /// The rules `data` declares under [generation.walk].
    pub fn from_ssot(data: &Value) -> Self {
        let table = data
            .get(TABLE[0])
            .and_then(Value::as_table)
            .and_then(|g| g.get(TABLE[1]))
            .and_then(Value::as_table);
        WalkRules {
            excluded_sections: strings(table, "excluded_sections"),
            mostly_dead_sections: strings(table, "mostly_dead_sections"),
            emit_keep: strings(table, "emit_keep"),
        }
    }

    /// A section a renderer or direct TOML reader owns: never exported.
    pub fn is_excluded_section(&self, section: &str) -> bool {
        self.excluded_sections.contains(section)
    }

    /// The canonical name of a key in `section` is withheld (its legacy
    /// aliases still emit): the section is mostly dead and the name is not kept.
    pub fn suppresses_canonical(&self, section: &str, canonical: &str) -> bool {
        self.mostly_dead_sections.contains(section) && !self.emit_keep.contains(canonical)
    }

    pub fn excluded_sections(&self) -> &BTreeSet<String> {
        &self.excluded_sections
    }

    pub fn mostly_dead_sections(&self) -> &BTreeSet<String> {
        &self.mostly_dead_sections
    }

    pub fn emit_keep(&self) -> &BTreeSet<String> {
        &self.emit_keep
    }
}

/// Canonical `MIOS_*` name of a dotted SSOT path: upper-cased, every character
/// outside `[A-Z0-9_]` becomes `_`, `MIOS_` prefixed once. Same rule as
/// mios-resolver's `names::canonical_name`; the walk invariants below are
/// stated against it.
pub fn canonical_key(path: &str) -> String {
    let body: String = path
        .to_uppercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if body.starts_with("MIOS_") {
        body
    } else {
        format!("MIOS_{body}")
    }
}

fn walk_into(table: &toml::Table, prefix: &str, out: &mut Vec<String>) {
    for (k, v) in table {
        let path = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        match v {
            Value::Table(child) => walk_into(child, &path, out),
            _ => out.push(path),
        }
    }
}

/// Every leaf of `data` as a dotted path, in lexical path order (the order is
/// a property of the walk, not of the toml crate's table backing).
pub fn leaf_paths(data: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Value::Table(t) = data {
        walk_into(t, "", &mut out);
    }
    out.sort();
    out
}

/// Groups of distinct leaf paths that flatten to one `MIOS_*` key.
/// Empty means the walk is collision-free for `data`.
pub fn key_collisions(data: &Value) -> Vec<(String, Vec<String>)> {
    let mut by_key: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for path in leaf_paths(data) {
        by_key.entry(canonical_key(&path)).or_default().push(path);
    }
    by_key.into_iter().filter(|(_, p)| p.len() > 1).collect()
}

fn merge_into(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Table(b), Value::Table(o)) => {
            for (k, v) in o {
                match b.get_mut(k) {
                    Some(slot) => merge_into(slot, v),
                    None => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (slot, v) => *slot = v.clone(),
    }
}

/// `base` with drop-ins applied under systemd `.d` semantics: ascending
/// lexical file-name order, a later file overriding an earlier one, tables
/// merged key by key. The result does not depend on the order `dropins` is
/// given in.
pub fn merge_dropins(base: &Value, dropins: &[(String, Value)]) -> Value {
    let mut ordered: Vec<&(String, Value)> = dropins.iter().collect();
    ordered.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = base.clone();
    for (_, v) in ordered {
        merge_into(&mut out, v);
    }
    out
}

/// Section path the walk never descends into (mios_toml.walk).
pub const WALK_SKIP_PATH: &str = "routing.domains";

/// Flatten `data` into `(dotted_path, leaf)` pairs, in document order, skipping
/// the `routing.domains` subtree. Twin of mios_toml.walk(); a non-table input
/// yields nothing.
pub fn walk(data: &Value) -> Vec<(String, Value)> {
    fn go(t: &toml::Table, prefix: &str, out: &mut Vec<(String, Value)>) {
        for (k, v) in t {
            let path = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            if path == WALK_SKIP_PATH {
                continue;
            }
            match v {
                Value::Table(child) => go(child, &path, out),
                leaf => out.push((path, leaf.clone())),
            }
        }
    }
    let mut out = Vec::new();
    if let Value::Table(t) = data {
        go(t, "", &mut out);
    }
    out
}

fn list_member(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Integer(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Boolean(b) => b.to_string(),
        other => other.to_string(),
    }
}

fn as_int(v: &Value) -> Option<i64> {
    match v {
        Value::Integer(i) => Some(*i),
        Value::Float(f) if f.is_finite() => Some(*f as i64),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Value of a leaf as exported. Twin of mios_toml.process_val(): booleans
/// become the strings `true`/`false`; a `ports.*` value (not `ports.stack_id`,
/// not the pinned DNS port 53) that reads as an integer gets `stack_offset`
/// added and stays an integer; arrays join with commas; anything else is kept.
pub fn process_val(dotted: &str, v: &Value, stack_offset: i64) -> Value {
    if let Value::Boolean(b) = v {
        return Value::String(b.to_string());
    }
    if dotted.starts_with("ports.") && dotted != "ports.stack_id" {
        if let Some(n) = as_int(v) {
            if n != 53 {
                return Value::Integer(n + stack_offset);
            }
        }
    }
    if let Value::Array(items) = v {
        return Value::String(items.iter().map(list_member).collect::<Vec<_>>().join(","));
    }
    v.clone()
}

/// Rows of `alias-derivation.tsv` text as `(ports key, alias stem)`: tab
/// separated, `#` lines and rows with fewer than two columns skipped.
pub fn parse_alias_table(tsv: &str) -> Vec<(String, String)> {
    tsv.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let mut c = l.split('\t');
            match (c.next(), c.next()) {
                (Some(k), Some(stem)) => Some((k.to_string(), stem.to_string())),
                _ => None,
            }
        })
        .collect()
}

/// Alias stem of `[ports]` key `key` in `tsv` (the later row wins, as in the
/// Python reader), or None when the key has no legacy aliases.
pub fn alias_lookup(tsv: &str, key: &str) -> Option<String> {
    parse_alias_table(tsv)
        .into_iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, s)| s)
}

/// The vendor alias table compiled in.
pub const VENDOR_ALIAS_TSV: &str =
    include_str!("../../../../usr/share/mios/reference/alias-derivation.tsv");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_flattens_and_skips_routing_domains() {
        let v: Value =
            toml::from_str("[a]\nx=1\n[a.b]\ny='s'\n[routing.domains.d]\nz=1\n[routing]\nr=2\n")
                .unwrap();
        let p: Vec<String> = walk(&v).into_iter().map(|(k, _)| k).collect();
        assert_eq!(p, ["a.x", "a.b.y", "routing.r"]);
        assert!(walk(&Value::Integer(1)).is_empty());
    }

    #[test]
    fn process_val_rules() {
        let i = |n| Value::Integer(n);
        assert_eq!(
            process_val("x.y", &Value::Boolean(true), 0),
            Value::String("true".into())
        );
        assert_eq!(process_val("ports.http", &i(8080), 10000), i(18080));
        assert_eq!(process_val("ports.dns", &i(53), 10000), i(53));
        assert_eq!(process_val("ports.stack_id", &i(1), 10000), i(1));
        assert_eq!(
            process_val("ports.s", &Value::String("80".into()), 5),
            i(85)
        );
        assert_eq!(
            process_val("ports.s", &Value::String("abc".into()), 5),
            Value::String("abc".into())
        );
        assert_eq!(process_val("ai.n", &i(8080), 10000), i(8080));
        let l: Value = toml::from_str("a=['x', 7, true]").unwrap();
        assert_eq!(
            process_val("k", &l["a"], 0),
            Value::String("x,7,true".into())
        );
    }

    #[test]
    fn alias_lookup_reproduces_the_tsv() {
        let rows = parse_alias_table(VENDOR_ALIAS_TSV);
        assert!(rows.len() >= 10);
        for (k, stem) in &rows {
            assert_eq!(
                alias_lookup(VENDOR_ALIAS_TSV, k).as_deref(),
                Some(stem.as_str())
            );
        }
        assert_eq!(
            alias_lookup(VENDOR_ALIAS_TSV, "guacamole_web").as_deref(),
            Some("GUACAMOLE")
        );
        assert_eq!(alias_lookup(VENDOR_ALIAS_TSV, "no_such_port"), None);
        assert_eq!(alias_lookup("# c\nonly\nk\tS\n", "only"), None);
    }

    #[test]
    fn alias_rows_match_names_generated() {
        let names = include_str!("../../../../usr/share/mios/names.generated.txt");
        for (k, stem) in parse_alias_table(VENDOR_ALIAS_TSV) {
            let line = names
                .lines()
                .find(|l| {
                    l.starts_with(&format!("ports.{k}\t")) || l.starts_with(&format!("ports.{k}  "))
                })
                .unwrap_or_else(|| panic!("ports.{k} missing"));
            assert!(line.contains(&format!("MIOS_PORT_{stem}")), "{line}");
        }
    }

    fn rules(text: &str) -> WalkRules {
        WalkRules::from_ssot(&toml::from_str::<Value>(text).unwrap())
    }

    #[test]
    fn vendor_ssot_declares_the_walk() {
        let vendor: Value =
            toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        let r = WalkRules::from_ssot(&vendor);
        for section in ["containers", "units", "generation", "ci", "tests"] {
            assert!(r.is_excluded_section(section), "{section}");
        }
        assert!(!r.is_excluded_section("ports"));
        assert!(r.suppresses_canonical("ai", "MIOS_AI_RANDOM_SETTING"));
        assert!(!r.suppresses_canonical("ai", "MIOS_AI_ENDPOINT"));
        assert!(!r.suppresses_canonical("ports", "MIOS_PORTS_HTTP"));
    }

    #[test]
    fn an_edit_to_the_table_is_the_only_change_needed() {
        let base = "[generation.walk]\nexcluded_sections=['a']\nmostly_dead_sections=['m']\nemit_keep=['MIOS_M_KEEP']\n";
        let r = rules(base);
        assert!(r.is_excluded_section("a") && !r.is_excluded_section("b"));
        assert!(r.suppresses_canonical("m", "MIOS_M_OTHER"));
        assert!(!r.suppresses_canonical("m", "MIOS_M_KEEP"));
        let edited = rules(
            &base
                .replace("['a']", "['b']")
                .replace("'MIOS_M_KEEP'", "'MIOS_M_OTHER'"),
        );
        assert!(!edited.is_excluded_section("a") && edited.is_excluded_section("b"));
        assert!(!edited.suppresses_canonical("m", "MIOS_M_OTHER"));
        assert!(edited.suppresses_canonical("m", "MIOS_M_KEEP"));
    }

    #[test]
    fn no_table_means_no_rules() {
        assert_eq!(rules("[ports]\nhttp = 80\n"), WalkRules::default());
        assert_eq!(rules("generation = 3\n"), WalkRules::default());
        assert_eq!(rules("[generation]\nwalk = 'x'\n"), WalkRules::default());
    }

    #[test]
    fn malformed_members_contribute_nothing() {
        let r = rules("[generation.walk]\nexcluded_sections = 'containers'\nmostly_dead_sections = ['ai', 3, true]\nemit_keep = [['MIOS_AI_X']]\n");
        assert!(r.excluded_sections().is_empty());
        assert_eq!(r.mostly_dead_sections().iter().collect::<Vec<_>>(), ["ai"]);
        assert!(r.emit_keep().is_empty());
    }

    mod walk_props {
        use super::*;
        use proptest::prelude::*;
        use proptest::test_runner::{Config, TestError, TestRunner};

        // Segments that cannot flatten alike: lowercase alnum, no `_`/`-`.
        const SAFE: &str = "[a-z][a-z0-9]{0,4}";
        // Segments that can: they mix in `_` and `-`, the colliding class.
        const WILD: &str = "[a-c][a-c_-]{0,2}";

        fn tree(seg: &'static str) -> impl Strategy<Value = Value> {
            let leaf = any::<i64>().prop_map(Value::Integer);
            leaf.prop_recursive(3, 24, 4, move |inner| {
                prop::collection::btree_map(seg, inner, 1..4)
                    .prop_map(|m| Value::Table(m.into_iter().collect()))
            })
            .prop_filter("root must be a table", |v| v.is_table())
        }

        fn reversed(v: &Value) -> Value {
            match v {
                Value::Table(t) => Value::Table(
                    t.iter()
                        .rev()
                        .map(|(k, x)| (k.clone(), reversed(x)))
                        .collect(),
                ),
                x => x.clone(),
            }
        }

        proptest! {
            #[test]
            fn walk_is_deterministic(v in tree(WILD)) {
                prop_assert_eq!(leaf_paths(&v), leaf_paths(&v.clone()));
                prop_assert_eq!(leaf_paths(&v), leaf_paths(&reversed(&v)));
                prop_assert_eq!(key_collisions(&v), key_collisions(&reversed(&v)));
            }

            #[test]
            fn walk_order_is_lexical_and_unique(v in tree(WILD)) {
                let p = leaf_paths(&v);
                prop_assert!(p.windows(2).all(|w| w[0] < w[1]));
            }

            #[test]
            fn dropins_apply_in_lexical_order_whatever_the_input_order(
                vals in prop::collection::vec(0i64..100, 1..6)
            ) {
                let dropins: Vec<(String, Value)> = vals.iter().enumerate()
                    .map(|(i, n)| {
                        let mut t = toml::Table::new();
                        t.insert("k".into(), Value::Integer(*n));
                        (format!("{i:02}-x.toml"), Value::Table(t))
                    }).collect();
                let base = Value::Table(toml::Table::new());
                let mut rev = dropins.clone();
                rev.reverse();
                let merged = merge_dropins(&base, &dropins);
                prop_assert_eq!(&merged, &merge_dropins(&base, &rev));
                prop_assert_eq!(merged["k"].as_integer(), vals.last().copied());
            }

            #[test]
            fn safe_segments_never_collide(v in tree(SAFE)) {
                prop_assert!(key_collisions(&v).is_empty());
            }

            #[test]
            fn reported_collisions_are_exact(v in tree(WILD)) {
                let paths = leaf_paths(&v);
                let keys: std::collections::BTreeSet<_> =
                    paths.iter().map(|p| canonical_key(p)).collect();
                let dup = paths.len() - keys.len();
                let reported: usize =
                    key_collisions(&v).iter().map(|(_, p)| p.len() - 1).sum();
                prop_assert_eq!(dup, reported);
            }
        }

        #[test]
        fn a_colliding_table_is_detected() {
            let v: Value = toml::from_str("[a]\nb_c = 1\n[a.b]\nc = 2\n").unwrap();
            let c = key_collisions(&v);
            assert_eq!(c.len(), 1);
            assert_eq!(c[0].0, "MIOS_A_B_C");
            assert_eq!(c[0].1, ["a.b.c", "a.b_c"]);
        }

        #[test]
        fn a_colliding_generator_fails_and_shrinks_to_two_leaves() {
            let mut runner = TestRunner::new(Config {
                failure_persistence: None,
                ..Config::default()
            });
            let r = runner.run(&tree(WILD), |v| {
                prop_assert!(key_collisions(&v).is_empty());
                Ok(())
            });
            match r {
                Err(TestError::Fail(_, minimal)) => {
                    assert_eq!(leaf_paths(&minimal).len(), 2, "{minimal:?}");
                    assert_eq!(key_collisions(&minimal).len(), 1);
                }
                other => panic!("expected a shrunk collision, got {other:?}"),
            }
        }
    }
}
