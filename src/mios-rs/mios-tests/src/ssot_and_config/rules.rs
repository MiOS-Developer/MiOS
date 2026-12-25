// AI-hint: Tests of what the settings file must and must not hold, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;
use std::collections::BTreeSet;

fn words(value: &toml::Value) -> BTreeSet<&str> {
    let list = value.as_array().into_iter().flatten();
    list.filter_map(toml::Value::as_str).collect()
}

/// What is wrong with a [metal.l1] table.
fn l1_problems(l1: &toml::Table) -> Vec<&'static str> {
    let of = |key: &str| l1.get(key).map(words).unwrap_or_default();
    let one = |key: &str| l1.get(key).and_then(toml::Value::as_str).unwrap_or("");
    let contracts = [
        "domains-from-ssot",
        "early-vfio-by-class-selector",
        "wg-ipkvm-admin-plane",
    ];
    let mut table = settings().get(one("class_selectors").split('.').next().unwrap());
    for part in one("class_selectors").split('.').skip(1) {
        table = table.and_then(|table| table.get(part));
    }
    [
        (
            of("flavours") == BTreeSet::from(["field", "metal"]),
            "flavours",
        ),
        (of("flavours").contains(one("default")), "default"),
        (of("contracts").is_superset(&contracts.into()), "contracts"),
        (table.is_some(), "class_selectors"),
    ]
    .into_iter()
    .filter_map(|(good, name)| (!good).then_some(name))
    .collect()
}

/// The old variable names that still follow a canonical one.
fn old_names() -> BTreeSet<&'static str> {
    let rows = text("usr/share/mios/reference/value-aliases.tsv").lines();
    rows.filter(|row| !row.starts_with('#'))
        .filter_map(|row| match row.split('\t').collect::<Vec<_>>()[..] {
            [_, old, "derive", ..] => Some(old),
            _ => None,
        })
        .collect()
}

/// How each language reads one variable straight from the environment.
const PYTHON: &str = r#"os\.(?:environ(?:\.get\(|\[)|getenv\()\s*['"](MIOS_\w+)['"]"#;
const RUST: &str = r#"\b(?:env|var|var_os|setting)\(\s*"(MIOS_\w+)""#;

/// The old names that these texts read raw.
fn raw_reads<'a>(call: &str, sources: impl IntoIterator<Item = &'a str>) -> BTreeSet<&'a str> {
    let (call, old) = (regex::Regex::new(call).unwrap(), old_names());
    let sources = sources.into_iter();
    sources
        .flat_map(|source| call.captures_iter(source))
        .map(|found| found.get(1).unwrap().as_str())
        .filter(|name| old.contains(name))
        .collect()
}

const CASES: &[Case] = &[
    ("mios-new dates a file from MIOS_NEW_DATE", || {
        let dir = tempfile::tempdir()?;
        for (date, other) in [("2026-07-17", "2031-02-03"), ("2031-02-03", "2026-07-17")] {
            let out = dir.path().join(date);
            miosd("mios-new")
                .args(["--out", out.to_str().unwrap(), "adr", "0012-sample-test"])
                .env("MIOS_NEW_DATE", date)
                .ok()?;
            let made = std::fs::read_to_string(out)?;
            has(&made, &[date])?;
            lacks(&made, &[other])?;
        }
        Ok(())
    }),
    ("the resolver is compared on at least 256 documents", || {
        let cases = setting(&["tests", "difftest", "cases"]).as_integer();
        assert!(cases >= Some(256), "{cases:?}");
        Ok(())
    }),
    ("an old variable name that is still read is guarded", || {
        let guard = |key| words(setting(&["env_alias_guard", key]));
        let (roots, blocked) = (guard("scan_roots"), guard("blocked_aliases"));
        assert!(!roots.is_empty() && blocked.is_subset(&old_names()));
        let mut scripts = files(&format!("^({})/", Vec::from_iter(roots).join("|")));
        // Links to a program that is only built into the image lead nowhere here.
        scripts.retain(|path| repo().join(path).is_file());
        scripts.retain(|path| {
            let first = text(path).lines().next().unwrap_or("");
            path.ends_with(".py") || (first.starts_with("#!") && first.contains("python"))
        });
        assert!(!scripts.is_empty());
        let mut read = raw_reads(PYTHON, scripts.into_iter().map(text));
        let new: Vec<_> = read.difference(&blocked).collect();
        assert!(new.is_empty(), "read raw but not guarded: {new:?}");
        // Some readers are Rust programs now; their names stay guarded too.
        let programs = files(r"^(src/mios-rs|tools/native)/.*/src/.*\.rs$");
        read.extend(raw_reads(RUST, programs.into_iter().map(text)));
        let stale: Vec<_> = blocked.difference(&read).collect();
        assert!(stale.is_empty(), "guarded but read nowhere: {stale:?}");

        // The canonical name is no old name.
        let planted = "os.environ['MIOS_PG_USER']\nos.environ.get('MIOS_PGVECTOR_USER')\n";
        assert_eq!(raw_reads(PYTHON, [planted]), ["MIOS_PG_USER"].into());
        let planted = "env(\"MIOS_PG_USER\") env(\"MIOS_PGVECTOR_USER\")";
        assert_eq!(raw_reads(RUST, [planted]), ["MIOS_PG_USER"].into());
        Ok(())
    }),
    ("roles are split between Blade and guest", || {
        for shape in [
            "universal-per-Blade",
            "singleton-across-Blades",
            "guest-plane",
        ] {
            assert!(setting(&["blade", "role_shapes", shape]).is_table());
        }
        let gate = native("mios-gate").args(["check-plane-boundary"]).ok()?;
        has(&gate, &["plane boundary: ok"])
    }),
    ("only mios-resolver loads layered settings", || {
        native("mios-gate").args(["single-layered-loader"]).ok()?;
        for user in ["mios-gen", "mios-service-core"] {
            let manifest: toml::Table = text(&format!("tools/native/{user}/Cargo.toml")).parse()?;
            assert!(
                manifest["dependencies"].get("mios-resolver").is_some(),
                "{user}"
            );
        }
        Ok(())
    }),
    ("the L1 flavours are recorded", || {
        let l1 = setting(&["metal", "l1"]).as_table().unwrap();
        assert_eq!(l1_problems(l1), [""; 0]);
        assert_eq!(l1["default"].as_str(), Some("field"));
        assert_eq!(
            l1["provision"],
            "x = {field = 'metal'}".parse::<toml::Table>()?["x"]
        );
        // The admin plane that the contracts name.
        let mesh = setting(&["management_mesh", "interface"]);
        assert_eq!(mesh.as_str(), Some("wg-ipkvm"));
        for (broken, why) in [
            ("flavours = ['field']", "flavours"),
            ("default = 'bogus'", "default"),
            ("contracts = ['domains-from-ssot']", "contracts"),
            ("class_selectors = 'metal.nope'", "class_selectors"),
        ] {
            let mut l1 = l1.clone();
            l1.extend(broken.parse::<toml::Table>()?);
            assert_eq!(l1_problems(&l1), [why]);
        }
        Ok(())
    }),
];
#[test]
fn rules() {
    table(CASES);
}
