// AI-hint: Native build orchestrator and phase registry for MiOS.
// AI-related: automation/build.sh, automation/build-mios.sh, build-mios.ps1, Containerfile, .devcontainer/Containerfile, usr/share/mios/mios.toml, automation/55-native-build.sh, miosd native-build

use serde::{Deserialize, Serialize};
use std::fmt;

pub mod artifacts;
pub mod field_hypervisor;
pub mod masking;
pub mod monitor;
pub mod phase_cli;
pub mod phase_log;
pub mod postcheck;
pub mod root_merge;
pub mod version_manifest;
pub mod images {
    use serde::Serialize;
    use std::path::{Component, Path, PathBuf};

    /// The Containerfile's image-password build secret (`RUN --mount=type=secret,id=...`) and
    /// the variable the engine reads it from: the contract the Justfile recipes and
    /// mios-build-driver share. D0: its value is the operator's own credential.
    pub const PASSWORD_SECRET_ID: &str = "mios_user_password_hash";
    pub const PASSWORD_SECRET_ENV: &str = "MIOS_USER_PASSWORD_HASH";
    /// The Containerfile's RPM signing build secret and the variable that names its
    /// private builder file. The plan carries only the marker; the executor
    /// validates the file and substitutes its canonical path.
    pub const RPM_SIGNING_SECRET_ID: &str = "mios_rpm_signing_key";
    pub const RPM_SIGNING_FILE_ENV: &str = "MIOS_RPM_SIGNING_KEY_FILE";
    pub const RPM_SIGNING_FILE_MARKER: &str =
        "id=mios_rpm_signing_key,src=${MIOS_RPM_SIGNING_KEY_FILE}";
    #[cfg(unix)]
    const RPM_SIGNING_FILE_MAX: u64 = 256 * 1024;

    #[derive(Debug, Serialize)]
    pub struct ImageCommand {
        pub target: String,
        pub engine: String,
        pub root: PathBuf,
        pub args: Vec<String>,
        /// Set when the build mounts the image-password secret: the variable the engine reads
        /// it from. The value is resolved at execution (never planned or printed).
        #[serde(skip_serializing_if = "Option::is_none")]
        pub credential_env: Option<String>,
    }

