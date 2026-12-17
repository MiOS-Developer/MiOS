// AI-hint: Build verified upstream MiOS-Tmux source (the newest release resolved at bake, or a pinned one) in an admitted build context and atomically stage its binary and digest receipt; `windows` cross-builds tmux.exe.
// AI-related: usr/share/mios/mios.toml [keybindings.tmux.desktop.source], usr/share/mios/mios.toml [build.native.windows], tools/patches/tmux-desktop.patch, tools/patches/tmux-windows.patch, tools/native/mios-gen/src/main.rs, automation/lib/tmux-desktop.sh, automation/lib/upstream-latest.sh
// AI-functions: run, source_plan, container_name, fresh_build_directory, stage, libevent_plan, audit_image, strings
#![forbid(unsafe_code)]

use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use toml::Value;

pub(crate) fn field<'a>(v: &'a Value, name: &str) -> Result<&'a str, String> {
    v.get(name)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .ok_or_else(|| format!("desktop source {name} must be a nonempty string"))
}
pub(crate) fn normal_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty() && path.components().all(|c| matches!(c, Component::Normal(_)))
}
pub(crate) fn absolute_directory(path: &Path) -> Result<(), String> {
    if path.to_str().is_none()
        || !path.is_absolute()
        || path == Path::new("/")
        || path
            .components()
            .skip(1)
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(format!(
            "{} must be an absolute non-root path without traversal",
            path.display()
        ));
    }
    let mut part = PathBuf::from("/");
    for c in path.components().skip(1) {
        part.push(c);
        match fs::symlink_metadata(&part) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => (),
            Ok(_) => {
                return Err(format!(
                    "{} must be a directory without symlinks",
                    part.display()
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(format!("{}: {e}", part.display())),
        }
    }
    Ok(())
}
/// Creates the single directory `path` owner-only (0700).
#[cfg(unix)]
fn create_private_dir(path: &Path) -> Result<(), String> {
    fs::DirBuilder::new()
        .mode(0o700)
        .create(path)
        .map_err(|e| e.to_string())
}
/// Whether an existing build directory is owned by the calling user and closed to group and other.
#[cfg(unix)]
fn private_and_caller_owned(m: &fs::Metadata) -> Result<bool, String> {
    Ok(m.uid() == rustix::process::getuid().as_raw() && m.mode() & 0o077 == 0)
}
/// Marks the staged binary 0755.
#[cfg(unix)]
fn make_executable(file: &File) -> Result<(), String> {
    file.set_permissions(fs::Permissions::from_mode(0o755))
        .map_err(|e| e.to_string())
}
// Off Unix there are no owner-only modes, uid owners or exec bits, so the build fails before it
// creates, trusts or stages anything that relies on them.
#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> Result<(), String> {
    Err(format!(
        "{}: creating an owner-only (0700) directory needs a Unix host",
        path.display()
    ))
}
#[cfg(not(unix))]
fn private_and_caller_owned(_m: &fs::Metadata) -> Result<bool, String> {
    Err("checking that a build directory is private (mode 0700) and caller-owned (uid) needs a Unix host".into())
}
#[cfg(not(unix))]
fn make_executable(_file: &File) -> Result<(), String> {
    Err("marking the staged binary executable (mode 0755) needs a Unix host".into())
}
fn directories(path: &Path) -> Result<(), String> {
    absolute_directory(path)?;
    let mut part = PathBuf::from("/");
    for c in path.components().skip(1) {
        part.push(c);
        match fs::symlink_metadata(&part) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => (),
            Ok(_) => return Err(format!("unsafe directory {}", part.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                create_private_dir(&part)?;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}
pub(crate) fn fresh_build_directory(path: &Path) -> Result<(), String> {
    absolute_directory(path)?;
    match fs::symlink_metadata(path) {
        Ok(m) => {
            if !m.is_dir()
                || m.file_type().is_symlink()
                || !private_and_caller_owned(&m)?
                || fs::read_dir(path)
                    .map_err(|e| e.to_string())?
                    .next()
                    .is_some()
            {
                return Err(
                    "build directory must be fresh, empty, private, and caller-owned".into(),
                );
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            absolute_directory(path.parent().ok_or("build directory has no parent")?)?;
            create_private_dir(path)?;
        }
        Err(e) => return Err(e.to_string()),
    }
    Ok(())
}
fn container_name(marker: &str) -> Result<String, String> {
    let name = marker
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("name=")
                .map(|s| s.trim().trim_matches(['\'', '"']))
        })
        .ok_or("/run/.containerenv has no actual container name")?;
    if !(name == "podman-MiOS-DEV" || name.starts_with("podman-MiOS-DEV-"))
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err("build-tmux-desktop requires an actual podman-MiOS-DEV container".into());
    }
    Ok(name.to_owned())
}
/// The build contexts [keybindings.tmux.desktop.source].admit may name.
const ADMISSIONS: [&str; 4] = [
    "podman-MiOS-DEV",
    "image-bake",
    "drift-gate",
    "hosted-workspace",
];
/// Which admitted context this build runs in, from the observed environment:
/// the MiOS-DEV container by its actual name, an OCI image build by buildah's
/// working-container marker, or the CI drift-gate job inside its container.
/// Only contexts the SSOT `admit` list names are accepted.
#[cfg(test)]
fn admission(
    admit: &[String],
    containerenv: Option<&str>,
    github_actions: bool,
    dockerenv: bool,
) -> Result<String, String> {
    admission_with_workspace(admit, containerenv, github_actions, dockerenv, false)
}

fn admission_with_workspace(
    admit: &[String],
    containerenv: Option<&str>,
    github_actions: bool,
    dockerenv: bool,
    hosted: bool,
) -> Result<String, String> {
    if admit.is_empty() || admit.iter().any(|a| !ADMISSIONS.contains(&a.as_str())) {
        return Err(format!(
            "[keybindings.tmux.desktop.source].admit must name only {ADMISSIONS:?}"
        ));
    }
    let allowed = |name: &str| admit.iter().any(|a| a == name);
    if let Some(marker) = containerenv {
        if allowed("podman-MiOS-DEV") {
            if let Ok(name) = container_name(marker) {
                return Ok(name);
            }
        }
        let value = |key: &str| {
            marker.lines().find_map(|line| {
                line.trim()
                    .strip_prefix(key)
                    .map(|v| v.trim().trim_matches(['\'', '"']).to_owned())
            })
        };
        if allowed("image-bake")
            && value("engine=").is_some_and(|e| e.starts_with("buildah-"))
            && value("name=").is_some_and(|n| n.ends_with("-working-container"))
        {
            return Ok("image-bake".into());
        }
    }
    if allowed("hosted-workspace") && dockerenv && hosted {
        return Ok("hosted-workspace".into());
    }
    if allowed("drift-gate") && github_actions && (dockerenv || containerenv.is_some()) {
        return Ok("drift-gate".into());
    }
    Err(format!(
        "build-tmux-desktop runs only in an admitted context ({}); this is none of them",
        admit.join(", ")
    ))
}
fn digest_copy(input: &Path, mut output: Option<&mut File>) -> Result<String, String> {
    if !fs::metadata(input).map_err(|e| e.to_string())?.is_file() {
        return Err(format!("{} must be a regular file", input.display()));
    }
    let mut file = File::open(input).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let n = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        if let Some(out) = output.as_deref_mut() {
            out.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}
pub(crate) fn command(program: &Path, args: &[String], cwd: &Path) -> Result<(), String> {
    let status = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .status()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{} failed: {status}", program.display()))
    }
}
fn listing(archive: &Path, verbose: bool, cwd: &Path) -> Result<String, String> {
    let out = Command::new("tar")
        .arg(if verbose { "-tvzf" } else { "-tzf" })
        .arg(archive)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("cannot inspect verified source tar".into());
    }
    String::from_utf8(out.stdout).map_err(|e| e.to_string())
}
pub(crate) fn regular_destination(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && !m.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(format!(
            "refusing non-regular staging target {}",
            path.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}
pub(crate) fn stage(
    binary: &Path,
    target: &Path,
    mut receipt: serde_json::Value,
) -> Result<(), String> {
    let parent = target.parent().ok_or("binary destination has no parent")?;
    directories(parent)?;
    regular_destination(target)?;
    let mut name = target
        .file_name()
        .ok_or("binary destination has no file name")?
        .to_os_string();
    name.push(".build.json");
    let receipt_path = parent.join(name);
    regular_destination(&receipt_path)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    let hash = digest_copy(binary, Some(tmp.as_file_mut()))?;
    make_executable(tmp.as_file())?;
    tmp.as_file().sync_all().map_err(|e| e.to_string())?;
    receipt["binary_sha256"] = serde_json::json!(hash);
    receipt["binary_path"] = serde_json::json!(target);
    let mut record = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    record
        .write_all(&serde_json::to_vec_pretty(&receipt).map_err(|e| e.to_string())?)
        .and_then(|_| record.write_all(b"\n"))
        .map_err(|e| e.to_string())?;
    record.as_file().sync_all().map_err(|e| e.to_string())?;
    tmp.persist(target).map_err(|e| e.to_string())?;
    record.persist(&receipt_path).map_err(|e| e.to_string())?;
    File::open(parent)
        .and_then(|f| f.sync_all())
        .map_err(|e| e.to_string())?;
    println!("{}", receipt_path.display());
    Ok(())
}

/// The one upstream release a build uses, as [keybindings.tmux.desktop.source] and the
/// caller's bake-time resolution together prove it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SourcePlan {
    /// The SSOT reference: "latest" (floating) or a pinned release.
    pub reference: String,
    pub version: String,
    pub url: String,
    pub sha256: String,
}

pub(crate) fn hex64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The SSOT keys one floating release input is declared with.
pub(crate) struct ReleaseKeys {
    pub version: &'static str,
    pub url: &'static str,
    pub shape: &'static str,
    pub sha256: &'static str,
}
const TMUX_KEYS: ReleaseKeys = ReleaseKeys {
    version: "version",
    url: "url",
    shape: "release_shape",
    sha256: "sha256",
};

/// `version = "latest"` floats: the caller resolves the newest upstream release at bake time
/// (automation/lib/upstream-latest.sh) and passes its tag and published asset digest, which
/// must match `release_shape` and be a sha256. A concrete version pins the release and its
/// SSOT `sha256`; anything the caller passes must then agree with both.
pub(crate) fn source_plan(
    source: &Value,
    resolved_version: Option<&str>,
    resolved_sha256: Option<&str>,
) -> Result<SourcePlan, String> {
    release_plan(source, &TMUX_KEYS, resolved_version, resolved_sha256)
}

/// [`source_plan`] for any release input. The url template may also use `{bare}`, the tag
/// without a leading `release-` (release-2.1.13-stable -> 2.1.13-stable).
pub(crate) fn release_plan(
    source: &Value,
    keys: &ReleaseKeys,
    resolved_version: Option<&str>,
    resolved_sha256: Option<&str>,
) -> Result<SourcePlan, String> {
    let reference = field(source, keys.version)?;
    let template = field(source, keys.url)?;
    if !template.starts_with("https://")
        || template.chars().any(char::is_whitespace)
        || !template.contains("{version}")
    {
        return Err(format!(
            "{} must be an HTTPS release template containing {{version}}",
            keys.url
        ));
    }
    let shape = regex::Regex::new(field(source, keys.shape)?)
        .map_err(|e| format!("{} is not a regex: {e}", keys.shape))?;
    let pinned = source
        .get(keys.sha256)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let (version, sha256) = if reference == "latest" {
        if pinned.is_some() {
            return Err("a floating desktop source (version = \"latest\") pins no sha256".into());
        }
        let version = resolved_version
            .ok_or("version = \"latest\": pass the bake-time resolved --source-version")?;
        let sha256 =
            resolved_sha256.ok_or("version = \"latest\": pass the published --source-sha256")?;
        (version.to_owned(), sha256.to_ascii_lowercase())
    } else {
        let sha256 = pinned
            .ok_or("a pinned desktop source version needs its sha256")?
            .to_ascii_lowercase();
        if resolved_version.is_some_and(|v| v != reference) {
            return Err(format!(
                "resolved version differs from the pinned {reference}"
            ));
        }
        if resolved_sha256.is_some_and(|s| !s.eq_ignore_ascii_case(&sha256)) {
            return Err("resolved sha256 differs from the pinned desktop source sha256".into());
        }
        (reference.to_owned(), sha256)
    };
    if !shape.is_match(&version)
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(format!(
            "upstream tmux version {version:?} is not a release of the declared shape"
        ));
    }
    if !hex64(&sha256) {
        return Err("desktop source sha256 must contain 64 hexadecimal characters".into());
    }
    let bare = version.strip_prefix("release-").unwrap_or(&version);
    Ok(SourcePlan {
        reference: reference.to_owned(),
        url: template
            .replace("{version}", &version)
            .replace("{bare}", bare),
        version,
        sha256,
    })
}

