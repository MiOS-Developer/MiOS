// AI-hint: Fail closed when the MiOS IDE base image lacks the pinned native agent CLIs, their wrappers or the embedded runtime; signs in to nothing.
use sha2::{Digest, Sha256};
use std::env::consts::ARCH;
use std::error::Error;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::{fs, io};
use toml::{Table, Value};

pub const TOOLS: &[crate::Tool] = &[("mios-ide-native-preflight", main)];

fn field<'a, T: ?Sized>(
    table: &'a Table,
    name: &str,
    kind: fn(&'a Value) -> Option<&'a T>,
) -> Result<&'a T, String> {
    kind(table.get(name).ok_or_else(|| format!("'{name}'"))?)
        .ok_or_else(|| format!("'{name}' has the wrong type"))
}

fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
}

fn executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

fn verify(root: &Path, cfg: &Table, arch: &str) -> Result<(), Box<dyn Error>> {
    let prefix = field(cfg, "linux_prefix", Value::as_str)?;
    let native = root.join(prefix.trim_start_matches('/')).join("native");
    let assets = field(cfg, "native_assets", Value::as_table)?;
    for name in assets.keys() {
        let release = field(assets, name, Value::as_table)?;
        let version = field(release, "version", Value::as_str)?;
        let pinned = field(
            field(release, arch, Value::as_table)?,
            "sha256",
            Value::as_str,
        )?;
        let folder = format!("{name}-{version}");
        let destination = native.join(&folder);
        let payload = destination.join(name);
        // The link names the path inside the image, not the one under `root`.
        let target = Path::new(prefix).join("native").join(&folder).join(name);
        if !executable(&payload)
            || !fs::read_link(native.join(name)).is_ok_and(|link| link == target)
            || !executable(&root.join("usr/bin").join(name))
        {
            return Err(format!("{name}: native payload or wrapper missing from IDE base").into());
        }
        let recorded: serde_json::Value =
            serde_json::from_str(&read(&destination.join(".mios-release.json"))?)?;
        if recorded != serde_json::json!({"version": version, "sha256": pinned}) {
            return Err(format!("{name}: IDE base native release does not match pin").into());
        }
        if field(release, "format", Value::as_str)? == "binary" {
            let mut hash = Sha256::new();
            fs::File::open(&payload)
                .and_then(|mut file| io::copy(&mut file, &mut hash))
                .map_err(|error| format!("{}: {error}", payload.display()))?;
            if format!("{:x}", hash.finalize()) != pinned {
                return Err(format!("{name}: binary checksum mismatch").into());
            }
        }
        if name == "grok" {
            // A dangling node link still counts as a second runtime.
            let nodes: Vec<_> = fs::read_dir(destination.join("runtime"))
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path().join("node/bin/node"))
                .filter(|node| node.symlink_metadata().is_ok())
                .collect();
            if !destination.join("official-runtime-manifest.tsv").is_file()
                || !matches!(&nodes[..], [node] if executable(node))
            {
                return Err("grok: embedded runtime missing from IDE base".into());
            }
        }
    }
    Ok(())
}

