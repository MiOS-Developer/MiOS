// AI-hint: Checks that bake-ref defaults, Justfile disk-image recipes and the blade merge tables agree with mios.toml and the files they name.
// AI-related: src/mios-rs/mios-gate/src/port/mod.rs, automation/98-drift-checks.sh, usr/share/mios/mios.toml, Justfile, config/artifacts, usr/share/mios/postgres/schema-init.sql
use super::support::{at, present, repr, text, text_lossy, Check, SSOT};
use regex::Regex;
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

pub const CHECKS: &[super::Named] = &[
    ("bake-refs-parity", |c| or_cannot_run(bake_refs(&c.root))),
    ("replaceme-mount-substitution", |c| {
        or_cannot_run(raw_mounts(&c.root))
    }),
    ("bib-rootfs-label-policy", |c| {
        or_cannot_run(rootfs_types(&c.root))
    }),
    ("bib-config-mount", |c| {
        or_cannot_run(config_mounts(&c.root))
    }),
    ("blade-reconcile-schema", |c| {
        or_cannot_run(reconcile_schema(&c.root))
    }),
];
pub const TOOLS: &[super::Tool] = &[];

const NO_JUSTFILE: &str = "this tree has no Justfile, so there is no recipe to check";

fn or_cannot_run(outcome: Result<Check, String>) -> Check {
    outcome.unwrap_or_else(Check::cannot_run)
}

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

/// A TOML file; tomllib refuses a byte-order mark, which the toml crate skips.
fn toml_table(path: &Path) -> Result<toml::Table, String> {
    let text = text(path)?;
    if text.starts_with('\u{feff}') {
        return Err("starts with a byte-order mark".into());
    }
    text.parse::<toml::Table>().map_err(|e| e.to_string())
}

fn ssot(root: &Path) -> Result<toml::Value, String> {
    toml_table(&root.join(SSOT))
        .map(toml::Value::Table)
        .map_err(|e| format!("{SSOT}: {e}"))
}

/// The table at `dotted`, None when absent; any other type is an error.
fn table<'a>(ssot: &'a toml::Value, dotted: &str) -> Result<Option<&'a toml::Table>, String> {
    let mut found = ssot.as_table();
    for key in dotted.split('.') {
        let Some(value) = found.and_then(|t| t.get(key)) else {
            return Ok(None);
        };
        found = Some(
            value
                .as_table()
                .ok_or_else(|| format!("{SSOT}: {key} in [{dotted}] is not a table"))?,
        );
    }
    Ok(found)
}

/// Line ends as Python's text mode reads them.
fn unix_lines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// (name, body) of every Justfile recipe whose name is directly followed by a colon; a recipe with
/// parameters stays in the body of the one before it. None when this tree never had a Justfile.
fn recipes(root: &Path) -> Result<Option<Vec<(String, String)>>, String> {
    let justfile = root.join("Justfile");
    if !present(root, &justfile)? {
        return Ok(None);
    }
    let content = unix_lines(&text(&justfile)?);
    let mut blocks = Vec::new();
    let mut start = 0;
    for header in regex(r"\n[a-zA-Z0-9_-]+:")?.find_iter(&content) {
        blocks.push(&content[start..header.start()]);
        start = header.start() + 1;
    }
    blocks.push(&content[start..]);
    let recipe = |block: &&str| {
        let block = block.trim();
        let (header, body) = block.split_once('\n').unwrap_or((block, ""));
        let (name, _) = header.split_once(':')?;
        Some((name.trim().to_owned(), body.to_owned()))
    };
    Ok(Some(blocks.iter().filter_map(recipe).collect()))
}

fn builds_an_image(body: &str) -> bool {
    body.contains("{{BIB}}") || body.contains("bootc-image-builder")
}

