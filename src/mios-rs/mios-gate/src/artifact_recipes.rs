// AI-hint: Fails when a committed artifact recipe carries a placeholder or a credential; a disk's credential is rendered from the operator at build time by miosd artifact-build, never stored in a recipe.
// AI-related: config/artifacts/, usr/share/mios/mios.toml, src/mios-rs/mios-build/src/artifacts.rs, src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs

use crate::Report;
use mios_build::artifacts::{KICKSTART_CREDENTIALS, PLACEHOLDER};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const CHECK: &str = "artifact-recipes";

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

/// The recipes [deploy.formats] names: the shared one and every format's.
fn named_recipes(root: &Path, ssot: &toml::Value) -> BTreeSet<PathBuf> {
    let formats = ssot.get("deploy").and_then(|d| d.get("formats"));
    let mut named: Vec<&str> = Vec::new();
    if let Some(shared) = formats
        .and_then(|f| f.get("shared_recipe"))
        .and_then(toml::Value::as_str)
    {
        named.push(shared);
    }
    for spec in formats
        .and_then(toml::Value::as_table)
        .into_iter()
        .flat_map(|t| t.values())
    {
        if let Some(recipe) = spec.get("recipe").and_then(toml::Value::as_str) {
            named.push(recipe);
        }
    }
    named
        .into_iter()
        .filter(|r| !r.trim().is_empty())
        .map(|r| root.join(r))
        .collect()
}

/// What one recipe commits that it must not.
fn violations(rel: &str, body: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (n, line) in body.lines().enumerate() {
        if line.contains(PLACEHOLDER) {
            out.push(format!(
                "{rel}:{}: carries a {PLACEHOLDER} placeholder, which a build would bake into the disk",
                n + 1
            ));
        }
    }
    let doc = match body.parse::<toml::Value>() {
        Ok(doc) => doc,
        Err(e) => {
            out.push(format!("{rel}: does not parse as TOML: {e}"));
            return out;
        }
    };
    let customizations = doc.get("customizations");
    let users = match customizations.and_then(|c| c.get("user")) {
        Some(toml::Value::Array(users)) => users.as_slice(),
        Some(one) => std::slice::from_ref(one),
        None => &[],
    };
    for (i, user) in users.iter().enumerate() {
        for field in ["password", "key"] {
            if user.get(field).is_some() {
                out.push(format!(
                    "{rel}: customizations.user[{i}].{field} is a committed credential; \
                     miosd artifact-build renders it from the operator"
                ));
            }
        }
    }
    if let Some(contents) = customizations
        .and_then(|c| c.get("installer"))
        .and_then(|i| i.get("kickstart"))
        .and_then(|k| k.get("contents"))
        .and_then(toml::Value::as_str)
    {
        for line in contents.lines() {
            let command = line.split_whitespace().next().unwrap_or("");
            if KICKSTART_CREDENTIALS.contains(&command) {
                out.push(format!(
                    "{rel}: kickstart `{command}` is a committed account or credential; \
                     miosd artifact-build renders it from [identity] and the operator"
                ));
            }
        }
    }
    out
}

