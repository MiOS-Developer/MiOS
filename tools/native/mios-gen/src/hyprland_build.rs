// AI-hint: `mios-gen build-hyprland` -- the compositor's own MiOS patch series ([desktop.hyprland.compositor].patches).
// The plugins have carried reviewed MiOS patches for a long time (mios-gen build-hyprland-plugin); a bug inside the
// compositor needs the same thing for Hyprland itself. This rebuilds the INSTALLED release's source RPM (the SRPM of the
// ABI-held [desktop.hyprland.hyprglass].hyprland_version; --srpm or `dnf download --source`) with the SSOT patches
// applied in order after the spec's own %prep patches: each patch is checked against the pristine source first and a
// patch that no longer applies fails the build naming it (never silently skipped); the Release gets the SSOT
// release_tag (2.fc44 -> 2.mios2.fc44), so the result upgrades the stock package and `rpm -q hyprland` shows it is
// patched. library_patches does the same for a library the source RPM carries and builds into the package (aquamarine,
// through which a nested session draws). Build parallelism is the plugin builds' [desktop.hyprland.hyprglass].build_jobs. Runs only inside
// podman-MiOS-DEV; the RPMs land in --out (the bake installs them; a live host installs them with rpm-ostree/dnf and the
// patch takes effect at the next compositor start -- a running Hyprland is never touched).
// First patch: hyprland-screenshare-no-monitor.patch (Hyprland [packages.hyprland_patch].version SEGV in Screenshare::CScreenshareSession::init
// on a toplevel capture of a window without a live monitor).
// AI-related: usr/share/mios/mios.toml [desktop.hyprland.compositor], usr/share/mios/hyprland/patches/hyprland-screenshare-no-monitor.patch,
// tools/native/mios-gen/src/render.rs (hyprglass_build: the plugin patch series), automation/65-bake-hyprland.sh,
// tests/test-hyprland-capture-patch-live.py
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use toml::Value;

fn command(program: &str, args: &[String], cwd: &Path) -> Result<(), String> {
    let status = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .status()
        .map_err(|e| format!("{program}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} {} failed: {status}", args.join(" ")))
    }
}
fn output(program: &str, args: &[&str], cwd: &Path) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{program} {} failed", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// A list of repository-relative .patch paths.
fn patch_list(v: &Value, key: &str) -> Result<Vec<String>, String> {
    let key = format!("desktop.hyprland.compositor.{key}");
    let list = v.as_array().ok_or(format!("{key} must be a list"))?;
    list.iter()
        .map(|p| {
            let p = p.as_str().ok_or(format!("{key} entries must be strings"))?;
            let plain = Path::new(p)
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)));
            if plain && p.ends_with(".patch") {
                Ok(p.to_owned())
            } else {
                Err(format!(
                    "{key}: {p} must be a repository-relative .patch path"
                ))
            }
        })
        .collect()
}

/// The compositor patch series and release tag from SSOT.
pub struct Series {
    pub patches: Vec<String>,
    /// Patches of a library the source RPM builds into the package, by the library's name.
    pub library_patches: Vec<(String, Vec<String>)>,
    pub release_tag: String,
}

pub fn series(data: &Value) -> Result<Series, String> {
    let c = data
        .get("desktop")
        .and_then(|d| d.get("hyprland"))
        .and_then(|h| h.get("compositor"))
        .ok_or("No [desktop.hyprland.compositor] in SSOT")?;
    let patches = patch_list(
        c.get("patches")
            .ok_or("desktop.hyprland.compositor.patches must be a list")?,
        "patches",
    )?;
    let library_patches = match c.get("library_patches") {
        None => vec![],
        Some(t) => t
            .as_table()
            .ok_or("desktop.hyprland.compositor.library_patches must be a table")?
            .iter()
            .map(|(lib, v)| {
                let name = !lib.is_empty()
                    && lib
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
                if !name {
                    return Err(format!("desktop.hyprland.compositor.library_patches: {lib:?} is not a library name"));
                }
                Ok((lib.clone(), patch_list(v, &format!("library_patches.{lib}"))?))
            })
            .collect::<Result<Vec<_>, String>>()?,
    };
    let release_tag = c
        .get("release_tag")
        .and_then(Value::as_str)
        .ok_or("desktop.hyprland.compositor.release_tag missing")?
        .to_owned();
    if release_tag.is_empty() || !release_tag.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err("desktop.hyprland.compositor.release_tag must be [A-Za-z0-9]+".into());
    }
    Ok(Series {
        patches,
        library_patches,
        release_tag,
    })
}

/// Select the compositor package from the same stable ABI hold used by every plugin build.
pub fn held_version(data: &Value) -> Result<&str, String> {
    let version = data
        .get("desktop")
        .and_then(|d| d.get("hyprland"))
        .and_then(|h| h.get("hyprglass"))
        .and_then(|h| h.get("hyprland_version"))
        .and_then(Value::as_str)
        .ok_or("hyprglass.hyprland_version missing")?;
    let parts: Vec<_> = version.split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(
            "hyprglass.hyprland_version must be a stable numeric major.minor.patch release".into(),
        );
    }
    Ok(version)
}

