// AI-hint: proptest differential suite: random [units.*] documents rendered by render_units and by tools/mios-unit-oracle.py must match byte for byte.
// AI-related: tools/mios-unit-oracle.py, tests/test-task-1983-prove-rust-unit-renderer.py
//! Set `PROPTEST_CASES` to raise N (default 256). `MIOS_UNIT_ORACLE` points at
//! an alternative oracle, used to prove a divergence is caught and shrunk.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use mios_unit_gen::render_units;
use proptest::prelude::*;

fn oracle() -> PathBuf {
    std::env::var_os("MIOS_UNIT_ORACLE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../mios-unit-oracle.py"))
}

fn python_render(doc: &str) -> BTreeMap<String, String> {
    let mut child = Command::new("python3")
        .arg("-I")
        .arg(oracle())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3 is required for the differential oracle");
    child.stdin.take().unwrap().write_all(doc.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "oracle failed: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).expect("oracle emits a JSON object")
}

#[derive(Debug, Clone)]
enum Val {
    Str(String),
    Bool(bool),
    Int(i64),
    Arr(Vec<Item>),
    Float(i32),
    Nested(Vec<(String, String)>),
}

#[derive(Debug, Clone)]
enum Item {
    Str(String),
    Int(i64),
}

fn text() -> impl Strategy<Value = String> {
    // No `$`: placeholder resolution is out of the oracle's scope.
    proptest::string::string_regex("[ -#%-~\u{e9}\u{4e2d}\n\t]{0,12}").unwrap()
}

fn key() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => "[A-Za-z]{1,5}",
        1 => "comment[_0-9]{0,2}",
        2 => "[A-Z][a-z]{1,4}#[0-9]{1,2}",
        1 => "[A-Z][a-z]{1,3}#[a-z]",
    ]
}

fn val() -> impl Strategy<Value = Val> {
    prop_oneof![
        4 => text().prop_map(Val::Str),
        1 => any::<bool>().prop_map(Val::Bool),
        1 => any::<i64>().prop_map(Val::Int),
        2 => prop::collection::vec(
            prop_oneof![text().prop_map(Item::Str), any::<i64>().prop_map(Item::Int)], 0..4)
            .prop_map(Val::Arr),
        1 => (-1000i32..1000).prop_map(Val::Float),
        1 => prop::collection::vec(("[a-z]{1,3}", text()), 0..2).prop_map(Val::Nested),
    ]
}

fn section() -> impl Strategy<Value = (String, Vec<(String, Val)>)> {
    (
        prop_oneof![
            Just("Unit".to_string()), Just("Service".to_string()), Just("Install".to_string()),
            Just("Timer".to_string()), Just("unit".to_string()), Just("X-Custom".to_string()),
            "[A-Za-z-]{1,6}",
        ],
        prop::collection::vec((key(), val()), 0..6),
    )
}

type Unit = (String, Option<String>, Vec<(String, Val)>, Vec<(String, Vec<(String, Val)>)>);

fn unit() -> impl Strategy<Value = Unit> {
    (
        "[a-z]{1,5}\\.(service|timer)",
        prop::option::of(text()),
        prop::collection::vec(("[a-z]{1,3}", val()), 0..1),
        prop::collection::vec(section(), 0..5),
    )
}

fn to_toml(v: &Val) -> toml::Value {
    match v {
        Val::Str(s) => toml::Value::String(s.clone()),
        Val::Bool(b) => toml::Value::Boolean(*b),
        Val::Int(i) => toml::Value::Integer(*i),
        Val::Float(f) => toml::Value::Float(f64::from(*f) / 4.0),
        Val::Arr(a) => toml::Value::Array(
            a.iter()
                .map(|i| match i {
                    Item::Str(s) => toml::Value::String(s.clone()),
                    Item::Int(n) => toml::Value::Integer(*n),
                })
                .collect(),
        ),
        Val::Nested(t) => toml::Value::Table(
            t.iter().map(|(k, s)| (k.clone(), toml::Value::String(s.clone()))).collect(),
        ),
    }
}

fn document(units: &[Unit]) -> String {
    let mut all = toml::Table::new();
    for (name, comment, stray, sections) in units {
        let mut u = toml::Table::new();
        if let Some(c) = comment {
            u.insert("comment".into(), toml::Value::String(c.clone()));
        }
        for (k, v) in stray {
            u.entry(format!("x{k}")).or_insert_with(|| to_toml(v));
        }
        for (sec, keys) in sections {
            let mut t = toml::Table::new();
            for (k, v) in keys {
                t.insert(k.clone(), to_toml(v));
            }
            u.insert(sec.clone(), toml::Value::Table(t));
        }
        all.insert(name.clone(), toml::Value::Table(u));
    }
    let mut root = toml::Table::new();
    root.insert("units".into(), toml::Value::Table(all));
    toml::to_string(&toml::Value::Table(root)).unwrap()
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn rust_matches_python_oracle(units in prop::collection::vec(unit(), 0..4)) {
        let doc = document(&units);
        let rust = render_units(&doc).expect("valid document renders");
        prop_assert_eq!(rust, python_render(&doc), "document:\n{}", doc);
    }
}

#[test]
fn oracle_renders_a_known_document() {
    let doc = "[units.\"a.service\"]\ncomment = \"# hi\"\n[units.\"a.service\".Service]\nExecStart = \"/bin/true\"\nEnvironment = [\"A=1\", \"B=\"]\n\"Environment#2\" = \"C=3\"\nRemain = true\n[units.\"a.service\".Install]\nWantedBy = \"multi-user.target\"\n";
    let want = "# hi\n\n[Service]\nExecStart=/bin/true\nEnvironment=A=1\nEnvironment=B=\nEnvironment=C=3\nRemain=yes\n\n[Install]\nWantedBy=multi-user.target\n";
    assert_eq!(render_units(doc).unwrap()["a.service"], want);
    assert_eq!(python_render(doc)["a.service"], want);
}
