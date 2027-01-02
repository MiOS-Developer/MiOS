// AI-hint: proptest suite: random [units.*] documents must render to the lines their keys spell out; values outside the typed schema are refused.
// AI-related: tools/native/mios-unit-gen/src/lib.rs
//! Set `PROPTEST_CASES` to raise N (default 256).
#![allow(clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeMap;

use mios_unit_gen::{render_units, UnitGenError};
use proptest::prelude::*;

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
    // No `$`: placeholders have their own tests.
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

/// What the typed schema refuses: the renderer must not ship a unit that silently lost a directive.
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

fn prose(text: &str) -> String {
    format!("{}\n", text.strip_suffix('\n').unwrap_or(text))
}

/// The unit file these keys spell out: `[Unit]`, the type's own section, then `[Install]`.
fn written(unit: &Unit) -> String {
    let unit_keys = unit_table(unit);
    let comment = |table: &toml::Table| Some(prose(table.get("comment")?.as_str()?));
    let mut out = comment(&unit_keys).unwrap_or_default();
    for section in ["Unit", own_section(unit.1), "Install"] {
        let Some(table) = unit_keys.get(section).and_then(toml::Value::as_table) else {
            continue;
        };
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out += &comment(table).unwrap_or_default();
        out += &format!("[{section}]\n");
        for (key, value) in table.iter().filter(|(key, _)| *key != "comment") {
            // `Key#2` is a second `Key`.
            let key = match key.split_once('#') {
                Some((name, n)) if n.bytes().all(|b| b.is_ascii_digit()) => name,
                _ => key,
            };
            out += &match value {
                toml::Value::String(text) if key.starts_with("comment") => prose(text),
                toml::Value::String(text) => format!("{key}={text}\n"),
                toml::Value::Boolean(on) => format!("{key}={}\n", if *on { "yes" } else { "no" }),
                toml::Value::Array(all) => {
                    let lines = all
                        .iter()
                        .map(|v| format!("{key}={}\n", v.as_str().unwrap()));
                    lines.collect()
                }
                number => format!("{key}={number}\n"),
            };
        }
    }
    out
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
    fn a_unit_renders_to_the_lines_its_keys_spell_out(units in prop::collection::vec(unit(), 0..4)) {
        let doc = document(units.iter().map(|u| (file_name(u), unit_table(u))).collect());
        // Of two units with one name the document keeps the last.
        let wanted: BTreeMap<_, _> = units.iter().map(|u| (file_name(u), written(u))).collect();
        prop_assert_eq!(render_units(&doc).expect("valid document renders"), wanted, "document:\n{}", doc);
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

/// Recorded from the Python renderer that this generator was once compared with.
#[test]
fn a_known_document_renders_as_recorded() {
    let doc = r##"[units."a.service"]
comment = "# hi"
note = "left out"
[units."a.service".Install]
WantedBy = "multi-user.target"
[units."a.service".Service]
ExecStart = "/bin/true"
Environment = ["A=1", "B="]
"Environment#2" = "C=3"
"Odd#x" = ""
comment_1 = "# note"
Remain = true
Count = 3
Skipped = []
[units."a.service".Unit]
comment = "# two\n# lines\n"
Description = "\u4e2d"
[units."empty.timer"]
"##;
    let want = "# hi\n\n# two\n# lines\n[Unit]\nDescription=\u{4e2d}\n\n[Service]\nExecStart=/bin/true\nEnvironment=A=1\nEnvironment=B=\nEnvironment=C=3\nOdd#x=\n# note\nRemain=yes\nCount=3\n\n[Install]\nWantedBy=multi-user.target\n";
    let want = BTreeMap::from([("a.service".to_string(), want.to_string())]);
    for doc in [doc.to_string(), doc.replace('\n', "\r\n")] {
        assert_eq!(render_units(&doc).unwrap(), want);
    }
    assert!(render_units("[other]\nx = 1\n").unwrap().is_empty());
    assert!(render_units("[units\n").is_err());
}