fn bake_refs(root: &Path) -> Result<Check, String> {
    if !root.join(SSOT).is_file() {
        return Err(
            "check_bake_refs_parity: a required SSOT file is missing, so nothing was compared"
                .into(),
        );
    }
    let ssot = ssot(root)?;
    let refs = table(&ssot, "build.bake_refs")?;
    present(root, &root.join("automation"))?;

    let at_root = root.display();
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["grep", "-E", "MIOS_BUILD_BAKE_REFS_[A-Z0-9_]+:-", "--"])
        .arg("automation/")
        .output()
        .map_err(|e| {
            format!("check_bake_refs_parity: git could not be run in {at_root} ({e}), so no baker default was compared")
        })?;
    // git grep exits 1 when nothing matches, which is a legitimate tree.
    let code = out.status.code().unwrap_or(-1);
    if !matches!(code, 0 | 1) {
        let why = String::from_utf8_lossy(&out.stderr);
        let why = match why.trim() {
            "" => "no message",
            why => why,
        };
        return Err(format!("check_bake_refs_parity: git grep exit {code} ({why}), so no baker default was compared"));
    }
    let listing = String::from_utf8(out.stdout).map_err(|e| format!("git grep output: {e}"))?;

    let default = regex(r#"MIOS_BUILD_BAKE_REFS_([A-Z0-9_]+):-([^}"']+)"#)?;
    let mut findings = Vec::new();
    for line in listing.lines() {
        let Some(found) = default.captures(line) else {
            continue;
        };
        let (key, literal) = (&found[1], found[2].trim());
        let Some(value) = refs.and_then(|r| r.get(&key.to_lowercase())) else {
            continue;
        };
        let value = value.as_str().map_or_else(|| repr(value), str::to_owned);
        let value = value.trim();
        if literal != value {
            let file = line.split(':').next().unwrap_or(line);
            findings.push(format!(
                "{file}: MIOS_BUILD_BAKE_REFS_{key} default '{literal}' != SSOT '{value}'"
            ));
        }
    }
    Ok(Check::of(
        findings,
        "every baker default matches [build.bake_refs]",
    ))
}

