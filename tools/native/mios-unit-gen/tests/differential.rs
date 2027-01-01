// AI-hint: proptest differential suite: random [units.*] documents rendered by render_units and by tools/mios-unit-oracle.py must match byte for byte; values outside the typed schema are refused.
// AI-related: tools/mios-unit-oracle.py, tools/mios-unit-ref.py
//! Set `PROPTEST_CASES` to raise N (default 256). `MIOS_UNIT_ORACLE` points at
//! an alternative oracle, used to prove a divergence is caught and shrunk.
#![allow(clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use mios_unit_gen::{project_units, render_units, UnitGenError};
use proptest::prelude::*;

fn oracle() -> PathBuf {
    std::env::var_os("MIOS_UNIT_ORACLE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../mios-unit-oracle.py")
        })
}

fn python_render(doc: &str) -> BTreeMap<String, String> {
    python_try(doc).unwrap_or_else(|e| panic!("oracle failed: {e}"))
}

fn python_try(doc: &str) -> Result<BTreeMap<String, String>, String> {
    let mut child = Command::new("python3")
        .arg("-I")
        .arg(oracle())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3 is required for the differential oracle");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(doc.as_bytes())
        .expect("the oracle reads the document");
    let out = child.wait_with_output().expect("the oracle exits");
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    Ok(serde_json::from_slice(&out.stdout).expect("oracle emits a JSON object"))
}

/// One directive value the typed schema accepts.
#[derive(Debug, Clone)]
enum Val {
    Str(String),
    Bool(bool),
    Int(i64),
    List(Vec<String>),
}

type Keys = Vec<(String, Val)>;
/// name, extension, comment, stray top-level prose, `[Unit]`, the type's own section, `[Install]`.
type Unit = (
    String,
    &'static str,
    Option<String>,
    Vec<(String, String)>,
    Option<Keys>,
    Keys,
    Option<Keys>,
);

/// The section each unit type owns; `Unit` and `Install` belong to every type.
const TYPES: [(&str, &str); 4] = [
    ("service", "Service"),
    ("timer", "Timer"),
    ("path", "Path"),
    ("socket", "Socket"),
];

fn text() -> impl Strategy<Value = String> {
    // No `$`: placeholder resolution is out of the oracle's scope.
    proptest::string::string_regex("[ -#%-~\u{e9}\u{4e2d}\n\t]{0,12}").expect("pattern")
}

fn keys() -> impl Strategy<Value = Keys> {
    let key = prop_oneof![
        3 => "[A-Za-z]{1,5}",
        1 => "comment[_0-9]{0,2}",
        2 => "[A-Z][a-z]{1,4}#[0-9]{1,2}",
        1 => "[A-Z][a-z]{1,3}#[a-z]",
    ];
    let val = prop_oneof![
        4 => text().prop_map(Val::Str),
        1 => any::<bool>().prop_map(Val::Bool),
        1 => any::<i64>().prop_map(Val::Int),
        2 => prop::collection::vec(text(), 0..4).prop_map(Val::List),
    ];
    prop::collection::vec((key, val), 0..6)
}

fn unit() -> impl Strategy<Value = Unit> {
    (
        "[a-z]{1,5}",
        prop::sample::select(TYPES.map(|(ext, _)| ext).to_vec()),
        prop::option::of(text()),
        prop::collection::vec(("x[a-z]{1,3}", text()), 0..2),
        prop::option::of(keys()),
        keys(),
        prop::option::of(keys()),
    )
}

/// What the typed schema refuses. The oracle skips such a value; the renderer must not ship a unit
/// that silently lost a directive.
#[derive(Debug, Clone, Copy)]
enum Fault {
    Float,
    NestedTable,
    IntegerInList,
    UnknownSection,
    LowercaseSection,
    ForeignSection,
    StrayTable,
    StrayNumber,
}

const FAULTS: [Fault; 8] = [
    Fault::Float,
    Fault::NestedTable,
    Fault::IntegerInList,
    Fault::UnknownSection,
    Fault::LowercaseSection,
    Fault::ForeignSection,
    Fault::StrayTable,
    Fault::StrayNumber,
];

fn table(keys: &Keys) -> toml::Table {
    let mut out = toml::Table::new();
    for (k, v) in keys {
        let v = match v {
            Val::Str(s) => s.clone().into(),
            Val::Bool(b) => (*b).into(),
            Val::Int(i) => (*i).into(),
            Val::List(a) => a.clone().into(),
        };
        out.insert(k.clone(), v);
    }
    out
}

fn own_section(ext: &str) -> &'static str {
    TYPES
        .iter()
        .find(|(e, _)| *e == ext)
        .expect("a known type")
        .1
}

fn unit_table((_, ext, comment, stray, unit, own, install): &Unit) -> toml::Table {
    let mut out = toml::Table::new();
    if let Some(c) = comment {
        out.insert("comment".into(), c.clone().into());
    }
    for (k, v) in stray {
        out.insert(k.clone(), v.clone().into());
    }
    for (name, keys) in [
        ("Unit", unit.as_ref()),
        (own_section(ext), Some(own)),
        ("Install", install.as_ref()),
    ] {
        if let Some(keys) = keys {
            let mut section = table(keys);
            if name == "Path" {
                // A .path unit without a trigger is refused.
                section.insert("PathExists".into(), "/x".into());
            }
            out.insert(name.into(), section.into());
        }
    }
    out
}