pub fn check(root: &Path) -> Report {
    let ssot_path = root.join("usr/share/mios/mios.toml");
    let Ok(text) = std::fs::read_to_string(&ssot_path) else {
        return cannot_run(format!("{} could not be read", ssot_path.display()));
    };
    let Ok(ssot) = text.parse::<toml::Value>() else {
        return cannot_run("usr/share/mios/mios.toml did not parse");
    };
    let named = named_recipes(root, &ssot);
    let dirs: BTreeSet<&Path> = named.iter().filter_map(|r| r.parent()).collect();
    if dirs.is_empty() {
        return cannot_run("[deploy.formats] names no recipe directory, so nothing was compared");
    }

    // Every TOML file beside a named recipe is a recipe, claimed or not.
    let mut recipes = BTreeSet::new();
    for dir in &dirs {
        let listed = std::fs::read_dir(dir).and_then(|entries| {
            entries
                .map(|e| e.map(|e| e.path()))
                .collect::<std::io::Result<Vec<_>>>()
        });
        let Ok(paths) = listed else {
            return cannot_run(format!("{} could not be listed", dir.display()));
        };
        recipes.extend(
            paths
                .into_iter()
                .filter(|p| p.extension().is_some_and(|x| x == "toml")),
        );
    }
    if recipes.is_empty() {
        return cannot_run("the recipe directories hold no *.toml recipe, so nothing was compared");
    }

    // A named recipe that is absent, or not TOML, still has to be read.
    recipes.extend(named);
    let mut findings = Vec::new();
    for path in &recipes {
        let rel = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        match std::fs::read_to_string(path) {
            Ok(body) => findings.extend(violations(&rel, &body)),
            Err(e) => findings.push(format!("{rel}: unreadable: {e}")),
        }
    }
    Report {
        check: CHECK.to_string(),
        ok: findings.is_empty(),
        could_not_run: None,
        summary: format!(
            "{} artifact recipe(s) carry no placeholder and no credential; disks get the operator's at build time",
            recipes.len()
        ),
        findings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::tests::{verdict, Table};

    const SSOT: &str = "[deploy.formats]\nshared_recipe = \"config/artifacts/bib.toml\"\n\
                        [deploy.formats.vhdx]\nrecipe = \"\"\n\
                        [deploy.formats.iso]\nrecipe = \"config/artifacts/iso.toml\"\n";
    const FLOOR: &str = "[[customizations.filesystem]]\nmountpoint = \"/\"\nminsize = \"80 GiB\"\n";
    const ISO: &str =
        "[customizations.installer.kickstart]\ncontents = \"\"\"\ntext\nreboot --eject\n\"\"\"\n";

    /// A clean bib.toml and iso.toml named by the SSOT, with `files` written over them.
    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let clean = [
            ("usr/share/mios/mios.toml", SSOT),
            ("config/artifacts/bib.toml", FLOOR),
            ("config/artifacts/iso.toml", ISO),
        ];
        for (rel, text) in clean.iter().chain(files) {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    #[test]
    fn recipes_carry_no_placeholder_and_no_credential() {
        const VHDX: &str = "config/artifacts/vhdx.toml";
        const BIB: &str = "config/artifacts/bib.toml";
        let kickstart = |line: &str| ISO.replace("text\n", &format!("text\n{line}\n"));
        let rows: Vec<(&str, &str, String, &[&str])> = vec![
            ("clean", "README", String::new(), &[]),
            ("a placeholder hash and key", VHDX, "[[customizations.user]]\nname = \"mios\"\npassword = \"$6$REPLACEME_WITH_SHA512_HASH$REPLACEME\"\nkey = \"ssh-ed25519 AAAA_REPLACE_WITH_REAL_PUBKEY mios@operator\"\n".into(),
                &["vhdx.toml:3: carries a REPLACE placeholder", "vhdx.toml:4: carries a REPLACE placeholder", "vhdx.toml: customizations.user[0].password is a committed credential", "vhdx.toml: customizations.user[0].key"]),
            ("a real-looking key", BIB, "[[customizations.user]]\nname = \"op\"\nkey = \"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIrealbody op@host\"\n".into(), &["bib.toml: customizations.user[0].key is a committed credential"]),
            ("a key in a single user table", BIB, "[customizations.user]\nname = \"op\"\nkey = \"ssh-ed25519 AAAA op@host\"\n".into(), &["bib.toml: customizations.user[0].key is a committed credential"]),
            ("a kickstart sshkey", "config/artifacts/iso.toml", kickstart("sshkey --username=op \"ssh-ed25519 AAAA\""), &["iso.toml: kickstart `sshkey` is a committed account or credential"]),
            ("an account without a credential", "config/artifacts/wsl2.toml", "[[customizations.user]]\nname = \"mios\"\ngroups = [\"wheel\"]\n".into(), &[]),
            ("a recipe that does not parse", VHDX, "not = [toml".into(), &["vhdx.toml: does not parse as TOML"]),
            ("a named recipe that is absent", "usr/share/mios/mios.toml", SSOT.replace("iso.toml", "gone.toml"), &["config/artifacts/gone.toml: unreadable"]),
            ("a named recipe of another type", "usr/share/mios/mios.toml", SSOT.replace("iso.toml", "iso.json"), &["config/artifacts/iso.json: unreadable"]),
        ];
        let mut t = Table::default();
        for (name, file, text, want) in &rows {
            t.row(name, verdict(check(tree(&[(file, text)]).path())), Ok(want));
        }
        t.row(
            "the summary counts the recipes",
            Ok(vec![check(tree(&[]).path()).summary]),
            Ok(&["2 artifact recipe(s) carry no placeholder"]),
        );

        let ssot = "usr/share/mios/mios.toml";
        let dir = tree(&[]);
        for name in ["bib.toml", "iso.toml"] {
            std::fs::remove_file(dir.path().join("config/artifacts").join(name)).unwrap();
        }
        t.row(
            "no recipe to compare",
            verdict(check(dir.path())),
            Err("hold no *.toml recipe"),
        );
        std::fs::remove_dir(dir.path().join("config/artifacts")).unwrap();
        t.row(
            "no recipe directory",
            verdict(check(dir.path())),
            Err("could not be listed"),
        );
        std::fs::remove_file(dir.path().join(ssot)).unwrap();
        t.row(
            "no SSOT",
            verdict(check(dir.path())),
            Err("could not be read"),
        );
        t.row(
            "an SSOT that does not parse",
            verdict(check(tree(&[(ssot, "not = [toml")]).path())),
            Err("did not parse"),
        );
        t.row(
            "no format names a recipe",
            verdict(check(tree(&[(ssot, "[deploy.formats]\n")]).path())),
            Err("names no recipe directory"),
        );

        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        t.row("this repository", verdict(check(&repo)), Ok(&[]));
        t.finish();
    }
}