pub fn package_spec(data: &Value) -> Result<String, String> {
    Ok(format!("hyprland-{}", held_version(data)?))
}

pub const FIRST_PATCH: usize = 1000;

/// The compositor's plugin SDK headers, as the main package's %files lists them. hyprland.pc stays
/// deleted: rpm turns its Requires into pkgconfig(aquamarine) and the other vendored libraries, which
/// no package provides, so the compositor would not install. The plugin builds pass the include
/// paths themselves and never read it.
const SDK_FILES: [&str; 1] = ["%{_includedir}/hyprland"];

/// An `rm` line that deletes SDK paths from the buildroot: `Some(None)` drops it (it removed only the
/// SDK), `Some(Some(line))` keeps it without them, `None` leaves every other line alone.
fn keep_sdk(line: &str) -> Option<Option<String>> {
    let words: Vec<&str> = line.split_whitespace().collect();
    if words.first() != Some(&"rm") {
        return None;
    }
    let is_sdk = |w: &str| {
        let w = w.trim_end_matches('/');
        SDK_FILES
            .iter()
            .any(|f| w == format!("%{{buildroot}}{f}") || w == format!("$RPM_BUILD_ROOT{f}"))
    };
    if !words.iter().any(|w| is_sdk(w)) {
        return None;
    }
    let rest: Vec<&str> = words.iter().copied().filter(|w| !is_sdk(w)).collect();
    if rest.iter().skip(1).all(|w| w.starts_with('-')) {
        return Some(None);
    }
    let indent = &line[..line.len() - line.trim_start().len()];
    Some(Some(format!("{indent}{}", rest.join(" "))))
}