fn raw_mounts(root: &Path) -> Result<Check, String> {
    let Some(recipes) = recipes(root)? else {
        return Ok(Check::pass(NO_JUSTFILE));
    };
    // miosd artifact-build puts a disk's account and credential into its format recipe, so a raw
    // mount of one ships a disk without them.
    let mut rendered = BTreeSet::new();
    if present(root, &root.join(SSOT))? {
        let ssot = ssot(root)?;
        for (format, spec) in table(&ssot, "deploy.formats")?.into_iter().flatten() {
            let Some(recipe) = spec.get("recipe") else {
                continue;
            };
            let recipe = recipe.as_str().ok_or_else(|| {
                format!("{SSOT}: [deploy.formats.{format}].recipe is not a string")
            })?;
            if let Some(base) = recipe.rsplit('/').next() {
                rendered.insert((base.to_owned(), format.clone()));
            }
        }
    }

    let mount = regex(r"-v\s+\.?/?config/artifacts/([a-zA-Z0-9_.-]+\.toml)")?;
    let substitution = regex(r"sed\b[^\n]*REPLACE")?;
    let mut findings = Vec::new();
    for (name, body) in &recipes {
        for found in mount.captures_iter(body) {
            let cfg = &found[1];
            for (_, format) in rendered.iter().filter(|(base, _)| base == cfg) {
                findings.push(format!(
                    "[replaceme-drift] Recipe '{name}' mounts the [deploy.formats.{format}] recipe '{cfg}' raw, so the disk gets no account or credential -- build it with `miosd artifact-build {format}`"
                ));
            }
            let path = root.join("config/artifacts").join(cfg);
            if path.is_file() {
                let config = text_lossy(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                // Undecodable bytes do not hide a placeholder they split.
                if config.replace('\u{fffd}', "").contains("REPLACE") {
                    findings.push(format!("[replaceme-drift] Recipe '{name}' mounts '{cfg}', which carries a REPLACE placeholder"));
                }
            }
        }
        if substitution.is_match(body) {
            findings.push(format!("[replaceme-drift] Recipe '{name}' sed-substitutes a credential placeholder; credentials are rendered by miosd artifact-build"));
        }
    }
    Ok(Check::of(
        findings,
        "no Justfile recipe mounts a format recipe or a placeholder raw",
    ))
}

fn rootfs_types(root: &Path) -> Result<Check, String> {
    let Some(recipes) = recipes(root)? else {
        return Ok(Check::pass(NO_JUSTFILE));
    };
    let rootfs = regex(r"--rootfs\s+([a-zA-Z0-9]+)")?;
    let mut findings = Vec::new();
    for (name, body) in recipes.iter().filter(|(name, _)| !name.starts_with('#')) {
        let lines: Vec<_> = body.split('\n').filter(|l| !l.contains(":=")).collect();
        let body = lines.join("\n");
        if !builds_an_image(&body) {
            continue;
        }
        if !body.contains("--rootfs") {
            findings.push(format!(
                "[bib-rootfs-drift] Recipe '{name}' calls BIB without mandatory --rootfs flag"
            ));
            continue;
        }
        let fs = rootfs.captures(&body).map(|c| c[1].to_owned());
        let fs = fs.as_deref().unwrap_or("missing");
        if !["ext4", "xfs", "btrfs"].contains(&fs) {
            findings.push(format!("[bib-rootfs-drift] Recipe '{name}' uses unapproved or missing rootfs type '{fs}' (must be ext4/xfs/btrfs)"));
        }
    }
    Ok(Check::of(
        findings,
        "every image-builder recipe names an approved rootfs type",
    ))
}

fn config_mounts(root: &Path) -> Result<Check, String> {
    let Some(recipes) = recipes(root)? else {
        return Ok(Check::pass(NO_JUSTFILE));
    };
    let mut findings = Vec::new();
    let artifacts = root.join("config/artifacts");
    if present(root, &artifacts)? {
        let unreadable = |e| format!("{}: {e}", artifacts.display());
        let mut configs = Vec::new();
        for entry in std::fs::read_dir(&artifacts).map_err(unreadable)? {
            let name = entry.map_err(unreadable)?.file_name();
            let name = name.to_string_lossy().into_owned();
            if name.ends_with(".toml") && !name.starts_with('.') {
                configs.push(name);
            }
        }
        configs.sort();
        for name in configs {
            if let Err(e) = toml_table(&artifacts.join(&name)) {
                findings.push(format!(
                    "[bib-config-drift] Invalid TOML syntax in {name}: {}",
                    e.trim_end()
                ));
            }
        }
    }

    let mount = regex(r"-v\s+\S+:/config\.(toml|json)")?;
    let plain = regex(r"^[a-zA-Z0-9_-]+$")?;
    for (name, body) in &recipes {
        let mounts = mount.find_iter(body).count();
        if plain.is_match(name) && builds_an_image(body) && mounts != 1 {
            findings.push(format!("[bib-config-drift] Recipe '{name}' must mount exactly ONE /config.toml (found {mounts})"));
        }
    }
    Ok(Check::of(
        findings,
        "every image-builder recipe mounts one config and every artifact config parses",
    ))
}

fn reconcile_schema(root: &Path) -> Result<Check, String> {
    if !root.join(SSOT).is_file() {
        return Err("check_blade_reconcile_schema: a required SSOT file is missing, so nothing was compared".into());
    }
    let ssot = ssot(root)?;
    let Some(enabled) = at(&ssot, "blade.reconcile.enabled") else {
        return Ok(Check::of(
            vec!["[blade.reconcile] has no `enabled` key -- an implied default is indistinguishable from a forgotten one, and this table decides whether partitioned writes are permitted".into()],
            "",
        ));
    };
    let rules: BTreeSet<_> = table(&ssot, "blade.reconcile")?
        .into_iter()
        .flat_map(toml::Table::keys)
        .filter(|k| *k != "enabled")
        .collect();
    // Every value Python counts as false.
    if ["False", "0", "0.0", "-0.0", "''", "[]", "{}"].contains(&repr(enabled).as_str()) {
        return Ok(Check::pass(format!(
            "[blade-reconcile] divergence disabled; {} merge rule(s) declared, schema prerequisite not yet required",
            rules.len()
        )));
    }

    let path = root.join("usr/share/mios/postgres/schema-init.sql");
    let sql = if path.is_file() {
        unix_lines(&text_lossy(&path).map_err(|e| format!("{}: {e}", path.display()))?)
    } else {
        String::new()
    };
    let origin = regex(r"\borigin_node\b")?;
    let clock = regex(r"\b(logical_ts|logical_clock)\b")?;
    let mut findings = Vec::new();
    for rule in &rules {
        let create = regex(&format!(
            r"(?s)CREATE TABLE IF NOT EXISTS\s+{}\s*\((.*?)\n\);",
            regex::escape(rule)
        ))?;
        let Some(found) = create.captures(&sql) else {
            findings.push(format!(
                "enabled = true but schema-init.sql declares no table '{rule}'"
            ));
            continue;
        };
        if !origin.is_match(&found[1]) {
            findings.push(format!("table '{rule}' has no origin_node column, so a merged row cannot be attributed to the partition that wrote it"));
        }
        if !clock.is_match(&found[1]) {
            findings.push(format!("table '{rule}' has no logical_ts column, so append-ordered and last-writer-wins have nothing to order by"));
        }
    }
    if !findings.is_empty() {
        findings.push("Land task_2239 (origin_node + logical_ts) or set [blade.reconcile].enabled = false until it does.".into());
    }
    Ok(Check::of(
        findings,
        format!(
            "all {} merge rule table(s) carry provenance and a logical clock",
            rules.len()
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::super::support::Ctx;
    use super::*;

    fn git_add(root: &Path) {
        for args in [["init", "-q"], ["add", "-A"]] {
            let git = Command::new("git").arg("-C").arg(root).args(args).status();
            assert!(git.unwrap().success());
        }
    }

    fn run(name: &str, files: &[(&str, &str)]) -> Check {
        let tmp = tempfile::tempdir().unwrap();
        for (file, body) in files {
            let path = tmp.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        git_add(tmp.path());
        let check = CHECKS.iter().find(|c| c.0 == name).unwrap().1;
        check(&Ctx {
            root: tmp.path().to_owned(),
            args: Vec::new(),
        })
    }

    fn findings(name: &str, files: &[(&str, &str)]) -> Vec<String> {
        let check = run(name, files);
        assert_eq!(check.cannot_run, None);
        check.findings
    }

    #[test]
    fn bake_ref_defaults_match_the_ssot() {
        let ssot = (SSOT, "[build.bake_refs]\nshell = \"main\"\n");
        let clean = (
            "automation/a.sh",
            "R=\"${MIOS_BUILD_BAKE_REFS_SHELL:-main}\"\nX=${MIOS_BUILD_BAKE_REFS_OTHER:-x}\n",
        );
        assert_eq!(findings("bake-refs-parity", &[ssot, clean]), [""; 0]);
        let stale = (
            "automation/a.sh",
            "R=\"${MIOS_BUILD_BAKE_REFS_SHELL:-v1}\"\n",
        );
        assert_eq!(
            findings("bake-refs-parity", &[ssot, stale]),
            ["automation/a.sh: MIOS_BUILD_BAKE_REFS_SHELL default 'v1' != SSOT 'main'"]
        );
        assert!(run("bake-refs-parity", &[clean]).cannot_run.is_some());
    }

    #[test]
    fn format_recipes_and_placeholders_are_not_mounted_raw() {
        let ssot = (
            SSOT,
            "[deploy.formats.iso]\nrecipe = \"config/artifacts/iso.toml\"\n",
        );
        let bib = ("config/artifacts/bib.toml", "a = 1\n");
        let clean = (
            "Justfile",
            "x := \"1\"\nraw:\n    podman run -v ./config/artifacts/bib.toml:/config.toml\n",
        );
        let name = "replaceme-mount-substitution";
        assert_eq!(findings(name, &[ssot, bib, clean]), [""; 0]);
        let broken = ("Justfile", "iso: raw\n    podman run -v ./config/artifacts/iso.toml:/config.toml -v config/artifacts/bib.toml:/x\nraw:\n    sed 's/REPLACE/x/' f\n");
        let placeholder = ("config/artifacts/bib.toml", "password = \"REPLACEME\"\n");
        assert_eq!(
            findings(name, &[ssot, placeholder, broken]),
            [
                "[replaceme-drift] Recipe 'iso' mounts the [deploy.formats.iso] recipe 'iso.toml' raw, so the disk gets no account or credential -- build it with `miosd artifact-build iso`",
                "[replaceme-drift] Recipe 'iso' mounts 'bib.toml', which carries a REPLACE placeholder",
                "[replaceme-drift] Recipe 'raw' sed-substitutes a credential placeholder; credentials are rendered by miosd artifact-build",
            ]
        );
    }

    #[test]
    fn image_builder_recipes_name_an_approved_rootfs() {
        let name = "bib-rootfs-label-policy";
        let clean = "BIB := \"bootc-image-builder\"\nraw:\n    {{BIB}} --rootfs ext4\nother:\n    @echo hi\n";
        assert_eq!(findings(name, &[("Justfile", clean)]), [""; 0]);
        let broken = "a:\n    {{BIB}} --type raw\nb:\n    bootc-image-builder --rootfs vfat\nc:\n    {{BIB}} --rootfs {{FS}}\n";
        assert_eq!(
            findings(name, &[("Justfile", broken)]),
            [
                "[bib-rootfs-drift] Recipe 'a' calls BIB without mandatory --rootfs flag",
                "[bib-rootfs-drift] Recipe 'b' uses unapproved or missing rootfs type 'vfat' (must be ext4/xfs/btrfs)",
                "[bib-rootfs-drift] Recipe 'c' uses unapproved or missing rootfs type 'missing' (must be ext4/xfs/btrfs)",
            ]
        );
    }

    #[test]
    fn image_builder_recipes_mount_one_config_that_parses() {
        let name = "bib-config-mount";
        let clean = (
            "Justfile",
            "raw:\n    {{BIB}} -v ./config/artifacts/bib.toml:/config.toml:ro\n",
        );
        let config = "config/artifacts/bib.toml";
        assert_eq!(findings(name, &[clean, (config, "a = 1\n")]), [""; 0]);
        assert_eq!(
            findings(name, &[clean, (config, "\u{feff}a = 1\n")]).len(),
            1
        );
        let broken = (
            "Justfile",
            "a:\n    {{BIB}} -v x:/config.toml -v y:/config.json\nb:\n    {{BIB}} --type raw\n",
        );
        let found = findings(name, &[broken, (config, "a = = 1\n")]);
        assert!(found[0].starts_with("[bib-config-drift] Invalid TOML syntax in bib.toml: "));
        assert_eq!(
            found[1..],
            [
                "[bib-config-drift] Recipe 'a' must mount exactly ONE /config.toml (found 2)",
                "[bib-config-drift] Recipe 'b' must mount exactly ONE /config.toml (found 0)",
            ]
        );
    }

    #[test]
    fn merge_rule_tables_carry_provenance_when_divergence_is_on() {
        let name = "blade-reconcile-schema";
        let on = (
            SSOT,
            "[blade.reconcile]\nenabled = true\nevent = \"append-ordered\"\nabsent = \"x\"\n",
        );
        let schema = "usr/share/mios/postgres/schema-init.sql";
        let bare = (
            schema,
            "CREATE TABLE IF NOT EXISTS event (\n  id int\n);\nCREATE TABLE t (\n origin_node text\n);\n",
        );
        assert_eq!(
            findings(name, &[on, bare]),
            [
                "enabled = true but schema-init.sql declares no table 'absent'",
                "table 'event' has no origin_node column, so a merged row cannot be attributed to the partition that wrote it",
                "table 'event' has no logical_ts column, so append-ordered and last-writer-wins have nothing to order by",
                "Land task_2239 (origin_node + logical_ts) or set [blade.reconcile].enabled = false until it does.",
            ]
        );
        let one = (SSOT, "[blade.reconcile]\nenabled = true\nevent = \"x\"\n");
        let full = (
            schema,
            "CREATE TABLE IF NOT EXISTS event (\n  origin_node text,\n  logical_ts bigint\n);\n",
        );
        assert_eq!(findings(name, &[one, full]), [""; 0]);
        let off = (SSOT, "[blade.reconcile]\nenabled = false\nevent = \"x\"\n");
        assert_eq!(run(name, &[off]).summary, "[blade-reconcile] divergence disabled; 1 merge rule(s) declared, schema prerequisite not yet required");
        assert_eq!(findings(name, &[(SSOT, "[blade]\n")]).len(), 1);
    }

    #[test]
    fn a_tracked_justfile_that_is_gone_is_not_clean() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(matches!(recipes(tmp.path()), Ok(None)));
        std::fs::write(tmp.path().join("Justfile"), "a:\n").unwrap();
        git_add(tmp.path());
        std::fs::remove_file(tmp.path().join("Justfile")).unwrap();
        assert!(recipes(tmp.path()).is_err());
    }
}
