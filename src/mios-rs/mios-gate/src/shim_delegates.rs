// AI-hint: Verify the executable of each crate-backed shim against Cargo's workspace binary targets.
// AI-related: automation/98-drift-checks.sh, usr/share/mios/mios.toml [langx.ported], tests/drift-gate-negatives.sh
use crate::Report;
use serde_json::Value;
use std::{collections::BTreeSet, path::Path, process::Command};

fn binaries(root: &Path) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    for workspace in ["tools/native", "src/mios-rs"] {
        let dir = root.join(workspace);
        if !dir.join("Cargo.toml").is_file() {
            continue;
        }
        // Cargo resolves member globs, exclusions and custom binary paths. No dependency fetches.
        let out = Command::new("cargo")
            .current_dir(&dir)
            .args([
                "metadata",
                "--offline",
                "--locked",
                "--no-deps",
                "--format-version",
                "1",
            ])
            .output()
            .map_err(|e| format!("{workspace}: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "{workspace}: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        let meta: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
        for package in meta["packages"]
            .as_array()
            .ok_or("missing Cargo packages")?
        {
            let name = package["name"].as_str().ok_or("missing package name")?;
            for target in package["targets"].as_array().ok_or("missing targets")? {
                if target["name"] == name
                    && target["kind"][0] == "bin"
                    && target["src_path"]
                        .as_str()
                        .is_some_and(|p| Path::new(p).is_file())
                {
                    names.insert(name.to_owned());
                }
            }
        }
    }
    Ok(names)
}

fn inspect(root: &Path, findings: &mut Vec<String>) -> Result<usize, String> {
    let text = std::fs::read_to_string(root.join("usr/share/mios/mios.toml"))
        .map_err(|e| e.to_string())?;
    let cfg = text.parse::<toml::Value>().map_err(|e| e.to_string())?;
    let Some(entries) = cfg.get("langx").and_then(|v| v.get("ported")) else {
        return Ok(0);
    };
    let mut count = 0;
    let bins = binaries(root)?;
    for (verb, entry) in entries.as_table().ok_or("invalid langx.ported")? {
        let Some(value) = entry.get("crate") else {
            continue;
        };
        let name = value.as_str().ok_or("invalid crate name")?;
        count += 1;
        if !bins.contains(name) {
            findings.push(format!(
                "{verb}: {name} is not a workspace member with a matching binary target"
            ));
        }
        let rel = entry.get("bash").and_then(|v| v.as_str()).unwrap_or("");
        let Ok(body) = std::fs::read_to_string(root.join(rel)) else {
            findings.push(format!("{verb}: shim {rel} is missing"));
            continue;
        };
        // Only the executable word counts, never an argument, comment or later unreachable exec.
        let exec = body
            .lines()
            .map(str::trim)
            .find(|s| !s.is_empty() && !s.starts_with('#') && !s.starts_with("set -"));
        let mut words = exec.unwrap_or_default().split_whitespace();
        let path = format!(r"(?:/(?:[\w.-]+/)*)?{}", regex::escape(name));
        let fallback = format!(r"\$\{{[A-Za-z_][A-Za-z_0-9]*:-{path}\}}");
        let pattern = format!(r#"^(?:{path}|'{path}'|"{path}"|{fallback}|"{fallback}")$"#);
        let re = regex::Regex::new(&pattern).map_err(|e| e.to_string())?;
        if words.next() != Some("exec") || !re.is_match(words.next().unwrap_or("")) {
            findings.push(format!(
                "{verb}: {rel} has no `exec` line dispatching to {name}"
            ));
        }
    }
    Ok(count)
}

pub fn check(root: &Path) -> Report {
    let mut findings = Vec::new();
    let result = inspect(root, &mut findings);
    Report {
        check: "shim-delegates".into(),
        ok: result.is_ok() && findings.is_empty(),
        summary: format!(
            "{} ported verb(s) exec a workspace-member crate",
            result.as_ref().copied().unwrap_or_default()
        ),
        could_not_run: result.err(),
        findings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIM: &str = "usr/libexec/mios/foo";
    const MAIN: &str = "tools/native/mios-foo/src/main.rs";
    const MEMBERS: &str = "tools/native/Cargo.toml";
    const GOOD: &str = "#!/usr/bin/env bash\nset -e\nexec \"${MIOS_FOO_BIN:-/usr/libexec/mios/mios-foo}\" \"$@\"\n";
    const NO_EXEC: &str = "foo: usr/libexec/mios/foo has no `exec` line dispatching to mios-foo";
    const NO_MEMBER: &str = "foo: mios-foo is not a workspace member with a matching binary target";

    /// The row, the files that differ from a sound tree (empty: gone), and what the check finds.
    type Row = (
        &'static str,
        &'static [(&'static str, &'static str)],
        &'static [&'static str],
    );
    const ROWS: &[Row] = &[
        ("a thin shim with a fallback", &[], &[]),
        ("a bare name", &[(SHIM, "exec mios-foo \"$@\"\n")], &[]),
        (
            "a path in quotes",
            &[(SHIM, "exec '/usr/bin/mios-foo'\n")],
            &[],
        ),
        (
            "a call without exec",
            &[(SHIM, "/usr/bin/mios-foo \"$@\"\n")],
            &[NO_EXEC],
        ),
        (
            "another program",
            &[(SHIM, "exec /usr/bin/true\n")],
            &[NO_EXEC],
        ),
        (
            "a longer name",
            &[(SHIM, "exec /usr/bin/not-mios-foo\n")],
            &[NO_EXEC],
        ),
        (
            "the name as an argument",
            &[(SHIM, "exec true mios-foo\n")],
            &[NO_EXEC],
        ),
        (
            "an exec that is never reached",
            &[(SHIM, "exec true\nexec mios-foo\n")],
            &[NO_EXEC],
        ),
        (
            "the name in a comment",
            &[(SHIM, "# exec mios-foo\nexec true\n")],
            &[NO_EXEC],
        ),
        ("an empty shim", &[(SHIM, "\n")], &[NO_EXEC]),
        (
            "no shim",
            &[(SHIM, "")],
            &["foo: shim usr/libexec/mios/foo is missing"],
        ),
        (
            "a crate that is no member",
            &[
                (
                    MEMBERS,
                    "[workspace]\nresolver = \"2\"\nmembers = [\"other\"]\n",
                ),
                (
                    "tools/native/other/Cargo.toml",
                    "[package]\nname = \"other\"\n",
                ),
                ("tools/native/other/src/main.rs", "fn main() {}\n"),
            ],
            &[NO_MEMBER],
        ),
        (
            "a crate that builds no program",
            &[(MAIN, ""), ("tools/native/mios-foo/src/lib.rs", "\n")],
            &[NO_MEMBER],
        ),
    ];

    #[test]
    fn each_shim_must_exec_the_program_of_its_crate() -> Result<(), Box<dyn std::error::Error>> {
        let sound = [
            ("usr/share/mios/mios.toml", "[langx.ported.foo]\nbash = \"usr/libexec/mios/foo\"\ncrate = \"mios-foo\"\n[langx.ported.shell]\nbash = \"gone\"\n"),
            (MEMBERS, "[workspace]\nresolver = \"2\"\nmembers = [\"mios-foo\"]\n"),
            ("tools/native/mios-foo/Cargo.toml", "[package]\nname = \"mios-foo\"\n"),
            (MAIN, "fn main() {}\n"),
            (SHIM, GOOD),
        ];
        for (name, changes, want) in ROWS {
            let tree = tempfile::tempdir()?;
            for (path, text) in sound.iter().chain(*changes) {
                let path = tree.path().join(path);
                if text.is_empty() {
                    std::fs::remove_file(path)?;
                    continue;
                }
                std::fs::create_dir_all(path.parent().ok_or("no folder")?)?;
                std::fs::write(path, text)?;
            }
            let report = check(tree.path());
            assert_eq!(report.could_not_run, None, "{name}");
            assert_eq!(report.findings, *want, "{name}");
            assert_eq!(report.ok, want.is_empty(), "{name}");
            assert_eq!(
                report.summary,
                "1 ported verb(s) exec a workspace-member crate"
            );
        }
        let empty = check(tempfile::tempdir()?.path());
        assert!(empty.could_not_run.is_some() && !empty.ok);
        Ok(())
    }
}
