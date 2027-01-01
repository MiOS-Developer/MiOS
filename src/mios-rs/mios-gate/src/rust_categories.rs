// AI-hint: Asserts [rust.categories] SSOT registry integrity on both layers: crates (owner, binary, install_dir, role; on disk and registered) and scripts (each universe script claimed by exactly one category, replaces= deleted, unowned under max_unowned).
// AI-related: usr/share/mios/mios.toml, usr/share/doc/mios/adr/0021-rust-static-binary-consolidation.md, docs/design/doc-rust-static-port.md, automation/98-drift-checks.sh, src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs

use crate::Report;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

const CHECK: &str = "rust-categories";
const SSOT: &str = "usr/share/mios/mios.toml";
const REGISTRY: &str = "rust.categories";
const EXEMPT: &str = "exempt";
/// [rust.categories] keys that configure the gate itself; every other key is
/// a category table.
const META_KEYS: [&str; 7] = [
    "doc",
    "native_outside",
    "binaries",
    "max_unowned",
    "universe",
    "owners",
    "roles",
];
/// Keys a category table must not carry, each with the one place it is declared.
const RESTATED_KEYS: [(&str, &str); 3] = [
    (
        "owner",
        "[rust.categories.owners] lists every category under its lane",
    ),
    (
        "role",
        "[rust.categories.roles] lists every category under its role",
    ),
    (
        "install_dir",
        "its role's [build.native.categories.<role>].install_dir is the one declaration",
    ),
];
/// How many unowned examples to list before truncating to the summary.
const MAX_EXAMPLES: usize = 20;

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

/// Repo-relative glob -> anchored regex. `**/` also matches zero directories;
/// `*` and `?` never cross a `/`; everything else is literal.
fn glob_to_regex(pattern: &str) -> Option<Regex> {
    let mut out = String::from("^");
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '*' && i + 1 < chars.len() && chars[i + 1] == '*' {
            if i + 2 < chars.len() && chars[i + 2] == '/' {
                out.push_str("(?:.*/)?");
                i += 3;
            } else {
                out.push_str(".*");
                i += 2;
            }
        } else if chars[i] == '*' {
            out.push_str("[^/]*");
            i += 1;
        } else if chars[i] == '?' {
            out.push_str("[^/]");
            i += 1;
        } else {
            out.push_str(&regex::escape(&chars[i].to_string()));
            i += 1;
        }
    }
    out.push('$');
    Regex::new(&out).ok()
}

/// A crate builds a binary when it has a `src/main.rs` or `src/bin/`.
fn builds_binary(root: &Path, name: &str) -> bool {
    ["tools/native", "src/mios-rs"].iter().any(|ws| {
        let src = root.join(ws).join(name).join("src");
        src.join("main.rs").is_file() || src.join("bin").is_dir()
    })
}

/// The programs a crate builds beside the one of its own name: its `[[bin]]`
/// tables and the files in `src/bin/`.
fn other_binaries(root: &Path, name: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for ws in ["tools/native", "src/mios-rs"] {
        let home = root.join(ws).join(name);
        let manifest = std::fs::read_to_string(home.join("Cargo.toml")).unwrap_or_default();
        let manifest: toml::Table = manifest.parse().unwrap_or_default();
        let tables = manifest.get("bin").and_then(|b| b.as_array());
        found.extend(
            tables
                .into_iter()
                .flatten()
                .filter_map(|bin| bin.get("name")?.as_str().map(str::to_string)),
        );
        let files = std::fs::read_dir(home.join("src/bin"));
        found.extend(
            files
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|file| Some(file.path().file_stem()?.to_str()?.to_string())),
        );
    }
    found
}

fn is_script(rel: &str) -> bool {
    ["sh", "ps1", "py"]
        .iter()
        .any(|e| rel.ends_with(&format!(".{e}")))
}

