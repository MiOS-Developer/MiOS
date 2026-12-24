// AI-hint: Seeds the SSOT build catalog through a recording database driver, materializes it back, and compares package sets, build phases and debloat data with their sources.
// AI-related: usr/libexec/mios/seed-db-config.py, usr/libexec/mios/materialize-build-ctx.py, automation/98-drift-checks.sh
use super::support::{at, repr, repr_list, ssot, text, Check, Ctx, SSOT};
use serde_json::{json, Value as Json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

pub const CHECKS: &[super::Named] = &[("drift-build-catalog", drift_build_catalog)];
pub const TOOLS: &[super::Tool] = &[];

/// Stands in for the database driver both scripts import: every statement is logged as
/// `[QUERY, params]`, and a SELECT is answered from answers.json.
const DRIVER: &str = r#"import json, os
HERE = os.path.dirname(__file__)
with open(os.path.join(HERE, "answers.json"), encoding="utf-8") as f:
    ANSWERS = json.load(f)
LOG = open(os.path.join(HERE, "statements.jsonl"), "w", encoding="utf-8")

class Scope:
    def __enter__(self):
        return self
    def __exit__(self, *exc):
        pass

class Cursor(Scope):
    rows, taken = [], 0
    def execute(self, query, params=None):
        query = " ".join(query.upper().split())
        print(json.dumps([query, params], default=str), file=LOG, flush=True)
        for select, rows in ANSWERS.items():
            if select in query:
                self.rows, self.taken = rows, 0
    def fetchall(self):
        return self.rows
    def fetchone(self):
        self.taken += 1
        return self.rows[self.taken - 1] if self.taken <= len(self.rows) else None

class Connection(Scope):
    def cursor(self, row_factory=None):
        return Cursor()
    def commit(self):
        pass

def connect(*args, **kwargs):
    return Connection()
"#;

fn drift_build_catalog(ctx: &Ctx) -> Check {
    match round_trip(&ctx.root) {
        Ok(summary) => Check::pass(summary),
        Err(finding) => Check::of(vec![finding], ""),
    }
}

/// The first difference is the error.
fn round_trip(root: &Path) -> Result<String, String> {
    let scratch = tempfile::tempdir().map_err(|e| format!("no scratch directory: {e}"))?;
    let driver = scratch.path().join("psycopg");
    let out = scratch.path().join("ctx");
    for dir in [&driver, &out] {
        std::fs::create_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    write(&driver.join("__init__.py"), DRIVER)?;
    write(&driver.join("rows.py"), "dict_row = None\n")?;

    // Empty, not absent, for a seeder that never connects: every set is then missing.
    let statements = driver.join("statements.jsonl");
    write(&statements, "")?;
    let answers = driver.join("answers.json");
    write(&answers, r#"{"SELECT 1 FROM VERB": []}"#)?;
    let run = |label, script| run_script(root, scratch.path(), &out, label, script);
    run("Seed", "usr/libexec/mios/seed-db-config.py")?;
    let stored = stored_rows(&text(&statements)?)?;
    write(&answers, &stored.to_string())?;
    run("Materialize", "usr/libexec/mios/materialize-build-ctx.py")?;

    let vendor = ssot(root)?;
    let sets = compare_package_sets(&vendor, &json_file(&out.join("package_sets.json"))?)?;
    let phases = compare_phases(&vendor, &json_file(&out.join("build_phases.json"))?)?;
    compare_debloat(root, &out.join("debloat_profiles.json"))?;
    Ok(format!(
        "{sets} package sets and {phases} build phases survive the database round trip"
    ))
}

fn write(path: &Path, content: &str) -> Result<(), String> {
    std::fs::write(path, content).map_err(|e| format!("{}: {e}", path.display()))
}

fn json_file(path: &Path) -> Result<Json, String> {
    serde_json::from_str(&text(path)?).map_err(|e| format!("{}: {e}", path.display()))
}

fn run_script(
    root: &Path,
    modules: &Path,
    out: &Path,
    label: &str,
    script: &str,
) -> Result<(), String> {
    let mut path = vec![modules.to_path_buf()];
    path.extend(
        std::env::var_os("PYTHONPATH")
            .iter()
            .flat_map(std::env::split_paths),
    );
    let done = Command::new("python3")
        .arg(root.join(script))
        .env(
            "PYTHONPATH",
            std::env::join_paths(path).map_err(|e| e.to_string())?,
        )
        .env("MIOS_TOML", root.join(SSOT))
        .env("MIOS_VENDOR_TOML", root.join(SSOT))
        .env("MIOS_BUILD_CTX", out)
        // The materializer also writes beside this file; keep that out of the tree.
        .env("TOML_PATH", out.join("mios.toml"))
        .output()
        .map_err(|e| format!("python3 could not be run: {e}"))?;
    if done.status.success() {
        return Ok(());
    }
    Err(format!(
        "{label} script exited with code {}\n{}",
        done.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&done.stderr).trim_end()
    ))
}

/// What each SELECT of the materializer returns, given the statements the seeder executed.
fn stored_rows(log: &str) -> Result<Json, String> {
    let mut sets = BTreeMap::new();
    let mut phases = BTreeMap::new();
    let mut policies = BTreeMap::new();
    let mut profiles = Vec::new();
    let mut presets = Vec::new();
    for line in log.lines() {
        let (query, params): (String, Option<Vec<Json>>) =
            serde_json::from_str(line).map_err(|e| format!("recorded statement: {e}"))?;
        let params = params.unwrap_or_default();
        let unusable = || format!("Seed script wrote unusable values {params:?} with: {query}");
        let key = |v: &Json| v.as_str().map(str::to_owned).ok_or_else(unusable);
        if query.contains("INSERT INTO PACKAGE_SET") {
            let [name, section, pkgs, enable, layer, base] = &params[..] else {
                return Err(unusable());
            };
            let row = json!({"name": name, "section": section, "pkgs": pkgs,
                "enable": enable, "layer": layer, "base_image_ref": base});
            sets.insert(key(name)?, row);
        } else if query.contains("INSERT INTO BUILD_PHASE") {
            let (script, row) = match &params[..] {
                [ordinal, script, deps] => (
                    script,
                    json!({"ordinal": ordinal, "script": script, "stage": "container", "deps": deps}),
                ),
                [script, ..] => (
                    script,
                    json!({"ordinal": null, "script": script, "stage": "firstboot", "deps": "[]"}),
                ),
                [] => return Err(unusable()),
            };
            phases.insert(key(script)?, row);
        } else if query.contains("INSERT INTO DEBLOAT_POLICY") {
            let [name, kind, rules] = &params[..] else {
                return Err(unusable());
            };
            let row = json!({"name": name, "policy_type": kind, "rules": rules});
            policies.insert(key(name)?, row);
        } else if query.contains("INSERT INTO DEBLOAT_PROFILE") {
            profiles = vec![json!({"name": "default", "description": "Default debloat profile"})];
        } else if query.contains("INSERT INTO PRESET") {
            let features = params.first().ok_or_else(unusable)?;
            presets = vec![json!({"name": "default", "description": "Default preset",
                "features": features, "debloat_profile_name": "default"})];
        }
    }
    let mut phases: Vec<Json> = phases.into_values().collect();
    phases.sort_by_key(|p| {
        let firstboot = p["stage"] == "firstboot";
        (firstboot, p["ordinal"].as_i64())
    });
    Ok(json!({
        "SELECT NAME, SECTION, PKGS, ENABLE, LAYER, BASE_IMAGE_REF FROM PACKAGE_SET":
            sets.into_values().collect::<Vec<_>>(),
        "SELECT ORDINAL, SCRIPT, STAGE, DEPS FROM BUILD_PHASE": phases,
        "SELECT NAME, POLICY_TYPE, RULES FROM DEBLOAT_POLICY":
            policies.into_values().collect::<Vec<_>>(),
        "SELECT NAME, DESCRIPTION FROM DEBLOAT_PROFILE": profiles,
        "SELECT NAME, DESCRIPTION, FEATURES, DEBLOAT_PROFILE_NAME FROM PRESET": presets,
    }))
}

fn find<'a>(rows: &'a Json, key: &str, value: &str) -> Option<&'a Json> {
    rows.as_array()?.iter().find(|row| row[key] == value)
}