/// The admitted build context for a [keybindings.tmux.desktop.source] build.
pub(crate) fn admitted(source: &Value) -> Result<String, String> {
    let admit = source
        .get("admit")
        .and_then(Value::as_array)
        .ok_or("desktop source admit must be an array")?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or("admit entries must be strings")
        })
        .collect::<Result<Vec<_>, _>>()?;
    admission_with_workspace(
        &admit,
        fs::read_to_string("/run/.containerenv").ok().as_deref(),
        std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true"),
        Path::new("/.dockerenv").exists(),
        Path::new("/workspaces/MiOS/.devcontainer/codespaces/startup.sh").is_file()
            && (std::env::var("CODESPACES").as_deref() == Ok("true")
                || std::env::var("MIOS_CLOUD_SHELL_DEV").as_deref() == Ok("1")),
    )
}

/// A repository-relative input file (a patch), checked like the desktop source patch.
pub(crate) fn repo_file(root: &Path, rel: &str, what: &str) -> Result<(PathBuf, PathBuf), String> {
    let rel = Path::new(rel);
    if !normal_relative(rel) {
        return Err(format!(
            "{what} must be repository-relative without traversal"
        ));
    }
    let path = root.join(rel);
    absolute_directory(path.parent().ok_or("input file has no parent")?)?;
    regular_destination(&path)?;
    Ok((rel.to_path_buf(), path))
}

