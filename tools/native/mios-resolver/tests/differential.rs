// AI-hint: Proptest differential gate: random valid mios.toml documents must resolve to the same MIOS_* set under mios-resolver, mios_toml.py and userenv.sh.
// AI-related: usr/lib/mios/userenv.sh, usr/lib/mios/mios_toml.py, automation/98-drift-checks.sh

use proptest::prelude::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    process::Command,
};

/// Layer plumbing and the shell-only listen address are not resolved values.
const IGNORE: &[&str] = &[
    "MIOS_PYTHON_BIN",
    "MIOS_TOML_RESOLVED",
    "MIOS_PG_BIND_ADDR",
    "MIOS_CONFIG_DIR",
    "MIOS_ROOT",
    "MIOS_TOML_ROOT",
    "MIOS_VENDOR_TOML",
    "MIOS_HOST_TOML",
    "MIOS_USER_TOML",
    "MIOS_VENDOR_TOML_D",
    "MIOS_HOST_TOML_D",
    "MIOS_USER_TOML_D",
    "MIOS_RESOLVER_NATIVE",
];
const DUMP: &str = "import mios_toml, sys; mios_toml.clear_cache()
sys.stdout.write(''.join(f'{k}={v}\\0' for k, v in mios_toml.emit_exports().items()))";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap()
}

/// One line for every MIOS_* value on which the three resolvers differ. `python` runs after mios_toml.py loads.
fn disagreement(doc: &str, python: &str) -> String {
    let (root, dir) = (repo_root(), tempfile::tempdir().unwrap());
    let at = |name: &str| dir.path().join(name);
    std::fs::write(at("mios.toml"), doc).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_mios-resolver"), at("mios-resolver")).unwrap();
    let said = |program: &str, args: &[&str]| {
        let mut run = Command::new(program);
        for (name, _) in
            std::env::vars_os().filter(|(name, _)| name.to_string_lossy().starts_with("MIOS_"))
        {
            run.env_remove(name);
        }
        for tier in ["HOST", "USER"] {
            run.env(format!("MIOS_{tier}_TOML"), at("absent.toml"));
        }
        for tier in ["VENDOR", "HOST", "USER"] {
            run.env(format!("MIOS_{tier}_TOML_D"), at("absent.d"));
        }
        let path = std::env::var("PATH").unwrap();
        run.args(args)
            .current_dir(dir.path())
            .env("MIOS_VENDOR_TOML", at("mios.toml"));
        run.env("MIOS_CONFIG_DIR", dir.path())
            .env("MIOS_ROOT", &root)
            .env("MIOS_TOML_ROOT", &root);
        run.env("PYTHONPATH", root.join("usr/lib/mios"))
            .env("PYTHONDONTWRITEBYTECODE", "1");
        match program {
            "python3" => run.env("MIOS_RESOLVER_NATIVE", "0"),
            _ => run.env("PATH", format!("{}:{path}", dir.path().display())),
        };
        let done = run.output().unwrap();
        assert!(
            done.status.success(),
            "{program}: {}",
            String::from_utf8_lossy(&done.stderr)
        );
        String::from_utf8(done.stdout).unwrap()
    };
    let kept = |all: BTreeMap<String, String>| -> BTreeMap<String, String> {
        let wanted = |name: &str, value: &str| {
            name.starts_with("MIOS_") && !IGNORE.contains(&name) && !value.is_empty()
        };
        all.into_iter()
            .filter(|(name, value)| wanted(name, value))
            .collect()
    };
    let pairs = |text: &str| {
        kept(
            text.split('\0')
                .filter_map(|p| p.split_once('='))
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        )
    };
    let native: serde_json::Value =
        serde_json::from_str(&said("mios-resolver", &["--emit=json"])).unwrap();
    let source = format!(
        "source {}/usr/lib/mios/userenv.sh >/dev/null && env -0",
        root.display()
    );
    let sets = [
        (
            "mios-resolver",
            kept(serde_json::from_value(native["exports"].clone()).unwrap()),
        ),
        (
            "mios_toml.py",
            pairs(&said("python3", &["-c", &format!("{python}\n{DUMP}")])),
        ),
        ("userenv.sh", pairs(&said("bash", &["-c", &source]))),
    ];
    assert!(!sets[0].1.is_empty(), "mios-resolver exports nothing");
    let names: BTreeSet<&String> = sets.iter().flat_map(|(_, set)| set.keys()).collect();
    let differ = names.into_iter().filter(|name| {
        sets.iter()
            .any(|(_, set)| set.get(*name) != sets[0].1.get(*name))
    });
    differ
        .map(|name| {
            format!(
                "{name}: {:?}\n",
                sets.each_ref().map(|(by, set)| (*by, set.get(name)))
            )
        })
        .collect()
}