fn document(units: Vec<(String, toml::Table)>) -> String {
    let all: toml::Table = units
        .into_iter()
        .map(|(name, t)| (name, t.into()))
        .collect();
    toml::to_string(&toml::Table::from_iter([("units".to_owned(), all.into())])).expect("TOML")
}

fn file_name(unit: &Unit) -> String {
    format!("{}.{}", unit.0, unit.1)
}

fn plant(fault: Fault, ext: &str, unit: &mut toml::Table) {
    let own = own_section(ext);
    let nested: toml::Value = toml::Table::from_iter([("a".to_owned(), "b".into())]).into();
    let mut directive = |v: toml::Value| {
        let section = unit
            .get_mut(own)
            .and_then(toml::Value::as_table_mut)
            .expect("own section");
        section.insert("Planted".into(), v);
    };
    match fault {
        Fault::Float => directive(1.25.into()),
        Fault::NestedTable => directive(nested),
        Fault::IntegerInList => directive(toml::Value::Array(vec!["a".into(), 7.into()])),
        Fault::UnknownSection => drop(unit.insert("X-Custom".into(), nested)),
        Fault::LowercaseSection => drop(unit.insert("unit".into(), nested)),
        Fault::ForeignSection => drop(unit.insert("Mount".into(), nested)),
        Fault::StrayTable => drop(unit.insert("xtable".into(), nested)),
        Fault::StrayNumber => drop(unit.insert("xnumber".into(), 3.into())),
    }
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn rust_matches_python_oracle(units in prop::collection::vec(unit(), 0..4)) {
        let doc = document(units.iter().map(|u| (file_name(u), unit_table(u))).collect());
        let rust = render_units(&doc).expect("valid document renders");
        prop_assert_eq!(rust, python_render(&doc), "document:\n{}", doc);
    }

    #[test]
    fn a_value_outside_the_schema_is_refused_by_unit_name(unit in unit(), fault in prop::sample::select(FAULTS.to_vec())) {
        let mut faulty = unit_table(&unit);
        plant(fault, unit.1, &mut faulty);
        let doc = document(vec![(file_name(&unit), faulty)]);
        match render_units(&doc) {
            Err(UnitGenError::Schema(e)) => prop_assert_eq!(e.unit, file_name(&unit)),
            other => prop_assert!(false, "{:?} rendered as {:?} from:\n{}", fault, other, doc),
        }
    }
}

#[test]
fn oracle_renders_a_known_document() {
    let doc = r##"[units."a.service"]
comment = "# hi"
[units."a.service".Install]
WantedBy = "multi-user.target"
[units."a.service".Service]
ExecStart = "/bin/true"
Environment = ["A=1", "B="]
"Environment#2" = "C=3"
comment_1 = "# note"
Remain = true
Count = 3
[units."empty.timer"]
"##;
    let want = "# hi\n\n[Service]\nExecStart=/bin/true\nEnvironment=A=1\nEnvironment=B=\nEnvironment=C=3\n# note\nRemain=yes\nCount=3\n\n[Install]\nWantedBy=multi-user.target\n";
    let want = BTreeMap::from([("a.service".to_string(), want.to_string())]);
    for doc in [doc.to_string(), doc.replace('\n', "\r\n")] {
        assert_eq!(render_units(&doc).unwrap(), want);
        assert_eq!(python_render(&doc), want);
    }
    let skipped = doc
        .replace("\"B=\"]", "\"B=\", 7]")
        .replace("Count", "Skip = 1.5\nCount");
    assert_eq!(
        python_render(&skipped),
        want,
        "a value no directive can hold is left out"
    );
    assert!(
        render_units(&skipped).is_err(),
        "and the compiled generator refuses it"
    );
    assert!(python_render("[other]\nx = 1\n").is_empty());
    assert!(python_try("[units\n")
        .unwrap_err()
        .contains("TOMLDecodeError"));
}

/// The rollback renderer writes the shipped units byte for byte as this generator does.
#[test]
fn from_test_the_python_rollback_renders_every_shipped_unit_alike() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let ssot = std::fs::read_to_string(root.join("usr/share/mios/mios.toml")).unwrap();
    let out = tempfile::tempdir().unwrap();
    let done = Command::new("python3")
        .arg(root.join("tools/mios-unit-ref.py"))
        .args(["render", "--root"])
        .arg(&root)
        .arg("--out")
        .arg(out.path())
        .output()
        .unwrap();
    assert!(
        done.status.success(),
        "{}",
        String::from_utf8_lossy(&done.stderr)
    );
    let units = project_units(&ssot).unwrap();
    assert!(units.len() > 250, "{}", units.len());
    for (name, body) in &units {
        let python = std::fs::read_to_string(out.path().join(name)).unwrap_or_default();
        assert_eq!(python, *body, "{name}");
    }
}