/// Copy, hash and prove an archive, then extract it below `build_dir`. Its tree must be
/// exactly `top/` holding regular files and directories only; the extracted bytes are the
/// hashed copy, so the original cannot change between verification and use.
pub(crate) fn extract_verified(
    archive: &Path,
    expected: &str,
    top: &str,
    build_dir: &Path,
    label: &str,
) -> Result<(PathBuf, String), String> {
    let mut tar = tempfile::NamedTempFile::new_in(build_dir).map_err(|e| e.to_string())?;
    let actual = digest_copy(archive, Some(tar.as_file_mut()))?;
    if actual != expected {
        return Err(format!(
            "{label} archive SHA256 mismatch: expected {expected}, got {actual}"
        ));
    }
    tar.as_file().sync_all().map_err(|e| e.to_string())?;
    let names = listing(tar.path(), false, build_dir)?;
    if names.is_empty()
        || names.lines().any(|name| {
            let path = Path::new(name.trim_end_matches('/'));
            !normal_relative(path)
                || path.components().next() != Some(Component::Normal(top.as_ref()))
        })
    {
        return Err(format!(
            "{label} tar contains escaped paths or an unexpected top directory"
        ));
    }
    if listing(tar.path(), true, build_dir)?
        .lines()
        .any(|line| !matches!(line.as_bytes().first(), Some(b'-' | b'd')))
    {
        return Err(format!(
            "{label} tar may contain only regular files and directories"
        ));
    }
    command(
        Path::new("tar"),
        &[
            "--extract".into(),
            "--gzip".into(),
            "--no-same-owner".into(),
            "--no-same-permissions".into(),
            "--file".into(),
            tar.path().display().to_string(),
            "--directory".into(),
            build_dir.display().to_string(),
        ],
        build_dir,
    )?;
    let tree = build_dir.join(top);
    for entry in walkdir::WalkDir::new(&tree).follow_links(false) {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().is_dir() && !entry.file_type().is_file() {
            return Err(format!("extracted {label} contains a link or special file"));
        }
    }
    Ok((tree, actual))
}

