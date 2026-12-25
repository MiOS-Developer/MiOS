// AI-hint: Tests the start-order check through the command line: loops and self-dependencies fail, and mios.toml itself has a start order.
// AI-related: tools/native/mios-unit-gen/src/ordering.rs, usr/share/mios/mios.toml
#![allow(clippy::unwrap_used)]
use std::path::Path;
use std::process::Command;

fn unit_gen(root: &Path, mode: &str) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_mios-unit-gen"))
        .arg(mode)
        .arg("--root")
        .arg(root)
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

/// Runs both modes on `(unit, its [Unit] lines)`: the order check, then the listing that generates every unit.
fn both(units: &[(&str, &str)]) -> [(Option<i32>, String, String); 2] {
    let dir = tempfile::tempdir().unwrap();
    let ssot = dir.path().join("usr/share/mios/mios.toml");
    std::fs::create_dir_all(ssot.parent().unwrap()).unwrap();
    let toml: String = units
        .iter()
        .map(|(name, unit)| format!("[units.\"{name}\".Unit]\n{unit}\n"))
        .collect();
    std::fs::write(ssot, toml).unwrap();
    ["--ordering", "--list"].map(|mode| unit_gen(dir.path(), mode))
}

#[test]
fn loops_and_self_dependencies_stop_the_check_and_the_generation() {
    let cycle: &[_] = &[
        ("a.service", "After = \"b.service\""),
        ("b.service", "After = \"c.service\""),
        ("c.service", "After = \"a.service\""),
    ];
    for (units, says) in [
        (cycle, ["ordering cycle: ", "a.service -> "]),
        (
            &[("a.service", "Requires = \"a.service\"")],
            ["a.service: ", "names the unit itself"],
        ),
    ] {
        let [check, list] = both(units);
        assert_eq!(check.0, Some(1), "{}", check.2);
        assert!(
            says.iter().all(|text| check.2.contains(text)),
            "{}",
            check.2
        );
        assert_ne!(list.0, Some(0), "{}", list.1);
    }
}

#[test]
fn a_clean_set_is_printed_in_start_order_and_an_unordered_requirement_is_named() {
    let [check, list] = both(&[
        ("a.service", "After = \"b.service\""),
        ("b.service", ""),
        ("c.service", "Requires = \"b.service\""),
    ]);
    assert_eq!(
        (check.0, list.0),
        (Some(0), Some(0)),
        "{}{}",
        check.2,
        list.2
    );
    assert!(
        check.1.find("b.service") < check.1.find("a.service"),
        "{}",
        check.1
    );
    assert!(check.2.contains("RACE  c.service"), "{}", check.2);
}

#[test]
fn the_shipped_units_have_a_start_order() {
    let (code, order, why) = unit_gen(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."),
        "--ordering",
    );
    assert_eq!(code, Some(0), "{why}");
    assert!(order.lines().count() > 100);
}