/// The tracked-file universe, as ports-bound reads it: `git ls-files`, so
/// ignored scratch never counts and no directory walk invents files. NUL
/// separated: git quotes a non-ASCII name in line output, and a quoted name
/// would leave the universe unseen.
fn tracked_files(root: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z"])
        .output()
        .map_err(|e| format!("cannot run git ls-files: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

/// `[rust.categories.<key>]` (`label = [category, ...]`) read as
/// `category -> [label, ...]`, so a category under no label or several is
/// visible to the caller.
fn memberships(
    categories: &toml::Table,
    key: &str,
    findings: &mut Vec<String>,
) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let Some(table) = categories.get(key).and_then(|v| v.as_table()) else {
        findings.push(format!(
            "[rust.categories.{key}] is missing -- each category's entry is declared there, once per label"
        ));
        return out;
    };
    for (label, list) in table {
        let Some(list) = list.as_array() else {
            findings.push(format!(
                "[rust.categories.{key}].{label} is not a list of categories"
            ));
            continue;
        };
        for cat in list {
            match cat.as_str() {
                Some(c) => out.entry(c.to_string()).or_default().push(label.clone()),
                None => findings.push(format!(
                    "[rust.categories.{key}].{label} holds a non-string entry"
                )),
            }
        }
    }
    out
}

/// The strings of the list `table.key`. An absent list is empty; a value that
/// is no list of strings is a finding, never entries dropped unseen.
fn strings(table: &toml::Table, at: &str, key: &str, findings: &mut Vec<String>) -> Vec<String> {
    let Some(value) = table.get(key) else {
        return Vec::new();
    };
    let Some(list) = value.as_array() else {
        findings.push(format!("[{at}].{key} is not a list"));
        return Vec::new();
    };
    let out: Vec<String> = list
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    if out.len() != list.len() {
        findings.push(format!("[{at}].{key} holds a non-string entry"));
    }
    out
}

struct Category {
    porting: bool,
    globs: Vec<(String, Regex)>,
}

pub fn check(root: &Path) -> Report {
    let ssot_path = root.join(SSOT);
    if !ssot_path.is_file() {
        return cannot_run(format!("{} is missing", ssot_path.display()));
    }
    let Ok(ssot_text) = std::fs::read_to_string(&ssot_path) else {
        return cannot_run("usr/share/mios/mios.toml could not be read");
    };
    let Ok(ssot_val) = ssot_text.parse::<toml::Value>() else {
        return cannot_run("usr/share/mios/mios.toml did not parse as valid TOML");
    };

    let Some(categories) = ssot_val
        .get("rust")
        .and_then(|r| r.get("categories"))
        .and_then(|c| c.as_table())
    else {
        return Report {
            check: CHECK.to_string(),
            ok: false,
            could_not_run: None,
            summary: String::new(),
            findings: vec![
                "[rust.categories] table is missing from usr/share/mios/mios.toml".to_string(),
            ],
        };
    };

    let mut findings: Vec<String> = Vec::new();
    let mut cataloged_crates: BTreeSet<String> = BTreeSet::new();

    // --- gate configuration (script layer) ----------------------------------
    let binaries: BTreeSet<String> = strings(categories, REGISTRY, "binaries", &mut findings)
        .into_iter()
        .collect();
    if binaries.is_empty() {
        findings.push(
            "[rust.categories].binaries is missing or empty -- the allowed destination-binary set is the registry's contract"
                .to_string(),
        );
    }
    let max_unowned: i64 = categories
        .get("max_unowned")
        .and_then(|m| m.as_integer())
        .unwrap_or(-1);
    if max_unowned < 0 {
        findings.push(
            "[rust.categories].max_unowned is missing or negative -- the unowned-script ceiling is shrink-only and must be a non-negative integer"
                .to_string(),
        );
    }
    let universe = strings(categories, REGISTRY, "universe", &mut findings);
    if universe.is_empty() {
        findings.push(
            "[rust.categories].universe is missing or empty -- the script universe (root prefixes) decides what the gate must account for"
                .to_string(),
        );
    }

    // --- 1. audit each category table ---------------------------------------
    // Owner and role labels are declared ONCE each, as lists of categories:
    // repeating `owner = "native-tier"` in ten tables stated one label ten
    // times, and a typo in one of them passed every presence check.
    let owners = memberships(categories, "owners", &mut findings);
    let roles = memberships(categories, "roles", &mut findings);
    for (key, listed) in [("owners", &owners), ("roles", &roles)] {
        for cat in listed.keys() {
            if META_KEYS.contains(&cat.as_str())
                || !categories.get(cat).is_some_and(toml::Value::is_table)
            {
                findings.push(format!(
                    "[rust.categories.{key}] lists '{cat}', which is no [rust.categories] category"
                ));
            }
        }
    }
    let native_roles = ssot_val
        .get("build")
        .and_then(|b| b.get("native"))
        .and_then(|n| n.get("categories"))
        .and_then(|c| c.as_table());
    let mut cats: BTreeMap<String, Category> = BTreeMap::new();
    let mut replaces_claims: usize = 0;
    // (role, binary) pairs the registry projects into [build.native.categories].
    let mut projected: Vec<(String, String, String)> = Vec::new();
    let mut claimed_names: BTreeSet<String> = BTreeSet::new();
    for (cat_name, cat_val) in categories {
        if META_KEYS.contains(&cat_name.as_str()) {
            continue;
        }
        let Some(table) = cat_val.as_table() else {
            findings.push(format!("[rust.categories.{cat_name}] is not a table"));
            continue;
        };

        // A per-category copy of a fact declared elsewhere is a second
        // declaration that can disagree with the first.
        for (key, owner) in RESTATED_KEYS {
            if table.contains_key(key) {
                findings.push(format!(
                    "category '{cat_name}' declares {key} inline -- {owner}"
                ));
            }
        }
        match owners.get(cat_name).map(Vec::as_slice) {
            Some([_]) => {}
            Some(many) if many.len() > 1 => findings.push(format!(
                "category '{cat_name}' is listed under {} owners ({}) -- one category, one owner",
                many.len(),
                many.join(", ")
            )),
            _ => findings.push(format!(
                "category '{cat_name}' has no owner -- list it under one [rust.categories.owners] lane"
            )),
        }
        let role = match roles.get(cat_name).map(Vec::as_slice) {
            Some([role]) => Some(role.as_str()),
            Some(many) if many.len() > 1 => {
                findings.push(format!(
                    "category '{cat_name}' is listed under {} roles ({}) -- one category, one role",
                    many.len(),
                    many.join(", ")
                ));
                None
            }
            _ => {
                findings.push(format!(
                    "category '{cat_name}' has no role specified -- list it under one [rust.categories.roles] role"
                ));
                None
            }
        };
        let is_exempt = role == Some(EXEMPT);

        // Binary: an exemption has none and must say why; a porting category
        // targets a binary inside the allowed set.
        let binary = table.get("binary").and_then(|b| b.as_str()).unwrap_or("");
        if is_exempt {
            if table.contains_key("binary") {
                findings.push(format!(
                    "category '{cat_name}' is exempt but names a binary -- an exemption has no destination"
                ));
            }
            let reason = table
                .get("description")
                .and_then(|d| d.as_str())
                .unwrap_or("");
            if reason.trim().is_empty() {
                findings.push(format!(
                    "category '{cat_name}' is exempt but carries no description -- an exemption without its reason cannot be reviewed"
                ));
            }
        } else if binary.trim().is_empty() {
            findings.push(format!("category '{cat_name}' has no destination binary"));
        } else if !binaries.is_empty() && !binaries.contains(binary) {
            findings.push(format!(
                "category '{cat_name}' targets binary '{binary}', which [rust.categories].binaries does not list"
            ));
        }

        // The role names the build table that owns the install directory.
        if let (false, Some(role)) = (is_exempt, role) {
            let dir = native_roles
                .and_then(|r| r.get(role))
                .and_then(|t| t.get("install_dir"))
                .and_then(|d| d.as_str())
                .unwrap_or("");
            if dir.trim().is_empty() {
                findings.push(format!(
                    "category '{cat_name}' has role '{role}', but [build.native.categories.{role}] declares no install_dir -- the role is where its binary installs"
                ));
            }
        }

        // Crates: the destination binary's own crate is implied by `binary`;
        // `crates` lists only the others whose code folds into it.
        let crate_exists = |name: &str| {
            root.join("tools/native")
                .join(name)
                .join("Cargo.toml")
                .is_file()
                || root
                    .join("src/mios-rs")
                    .join(name)
                    .join("Cargo.toml")
                    .is_file()
        };
        // A destination binary no crate builds is a claim with nothing behind
        // it: `planned` must name the task that builds it.
        if !is_exempt && !binary.trim().is_empty() && !crate_exists(binary) {
            let planned = table
                .get("planned")
                .and_then(|p| p.as_str())
                .unwrap_or("")
                .trim();
            if !planned
                .strip_prefix("task_")
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            {
                findings.push(format!(
                    "category '{cat_name}' names binary '{binary}', which no crate builds (not built) -- mark the entry planned = \"task_N\" with the task that builds it"
                ));
            }
        }
        let mut owned_crates = 0usize;
        if !is_exempt && !binary.trim().is_empty() && crate_exists(binary) {
            claimed_names.insert(binary.to_string());
            claimed_names.extend(other_binaries(root, binary));
            if let Some(role) = role {
                if builds_binary(root, binary) {
                    projected.push((cat_name.clone(), role.to_string(), binary.to_string()));
                }
            }
            cataloged_crates.insert(binary.to_string());
            owned_crates += 1;
        }
        let at = format!("{REGISTRY}.{cat_name}");
        for crate_name in &strings(table, &at, "crates", &mut findings) {
            if crate_name == binary {
                findings.push(format!(
                    "category '{cat_name}' lists its own destination crate '{crate_name}' -- binary already says so"
                ));
            }
            claimed_names.insert(crate_name.to_string());
            claimed_names.extend(other_binaries(root, crate_name));
            cataloged_crates.insert(crate_name.to_string());
            owned_crates += 1;
            if !crate_exists(crate_name) {
                findings.push(format!(
                    "category '{cat_name}' references crate '{crate_name}', but no Cargo.toml found in tools/native/ or src/mios-rs/"
                ));
            }
        }
        if owned_crates == 0 && !is_exempt {
            findings.push(format!("category '{cat_name}' defines no crates"));
        }

        // Replaced scripts check: any script listed in `replaces` must NOT
        // exist on disk (per ADR-0021 / doc-rust-static-port.md: scripts are
        // deleted in the same commit that proves parity).
        for script_path in strings(table, &at, "replaces", &mut findings) {
            replaces_claims += 1;
            if root.join(&script_path).exists() {
                findings.push(format!(
                    "script '{script_path}' is listed in [rust.categories.{cat_name}].replaces but still exists on disk (must be deleted in same commit that proves parity)"
                ));
            }
        }

        // Script scope globs: must compile; dead globs surface after the
        // tracked-file listing is read below.
        let mut globs: Vec<(String, Regex)> = Vec::new();
        for glob in strings(table, &at, "scope", &mut findings) {
            match glob_to_regex(&glob) {
                Some(re) => globs.push((glob, re)),
                None => findings.push(format!(
                    "category '{cat_name}' has scope glob '{glob}' that does not compile"
                )),
            }
        }
        cats.insert(
            cat_name.clone(),
            Category {
                porting: !is_exempt,
                globs,
            },
        );
    }

    // --- projection: [build.native.categories.<role>].binaries -------------
    // The install tables are a projection of this registry: every destination
    // binary that has a binary target must be listed under its role's table, and
    // every entry of a role table must be claimed by a category (as binary or
    // crate) or named in the shrink-only `native_outside` list.
    let outside = strings(categories, REGISTRY, "native_outside", &mut findings);
    let mut listed: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (role, table) in native_roles.into_iter().flatten() {
        let at = format!("build.native.categories.{role}");
        match table.as_table() {
            Some(t) => {
                listed.insert(role, strings(t, &at, "binaries", &mut findings));
            }
            None => findings.push(format!("[{at}] is not a table")),
        }
    }
    for (cat, role, bin) in &projected {
        if !listed.get(role.as_str()).is_some_and(|l| l.contains(bin)) {
            findings.push(format!(
                "binary '{bin}' of category '{cat}' is not in [build.native.categories.{role}].binaries -- that table is projected from [rust.categories]"
            ));
        }
    }
    for (role, bins) in &listed {
        for bin in bins {
            if !claimed_names.contains(bin) && !outside.contains(bin) {
                findings.push(format!(
                    "[build.native.categories.{role}] lists '{bin}', which no [rust.categories] category claims -- claim it as binary/crates or list it in native_outside"
                ));
            }
        }
    }
    for bin in &outside {
        if claimed_names.contains(bin) {
            findings.push(format!(
                "[rust.categories].native_outside lists '{bin}', which a category now claims -- remove it (the list only shrinks)"
            ));
        }
    }

    if cats.is_empty() {
        findings.push(
            "[rust.categories] declares no categories -- the registry is the port plan, not a banner"
                .to_string(),
        );
    }

    // --- 2. every crate on disk must be registered ---------------------------
    let mut disk_crates: BTreeSet<String> = BTreeSet::new();
    for ws in ["tools/native", "src/mios-rs"] {
        let entries: Vec<std::fs::DirEntry> =
            match std::fs::read_dir(root.join(ws)).and_then(|d| d.collect()) {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(e) => return cannot_run(format!("crates of {ws} could not be listed: {e}")),
            };
        for entry in entries {
            let name = entry.file_name();
            if name != "target" && entry.path().join("Cargo.toml").is_file() {
                disk_crates.insert(name.to_string_lossy().to_string());
            }
        }
    }
    for disk_crate in &disk_crates {
        if !cataloged_crates.contains(disk_crate) {
            findings.push(format!(
                "crate '{disk_crate}' on disk is not registered in [rust.categories]"
            ));
        }
    }

    // --- 3. script ownership over the declared universe -----------------------
    let tracked = match tracked_files(root) {
        Ok(t) => t,
        Err(why) => return cannot_run(why),
    };

    for (name, cat) in &cats {
        for (glob, re) in &cat.globs {
            if !tracked.iter().any(|f| re.is_match(f)) {
                findings.push(format!(
                    "category '{name}' scope glob '{glob}' matches no tracked file -- a scope is coverage, not decoration"
                ));
            }
        }
    }

    // A link under a script's old name runs a compiled program or a script
    // counted at its own path.
    let is_link = |rel: &str| {
        std::fs::symlink_metadata(root.join(rel)).is_ok_and(|m| m.file_type().is_symlink())
    };
    let in_universe = |rel: &str| {
        is_script(rel)
            && !is_link(rel)
            && universe.iter().any(|p| {
                if p == "." {
                    !rel.contains('/')
                } else {
                    rel.starts_with(&format!("{}/", p.trim_end_matches('/')))
                }
            })
    };
    let universe_files: Vec<&String> = tracked.iter().filter(|f| in_universe(f)).collect();

    if universe_files.is_empty() && !universe.is_empty() {
        findings.push(
            "[rust.categories].universe covers no tracked script, so no ownership was checked"
                .to_string(),
        );
    }

    let mut unowned: Vec<&String> = Vec::new();
    let mut owned_porting = 0usize;
    let mut owned_exempt = 0usize;
    for file in &universe_files {
        let mut porting_owners: Vec<&str> = Vec::new();
        let mut exempt_owners: Vec<&str> = Vec::new();
        for (name, cat) in &cats {
            if cat.globs.iter().any(|(_, re)| re.is_match(file)) {
                if cat.porting {
                    porting_owners.push(name);
                } else {
                    exempt_owners.push(name);
                }
            }
        }
        if porting_owners.len() > 1 {
            findings.push(format!(
                "script '{}' is claimed by {} porting categories ({}) -- one script, one destination binary",
                file,
                porting_owners.len(),
                porting_owners.join(", ")
            ));
        }
        if !porting_owners.is_empty() {
            owned_porting += 1;
        } else if !exempt_owners.is_empty() {
            owned_exempt += 1;
        } else {
            unowned.push(file);
        }
    }

    if max_unowned >= 0 && unowned.len() as i64 > max_unowned {
        for f in unowned.iter().take(MAX_EXAMPLES) {
            findings.push(format!(
                "script '{}' is owned by no [rust.categories] entry -- give it a category scope; the ceiling only shrinks",
                f
            ));
        }
        if unowned.len() > MAX_EXAMPLES {
            findings.push(format!(
                "... and {} more unowned scripts (ceiling {})",
                unowned.len() - MAX_EXAMPLES,
                max_unowned
            ));
        }
    }

    let ok = findings.is_empty();
    let summary = if ok {
        format!(
            "{} crate(s) cataloged across {} categories; {} script(s) in universe: {} porting-owned, {} exempt, {} unowned (ceiling {}); {} replaces= claims verified absent",
            cataloged_crates.len(),
            cats.len(),
            universe_files.len(),
            owned_porting,
            owned_exempt,
            unowned.len(),
            max_unowned,
            replaces_claims,
        )
    } else {
        format!(
            "{} violation(s) in [rust.categories] ({} unowned of {} universe scripts, ceiling {})",
            findings.len(),
            unowned.len(),
            universe_files.len(),
            max_unowned,
        )
    };

    Report {
        check: CHECK.to_string(),
        ok,
        could_not_run: None,
        summary,
        findings,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const BASE: &str = r#"[rust.categories]
binaries = ["mios-serve"]
max_unowned = 0
universe = ["usr/libexec/mios/", "usr/lib/mios/", "."]
[rust.categories.owners]
port-lane = ["serve"]
agent-plane = ["ai-plane"]
[rust.categories.roles]
services = ["serve"]
exempt = ["ai-plane"]
[rust.categories.serve]
binary = "mios-serve"
scope = ["usr/libexec/mios/db/*.py"]
[rust.categories.ai-plane]
description = "python AI plane"
scope = ["usr/lib/mios/agent-pipe/**"]
[build.native.categories.services]
install_dir = "/usr/libexec/mios"
"#;
    const BINARY: &str = "binary = \"mios-serve\"\n";
    const INSTALL: &str = "install_dir = \"/usr/libexec/mios\"\n";
    const MAIN: &str = "tools/native/mios-serve/src/main.rs";
    const NO_CRATE: &str = "category 'serve' names binary 'mios-nope', which no crate builds (not built) -- mark the entry planned = \"task_N\" with the task that builds it";

    /// A repository holding BASE with `edits` (from, to) applied, plus `files`.
    fn repo(edits: &[(&str, &str)], files: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let mut toml = BASE.to_string();
        for (from, to) in edits {
            assert!(toml.contains(from), "nothing to edit: {from}");
            toml = toml.replacen(from, to, 1);
        }
        let shared = [
            (SSOT, toml.as_str()),
            (
                "tools/native/mios-serve/Cargo.toml",
                "[package]\n[[bin]]\nname = \"mios-second\"\n",
            ),
            ("usr/libexec/mios/db/backup.py", "x = 1\n"),
            ("usr/lib/mios/agent-pipe/server.py", "x = 1\n"),
        ];
        for (path, text) in shared.into_iter().chain(files.iter().map(|f| (*f, "\n"))) {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        // The universe is tracked files, so the fixture is a repository of itself.
        for args in [["init", "-q"], ["add", "-A"]] {
            let git = Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .status();
            assert!(git.unwrap().success());
        }
        dir
    }

    type Edits = &'static [(&'static str, &'static str)];

    #[test]
    fn registry_violations() {
        // (case, edits to BASE, files added, every finding)
        let rows: &[(&str, Edits, &[&str], &[&str])] = &[
            ("a valid registry", &[], &[], &[]),
            ("the registry deleted", &[(BASE, "meta = 1\n")], &[], &["[rust.categories] table is missing from usr/share/mios/mios.toml"]),
            ("no owner", &[("port-lane = [\"serve\"]\n", "")], &[], &["category 'serve' has no owner -- list it under one [rust.categories.owners] lane"]),
            (
                "two owners",
                &[("agent-plane = [\"ai-plane\"]", "agent-plane = [\"ai-plane\", \"serve\"]")],
                &[],
                &["category 'serve' is listed under 2 owners (port-lane, agent-plane) -- one category, one owner"],
            ),
            (
                "a bare category with its owner written inline",
                &[(INSTALL, "install_dir = \"/usr/libexec/mios\"\n[rust.categories.probe]\nowner = \"\"\n")],
                &[],
                &[
                    "category 'probe' declares owner inline -- [rust.categories.owners] lists every category under its lane",
                    "category 'probe' defines no crates",
                    "category 'probe' has no destination binary",
                    "category 'probe' has no owner -- list it under one [rust.categories.owners] lane",
                    "category 'probe' has no role specified -- list it under one [rust.categories.roles] role",
                ],
            ),
            (
                "facts declared elsewhere restated",
                &[(BINARY, "binary = \"mios-serve\"\nrole = \"services\"\ncrates = [\"mios-serve\"]\n")],
                &[],
                &[
                    "category 'serve' declares role inline -- [rust.categories.roles] lists every category under its role",
                    "category 'serve' lists its own destination crate 'mios-serve' -- binary already says so",
                ],
            ),
            (
                "a binary outside the allowed set",
                &[(BINARY, "binary = \"mios-nope\"\nplanned = \"task_1\"\ncrates = [\"mios-serve\"]\n")],
                &[],
                &["category 'serve' targets binary 'mios-nope', which [rust.categories].binaries does not list"],
            ),
            (
                "a binary no crate builds",
                &[("binaries = [\"mios-serve\"]", "binaries = [\"mios-nope\"]"), (BINARY, "binary = \"mios-nope\"\n")],
                &[],
                &[
                    "category 'serve' defines no crates",
                    NO_CRATE,
                    "crate 'mios-serve' on disk is not registered in [rust.categories]",
                ],
            ),
            (
                "a planned binary",
                &[
                    ("binaries = [\"mios-serve\"]", "binaries = [\"mios-nope\"]"),
                    (BINARY, "binary = \"mios-nope\"\nplanned = \"task_3206\"\ncrates = [\"mios-serve\"]\n"),
                ],
                &[],
                &[],
            ),
            (
                "a plan that names no task",
                &[
                    ("binaries = [\"mios-serve\"]", "binaries = [\"mios-nope\"]"),
                    (BINARY, "binary = \"mios-nope\"\nplanned = \"someday\"\ncrates = [\"mios-serve\"]\n"),
                ],
                &[],
                &[NO_CRATE],
            ),
            (
                "a crate on disk nobody registered",
                &[],
                &["src/mios-rs/stray/Cargo.toml"],
                &["crate 'stray' on disk is not registered in [rust.categories]"],
            ),
            (
                "a role without an install directory",
                &[(INSTALL, "")],
                &[],
                &["category 'serve' has role 'services', but [build.native.categories.services] declares no install_dir -- the role is where its binary installs"],
            ),
            ("the install table lists the binary", &[(INSTALL, "install_dir = \"/x\"\nbinaries = [\"mios-serve\"]\n")], &[MAIN], &[]),
            (
                "the install table dropped the binary",
                &[(INSTALL, "install_dir = \"/x\"\nbinaries = []\n")],
                &[MAIN],
                &["binary 'mios-serve' of category 'serve' is not in [build.native.categories.services].binaries -- that table is projected from [rust.categories]"],
            ),
            (
                "the install table lists a binary nobody claims",
                &[(INSTALL, "install_dir = \"/x\"\nbinaries = [\"mios-serve\", \"mios-planted\"]\n")],
                &[MAIN],
                &["[build.native.categories.services] lists 'mios-planted', which no [rust.categories] category claims -- claim it as binary/crates or list it in native_outside"],
            ),
            (
                "the install table lists the other programs of a claimed crate",
                &[(INSTALL, "install_dir = \"/x\"\nbinaries = [\"mios-serve\", \"mios-second\", \"mios-third\"]\n")],
                &[MAIN, "tools/native/mios-serve/src/bin/mios-third.rs"],
                &[],
            ),
            (
                "an unclaimed binary recorded as outside",
                &[
                    ("max_unowned = 0\n", "max_unowned = 0\nnative_outside = [\"mios-planted\"]\n"),
                    (INSTALL, "install_dir = \"/x\"\nbinaries = [\"mios-serve\", \"mios-planted\"]\n"),
                ],
                &[MAIN],
                &[],
            ),
            (
                "a claimed binary still recorded as outside",
                &[("max_unowned = 0\n", "max_unowned = 0\nnative_outside = [\"mios-serve\"]\n")],
                &[],
                &["[rust.categories].native_outside lists 'mios-serve', which a category now claims -- remove it (the list only shrinks)"],
            ),
            (
                "a scope that matches nothing",
                &[("db/*.py\"]", "db/*.py\", \"usr/libexec/mios/nowhere/*.py\"]")],
                &[],
                &["category 'serve' scope glob 'usr/libexec/mios/nowhere/*.py' matches no tracked file -- a scope is coverage, not decoration"],
            ),
            (
                "scripts over the ceiling, a name git would quote among them",
                &[],
                &["tool.ps1", "usr/lib/mios/caf\u{e9}.py"],
                &[
                    "script 'tool.ps1' is owned by no [rust.categories] entry -- give it a category scope; the ceiling only shrinks",
                    "script 'usr/lib/mios/caf\u{e9}.py' is owned by no [rust.categories] entry -- give it a category scope; the ceiling only shrinks",
                ],
            ),
            (
                "one script over the ceiling",
                &[],
                &["tool.ps1"],
                &["script 'tool.ps1' is owned by no [rust.categories] entry -- give it a category scope; the ceiling only shrinks"],
            ),
            ("an unowned script under the ceiling", &[("max_unowned = 0", "max_unowned = 1")], &["tool.ps1"], &[]),
            (
                "a replaced script still there",
                &[("db/*.py\"]\n", "db/*.py\"]\nreplaces = [\"usr/libexec/mios/db/backup.py\"]\n")],
                &[],
                &["script 'usr/libexec/mios/db/backup.py' is listed in [rust.categories.serve].replaces but still exists on disk (must be deleted in same commit that proves parity)"],
            ),
            (
                "two porting categories over one script",
                &[
                    ("port-lane = [\"serve\"]", "port-lane = [\"serve\", \"second\"]"),
                    ("services = [\"serve\"]", "services = [\"serve\", \"second\"]"),
                    ("[rust.categories.ai-plane]", "[rust.categories.second]\nbinary = \"mios-serve\"\nscope = [\"usr/libexec/mios/db/*.py\"]\n[rust.categories.ai-plane]"),
                ],
                &[],
                &["script 'usr/libexec/mios/db/backup.py' is claimed by 2 porting categories (second, serve) -- one script, one destination binary"],
            ),
            (
                "a universe that covers no script",
                &[("universe = [\"usr/libexec/mios/\", \"usr/lib/mios/\", \".\"]", "universe = [\"nowhere/\"]")],
                &[],
                &["[rust.categories].universe covers no tracked script, so no ownership was checked"],
            ),
            (
                "lists that cannot be read",
                &[("universe = [\"usr/libexec/mios/\", \"usr/lib/mios/\", \".\"]", "universe = [\"usr/libexec/mios/\", 7]"), (BINARY, "binary = \"mios-serve\"\ncrates = \"mios-serve\"\n")],
                &[],
                &["[rust.categories.serve].crates is not a list", "[rust.categories].universe holds a non-string entry"],
            ),
        ];
        let mut failed = Vec::new();
        for (name, edits, files, want) in rows {
            let report = check(repo(edits, files).path());
            let mut got = report.findings.clone();
            got.sort();
            if got != *want || report.ok != want.is_empty() || report.could_not_run.is_some() {
                failed.push(format!("{name}: {:?} {got:#?}", report.could_not_run));
            }
        }
        #[cfg(unix)]
        {
            // A script's old name linked to the compiled program is no script; its neighbour still is.
            let dir = repo(&[], &["usr/lib/mios/plain.py"]);
            let link = dir.path().join("usr/lib/mios/ported.py");
            std::os::unix::fs::symlink("../../bin/miosd", link).unwrap();
            let add = ["-C", dir.path().to_str().unwrap(), "add", "-A"];
            assert!(Command::new("git").args(add).status().unwrap().success());
            let got = check(dir.path()).findings;
            if got.len() != 1 || !got[0].starts_with("script 'usr/lib/mios/plain.py'") {
                failed.push(format!("a linked old name: {got:#?}"));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    /// Scope globs, and the inputs without which nothing is checked.
    #[test]
    fn globs_and_inputs() {
        let mut failed = Vec::new();
        for (glob, path, want) in [
            ("a/*/c.rs", "a/b/c.rs", true),
            ("a/*/c.rs", "a/b/d/c.rs", false),
            ("a/**/*.py", "a/x.py", true),
            ("a/**/*.py", "a/b/c/d.py", true),
            ("a/**/*.py", "b/a/x.py", false),
        ] {
            if glob_to_regex(glob).unwrap().is_match(path) != want {
                failed.push(format!("{glob} on {path}: wanted {want}"));
            }
        }
        type Break = fn(&Path);
        let inputs: [(&str, Break, &str); 4] = [
            (
                "no SSOT",
                |r| std::fs::remove_file(r.join(SSOT)).unwrap(),
                "mios.toml is missing",
            ),
            (
                "an SSOT that does not parse",
                |r| std::fs::write(r.join(SSOT), "[rust").unwrap(),
                "did not parse as valid TOML",
            ),
            (
                "no repository",
                |r| std::fs::remove_dir_all(r.join(".git")).unwrap(),
                "git ls-files failed",
            ),
            (
                "a workspace that cannot be listed",
                |r| {
                    std::fs::create_dir(r.join("src")).unwrap();
                    std::fs::write(r.join("src/mios-rs"), "").unwrap();
                },
                "crates of src/mios-rs could not be listed",
            ),
        ];
        for (name, break_it, want) in inputs {
            let dir = repo(&[], &[]);
            break_it(dir.path());
            let report = check(dir.path());
            if report.code() != 2
                || !report
                    .could_not_run
                    .as_deref()
                    .unwrap_or_default()
                    .contains(want)
            {
                failed.push(format!(
                    "{name}: {:?} {:?}",
                    report.could_not_run, report.findings
                ));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }
}
