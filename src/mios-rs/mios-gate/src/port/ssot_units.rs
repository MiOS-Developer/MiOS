// AI-hint: Check that the [units] projection's debt register is real, sorted and shrinking, and that the unit generator finds no drift, and that a unit shipped in two places is the same in both.
// AI-related: usr/share/mios/mios.toml, tools/native/mios-unit-gen/src/main.rs, src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs
use super::support::{at, executable, repr, ssot, Check, Ctx};
use std::collections::BTreeSet;
use std::path::{absolute, Path, PathBuf};
use std::process::Command;
use toml::Value;

pub const CHECKS: &[super::Named] = &[
    ("unit-projection", unit_projection),
    ("unit-copies", |c| {
        unit_copies(&c.root).unwrap_or_else(Check::cannot_run)
    }),
];
pub const TOOLS: &[super::Tool] = &[];

const UNIT_DIR: &str = "usr/lib/systemd/system";

/// Every unit of usr/share/mios/systemd that systemd also loads from its own folders is the same file there.
fn unit_copies(root: &Path) -> Result<Check, String> {
    const SHARED: &str = "usr/share/mios/systemd";
    let (mut folders, mut compared) = (vec![PathBuf::from(SHARED)], 0);
    let mut differ = Vec::new();
    while let Some(folder) = folders.pop() {
        let listed = match std::fs::read_dir(root.join(&folder)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            listed => listed.map_err(|e| format!("{}: {e}", folder.display()))?,
        };
        for entry in listed {
            let entry = entry.map_err(|e| format!("{}: {e}", folder.display()))?;
            let shared = folder.join(entry.file_name());
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_dir() {
                folders.push(shared);
                continue;
            }
            let name = shared.strip_prefix(SHARED).map_err(|e| e.to_string())?;
            for place in [UNIT_DIR, "usr/lib/systemd/user"] {
                let copy = Path::new(place).join(name);
                if !kind.is_file() || !root.join(&copy).is_file() {
                    continue;
                }
                let read = |path: &Path| {
                    std::fs::read(root.join(path)).map_err(|e| format!("{}: {e}", path.display()))
                };
                compared += 1;
                if read(&shared)? != read(&copy)? {
                    differ.push(format!(
                        "{} differs from {}",
                        copy.display(),
                        shared.display()
                    ));
                }
            }
        }
    }
    differ.sort();
    let summary = format!("{compared} unit(s) shipped in two places are the same in both");
    Ok(Check::of(differ, summary))
}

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