/// Adds the series to the SRPM spec: PatchN tags after the spec's last Patch tag (a spec with none: after the main
/// package's last Source tag), `%patch -P N -p1` after the spec's own conditional patching in %prep (right after the
/// %autosetup block), and the release tag on the main Release. An %autosetup without -N applies every declared patch
/// itself, at its own strip level; with no patches of its own the spec gets -N, so the series is applied exactly once,
/// explicitly. A spec that lets %autosetup apply its own patches is refused: the series could not be ordered after them.
/// The plugin SDK headers stay in the rebuilt main package even where the spec strips them.
pub fn rewrite_spec(spec: &str, names: &[String], tag: &str) -> Result<String, String> {
    let lines: Vec<&str> = spec.lines().collect();
    let release = lines
        .iter()
        .position(|l| l.starts_with("Release:"))
        .ok_or("spec has no Release")?;
    if !lines[release].contains("%{?dist}") {
        return Err("spec Release has no %{?dist} to tag".into());
    }
    let setup = lines
        .iter()
        .position(|l| l.trim_start().starts_with("%autosetup"))
        .ok_or("spec has no %autosetup in %prep")?;
    let autosetup_applies = !lines[setup].split_whitespace().any(|w| w == "-N");
    let own_patch = lines.iter().rposition(|l| l.starts_with("Patch"));
    if autosetup_applies && own_patch.is_some() {
        return Err(
            "spec's %autosetup applies its own patches (no -N): the series cannot follow them"
                .into(),
        );
    }
    // The main package's preamble ends at its first %package or %description.
    let preamble_end = lines
        .iter()
        .position(|l| l.starts_with("%package") || l.starts_with("%description"))
        .unwrap_or(lines.len());
    let last_patch = match own_patch {
        Some(i) => i,
        None => lines[..preamble_end]
            .iter()
            .rposition(|l| l.starts_with("Source"))
            .ok_or("spec has no Patch or Source tag to follow")?,
    };
    // the spec's own patch block right after %autosetup: an %if ... %endif (or nothing)
    let mut apply_at = setup + 1;
    if lines
        .get(apply_at)
        .is_some_and(|l| l.trim_start().starts_with("%if"))
    {
        apply_at = lines[apply_at..]
            .iter()
            .position(|l| l.trim() == "%endif")
            .map(|i| apply_at + i + 1)
            .ok_or("unterminated %if after %autosetup")?;
    }
    // The plugins build against the installed compositor's SDK; a spec that strips it in %install
    // (0.57: "Plugin development files, unusable without the vendored headers") keeps it here, and
    // the main %files owns it. The vendored libraries' headers come from the SRPM at plugin build time.
    let main_files = lines.iter().position(|l| l.trim_end() == "%files");
    // A distribution can ship the SDK in a separate devel package. Preserve that
    // ownership instead of adding the same files to the main package as well.
    let owns_sdk = lines.iter().enumerate().any(|(i, line)| {
        line.starts_with("%files")
            && lines[i + 1..]
                .iter()
                .take_while(|l| {
                    !l.starts_with("%files")
                        && !l.starts_with("%changelog")
                        && !l.starts_with("%package")
                })
                .any(|l| l.trim_end().trim_end_matches('/') == SDK_FILES[0])
    });
    // A subpackage that pins the main package's exact release by spelling it out
    // (`Requires: %{name}%{?_isa} = %{version}-%{hyprland_release}%{?dist}`) must pin the tagged
    // release too, or it can never be installed beside the rebuilt compositor.
    let main_release = lines[release]["Release:".len()..].trim().to_owned();
    let tagged_release = main_release.replacen("%{?dist}", &format!(".{tag}%{{?dist}}"), 1);
    let pins_main = |l: &str| {
        l.starts_with("Requires:")
            && l.contains(" = ")
            && l.trim_end().ends_with(&format!("-{main_release}"))
    };
    // Fedora 45 GCC 16 + annobin-13.28 hits an intermittent `double free or corruption (!prev)`
    // ICE inside gcc-annobin under fat LTO + -O3 on C++23 <format> (hyprlauncher IPCFinder.cpp).
    // Opt out of LTO and annobin in the main preamble while keeping all standard RPM hardening.
    let has_lto_opt_out = lines
        .iter()
        .any(|l| l.trim() == "%global _lto_cflags %{nil}");
    let has_annobin_opt_out = lines
        .iter()
        .any(|l| l.trim() == "%undefine _annotated_build");
    let mut out = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if let Some(kept) = keep_sdk(l) {
            if let Some(kept) = kept {
                out.push(kept);
            }
            continue;
        }
        if i == release {
            out.push(l.replacen("%{?dist}", &format!(".{tag}%{{?dist}}"), 1));
            if !has_lto_opt_out || !has_annobin_opt_out {
                out.push(
                    "# MiOS: avoid Fedora 45 GCC 16 annobin/LTO cc1plus ICE while keeping RPM hardening"
                        .into(),
                );
                if !has_lto_opt_out {
                    out.push("%global _lto_cflags %{nil}".into());
                }
                if !has_annobin_opt_out {
                    out.push("%undefine _annotated_build".into());
                }
            }
        } else if pins_main(l) {
            let t = l.trim_end();
            out.push(format!(
                "{}{tagged_release}",
                &t[..t.len() - main_release.len()]
            ));
        } else if i == setup && autosetup_applies {
            out.push(l.replacen("%autosetup", "%autosetup -N", 1));
        } else {
            out.push((*l).to_owned());
        }
        if i == last_patch {
            for (k, n) in names.iter().enumerate() {
                out.push(format!("Patch{}:      {n}", FIRST_PATCH + k));
            }
        }
        if Some(i) == main_files && !owns_sdk {
            out.push("# MiOS: the plugin SDK the hyprglass/hypr3d builds compile against".into());
            out.extend(SDK_FILES.iter().map(|f| (*f).to_owned()));
        }
        if i + 1 == apply_at {
            out.push(
                "# MiOS compositor patch series ([desktop.hyprland.compositor].patches)".into(),
            );
            for k in 0..names.len() {
                out.push(format!("%patch -P {} -p1", FIRST_PATCH + k));
            }
        }
    }
    Ok(out.join("\n") + "\n")
}

/// Adds patches of libraries the SRPM unpacks beside the compositor's source and builds with it: (directory, patch). They
/// apply at the end of %prep, when every source is unpacked.
pub fn add_library_patches(
    spec: &str,
    first: usize,
    patches: &[(String, String)],
) -> Result<String, String> {
    if patches.is_empty() {
        return Ok(spec.to_owned());
    }
    let lines: Vec<&str> = spec.lines().collect();
    let build = lines
        .iter()
        .position(|l| l.trim_end() == "%build")
        .ok_or("spec has no %build to end %prep")?;
    let preamble_end = lines
        .iter()
        .position(|l| l.starts_with("%package") || l.starts_with("%description"))
        .unwrap_or(build);
    let last = lines[..preamble_end]
        .iter()
        .rposition(|l| l.starts_with("Patch") || l.starts_with("Source"))
        .ok_or("spec has no Patch or Source tag to follow")?;
    let mut out: Vec<String> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if i == build {
            out.push(
                "# MiOS library patches ([desktop.hyprland.compositor].library_patches)".into(),
            );
            for (k, (dir, _)) in patches.iter().enumerate() {
                out.push(format!("%patch -P {} -p1 -d {dir}", first + k));
            }
            out.push(String::new());
        }
        out.push((*l).to_owned());
        if i == last {
            for (k, (_, name)) in patches.iter().enumerate() {
                out.push(format!("Patch{}:      {name}", first + k));
            }
        }
    }
    Ok(out.join("\n") + "\n")
}

