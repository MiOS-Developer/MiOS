// AI-hint: Cross-build the native Windows MiOS-Tmux (tmux.exe) in an admitted MiOS-DEV context: the floating tmux release with the desktop and Windows patches (--fuzz=0), a verified libevent release, clang-cl/lld-link against the cargo-xwin CRT/SDK with a static CRT, then audit the PE image and its DLL imports against [build.native.windows] and stage it with a digest receipt.
// AI-related: usr/share/mios/mios.toml [keybindings.tmux.desktop.source.windows], usr/share/mios/mios.toml [build.native.windows], tools/patches/tmux-windows.patch, tools/native/mios-gen/src/tmux_desktop_build.rs, automation/lib/tmux-windows.sh
// AI-functions: run, libevent_plan, audit_image, strings
#![forbid(unsafe_code)]

use crate::tmux_desktop_build as td;
use std::path::Path;
use std::process::{Command, Stdio};
use toml::Value;

const LIBEVENT_KEYS: td::ReleaseKeys = td::ReleaseKeys {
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
) -> Result<td::SourcePlan, String> {
    td::release_plan(windows, &LIBEVENT_KEYS, version, sha256)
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
    let container = td::admitted(source)?;
    let plan = td::source_plan(source, resolved_version, resolved_sha256)?;
    let le = libevent_plan(windows, inputs.libevent_version, inputs.libevent_sha256)?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let (desktop_rel, desktop_patch) =
        td::repo_file(&root, td::field(source, "patch")?, "desktop source patch")?;
    let (windows_rel, windows_patch) =
        td::repo_file(&root, td::field(windows, "patch")?, "windows patch")?;
    let target = td::field(native, "target")?;
    let allowed = strings(native, "system_dlls")?;
    let c_flags = strings(windows, "c_flags")?;
    let libevent_args = strings(windows, "libevent_cmake_args")?;
    let jobs = windows
        .get("cmake_jobs")
        .and_then(Value::as_integer)
        .filter(|n| (1..=8).contains(n))
        .ok_or("windows cmake_jobs must be 1 to 8")?;
    let binary = Path::new(td::field(windows, "binary")?);
    let binary_rel = binary
        .strip_prefix("/")
        .map_err(|_| "windows binary must be absolute")?;
    if !td::normal_relative(binary_rel) || binary_rel.extension().is_none_or(|e| e != "exe") {
        return Err("windows binary must be an .exe inside the install root".into());
    }
    let toolchain = inputs.cmake_toolchain;
    if !toolchain.is_absolute() || !toolchain.is_file() {
        return Err(format!(
            "{} must be an absolute CMake toolchain file",
            toolchain.display()
        ));
    }
    td::absolute_directory(install_root)?;
    td::fresh_build_directory(build_dir)?;

    let (tree, tmux_sha) = td::extract_verified(
        archive,
        &plan.sha256,
        &format!("tmux-{}", plan.version),
        build_dir,
        "source",
    )?;
    let bare = le.version.strip_prefix("release-").unwrap_or(&le.version);
    let (le_tree, le_sha) = td::extract_verified(
        inputs.libevent_archive,
        &le.sha256,
        &format!("libevent-{bare}"),
        build_dir,
        "libevent",
    )?;
    // The ordered stack: the desktop patch, then the Windows layer.
    let desktop_hash = td::apply_patch(&desktop_patch, &tree, build_dir)?;
    let windows_hash = td::apply_patch(&windows_patch, &tree, build_dir)?;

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
    td::command(Path::new("cmake"), &args, build_dir)?;
    td::command(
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
    td::command(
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
    td::command(
        Path::new("ninja"),
        &[
            "-C".into(),
            tmux_build.display().to_string(),
            format!("-j{jobs}"),
        ],
        build_dir,
    )?;
    let built = tmux_build.join("tmux.exe");
    td::regular_destination(&built)?;
    let imports = audit_image(&objdump(&built)?, &allowed)?;

    td::stage(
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