/// Python's `str()` of a JSON value.
fn show(value: &Json) -> String {
    match value {
        Json::Null => "None".to_owned(),
        Json::String(s) => s.clone(),
        _ => toml::Value::try_from(value).map_or_else(|_| value.to_string(), |v| repr(&v)),
    }
}

/// Equal as Python compares: the seeder may store `1` as true and `1.0` as 1.
fn same(a: &Json, b: &Json) -> bool {
    let number = |v: &Json| v.as_bool().map(f64::from).or_else(|| v.as_f64());
    match (number(a), number(b)) {
        (Some(a), Some(b)) => a == b,
        _ => a == b,
    }
}

fn compare_package_sets(vendor: &toml::Value, stored: &Json) -> Result<usize, String> {
    let Some(packages) = vendor.get("packages") else {
        return Ok(0);
    };
    let packages = packages.as_table().ok_or("[packages] is not a table")?;
    let mut compared = 0;
    for (name, section) in packages {
        if name == "sections" || section.get("pkgs").is_none() {
            continue;
        }
        let want = serde_json::to_value(section).map_err(|e| format!("[packages.{name}]: {e}"))?;
        let got = find(stored, "name", name)
            .ok_or_else(|| format!("Drift: Package set '{name}' missing in materialized output"))?;
        if want["pkgs"] != got["pkgs"] {
            return Err(format!(
                "Drift in package set '{name}':\n  Expected: {}\n  Got:      {}",
                show(&want["pkgs"]),
                show(&got["pkgs"])
            ));
        }
        let defaults = [
            ("enable", json!(true)),
            ("layer", json!(0)),
            ("base_image_ref", json!("")),
            ("section", json!("Misc")),
        ];
        let differs = defaults.iter().any(|(key, default)| {
            !same(
                want.get(key).unwrap_or(default),
                got.get(key).unwrap_or(default),
            )
        });
        if differs {
            let [enable, layer, base, section] = defaults
                .each_ref()
                .map(|(k, d)| show(want.get(k).unwrap_or(d)));
            return Err(format!(
                "Drift in package set '{name}' metadata:\n  Expected: enable={enable}, layer={layer}, base={base}, section={section}\n  Got:      enable={}, layer={}, base={}, section={}",
                show(&got["enable"]),
                show(&got["layer"]),
                show(&got["base_image_ref"]),
                show(&got["section"])
            ));
        }
        compared += 1;
    }
    Ok(compared)
}