/// The one source archive of `lib` in an unpacked SRPM, and the directory it unpacks to (aquamarine-0.16.0.tar.gz).
fn library_source(names: &[String], lib: &str) -> Result<(String, String), String> {
    let found: Vec<_> = names
        .iter()
        .filter_map(|n| {
            let dir = n.strip_suffix(".tar.gz")?;
            let version = dir.strip_prefix(lib)?.strip_prefix('-')?;
            let plain = version.bytes().all(|b| b.is_ascii_digit() || b == b'.');
            (plain && !version.is_empty()).then(|| (n.clone(), dir.to_owned()))
        })
        .collect();
    match found.as_slice() {
        [one] => Ok(one.clone()),
        _ => Err(format!(
            "the compositor's source RPM carries {} archives of {lib}, expected one to patch",
            found.len()
        )),
    }
}

fn unpack(archive: &Path, into: &Path, cwd: &Path) -> Result<(), String> {
    command(
        "tar",
        &[
            "-xzf".into(),
            archive.display().to_string(),
            "-C".into(),
            into.display().to_string(),
        ],
        cwd,
    )
}

/// Applies `patch` to the unpacked source `tree` and puts it beside the RPM's sources. Returns its file name.
fn apply(root: &Path, patch: &str, tree: &Path, sources: &Path) -> Result<String, String> {
    let path = root.join(patch);
    if !path.is_file() {
        return Err(format!("MiOS compositor patch {patch} not found"));
    }
    let ok = Command::new("patch")
        .args(["-p1", "--forward", "--batch", "-s", "-i"])
        .arg(&path)
        .current_dir(tree)
        .status()
        .map_err(|e| e.to_string())?;
    if !ok.success() {
        return Err(format!(
            "MiOS compositor patch {patch} no longer applies to {}",
            tree.file_name().unwrap_or_default().to_string_lossy()
        ));
    }
    let name = path
        .file_name()
        .ok_or("patch path has no file name")?
        .to_string_lossy()
        .into_owned();
    fs::copy(&path, sources.join(&name)).map_err(|e| e.to_string())?;
    Ok(name)
}

