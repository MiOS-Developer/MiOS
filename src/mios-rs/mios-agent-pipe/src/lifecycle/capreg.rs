// AI-hint: Projects verbs, recipes and skills into one capability list filtered by permission ceiling, its skill graph, and MCP resource rows.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/lifecycle/capreg.py, src/mios-rs/mios-agent-pipe/src/federation/http_caps.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs, usr/libexec/mios/mios-ai-capabilities-gen
use super::manifest::{read_toml, sectioned_verbs, table, text, Table};
use crate::{app::App, py};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

/// The permission tiers, least privileged first.
const TIERS: [&str; 3] = ["read", "write", "interactive"];
/// Longest chain of skills followed; past it the skills are refused rather than the stack exhausted.
const DEEPEST_CHAIN: usize = 900;

/// A tier's privilege, None (never admitted) when it is not one of TIERS.
fn rank(tier: &str) -> Option<usize> {
    let tier = tier.trim().to_lowercase();
    TIERS.iter().position(|known| *known == tier)
}

/// Whether `ceiling` admits a capability of `tier`; an unknown one on either side does not.
fn allowed(tier: &str, ceiling: &str) -> bool {
    matches!((rank(tier), rank(ceiling)), (Some(tier), Some(ceiling)) if tier <= ceiling)
}

fn sorted(catalog: &Table) -> BTreeMap<&str, &Value> {
    catalog
        .iter()
        .map(|(name, spec)| (name.as_str(), spec))
        .collect()
}

/// The names a skill invokes, in order: `body.steps[].verb`, each a verb or another skill.
fn skill_steps(name: &str, spec: &Value) -> Result<Vec<String>, String> {
    let spec = table(spec, name)?;
    let body = match spec.get("body").filter(|body| py::truthy(body)) {
        Some(body) => table(body, name)?,
        None => spec,
    };
    match body.get("steps") {
        Some(Value::Array(steps)) => Ok(steps
            .iter()
            .filter_map(|step| step.as_object()?.get("verb"))
            .filter(|verb| py::truthy(verb))
            .map(py::str)
            .collect()),
        Some(Value::Number(_) | Value::Bool(_)) if py::truthy(&body["steps"]) => {
            Err(format!("{name}: steps is not a list"))
        }
        _ => Ok(Vec::new()),
    }
}

/// The names each skill invokes.
type Uses<'a> = BTreeMap<&'a str, Vec<String>>;

fn skill_uses(skills: &Table) -> Result<Uses<'_>, String> {
    skills
        .iter()
        .map(|(name, spec)| Ok((name.as_str(), skill_steps(name, spec)?)))
        .collect()
}

/// The highest tier a skill reaches through what it invokes: unknown when it names something that does not exist,
/// the strictest known tier when it invokes itself.
fn skill_tier<'a>(
    name: &'a str,
    uses: &'a Uses,
    verbs: &Table,
    chain: &mut Vec<&'a str>,
) -> Result<String, String> {
    if chain.contains(&name) {
        return Ok(TIERS[TIERS.len() - 1].to_owned());
    }
    if chain.len() >= DEEPEST_CHAIN {
        return Err(format!("{name}: skills are nested too deeply"));
    }
    chain.push(name);
    let mut best: Option<(usize, String)> = None;
    for step in uses.get(name).into_iter().flatten() {
        let tier = match (verbs.get(step), uses.contains_key(step.as_str())) {
            (Some(spec), _) => text(table(spec, step)?, "permission", "read"),
            (None, true) => skill_tier(step, uses, verbs, chain)?,
            (None, false) => {
                chain.pop();
                return Ok("(unknown)".into());
            }
        };
        let level = rank(&tier).unwrap_or(TIERS.len());
        if best.as_ref().is_none_or(|(top, _)| level > *top) {
            best = Some((level, tier));
        }
    }
    chain.pop();
    Ok(best.map_or_else(|| "read".into(), |(_, tier)| tier))
}