fn main(args: &[String]) -> i32 {
    let config = match args {
        [path] => path,
        _ => "/usr/share/mios/mios.toml",
    };
    let result = read(Path::new(config))
        .map_err(Into::into)
        .and_then(|body| {
            let config: Table = body.parse()?;
            verify(
                Path::new("/"),
                field(&config, "agent_cli", Value::as_table)?,
                ARCH,
            )
        });
    if let Err(error) = &result {
        // eprintln! would panic, and change the exit status, where stderr cannot be written.
        let _ = writeln!(
            io::stderr(),
            "IDE native parity: {error}; rebuild MiOS Core/devcontainer"
        );
    }
    i32::from(result.is_err())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn put(path: &Path, body: &str, mode: u32) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn image(root: &Path) -> Table {
        let mut cfg = "linux_prefix = '/usr/lib/mios/agent-cli'\n".to_owned();
        for (name, format) in [("grok", "binary"), ("cursor-agent", "tar.gz")] {
            let sha = format!("{:x}", Sha256::digest(name));
            cfg += &format!("[native_assets.{name}]\nversion = '1.0'\nformat = '{format}'\ntest.sha256 = '{sha}'\n");
            let native = root.join("usr/lib/mios/agent-cli/native");
            let folder = native.join(format!("{name}-1.0"));
            put(&folder.join(name), name, 0o755);
            symlink(
                format!("/usr/lib/mios/agent-cli/native/{name}-1.0/{name}"),
                native.join(name),
            )
            .unwrap();
            let release = format!(r#"{{"sha256": "{sha}", "version": "1.0"}}"#);
            put(&folder.join(".mios-release.json"), &release, 0o644);
            put(&root.join("usr/bin").join(name), "test", 0o755);
        }
        let grok = root.join("usr/lib/mios/agent-cli/native/grok-1.0");
        put(
            &grok.join("official-runtime-manifest.tsv"),
            "fixture",
            0o644,
        );
        put(
            &grok.join("runtime/fixture/node/bin/node"),
            "fixture",
            0o755,
        );
        cfg.parse().unwrap()
    }

    /// Every damaged image is refused with the message the Python gave for the same damage.
    #[test]
    fn only_the_complete_pinned_image_passes() {
        const GROK: &str = "usr/lib/mios/agent-cli/native/grok-1.0";
        const MISSING: &str = "native payload or wrapper missing from IDE base";
        const RUNTIME: &str = "grok: embedded runtime missing from IDE base";
        type Damage = fn(&Path);
        let cases: &[(Damage, &str)] = &[
            (|_| (), ""),
            (
                |r| fs::remove_file(r.join("usr/bin/grok")).unwrap(),
                MISSING,
            ),
            (
                |r| fs::remove_file(r.join("usr/bin/cursor-agent")).unwrap(),
                MISSING,
            ),
            (
                |r| put(&r.join("usr/bin/cursor-agent"), "test", 0o644),
                MISSING,
            ),
            (
                |r| fs::remove_file(r.join("usr/lib/mios/agent-cli/native/cursor-agent")).unwrap(),
                MISSING,
            ),
            (
                |r| fs::remove_file(r.join(GROK).join("grok")).unwrap(),
                MISSING,
            ),
            (|r| put(&r.join(GROK).join("grok"), "grok", 0o644), MISSING),
            (
                |r| {
                    let link = r.join("usr/lib/mios/agent-cli/native/cursor-agent");
                    fs::remove_file(&link).unwrap();
                    symlink("cursor-agent-1.0/cursor-agent", link).unwrap();
                },
                MISSING,
            ),
            (
                |r| {
                    put(
                        &r.join(GROK).join(".mios-release.json"),
                        r#"{"version": "1.0"}"#,
                        0o644,
                    )
                },
                "grok: IDE base native release does not match pin",
            ),
            (
                |r| put(&r.join(GROK).join("grok"), "tampered", 0o755),
                "grok: binary checksum mismatch",
            ),
            (
                |r| fs::remove_file(r.join(GROK).join("official-runtime-manifest.tsv")).unwrap(),
                RUNTIME,
            ),
            (
                |r| fs::remove_dir_all(r.join(GROK).join("runtime")).unwrap(),
                RUNTIME,
            ),
            (
                |r| {
                    put(
                        &r.join(GROK).join("runtime/fixture/node/bin/node"),
                        "x",
                        0o644,
                    )
                },
                RUNTIME,
            ),
            (
                |r| {
                    put(
                        &r.join(GROK).join("runtime/other/node/bin/node"),
                        "x",
                        0o755,
                    )
                },
                RUNTIME,
            ),
        ];
        for (index, (damage, want)) in cases.iter().enumerate() {
            let root = tempfile::tempdir().unwrap();
            let cfg = image(root.path());
            damage(root.path());
            let got = verify(root.path(), &cfg, "test")
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
            assert!(
                got.ends_with(want) && got.is_empty() == want.is_empty(),
                "case {index}: {got}"
            );
        }
        let root = tempfile::tempdir().unwrap();
        let cfg = image(root.path());
        assert_eq!(
            verify(root.path(), &cfg, "riscv64")
                .unwrap_err()
                .to_string(),
            "'riscv64'"
        );
        // The IDE layer checks its base with the program itself (a copied link would name nothing), before it
        // spends anything on the editor.
        let recipe = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/ide/Containerfile"
        );
        let recipe = fs::read_to_string(recipe).unwrap();
        let steps = [
            "\nCOPY --from=mios /usr/bin/miosd /usr/bin/miosd\n",
            "ln -sfn ../../bin/miosd /usr/libexec/mios/mios-ide-native-preflight;",
            "    /usr/libexec/mios/mios-ide-native-preflight /tmp/mios-ide-native-ssot.toml;",
            "\nRUN --mount=type=bind,from=editor",
        ]
        .map(|step| recipe.find(step).unwrap_or_else(|| panic!("no {step:?}")));
        assert!(steps.is_sorted(), "{steps:?}");
    }
}