    fn string_at<'a>(config: &'a toml::Value, key: &str) -> Result<&'a str, String> {
        let value = key.split('.').try_fold(config, |node, part| node.get(part));
        value
            .and_then(toml::Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| format!("SSOT {key} must be a nonempty string"))
    }

    /// A build argument names the SSOT key it carries. Naming another image TARGET
    /// (`build.images.<target>`) carries that target's tag: a dependent image
    /// layers on the image this run builds, declared as the dependency it is
    /// rather than as a second copy of the target's `tag_key`.
    fn build_arg_at<'a>(config: &'a toml::Value, key: &str) -> Result<&'a str, String> {
        let node = key.split('.').try_fold(config, |node, part| node.get(part));
        match node
            .and_then(|n| n.get("tag_key"))
            .and_then(toml::Value::as_str)
        {
            Some(tag_key) if node.is_some_and(toml::Value::is_table) => string_at(config, tag_key),
            _ => string_at(config, key),
        }
    }

    pub fn image_plan(
        root: &Path,
        config: &toml::Value,
        selected: &str,
    ) -> Result<Vec<ImageCommand>, String> {
        let root = root
            .canonicalize()
            .map_err(|e| format!("source root: {e}"))?;
        let settings = config
            .get("build")
            .and_then(|b| b.get("images"))
            .ok_or("SSOT [build.images] is missing")?;
        let engine = string_at(config, "build.images.engine")?;
        let order = settings
            .get("order")
            .and_then(toml::Value::as_array)
            .ok_or("SSOT build.images.order must be an array")?;
        if order.is_empty() {
            return Err("SSOT build.images.order is empty".into());
        }
        let mut names = std::collections::BTreeSet::new();
        let mut plan = Vec::new();
        for name in order {
            let name = name.as_str().ok_or("SSOT image target must be a string")?;
            if !names.insert(name) {
                return Err(format!("duplicate image target {name}"));
            }
            if selected != "all" && selected != name {
                continue;
            }
            let target = settings
                .get(name)
                .ok_or_else(|| format!("missing image target {name}"))?;
            let file = target
                .get("containerfile")
                .and_then(toml::Value::as_str)
                .ok_or_else(|| format!("image target {name} has no containerfile"))?;
            let path = Path::new(file);
            if path.is_absolute()
                || path
                    .components()
                    .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
            {
                return Err(format!(
                    "containerfile {file} must stay inside the source root"
                ));
            }
            let resolved = root
                .join(path)
                .canonicalize()
                .map_err(|e| format!("containerfile {file}: {e}"))?;
            if !resolved.starts_with(&root) || !resolved.is_file() {
                return Err(format!("invalid containerfile {file}"));
            }
            // A Containerfile that mounts the image-password secret gets it on every build, so a
            // bake never falls back to a default the build cannot see (D0).
            let containerfile = std::fs::read_to_string(&resolved)
                .map_err(|e| format!("containerfile {file}: {e}"))?;
            let mounts_password = containerfile.contains(&format!("id={PASSWORD_SECRET_ID}"));
            let mounts_rpm_key = mounts_secret(&containerfile, RPM_SIGNING_SECRET_ID);
            let tag_key = target
                .get("tag_key")
                .and_then(toml::Value::as_str)
                .ok_or("image tag_key missing")?;
            let tag = string_at(config, tag_key)?;
            let mut args = vec![
                "build".into(),
                "--network".into(),
                string_at(config, "build.images.network")?.into(),
            ];
            let retries = settings
                .get("retries")
                .and_then(toml::Value::as_integer)
                .filter(|n| *n >= 0)
                .ok_or("SSOT build.images.retries must be a nonnegative integer")?;
            args.extend([
                "--retry".into(),
                retries.to_string(),
                "--retry-delay".into(),
                string_at(config, "build.images.retry_delay")?.into(),
            ]);
            if let Some(build_args) = target.get("build_args") {
                for (arg, key) in build_args
                    .as_table()
                    .ok_or("image build_args must be a table")?
                {
                    let key = key
                        .as_str()
                        .ok_or("image build argument must reference an SSOT key")?;
                    args.extend([
                        "--build-arg".into(),
                        format!("{arg}={}", build_arg_at(config, key)?),
                    ]);
                }
            }
            if mounts_password {
                args.extend([
                    "--secret".into(),
                    format!("id={PASSWORD_SECRET_ID},env={PASSWORD_SECRET_ENV}"),
                ]);
            }
            if mounts_rpm_key {
                args.extend(["--secret".into(), RPM_SIGNING_FILE_MARKER.into()]);
            }
            // Keep the native signing-file marker and execution-time validation.
            // The driver resolves the mutable Core tag only at execution time.
            let compose = name == "os" && file == "Containerfile";
            let build_engine = if compose {
                let mut composed = vec![
                    "./usr/libexec/mios/mios-build-driver".to_string(),
                    "--compose".into(),
                    "full".into(),
                    engine.into(),
                    tag.into(),
                ];
                composed.extend(args.into_iter().skip(1));
                args = composed;
                "bash"
            } else {
                args.extend([
                    "-f".into(),
                    file.into(),
                    "-t".into(),
                    tag.into(),
                    ".".into(),
                ]);
                engine
            };
            plan.push(ImageCommand {
                target: name.into(),
                engine: build_engine.into(),
                root: root.clone(),
                args,
                credential_env: mounts_password.then(|| PASSWORD_SECRET_ENV.to_string()),
            });
            let probes = config
                .get("packages")
                .and_then(|p| p.get("mcp"))
                .and_then(|p| p.get("verify_probes"))
                .and_then(toml::Value::as_array)
                .filter(|v| !v.is_empty())
                .ok_or("SSOT packages.mcp.verify_probes is empty or missing")?;
            let mut args: Vec<String> = [
                "run",
                "--rm",
                "--entrypoint",
                "/bin/sh",
                tag,
                "-c",
                "for cmd; do command -v \"$cmd\" || exit 1; done",
                "mios-runtime-check",
            ]
            .into_iter()
            .map(String::from)
            .collect();
            for probe in probes {
                let probe = probe
                    .as_str()
                    .filter(|p| !p.is_empty())
                    .ok_or("runtime command probe must be a nonempty string")?;
                args.push(probe.into());
            }
            plan.push(ImageCommand {
                target: format!("{name}:runtime"),
                engine: engine.into(),
                root: root.clone(),
                args,
                credential_env: None,
            });
            let native_directory = string_at(config, "build.native.categories.cli.install_dir")?;
            plan.push(ImageCommand {
                target: format!("{name}:artifacts"),
                engine: engine.into(),
                root: root.clone(),
                args: vec![
                    "run".into(),
                    "--rm".into(),
                    "--entrypoint".into(),
                    format!("{}/miosd", native_directory.trim_end_matches('/')),
                    tag.into(),
                    "native-runtime-check".into(),
                    "--root".into(),
                    "/".into(),
                ],
                credential_env: None,
            });
        }
        if plan.is_empty() {
            return Err(format!("unknown image target {selected}"));
        }
        Ok(plan)
    }

    /// True when a Containerfile names exactly this build secret id, so a longer
    /// id that merely shares the prefix never requests the mount.
    fn mounts_secret(containerfile: &str, id: &str) -> bool {
        let needle = format!("id={id}");
        containerfile.match_indices(&needle).any(|(at, _)| {
            let before = containerfile[..at].chars().next_back();
            let after = containerfile[at + needle.len()..].chars().next();
            before.is_none_or(|c| c == ',' || c.is_whitespace())
                && after.is_none_or(|c| c == ',' || c == '\\' || c.is_whitespace())
        })
    }

    /// Resolve the RPM signing file mount only at execution. The plan carries the
    /// marker, never a key value or an operator path. The file must be a private,
    /// unlinked, bounded regular file owned by root or the executing account,
    /// reached only through directories no other account can rewrite, and never
    /// inside the build context. Commands without the marker pass through.
    pub fn execution_args(
        command: &ImageCommand,
        signing_file: Option<&Path>,
    ) -> Result<Vec<String>, String> {
        if !command.args.iter().any(|a| a == RPM_SIGNING_FILE_MARKER) {
            return Ok(command.args.clone());
        }
        let file = signing_file
            .filter(|f| !f.as_os_str().is_empty())
            .ok_or("set MIOS_RPM_SIGNING_KEY_FILE to the protected MiOS-DEV release key file")?;
        let path = private_signing_file(file, &command.root)?;
        Ok(command
            .args
            .iter()
            .map(|arg| {
                if arg == RPM_SIGNING_FILE_MARKER {
                    format!("id={RPM_SIGNING_SECRET_ID},src={path}")
                } else {
                    arg.clone()
                }
            })
            .collect())
    }

    #[cfg(unix)]
    fn private_signing_file(file: &Path, context: &Path) -> Result<String, String> {
        use std::os::unix::fs::MetadataExt;
        if !file.is_absolute() {
            return Err("RPM signing file must be an absolute builder path".into());
        }
        let metadata =
            std::fs::symlink_metadata(file).map_err(|_| "RPM signing file is unavailable")?;
        if !metadata.file_type().is_file()
            || metadata.len() == 0
            || metadata.len() > RPM_SIGNING_FILE_MAX
        {
            return Err("RPM signing file is not a bounded regular file".into());
        }
        if metadata.nlink() != 1 || metadata.mode() & 0o077 != 0 {
            return Err("RPM signing file must be private and unlinked".into());
        }
        let account = effective_uid()?;
        if metadata.uid() != 0 && metadata.uid() != account {
            return Err("RPM signing file must belong to root or the build account".into());
        }
        let resolved = file
            .canonicalize()
            .map_err(|_| "RPM signing file cannot be resolved")?;
        let context = context
            .canonicalize()
            .map_err(|_| "source context cannot be resolved")?;
        if resolved.starts_with(&context) {
            return Err("RPM signing key must stay outside the source context".into());
        }
        let current =
            std::fs::metadata(&resolved).map_err(|_| "RPM signing file is unavailable")?;
        if current.dev() != metadata.dev() || current.ino() != metadata.ino() {
            return Err("RPM signing file changed while it was validated".into());
        }
        for directory in resolved.ancestors().skip(1) {
            let m = std::fs::symlink_metadata(directory)
                .map_err(|_| "RPM signing file directory is unavailable")?;
            let shared = m.mode() & 0o022 != 0;
            let sticky_root = m.mode() & 0o1000 != 0 && m.uid() == 0;
            if !m.file_type().is_dir()
                || (m.uid() != 0 && m.uid() != account)
                || (shared && !sticky_root)
            {
                return Err(format!(
                    "RPM signing file directory {} must be changeable only by root or the build account",
                    directory.display()
                ));
            }
        }
        let path = resolved
            .to_str()
            .ok_or("RPM signing file path is not UTF-8")?;
        if path.contains(',') || path.chars().any(char::is_control) {
            return Err("RPM signing file path cannot be encoded as a secret mount".into());
        }
        Ok(path.to_owned())
    }

    #[cfg(not(unix))]
    fn private_signing_file(_file: &Path, _context: &Path) -> Result<String, String> {
        Err("RPM signing files are validated only on the Linux builder".into())
    }

    /// The effective uid from /proc/self/status (`Uid: real effective saved fs`).
    /// Unavailable identity fails closed.
    #[cfg(unix)]
    fn effective_uid() -> Result<u32, String> {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status
                    .lines()
                    .find_map(|line| line.strip_prefix("Uid:"))
                    .and_then(|ids| ids.split_whitespace().nth(1))
                    .and_then(|id| id.parse().ok())
            })
            .ok_or_else(|| "cannot determine the build account".to_string())
    }

    pub fn execute_images(
        plan: &[ImageCommand],
        mut run: impl FnMut(&ImageCommand) -> Result<(), String>,
    ) -> Result<(), String> {
        if plan.is_empty() {
            return Err("empty image build plan".into());
        }
        for command in plan {
            run(command).map_err(|e| format!("{} failed: {e}", command.target))?;
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        fn fixture() -> (tempfile::TempDir, toml::Value) {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("Containerfile"), "FROM scratch\n").unwrap();
            let config = toml::from_str(
                r#"
                [build.images]
                engine="podman"
                order=["os"]
                network="host"
                retries=5
                retry_delay="3s"
                [build.images.os]
                containerfile="Containerfile"
                tag_key="image.local_tag"
                build_args={BASE_IMAGE="image.base"}
                [image]
                local_tag="localhost/operator-edited:latest"
                base="registry.example/operator-base:custom"
                [packages.mcp]
                verify_probes=["btop", "fastfetch"]
                [build.native.categories.cli]
                install_dir="/usr/bin"
            "#,
            )
            .unwrap();
            (dir, config)
        }
        #[test]
        fn operator_edits_drive_build_and_runtime_commands() {
            let (dir, config) = fixture();
            let plan = image_plan(dir.path(), &config, "all").unwrap();
            assert_eq!(plan.len(), 3);
            assert!(plan[0]
                .args
                .contains(&"BASE_IMAGE=registry.example/operator-base:custom".into()));
            assert_eq!(
                &plan[1].args[plan[1].args.len() - 2..],
                &["btop", "fastfetch"]
            );
            let mut ran = Vec::new();
            execute_images(&plan, |c| {
                ran.push(c.target.clone());
                Ok(())
            })
            .unwrap();
            assert_eq!(ran, ["os", "os:runtime", "os:artifacts"]);
            assert!(plan[2].args.contains(&"native-runtime-check".into()));
        }
        #[test]
        fn a_build_arg_naming_a_target_carries_that_targets_tag() {
            let (dir, mut config) = fixture();
            std::fs::write(dir.path().join("Dev"), "FROM x\n").unwrap();
            let images = config["build"]["images"].as_table_mut().unwrap();
            images.insert(
                "order".into(),
                toml::Value::try_from(["os", "dev"]).unwrap(),
            );
            images.insert(
                "dev".into(),
                toml::from_str::<toml::Value>(
                    "containerfile=\"Dev\"\ntag_key=\"image.local_tag\"\nbuild_args={REF=\"build.images.os\"}",
                )
                .unwrap(),
            );
            let plan = image_plan(dir.path(), &config, "dev").unwrap();
            assert!(plan[0]
                .args
                .contains(&"REF=localhost/operator-edited:latest".into()));
            // Retargeting the os image's tag moves the dependent build with it.
            config["build"]["images"]["os"]["tag_key"] = toml::Value::String("image.base".into());
            let plan = image_plan(dir.path(), &config, "dev").unwrap();
            assert!(plan[0]
                .args
                .contains(&"REF=registry.example/operator-base:custom".into()));
        }
        #[test]
        fn a_containerfile_that_mounts_the_password_secret_gets_it() {
            let (dir, config) = fixture();
            // The fixture's FROM-only Containerfile mounts nothing: no secret, nothing to resolve.
            let plan = image_plan(dir.path(), &config, "all").unwrap();
            assert!(!plan[0].args.contains(&"--secret".into()));
            assert!(plan.iter().all(|c| c.credential_env.is_none()));
            std::fs::write(
                dir.path().join("Containerfile"),
                "FROM scratch\nRUN --mount=type=secret,id=mios_user_password_hash,required=false true\n",
            )
            .unwrap();
            let plan = image_plan(dir.path(), &config, "all").unwrap();
            let at = plan[0].args.iter().position(|a| a == "--secret").unwrap();
            assert_eq!(
                plan[0].args[at + 1],
                "id=mios_user_password_hash,env=MIOS_USER_PASSWORD_HASH"
            );
            assert!(at < plan[0].args.iter().position(|a| a == "-f").unwrap());
            assert_eq!(
                plan[0].credential_env.as_deref(),
                Some("MIOS_USER_PASSWORD_HASH")
            );
            // Only the build reads it; the runtime and artifact checks run the built image.
            assert!(plan[1..].iter().all(|c| c.credential_env.is_none()));
            // The printed plan names the variable, never a value.
            let json = serde_json::to_string(&plan).unwrap();
            assert!(json.contains("\"credential_env\":\"MIOS_USER_PASSWORD_HASH\""));
        }
        #[test]
        fn missing_dependencies_fail_and_prevent_later_targets() {
            let (dir, mut config) = fixture();
            let plan = image_plan(dir.path(), &config, "all").unwrap();
            let error = execute_images(&plan, |c| {
                if c.target.ends_with(":runtime") {
                    Err("btop missing".into())
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
            assert!(error.contains("os:runtime failed: btop missing"));
            config["packages"]["mcp"]["verify_probes"] = toml::Value::Array(vec![]);
            assert!(image_plan(dir.path(), &config, "all")
                .unwrap_err()
                .contains("verify_probes"));
            config["build"]["images"]["os"]["containerfile"] =
                toml::Value::String("../outside".into());
            assert!(image_plan(dir.path(), &config, "all")
                .unwrap_err()
                .contains("inside"));
        }

        const SIGNING_CONTAINERFILE: &str = "FROM scratch\nRUN --mount=type=secret,id=mios_rpm_signing_key,mode=0400,required=false \\\n    true\n";
        const KEY_TEXT: &str = "fixture private key bytes that must never reach a plan";

        #[cfg(unix)]
        fn private_key(dir: &Path, name: &str) -> PathBuf {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.join(name);
            std::fs::write(&path, KEY_TEXT).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            path
        }

        fn signing_plan() -> (tempfile::TempDir, Vec<ImageCommand>) {
            let (dir, config) = fixture();
            std::fs::write(dir.path().join("Containerfile"), SIGNING_CONTAINERFILE).unwrap();
            let plan = image_plan(dir.path(), &config, "all").unwrap();
            (dir, plan)
        }

        #[test]
        fn only_the_build_command_carries_the_signing_marker() {
            let (_dir, plan) = signing_plan();
            let at = plan[0]
                .args
                .iter()
                .position(|a| a == RPM_SIGNING_FILE_MARKER)
                .unwrap();
            assert_eq!(plan[0].args[at - 1], "--secret");
            assert!(at < plan[0].args.iter().position(|a| a == "-f").unwrap());
            assert_eq!(
                plan[0]
                    .args
                    .iter()
                    .filter(|a| a.contains(RPM_SIGNING_SECRET_ID))
                    .count(),
                1
            );
            // The runtime and artifact checks run the built image: no mount, no key.
            for command in &plan[1..] {
                assert!(!command
                    .args
                    .iter()
                    .any(|a| a.contains(RPM_SIGNING_SECRET_ID)));
                assert_eq!(execution_args(command, None).unwrap(), command.args);
            }
            // Neither the planned password variable nor any key material appears.
            assert!(plan.iter().all(|c| c.credential_env.is_none()));
        }

        #[test]
        fn a_longer_secret_id_does_not_request_the_signing_mount() {
            let (dir, config) = fixture();
            std::fs::write(
                dir.path().join("Containerfile"),
                "FROM scratch\nRUN --mount=type=secret,id=mios_rpm_signing_key_extra true\n",
            )
            .unwrap();
            let plan = image_plan(dir.path(), &config, "all").unwrap();
            assert!(!plan[0].args.iter().any(|a| a == RPM_SIGNING_FILE_MARKER));
            assert!(mounts_secret(SIGNING_CONTAINERFILE, RPM_SIGNING_SECRET_ID));
            assert!(!mounts_secret(
                "id=xmios_rpm_signing_key",
                RPM_SIGNING_SECRET_ID
            ));
        }

        #[cfg(unix)]
        #[test]
        fn a_private_outside_key_resolves_only_at_execution() {
            let (dir, plan) = signing_plan();
            let keys = tempfile::tempdir().unwrap();
            let key = private_key(keys.path(), "release.key");
            let resolved = key.canonicalize().unwrap();
            let json = serde_json::to_string(&plan).unwrap();
            assert!(!json.contains(KEY_TEXT));
            assert!(!json.contains(resolved.to_str().unwrap()));
            assert!(json.contains("${MIOS_RPM_SIGNING_KEY_FILE}"));
            let args = execution_args(&plan[0], Some(&key)).unwrap();
            let mount = format!("id=mios_rpm_signing_key,src={}", resolved.display());
            assert_eq!(args.iter().filter(|a| **a == mount).count(), 1);
            assert!(!args.iter().any(|a| a == RPM_SIGNING_FILE_MARKER));
            assert!(!args.iter().any(|a| a.contains(KEY_TEXT)));
            // Everything except the marker is unchanged and in place.
            assert_eq!(args.len(), plan[0].args.len());
            for (planned, executed) in plan[0].args.iter().zip(&args) {
                assert!(planned == executed || planned == RPM_SIGNING_FILE_MARKER);
            }
            drop(dir);
        }

        #[cfg(unix)]
        #[test]
        fn missing_relative_and_unresolvable_keys_are_refused() {
            let (_dir, plan) = signing_plan();
            assert!(execution_args(&plan[0], None)
                .unwrap_err()
                .contains(RPM_SIGNING_FILE_ENV));
            assert!(execution_args(&plan[0], Some(Path::new(""))).is_err());
            assert!(execution_args(&plan[0], Some(Path::new("release.key")))
                .unwrap_err()
                .contains("absolute"));
            let keys = tempfile::tempdir().unwrap();
            assert!(execution_args(&plan[0], Some(&keys.path().join("absent"))).is_err());
            let empty = keys.path().join("empty");
            std::fs::write(&empty, "").unwrap();
            assert!(execution_args(&plan[0], Some(&empty)).is_err());
            let large = private_key(keys.path(), "large.key");
            std::fs::write(&large, vec![b'k'; 256 * 1024 + 1]).unwrap();
            assert!(execution_args(&plan[0], Some(&large))
                .unwrap_err()
                .contains("bounded"));
        }

        #[cfg(unix)]
        #[test]
        fn linked_keys_are_refused() {
            let (_dir, plan) = signing_plan();
            let keys = tempfile::tempdir().unwrap();
            let key = private_key(keys.path(), "release.key");
            let symlink = keys.path().join("symlinked.key");
            std::os::unix::fs::symlink(&key, &symlink).unwrap();
            assert!(execution_args(&plan[0], Some(&symlink)).is_err());
            let hardlink = keys.path().join("hardlinked.key");
            std::fs::hard_link(&key, &hardlink).unwrap();
            assert!(execution_args(&plan[0], Some(&key))
                .unwrap_err()
                .contains("unlinked"));
            assert!(execution_args(&plan[0], Some(&hardlink)).is_err());
            std::fs::remove_file(hardlink).unwrap();
            assert!(execution_args(&plan[0], Some(&key)).is_ok());
        }

        #[cfg(unix)]
        #[test]
        fn readable_keys_and_shared_directories_are_refused() {
            use std::os::unix::fs::PermissionsExt;
            let (_dir, plan) = signing_plan();
            let keys = tempfile::tempdir().unwrap();
            let key = private_key(keys.path(), "release.key");
            for mode in [0o644, 0o640, 0o604, 0o620] {
                std::fs::set_permissions(&key, std::fs::Permissions::from_mode(mode)).unwrap();
                assert!(execution_args(&plan[0], Some(&key))
                    .unwrap_err()
                    .contains("private"));
            }
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o400)).unwrap();
            assert!(execution_args(&plan[0], Some(&key)).is_ok());
            // A directory another account can rewrite could swap the file after validation.
            std::fs::set_permissions(keys.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
            assert!(execution_args(&plan[0], Some(&key))
                .unwrap_err()
                .contains("directory"));
            std::fs::set_permissions(keys.path(), std::fs::Permissions::from_mode(0o775)).unwrap();
            assert!(execution_args(&plan[0], Some(&key)).is_err());
            std::fs::set_permissions(keys.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(execution_args(&plan[0], Some(&key)).is_ok());
        }

        #[cfg(unix)]
        #[test]
        fn keys_inside_the_build_context_are_refused() {
            let (dir, plan) = signing_plan();
            let inside = private_key(dir.path(), "release.key");
            assert!(execution_args(&plan[0], Some(&inside))
                .unwrap_err()
                .contains("outside"));
            // A path that only appears to be outside still resolves into the context.
            let nested = dir.path().join("keys");
            std::fs::create_dir(&nested).unwrap();
            let nested_key = private_key(&nested, "nested.key");
            let outside = tempfile::tempdir().unwrap();
            let alias = outside.path().join("alias");
            std::os::unix::fs::symlink(nested, &alias).unwrap();
            assert!(execution_args(&plan[0], Some(&alias.join("nested.key")))
                .unwrap_err()
                .contains("outside"));
            assert!(execution_args(&plan[0], Some(&nested_key)).is_err());
        }

        #[cfg(unix)]
        #[test]
        fn key_paths_that_cannot_be_encoded_as_a_mount_are_refused() {
            let (_dir, plan) = signing_plan();
            let keys = tempfile::tempdir().unwrap();
            let key = private_key(keys.path(), "release,src=other.key");
            assert!(execution_args(&plan[0], Some(&key))
                .unwrap_err()
                .contains("encoded"));
        }
    }
}
pub mod native_build {
    use std::path::Path;
    #[cfg(unix)]
    use std::path::PathBuf;
    use std::process::Command;

    fn run(command: &mut Command, label: &str) -> Result<(), String> {
        let status = command.status().map_err(|e| format!("{label}: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{label}: {status}"))
        }
    }

    fn rustc(channel: &str, args: &[&str]) -> Result<String, String> {
        let output = Command::new("rustup")
            .args(["run", channel, "rustc"])
            .args(args)
            .env("RUSTUP_TOOLCHAIN", channel)
            .output()
            .map_err(|e| format!("rustc: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "rustc: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// Compile every Linux role from both workspaces. Output and installation roots
    /// are explicit; a caller's inherited Cargo output cannot select stale artifacts.
    pub fn build_linux(
        root: &Path,
        output: &Path,
        install_root: &Path,
        arch: &str,
    ) -> Result<usize, String> {
        if std::env::consts::OS != "linux" {
            return Err("Linux native builds require a Linux builder".into());
        }
        let root = root
            .canonicalize()
            .map_err(|e| format!("source root: {e}"))?;
        let doc = super::native_document(&root)?;
        let channel = doc
            .get("build")
            .and_then(|v| v.get("toolchain"))
            .and_then(|v| v.get("channel"))
            .and_then(toml::Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or("missing SSOT toolchain channel")?;
        let components = doc
            .get("build")
            .and_then(|v| v.get("toolchain"))
            .and_then(|v| v.get("components"))
            .and_then(toml::Value::as_array)
            .filter(|v| !v.is_empty())
            .ok_or("missing SSOT toolchain components")?;
        let components = components
            .iter()
            .map(|v| v.as_str().ok_or("invalid toolchain component"))
            .collect::<Result<Vec<_>, _>>()?;
        run(
            Command::new("rustup").args(["toolchain", "install", channel, "--profile", "minimal"]),
            "provision SSOT Rust channel",
        )?;
        run(
            Command::new("rustup")
                .args(["component", "add", "--toolchain", channel])
                .args(components),
            "provision SSOT lint and format components",
        )?;
        super::verification::toolchain_check(&root, false)?;
        let policy = super::native_linux_target(&root, arch)?;
        let host = rustc(channel, &["-vV"])?
            .lines()
            .find_map(|l| l.strip_prefix("host: "))
            .ok_or("rustc omitted its host target")?
            .to_string();
        let sysroot = rustc(channel, &["--print", "sysroot"])?;
        let linker = Path::new(&sysroot)
            .join("lib/rustlib")
            .join(&host)
            .join("bin")
            .join(&policy.linker);
        if !linker.is_file() {
            return Err(format!("SSOT linker missing: {}", linker.display()));
        }
        let target_dir = rustc(
            channel,
            &["--print", "target-libdir", "--target", &policy.target],
        )?;
        let has_std = || {
            std::fs::read_dir(&target_dir).is_ok_and(|entries| {
                entries
                    .flatten()
                    .any(|e| e.file_name().to_string_lossy().starts_with("libstd-"))
            })
        };
        if !has_std() {
            run(
                Command::new("rustup").args([
                    "target",
                    "add",
                    "--toolchain",
                    channel,
                    &policy.target,
                ]),
                "provision SSOT Linux target",
            )?;
        }
        if !has_std() {
            return Err(format!(
                "SSOT target standard library missing: {}",
                policy.target
            ));
        }
        std::fs::create_dir_all(output).map_err(|e| format!("Cargo output: {e}"))?;
        let output = output.canonicalize().map_err(|e| e.to_string())?;
        let plan = super::native_target_plan(&root, "linux")?;
        if plan.is_empty() {
            return Err("native Linux catalog selects zero artifacts".into());
        }
        // Pass linker as two encoded Rust arguments: paths may contain spaces.
        let mut flags = policy.rustflags.clone();
        flags.extend(["-C".into(), format!("linker={}", linker.display())]);
        let mut installed = 0;
        for selected in plan {
            for verb in ["clippy", "build"] {
                println!(
                    "[native-build] {verb} {} ({})",
                    selected.binary, selected.category
                );
                let mut cmd = Command::new("rustup");
                cmd.args(["run", channel, "cargo"]);
                if verb == "build" && policy.auditable {
                    cmd.arg("auditable");
                }
                cmd.current_dir(root.join(&selected.workspace))
                    .args([
                        verb,
                        "--locked",
                        "--release",
                        "--target",
                        &policy.target,
                        "-p",
                        &selected.package,
                        "--bin",
                        &selected.binary,
                        "--target-dir",
                    ])
                    .arg(&output)
                    .env("RUSTUP_TOOLCHAIN", channel)
                    .env("CARGO_BUILD_JOBS", policy.jobs.to_string())
                    .env_remove("RUSTFLAGS")
                    .env("CARGO_ENCODED_RUSTFLAGS", flags.join("\u{1f}"));
                if verb == "clippy" {
                    cmd.args(["--", "-D", "warnings"]);
                }
                run(&mut cmd, &format!("{verb} {}", selected.binary))?;
            }
            let artifact = output
                .join(&policy.target)
                .join("release")
                .join(&selected.binary);
            install_verified(&root, &artifact, install_root, arch, &selected)?;
            installed += 1;
        }
        Ok(installed)
    }

    /// A regular file that is not a compiled program.
    #[cfg(unix)]
    fn is_shim(path: &Path) -> bool {
        use std::io::Read;
        if !std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file()) {
            return false;
        }
        let mut magic = [0; 4];
        let read = std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut magic));
        read.is_err() || &magic != b"\x7fELF"
    }

    #[cfg(unix)]
    fn install_verified(
        root: &Path,
        artifact: &Path,
        install_root: &Path,
        arch: &str,
        selected: &super::NativeTarget,
    ) -> Result<(), String> {
        use std::os::unix::fs::{symlink, PermissionsExt};
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        // Fail before touching the installed executable.
        super::verification::artifact_check(root, artifact, "linux", arch)?;
        std::fs::create_dir_all(install_root).map_err(|e| e.to_string())?;
        let prefix = install_root.canonicalize().map_err(|e| e.to_string())?;
        let destination = checked_directory(&prefix, &selected.install_dir)?;
        let installed = destination.join(&selected.binary);
        let temporary = destination.join(format!(
            ".{}.{}-{}",
            selected.binary,
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let result = (|| {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .map_err(|e| format!("create staged artifact: {e}"))?;
            let mut input = std::fs::File::open(artifact).map_err(|e| e.to_string())?;
            std::io::copy(&mut input, &mut file).map_err(|e| e.to_string())?;
            file.set_permissions(std::fs::Permissions::from_mode(0o755))
                .map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            // Check the staged bytes, then atomically replace the old path itself.
            super::verification::artifact_check(root, &temporary, "linux", arch)?;
            std::fs::rename(&temporary, &installed)
                .map_err(|e| format!("install {}: {e}", installed.display()))?;
            let mut aliases = selected.compat_dirs.clone();
            aliases.push(selected.install_dir.clone());
            if selected.expose_bin {
                aliases.push("/usr/bin".into());
            }
            aliases.sort();
            aliases.dedup();
            let mut links = Vec::new();
            for name in std::iter::once(&selected.binary).chain(&selected.named_aliases) {
                for directory in &aliases {
                    if *directory != selected.install_dir || name != &selected.binary {
                        links.push((directory.as_str(), name.as_str()));
                    }
                }
            }
            for path in &selected.folded_links {
                links.push(
                    path.rsplit_once('/')
                        .ok_or("folded link has no directory")?,
                );
            }
            for (directory, name) in links {
                let directory = checked_directory(&prefix, directory)?;
                let link = directory.join(name);
                // In an install over the source root this path may be a tracked
                // shim: keep a regular file there. Only an old program is replaced.
                if prefix == root && is_shim(&link) {
                    continue;
                }
                let temporary_link = directory.join(format!(
                    ".{name}.link.{}-{}",
                    std::process::id(),
                    SEQUENCE.fetch_add(1, Ordering::Relaxed)
                ));
                symlink(
                    Path::new(&selected.install_dir).join(&selected.binary),
                    &temporary_link,
                )
                .map_err(|e| format!("stage compatibility link: {e}"))?;
                if let Err(error) = std::fs::rename(&temporary_link, &link) {
                    let _ = std::fs::remove_file(&temporary_link);
                    return Err(format!("install compatibility link: {error}"));
                }
            }
            super::verification::artifact_check(root, &installed, "linux", arch)?;
            println!("[native-build] verified installed {}", installed.display());
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }

    #[cfg(not(unix))]
    fn install_verified(
        _: &Path,
        _: &Path,
        _: &Path,
        _: &str,
        _: &super::NativeTarget,
    ) -> Result<(), String> {
        Err("Linux FHS installation requires a Unix builder".into())
    }

    #[cfg(unix)]
    fn checked_directory(prefix: &Path, fhs: &str) -> Result<PathBuf, String> {
        if !matches!(fhs, "/usr/bin" | "/usr/libexec/mios") {
            return Err(format!("unsupported native FHS directory {fhs}"));
        }
        let directory = prefix.join(fhs.trim_start_matches('/'));
        std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        let directory = directory.canonicalize().map_err(|e| e.to_string())?;
        if !directory.starts_with(prefix) {
            return Err("native installation escapes its root".into());
        }
        Ok(directory)
    }

    #[cfg(all(test, unix))]
    mod tests {
        use super::*;
        #[test]
        fn verified_install_is_atomic_and_rejects_bad_replacements() {
            let root = tempfile::tempdir().unwrap();
            let out = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(root.path().join("usr/share/mios")).unwrap();
            std::fs::write(
                root.path().join("usr/share/mios/mios.toml"),
                include_str!("../../../../usr/share/mios/mios.toml"),
            )
            .unwrap();
            let selected = crate::NativeTarget {
                workspace: "tools/native".into(),
                package: "fixture".into(),
                binary: "fixture".into(),
                category: "cli".into(),
                install_dir: "/usr/bin".into(),
                expose_bin: false,
                compat_dirs: vec!["/usr/libexec/mios".into()],
                named_aliases: vec![],
                folded_links: vec!["/usr/libexec/mios/folded-tool".into()],
                platform: "linux".into(),
            };
            let artifact = root.path().join("fixture");
            let bytes = crate::native_catalog_tests::static_pie();
            std::fs::write(&artifact, &bytes).unwrap();
            install_verified(root.path(), &artifact, out.path(), "x86_64", &selected).unwrap();
            let installed = out.path().join("usr/bin/fixture");
            assert_eq!(std::fs::read(&installed).unwrap(), bytes);
            assert_eq!(
                std::fs::read_link(out.path().join("usr/libexec/mios/fixture")).unwrap(),
                Path::new("/usr/bin/fixture")
            );
            assert_eq!(
                std::fs::read_link(out.path().join("usr/libexec/mios/folded-tool")).unwrap(),
                Path::new("/usr/bin/fixture")
            );
            std::fs::write(&artifact, b"not an executable").unwrap();
            assert!(
                install_verified(root.path(), &artifact, out.path(), "x86_64", &selected).is_err()
            );
            assert_eq!(std::fs::read(installed).unwrap(), bytes);
        }

        #[test]
        fn source_root_install_preserves_regular_compatibility_shim() {
            let root = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(root.path().join("usr/share/mios")).unwrap();
            std::fs::write(
                root.path().join("usr/share/mios/mios.toml"),
                include_str!("../../../../usr/share/mios/mios.toml"),
            )
            .unwrap();
            let selected = crate::NativeTarget {
                workspace: "tools/native".into(),
                package: "fixture".into(),
                binary: "fixture".into(),
                category: "cli".into(),
                install_dir: "/usr/bin".into(),
                expose_bin: false,
                compat_dirs: vec!["/usr/libexec/mios".into()],
                named_aliases: vec![],
                folded_links: vec![
                    "/usr/libexec/mios/folded-shim".into(),
                    "/usr/libexec/mios/folded-program".into(),
                ],
                platform: "linux".into(),
            };
            let source_shim = root.path().join("usr/libexec/mios/fixture");
            std::fs::create_dir_all(source_shim.parent().unwrap()).unwrap();
            let shim_bytes = b"#!/bin/sh\nexec mios-fixture-old \"$@\"\n";
            std::fs::write(&source_shim, shim_bytes).unwrap();
            let folded_shim = source_shim.with_file_name("folded-shim");
            std::fs::write(&folded_shim, shim_bytes).unwrap();
            let folded_program = source_shim.with_file_name("folded-program");
            std::fs::write(&folded_program, crate::native_catalog_tests::static_pie()).unwrap();
            let artifact = root.path().join("fixture");
            std::fs::write(&artifact, crate::native_catalog_tests::static_pie()).unwrap();

            install_verified(root.path(), &artifact, root.path(), "x86_64", &selected).unwrap();

            assert_eq!(std::fs::read(&source_shim).unwrap(), shim_bytes);
            assert!(!source_shim.is_symlink());
            assert_eq!(std::fs::read(&folded_shim).unwrap(), shim_bytes);
            assert!(!folded_shim.is_symlink());
            assert!(folded_program.is_symlink());
            assert!(root.path().join("usr/bin/fixture").is_file());
        }
        #[test]
        fn directory_policy_rejects_traversal_and_symlink_escape() {
            let root = tempfile::tempdir().unwrap();
            let foreign = tempfile::tempdir().unwrap();
            assert!(checked_directory(root.path(), "/usr/bin/../../etc").is_err());
            std::fs::create_dir_all(root.path().join("usr")).unwrap();
            std::os::unix::fs::symlink(foreign.path(), root.path().join("usr/bin")).unwrap();
            assert!(checked_directory(root.path(), "/usr/bin")
                .unwrap_err()
                .contains("escapes"));
        }
    }
}
pub mod diagnostic;
pub mod progress;
pub mod unit_exec;
pub mod verification;

/// Executable roles are distinct from Cargo libraries and from their shared
/// implementation modules. The SSOT assigns each executable exactly once.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct NativeTarget {
    pub workspace: String,
    pub package: String,
    pub binary: String,
    pub category: String,
    pub install_dir: String,
    pub expose_bin: bool,
    pub compat_dirs: Vec<String>,
    #[serde(default)]
    pub named_aliases: Vec<String>,
    /// Absolute paths of the programs folded into this one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folded_links: Vec<String>,
    pub platform: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeCategory {
    binaries: Vec<String>,
    install_dir: String,
    expose_bin: bool,
    compat_dirs: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub struct NativeWindows {
    pub target: String,
    pub linker: String,
    pub rustflags: Vec<String>,
    pub system_dlls: Vec<String>,
    #[serde(default = "default_windows_driver")]
    pub driver: String,
    #[serde(default)]
    pub driver_version: Option<String>,
}

fn default_windows_driver() -> String {
    "cargo".into()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeConfig {
    workspaces: Vec<String>,
    windows_only: Vec<String>,
    #[serde(default)]
    windows_shared: Vec<String>,
    linux: NativeLinux,
    #[serde(default)]
    #[allow(dead_code)]
    windows: Option<NativeWindows>,
    categories: std::collections::BTreeMap<String, NativeCategory>,
    #[serde(default)]
    aliases: std::collections::BTreeMap<String, mios_resolver::native_aliases::Alias>,
    /// Host program -> programs built into it. Each folded name is a link to its host.
    #[serde(default)]
    folded: std::collections::BTreeMap<String, Vec<String>>,
    /// The same for Windows, and first there: programs only Windows has, or that another host carries on it.
    #[serde(default)]
    folded_windows: std::collections::BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeLinux {
    jobs: u32,
    targets: std::collections::BTreeMap<String, String>,
    linker: String,
    rustflags: Vec<String>,
    pie: std::collections::BTreeMap<String, bool>,
    /// Build with `cargo auditable build` so the locked dependency tree is embedded in the ELF.
    #[serde(default)]
    auditable: bool,
    #[serde(default)]
    #[allow(dead_code)]
    audit_scopes: Vec<String>,
    #[serde(default)]
    #[allow(dead_code)]
    exceptions: Vec<toml::Value>,
}

#[derive(Debug, Serialize)]
pub struct NativeLinuxTarget {
    pub jobs: u32,
    pub target: String,
    pub linker: String,
    pub rustflags: Vec<String>,
    /// [build.native.linux].pie for this architecture: the artifact must be static-pie.
    pub pie: bool,
    /// [build.native.linux].auditable: embed the dependency manifest (`cargo auditable build`).
    pub auditable: bool,
}

/// Resolve build policy from the same catalog used for executable discovery.
pub fn native_linux_target(
    root: &std::path::Path,
    arch: &str,
) -> Result<NativeLinuxTarget, String> {
    linux_target(&resolved_native_config(root)?, arch)
}

fn linux_target(config: &NativeConfig, arch: &str) -> Result<NativeLinuxTarget, String> {
    let target = config
        .linux
        .targets
        .get(arch)
        .ok_or_else(|| format!("SSOT has no native Linux target for {arch}"))?;
    let pie = *config
        .linux
        .pie
        .get(arch)
        .ok_or_else(|| format!("SSOT has no [build.native.linux].pie entry for {arch}"))?;
    Ok(NativeLinuxTarget {
        jobs: config.linux.jobs,
        target: target.clone(),
        linker: config.linux.linker.clone(),
        rustflags: config.linux.rustflags.clone(),
        pie,
        auditable: config.linux.auditable,
    })
}

/// Inspect ELF rather than trusting its filename, executable bit or Cargo exit.
/// Static PIE may have relocation tables; it must not need a loader or DSOs.
/// With `require_pie` the file must be ET_DYN carrying DT_FLAGS_1 & DF_1_PIE,
/// which also refuses a dependency-free shared object and a silent -static
/// fallback that drops ASLR.
pub fn verify_static_elf(data: &[u8], arch: &str, require_pie: bool) -> Result<(), String> {
    fn word(data: &[u8], offset: usize, width: usize) -> Result<u64, String> {
        let end = offset.checked_add(width).ok_or("ELF offset overflow")?;
        let bytes = data.get(offset..end).ok_or("truncated ELF table")?;
        Ok(bytes
            .iter()
            .enumerate()
            .fold(0, |n, (i, byte)| n | ((*byte as u64) << (i * 8))))
    }
    if data.len() < 64
        || data.get(..4) != Some(b"\x7fELF")
        || data[4] != 2
        || data[5] != 1
        || data[6] != 1
    {
        return Err("expected a complete little-endian ELF64 executable".into());
    }
    let machine = match arch {
        "x86_64" => 62,
        "aarch64" => 183,
        _ => return Err(format!("unsupported ELF architecture {arch}")),
    };
    if word(data, 18, 2)? != machine || !matches!(word(data, 16, 2)?, 2 | 3) {
        return Err("ELF architecture or executable type does not match selected target".into());
    }
    let offset = usize::try_from(word(data, 32, 8)?).map_err(|_| "ELF program offset overflow")?;
    let size = word(data, 54, 2)? as usize;
    let count = word(data, 56, 2)? as usize;
    if offset < 64
        || word(data, 52, 2)? != 64
        || word(data, 20, 4)? != 1
        || size != 56
        || count == 0
        || count == 0xffff
    {
        return Err("invalid ELF program header dimensions".into());
    }
    let entry_point = word(data, 24, 8)?;
    let elf_type = word(data, 16, 2)?;
    let mut flags_1 = 0_u64;
    let mut executable_entry = false;
    for index in 0..count {
        let base = index
            .checked_mul(size)
            .and_then(|n| offset.checked_add(n))
            .ok_or("ELF table overflow")?;
        let end = base.checked_add(size).ok_or("ELF table overflow")?;
        data.get(base..end).ok_or("truncated ELF program header")?;
        match word(data, base, 4)? {
            1 => {
                let start = usize::try_from(word(data, base + 8, 8)?)
                    .map_err(|_| "ELF load offset overflow")?;
                let length = usize::try_from(word(data, base + 32, 8)?)
                    .map_err(|_| "ELF load length overflow")?;
                let stop = start
                    .checked_add(length)
                    .ok_or("ELF load segment overflow")?;
                let address = word(data, base + 16, 8)?;
                let memory = word(data, base + 40, 8)?;
                let memory_end = address
                    .checked_add(memory)
                    .ok_or("ELF virtual address overflow")?;
                if data.get(start..stop).is_none() || length as u64 > memory {
                    return Err("truncated ELF load segment".into());
                }
                if word(data, base + 4, 4)? & 1 != 0
                    && entry_point >= address
                    && entry_point < memory_end
                {
                    executable_entry = true;
                }
            }
            3 => return Err("static policy rejects ELF interpreter (PT_INTERP)".into()),
            2 => {
                let start = usize::try_from(word(data, base + 8, 8)?)
                    .map_err(|_| "ELF dynamic offset overflow")?;
                let length = usize::try_from(word(data, base + 32, 8)?)
                    .map_err(|_| "ELF dynamic length overflow")?;
                let stop = start
                    .checked_add(length)
                    .ok_or("ELF dynamic table overflow")?;
                if length % 16 != 0 || data.get(start..stop).is_none() {
                    return Err("truncated ELF dynamic table".into());
                }
                for entry in (start..stop).step_by(16) {
                    match word(data, entry, 8)? {
                        0 => break,
                        1 => {
                            return Err(
                                "static policy rejects dynamic dependency (DT_NEEDED)".into()
                            )
                        }
                        0x6fff_fffb => flags_1 = word(data, entry + 8, 8)?,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if !executable_entry {
        return Err("ELF has no executable load segment containing its entry point".into());
    }
    if require_pie && (elf_type != 3 || flags_1 & 0x0800_0000 == 0) {
        return Err(
            "[build.native.linux].pie requires a static-pie executable (ET_DYN with DF_1_PIE)"
                .into(),
        );
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct NativeMetadata {
    workspace_members: Vec<String>,
    packages: Vec<NativePackage>,
}

#[derive(Debug, Deserialize)]
struct NativePackage {
    id: String,
    name: String,
    targets: Vec<NativeCargoTarget>,
}

#[derive(Debug, Deserialize)]
struct NativeCargoTarget {
    name: String,
    kind: Vec<String>,
}

#[cfg(test)]
fn native_config(ssot: &str) -> Result<NativeConfig, String> {
    let doc: toml::Value = toml::from_str(ssot).map_err(|e| format!("native catalog TOML: {e}"))?;
    native_config_document(&doc)
}

fn resolved_native_config(root: &std::path::Path) -> Result<NativeConfig, String> {
    native_config_document(&native_document(root)?)
}

fn native_document(root: &std::path::Path) -> Result<toml::Value, String> {
    mios_resolver::resolve_projection(root)
        .map_err(|e| format!("cannot resolve layered native SSOT: {e}"))
}

fn native_config_document(doc: &toml::Value) -> Result<NativeConfig, String> {
    let config: NativeConfig = doc
        .get("build")
        .and_then(|v| v.get("native"))
        .ok_or("SSOT has no [build.native] catalog")?
        .clone()
        .try_into()
        .map_err(|e| format!("[build.native]: {e}"))?;
    let required = ["cli", "apps", "services", "daemons"];
    if config.linux.jobs == 0
        || config.linux.targets.is_empty()
        || config.linux.targets.iter().any(|(arch, target)| {
            !matches!(
                (arch.as_str(), target.as_str()),
                ("x86_64", "x86_64-unknown-linux-musl") | ("aarch64", "aarch64-unknown-linux-musl")
            )
        })
    {
        return Err("native Linux targets must declare supported architecture/musl pairs".into());
    }
    if config.linux.targets.keys().ne(config.linux.pie.keys()) {
        return Err("[build.native.linux].pie must name exactly the target architectures".into());
    }
    if config.linux.linker != "rust-lld"
        || config.linux.rustflags != ["-C", "target-feature=+crt-static"]
    {
        return Err("native Linux policy requires rust-lld and a static C runtime".into());
    }
    if config.categories.len() != required.len()
        || required
            .iter()
            .any(|name| !config.categories.contains_key(*name))
    {
        return Err(
            "[build.native.categories] must declare cli, apps, services and daemons exactly".into(),
        );
    }
    if config.workspaces.is_empty() {
        return Err("[build.native].workspaces is empty".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    for workspace in &config.workspaces {
        if workspace.is_empty()
            || workspace.starts_with('/')
            || workspace.contains('\\')
            || workspace.chars().any(char::is_control)
            || workspace
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == ".." || part.contains(':'))
            || !seen.insert(workspace)
        {
            return Err(format!(
                "invalid or duplicate native workspace {workspace:?}"
            ));
        }
    }
    seen.clear();
    for (category, group) in &config.categories {
        if group.install_dir != "/usr/bin" && group.install_dir != "/usr/libexec/mios" {
            return Err(format!(
                "native {category}: install_dir must be /usr/bin or /usr/libexec/mios"
            ));
        }
        if group
            .compat_dirs
            .iter()
            .any(|directory| directory != "/usr/bin" && directory != "/usr/libexec/mios")
        {
            return Err(format!(
                "native {category}: unsupported compatibility directory"
            ));
        }
        for binary in &group.binaries {
            if binary.is_empty()
                || !binary
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                return Err(format!("native {category}: invalid executable name"));
            }
            if !seen.insert(binary) {
                return Err(format!(
                    "native binary {binary} occurs in multiple categories"
                ));
            }
        }
    }
    if seen.is_empty() {
        return Err("native categories declare zero executables".into());
    }
    let mut windows = std::collections::BTreeSet::new();
    for binary in &config.windows_only {
        if !seen.contains(binary) || !windows.insert(binary) {
            return Err(format!(
                "windows_only contains unknown or duplicate native binary {binary}"
            ));
        }
    }
    for binary in &config.windows_shared {
        if !seen.contains(binary) || !windows.insert(binary) {
            return Err(format!(
                "windows_shared contains unknown, duplicate or Windows-only native binary {binary}"
            ));
        }
    }
    for (name, alias) in &config.aliases {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            || seen.contains(name)
        {
            return Err(format!("invalid or colliding native alias {name:?}"));
        }
        if alias.binary != "miosd"
            || !seen.contains(&alias.binary)
            || alias.platform != "linux"
            || !supports_platform(&config, &alias.binary, &alias.platform)
        {
            return Err(format!(
                "native alias {name}: unsupported command owner or platform"
            ));
        }
    }
    for (table, hosts, platform) in [
        ("folded", &config.folded, "linux"),
        ("folded_windows", &config.folded_windows, "windows"),
    ] {
        let builds =
            |name: &String| seen.contains(name) && supports_platform(&config, name, platform);
        let mut folded = std::collections::BTreeSet::new();
        for (host, names) in hosts {
            if !builds(host) || folded_host(&config, host, platform).is_some() {
                return Err(format!(
                    "[build.native.{table}] {host} cannot host programs"
                ));
            }
            for name in names {
                if !builds(name) || name == host || !folded.insert(name) {
                    return Err(format!(
                        "[build.native.{table}] {host}: {name} is unknown, not a {platform} program or folded twice"
                    ));
                }
            }
        }
    }
    for binary in &config.windows_shared {
        if let Some(host) = folded_host(&config, binary, "windows") {
            if !supports_platform(&config, host, "windows") {
                return Err(format!(
                    "[build.native.folded] {host} is not built for Windows, but {binary} is"
                ));
            }
        }
    }
    Ok(config)
}

fn folded_host<'a>(config: &'a NativeConfig, binary: &str, platform: &str) -> Option<&'a str> {
    let windows = (platform == "windows").then_some(&config.folded_windows);
    windows
        .into_iter()
        .chain([&config.folded])
        .flatten()
        .find(|(_, names)| names.iter().any(|name| name == binary))
        .map(|(host, _)| host.as_str())
}

/// Every program `platform` ships, folded or not.
fn shipped_names<'a>(config: &'a NativeConfig, platform: &'a str) -> impl Iterator<Item = &'a str> {
    config
        .categories
        .values()
        .flat_map(|group| &group.binaries)
        .filter(move |binary| supports_platform(config, binary, platform))
        .map(String::as_str)
}

/// Every path a program folded into `host` was installed at.
fn folded_links(config: &NativeConfig, host: &str, platform: &str) -> Vec<String> {
    if platform != "linux" {
        return Vec::new();
    }
    let mut links = std::collections::BTreeSet::new();
    for name in config.folded.get(host).into_iter().flatten() {
        for group in config
            .categories
            .values()
            .filter(|g| g.binaries.contains(name))
        {
            let exposed = group.expose_bin.then_some("/usr/bin");
            for directory in std::iter::once(group.install_dir.as_str())
                .chain(group.compat_dirs.iter().map(String::as_str))
                .chain(exposed)
            {
                links.insert(format!("{directory}/{name}"));
            }
        }
    }
    links.into_iter().collect()
}

fn alias_names(config: &NativeConfig, binary: &str, platform: &str) -> Vec<String> {
    config
        .aliases
        .iter()
        .filter(|(_, alias)| alias.binary == binary && alias.platform == platform)
        .map(|(name, _)| name.clone())
        .collect()
}

/// Runtime aliases resolve through the operator's normal layered policy; no Cargo.
pub fn native_alias_command(
    root: &std::path::Path,
    name: &str,
) -> Result<Option<mios_resolver::native_aliases::Command>, String> {
    let document = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let config = native_config_document(&document)?;
    Ok(config
        .aliases
        .get(name)
        .filter(|alias| alias.binary == "miosd" && alias.platform == std::env::consts::OS)
        .map(|alias| alias.command))
}

/// Whether `binary` is an executable of its own on `platform`, not a link to the program it is folded into.
fn builds_apart(config: &NativeConfig, binary: &str, platform: &str) -> bool {
    supports_platform(config, binary, platform) && folded_host(config, binary, platform).is_none()
}

fn supports_platform(config: &NativeConfig, binary: &str, platform: &str) -> bool {
    match platform {
        "linux" => !config.windows_only.iter().any(|name| name == binary),
        "windows" => config
            .windows_only
            .iter()
            .chain(&config.windows_shared)
            .any(|name| name == binary),
        _ => false,
    }
}

fn plan_native_metadata(
    config: &NativeConfig,
    metadata: &[(String, NativeMetadata)],
    platform: &str,
) -> Result<Vec<NativeTarget>, String> {
    if platform != "linux" && platform != "windows" {
        return Err(format!("unsupported native platform {platform:?}"));
    }
    let mut observed = std::collections::BTreeSet::new();
    let mut plan = Vec::new();
    for (workspace, data) in metadata {
        let members: std::collections::BTreeSet<_> = data.workspace_members.iter().collect();
        for package in &data.packages {
            if !members.contains(&package.id) {
                continue;
            }
            for target in &package.targets {
                if !target.kind.iter().any(|kind| kind == "bin") {
                    continue;
                }
                if !observed.insert(target.name.clone()) {
                    return Err(format!(
                        "multiple Cargo targets declare native binary {}",
                        target.name
                    ));
                }
                let (category, group) = config
                    .categories
                    .iter()
                    .find(|(_, group)| group.binaries.contains(&target.name))
                    .ok_or_else(|| {
                        format!(
                            "Cargo executable {} has no SSOT native category",
                            target.name
                        )
                    })?;
                if !builds_apart(config, &target.name, platform) {
                    continue;
                }
                plan.push(NativeTarget {
                    workspace: workspace.clone(),
                    package: package.name.clone(),
                    binary: target.name.clone(),
                    category: category.clone(),
                    install_dir: group.install_dir.clone(),
                    expose_bin: group.expose_bin,
                    compat_dirs: group.compat_dirs.clone(),
                    named_aliases: alias_names(config, &target.name, platform),
                    folded_links: folded_links(config, &target.name, platform),
                    platform: platform.into(),
                });
            }
        }
    }
    for group in config.categories.values() {
        for binary in &group.binaries {
            if !observed.contains(binary) {
                return Err(format!(
                    "SSOT native executable {binary} has no Cargo binary target"
                ));
            }
        }
    }
    if plan.is_empty() {
        return Err(format!("native plan selects zero {platform} executables"));
    }
    plan.sort_by(|a, b| {
        (&a.category, &a.workspace, &a.binary).cmp(&(&b.category, &b.workspace, &b.binary))
    });
    Ok(plan)
}

/// Cargo is queried without compiling. Both workspaces must be inspected,
/// including platform-specific binaries, before any selected artifact installs.
pub fn native_target_plan(
    root: &std::path::Path,
    platform: &str,
) -> Result<Vec<NativeTarget>, String> {
    if platform != "linux" && platform != "windows" {
        return Err(format!("unsupported native platform {platform:?}"));
    }
    let config = resolved_native_config(root)?;
    let metadata = native_workspace_metadata(root, &config)?;
    plan_native_metadata(&config, &metadata, platform)
}

fn native_workspace_metadata(
    root: &std::path::Path,
    config: &NativeConfig,
) -> Result<Vec<(String, NativeMetadata)>, String> {
    let mut metadata = Vec::new();
    for workspace in &config.workspaces {
        let output = std::process::Command::new("cargo")
            .args([
                "metadata",
                "--no-deps",
                "--format-version",
                "1",
                "--offline",
                "--locked",
            ])
            .current_dir(root.join(workspace))
            .output()
            .map_err(|e| format!("native metadata for {workspace}: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "native metadata for {workspace} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let data = serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("invalid Cargo metadata for {workspace}: {e}"))?;
        metadata.push((workspace.clone(), data));
    }
    Ok(metadata)
}

#[cfg(test)]
mod native_catalog_tests {
    use super::*;
    fn elf(extra: u32) -> Vec<u8> {
        let mut data = vec![0_u8; 256];
        data[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        data[16..18].copy_from_slice(&2_u16.to_le_bytes());
        data[18..20].copy_from_slice(&62_u16.to_le_bytes());
        data[20..24].copy_from_slice(&1_u32.to_le_bytes());
        data[24..32].copy_from_slice(&0x1080_u64.to_le_bytes());
        data[32..40].copy_from_slice(&64_u64.to_le_bytes());
        data[52..54].copy_from_slice(&64_u16.to_le_bytes());
        data[54..56].copy_from_slice(&56_u16.to_le_bytes());
        data[56..58].copy_from_slice(&2_u16.to_le_bytes());
        data[64..68].copy_from_slice(&1_u32.to_le_bytes());
        data[68..72].copy_from_slice(&5_u32.to_le_bytes());
        data[80..88].copy_from_slice(&0x1000_u64.to_le_bytes());
        data[96..104].copy_from_slice(&256_u64.to_le_bytes());
        data[104..112].copy_from_slice(&256_u64.to_le_bytes());
        data[120..124].copy_from_slice(&extra.to_le_bytes());
        if extra == 2 {
            data[128..136].copy_from_slice(&224_u64.to_le_bytes());
            data[152..160].copy_from_slice(&32_u64.to_le_bytes());
        }
        data
    }
    #[test]
    fn static_policy_resolves_both_architectures_and_rejects_drift() {
        let config = native_config(CATALOG).unwrap();
        assert_eq!(
            linux_target(&config, "x86_64").unwrap().target,
            "x86_64-unknown-linux-musl"
        );
        assert_eq!(
            linux_target(&config, "aarch64").unwrap().target,
            "aarch64-unknown-linux-musl"
        );
        assert!(linux_target(&config, "unknown").is_err());
        assert!(
            native_config(&CATALOG.replace("unknown-linux-musl", "unknown-linux-gnu")).is_err()
        );
        assert!(native_config(&CATALOG.replace("+crt-static", "-crt-static")).is_err());
        assert!(linux_target(&config, "x86_64").unwrap().pie);
        assert!(!linux_target(&config, "aarch64").unwrap().pie);
        assert!(native_config(&CATALOG.replace(", aarch64 = false }", " }")).is_err());
    }
    #[test]
    fn static_elf_accepts_executables_and_static_pie_relocations() {
        verify_static_elf(&elf(0), "x86_64", false).unwrap();
        let mut pie = elf(2);
        pie[16..18].copy_from_slice(&3_u16.to_le_bytes());
        pie[224..232].copy_from_slice(&7_u64.to_le_bytes());
        verify_static_elf(&pie, "x86_64", false).unwrap();
    }
    pub(super) fn static_pie() -> Vec<u8> {
        let mut pie = elf(2);
        pie[16..18].copy_from_slice(&3_u16.to_le_bytes());
        pie[224..232].copy_from_slice(&0x6fff_fffb_u64.to_le_bytes());
        pie[232..240].copy_from_slice(&0x0800_0001_u64.to_le_bytes());
        pie
    }
    #[test]
    fn required_pie_accepts_only_static_pie() {
        verify_static_elf(&static_pie(), "x86_64", true).unwrap();
        // A non-PIE static executable: what a silent -static fallback produces.
        assert!(verify_static_elf(&elf(0), "x86_64", true)
            .unwrap_err()
            .contains("static-pie"));
        // ET_DYN without DF_1_PIE: a dependency-free shared object.
        let mut shared = static_pie();
        shared[232..240].copy_from_slice(&1_u64.to_le_bytes());
        assert!(verify_static_elf(&shared, "x86_64", true).is_err());
    }
    #[test]
    fn static_elf_rejects_loader_and_dynamic_dependencies() {
        assert!(verify_static_elf(&elf(3), "x86_64", false)
            .unwrap_err()
            .contains("PT_INTERP"));
        let mut dynamic = elf(2);
        dynamic[224..232].copy_from_slice(&1_u64.to_le_bytes());
        assert!(verify_static_elf(&dynamic, "x86_64", false)
            .unwrap_err()
            .contains("DT_NEEDED"));
    }
    #[test]
    fn static_elf_rejects_foreign_and_truncated_artifacts() {
        assert!(verify_static_elf(b"MZ", "x86_64", false).is_err());
        assert!(verify_static_elf(&elf(0), "aarch64", false).is_err());
        assert!(verify_static_elf(&elf(0)[..100], "x86_64", false).is_err());
        let mut invalid = elf(0);
        invalid[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(verify_static_elf(&invalid, "x86_64", false).is_err());
        let mut no_entry = elf(0);
        no_entry[24..32].copy_from_slice(&0_u64.to_le_bytes());
        assert!(verify_static_elf(&no_entry, "x86_64", false).is_err());
    }
    const CATALOG: &str = r#"
[build.native]
workspaces = ["tools/native", "src/mios-rs"]
windows_only = ["wallpaper"]
[build.native.linux]
jobs = 2
targets = { x86_64 = "x86_64-unknown-linux-musl", aarch64 = "aarch64-unknown-linux-musl" }
linker = "rust-lld"
rustflags = ["-C", "target-feature=+crt-static"]
pie = { x86_64 = true, aarch64 = false }
[build.native.categories.cli]
binaries = ["tool"]
install_dir = "/usr/bin"
expose_bin = false
compat_dirs = ["/usr/libexec/mios"]
[build.native.categories.apps]
binaries = ["app"]
install_dir = "/usr/bin"
expose_bin = false
compat_dirs = []
[build.native.categories.services]
binaries = ["seeder"]
install_dir = "/usr/libexec/mios"
expose_bin = false
compat_dirs = []
[build.native.categories.daemons]
binaries = ["agent", "wallpaper"]
install_dir = "/usr/libexec/mios"
expose_bin = true
compat_dirs = []
"#;
    fn metadata(names: &[&str]) -> Vec<(String, NativeMetadata)> {
        let targets: Vec<_> = names
            .iter()
            .map(|name| serde_json::json!({"name": name,"kind":["bin"]}))
            .collect();
        let value = serde_json::json!({"workspace_members":["opaque-member", "library-member"],"packages":[
            {"id":"opaque-member","name":"package","targets":targets},
            {"id":"not-member","name":"dependency","targets":[{"name":"foreign","kind":["bin"]}]},
            {"id":"library-member","name":"library","targets":[{"name":"shared","kind":["lib"]}]}]});
        vec![(
            "tools/native".into(),
            serde_json::from_value(value).unwrap(),
        )]
    }
    fn all() -> Vec<(String, NativeMetadata)> {
        metadata(&["tool", "app", "seeder", "agent", "wallpaper"])
    }
    #[test]
    fn multicall_aliases_require_known_owners_commands_platforms_and_unique_safe_names() {
        let source = include_str!("../../../../usr/share/mios/mios.toml");
        let config = native_config(source).unwrap();
        assert_eq!(
            alias_names(&config, "miosd", "linux"),
            vec![
                "mios-build-status".to_string(),
                "mios-build-tail".to_string()
            ]
        );
        assert!(alias_names(&config, "miosd", "windows").is_empty());
        for (key, value) in [
            ("binary", "missing"),
            ("binary", "mios-gen"),
            ("command", "unregistered-command"),
            ("platform", "windows"),
        ] {
            let mut document: toml::Value = source.parse().unwrap();
            document["build"]["native"]["aliases"]["mios-build-status"][key] = value.into();
            assert!(native_config_document(&document).is_err(), "{key}={value}");
        }
        for name in ["miosd", "../escape", "invalid/name"] {
            let mut document: toml::Value = source.parse().unwrap();
            let alias = document["build"]["native"]["aliases"]["mios-build-status"].clone();
            document["build"]["native"]["aliases"]
                .as_table_mut()
                .unwrap()
                .insert(name.into(), alias);
            assert!(native_config_document(&document).is_err(), "{name}");
        }
    }

    #[test]
    fn categories_cover_roles_without_copying_libraries_or_dependencies() {
        let plan = plan_native_metadata(&native_config(CATALOG).unwrap(), &all(), "linux").unwrap();
        assert_eq!(plan.len(), 4);
        assert_eq!(
            plan.iter()
                .map(|target| target.category.as_str())
                .collect::<Vec<_>>(),
            vec!["apps", "cli", "daemons", "services"]
        );
        assert_eq!(
            plan.iter()
                .find(|target| target.binary == "tool")
                .unwrap()
                .compat_dirs,
            vec!["/usr/libexec/mios"]
        );
    }
    #[test]
    fn platform_selection_preserves_windows_daemon() {
        let plan =
            plan_native_metadata(&native_config(CATALOG).unwrap(), &all(), "windows").unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].binary, "wallpaper");
        assert_eq!(plan[0].category, "daemons");
    }
    #[test]
    fn shared_executables_are_required_on_both_platforms() {
        let catalog = CATALOG.replace(
            "windows_only = [\"wallpaper\"]",
            "windows_only = [\"wallpaper\"]\nwindows_shared = [\"tool\"]",
        );
        let config = native_config(&catalog).unwrap();
        let windows = plan_native_metadata(&config, &all(), "windows").unwrap();
        assert_eq!(windows.len(), 2);
        assert!(windows.iter().any(|target| target.binary == "tool"));
        let linux = plan_native_metadata(&config, &all(), "linux").unwrap();
        assert!(linux.iter().any(|target| target.binary == "tool"));
        assert!(!linux.iter().any(|target| target.binary == "wallpaper"));
        for invalid in ["missing", "wallpaper", "tool\", \"tool"] {
            assert!(native_config(&catalog.replace(
                "windows_shared = [\"tool\"]",
                &format!("windows_shared = [\"{invalid}\"]")
            ))
            .is_err());
        }
    }

    #[test]
    fn duplicate_category_membership_fails() {
        assert!(
            native_config(&CATALOG.replace("binaries = [\"app\"]", "binaries = [\"tool\"]"))
                .unwrap_err()
                .contains("multiple categories")
        );
    }
    #[test]
    fn missing_category_fails() {
        assert!(
            native_config(&CATALOG.replace("categories.services", "categories.other"))
                .unwrap_err()
                .contains("must declare")
        );
    }
    #[test]
    fn unclassified_cargo_target_fails() {
        assert!(plan_native_metadata(
            &native_config(CATALOG).unwrap(),
            &metadata(&["tool", "app", "seeder", "agent", "wallpaper", "unknown"]),
            "linux"
        )
        .unwrap_err()
        .contains("unknown has no SSOT"));
    }
    #[test]
    fn stale_registry_entry_fails() {
        assert!(plan_native_metadata(
            &native_config(CATALOG).unwrap(),
            &metadata(&["tool", "app", "seeder", "agent"]),
            "linux"
        )
        .unwrap_err()
        .contains("wallpaper has no Cargo"));
    }
    #[test]
    fn duplicate_cargo_binary_fails() {
        assert!(plan_native_metadata(
            &native_config(CATALOG).unwrap(),
            &metadata(&["tool", "app", "seeder", "agent", "wallpaper", "tool"]),
            "linux"
        )
        .unwrap_err()
        .contains("multiple Cargo"));
    }
    #[test]
    fn unsupported_platform_fails() {
        assert!(
            plan_native_metadata(&native_config(CATALOG).unwrap(), &all(), "other")
                .unwrap_err()
                .contains("unsupported")
        );
    }
    #[test]
    fn workspace_traversal_and_install_escape_fail() {
        assert!(
            native_config(&CATALOG.replace("tools/native", "tools\\tnative"))
                .unwrap_err()
                .contains("workspace")
        );
        assert!(
            native_config(&CATALOG.replace("tools/native", "../outside"))
                .unwrap_err()
                .contains("workspace")
        );
        assert!(native_config(&CATALOG.replace("/usr/bin", "/var/bin"))
            .unwrap_err()
            .contains("install_dir"));
    }
    #[test]
    fn unknown_windows_binary_fails() {
        assert!(native_config(&CATALOG.replace(
            "windows_only = [\"wallpaper\"]",
            "windows_only = [\"missing\"]"
        ))
        .unwrap_err()
        .contains("windows_only"));
    }
    #[test]
    fn malformed_and_empty_catalogs_fail() {
        assert!(native_config("broken = [").unwrap_err().contains("TOML"));
        assert!(native_config(&CATALOG.replace(
            "workspaces = [\"tools/native\", \"src/mios-rs\"]",
            "workspaces = []"
        ))
        .unwrap_err()
        .contains("empty"));
        assert!(native_config(&CATALOG.replace("expose_bin = false", "expose_bin = 1")).is_err());
    }
    #[test]
    fn shipped_ssot_matches_both_real_cargo_workspaces() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let config = resolved_native_config(&root).unwrap();
        let metadata = native_workspace_metadata(&root, &config).unwrap();
        assert_eq!(
            metadata
                .iter()
                .map(|(workspace, _)| workspace.as_str())
                .collect::<Vec<_>>(),
            vec!["tools/native", "src/mios-rs"]
        );
        let plan = plan_native_metadata(&config, &metadata, "linux").unwrap();
        let controls = plan
            .iter()
            .find(|target| target.binary == "mios-controls")
            .unwrap();
        assert_eq!(controls.category, "cli");
        assert_eq!(controls.install_dir, "/usr/bin");
        assert_eq!(controls.compat_dirs, vec!["/usr/libexec/mios"]);
        assert!(!controls.expose_bin);
        let windows = plan_native_metadata(&config, &metadata, "windows").unwrap();
        assert!(!windows
            .iter()
            .any(|target| target.binary == "mios-controls"));
        // The monitor is a name of miosd on both.
        for (platform, plan) in [("linux", &plan), ("windows", &windows)] {
            assert!(!plan.iter().any(|target| target.binary == "mios-mon"));
            assert!(shipped_names(&config, platform).any(|name| name == "mios-mon"));
            assert_eq!(folded_host(&config, "mios-mon", platform), Some("miosd"));
        }
        // Windows carries the wallpaper in its own launcher, Linux in miosd.
        assert!(windows.iter().any(|target| target.binary == "mios-launch"));
        assert!(!windows
            .iter()
            .any(|target| target.binary == "mios-wallpaperd"));
        assert!(shipped_names(&config, "windows").any(|name| name == "mios-wallpaperd"));
        assert_eq!(
            folded_host(&config, "mios-wallpaperd", "windows"),
            Some("mios-launch")
        );
        assert!(plan.iter().any(|target| target.binary == "mios-gen"
            && target
                .folded_links
                .contains(&"/usr/bin/mios-render-quadlets".to_string())));
        assert!(plan
            .iter()
            .any(|target| target.binary == "mios-node" && target.category == "daemons"));
        assert!(plan.iter().any(|target| target.binary == "miosd"
            && target
                .folded_links
                .contains(&"/usr/bin/mios-wallpaperd".to_string())));
        assert!(plan.len() >= 10);

        // Reproduce the CI failure against real Cargo metadata, including the
        // Windows plan: Linux-only executables still require classification.
        let mut missing = native_document(&root).unwrap();
        let cli = missing["build"]["native"]["categories"]["cli"]["binaries"]
            .as_array_mut()
            .unwrap();
        let before = cli.len();
        cli.retain(|name| name.as_str() != Some("mios-controls"));
        assert_eq!(cli.len() + 1, before);
        let incomplete = native_config_document(&missing).unwrap();
        for platform in ["linux", "windows"] {
            assert_eq!(
                plan_native_metadata(&incomplete, &metadata, platform).unwrap_err(),
                "Cargo executable mios-controls has no SSOT native category"
            );
        }
    }
}

#[derive(Debug, Serialize)]
pub struct PhaseCatalogRow {
    pub ordinal: u32,
    pub script: String,
    pub stage: &'static str,
    pub deps: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<mios_resolver::phases::NativeHandler>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Phase {
    pub ordinal: String,
    pub name: String,
    pub script: String,
    pub fatal: bool,
    pub apply_class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<mios_resolver::phases::NativeHandler>,
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[{}] {} ({}) [fatal={}]",
            self.ordinal, self.name, self.script, self.fatal
        )
    }
}

pub struct PhaseRegistry {
    phases: Vec<Phase>,
}

#[derive(Deserialize)]
struct BuildPhasesTable {
    list: Vec<Phase>,
}

#[derive(Deserialize)]
struct BuildToml {
    phases: Option<BuildPhasesTable>,
}

#[derive(Deserialize)]
struct MiosTomlRoot {
    build: Option<BuildToml>,
}

/// Why loading the registry returns an error instead of a phase list.
///
/// Each variant is a case that used to resolve to a six-phase hardcoded default
/// and exit 0, which made a build that ran six of seventy-one phases
/// indistinguishable from a complete one.
#[derive(Debug, thiserror::Error, miette::Diagnostic)]
pub enum RegistryError {
    #[error("cannot read the phase registry at {path}: {source}")]
    #[diagnostic(
        code(mios::build::registry_unreadable),
        help("run from the repo root or set MIOS_ROOT so mios.toml resolves")
    )]
    Unreadable {
        path: String,
        source: std::io::Error,
    },
    #[error("cannot parse {path} as TOML: {detail}")]
    #[diagnostic(
        code(mios::build::registry_unparseable),
        help("`mios-check {path}` reports the exact line and span")
    )]
    Unparseable { path: String, detail: String },
    #[error(
        "{path} declares no [build.phases].list -- the phase order is SSOT-owned \
         and there is no default to fall back to"
    )]
    #[diagnostic(
        code(mios::build::registry_missing),
        help("add [build.phases].list to mios.toml")
    )]
    Missing { path: String },
    #[error("[build.phases].list in {path} is empty -- a build of zero phases is not a build")]
    #[diagnostic(
        code(mios::build::registry_empty),
        help("list the phase scripts under [build.phases].list")
    )]
    Empty { path: String },
}

impl PhaseRegistry {
    /// Load the phase list from `[build.phases].list` in mios.toml.
    ///
    /// This used to swallow every failure and return a six-phase hardcoded
    /// registry (Law 7: NO-HARDCODE). Nothing in the tree could tell the two
    /// apart: `miosd build --list` printed six script names and exited 0, and
    /// automation/build.sh took that list verbatim. A build launched from the
    /// wrong working directory -- MIOS_ROOT defaults to "." -- would therefore
    /// run 01, 02, 05, 07, 98, 99 and report BUILD COMPLETE, having skipped the
    /// kernel config, GPU wiring, SELinux, services, the whole AI plane and
    /// finalize. The registry now refuses rather than guesses (task_962).
    pub fn load_from_toml(path: &std::path::Path) -> Result<Self, RegistryError> {
        let shown = path.display().to_string();
        let content =
            std::fs::read_to_string(path).map_err(|source| RegistryError::Unreadable {
                path: shown.clone(),
                source,
            })?;
        let root =
            toml::from_str::<MiosTomlRoot>(&content).map_err(|e| RegistryError::Unparseable {
                path: shown.clone(),
                detail: e.to_string(),
            })?;
        let phases = root
            .build
            .and_then(|b| b.phases)
            .ok_or(RegistryError::Missing {
                path: shown.clone(),
            })?;
        if phases.list.is_empty() {
            return Err(RegistryError::Empty { path: shown });
        }
        Ok(Self {
            phases: phases.list,
        })
    }

    pub fn phases(&self) -> &[Phase] {
        &self.phases
    }

    pub fn phase(&self, identity: &str) -> Result<&Phase, String> {
        self.phases
            .iter()
            .find(|phase| phase.script == identity)
            .ok_or_else(|| format!("unregistered build phase {identity:?}"))
    }

    /// Publish all logical phases in dependency order, including native handlers.
    /// This catalog never scans physical scripts and never selects a profile.
    pub fn catalog(&self) -> Result<Vec<PhaseCatalogRow>, String> {
        let mut rows = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut previous: Option<String> = None;
        for phase in &self.phases {
            let identity = &phase.script;
            if phase.ordinal.len() != 2
                || !phase.ordinal.bytes().all(|b| b.is_ascii_digit())
                || !identity.starts_with(&format!("{}-", phase.ordinal))
                || !identity.ends_with(".sh")
                || !identity
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                || !seen.insert(identity)
            {
                return Err(format!(
                    "invalid or duplicate build phase identity {identity:?}"
                ));
            }
            rows.push(PhaseCatalogRow {
                ordinal: phase.ordinal.parse().map_err(|e| format!("{e}"))?,
                script: identity.clone(),
                stage: "container",
                deps: previous.iter().cloned().collect(),
                native: phase.native,
            });
            previous = Some(identity.clone());
        }
        Ok(rows)
    }

    pub fn print_plan(&self) {
        println!("[mios-build] Execution Plan:");
        for p in &self.phases {
            println!("  {}", p);
        }
    }

    pub fn print_list(&self) {
        for p in &self.phases {
            println!("{}:{}", p.script, p.fatal);
        }
    }
}

/// A profile resolved over its `extends` closure: which phases and package
/// sections it selects. `all` selects every registered phase and section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedProfile {
    pub name: String,
    pub all: bool,
    pub phases: std::collections::BTreeSet<String>,
    pub package_sections: std::collections::BTreeSet<String>,
}

/// `mios.toml [profiles]` (ADR-0025): named selections over the pipeline's own
/// phases and package sections. Every error names what is wrong; nothing
/// resolves to a default selection.
pub struct Profiles {
    table: toml::value::Table,
}

impl Profiles {
    pub fn from_toml_str(text: &str) -> Result<Self, String> {
        let root: toml::Value = text
            .parse()
            .map_err(|e| format!("mios.toml did not parse: {e}"))?;
        let table = root
            .get("profiles")
            .and_then(|v| v.as_table())
            .cloned()
            .ok_or("mios.toml declares no [profiles] table")?;
        Ok(Self { table })
    }

    /// The profile an unparameterised build means: `[profiles].default`.
    pub fn default_name(&self) -> Result<String, String> {
        self.table
            .get("default")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| "[profiles].default is absent".to_string())
    }

    /// A top-level string key of `[profiles]` (`default`).
    pub fn table_str(&self, key: &str) -> Option<String> {
        self.table
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::to_string)
    }

    /// Names of the declared profiles (every sub-table).
    pub fn names(&self) -> Vec<String> {
        self.table
            .iter()
            .filter(|(_, v)| v.is_table())
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// The one profile marked `floor = true`; none or several is an error.
    pub fn floor(&self) -> Result<String, String> {
        let marked: Vec<String> = self
            .table
            .iter()
            .filter(|(_, v)| v.get("floor").and_then(|f| f.as_bool()) == Some(true))
            .map(|(k, _)| k.clone())
            .collect();
        match marked.as_slice() {
            [one] => Ok(one.clone()),
            [] => Err("no profile in [profiles] declares floor = true".to_string()),
            many => Err(format!(
                "more than one profile declares floor = true: {}",
                many.join(", ")
            )),
        }
    }

    fn strings(def: &toml::value::Table, key: &str, prof: &str) -> Result<Vec<String>, String> {
        match def.get(key) {
            None => Ok(Vec::new()),
            Some(toml::Value::Array(a)) => a
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| format!("[profiles.{prof}].{key} holds a non-string"))
                })
                .collect(),
            Some(_) => Err(format!("[profiles.{prof}].{key} is not a list")),
        }
    }

    /// Only the default image may add phases to an already-built floor.
    /// Keep resolve() unchanged for package inventory and image equivalence.
    pub fn delta_from(&self, name: &str, parent: &str) -> Result<ResolvedProfile, String> {
        use std::collections::BTreeSet;
        if parent != self.floor()? || name != self.default_name()? || name == parent {
            return Err("delta requires the configured default profile and Core floor".into());
        }
        let full = self
            .table
            .get(name)
            .and_then(toml::Value::as_table)
            .ok_or("missing default profile")?;
        let core = self.resolve(parent)?;
        if Self::strings(full, "extends", name)? != [parent] || core.all || self.resolve(name)?.all
        {
            return Err(format!(
                "[profiles.{name}] must extend only {parent} without all=true"
            ));
        }
        let adds = full
            .get("adds")
            .and_then(toml::Value::as_table)
            .ok_or("missing Full additions")?;
        let kinds = Self::strings(adds, "kinds", "full.adds")?;
        let permitted = BTreeSet::from(["desktop", "apps", "users"]);
        if kinds.len() != permitted.len()
            || kinds.iter().map(String::as_str).collect::<BTreeSet<_>>() != permitted
            || adds.len() != permitted.len() + 1
        {
            return Err("Full additions must be exactly desktop, apps and users".into());
        }
        let select = |key: &str, field: &str, inherited: &BTreeSet<String>| {
            let mut delta = BTreeSet::new();
            for kind in &kinds {
                let group = adds
                    .get(kind)
                    .and_then(toml::Value::as_table)
                    .ok_or_else(|| format!("missing Full additions for {kind}"))?;
                for item in Self::strings(group, key, &format!("full.adds.{kind}"))? {
                    if inherited.contains(&item) || !delta.insert(item.clone()) {
                        return Err(format!(
                            "duplicate or inherited {key} entry {item} in {kind}"
                        ));
                    }
                }
            }
            let own = Self::strings(full, field, name)?;
            if delta.is_empty()
                || own.len() != delta.len()
                || own.iter().any(|v| !delta.contains(v))
            {
                return Err(format!(
                    "[profiles.{name}].{field} disagrees with its additions"
                ));
            }
            Ok(delta)
        };
        Ok(ResolvedProfile {
            name: name.to_owned(),
            all: false,
            phases: select("phases", "phases", &core.phases)?,
            package_sections: select("sections", "package_sections", &core.package_sections)?,
        })
    }

    /// Resolve `name` over its `extends` closure; a cycle or an unknown name is an error.
    pub fn resolve(&self, name: &str) -> Result<ResolvedProfile, String> {
        let mut out = ResolvedProfile {
            name: name.to_string(),
            ..Default::default()
        };
        let mut stack: Vec<String> = Vec::new();
        self.walk(name, &mut stack, &mut out)?;
        Ok(out)
    }

    /// The profiles `name` is built from: every ancestor along `extends`,
    /// parents before children, each once, ending with `name` itself. The same
    /// walk as `resolve`, so a cycle or an unknown name is the same error.
    pub fn closure(&self, name: &str) -> Result<Vec<String>, String> {
        let mut stack: Vec<String> = Vec::new();
        let mut out: Vec<String> = Vec::new();
        self.closure_walk(name, &mut stack, &mut out)?;
        Ok(out)
    }

    fn closure_walk(
        &self,
        name: &str,
        stack: &mut Vec<String>,
        out: &mut Vec<String>,
    ) -> Result<(), String> {
        if stack.iter().any(|s| s == name) {
            return Err(format!(
                "[profiles] extends cycle: {} -> {}",
                stack.join(" -> "),
                name
            ));
        }
        let def = self
            .table
            .get(name)
            .and_then(|v| v.as_table())
            .ok_or_else(|| format!("no profile named {name:?} in [profiles]"))?;
        stack.push(name.to_string());
        for parent in Self::strings(def, "extends", name)? {
            self.closure_walk(&parent, stack, out)?;
        }
        stack.pop();
        if !out.iter().any(|s| s == name) {
            out.push(name.to_string());
        }
        Ok(())
    }

    fn walk(
        &self,
        name: &str,
        stack: &mut Vec<String>,
        out: &mut ResolvedProfile,
    ) -> Result<(), String> {
        if stack.iter().any(|s| s == name) {
            return Err(format!(
                "[profiles] extends cycle: {} -> {}",
                stack.join(" -> "),
                name
            ));
        }
        let def = self
            .table
            .get(name)
            .and_then(|v| v.as_table())
            .ok_or_else(|| format!("no profile named {name:?} in [profiles]"))?;
        stack.push(name.to_string());
        for parent in Self::strings(def, "extends", name)? {
            self.walk(&parent, stack, out)?;
        }
        stack.pop();
        out.all |= def.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
        out.phases.extend(Self::strings(def, "phases", name)?);
        out.package_sections
            .extend(Self::strings(def, "package_sections", name)?);
        Ok(())
    }

    /// Image kind -> the profiles whose `targets` list it, in declaration order.
    pub fn targets(&self) -> Result<Vec<(String, Vec<String>)>, String> {
        let mut by_kind: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        for (name, def) in self.table.iter() {
            let Some(def) = def.as_table() else { continue };
            for kind in Self::strings(def, "targets", name)? {
                by_kind.entry(kind).or_default().push(name.clone());
            }
        }
        Ok(by_kind.into_iter().collect())
    }
}