fn compare_phases(vendor: &toml::Value, stored: &Json) -> Result<usize, String> {
    let scripts = at(vendor, "build.phases.list")
        .and_then(toml::Value::as_array)
        .and_then(|list| {
            let scripts = list.iter().map(|p| p.get("script")?.as_str());
            scripts.collect::<Option<Vec<_>>>()
        })
        .ok_or("[build.phases].list does not name a script for every phase")?;
    let actual: Vec<_> = stored
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["stage"] == "container")
        .map(|p| p["script"].as_str().unwrap_or_default())
        .collect();
    if actual.len() != scripts.len()
        || actual.iter().collect::<BTreeSet<_>>() != scripts.iter().collect()
    {
        return Err(
            "Drift: materialized logical phase membership differs from the SSOT registry".into(),
        );
    }
    for (i, script) in scripts.iter().enumerate() {
        let ordinal: i64 = script
            .split('-')
            .next()
            .and_then(|n| n.parse().ok())
            .ok_or_else(|| format!("build phase script '{script}' does not start with a number"))?;
        let deps = &scripts[i.saturating_sub(1)..i];
        let got = find(stored, "script", script).ok_or_else(|| {
            format!("Drift: Build phase script '{script}' missing in materialized output")
        })?;
        if !same(&got["ordinal"], &json!(ordinal))
            || got["deps"] != json!(deps)
            || got["stage"] != "container"
        {
            return Err(format!(
                "Drift in build phase script '{script}':\n  Expected: ordinal={ordinal}, stage=container, deps={}\n  Got:      ordinal={}, stage={}, deps={}",
                repr_list(deps),
                show(&got["ordinal"]),
                show(&got["stage"]),
                show(&got["deps"])
            ));
        }
    }
    Ok(scripts.len())
}