/// Apply one patch file to `tree` exactly (--fuzz=0), from a hashed copy; returns its sha256.
pub(crate) fn apply_patch(patch: &Path, tree: &Path, build_dir: &Path) -> Result<String, String> {
    let mut input = tempfile::NamedTempFile::new_in(build_dir).map_err(|e| e.to_string())?;
    let hash = digest_copy(patch, Some(input.as_file_mut()))?;
    input.as_file().sync_all().map_err(|e| e.to_string())?;
    command(
        Path::new("patch"),
        &[
            "--batch".into(),
            "--forward".into(),
            "--fuzz=0".into(),
            "-p1".into(),
            "--input".into(),
            input.path().display().to_string(),
        ],
        tree,
    )?;
    Ok(hash)
}

/// Host wrapper owns memory admission, the heavy lock and container resources.
pub fn run(
    root: &Path,
    archive: &Path,
    build_dir: &Path,
    install_root: &Path,
    resolved_version: Option<&str>,
    resolved_sha256: Option<&str>,
) -> Result<(), String> {
    let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let desktop = data
        .get("keybindings")
        .and_then(|v| v.get("tmux"))
        .and_then(|v| v.get("desktop"))
        .ok_or("missing keybindings.tmux.desktop")?;
    let source = desktop
        .get("source")
        .ok_or("missing keybindings.tmux.desktop.source")?;
    let container = admitted(source)?;
    let plan = source_plan(source, resolved_version, resolved_sha256)?;
    let (version, url, expected) = (plan.version.as_str(), plan.url.as_str(), &plan.sha256);
    let patch_rel = Path::new(field(source, "patch")?);
    if !normal_relative(patch_rel) {
        return Err("desktop source patch must be repository-relative without traversal".into());
    }
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let patch = root.join(patch_rel);
    absolute_directory(patch.parent().ok_or("patch parent")?)?;
    regular_destination(&patch)?;
    let configure = source
        .get("configure_args")
        .and_then(Value::as_array)
        .ok_or("desktop source configure_args must be an array")?
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|v| !v.is_empty() && !v.chars().any(char::is_control))
                .map(str::to_owned)
                .ok_or_else(|| "invalid configure argument".to_owned())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let jobs = source
        .get("make_jobs")
        .and_then(Value::as_integer)
        .filter(|n| (1..=2).contains(n))
        .ok_or("desktop source make_jobs must be 1 or 2")?;
    let binary = Path::new(field(desktop, "binary")?);
    let binary_rel = binary
        .strip_prefix("/")
        .map_err(|_| "desktop binary must be absolute")?;
    if !normal_relative(binary_rel) {
        return Err("desktop binary must not escape the install root".into());
    }
    absolute_directory(install_root)?;
    fresh_build_directory(build_dir)?;

    let (tree, actual) = extract_verified(
        archive,
        expected,
        &format!("tmux-{version}"),
        build_dir,
        "source",
    )?;
    let patch_hash = apply_patch(&patch, &tree, build_dir)?;
    command(&tree.join("configure"), &configure, &tree)?;
    command(Path::new("make"), &[format!("-j{jobs}")], &tree)?;
    let built = tree.join("tmux");
    regular_destination(&built)?;
    command(Path::new("strip"), &[built.display().to_string()], &tree)?;
    stage(
        &built,
        &install_root.join(binary_rel),
        serde_json::json!({
            "schema": 1, "kind": "mios-tmux-desktop-build", "container": container,
            "source_ref": plan.reference, "source_version": version, "source_url": url,
            "source_sha256": actual,
            "patch": patch_rel, "patch_sha256": patch_hash, "configure_args": configure,
            "make_jobs": jobs, "build_dir": build_dir, "install_root": install_root,
        }),
    )
}