impl PhaseRegistry {
    /// The registered phases a resolved profile selects, in registry order. A
    /// phase the profile names that the registry lacks is an error, never a skip.
    pub fn for_profile(&self, prof: &ResolvedProfile) -> Result<Vec<Phase>, String> {
        let known: std::collections::BTreeSet<&str> =
            self.phases.iter().map(|p| p.name.as_str()).collect();
        let unknown: Vec<&String> = prof
            .phases
            .iter()
            .filter(|n| !known.contains(n.as_str()))
            .collect();
        if !unknown.is_empty() {
            return Err(format!(
                "profile {:?} names phase(s) absent from [build.phases].list: {}",
                prof.name,
                unknown
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        // Named phases are validated even under `all`, so a typo there is never silently accepted.
        if prof.all {
            return Ok(self.phases.clone());
        }
        Ok(self
            .phases
            .iter()
            .filter(|p| prof.phases.contains(&p.name))
            .cloned()
            .collect())
    }
}

/// `miosd build`: phases (or, with `sections_only`, package sections) for a
/// profile. With no profile named, `[profiles].default` applies when the SSOT
/// declares `[profiles]`; a tree without it keeps the full registry.
pub fn run_build_selected(
    phase: &str,
    plan_only: bool,
    list_only: bool,
    sections_only: bool,
    profile: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    run_build_composed(phase, plan_only, list_only, sections_only, profile, None)
}

pub fn run_build_composed(
    phase: &str,
    plan_only: bool,
    list_only: bool,
    sections_only: bool,
    profile: Option<&str>,
    delta_from: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let root_str = std::env::var("MIOS_ROOT").unwrap_or_else(|_| ".".to_string());
    let toml_path = std::path::Path::new(&root_str).join("usr/share/mios/mios.toml");
    let text = std::fs::read_to_string(&toml_path)?;
    let profiles = match Profiles::from_toml_str(&text) {
        Ok(p) => Some(p),
        Err(e) if delta_from.is_some() => return Err(e.into()),
        Err(_) => None,
    };
    let name = match (profile, &profiles) {
        (Some(n), _) => n.to_string(),
        (None, Some(p)) => p.default_name()?,
        (None, None) if sections_only => {
            return Err(
                "mios.toml declares no [profiles]; there is no section selection to print".into(),
            )
        }
        (None, None) => return run_build(phase, plan_only, list_only),
    };
    let profiles = profiles.ok_or("mios.toml declares no [profiles] table")?;
    let resolved = match delta_from {
        Some(parent) => profiles.delta_from(&name, parent)?,
        None => profiles.resolve(&name)?,
    };
    let registry = PhaseRegistry::load_from_toml(&toml_path)?;
    let selected = registry.for_profile(&resolved)?;
    if selected.is_empty() {
        return Err(format!(
            "profile {name:?} selects no phases -- a build of zero phases is not a build"
        )
        .into());
    }
    if sections_only {
        if resolved.all {
            println!("*");
        } else {
            for s in &resolved.package_sections {
                println!("{s}");
            }
        }
        return Ok(());
    }
    for p in &selected {
        if list_only {
            println!("{}:{}", p.script, p.fatal);
        } else {
            println!("  {}", p);
        }
    }
    Ok(())
}

pub fn run_build(
    phase: &str,
    plan_only: bool,
    list_only: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let root_str = std::env::var("MIOS_ROOT").unwrap_or_else(|_| ".".to_string());
    let toml_path = std::path::Path::new(&root_str).join("usr/share/mios/mios.toml");
    let registry = PhaseRegistry::load_from_toml(&toml_path)?;
    if list_only {
        registry.print_list();
        return Ok(());
    }
    if plan_only {
        registry.print_plan();
        return Ok(());
    }

    println!("[mios-build] Executing build phase: {}", phase);
    registry.print_plan();
    Ok(())
}

#[cfg(test)]
mod profile_tests {
    // Test code: a panic here IS the assertion. Scoped so production code stays under the lint.
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;

    const T: &str = r#"
[build.phases]
list = [
  { ordinal = "01", name = "a", script = "01-a.sh", fatal = true, apply_class = "universal" },
  { ordinal = "02", name = "b", script = "02-b.sh", fatal = true, apply_class = "universal" },
  { ordinal = "03", name = "c", script = "03-c.sh", fatal = false, apply_class = "universal" },
]
[profiles]
default = "full"
[profiles.core]
floor = true
phases = ["c", "a"]
[profiles.dev]
extends = ["core"]
package_sections = ["devcontainer"]
targets = ["wsl2", "cloud"]
[profiles.full]
all = true
targets = ["wsl2"]
"#;

    fn reg() -> PhaseRegistry {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("m.toml");
        std::fs::write(&p, T).unwrap();
        PhaseRegistry::load_from_toml(&p).unwrap()
    }

    #[test]
    fn a_profile_selects_its_phases_in_registry_order() {
        let p = Profiles::from_toml_str(T).unwrap();
        let got: Vec<String> = reg()
            .for_profile(&p.resolve("core").unwrap())
            .unwrap()
            .into_iter()
            .map(|x| x.name)
            .collect();
        assert_eq!(got, ["a", "c"]);
    }

    #[test]
    fn extends_unions_and_all_selects_everything() {
        let p = Profiles::from_toml_str(T).unwrap();
        let dev = p.resolve("dev").unwrap();
        assert!(dev.phases.contains("a") && dev.package_sections.contains("devcontainer"));
        assert_eq!(
            reg()
                .for_profile(&p.resolve("full").unwrap())
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn an_unknown_phase_is_an_error_naming_it() {
        let p = Profiles::from_toml_str(
            &T.replace(r#"phases = ["c", "a"]"#, r#"phases = ["c", "zz-planted"]"#),
        )
        .unwrap();
        let e = reg().for_profile(&p.resolve("core").unwrap()).unwrap_err();
        assert!(e.contains("zz-planted"), "{e}");
    }

    #[test]
    fn a_cycle_and_an_unknown_profile_are_errors() {
        let p = Profiles::from_toml_str(&T.replace(
            "[profiles.core]\n",
            "[profiles.core]\nextends = [\"dev\"]\n",
        ))
        .unwrap();
        assert!(p.resolve("dev").unwrap_err().contains("cycle"));
        assert!(Profiles::from_toml_str(T)
            .unwrap()
            .resolve("nosuch")
            .unwrap_err()
            .contains("nosuch"));
    }

    #[test]
    fn targets_invert_each_profiles_list() {
        let t = Profiles::from_toml_str(T).unwrap().targets().unwrap();
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            t,
            vec![
                ("cloud".to_string(), s(&["dev"])),
                ("wsl2".to_string(), s(&["dev", "full"])),
            ]
        );
    }

    #[test]
    fn closure_lists_ancestors_first_once_each() {
        let p = Profiles::from_toml_str(T).unwrap();
        assert_eq!(p.closure("core").unwrap(), ["core"]);
        assert_eq!(p.closure("dev").unwrap(), ["core", "dev"]);
        assert_eq!(p.closure("full").unwrap(), ["full"]);
        // A diamond: both parents extend core, which still appears once.
        let diamond = Profiles::from_toml_str(&T.replace(
            "[profiles.full]\nall = true\n",
            "[profiles.mid]\nextends = [\"core\"]\n[profiles.full]\nall = true\nextends = [\"dev\", \"mid\"]\n",
        ))
        .unwrap();
        assert_eq!(
            diamond.closure("full").unwrap(),
            ["core", "dev", "mid", "full"]
        );
        let cyc = Profiles::from_toml_str(&T.replace(
            "[profiles.core]\n",
            "[profiles.core]\nextends = [\"dev\"]\n",
        ))
        .unwrap();
        assert!(cyc.closure("dev").unwrap_err().contains("cycle"));
        assert!(p.closure("zz-planted").unwrap_err().contains("zz-planted"));
    }

    #[test]
    fn exactly_one_floor() {
        assert_eq!(Profiles::from_toml_str(T).unwrap().floor().unwrap(), "core");
        let none = Profiles::from_toml_str(&T.replace("floor = true\n", "")).unwrap();
        assert!(none.floor().unwrap_err().contains("no profile"));
        let two =
            Profiles::from_toml_str(&T.replace("all = true", "all = true\nfloor = true")).unwrap();
        assert!(two.floor().unwrap_err().contains("core, full"));
    }

    #[test]
    fn registry_errors_are_typed_diagnostics_with_unchanged_text() {
        use miette::Diagnostic;
        use std::error::Error as _;
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent.toml");
        let e = PhaseRegistry::load_from_toml(&missing).err().unwrap();
        assert!(matches!(e, RegistryError::Unreadable { .. }));
        assert!(e
            .to_string()
            .starts_with("cannot read the phase registry at "));
        assert!(e.source().is_some(), "io::Error stays the error source");
        assert_eq!(
            e.code().unwrap().to_string(),
            "mios::build::registry_unreadable"
        );

        let empty = dir.path().join("empty.toml");
        std::fs::write(&empty, "[build.phases]\nlist = []\n").unwrap();
        let e = PhaseRegistry::load_from_toml(&empty).err().unwrap();
        assert!(matches!(e, RegistryError::Empty { .. }));
        assert!(e
            .to_string()
            .ends_with("is empty -- a build of zero phases is not a build"));
        assert!(e.source().is_none());
        assert!(e.help().is_some());

        let none = dir.path().join("none.toml");
        std::fs::write(&none, "[build]\n").unwrap();
        let e = PhaseRegistry::load_from_toml(&none).err().unwrap();
        assert!(matches!(e, RegistryError::Missing { .. }));
        assert!(e.to_string().contains(
            "declares no [build.phases].list -- the phase order is SSOT-owned and there is no default"
        ));

        let bad = dir.path().join("bad.toml");
        std::fs::write(&bad, "[build\n").unwrap();
        let e = PhaseRegistry::load_from_toml(&bad).err().unwrap();
        assert!(matches!(e, RegistryError::Unparseable { .. }));
        assert!(e.to_string().contains("as TOML: "));
    }
}
