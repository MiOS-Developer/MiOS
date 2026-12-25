// AI-hint: Build-time fitness function for [dotfiles.registry.*] (task 2037): tracked paths, safe apply.target.
// AI-related: src/mios-rs/miosd/src/dotfiles/registry.rs, automation/98-drift-checks.sh, usr/share/mios/mios.toml

use super::registry::Registry;
use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

/// HOME-relative prefixes an `apply.target` may start with.
const HOME_PREFIXES: &[&str] = &["~/", "%USERPROFILE%/", "%LOCALAPPDATA%/", "%APPDATA%/"];

/// An `apply.target` is an `HKCU\` registry key or a HOME-relative path with
/// no `..` segment. Anything absolute, drive-lettered or traversing is rejected.
pub fn validate_apply_target(name: &str, platform: &str, path: &str) -> Result<(), String> {
    let bad = |why: &str| {
        Err(format!(
            "[dotfiles.registry.{name}].apply.target.{platform} = {path:?}: {why}"
        ))
    };
    if path.starts_with("HKCU\\") {
        return Ok(());
    }
    if !HOME_PREFIXES.iter().any(|prefix| path.starts_with(prefix)) {
        return bad("must be HOME-relative (~/, %USERPROFILE%/, %LOCALAPPDATA%/, %APPDATA%/) or an HKCU\\ key");
    }
    if path.split(['/', '\\']).any(|segment| segment == "..") {
        return bad("must not contain a `..` segment");
    }
    Ok(())
}

/// Check every surface; returns one message per violation (empty = clean).
/// `tracked` is the set of git-tracked repo-relative paths.
pub fn validate_tracked(
    registry: &Registry,
    root: &Path,
    tracked: &HashSet<String>,
) -> Vec<String> {
    let mut errors = Vec::new();
    for surface in registry.surfaces() {
        let name = &surface.name;
        let mut paths: Vec<(&str, &str)> = vec![("template", surface.template.as_str())];
        // A merge surface's `target` is the live-file shape, not a committed artifact.
        if !surface.kind.is_merge() {
            paths.push(("target", surface.target.as_str()));
        }
        if let Some(fixture) = &surface.fixture {
            paths.push(("fixture.base", fixture.base.as_str()));
            paths.push(("fixture.expected", fixture.expected.as_str()));
        }
        for (field, path) in paths {
            if !tracked.contains(path) {
                errors.push(format!(
                    "[dotfiles.registry.{name}].{field} = {path:?} is not a git-tracked path"
                ));
            } else if !root.join(path).is_file() {
                errors.push(format!(
                    "[dotfiles.registry.{name}].{field} = {path:?} is tracked but absent on disk"
                ));
            }
        }
        for (platform, target) in &surface.apply_targets {
            if let Err(error) = validate_apply_target(name, platform, target) {
                errors.push(error);
            }
        }
    }
    errors
}

fn git_tracked(root: &Path) -> Result<HashSet<String>, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z"])
        .output()
        .map_err(|error| format!("git ls-files: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git ls-files failed in {}: {}",
            root.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect())
}

/// `miosd dotfiles-check-registry`: exit code 0 clean, 1 violations or load failure.
pub fn run_cli(root: &Path) -> i32 {
    let result = Registry::from_root(root)
        .and_then(|registry| git_tracked(root).map(|tracked| (registry, tracked)));
    match result {
        Err(error) => {
            eprintln!("dotfiles registry: {error}");
            1
        }
        Ok((registry, tracked)) => {
            let errors = validate_tracked(&registry, root, &tracked);
            for error in &errors {
                eprintln!("dotfiles registry: {error}");
            }
            if errors.is_empty() {
                println!(
                    "dotfiles registry: {} surfaces ok",
                    registry.surfaces().len()
                );
                0
            } else {
                1
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_targets_and_tracked_paths_are_validated() {
        for (path, ok) in [
            ("~/.a/b", true),
            ("%APPDATA%/x", true),
            ("%LOCALAPPDATA%/x", true),
            ("%USERPROFILE%/x", true),
            ("HKCU\\Console\\MiOS", true),
            ("/etc/passwd", false),
            ("C:/Windows/x", false),
            ("~/../etc", false),
            ("%APPDATA%/a\\..\\b", false),
            ("HKLM\\x", false),
            ("rel/path", false),
        ] {
            assert_eq!(validate_apply_target("s", "p", path).is_ok(), ok, "{path}");
        }

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("t.tmpl"), "x").unwrap();
        let section: toml::Value = r#"
            [a]
            template = "t.tmpl"
            target = "gone"
            [a.apply.target]
            linux = "/etc/x"
            "#
        .parse()
        .unwrap();
        let registry = Registry::from_section(&section).unwrap();
        let tracked: HashSet<String> = ["t.tmpl".to_owned(), "gone".to_owned()].into();
        let errors = validate_tracked(&registry, dir.path(), &tracked);
        assert_eq!(
            errors.len(),
            2,
            "absent target and bad apply target: {errors:?}"
        );
        let errors = validate_tracked(&registry, dir.path(), &HashSet::new());
        assert!(errors.len() >= 3, "nothing tracked: {errors:?}");
    }
}