pub fn run(
    root: &Path,
    srpm: Option<&Path>,
    out_dir: &Path,
    check_only: bool,
) -> Result<String, String> {
    if !Path::new("/run/.containerenv").exists() {
        return Err("Run this build inside podman-MiOS-DEV".into());
    }
    let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let s = series(&data)?;
    let h = data
        .get("desktop")
        .and_then(|d| d.get("hyprland"))
        .and_then(|h| h.get("hyprglass"))
        .ok_or("No [desktop.hyprland.hyprglass]")?;
    let held = held_version(&data)?;
    let jobs = h
        .get("build_jobs")
        .and_then(Value::as_integer)
        .filter(|n| (1..=64).contains(n))
        .ok_or("Invalid hyprglass.build_jobs")?;
    let work = tempfile::Builder::new()
        .prefix("mios-hyprland-build-")
        .tempdir()
        .map_err(|e| e.to_string())?;
    let top = work.path();
    for d in ["SOURCES", "SPECS", "BUILD", "RPMS", "SRPMS", "src"] {
        fs::create_dir_all(top.join(d)).map_err(|e| e.to_string())?;
    }
    let source = match srpm {
        Some(p) => p.canonicalize().map_err(|e| e.to_string())?,
        None => {
            let release = output("rpm", &["-E", "%fedora"], top)?;
            let package = output("rpm", &["-q", "hyprland"], top)?;
            command(
                "dnf",
                &[
                    format!("--releasever={release}"),
                    "download".into(),
                    "--source".into(),
                    "--destdir".into(),
                    top.display().to_string(),
                    package,
                ],
                top,
            )?;
            fs::read_dir(top)
                .map_err(|e| e.to_string())?
                .flatten()
                .map(|e| e.path())
                .find(|p| p.to_string_lossy().ends_with(".src.rpm"))
                .ok_or("no SRPM downloaded")?
        }
    };
    let version = output(
        "rpm",
        &[
            "-qp",
            "--qf",
            "%{VERSION}",
            source.to_str().ok_or("SRPM path")?,
        ],
        top,
    )?;
    if version != held {
        return Err(format!(
            "Compositor ABI hold: SRPM is Hyprland {version}, SSOT holds {held}"
        ));
    }
    let mut rpm2 = Command::new("rpm2cpio")
        .arg(&source)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let st = Command::new("cpio")
        .args(["-id", "--no-absolute-filenames", "--quiet"])
        .current_dir(top.join("SOURCES"))
        .stdin(rpm2.stdout.take().ok_or("rpm2cpio")?)
        .status()
        .map_err(|e| e.to_string())?;
    if !st.success() || !rpm2.wait().map_err(|e| e.to_string())?.success() {
        return Err("SRPM extraction failed".into());
    }
    let spec_src = fs::read_dir(top.join("SOURCES"))
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == "spec"))
        .ok_or("SRPM has no spec")?;
    // Every patch must apply to the pristine release, in order, before anything is built.
    let tarball = top
        .join("SOURCES")
        .join(format!("hyprland-{version}.tar.gz"));
    let (sources, src) = (top.join("SOURCES"), top.join("src"));
    unpack(&tarball, &src, top)?;
    let tree = src.join(format!("Hyprland-{version}"));
    let mut names = Vec::new();
    for p in &s.patches {
        names.push(apply(root, p, &tree, &sources)?);
    }
    let archives: Vec<String> = fs::read_dir(&sources)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let mut libraries = Vec::new();
    for (lib, patches) in &s.library_patches {
        let (archive, dir) = library_source(&archives, lib)?;
        unpack(&sources.join(archive), &src, top)?;
        for p in patches {
            libraries.push((dir.clone(), apply(root, p, &src.join(&dir), &sources)?));
        }
    }
    let spec = add_library_patches(
        &rewrite_spec(
            &fs::read_to_string(&spec_src).map_err(|e| e.to_string())?,
            &names,
            &s.release_tag,
        )?,
        FIRST_PATCH + names.len(),
        &libraries,
    )?;
    names.extend(libraries.into_iter().map(|(_, name)| name));
    if check_only {
        return Ok(format!(
            "{} MiOS compositor patch(es) and the RPM spec apply to Hyprland {version}\n",
            names.len()
        ));
    }
    let spec_path = top.join("SPECS").join("hyprland-mios.spec");
    fs::write(&spec_path, spec).map_err(|e| e.to_string())?;
    let release = output("rpm", &["-E", "%fedora"], top)?;
    command(
        "dnf",
        &[
            format!("--releasever={release}"),
            "-y".into(),
            "install".into(),
            "rpm-build".into(),
        ],
        top,
    )?;
    command(
        "dnf",
        &[
            format!("--releasever={release}"),
            "-y".into(),
            "builddep".into(),
            spec_path.display().to_string(),
        ],
        top,
    )?;
    command(
        "rpmbuild",
        &[
            "-bb".into(),
            "--define".into(),
            format!("_topdir {}", top.display()),
            "--define".into(),
            format!("_smp_build_ncpus {jobs}"),
            "--define".into(),
            format!("_smp_mflags -j{jobs}"),
            spec_path.display().to_string(),
        ],
        top,
    )?;
    fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    // Plugin SDKs must reuse the original provider's source bundle. The patched
    // installed NEVRA has a local release tag and cannot be downloaded upstream.
    let source_dir = out_dir.join("source");
    fs::create_dir_all(&source_dir).map_err(|e| e.to_string())?;
    fs::copy(
        &source,
        source_dir.join(source.file_name().ok_or("SRPM filename")?),
    )
    .map_err(|e| e.to_string())?;
    let mut built = Vec::new();
    for e in walkdir::WalkDir::new(top.join("RPMS"))
        .into_iter()
        .flatten()
    {
        if e.path().extension().is_some_and(|x| x == "rpm") {
            let dest = out_dir.join(e.file_name());
            fs::copy(e.path(), &dest).map_err(|e| e.to_string())?;
            built.push(dest.display().to_string());
        }
    }
    if !built
        .iter()
        .any(|b| b.contains(&format!("hyprland-{version}-")) && b.contains(&s.release_tag))
    {
        return Err("rpmbuild produced no tagged hyprland RPM".into());
    }
    Ok(format!(
        "Hyprland {version} with {} MiOS patch(es) [{}]:\n{}\n",
        names.len(),
        names.join(", "),
        built.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_selection_uses_the_plugin_abi_hold() {
        let data: Value = "[desktop.hyprland.hyprglass]\nhyprland_version='0.56.2'\n"
            .parse()
            .unwrap();
        assert_eq!(package_spec(&data).unwrap(), "hyprland-0.56.2");
        let changed: Value = "[desktop.hyprland.hyprglass]\nhyprland_version='0.57.0'\n"
            .parse()
            .unwrap();
        assert_eq!(package_spec(&changed).unwrap(), "hyprland-0.57.0");
    }

    #[test]
    fn package_selection_rejects_missing_or_unsafe_holds() {
        for version in [
            "",
            "0.56",
            "v0.56.2",
            "0.56.*",
            "0.56.2 --nogpgcheck",
            "0.56.2\nother",
            "0.56.2-rc1",
        ] {
            let mut data: Value = "[desktop.hyprland.hyprglass]\nhyprland_version='0.56.2'\n"
                .parse()
                .unwrap();
            data["desktop"]["hyprland"]["hyprglass"]["hyprland_version"] =
                Value::String(version.into());
            assert!(package_spec(&data).is_err(), "{version:?}");
        }
        assert!(package_spec(&Value::Table(Default::default())).is_err());
    }

    const SPEC: &str = "Name: hyprland\nRelease:        2%{?dist}\nPatch0:         https://x/fix.patch\n\n%package -n hyprlock\nRelease:        1%{?dist}\n%prep\n%autosetup -N -n Hyprland-0.56.2\n%if 0%{?fedora} <= 43\n%patch -P 0 -p1\n%endif\n\n# Unpack\ntar -xzf x\n";

    #[test]
    fn spec_gets_the_series_after_its_own_patches() {
        let out = rewrite_spec(SPEC, &["a.patch".into(), "b.patch".into()], "mios1").unwrap();
        let l: Vec<&str> = out.lines().collect();
        assert_eq!(l[1], "Release:        2.mios1%{?dist}");
        assert!(
            out.contains("Release:        1%{?dist}"),
            "subpackage releases untouched"
        );
        let p0 = l.iter().position(|x| x.starts_with("Patch0")).unwrap();
        assert_eq!(l[p0 + 1], "Patch1000:      a.patch");
        assert_eq!(l[p0 + 2], "Patch1001:      b.patch");
        let endif = l.iter().position(|x| *x == "%endif").unwrap();
        assert!(l[endif + 1].starts_with("# MiOS"));
        assert_eq!(l[endif + 2], "%patch -P 1000 -p1");
        assert_eq!(l[endif + 3], "%patch -P 1001 -p1");
    }

    #[test]
    fn spec_without_conditional_block_applies_right_after_setup() {
        let spec = "Release: 1%{?dist}\nPatch0: p\n%prep\n%autosetup -N -n X\nmake\n";
        let out = rewrite_spec(spec, &["a.patch".into()], "mios1").unwrap();
        let l: Vec<&str> = out.lines().collect();
        let setup = l.iter().position(|x| x.starts_with("%autosetup")).unwrap();
        assert_eq!(l[setup + 2], "%patch -P 1000 -p1");
    }

    /// A devel subpackage that pins the main release by spelling it out gets the tag too:
    /// otherwise hyprland-devel (…mios3) requires the untagged hyprland and the pair cannot install.
    #[test]
    fn devel_pin_on_spelled_out_release_is_tagged() {
        let spec = "Name: hyprland\nRelease:        %{hyprland_release}%{?dist}\nSource0: s\n%description\nx\n%package devel\nRequires:       %{name}%{?_isa} = %{hyprland_version}-%{hyprland_release}%{?dist}\nRequires:       pkgconfig(x) >= 1-%{hyprland_release}%{?dist}x\n%package -n hyprlock\nRequires:       hyprland%{?_isa} = %{hyprland_version}-%{hyprland_release}%{?dist}\n%package -n hyprwayland-scanner-devel\nRequires:       hyprwayland-scanner = %{hyprland_version}.%{hyprland_release}%{?dist}\n%prep\n%autosetup -n X\n";
        let out = rewrite_spec(spec, &[], "mios3").unwrap();
        assert!(
            out.contains("Requires:       %{name}%{?_isa} = %{hyprland_version}-%{hyprland_release}.mios3%{?dist}"),
            "{out}"
        );
        assert!(
            out.contains("Release:        %{hyprland_release}.mios3%{?dist}"),
            "{out}"
        );
        assert!(
            out.contains("pkgconfig(x) >= 1-%{hyprland_release}%{?dist}x"),
            "other requires untouched: {out}"
        );
        assert!(
            out.contains("Requires:       hyprland%{?_isa} = %{hyprland_version}-%{hyprland_release}.mios3%{?dist}"),
            "every subpackage pin on the compositor is tagged: {out}"
        );
        assert!(
            out.contains("hyprwayland-scanner = %{hyprland_version}.%{hyprland_release}%{?dist}"),
            "a pin on another package's version stays untagged: {out}"
        );
    }

    /// The shape of the Fedora 45 (0.57.2) SRPM: no Patch tags and an %autosetup that would apply patches itself.
    const SPEC_057: &str = "Name: hyprland\nRelease:        %{hyprland_release}%{?dist}\nSource0: h.tar.gz\n# Subpackage sources\nSource41: i.tar.gz\n\nBuildRequires:  cmake\n%description\nx\n%package -n hyprlock\nRelease:        1.%{?dist}\nSource99: not-the-main-preamble\n%prep\n%autosetup -n Hyprland-%{hyprland_version}\n\ntar -xzf x\n";

    #[test]
    fn spec_without_patches_gets_the_series_after_its_sources_once() {
        let out = rewrite_spec(SPEC_057, &["a.patch".into(), "b.patch".into()], "mios3").unwrap();
        let l: Vec<&str> = out.lines().collect();
        assert_eq!(l[1], "Release:        %{hyprland_release}.mios3%{?dist}");
        let src = l.iter().position(|x| x.starts_with("Source41")).unwrap();
        assert_eq!(l[src + 1], "Patch1000:      a.patch");
        assert_eq!(l[src + 2], "Patch1001:      b.patch");
        assert!(
            !out.contains("Source99: not-the-main-preamble\nPatch"),
            "{out}"
        );
        let setup = l.iter().position(|x| x.starts_with("%autosetup")).unwrap();
        // -N: %autosetup must not apply the series a second time at its own strip level
        assert_eq!(l[setup], "%autosetup -N -n Hyprland-%{hyprland_version}");
        assert!(l[setup + 1].starts_with("# MiOS"));
        assert_eq!(l[setup + 2], "%patch -P 1000 -p1");
        assert_eq!(l[setup + 3], "%patch -P 1001 -p1");
        assert_eq!(out.matches("%patch -P 1000").count(), 1);
    }

    #[test]
    fn library_patches_follow_the_unpacked_sources() {
        let spec = "Release: 4%{?dist}\nSource0: h\nSource25: aquamarine-0.16.0.tar.gz\n%package devel\nSource99: no\n%prep\n%autosetup -n X\ntar -xzf %{SOURCE25}\n\n%build\n%cmake_build\n%install\n%files\n";
        let whole = add_library_patches(
            &rewrite_spec(spec, &["a.patch".into(), "b.patch".into()], "m").unwrap(),
            FIRST_PATCH + 2,
            &[("aquamarine-0.16.0".into(), "density.patch".into())],
        )
        .unwrap();
        let at = |want: &str| {
            let hits: Vec<_> = whole
                .lines()
                .enumerate()
                .filter(|(_, l)| *l == want)
                .map(|(i, _)| i)
                .collect();
            assert_eq!(hits.len(), 1, "{want}: {whole}");
            hits[0]
        };
        assert_eq!(
            at("Patch1002:      density.patch"),
            at("Patch1001:      b.patch") + 1
        );
        assert!(at("Patch1002:      density.patch") < at("%package devel"));
        let patch = at("%patch -P 1002 -p1 -d aquamarine-0.16.0");
        assert!(at("tar -xzf %{SOURCE25}") < patch && patch < at("%build"));
        assert_eq!(add_library_patches(spec, 1000, &[]).unwrap(), spec);
        assert!(
            add_library_patches("Source0: s\n%prep\n", 1, &[("a".into(), "b".into())]).is_err()
        );
    }

    #[test]
    fn a_library_has_one_source_archive() {
        let names: Vec<String> = [
            "aquamarine-0.16.0.tar.gz",
            "hyprland-0.57.2.tar.gz",
            "hyprland-protocols-0.8.0.tar.gz",
            "hyprland.spec",
        ]
        .map(String::from)
        .into();
        let one = library_source(&names, "aquamarine").unwrap();
        assert_eq!(one.1, "aquamarine-0.16.0");
        assert_eq!(
            library_source(&names, "hyprland").unwrap().1,
            "hyprland-0.57.2"
        );
        assert!(library_source(&names, "hyprutils").is_err());
    }

    #[test]
    fn library_patches_are_named_by_library_and_repository_path() {
        let parse = |lib: &str| {
            let doc: Value = format!(
                "[desktop.hyprland.compositor]\npatches=['a.patch']\nrelease_tag='m'\n{lib}"
            )
            .parse()
            .unwrap();
            series(&doc).map(|s| s.library_patches)
        };
        assert_eq!(parse("").unwrap(), vec![]);
        assert_eq!(
            parse("library_patches={aquamarine=['usr/x.patch']}").unwrap(),
            vec![("aquamarine".to_owned(), vec!["usr/x.patch".to_owned()])]
        );
        for bad in [
            "library_patches=['x.patch']",
            "library_patches={aquamarine=['/x.patch']}",
            "library_patches={aquamarine=['../x.patch']}",
            "library_patches={'../a'=['x.patch']}",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    // The 0.57 spec's %install strips the plugin SDK; the 0.56 spec shipped it in the main %files.
    const SPEC_SDK: &str = "Release: 1%{?dist}\nSource0: s\n%prep\n%autosetup -n X\n%install\n%cmake_install\n# Plugin development files\nrm -rf %{buildroot}%{_includedir}/hyprland %{buildroot}%{_datadir}/pkgconfig/hyprland.pc\nrm -f %{buildroot}%{_datadir}/x.txt %{buildroot}%{_datadir}/pkgconfig/hyprland.pc\nrm -rf %{buildroot}%{_includedir}/hyprland\n%files\n%{_bindir}/Hyprland\n%files -n hyprlock\n%{_bindir}/hyprlock\n";

    #[test]
    fn stripped_plugin_sdk_is_kept_in_the_main_package() {
        let out = rewrite_spec(SPEC_SDK, &[], "m").unwrap();
        assert!(
            !out.contains("%{buildroot}%{_includedir}/hyprland"),
            "{out}"
        );
        // hyprland.pc and every other path on an rm line still go: a packaged hyprland.pc requires
        // pkgconfig(aquamarine) etc., which only the vendored copies provide
        assert!(
            out.contains("\nrm -rf %{buildroot}%{_datadir}/pkgconfig/hyprland.pc\n"),
            "{out}"
        );
        assert!(
            out.contains("\nrm -f %{buildroot}%{_datadir}/x.txt %{buildroot}%{_datadir}/pkgconfig/hyprland.pc\n"),
            "{out}"
        );
        let l: Vec<&str> = out.lines().collect();
        let files = l.iter().position(|x| *x == "%files").unwrap();
        let sub = l.iter().position(|x| *x == "%files -n hyprlock").unwrap();
        let main = &l[files..sub];
        assert!(main.contains(&"%{_includedir}/hyprland"), "{out}");
        assert!(
            !out.contains("\n%{_datadir}/pkgconfig/hyprland.pc"),
            "{out}"
        );
        assert_eq!(out.matches("%{_includedir}/hyprland").count(), 1, "{out}");
    }

    #[test]
    fn spec_that_ships_the_sdk_is_left_alone() {
        let spec = "Release: 1%{?dist}\nSource0: s\n%prep\n%autosetup -n X\n%install\nrm -rf subprojects/udis86\n%files\n%{_bindir}/Hyprland\n%{_includedir}/hyprland/\n%{_datadir}/pkgconfig/hyprland.pc\n";
        let out = rewrite_spec(spec, &[], "m").unwrap();
        assert!(out.contains("\nrm -rf subprojects/udis86\n"), "{out}");
        assert_eq!(out.matches("%{_includedir}/hyprland").count(), 1, "{out}");
        assert!(!out.contains("# MiOS: the plugin SDK"), "{out}");
    }

    #[test]
    fn distribution_devel_package_keeps_sole_sdk_ownership() {
        let spec = "Name: hyprland\nRelease: 4%{?dist}\nSource0: s\n%prep\n%autosetup -p1 -n X\n%files\n%{_bindir}/Hyprland\n%package devel\nRequires: %{name} = %{version}-%{release}\n%files devel\n%{_includedir}/hyprland/\n%{_datadir}/pkgconfig/hyprland.pc\n";
        let out = rewrite_spec(spec, &["a.patch".into()], "mios3").unwrap();
        assert_eq!(out.matches("%{_includedir}/hyprland").count(), 1, "{out}");
        assert!(!out.contains("# MiOS: the plugin SDK"), "{out}");
        assert!(out.contains("Release: 4.mios3%{?dist}"), "{out}");
        assert!(
            out.contains("%files devel\n%{_includedir}/hyprland/"),
            "{out}"
        );
    }

    #[test]
    fn autosetup_applying_its_own_patches_is_refused() {
        let spec = "Release: 1%{?dist}\nSource0: s\nPatch0: p\n%prep\n%autosetup -n X\n";
        assert!(rewrite_spec(spec, &["a.patch".into()], "m")
            .unwrap_err()
            .contains("-N"));
    }

    #[test]
    fn broken_specs_and_series_fail_loudly() {
        assert!(
            rewrite_spec("Release: 1\nPatch0: p\n%autosetup\n", &[], "m")
                .unwrap_err()
                .contains("dist")
        );
        assert!(rewrite_spec("Release: 1%{?dist}\n%autosetup\n", &[], "m")
            .unwrap_err()
            .contains("Patch"));
        let bad: Value = toml::from_str(
            "[desktop.hyprland.compositor]\npatches = [\"../x.patch\"]\nrelease_tag = \"mios1\"\n",
        )
        .unwrap();
        assert!(series(&bad).is_err());
        let tag: Value = toml::from_str(
            "[desktop.hyprland.compositor]\npatches = []\nrelease_tag = \"mios-1\"\n",
        )
        .unwrap();
        assert!(series(&tag).is_err());
    }

    #[test]
    fn the_shipped_series_is_valid_and_present() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let text = fs::read_to_string(root.join("usr/share/mios/mios.toml")).unwrap();
        let data: Value = toml::from_str(&text).unwrap();
        let s = series(&data).unwrap();
        assert!(s
            .patches
            .iter()
            .any(|p| p.ends_with("hyprland-screenshare-no-monitor.patch")));
        for p in &s.patches {
            assert!(root.join(p).is_file(), "{p}");
        }
    }

    #[test]
    fn rewritten_spec_disables_lto_and_annobin_in_preamble_once() {
        let out = rewrite_spec(SPEC_057, &["a.patch".into()], "mios5").unwrap();
        assert_eq!(
            out.matches("%global _lto_cflags %{nil}").count(),
            1,
            "{out}"
        );
        assert_eq!(
            out.matches("%undefine _annotated_build").count(),
            1,
            "{out}"
        );
        let rel = out.find("Release:").unwrap();
        let lto = out.find("%global _lto_cflags %{nil}").unwrap();
        let anno = out.find("%undefine _annotated_build").unwrap();
        let desc = out.find("%description").unwrap();
        assert!(rel < lto && lto < anno && anno < desc, "{out}");
        let twice = rewrite_spec(&out.replace(".mios5%{?dist}", "%{?dist}"), &[], "mios5").unwrap();
        assert_eq!(
            twice.matches("%global _lto_cflags %{nil}").count(),
            1,
            "{twice}"
        );
        assert_eq!(
            twice.matches("%undefine _annotated_build").count(),
            1,
            "{twice}"
        );
    }
}