/// The capabilities `ceiling` admits, as an array of `{name, kind, tier, description, ...}` sorted by kind and name.
/// Each catalog is `{name: spec}` or null; a malformed spec is an error. An unknown ceiling admits nothing.
pub fn build_capability_manifest(
    verbs: &Value,
    recipes: &Value,
    ceiling: &str,
    skills: &Value,
) -> Result<Value, String> {
    let verbs = table(verbs, "the verb catalog")?;
    let skills = table(skills, "the skill catalog")?;
    let mut out = Vec::new();
    for (name, spec) in sorted(table(recipes, "the recipe catalog")?) {
        let spec = table(spec, name)?;
        let tier = text(spec, "permission", "read");
        if allowed(&tier, ceiling) {
            let platforms: Vec<_> = ["linux", "windows"]
                .into_iter()
                .filter(|platform| spec.get(*platform).is_some_and(py::truthy))
                .collect();
            out.push(
                json!({"name": name, "kind": "recipe", "tier": tier, "platforms": platforms,
                "description": py::head(&text(spec, "description", ""), 200)}),
            );
        }
    }
    let uses = skill_uses(skills)?;
    for (name, spec) in sorted(skills) {
        let tier = skill_tier(name, &uses, verbs, &mut Vec::new())?;
        if allowed(&tier, ceiling) {
            out.push(
                json!({"name": name, "kind": "skill", "tier": tier, "uses": uses[name],
                "description": py::head(&text(table(spec, name)?, "description", ""), 200)}),
            );
        }
    }
    for (name, spec) in sorted(verbs) {
        let spec = table(spec, name)?;
        let tier = text(spec, "permission", "read");
        if allowed(&tier, ceiling) {
            let about = match spec.get("description").filter(|d| py::truthy(d)) {
                Some(about) => py::str(about),
                None => text(spec, "desc", ""),
            };
            out.push(json!({"name": name, "kind": "verb", "tier": tier,
                "description": py::head(&about, 200)}));
        }
    }
    Ok(out.into())
}

/// `{total, by_kind, by_tier}` of a manifest from `build_capability_manifest`.
pub fn manifest_summary(manifest: &Value) -> Value {
    let rows = manifest.as_array().map(Vec::as_slice).unwrap_or_default();
    let count = |key: &str| {
        let mut counts = Table::new();
        for row in rows {
            let name = row.get(key).map_or_else(|| "?".into(), py::str);
            let seen = counts.get(&name).and_then(Value::as_u64).unwrap_or(0);
            counts.insert(name, (seen + 1).into());
        }
        counts
    };
    json!({"total": rows.len(), "by_kind": count("kind"), "by_tier": count("tier")})
}

/// `{name: spec}` of the JSON skills in a directory; empty when it cannot be read, unreadable files skipped.
pub fn load_skills_from_dir(_app: &Arc<App>, skills_dir: &str) -> Value {
    skills_in(Path::new(skills_dir)).into()
}

fn skills_in(dir: &Path) -> Table {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    files.sort();
    let mut out = Table::new();
    for file in files {
        let shown = file.file_name().unwrap_or_default().to_string_lossy();
        let Some(stem) = shown
            .strip_suffix(".json")
            .filter(|_| !shown.starts_with('.'))
        else {
            continue;
        };
        let spec: Option<Value> = std::fs::read(&file)
            .ok()
            .and_then(|body| serde_json::from_slice(&body).ok());
        if let Some(spec) = spec.filter(Value::is_object) {
            let name = Some(py::str_or_empty(&spec["name"])).filter(|name| !name.is_empty());
            out.insert(name.unwrap_or_else(|| stem.to_owned()), spec);
        }
    }
    out
}

