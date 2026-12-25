// AI-hint: Build steps for the source tools and the Justfile.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_build_step.rs, Justfile, usr/share/mios/mios.toml [testing.rust_coverage]
use super::Step;
use crate::support::{write_changed, Outcome};
use std::{path::Path, process::Command};
use toml_edit::{DocumentMut, Item, TableLike, Value};

pub const STEPS: &[Step] = &[("rust-coverage", |args| {
    let ratchet = args.first().is_some_and(|mode| mode == "ratchet");
    match coverage(Path::new("usr/share/mios/mios.toml"), ratchet) {
        Ok(passed) => i32::from(!passed),
        Err(error) => {
            eprintln!("gate-rust: {error}");
            1
        }
    }
})];

/// Measures every crate of [testing.rust_coverage] against its floor; a passed ratchet raises the floors.
fn coverage(settings: &Path, ratchet: bool) -> Outcome<bool> {
    let mut doc: DocumentMut = std::fs::read_to_string(settings)?.parse()?;
    let mut crates: Option<&mut Item> = Some(doc.as_item_mut());
    for key in ["testing", "rust_coverage", "crates"] {
        crates = crates.and_then(|item| item.get_mut(key));
    }
    let crates = crates
        .and_then(Item::as_table_like_mut)
        .ok_or("[testing.rust_coverage.crates] is not set")?;
    let mut passed = true;
    for (name, entry) in crates.iter_mut() {
        let entry = entry
            .as_table_like_mut()
            .ok_or(format!("crate {name} is not a table"))?;
        let got = measured(&name, entry)?;
        let floor = entry.get_mut("floor").and_then(Item::as_value_mut);
        let floor = floor.ok_or(format!("crate {name} has no floor"))?;
        let least = floor
            .as_float()
            .or(floor.as_integer().map(|whole| whole as f64));
        let least = least.ok_or(format!("the floor of {name} is not a number"))?;
        println!("gate-rust: {name} lines {got:.1}% (floor {least:.1}%)");
        let new = (got * 10.0).trunc() / 10.0;
        if got + 1e-9 < least {
            println!("gate-rust: FAIL {name} fell below its floor");
            passed = false;
        } else if new > least {
            let decor = floor.decor().clone();
            *floor = Value::from(new);
            *floor.decor_mut() = decor;
        }
    }
    if ratchet && passed {
        write_changed(settings, &doc.to_string())?;
    }
    Ok(passed)
}

/// The line coverage of one crate, in percent.
fn measured(name: &str, entry: &dyn TableLike) -> Outcome<f64> {
    let text = |key: &str| {
        let value = entry.get(key).and_then(Item::as_str);
        value.ok_or(format!("crate {name} has no {key}"))
    };
    let mut cargo = Command::new("cargo");
    cargo.args([
        "llvm-cov",
        "--summary-only",
        "--json",
        "-p",
        text("package")?,
    ]);
    let done = cargo.current_dir(text("workspace")?).output()?;
    if !done.status.success() {
        let said = String::from_utf8_lossy(&done.stderr);
        let start = said.char_indices().rev().nth(799).map_or(0, |(at, _)| at);
        return Err(format!("cargo llvm-cov failed for {name}:\n{}", &said[start..]).into());
    }
    let report: serde_json::Value = serde_json::from_slice(&done.stdout)?;
    let percent = report
        .pointer("/data/0/totals/lines/percent")
        .and_then(|value| value.as_f64());
    Ok(percent.ok_or(format!(
        "cargo llvm-cov reported no line coverage for {name}"
    ))?)
}