/// The unit generator of the configured `catalog`, else of the tree, built once if cargo is there: a
/// fresh checkout has none, and without it the rendering comparison would not run.
fn generator(root: &Path, catalog: Option<&Path>) -> Result<Option<PathBuf>, String> {
    let file = format!("mios-unit-gen{}", std::env::consts::EXE_SUFFIX);
    if let Some(dir) = catalog {
        let path = dir.join(file);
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
        let call = format!("mios-unit-gen --check {extra}");
        let call = call.trim_end();
        let run = Command::new(generator)
            .args(["--check", "--root"])
            .arg(&root)
            .args(Some(extra).filter(|e| !e.is_empty()))
            .env("MIOS_ROOT", &root)
            .output();
        let out = match run {
            Ok(out) => out,
            Err(e) => return vec![format!("{call} could not run: {e}")],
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
                lines.push(format!("{call} failed without a message: {}", out.status));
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
    let catalog = std::env::var_os("MIOS_NATIVE_BIN_DIR").filter(|d| !d.is_empty());
    let require = std::env::var("MIOS_DRIFT_REQUIRE_TOOLS").is_ok_and(|v| v == "1");
    project(&ctx.root, catalog.as_deref().map(Path::new), require).unwrap_or_else(Check::cannot_run)
}

/// `require`: a generator that is neither there nor buildable is a finding, not a note.
fn project(root: &Path, catalog: Option<&Path>, require: bool) -> Result<Check, String> {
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
    let note = if let Some(generator) = generator(root, catalog)? {
        findings.extend(rendering(&generator, root));
        "mios-unit-gen --check agrees"
    } else {
        if require {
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

    const CLEAN: &str = "[units]\nalias = 'a.service'\n[units.'a.service'.Service]\nType = 'simple'\n[unit_projection]\nmax_drift = 0\ndrift = []\n";
    const AGREED: &str = "clean: 1 unit(s) declared in [units.*] (plus 1 name aliases sharing the table), 0 registered as drifted (ceiling 0). mios-unit-gen --check agrees.";
    const UNRENDERED: &str = "clean: 1 unit(s) declared in [units.*] (plus 1 name aliases sharing the table), 0 registered as drifted (ceiling 0). NOT rendering-checked here: no mios-unit-gen and no cargo to build one. tools/native/mios-unit-gen/tests/projection.rs is the authority and CI runs it.";
    const OVER: &str = "[unit_projection].drift holds 1 entries, over the ratchet ceiling max_drift = 0. The ceiling only comes DOWN: fix the declaration instead of raising it";

    /// Name, mios.toml, built generator, configured generator, whether tools are required, outcome.
    type Row<'a> = (
        &'a str,
        String,
        &'a str,
        Option<&'a str>,
        bool,
        &'a [&'a str],
    );

    /// Installs `script` as the generator in `dir`; an empty one leaves the directory without it.
    /// Written by a child: a script this process held open for writing may be busy when run.
    fn install(dir: &Path, script: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let made = Command::new("sh")
            .args([
                "-c",
                "[ -z \"$1\" ] || { printf '%s\\n' \"$1\" >\"$2\" && chmod +x \"$2\"; }",
                "sh",
                script,
            ])
            .arg(dir.join("mios-unit-gen"))
            .status();
        assert!(made.unwrap().success());
    }

    /// The findings, the reason it could not run or the clean summary, over a tree shipping
    /// a.service whose built generator is `local`.
    fn outcome(toml: &str, local: &str, catalog: Option<&str>, require: bool) -> Vec<String> {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for dir in [UNIT_DIR, "usr/share/mios"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join(UNIT_DIR).join("a.service"), "").unwrap();
        // `l` leads back to the unit directory; the tree does not ship what is only behind it.
        std::os::unix::fs::symlink(".", root.join(UNIT_DIR).join("l")).unwrap();
        if !toml.is_empty() {
            std::fs::write(root.join("usr/share/mios/mios.toml"), toml).unwrap();
        }
        install(&root.join("tools/native/target/release"), local);
        let configured = root.join("catalog");
        if let Some(script) = catalog {
            install(&configured, script);
        }
        let check = project(root, catalog.map(|_| configured.as_path()), require);
        let lines = match check {
            Err(why) => vec![format!("cannot run: {why}")],
            Ok(check) if check.findings.is_empty() => vec![format!("clean: {}", check.summary)],
            Ok(check) => check.findings,
        };
        let root = root.to_string_lossy();
        lines.iter().map(|l| l.replace(&*root, "ROOT")).collect()
    }

    #[test]
    fn the_register_and_the_generator_are_judged() {
        let ok = "#!/bin/sh";
        let fails = "#!/bin/sh\nexit 3";
        let session =
            "#!/bin/sh\n[ \"$4\" != --user ] || { echo '  DRIFTED  x.service' >&2; exit 1; }";
        let with = |from: &str, to: &str| {
            assert!(CLEAN.contains(from), "{from}");
            CLEAN.replace(from, to)
        };
        let drift = |list: &str, max: &str| {
            with("drift = []", &format!("drift = [{list}]")).replace("= 0", &format!("= {max}"))
        };
        let unshipped =
            drift("'l/a.service', 'x'", "2") + "[units.x.Unit]\n[units.'l/a.service'.Unit]\n";
        let clean = CLEAN.to_owned();
        let rows: [Row; 21] = [
            ("a drained register", clean.clone(), ok, None, false, &[AGREED]),
            ("a registered unit at the ceiling", drift("'a.service'", "1"), ok, None, false, &[
                "clean: 1 unit(s) declared in [units.*] (plus 1 name aliases sharing the table), 1 registered as drifted (ceiling 1). mios-unit-gen --check agrees.",
            ]),
            ("padded, unsorted and over its ceiling", drift("'b', 'a.service', 'b'", "0"), ok, None, false, &[
                "[unit_projection].drift lists a unit twice: b",
                "[unit_projection].drift is not sorted -- an unsorted register hides an addition inside a reordering",
                "[unit_projection].drift names 'b', which [units.*] does not declare -- a unit outside the projection cannot drift from it",
                "[unit_projection].drift holds 3 entries, over the ratchet ceiling max_drift = 0. The ceiling only comes DOWN: fix the declaration instead of raising it",
            ]),
            ("over its ceiling only", drift("'a.service'", "0"), ok, None, false, &[OVER]),
            ("a name alias is no unit", drift("'alias'", "1"), ok, None, false, &[
                "[unit_projection].drift names 'alias', which [units.*] does not declare -- a unit outside the projection cannot drift from it",
            ]),
            ("units the tree does not ship", unshipped, ok, None, false, &[
                "[unit_projection].drift names 'l/a.service', which the tree does not ship",
                "[unit_projection].drift names 'x', which the tree does not ship",
            ]),
            ("only aliases declared", with("[units.'a.service'.Service]", "[other]"), ok, None, false, &[
                "[units.*] declares no units at all -- the projection gate would pass vacuously over an empty set",
            ]),
            ("no table", with("[unit_projection]", "[other]"), ok, None, false, &[
                "[unit_projection] is absent -- the [units] projection has no debt register, so nothing bounds how far the declarations may drift",
            ]),
            ("no register", with("drift = []", ""), ok, None, false, &[
                "[unit_projection] declares no `drift` key -- an implied empty register is indistinguishable from a forgotten one",
            ]),
            ("no ceiling", with("max_drift = 0", ""), ok, None, false, &[
                "[unit_projection].max_drift is unset -- without a ceiling the register can absorb new drift as fast as it is created",
            ]),
            ("a ceiling left high", drift("", "2"), ok, None, false, &[
                "[unit_projection].drift holds 0 entries but max_drift is still 2 -- lower the ceiling to 0 so the ground gained is held",
            ]),
            ("a register that is no list", with("drift = []", "drift = 0"), ok, None, false, &[
                "cannot run: [unit_projection].drift is not a list",
            ]),
            ("no mios.toml", String::new(), ok, None, false, &[
                "cannot run: cannot read ROOT/usr/share/mios/mios.toml: No such file or directory (os error 2)",
            ]),
            ("session unit drift", clean.clone(), session, None, false, &["DRIFTED  x.service"]),
            ("a silent failure", clean.clone(), fails, None, false, &[
                "mios-unit-gen --check failed without a message: exit status: 3",
                "mios-unit-gen --check --user failed without a message: exit status: 3",
            ]),
            ("a generator that cannot start", clean.clone(), "#!/no-such-file", None, false, &[
                "mios-unit-gen --check could not run: No such file or directory (os error 2)",
            ]),
            ("register and rendering both", drift("'a.service'", "0"), session, None, false, &[OVER, "DRIFTED  x.service"]),
            ("the configured generator precedes the tree's", clean.clone(), fails, Some(ok), false, &[AGREED]),
            ("a configured catalog without it", clean.clone(), ok, Some(""), false, &[
                "cannot run: configured unit generator is missing or not executable: ROOT/catalog/mios-unit-gen",
            ]),
            ("no generator", clean.clone(), "", None, false, &[UNRENDERED]),
            ("no generator where tools are required", clean, "", None, true, &[
                "no built mios-unit-gen, so the rendering half did not run and a drifting unit dropped from the register would pass (MIOS_DRIFT_REQUIRE_TOOLS=1). Build it: cd tools/native && cargo build -p mios-unit-gen",
            ]),
        ];
        let mut wrong = Vec::new();
        for (name, toml, local, catalog, require, want) in rows {
            let got = outcome(&toml, local, catalog, require);
            if got != want {
                wrong.push(format!("{name}: got {got:#?}, want {want:#?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn the_shipped_register_is_clean_and_covers_a_part() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let data = ssot(&root).unwrap();
        let declared = data["units"].as_table().unwrap().iter();
        let declared = declared.filter(|(_, v)| v.is_table());
        let units: BTreeSet<&str> = declared.map(|(k, _)| k.as_str()).collect();
        let reg = register(&data).unwrap();
        let ceiling = data["unit_projection"]["max_drift"].as_integer();
        assert_eq!(hygiene(&data, &root, &units, &reg, ceiling), [""; 0]);
        assert!(
            reg.len() < units.len(),
            "every unit is registered as drifted, so nothing is asserted"
        );
    }
}
