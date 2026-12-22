// AI-hint: Check that the [units] projection's debt register is real, sorted and shrinking, and that the unit generator finds no drift.
// AI-related: usr/share/mios/mios.toml, tools/native/mios-unit-gen/src/main.rs, tests/drift-gate-negatives.sh
use super::support::{at, repr, ssot, Check, Ctx};
use std::collections::BTreeSet;
use std::path::{absolute, Path, PathBuf};
use std::process::Command;
use toml::Value;

pub const CHECKS: &[super::Named] = &[("unit-projection", unit_projection)];
pub const TOOLS: &[super::Tool] = &[];

const UNIT_DIR: &str = "usr/lib/systemd/system";

/// `[unit_projection].drift`, in declaration order.
fn register(data: &Value) -> Result<Vec<String>, String> {
    let Some(drift) = at(data, "unit_projection.drift") else {
        return Ok(Vec::new());
    };
    let entries = drift
        .as_array()
        .ok_or("[unit_projection].drift is not a list")?;
    let names = entries
        .iter()
        .map(|v| v.as_str().map_or_else(|| repr(v), |s| s.trim().to_owned()));
    Ok(names.filter(|n| !n.is_empty()).collect())
}

/// Whether the unit directory holds `name`, as a file or a link, without passing through a linked
/// directory.
fn ships(root: &Path, name: &str) -> bool {
    let dir = root.join(UNIT_DIR);
    let file = dir.join(name);
    let mut parents = file.ancestors().skip(1).take_while(|p| *p != dir);
    !file.is_dir() && file.symlink_metadata().is_ok() && !parents.any(Path::is_symlink)
}

/// Everything about the register that can be checked without rendering.
fn hygiene(
    data: &Value,
    root: &Path,
    units: &BTreeSet<&str>,
    reg: &[String],
    ceiling: Option<i64>,
) -> Vec<String> {
    if units.is_empty() {
        return vec!["[units.*] declares no units at all -- the projection gate would pass vacuously over an empty set".into()];
    }
    let Some(table) = data.get("unit_projection") else {
        return vec!["[unit_projection] is absent -- the [units] projection has no debt register, so nothing bounds how far the declarations may drift".into()];
    };
    let mut found = Vec::new();
    if table.get("drift").is_none() {
        found.push("[unit_projection] declares no `drift` key -- an implied empty register is indistinguishable from a forgotten one".into());
    }

    let mut names = BTreeSet::new();
    let dupes: BTreeSet<&str> = reg
        .iter()
        .map(String::as_str)
        .filter(|n| !names.insert(*n))
        .collect();
    if !dupes.is_empty() {
        let dupes: Vec<_> = dupes.into_iter().collect();
        found.push(format!(
            "[unit_projection].drift lists a unit twice: {}",
            dupes.join(", ")
        ));
    }
    if !reg.is_sorted() {
        found.push("[unit_projection].drift is not sorted -- an unsorted register hides an addition inside a reordering".into());
    }
    for name in names {
        if !units.contains(name) {
            found.push(format!("[unit_projection].drift names '{name}', which [units.*] does not declare -- a unit outside the projection cannot drift from it"));
        } else if !ships(root, name) {
            found.push(format!(
                "[unit_projection].drift names '{name}', which the tree does not ship"
            ));
        }
    }

    let held = reg.len() as i64;
    match ceiling {
        None => found.push("[unit_projection].max_drift is unset -- without a ceiling the register can absorb new drift as fast as it is created".into()),
        Some(max) if held > max => found.push(format!("[unit_projection].drift holds {held} entries, over the ratchet ceiling max_drift = {max}. The ceiling only comes DOWN: fix the declaration instead of raising it")),
        Some(max) if held < max => found.push(format!("[unit_projection].drift holds {held} entries but max_drift is still {max} -- lower the ceiling to {held} so the ground gained is held")),
        Some(_) => {}
    }
    found
}

fn executable(path: &Path) -> bool {
    #[cfg(unix)]
    let runs = |m: std::fs::Metadata| {
        std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o111 != 0
    };
    #[cfg(not(unix))]
    let runs = |_| true;
    path.is_file() && path.metadata().is_ok_and(runs)
}

