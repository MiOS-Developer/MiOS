// AI-hint: proptest differential suite: random [units.*] documents rendered by render_units and by tools/mios-unit-oracle.py must match byte for byte.
// AI-related: tools/mios-unit-oracle.py, tools/mios-unit-ref.py
//! Set `PROPTEST_CASES` to raise N (default 256). `MIOS_UNIT_ORACLE` points at
//! an alternative oracle, used to prove a divergence is caught and shrunk.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use mios_unit_gen::{project_units, render_units};
use proptest::prelude::*;

fn oracle() -> PathBuf {
    std::env::var_os("MIOS_UNIT_ORACLE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../mios-unit-oracle.py"))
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
    child.stdin.take().unwrap().write_all(doc.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    Ok(serde_json::from_slice(&out.stdout).expect("oracle emits a JSON object"))
}

/// What the typed unit schema accepts; it refuses floats, nested tables and mixed arrays.
#[derive(Debug, Clone)]
enum Val {
    Str(String),
    Bool(bool),
    Int(i64),
    Arr(Vec<String>),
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
        2 => prop::collection::vec(text(), 0..4).prop_map(Val::Arr),
    ]
}

type Section = (&'static str, Vec<(String, Val)>);
type Unit = (String, Option<String>, Vec<(String, String)>, Vec<Section>);

fn unit() -> impl Strategy<Value = Unit> {
    let kinds = vec![("service", "Service"), ("timer", "Timer"), ("socket", "Socket")];
    ("[a-z]{1,5}", prop::sample::select(kinds)).prop_flat_map(|(name, (kind, own))| {
        let section = prop::sample::select(vec![own, "Unit", "Install"]);
        (
            Just(format!("{name}.{kind}")),
            prop::option::of(text()),
            prop::collection::vec(("[a-z]{1,3}", text()), 0..2),
            prop::collection::vec((section, prop::collection::vec((key(), val()), 0..6)), 1..5),
        )
    })
}

fn to_toml(v: &Val) -> toml::Value {
    match v {
        Val::Str(s) => s.clone().into(),
        Val::Bool(b) => (*b).into(),
        Val::Int(i) => (*i).into(),
        Val::Arr(a) => a.clone().into(),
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
            u.entry(format!("x{k}")).or_insert_with(|| v.clone().into());
        }
        for (sec, keys) in sections {
            let mut t = toml::Table::new();
            for (k, v) in keys {
                t.insert(k.clone(), to_toml(v));
            }
            u.insert(sec.to_string(), toml::Value::Table(t));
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
    let skipped = doc.replace("\"B=\"]", "\"B=\", 7]").replace("Count", "Skip = 1.5\nCount");
    assert_eq!(python_render(&skipped), want, "a value no directive can hold is left out");
    assert!(render_units(&skipped).is_err(), "and the compiled generator refuses it");
    assert!(python_render("[other]\nx = 1\n").is_empty());
    assert!(python_try("[units\n").unwrap_err().contains("TOMLDecodeError"));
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
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
    let units = project_units(&ssot).unwrap();
    assert!(units.len() > 250, "{}", units.len());
    for (name, body) in &units {
        let python = std::fs::read_to_string(out.path().join(name)).unwrap_or_default();
        assert_eq!(python, *body, "{name}");
    }
}
