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
            if present(root, &path)? {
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

    const BAKE: &str = "bake-refs-parity";
    const RAW: &str = "replaceme-mount-substitution";
    const ROOTFS: &str = "bib-rootfs-label-policy";
    const CONFIG: &str = "bib-config-mount";
    const BLADE: &str = "blade-reconcile-schema";

    #[derive(Debug)]
    enum Want {
        /// Clean, with this summary.
        Clean(&'static str),
        Finds(&'static [&'static str]),
        /// Part of why it could not run.
        CannotRun(&'static str),
    }
    use Want::{CannotRun, Clean, Finds};

    struct Row {
        case: &'static str,
        check: &'static str,
        files: &'static [(&'static str, &'static str)],
        /// Taken away once everything is tracked.
        gone: &'static [&'static str],
        want: Want,
    }

    const fn row(
        case: &'static str,
        check: &'static str,
        files: &'static [(&'static str, &'static str)],
        want: Want,
    ) -> Row {
        Row {
            case,
            check,
            files,
            gone: &[],
            want,
        }
    }

    const fn without(gone: &'static [&'static str], row: Row) -> Row {
        Row { gone, ..row }
    }

    fn run(row: &Row) -> Check {
        let tmp = tempfile::tempdir().unwrap();
        for (file, body) in row.files {
            let path = tmp.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        for args in [["init", "-q"], ["add", "-A"]] {
            let git = Command::new("git")
                .arg("-C")
                .arg(tmp.path())
                .args(args)
                .status();
            assert!(git.unwrap().success());
        }
        for gone in row.gone {
            let path = tmp.path().join(gone);
            if path.is_dir() {
                std::fs::remove_dir_all(path).unwrap();
            } else {
                std::fs::remove_file(path).unwrap();
            }
        }
        let check = CHECKS.iter().find(|c| c.0 == row.check).unwrap().1;
        check(&Ctx {
            root: tmp.path().to_owned(),
            args: Vec::new(),
        })
    }

    fn assert_rows(rows: &[Row]) {
        let mut failed = Vec::new();
        for row in rows {
            let got = run(row);
            let right = match (&got.cannot_run, &row.want) {
                (None, Clean(summary)) => got.findings.is_empty() && got.summary == *summary,
                (None, Finds(findings)) => got.findings == *findings,
                (Some(why), CannotRun(part)) => why.contains(part),
                _ => false,
            };
            if !right {
                failed.push(format!(
                    "{}, {}: got {got:#?}, want {:#?}",
                    row.check, row.case, row.want
                ));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    #[test]
    fn justfile_recipes_build_disks_as_declared() {
        const RAW_OK: &str = "no Justfile recipe mounts a format recipe or a placeholder raw";
        const ROOTFS_OK: &str = "every image-builder recipe names an approved rootfs type";
        const CONFIG_OK: &str =
            "every image-builder recipe mounts one config and every artifact config parses";
        const ISO: (&str, &str) = (
            SSOT,
            "[deploy.formats.iso]\nrecipe = \"config/artifacts/iso.toml\"\n",
        );
        const BIB: &str = "config/artifacts/bib.toml";
        const MOUNTS_BIB: (&str, &str) = (
            "Justfile",
            "x := \"1\"\nraw:\n    podman run -v ./config/artifacts/bib.toml:/config.toml\n",
        );
        const BUILDS_BIB: (&str, &str) = (
            "Justfile",
            "raw:\n    {{BIB}} -v ./config/artifacts/bib.toml:/config.toml:ro\n",
        );
        const TRACKED_GONE: &str = "Justfile is tracked but missing from the worktree";
        assert_rows(&[
            row("the shared recipe may be mounted", RAW, &[ISO, (BIB, "a = 1\n"), MOUNTS_BIB], Clean(RAW_OK)),
            row(
                "a format recipe, a placeholder and a substitution",
                RAW,
                &[
                    ISO,
                    (BIB, "password = \"REPLACEME\"\n"),
                    ("Justfile", "iso: raw\n    podman run -v ./config/artifacts/iso.toml:/config.toml -v config/artifacts/bib.toml:/x\nraw:\n    sed 's/REPLACE/x/' f\n"),
                ],
                Finds(&[
                    "[replaceme-drift] Recipe 'iso' mounts the [deploy.formats.iso] recipe 'iso.toml' raw, so the disk gets no account or credential -- build it with `miosd artifact-build iso`",
                    "[replaceme-drift] Recipe 'iso' mounts 'bib.toml', which carries a REPLACE placeholder",
                    "[replaceme-drift] Recipe 'raw' sed-substitutes a credential placeholder; credentials are rendered by miosd artifact-build",
                ]),
            ),
            without(&[BIB], row("a mounted config is gone", RAW, &[ISO, (BIB, "a = 1\n"), MOUNTS_BIB], CannotRun("config/artifacts/bib.toml is tracked but missing from the worktree"))),
            without(&[SSOT], row("the SSOT is gone", RAW, &[ISO, MOUNTS_BIB], CannotRun("usr/share/mios/mios.toml is tracked but missing from the worktree"))),
            without(&["Justfile"], row("the Justfile is gone", RAW, &[MOUNTS_BIB], CannotRun(TRACKED_GONE))),
            row("there never was a Justfile", RAW, &[], Clean(NO_JUSTFILE)),
            without(&[".git"], row("no Justfile outside git", RAW, &[], Clean(NO_JUSTFILE))),
            row(
                "an approved rootfs",
                ROOTFS,
                &[("Justfile", "BIB := \"bootc-image-builder\"\nraw:\n    {{BIB}} --rootfs ext4\nother:\n    @echo hi\n")],
                Clean(ROOTFS_OK),
            ),
            row(
                "no rootfs, a wrong one and one that is no name",
                ROOTFS,
                &[("Justfile", "a:\n    {{BIB}} --type raw\nb:\n    bootc-image-builder --rootfs vfat\nc:\n    {{BIB}} --rootfs {{FS}}\nd:\n    podman run bootc-image-builder build --type raw localhost/x\ne:\n    {{BIB}} build --type raw --rootfs vfat localhost/x\n")],
                Finds(&[
                    "[bib-rootfs-drift] Recipe 'a' calls BIB without mandatory --rootfs flag",
                    "[bib-rootfs-drift] Recipe 'b' uses unapproved or missing rootfs type 'vfat' (must be ext4/xfs/btrfs)",
                    "[bib-rootfs-drift] Recipe 'c' uses unapproved or missing rootfs type 'missing' (must be ext4/xfs/btrfs)",
                    "[bib-rootfs-drift] Recipe 'd' calls BIB without mandatory --rootfs flag",
                    "[bib-rootfs-drift] Recipe 'e' uses unapproved or missing rootfs type 'vfat' (must be ext4/xfs/btrfs)",
                ]),
            ),
            without(&["Justfile"], row("the Justfile is gone", ROOTFS, &[MOUNTS_BIB], CannotRun(TRACKED_GONE))),
            row("one config that parses", CONFIG, &[BUILDS_BIB, (BIB, "a = 1\n")], Clean(CONFIG_OK)),
            row(
                "a byte-order mark",
                CONFIG,
                &[BUILDS_BIB, (BIB, "\u{feff}a = 1\n")],
                Finds(&["[bib-config-drift] Invalid TOML syntax in bib.toml: starts with a byte-order mark"]),
            ),
            row(
                "a config that does not parse, two mounts and none",
                CONFIG,
                &[
                    (BIB, "a = = 1\n"),
                    ("Justfile", "a:\n    {{BIB}} -v x:/config.toml -v y:/config.json\nb:\n    {{BIB}} --type raw\n"),
                ],
                Finds(&[
                    "[bib-config-drift] Invalid TOML syntax in bib.toml: TOML parse error at line 1, column 5\n  |\n1 | a = = 1\n  |     ^\ninvalid string\nexpected `\"`, `'`",
                    "[bib-config-drift] Recipe 'a' must mount exactly ONE /config.toml (found 2)",
                    "[bib-config-drift] Recipe 'b' must mount exactly ONE /config.toml (found 0)",
                ]),
            ),
            without(&["Justfile"], row("the Justfile is gone", CONFIG, &[MOUNTS_BIB], CannotRun(TRACKED_GONE))),
        ]);
    }

    #[test]
    fn baker_defaults_and_merge_rules_agree_with_the_ssot() {
        const SHELL: (&str, &str) = (SSOT, "[build.bake_refs]\nshell = \"main\"\n");
        const MATCHES: (&str, &str) = (
            "automation/a.sh",
            "R=\"${MIOS_BUILD_BAKE_REFS_SHELL:-main}\"\nX=${MIOS_BUILD_BAKE_REFS_OTHER:-x}\n",
        );
        const BAKE_OK: &str = "every baker default matches [build.bake_refs]";
        const EVENT_ON: (&str, &str) = (SSOT, "[blade.reconcile]\nenabled = true\nevent = \"x\"\n");
        const SQL: &str = "usr/share/mios/postgres/schema-init.sql";
        const NO_ENABLED: &str = "[blade.reconcile] has no `enabled` key -- an implied default is indistinguishable from a forgotten one, and this table decides whether partitioned writes are permitted";
        const REMEDY: &str = "Land task_2239 (origin_node + logical_ts) or set [blade.reconcile].enabled = false until it does.";
        assert_rows(&[
            row("a default that matches, and one the SSOT lacks", BAKE, &[SHELL, MATCHES], Clean(BAKE_OK)),
            row("no default at all", BAKE, &[SHELL, ("automation/a.sh", "true\n")], Clean(BAKE_OK)),
            row(
                "a stale default",
                BAKE,
                &[SHELL, ("automation/a.sh", "R=\"${MIOS_BUILD_BAKE_REFS_SHELL:-v1}\"\n")],
                Finds(&["automation/a.sh: MIOS_BUILD_BAKE_REFS_SHELL default 'v1' != SSOT 'main'"]),
            ),
            row("no SSOT", BAKE, &[MATCHES], CannotRun("a required SSOT file is missing, so nothing was compared")),
            without(&[".git"], row("a tree git will not search", BAKE, &[SHELL, MATCHES], CannotRun("git grep exit 128 ("))),
            without(&["automation"], row("the bakers are gone", BAKE, &[SHELL, MATCHES], CannotRun("automation is tracked but missing from the worktree"))),
            row(
                "a rule without a table and a table without provenance",
                BLADE,
                &[
                    (SSOT, "[blade.reconcile]\nenabled = true\nevent = \"append-ordered\"\nabsent = \"x\"\n"),
                    (SQL, "CREATE TABLE IF NOT EXISTS event (\n  id int\n);\nCREATE TABLE t (\n origin_node text\n);\n"),
                ],
                Finds(&[
                    "enabled = true but schema-init.sql declares no table 'absent'",
                    "table 'event' has no origin_node column, so a merged row cannot be attributed to the partition that wrote it",
                    "table 'event' has no logical_ts column, so append-ordered and last-writer-wins have nothing to order by",
                    REMEDY,
                ]),
            ),
            row(
                "a table with provenance",
                BLADE,
                &[EVENT_ON, (SQL, "CREATE TABLE IF NOT EXISTS event (\n  origin_node text,\n  logical_ts bigint\n);\n")],
                Clean("all 1 merge rule table(s) carry provenance and a logical clock"),
            ),
            row("no schema", BLADE, &[EVENT_ON], Finds(&["enabled = true but schema-init.sql declares no table 'event'", REMEDY])),
            row(
                "divergence is off",
                BLADE,
                &[(SSOT, "[blade.reconcile]\nenabled = false\nevent = \"x\"\n")],
                Clean("[blade-reconcile] divergence disabled; 1 merge rule(s) declared, schema prerequisite not yet required"),
            ),
            row("no enabled key", BLADE, &[(SSOT, "[blade]\n")], Finds(&[NO_ENABLED])),
            row("no SSOT", BLADE, &[], CannotRun("a required SSOT file is missing, so nothing was compared")),
        ]);
    }
}
