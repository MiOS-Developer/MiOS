// AI-hint: Programs built into one host binary: each is started through a link named after it, so the name in argv[0] picks the program.
// AI-related: usr/share/mios/mios.toml [build.native.folded], src/mios-rs/mios-build/src/lib.rs, src/mios-rs/miosd/src/main.rs, src/mios-rs/mios-gate/src/main.rs, tools/native/mios-gen/src/main.rs
// AI-functions: run, own_path, linked_path, host_path
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// A program's own name and its entry point.
pub type Program = (&'static str, fn() -> ExitCode);

/// Runs the program this process was started as, or returns None when that is the host itself.
pub fn run(programs: &[Program]) -> Option<ExitCode> {
    // Windows names the file itself after the program: its callers often start it under another argv[0].
    #[cfg(windows)]
    let started = std::env::current_exe().ok()?.into_os_string();
    #[cfg(not(windows))]
    let started = std::env::args_os().next()?;
    let started = Path::new(&started);
    let name = if cfg!(windows) {
        started.file_stem()
    } else {
        started.file_name()
    }?;
    let (_, main) = programs.iter().find(|(program, _)| name == *program)?;
    Some(main())
}

/// The path that starts this same program again: the link it was started through,
/// or the executable itself when it was not started through one.
pub fn own_path() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let linked = std::env::args_os()
        .next()
        .and_then(|argv0| linked_path(&argv0, &exe, std::env::var_os("PATH").as_deref()));
    Ok(linked.unwrap_or(exe))
}

/// The executable the kernel reports for an installed program: its host's path when
/// [build.native.folded] builds it into one, else the path itself.
pub fn host_path(ssot: &toml::Value, installed: &str) -> String {
    let native = ssot.get("build").and_then(|build| build.get("native"));
    let table = |key: &str| {
        native
            .and_then(|n| n.get(key))
            .and_then(toml::Value::as_table)
    };
    let lists = |value: &toml::Value, name: &str| {
        value
            .as_array()
            .is_some_and(|names| names.iter().any(|n| n.as_str() == Some(name)))
    };
    let name = installed.rsplit('/').next().unwrap_or(installed);
    let host = table("folded")
        .and_then(|folded| folded.iter().find(|(_, names)| lists(names, name)))
        .map(|(host, _)| host.as_str());
    host.and_then(|host| {
        let group = table("categories")?.values().find(|group| {
            group
                .get("binaries")
                .is_some_and(|names| lists(names, host))
        })?;
        Some(format!("{}/{host}", group.get("install_dir")?.as_str()?))
    })
    .unwrap_or_else(|| installed.to_owned())
}

fn linked_path(argv0: &OsStr, exe: &Path, path: Option<&OsStr>) -> Option<PathBuf> {
    let started = Path::new(argv0);
    let candidate = if started.components().count() > 1 {
        std::path::absolute(started).ok()?
    } else {
        std::env::split_paths(path?)
            .map(|directory| directory.join(started))
            .find(|candidate| candidate.is_file())?
    };
    // A caller can put anything in argv[0]; only a path to this very executable counts.
    (candidate.canonicalize().ok()? == exe.canonicalize().ok()?).then_some(candidate)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_folded_program_reports_its_host() {
        let ssot: toml::Value = "[build.native.folded]\nhost = [\"tool\"]\n\
            [build.native.categories.cli]\nbinaries = [\"host\", \"tool\", \"alone\"]\ninstall_dir = \"/usr/bin\"\n"
            .parse()
            .unwrap();
        assert_eq!(host_path(&ssot, "/usr/libexec/mios/tool"), "/usr/bin/host");
        assert_eq!(host_path(&ssot, "/usr/bin/alone"), "/usr/bin/alone");
        assert_eq!(
            host_path(&toml::Value::Boolean(false), "/usr/bin/tool"),
            "/usr/bin/tool"
        );
    }

    #[test]
    fn only_a_link_to_this_executable_is_its_own_path() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("host");
        let link = dir.path().join("tool");
        let other = dir.path().join("other");
        std::fs::write(&exe, b"host").unwrap();
        std::fs::write(&other, b"other").unwrap();
        std::os::unix::fs::symlink(&exe, &link).unwrap();
        let path = Some(dir.path().as_os_str());
        assert_eq!(
            linked_path(link.as_os_str(), &exe, None),
            Some(link.clone())
        );
        assert_eq!(linked_path(OsStr::new("tool"), &exe, path), Some(link));
        assert_eq!(linked_path(other.as_os_str(), &exe, None), None);
        assert_eq!(linked_path(OsStr::new("missing"), &exe, path), None);
    }
}