/// The unit generator, built once if cargo is there: a fresh checkout has none, and without it the
/// rendering comparison would not run.
fn generator(root: &Path) -> Result<Option<PathBuf>, String> {
    let file = format!("mios-unit-gen{}", std::env::consts::EXE_SUFFIX);
    if let Some(dir) = std::env::var_os("MIOS_NATIVE_BIN_DIR").filter(|d| !d.is_empty()) {
        let path = Path::new(&dir).join(file);
        return if executable(&path) {
            Ok(Some(path))
        } else {
            Err(format!(
                "configured unit generator is missing or not executable: {}",
                path.display()
            ))
        };
    }
    let native = root.join("tools/native");
    let built = || {
        ["release", "debug"]
            .map(|profile| native.join("target").join(profile).join(&file))
            .into_iter()
            .find(|p| executable(p))
    };
    Ok(built().or_else(|| {
        // A build that fails leaves no generator, which the caller reports.
        let _ = Command::new("cargo")
            .args(["build", "--manifest-path"])
            .arg(native.join("Cargo.toml"))
            .args(["-p", "mios-unit-gen"])
            .output();
        built()
    }))
}

/// What the generator's own comparison reports, for system and session units.
fn rendering(generator: &Path, root: &Path) -> Vec<String> {
    let root = absolute(root).unwrap_or_else(|_| root.to_owned());
    let (mut ok, mut lines) = (true, Vec::new());
    for extra in ["", "--user"] {
        let run = Command::new(generator)
            .args(["--check", "--root"])
            .arg(&root)
            .args(Some(extra).filter(|e| !e.is_empty()))
            .env("MIOS_ROOT", &root)
            .output();
        let out = match run {
            Ok(out) => out,
            Err(e) => return vec![format!("mios-unit-gen --check {extra} could not run: {e}")],
        };
        let before = lines.len();
        for stream in [&out.stdout, &out.stderr] {
            let text = String::from_utf8_lossy(stream);
            let said = text.lines().map(str::trim).filter(|l| !l.is_empty());
            lines.extend(said.map(str::to_owned));
        }
        if !out.status.success() {
            ok = false;
            if lines.len() == before {
                lines.push(format!(
                    "mios-unit-gen --check {extra} failed without a message: {}",
                    out.status
                ));
            }
        }
    }
    if ok {
        Vec::new()
    } else {
        lines
    }
}

fn unit_projection(ctx: &Ctx) -> Check {
    match project(&ctx.root) {
        Ok(check) => check,
        Err(why) => Check::cannot_run(why),
    }
}