/// The native Windows MiOS-Tmux: verified tmux and libevent sources, the desktop and Windows patches
/// (--fuzz=0), clang-cl and lld-link with a static CRT, and a PE and DLL-import audit of tmux.exe.
pub mod windows {
    use std::path::Path;
    use std::process::{Command, Stdio};
    use toml::Value;

    const LIBEVENT_KEYS: super::ReleaseKeys = super::ReleaseKeys {
        version: "libevent_version",
        url: "libevent_url",
        shape: "libevent_release_shape",
        sha256: "libevent_sha256",
    };

    /// The Windows-only inputs the wrapper resolved and fetched.
    pub struct Inputs<'a> {
        pub libevent_archive: &'a Path,
        pub libevent_version: Option<&'a str>,
        pub libevent_sha256: Option<&'a str>,
        pub cmake_toolchain: &'a Path,
    }

    /// The libevent release: floating like the tmux source, from [keybindings.tmux.desktop.source.windows].
    fn libevent_plan(
        windows: &Value,
        version: Option<&str>,
        sha256: Option<&str>,
    ) -> Result<super::SourcePlan, String> {
        super::release_plan(windows, &LIBEVENT_KEYS, version, sha256)
    }

    /// A nonempty array of plain strings.
    fn strings(table: &Value, key: &str) -> Result<Vec<String>, String> {
        let list = table
            .get(key)
            .and_then(Value::as_array)
            .ok_or_else(|| format!("{key} must be an array"))?;
        list.iter()
            .map(|v| {
                v.as_str()
                    .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                    .map(str::to_owned)
                    .ok_or_else(|| format!("{key} entries must be nonempty strings"))
            })
            .collect()
    }

    /// `llvm-objdump -p` of the staged image: a PE32+ console image with ASLR and DEP whose every
    /// DLL import is one of `allowed` (case-insensitive). Returns the sorted imports.
    fn audit_image(objdump: &str, allowed: &[String]) -> Result<Vec<String>, String> {
        if !objdump
            .lines()
            .any(|l| l.trim_start().starts_with("Magic") && l.contains("020b"))
        {
            return Err("tmux.exe is not a PE32+ image".into());
        }
        for flag in ["DYNAMIC_BASE", "NX_COMPAT", "HIGH_ENTROPY_VA"] {
            if !objdump.lines().any(|l| l.trim() == flag) {
                return Err(format!("tmux.exe lacks {flag}"));
            }
        }
        let mut imports: Vec<String> = objdump
            .lines()
            .filter_map(|l| l.trim().strip_prefix("DLL Name:"))
            .map(|n| n.trim().to_ascii_lowercase())
            .collect();
        imports.sort();
        imports.dedup();
        if imports.is_empty() {
            return Err("tmux.exe imports nothing; the import table could not be read".into());
        }
        let allowed: Vec<String> = allowed.iter().map(|a| a.to_ascii_lowercase()).collect();
        if let Some(bad) = imports.iter().find(|i| !allowed.contains(i)) {
            return Err(format!(
                "tmux.exe imports {bad}, which [build.native.windows].system_dlls does not allow"
            ));
        }
        Ok(imports)
    }

    fn objdump(image: &Path) -> Result<String, String> {
        let out = Command::new("llvm-objdump")
            .arg("-p")
            .arg(image)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("llvm-objdump: {e}"))?;
        if !out.status.success() {
            return Err("llvm-objdump could not read tmux.exe".into());
        }
        String::from_utf8(out.stdout).map_err(|e| e.to_string())
    }

    /// Host wrapper owns memory admission, the heavy lock and container resources.
    pub fn run(
        root: &Path,
        archive: &Path,
        build_dir: &Path,
        install_root: &Path,
        resolved_version: Option<&str>,
        resolved_sha256: Option<&str>,
        inputs: &Inputs,
    ) -> Result<(), String> {
        let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
        let source = data
            .get("keybindings")
            .and_then(|v| v.get("tmux"))
            .and_then(|v| v.get("desktop"))
            .and_then(|v| v.get("source"))
            .ok_or("missing keybindings.tmux.desktop.source")?;
        let windows = source
            .get("windows")
            .ok_or("missing keybindings.tmux.desktop.source.windows")?;
        let native = data
            .get("build")
            .and_then(|v| v.get("native"))
            .and_then(|v| v.get("windows"))
            .ok_or("missing build.native.windows")?;
        let container = super::admitted(source)?;
        let plan = super::source_plan(source, resolved_version, resolved_sha256)?;
        let le = libevent_plan(windows, inputs.libevent_version, inputs.libevent_sha256)?;
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let (desktop_rel, desktop_patch) = super::repo_file(
            &root,
            super::field(source, "patch")?,
            "desktop source patch",
        )?;
        let (windows_rel, windows_patch) =
            super::repo_file(&root, super::field(windows, "patch")?, "windows patch")?;
        let target = super::field(native, "target")?;
        let allowed = strings(native, "system_dlls")?;
        let c_flags = strings(windows, "c_flags")?;
        let libevent_args = strings(windows, "libevent_cmake_args")?;
        let jobs = windows
            .get("cmake_jobs")
            .and_then(Value::as_integer)
            .filter(|n| (1..=8).contains(n))
            .ok_or("windows cmake_jobs must be 1 to 8")?;
        let binary = Path::new(super::field(windows, "binary")?);
        let binary_rel = binary
            .strip_prefix("/")
            .map_err(|_| "windows binary must be absolute")?;
        if !super::normal_relative(binary_rel) || binary_rel.extension().is_none_or(|e| e != "exe")
        {
            return Err("windows binary must be an .exe inside the install root".into());
        }
        let toolchain = inputs.cmake_toolchain;
        if !toolchain.is_absolute() || !toolchain.is_file() {
            return Err(format!(
                "{} must be an absolute CMake toolchain file",
                toolchain.display()
            ));
        }
        super::absolute_directory(install_root)?;
        super::fresh_build_directory(build_dir)?;

        let (tree, tmux_sha) = super::extract_verified(
            archive,
            &plan.sha256,
            &format!("tmux-{}", plan.version),
            build_dir,
            "source",
        )?;
        let bare = le.version.strip_prefix("release-").unwrap_or(&le.version);
        let (le_tree, le_sha) = super::extract_verified(
            inputs.libevent_archive,
            &le.sha256,
            &format!("libevent-{bare}"),
            build_dir,
            "libevent",
        )?;
        // The ordered stack: the desktop patch, then the Windows layer.
        let desktop_hash = super::apply_patch(&desktop_patch, &tree, build_dir)?;
        let windows_hash = super::apply_patch(&windows_patch, &tree, build_dir)?;

        let tc = format!("-DCMAKE_TOOLCHAIN_FILE={}", toolchain.display());
        let le_build = build_dir.join("libevent-build");
        let le_stage = build_dir.join("libevent");
        let mut args = vec![
            "-G".into(),
            "Ninja".into(),
            "-S".into(),
            le_tree.display().to_string(),
            "-B".into(),
            le_build.display().to_string(),
            tc.clone(),
            "-DCMAKE_BUILD_TYPE=Release".into(),
            format!("-DCMAKE_INSTALL_PREFIX={}", le_stage.display()),
        ];
        args.extend(libevent_args.iter().cloned());
        super::command(Path::new("cmake"), &args, build_dir)?;
        super::command(
            Path::new("ninja"),
            &[
                "-C".into(),
                le_build.display().to_string(),
                format!("-j{jobs}"),
                "install".into(),
            ],
            build_dir,
        )?;

        let tmux_build = build_dir.join("tmux-build");
        super::command(
            Path::new("cmake"),
            &[
                "-G".into(),
                "Ninja".into(),
                "-S".into(),
                tree.display().to_string(),
                "-B".into(),
                tmux_build.display().to_string(),
                tc,
                "-DCMAKE_BUILD_TYPE=Release".into(),
                format!("-DCMAKE_C_FLAGS={}", c_flags.join(" ")),
                format!("-DCMAKE_PREFIX_PATH={}", le_stage.display()),
                format!(
                    "-DCMAKE_EXE_LINKER_FLAGS=-libpath:{} iphlpapi.lib",
                    le_stage.join("lib").display()
                ),
            ],
            build_dir,
        )?;
        super::command(
            Path::new("ninja"),
            &[
                "-C".into(),
                tmux_build.display().to_string(),
                format!("-j{jobs}"),
            ],
            build_dir,
        )?;
        let built = tmux_build.join("tmux.exe");
        super::regular_destination(&built)?;
        let imports = audit_image(&objdump(&built)?, &allowed)?;

        super::stage(
            &built,
            &install_root.join(binary_rel),
            serde_json::json!({
                "schema": 1, "kind": "mios-tmux-windows-build", "container": container, "target": target,
                "source_ref": plan.reference, "source_version": plan.version, "source_url": plan.url,
                "source_sha256": tmux_sha,
                "patches": [
                    {"path": desktop_rel, "sha256": desktop_hash},
                    {"path": windows_rel, "sha256": windows_hash},
                ],
                "libevent_ref": le.reference, "libevent_version": le.version, "libevent_url": le.url,
                "libevent_sha256": le_sha, "libevent_cmake_args": libevent_args,
                "c_flags": c_flags, "cmake_jobs": jobs, "imports": imports,
                "build_dir": build_dir, "install_root": install_root,
            }),
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        const SHA: &str = "f7e9383b8c0baa81b687e5b5eecc01beefaf1b19b64151d95ed61647fe7a315c";
        const OBJDUMP: &str = "Magic\t\t\t020b\t(PE32+)\nSubsystem\t\t00000003\t(Windows CUI)\n\
            DllCharacteristics\t00008160\n\t\t\t\t\tHIGH_ENTROPY_VA\n\t\t\t\t\tDYNAMIC_BASE\n\t\t\t\t\tNX_COMPAT\n\
            The Import Tables:\n    DLL Name: KERNEL32.dll\n    DLL Name: WS2_32.dll\n    DLL Name: ADVAPI32.dll\n";
        fn allowed() -> Vec<String> {
            ["kernel32.dll", "advapi32.dll", "ws2_32.dll"]
                .iter()
                .map(|s| s.to_string())
                .collect()
        }
        #[test]
        fn libevent_floats_like_the_source_and_expands_the_bare_release_name() {
            let windows: Value = toml::from_str(
                "libevent_version = \"latest\"\n\
                 libevent_url = \"https://github.com/libevent/libevent/releases/download/{version}/libevent-{bare}.tar.gz\"\n\
                 libevent_release_shape = '^release-[0-9]+\\.[0-9]+\\.[0-9]+-stable$'\n",
            )
            .unwrap();
            let plan = libevent_plan(&windows, Some("release-2.1.13-stable"), Some(SHA)).unwrap();
            assert_eq!(
                plan.url,
                "https://github.com/libevent/libevent/releases/download/release-2.1.13-stable/libevent-2.1.13-stable.tar.gz"
            );
            assert!(libevent_plan(&windows, Some("release-2.2.1-alpha-dev"), Some(SHA)).is_err());
            assert!(libevent_plan(&windows, None, Some(SHA)).is_err());
        }
        #[test]
        fn the_image_must_be_pe32_plus_aslr_dep_and_import_only_system_dlls() {
            assert_eq!(
                audit_image(OBJDUMP, &allowed()).unwrap(),
                vec!["advapi32.dll", "kernel32.dll", "ws2_32.dll"]
            );
            let runtime = format!("{OBJDUMP}    DLL Name: VCRUNTIME140.dll\n");
            assert!(audit_image(&runtime, &allowed())
                .unwrap_err()
                .contains("vcruntime140.dll"));
            assert!(audit_image(&OBJDUMP.replace("020b", "010b"), &allowed()).is_err());
            assert!(audit_image(&OBJDUMP.replace("NX_COMPAT", ""), &allowed()).is_err());
            assert!(audit_image(&OBJDUMP.replace("DYNAMIC_BASE", ""), &allowed()).is_err());
            let none: String = OBJDUMP
                .lines()
                .filter(|l| !l.contains("DLL Name"))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(audit_image(&none, &allowed()).is_err());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SHA: &str = "e79c699c7e949dccd0a4a125e17b8d1261e311b16979dbc8eb34542f3966d82e";
    fn source(version: &str, sha256: Option<&str>) -> Value {
        let mut text = format!(
            "version = {version:?}\n\
             url = \"https://github.com/tmux/tmux/releases/download/{{version}}/tmux-{{version}}.tar.gz\"\n\
             release_shape = '^[0-9]+\\.[0-9]+[a-z]?$'\n"
        );
        if let Some(s) = sha256 {
            text.push_str(&format!("sha256 = {s:?}\n"));
        }
        toml::from_str(&text).unwrap()
    }
    #[test]
    fn a_floating_source_takes_the_bake_time_release_and_its_published_digest() {
        let plan = source_plan(
            &source("latest", None),
            Some("3.8"),
            Some(&SHA.to_uppercase()),
        )
        .unwrap();
        assert_eq!(plan.reference, "latest");
        assert_eq!(plan.version, "3.8");
        assert_eq!(plan.sha256, SHA);
        assert_eq!(
            plan.url,
            "https://github.com/tmux/tmux/releases/download/3.8/tmux-3.8.tar.gz"
        );
        // Letter point releases are releases; the shape excludes pre-releases and junk.
        assert_eq!(
            source_plan(&source("latest", None), Some("3.8a"), Some(SHA))
                .unwrap()
                .version,
            "3.8a"
        );
        for bad in ["3.8-rc", "next-3.9", "3.8/../x", "", "v3.8"] {
            assert!(
                source_plan(&source("latest", None), Some(bad), Some(SHA)).is_err(),
                "{bad}"
            );
        }
        // Nothing resolved, no digest, a malformed digest, or a pin on a float: refused.
        assert!(source_plan(&source("latest", None), None, Some(SHA)).is_err());
        assert!(source_plan(&source("latest", None), Some("3.8"), None).is_err());
        assert!(source_plan(&source("latest", None), Some("3.8"), Some("abc")).is_err());
        assert!(source_plan(&source("latest", Some(SHA)), Some("3.8"), Some(SHA)).is_err());
    }
    #[test]
    fn a_pinned_source_keeps_its_ssot_digest_and_refuses_a_different_resolution() {
        let pinned = source("3.8", Some(SHA));
        let plan = source_plan(&pinned, None, None).unwrap();
        assert_eq!(
            (plan.reference.as_str(), plan.version.as_str()),
            ("3.8", "3.8")
        );
        assert_eq!(plan.sha256, SHA);
        assert!(source_plan(&pinned, Some("3.8"), Some(SHA)).is_ok());
        assert!(source_plan(&pinned, Some("3.8a"), None).is_err());
        assert!(source_plan(&pinned, None, Some(&"0".repeat(64))).is_err());
        assert!(source_plan(&source("3.8", None), None, None).is_err());
        assert!(source_plan(&source("3.8-rc1", Some(SHA)), None, None).is_err());
        // The URL must stay an HTTPS release template.
        let mut plain = source("latest", None);
        plain["url"] = Value::String("http://github.com/tmux/{version}.tar.gz".into());
        assert!(source_plan(&plain, Some("3.8"), Some(SHA)).is_err());
        plain["url"] = Value::String(
            "https://github.com/tmux/tmux/releases/download/3.8/tmux-3.8.tar.gz".into(),
        );
        assert!(source_plan(&plain, Some("3.8"), Some(SHA)).is_err());
    }
    #[test]
    fn actual_container_name_is_required() {
        assert!(container_name("name=\"podman-MiOS-DEV-build\"\n").is_ok());
        assert!(container_name("name=\"podman-MiOS-DEV\"\n").is_ok());
        for bad in [
            "",
            "name=\"other\"",
            "name=\"pretend-podman-MiOS-DEV\"",
            "name=\"podman-MiOS-DEV/escape\"",
        ] {
            assert!(container_name(bad).is_err());
        }
    }
    #[test]
    fn only_ssot_admitted_build_contexts_run() {
        let all: Vec<String> = ADMISSIONS.iter().map(|a| a.to_string()).collect();
        let hosted = vec!["hosted-workspace".to_owned()];
        assert!(admission_with_workspace(&hosted, None, false, true, true).is_ok());
        assert!(admission_with_workspace(&hosted, None, false, false, true).is_err());
        assert!(admission_with_workspace(&hosted, None, false, true, false).is_err());
        let dev = "engine=\"podman-5\"\nname=\"podman-MiOS-DEV\"\n";
        let bake = "engine=\"buildah-1.33.7\"\nname=\"machine-os-working-container\"\n";
        let other = "engine=\"podman-5\"\nname=\"some-dev-box\"\n";
        assert_eq!(
            admission(&all, Some(dev), false, false).unwrap(),
            "podman-MiOS-DEV"
        );
        assert_eq!(
            admission(&all, Some(bake), false, false).unwrap(),
            "image-bake"
        );
        assert_eq!(admission(&all, None, true, true).unwrap(), "drift-gate");
        assert_eq!(
            admission(&all, Some(other), true, false).unwrap(),
            "drift-gate"
        );
        // Outside every admitted context, and each context only while the SSOT admits it.
        assert!(admission(&all, Some(other), false, false).is_err());
        assert!(admission(&all, None, false, true).is_err());
        assert!(admission(&all, None, true, false).is_err());
        let only_dev = vec!["podman-MiOS-DEV".to_string()];
        assert!(admission(&only_dev, Some(bake), false, false).is_err());
        assert!(admission(&only_dev, None, true, true).is_err());
        assert!(admission(&[], Some(dev), false, false).is_err());
        assert!(admission(&["anywhere".to_string()], Some(dev), false, false).is_err());
        let fake_bake = "engine=\"podman-5\"\nname=\"x-working-container\"\n";
        assert!(admission(&all, Some(fake_bake), false, false).is_err());
    }
    #[test]
    fn staging_paths_reject_escape_and_filesystem_root() {
        for bad in ["/", "/tmp/../usr", "relative"] {
            assert!(absolute_directory(Path::new(bad)).is_err());
        }
        for bad in ["", "/usr/bin/tmux", "../usr", "usr/../bin"] {
            assert!(!normal_relative(Path::new(bad)));
        }
        assert!(normal_relative(Path::new("usr/libexec/mios/mios-tmux")));
    }
    #[cfg(unix)]
    #[test]
    fn existing_build_tree_must_be_private_and_empty() {
        let tmp = tempfile::tempdir().unwrap();
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let checked = fresh_build_directory(tmp.path());
        assert!(
            checked.is_ok(),
            "private build fixture {}: {checked:?}",
            tmp.path().display()
        );
        fs::write(tmp.path().join("old"), b"old").unwrap();
        assert!(fresh_build_directory(tmp.path()).is_err());
        fs::remove_file(tmp.path().join("old")).unwrap();
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(fresh_build_directory(tmp.path()).is_err());
        let alias = tmp.path().join("alias");
        std::os::unix::fs::symlink(tmp.path(), &alias).unwrap();
        assert!(fresh_build_directory(&alias).is_err());
    }
}