/// Compared only when the sibling installer checkout holds the source files.
fn compare_debloat(root: &Path, materialized: &Path) -> Result<(), String> {
    let given = std::path::absolute(root).map_err(|e| format!("{}: {e}", root.display()))?;
    // Resolved by name, as the seeder does: the parent of `a/b/..` is not `a/b`.
    let mut sources = PathBuf::new();
    for part in given.components() {
        if part == Component::ParentDir {
            sources.pop();
        } else {
            sources.push(part);
        }
    }
    sources.pop();
    sources.push("mios-bootstrap/src/autounattend");
    let policies = sources.join("mios-debloat.json");
    let features = sources.join("mios-xbox-features.txt");
    if !policies.is_file() && !features.is_file() {
        return Ok(());
    }
    let stored = json_file(materialized)?;
    if policies.is_file() {
        let want = json_file(&policies)?;
        let want = want
            .as_object()
            .ok_or_else(|| format!("{}: not a JSON object", policies.display()))?;
        for (name, rules) in want {
            if name == "_comment" || !rules.is_array() {
                continue;
            }
            let got = find(&stored["policies"], "name", name).ok_or_else(|| {
                format!("Drift: Debloat policy '{name}' missing in materialized output")
            })?;
            if got["rules"] != *rules {
                return Err(format!("Drift in debloat policy '{name}'"));
            }
        }
    }
    if features.is_file() {
        let want = text(&features)?;
        let want: Vec<&str> = want
            .split(['\n', '\r'])
            .map(|l| l.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)))
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect();
        let preset = find(&stored["presets"], "name", "default")
            .ok_or("Drift: Default preset missing in materialized output")?;
        if preset["features"] != json!(want) {
            return Err("Drift in preset features".into());
        }
        if preset["debloat_profile_name"] != "default" {
            return Err("Drift: Default preset debloat_profile_name is not 'default'".into());
        }
    }
    let profile = find(&stored["profiles"], "name", "default")
        .ok_or("Drift: Default debloat profile missing in materialized output")?;
    if profile["description"] != "Default debloat profile" {
        return Err("Drift: Default debloat profile description does not match".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEED: &str = r#"import json, os, psycopg, tomllib
with open(os.environ["MIOS_TOML"], "rb") as f:
    data = tomllib.load(f)
with psycopg.connect("") as conn, conn.cursor() as cur:
    for name, s in data["packages"].items():
        cur.execute("INSERT INTO package_set VALUES (...)",
                    (name, "Misc", json.dumps(s["pkgs"]), True, 0, ""))
    prev = []
    for p in data["build"]["phases"]["list"]:
        cur.execute("INSERT INTO build_phase VALUES (...)",
                    (int(p["script"][:2]), p["script"], json.dumps(prev)))
        prev = [p["script"]]
    cur.execute("INSERT INTO build_phase VALUES (...)", ("firstboot/a.sh",))
    cur.execute("INSERT INTO debloat_policy VALUES (...)", ("apps", "registry", '["x"]'))
    cur.execute("INSERT INTO debloat_profile VALUES (...)")
    cur.execute("INSERT INTO preset VALUES (...)", ('["f"]',))
"#;
    const MATERIALIZE: &str = r#"import json, os, psycopg
from psycopg.rows import dict_row
out = os.environ["MIOS_BUILD_CTX"]
def rows(cur, select, column=None):
    cur.execute(select)
    return [{**r, column: json.loads(r[column])} if column else r for r in cur.fetchall()]
with psycopg.connect("", row_factory=dict_row) as conn, conn.cursor() as cur:
    sets = rows(cur, "SELECT name, section, pkgs, enable, layer, base_image_ref FROM package_set", "pkgs")
    phases = rows(cur, "SELECT ordinal, script, stage, deps FROM build_phase", "deps")
    debloat = {
        "policies": rows(cur, "SELECT name, policy_type, rules FROM debloat_policy", "rules"),
        "profiles": rows(cur, "SELECT name, description FROM debloat_profile"),
        "presets": rows(cur, "SELECT name, description, features, debloat_profile_name FROM preset", "features"),
    }
# edit
for name, value in (("package_sets", sets), ("build_phases", phases), ("debloat_profiles", debloat)):
    with open(os.path.join(out, name + ".json"), "w") as f:
        json.dump(value, f)
"#;

    /// The outcome on a tree whose materializer also runs the line `edit`.
    fn findings(edit: &str) -> Vec<String> {
        let tmp = tempfile::tempdir().unwrap();
        for (path, content) in [
            (
                "MiOS/usr/share/mios/mios.toml",
                "[packages.base]\npkgs = [\"a\", \"b\"]\n[build.phases]\nlist = [{ script = \"01-x.sh\" }, { script = \"02-y.sh\" }]\n"
                    .into(),
            ),
            ("MiOS/usr/libexec/mios/seed-db-config.py", SEED.into()),
            (
                "MiOS/usr/libexec/mios/materialize-build-ctx.py",
                MATERIALIZE.replace("# edit", edit),
            ),
            (
                "mios-bootstrap/src/autounattend/mios-debloat.json",
                r#"{"_comment": ["-"], "apps": ["x"]}"#.into(),
            ),
            (
                "mios-bootstrap/src/autounattend/mios-xbox-features.txt",
                "# c\n\n f \n".into(),
            ),
        ] {
            let path = tmp.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        drift_build_catalog(&Ctx {
            root: tmp.path().join("MiOS"),
            args: vec![],
        })
        .findings
    }

    #[test]
    fn a_lossless_round_trip_is_clean() {
        assert_eq!(findings(""), [""; 0]);
        // Equal to Python, though written differently.
        assert_eq!(findings("phases[0]['ordinal'] = 1.0"), [""; 0]);
    }

    #[test]
    fn what_the_materializer_loses_is_named() {
        for (edit, finding) in [
            (
                "sets[0]['pkgs'].pop()",
                "Drift in package set 'base':\n  Expected: ['a', 'b']\n  Got:      ['a']",
            ),
            (
                "del sets[0]['section']; sets[0]['layer'] = 2",
                "Drift in package set 'base' metadata:\n  Expected: enable=True, layer=0, base=, section=Misc\n  Got:      enable=True, layer=2, base=, section=None",
            ),
            (
                "phases[1]['deps'] = []",
                "Drift in build phase script '02-y.sh':\n  Expected: ordinal=2, stage=container, deps=['01-x.sh']\n  Got:      ordinal=2, stage=container, deps=[]",
            ),
            (
                "phases.pop(0)",
                "Drift: materialized logical phase membership differs from the SSOT registry",
            ),
            (
                "debloat['policies'].clear()",
                "Drift: Debloat policy 'apps' missing in materialized output",
            ),
            ("debloat['presets'][0]['features'] = []", "Drift in preset features"),
            ("raise SystemExit(3)", "Materialize script exited with code 3\n"),
        ] {
            assert_eq!(findings(edit), [finding]);
        }
    }

    #[test]
    fn an_output_the_materializer_did_not_write_is_a_finding() {
        assert_eq!(findings("raise SystemExit(0)").len(), 1);
    }
}