fn port() -> impl Strategy<Value = i64> {
    prop_oneof![Just(53i64), Just(1i64), Just(65535i64), 1i64..65536]
}
fn word() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9]{0,7}"
}
fn hex() -> impl Strategy<Value = String> {
    "#[0-9a-f]{6}"
}
fn text() -> impl Strategy<Value = String> {
    prop_oneof![Just(String::new()), "[A-Za-z0-9 ._/:-]{1,16}"]
}

fn document() -> impl Strategy<Value = String> {
    let ports = (
        0i64..4,
        proptest::collection::btree_map(word(), port(), 0..4),
    )
        .prop_map(|(id, m)| {
            let mut s = format!("[ports]\nstack_id = {id}\n");
            for (k, v) in m.iter().filter(|(k, _)| *k != "stack_id") {
                s += &format!("{k} = {v}\n");
            }
            s
        });
    let colors = proptest::collection::btree_map(word(), hex(), 0..4).prop_map(|m| {
        m.iter().fold("[colors]\n".to_string(), |s, (k, v)| {
            s + &format!("{k} = \"{v}\"\n")
        })
    });
    // Table order and short-vs-long engine spellings (MIOS_VLLM_* / MIOS_AI_VLLM_*) both vary.
    let engines = (
        proptest::option::of((text(), any::<bool>(), 0.1f64..1.0)),
        proptest::option::of((text(), 1i64..100000)),
    )
        .prop_map(|(v, g)| {
            let mut s = String::new();
            if let Some((name, flag, util)) = v {
                s += &format!("[ai.vllm]\nserved_name = \"{name}\"\nprefix_caching = {flag}\ngpu_util = {util:.2}\n");
            }
            if let Some((name, len)) = g {
                s += &format!("[ai.sglang]\nserved_name = \"{name}\"\nmax_model_len = {len}\n");
            }
            s
        });
    let sidecars = proptest::collection::btree_map(word(), (word(), word()), 0..3).prop_map(|m| {
        m.iter()
            .fold("[image.sidecars]\n".to_string(), |s, (k, (n, t))| {
                s + &format!("{k} = \"{n}:{t}\"\n")
            })
    });
    let env = proptest::collection::btree_map("MIOS_X[A-Z0-9_]{1,8}", text(), 0..4).prop_map(|m| {
        m.iter().fold("[env]\n".to_string(), |s, (k, v)| {
            s + &format!("{k} = \"{v}\"\n")
        })
    });
    (ports, colors, engines, sidecars, env).prop_map(|(a, b, c, d, e)| [a, b, c, d, e].join("\n"))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(std::env::var("MIOS_DIFF_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(24)))]
    #[test]
    fn differential_three_resolvers_agree(doc in document()) {
        let report = disagreement(&doc, "");
        prop_assert!(report.is_empty(), "resolvers disagree:\n{report}");
    }
}

#[test]
fn differential_reports_a_planted_divergence() {
    let doc = "[env]\nMIOS_XPLANT = \"a\"\n";
    assert_eq!(disagreement(doc, ""), "");
    let plant = "import mios_toml as m; real = m.emit_exports; m.emit_exports = lambda: {**real(), 'MIOS_XPLANT': 'b'}";
    let report = disagreement(doc, plant);
    assert!(
        report.starts_with("MIOS_XPLANT: ") && report.lines().count() == 1,
        "{report}"
    );
}

/// What the three resolvers gave for this document when they were compared with the former Python oracle.
#[test]
fn differential_recorded_document() {
    let doc = concat!(
        "[ports]\nstack_id = 2\nssh = 22\nqa = 9100\n[colors]\nbg = \"#0a0b0c\"\n",
        "[ai.sglang]\nserved_name = \"s\"\nmax_model_len = 4096\n",
        "[ai.vllm]\nserved_name = \"v w\"\nprefix_caching = true\ngpu_util = 0.50\n",
        "[image.sidecars]\nweb-ui = \"web:t\"\n[env]\nMIOS_XA = \"it's ${HOME}\"\nMIOS_XE = \"\"\n",
    );
    assert_eq!(disagreement(doc, ""), "");
}