fn project(root: &Path) -> Result<Check, String> {
    let data = ssot(root).map_err(|e| format!("cannot read {e}"))?;
    // A table under [units] is a unit; a string there is another name for one.
    let table = data.get("units").and_then(Value::as_table);
    let entries = || table.into_iter().flatten();
    let units: BTreeSet<&str> = entries()
        .filter(|(_, v)| v.is_table())
        .map(|(k, _)| k.as_str())
        .collect();
    let aliases = entries().filter(|(_, v)| v.is_str()).count();
    let reg = register(&data)?;
    let ceiling = at(&data, "unit_projection.max_drift")
        .and_then(|v| v.as_integer().or(v.as_bool().map(i64::from)));

    let mut findings = hygiene(&data, root, &units, &reg, ceiling);
    let note = if let Some(generator) = generator(root)? {
        findings.extend(rendering(&generator, root));
        "mios-unit-gen --check agrees"
    } else {
        if std::env::var("MIOS_DRIFT_REQUIRE_TOOLS").is_ok_and(|v| v == "1") {
            findings.push("no built mios-unit-gen, so the rendering half did not run and a drifting unit dropped from the register would pass (MIOS_DRIFT_REQUIRE_TOOLS=1). Build it: cd tools/native && cargo build -p mios-unit-gen".into());
        }
        "NOT rendering-checked here: no mios-unit-gen and no cargo to build one. tools/native/mios-unit-gen/tests/projection.rs is the authority and CI runs it"
    };
    let summary = format!(
        "{} unit(s) declared in [units.*] (plus {aliases} name aliases sharing the table), {} registered as drifted (ceiling {}). {note}.",
        units.len(),
        reg.len(),
        ceiling.map_or("None".into(), |c| c.to_string()),
    );
    Ok(Check::of(findings, summary))
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    /// A tree shipping a.service, with `script` standing in for the built generator.
    fn run(toml: &str, script: &str) -> Check {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for dir in [UNIT_DIR, "usr/share/mios", "tools/native/target/release"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join(UNIT_DIR).join("a.service"), "").unwrap();
        // `l` leads back to the unit directory; the tree does not ship what is only behind it.
        std::os::unix::fs::symlink(".", root.join(UNIT_DIR).join("l")).unwrap();
        std::fs::write(root.join("usr/share/mios/mios.toml"), toml).unwrap();
        // Written by a child: a script this process held open for writing may be busy when run.
        let made = Command::new("sh")
            .args([
                "-c",
                "printf '#!/bin/sh\\n%s\\n' \"$1\" >\"$2\" && chmod +x \"$2\"",
                "sh",
                script,
            ])
            .arg(root.join("tools/native/target/release/mios-unit-gen"))
            .status();
        assert!(made.unwrap().success());
        unit_projection(&Ctx {
            root: root.to_owned(),
            args: Vec::new(),
        })
    }

    const CLEAN: &str = "[units]\nalias = 'a.service'\n[units.'a.service'.Service]\nType = 'simple'\n[unit_projection]\nmax_drift = 0\ndrift = []\n";

    #[test]
    fn a_drained_register_the_generator_agrees_with_is_clean() {
        let check = run(CLEAN, "exit 0");
        assert_eq!(check.findings, [""; 0]);
        assert_eq!(check.summary, "1 unit(s) declared in [units.*] (plus 1 name aliases sharing the table), 0 registered as drifted (ceiling 0). mios-unit-gen --check agrees.");
    }

    #[test]
    fn a_padded_unsorted_register_over_its_ceiling_is_reported() {
        let toml = CLEAN.replace("drift = []", "drift = ['b', 'a.service', 'b']");
        assert_eq!(
            run(&toml, "exit 0").findings,
            [
                "[unit_projection].drift lists a unit twice: b",
                "[unit_projection].drift is not sorted -- an unsorted register hides an addition inside a reordering",
                "[unit_projection].drift names 'b', which [units.*] does not declare -- a unit outside the projection cannot drift from it",
                "[unit_projection].drift holds 3 entries, over the ratchet ceiling max_drift = 0. The ceiling only comes DOWN: fix the declaration instead of raising it",
            ]
        );
    }

    #[test]
    fn each_gap_in_the_register_is_reported() {
        let unshipped = CLEAN.replace("drift = []", "drift = ['l/a.service', 'x']")
            + "[units.x.Unit]\n[units.'l/a.service'.Unit]\n";
        for (toml, text) in [
            (
                CLEAN.replace("[units.'a.service'.Service]", "[other]"),
                "declares no units at all",
            ),
            (
                CLEAN.replace("[unit_projection]", "[other]"),
                "[unit_projection] is absent",
            ),
            (CLEAN.replace("drift = []", ""), "declares no `drift` key"),
            (CLEAN.replace("max_drift = 0", ""), "max_drift is unset"),
            (
                CLEAN.replace("= 0", "= 2"),
                "still 2 -- lower the ceiling to 0",
            ),
            (
                unshipped.replace("= 0", "= 2"),
                "names 'x', which the tree does not ship",
            ),
            (
                unshipped.replace("= 0", "= 2"),
                "names 'l/a.service', which the tree does not ship",
            ),
        ] {
            let found = run(&toml, "exit 0").findings;
            assert!(found.iter().any(|f| f.contains(text)), "{text}: {found:?}");
        }
    }

    #[test]
    fn session_unit_drift_is_relayed_and_a_silent_failure_is_not_clean() {
        let drift = r#"[ "$4" != --user ] || { echo "  DRIFTED  x.service" >&2; exit 1; }"#;
        assert_eq!(run(CLEAN, drift).findings, ["DRIFTED  x.service"]);
        assert_eq!(run(CLEAN, "exit 3").findings.len(), 2);
    }

    #[test]
    fn a_register_that_is_no_list_cannot_be_checked() {
        let check = run(&CLEAN.replace("drift = []", "drift = 0"), "exit 0");
        assert!(check.cannot_run.is_some());
    }
}