/// `{nodes, edges, cycles, dangling}`: which capabilities each skill invokes.
pub fn build_capability_dag(
    verbs: &Value,
    recipes: &Value,
    skills: &Value,
) -> Result<Value, String> {
    let verbs = table(verbs, "the verb catalog")?;
    let recipes = table(recipes, "the recipe catalog")?;
    let skills = table(skills, "the skill catalog")?;
    let uses = skill_uses(skills)?;
    let nodes: Vec<Value> = [("verb", verbs), ("recipe", recipes), ("skill", skills)]
        .into_iter()
        .flat_map(|(kind, rows)| {
            sorted(rows)
                .into_keys()
                .map(move |name| json!({"name": name, "kind": kind}))
        })
        .collect();
    let (mut edges, mut dangling) = (Vec::new(), BTreeSet::new());
    for (skill, steps) in &uses {
        for step in steps {
            let kind = if uses.contains_key(step.as_str()) {
                "skill"
            } else if verbs.contains_key(step) {
                "verb"
            } else {
                dangling.insert(step);
                "unknown"
            };
            edges.push(json!({"from": skill, "to": step, "to_kind": kind}));
        }
    }
    let mut walk = Walk::default();
    for skill in uses.keys() {
        walk.visit(skill, &uses)?;
    }
    Ok(json!({"nodes": nodes, "edges": edges, "cycles": walk.cycles, "dangling": dangling}))
}

/// A depth-first walk of the skills that records each loop it closes.
#[derive(Default)]
struct Walk<'a> {
    chain: Vec<&'a str>,
    seen: BTreeSet<&'a str>,
    cycles: BTreeSet<String>,
}

impl<'a> Walk<'a> {
    fn visit(&mut self, skill: &'a str, uses: &'a Uses) -> Result<(), String> {
        if !self.seen.insert(skill) {
            return Ok(());
        }
        if self.chain.len() >= DEEPEST_CHAIN {
            return Err(format!("{skill}: skills are nested too deeply"));
        }
        self.chain.push(skill);
        for step in uses.get(skill).into_iter().flatten() {
            if let Some(start) = self.chain.iter().position(|open| open == step) {
                self.cycles
                    .insert(format!("{} -> {step}", self.chain[start..].join(" -> ")));
            } else if uses.contains_key(step.as_str()) {
                self.visit(step, uses)?;
            }
        }
        self.chain.pop();
        Ok(())
    }
}

/// The manifest of one mios.toml and the `skills` directory beside it, for the generator and its drift gate.
pub fn project_from_toml(_app: &Arc<App>, toml_path: &str, ceiling: &str) -> Result<Value, String> {
    // An unreadable file has no verbs and no recipes.
    let data = read_toml(toml_path).unwrap_or_default();
    let mut recipes = table(&data["recipes"], "recipes")?.clone();
    recipes.retain(|_, spec| spec.is_object());
    let skills = skills_in(&Path::new(toml_path).with_file_name("skills"));
    build_capability_manifest(
        &sectioned_verbs(&data),
        &recipes.into(),
        ceiling,
        &skills.into(),
    )
}

/// One line per difference between two manifests; empty when they agree.
pub fn diff_capabilities(generated: &Value, committed: &Value) -> Vec<String> {
    fn by_key(manifest: &Value) -> BTreeMap<(String, String), &Value> {
        let part = |row: &Value, key: &str| row.get(key).map(py::str).unwrap_or_default();
        let rows = manifest.as_array().into_iter().flatten();
        rows.map(|row| ((part(row, "kind"), part(row, "name")), row))
            .collect()
    }
    let platforms = |row: &Value| {
        let mut names: Vec<_> = row["platforms"]
            .as_array()
            .into_iter()
            .flatten()
            .map(py::str)
            .collect();
        names.sort();
        names
    };
    let (ours, theirs) = (by_key(generated), by_key(committed));
    let mut diffs = Vec::new();
    for (kind, name) in ours.keys().filter(|key| !theirs.contains_key(key)) {
        diffs.push(format!("+ {kind}:{name} (in SSOT, missing from committed)"));
    }
    for (kind, name) in theirs.keys().filter(|key| !ours.contains_key(key)) {
        diffs.push(format!("- {kind}:{name} (committed, no longer in SSOT)"));
    }
    for (key, new) in &ours {
        let Some(old) = theirs.get(key) else { continue };
        let (kind, name) = key;
        if new["tier"] != old["tier"] {
            let (old, new) = (py::repr(&old["tier"]), py::repr(&new["tier"]));
            diffs.push(format!("~ {kind}:{name} tier {old} -> {new}"));
        }
        if platforms(new) != platforms(old) {
            let (old, new) = (py::str(&old["platforms"]), py::str(&new["platforms"]));
            diffs.push(format!("~ {kind}:{name} platforms {old} -> {new}"));
        }
    }
    diffs
}

/// A `resources/list` row for a skill row `{name, description, status}`.
pub fn skill_to_mcp_resource(srow: &Value) -> Value {
    let name = py::str_or_empty(&srow["name"]);
    json!({
        "uri": format!("mios://skill/{name}"),
        "name": name,
        "description": py::head(&py::str_or_empty(&srow["description"]), 300),
        "mimeType": "text/markdown",
        "annotations": {"miosKind": "skill", "status": srow["status"]},
    })
}

/// The first of a catalog entry's description fields that says something.
fn described(spec: &Value) -> String {
    let about = ["description", "desc", "summary"]
        .iter()
        .map(|key| py::str_or_empty(&spec[*key]))
        .find(|about| !about.is_empty())
        .unwrap_or_default();
    py::head(&about, 300).to_owned()
}

pub fn recipe_to_mcp_resource(rname: &str, rcfg: &Value) -> Value {
    json!({
        "uri": format!("mios://recipe/{rname}"),
        "name": rname,
        "description": described(rcfg),
        "mimeType": "application/json",
        "annotations": {"miosKind": "recipe"},
    })
}

pub fn verb_to_mcp_resource(vname: &str, vcfg: &Value) -> Value {
    json!({
        "uri": format!("mios://verb/{vname}"),
        "name": vname,
        "description": described(vcfg),
        "mimeType": "application/json",
        "annotations": {"miosKind": "verb", "tier": vcfg["tier"]},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verbs() -> Value {
        json!({
            "open_app": {"permission": "write", "tier": "common", "description": "launch an app"},
            "list_windows": {"permission": "READ", "desc": "é".repeat(201)},
            "run_shell": {"permission": "interactive"},
            "weird": {"permission": "superuser"},
            "null_tier": {"permission": null},
            "bare": null,
        })
    }

    fn recipes() -> Value {
        json!({
            "reboot": {"permission": "interactive", "windows": "shutdown /r"},
            "open-folder": {"windows": "explorer {path}", "linux": "xdg-open {path}", "description": "open"},
        })
    }

    fn skill(steps: &[&str]) -> Value {
        let steps: Vec<Value> = steps.iter().map(|s| json!({"verb": s})).collect();
        json!({"description": "d", "body": {"steps": steps}})
    }

    fn skills() -> Value {
        json!({
            "top": skill(&["list_windows", "peek", "launch"]),
            "peek": skill(&["list_windows"]),
            "launch": skill(&["open_app"]),
            "loop1": skill(&["loop2"]),
            "loop2": skill(&["loop1", "bare"]),
            "dang": skill(&["bare", "ghost"]),
            "over": skill(&["dang"]),
            "risky": skill(&["weird"]),
            "flat": {"steps": [{"verb": "bare"}, "text", {"verb": ""}]},
            "empty": {},
        })
    }

    /// `kind:name:tier` of every row, or "refused".
    fn brief(made: Result<Value, String>) -> String {
        let Ok(made) = made else {
            return "refused".into();
        };
        let row = |r: &Value| {
            ["kind", "name", "tier"]
                .map(|key| py::str(&r[key]))
                .join(":")
        };
        let rows: Vec<_> = made.as_array().unwrap().iter().map(row).collect();
        rows.join(" ")
    }

    const WRITE: &str = r#"[{"name": "open-folder", "kind": "recipe", "tier": "read", "platforms": ["linux", "windows"], "description": "open"}, {"name": "empty", "kind": "skill", "tier": "read", "uses": [], "description": ""}, {"name": "flat", "kind": "skill", "tier": "read", "uses": ["bare"], "description": ""}, {"name": "launch", "kind": "skill", "tier": "write", "uses": ["open_app"], "description": "d"}, {"name": "peek", "kind": "skill", "tier": "READ", "uses": ["list_windows"], "description": "d"}, {"name": "top", "kind": "skill", "tier": "write", "uses": ["list_windows", "peek", "launch"], "description": "d"}, {"name": "bare", "kind": "verb", "tier": "read", "description": ""}, {"name": "list_windows", "kind": "verb", "tier": "READ", "description": "E200"}, {"name": "open_app", "kind": "verb", "tier": "write", "description": "launch an app"}]"#;
    const DAG: &str = r#"{"nodes": [{"name": "bare", "kind": "verb"}, {"name": "list_windows", "kind": "verb"}, {"name": "null_tier", "kind": "verb"}, {"name": "open_app", "kind": "verb"}, {"name": "run_shell", "kind": "verb"}, {"name": "weird", "kind": "verb"}, {"name": "open-folder", "kind": "recipe"}, {"name": "reboot", "kind": "recipe"}, {"name": "dang", "kind": "skill"}, {"name": "empty", "kind": "skill"}, {"name": "flat", "kind": "skill"}, {"name": "launch", "kind": "skill"}, {"name": "loop1", "kind": "skill"}, {"name": "loop2", "kind": "skill"}, {"name": "over", "kind": "skill"}, {"name": "peek", "kind": "skill"}, {"name": "risky", "kind": "skill"}, {"name": "top", "kind": "skill"}], "edges": [{"from": "dang", "to": "bare", "to_kind": "verb"}, {"from": "dang", "to": "ghost", "to_kind": "unknown"}, {"from": "flat", "to": "bare", "to_kind": "verb"}, {"from": "launch", "to": "open_app", "to_kind": "verb"}, {"from": "loop1", "to": "loop2", "to_kind": "skill"}, {"from": "loop2", "to": "loop1", "to_kind": "skill"}, {"from": "loop2", "to": "bare", "to_kind": "verb"}, {"from": "over", "to": "dang", "to_kind": "skill"}, {"from": "peek", "to": "list_windows", "to_kind": "verb"}, {"from": "risky", "to": "weird", "to_kind": "verb"}, {"from": "top", "to": "list_windows", "to_kind": "verb"}, {"from": "top", "to": "peek", "to_kind": "skill"}, {"from": "top", "to": "launch", "to_kind": "skill"}], "cycles": ["loop1 -> loop2 -> loop1"], "dangling": ["ghost"]}"#;
    const ROWS: &str = r#"[{"uri": "mios://skill/s", "name": "s", "description": "", "mimeType": "text/markdown", "annotations": {"miosKind": "skill", "status": "active"}}, {"uri": "mios://recipe/r", "name": "r", "description": "sum", "mimeType": "application/json", "annotations": {"miosKind": "recipe"}}, {"uri": "mios://verb/v", "name": "v", "description": "D300", "mimeType": "application/json", "annotations": {"miosKind": "verb", "tier": null}}]"#;

    #[test]
    fn catalogs_project_to_a_manifest_and_a_graph() {
        for (tier, privilege) in [
            ("read", Some(0)),
            (" READ ", Some(0)),
            ("write", Some(1)),
            ("interactive", Some(2)),
            ("superuser", None),
            ("", None),
        ] {
            assert_eq!(rank(tier), privilege, "{tier}");
        }
        for (tier, ceiling, admitted) in [
            ("read", "interactive", true),
            ("write", "write", true),
            ("write", "read", false),
            ("superuser", "interactive", false),
            ("superuser", "superuser", false),
            ("read", "bogus", false),
        ] {
            assert_eq!(allowed(tier, ceiling), admitted, "{tier} under {ceiling}");
        }

        let (verbs, recipes, skills, none) = (verbs(), recipes(), skills(), Value::Null);
        let write = build_capability_manifest(&verbs, &recipes, " Write ", &skills).unwrap();
        assert_eq!(
            py::dumps(&write),
            WRITE.replace("E200", &"\\u00e9".repeat(200)),
            "manifest text"
        );
        let summary = r#"{"total": 9, "by_kind": {"recipe": 1, "skill": 5, "verb": 3}, "by_tier": {"read": 4, "write": 3, "READ": 2}}"#;
        assert_eq!(py::dumps(&manifest_summary(&write)), summary, "summary");
        let empty = json!({"total": 0, "by_kind": {}, "by_tier": {}});
        assert_eq!(manifest_summary(&json!([])), empty, "empty summary");

        let read = "recipe:open-folder:read skill:empty:read skill:flat:read skill:peek:READ verb:bare:read verb:list_windows:READ";
        // What names an unknown tier or nothing that exists is never admitted; a loop counts as the strictest tier.
        let all = "recipe:open-folder:read recipe:reboot:interactive skill:empty:read skill:flat:read skill:launch:write \
                   skill:loop1:interactive skill:loop2:interactive skill:peek:READ skill:top:write \
                   verb:bare:read verb:list_windows:READ verb:open_app:write verb:run_shell:interactive";
        let mixed = json!({"s": skill(&["open_app", "weird", "list_windows"])});
        let chain: Value = Value::Object(
            (0..2000)
                .map(|i| (format!("s{i}"), skill(&[&format!("s{}", i + 1)])))
                .collect(),
        );
        for (case, verbs, recipes, skills, ceiling, expected) in [
            ("read ceiling", &verbs, &recipes, &skills, "read", read),
            (
                "highest ceiling",
                &verbs,
                &recipes,
                &skills,
                "interactive",
                all,
            ),
            ("unknown ceiling", &verbs, &recipes, &skills, "root", ""),
            ("no ceiling", &verbs, &recipes, &skills, "", ""),
            (
                "one step of an unknown tier",
                &json!({"open_app": {}, "list_windows": {}, "weird": {"permission": "x"}}),
                &none,
                &mixed,
                "interactive",
                "verb:list_windows:read verb:open_app:read",
            ),
            ("no catalogs", &none, &none, &none, "read", ""),
            (
                "a verb that is text",
                &json!({"v": "text"}),
                &none,
                &none,
                "read",
                "refused",
            ),
            (
                "recipes in a list",
                &none,
                &json!([1]),
                &none,
                "read",
                "refused",
            ),
            (
                "a skill body in a list",
                &none,
                &none,
                &json!({"s": {"body": [1]}}),
                "read",
                "refused",
            ),
            (
                "steps that are a number",
                &none,
                &none,
                &json!({"s": {"steps": 4}}),
                "read",
                "refused",
            ),
            ("an endless chain", &none, &none, &chain, "read", "refused"),
        ] {
            let made = build_capability_manifest(verbs, recipes, ceiling, skills);
            assert_eq!(brief(made), expected, "{case}");
        }
        for (recipe, platforms) in [
            (
                json!({"windows": "x {path}", "linux": "x {path}"}),
                json!(["linux", "windows"]),
            ),
            (json!({"windows": "x"}), json!(["windows"])),
            (json!({"linux": "x"}), json!(["linux"])),
            (json!({"permission": "read"}), json!([])),
        ] {
            let made =
                build_capability_manifest(&none, &json!({"r": recipe}), "read", &none).unwrap();
            assert_eq!(made[0]["platforms"], platforms, "{recipe}");
        }

        let graph = build_capability_dag(&verbs, &recipes, &skills).unwrap();
        assert_eq!(py::dumps(&graph), DAG, "graph");
        let endless = build_capability_dag(&none, &none, &chain);
        assert!(endless.is_err(), "graph of an endless chain");
    }

    #[test]
    fn files_differences_and_resource_rows_read_as_in_python() {
        let dir = tempfile::tempdir().unwrap();
        let toml = dir.path().join("mios.toml");
        let app = App::for_test("", &[]);
        let project = |ceiling| brief(project_from_toml(&app, toml.to_str().unwrap(), ceiling));
        assert_eq!(project("interactive"), "", "neither a file nor skills");
        assert_eq!(load_skills_from_dir(&app, "/no/such"), json!({}));
        let seed = dir.path().join("skills");
        std::fs::create_dir(&seed).unwrap();
        for (file, body) in [
            ("a.b.json", r#"{"body": {"steps": [{"verb": "v1"}]}}"#),
            ("named.json", r#"{"name": "other"}"#),
            ("bad.json", "{"),
            ("list.json", "[]"),
            (".hidden.json", "{}"),
            ("note.txt", "{}"),
        ] {
            std::fs::write(seed.join(file), body).unwrap();
        }
        let good = "[verbs.v1]\nsection = 'S'\n[verbs.button]\nlabel = 'x'\n[recipes]\nnote = 1\n\
                    [recipes.reboot]\npermission = 'interactive'\nwindows = 'x'\n[recipes.r]\nlinux = 'x'\n";
        for (case, text, ceiling, expected) in [
            ("all of it", good, "interactive",
                "recipe:r:read recipe:reboot:interactive skill:a.b:read skill:other:read verb:v1:read"),
            ("below the reboot", good, "write", "recipe:r:read skill:a.b:read skill:other:read verb:v1:read"),
            // Only the skills are left, and one that needs a verb is refused.
            ("unreadable", "[verbs", "interactive", "skill:other:read"),
            ("recipes that are a number", "recipes = 3", "interactive", "refused"),
        ] {
            std::fs::write(&toml, text).unwrap();
            assert_eq!(project(ceiling), expected, "{case}");
        }

        let ours = json!([
            {"kind": "verb", "name": "a", "tier": "read"},
            {"kind": "verb", "name": "b", "tier": "write"},
            {"kind": "verb", "name": "c", "tier": "write"},
            {"kind": "recipe", "name": "r", "platforms": ["linux", "windows"]},
            {"kind": "recipe", "name": "same", "tier": "read", "platforms": ["linux", "windows"]},
        ]);
        let theirs = json!([
            {"kind": "recipe", "name": "same", "tier": "read", "platforms": ["windows", "linux"]},
            {"kind": "verb", "name": "a"},
            {"kind": "verb", "name": "c", "tier": "read"},
            {"kind": "verb", "name": "gone"},
            {"kind": "recipe", "name": "r"},
        ]);
        let changes: &[&str] = &[
            "+ verb:b (in SSOT, missing from committed)",
            "- verb:gone (committed, no longer in SSOT)",
            "~ recipe:r platforms None -> ['linux', 'windows']",
            "~ verb:a tier None -> 'read'",
            "~ verb:c tier 'read' -> 'write'",
        ];
        for (case, ours, theirs, expected) in [
            ("changes", &ours, &theirs, changes),
            ("none", &ours, &ours, &[]),
            (
                "garbage",
                &json!([]),
                &json!(["garbage"]),
                &["- : (committed, no longer in SSOT)"],
            ),
        ] {
            assert_eq!(diff_capabilities(ours, theirs), expected, "{case}");
        }

        let rows = json!([
            skill_to_mcp_resource(&json!({"name": "s", "description": null, "status": "active"})),
            recipe_to_mcp_resource("r", &json!({"description": "", "summary": "sum"})),
            verb_to_mcp_resource("v", &json!({"desc": "d".repeat(301)})),
        ]);
        assert_eq!(py::dumps(&rows), ROWS.replace("D300", &"d".repeat(300)));
    }
}
