// AI-hint: Installs the Linux programs another MiOS built: refuses a build of other source, a damaged one or one others can change, replaces changed files atomically, reports programs that no longer match this source, and finds services still running a replaced program.
// AI-related: src/mios-rs/mios-build/src/lib.rs, src/mios-rs/miosd/src/main.rs, automation/55-native-build.sh, automation/71-bake-rdp-server.sh, usr/bin/mios-pull

use super::verification::overlay_paths;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;

const RECORD: &str = "usr/share/mios/native-build.json";
const RDP_SOURCE: &str = "src/mios-rdp-server";
const RDP_PROGRAMS: &str = "./libexec/mios/rdp-native";

/// The source a native build compiled, and the checksum of each program it made.
#[derive(Serialize, Deserialize)]
struct Record {
    source_sha256: String,
    programs: BTreeMap<String, String>,
}

fn sha256(path: &Path) -> Result<String, String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(format!("{:x}", Sha256::digest(data)))
}

fn files(base: &Path, directory: &str, found: &mut Vec<String>) -> Result<(), String> {
    let failed = |e| format!("{}: {e}", base.join(directory).display());
    for entry in std::fs::read_dir(base.join(directory)).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let path = format!("{directory}/{}", entry.file_name().to_string_lossy());
        let kind = entry.file_type().map_err(failed)?;
        if kind.is_file() {
            found.push(path);
        } else if kind.is_dir() && entry.file_name() != "target" {
            files(base, &path, found)?;
        }
    }
    Ok(())
}

/// The checksum of the sorted `sha256sum` lines, which is how stage 71 identifies its source.
fn source_hash(
    base: &Path,
    directories: &[&str],
    compiled: fn(&str, Vec<u8>) -> Option<Vec<u8>>,
) -> Result<String, String> {
    let mut found = Vec::new();
    for directory in directories {
        files(base, directory, &mut found)?;
    }
    found.sort();
    let mut hash = Sha256::new();
    for path in found {
        let data = std::fs::read(base.join(&path)).map_err(|e| format!("{path}: {e}"))?;
        if let Some(data) = compiled(&path, data) {
            hash.update(format!("{:x}  {path}\n", Sha256::digest(data)));
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

/// What decides the programs. The mios.toml that two of them contain does not: it is only the
/// fallback below the installed one.
pub(crate) fn native_source(root: &Path) -> Result<String, String> {
    source_hash(root, &["src/mios-rs", "tools/native"], |path, data| {
        let tests = ["/tests/", "/examples/", "/tests.rs"];
        if tests.iter().any(|name| path.contains(name)) || path.ends_with(".md") {
            return None;
        }
        Some(match String::from_utf8(data) {
            Ok(text) if path.ends_with(".rs") => without_test_modules(&text).into(),
            Ok(text) => text.into(),
            Err(binary) => binary.into_bytes(),
        })
    })
}

/// Formatted Rust source without the test modules written in it, which end at the first closing
/// brace with the indent of their `#[cfg(test)]`. Whatever is not recognised stays.
fn without_test_modules(source: &str) -> String {
    let mut kept = String::new();
    let mut lines = source.lines();
    while let Some(line) = lines.next() {
        let gate = line.trim_start();
        if gate.starts_with("#[cfg(test)]") || gate.starts_with("#[cfg(all(test,") {
            let end = format!("{}}}", &line[..line.len() - gate.len()]);
            let mut rest = lines.clone();
            let item = rest.find(|l| !l.trim_start().starts_with(['#', '/']));
            if item.is_some_and(|l| l.contains("mod ") && l.ends_with('{'))
                && rest.any(|l| l == end)
            {
                lines = rest;
                continue;
            }
        }
        kept.push_str(line);
        kept.push('\n');
    }
    kept
}

/// Whether the native RDP server below `prefix` is what stage 71 built from this source; true when
/// there is none.
pub fn rdp_matches(root: &Path, prefix: &Path) -> Result<bool, String> {
    let programs = prefix.join("usr").join(RDP_PROGRAMS);
    let Ok(build) = std::fs::read(programs.join("build.json")) else {
        return Ok(true);
    };
    let build: serde_json::Value = serde_json::from_slice(&build).map_err(|e| e.to_string())?;
    let source = source_hash(&root.join(RDP_SOURCE), &["."], |path, data| {
        (path.ends_with(".rs") || path.ends_with(".toml")).then_some(data)
    })?;
    let intact = |(name, hash): (&String, &serde_json::Value)| {
        sha256(&programs.join(name)).is_ok_and(|found| *hash == found.as_str())
    };
    let mut built = build["binaries"].as_object().into_iter().flatten();
    Ok(build["source_sha256"] == source.as_str() && built.all(intact))
}

fn read_record(prefix: &Path) -> Result<Record, String> {
    let path = prefix.join(RECORD);
    let data = std::fs::read(&path)
        .map_err(|e| format!("no finished native build: {}: {e}", path.display()))?;
    serde_json::from_slice(&data).map_err(|e| format!("{}: {e}", path.display()))
}

fn write_record(prefix: &Path, record: &Record) -> Result<(), String> {
    let path = prefix.join(RECORD);
    std::fs::create_dir_all(path.parent().expect("the record has a directory"))
        .and_then(|()| std::fs::write(&path, format!("{}\n", serde_json::json!(record))))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Called by the build once every program in the catalog is installed below `prefix`. `source` is
/// what the source was before the first program was compiled.
pub(crate) fn finish_build(
    root: &Path,
    prefix: &Path,
    source: String,
    programs: &[String],
    trust: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    trust()?;
    if native_source(root)? != source {
        return Err("the source changed while it was compiled: build it again".into());
    }
    let programs = programs
        .iter()
        .map(|path| Ok((path.clone(), sha256(&prefix.join(path))?)))
        .collect::<Result<_, String>>()?;
    let record = Record {
        source_sha256: source,
        programs,
    };
    write_record(prefix, &record)
}

/// The programs among `paths` that are not the recorded ones. Links were checked with the layout.
fn replaced_programs(prefix: &Path, paths: &[String], record: &Record) -> Vec<String> {
    let program = |path: &String| format!("usr/{}", path.trim_start_matches("./"));
    paths
        .iter()
        .map(program)
        .filter(|path| !prefix.join(path).is_symlink())
        .filter(|path| sha256(&prefix.join(path)).ok().as_ref() != record.programs.get(path))
        .map(|path| format!("/{path} is not the program that was built"))
        .collect()
}

/// What differs between the catalog's programs and links below `prefix` and this source.
pub fn outdated(root: &Path, prefix: &Path, arch: &str) -> Result<Vec<String>, String> {
    let record = match read_record(prefix) {
        Ok(record) => record,
        Err(error) => return Ok(vec![error]),
    };
    let mut found = match overlay_paths(root, prefix, arch) {
        Ok(paths) => replaced_programs(prefix, &paths, &record),
        Err(error) => vec![error],
    };
    if record.source_sha256 != native_source(root)? {
        found.push("the installed programs were built from other source".into());
    }
    Ok(found)
}

/// Refuse a build that anyone but root or the owner of the destination can change: root would
/// install and trust whatever they put there after the checks.
#[cfg(unix)]
fn refuse_shared(staged: &Path, prefix: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    fn check(path: &Path, owner: u32, parent: bool) -> Result<(), String> {
        let failed = |e| format!("{}: {e}", path.display());
        let meta = std::fs::symlink_metadata(path).map_err(failed)?;
        let writable = !meta.is_symlink() && meta.mode() & 0o022 != 0;
        // In a sticky directory such as /var/tmp nobody can replace what belongs to somebody else.
        if (writable && !(parent && meta.mode() & 0o1000 != 0)) || ![0, owner].contains(&meta.uid())
        {
            return Err(format!("{}: others can change it", path.display()));
        }
        if meta.is_dir() && !parent {
            for entry in std::fs::read_dir(path).map_err(failed)? {
                check(&entry.map_err(failed)?.path(), owner, false)?;
            }
        }
        Ok(())
    }
    let owner = prefix
        .metadata()
        .map_err(|e| format!("{}: {e}", prefix.display()))?
        .uid();
    let staged = staged
        .canonicalize()
        .map_err(|e| format!("{}: {e}", staged.display()))?;
    for parent in staged.ancestors().skip(1) {
        check(parent, owner, true)?;
    }
    check(&staged, owner, false)
}

/// Replace one installed file or link atomically, unless it is already the same.
#[cfg(unix)]
fn replace(from: &Path, to: &Path) -> Result<bool, String> {
    let link = std::fs::read_link(from).ok();
    if link == std::fs::read_link(to).ok()
        && (link.is_some() || std::fs::read(from).ok() == std::fs::read(to).ok())
    {
        return Ok(false);
    }
    let name = to.file_name().ok_or("an installed path has no name")?;
    let new = to.with_file_name(format!(".{}.new", name.to_string_lossy()));
    (|| {
        std::fs::create_dir_all(to.parent().expect("an installed file has a directory"))?;
        if std::fs::symlink_metadata(&new).is_ok() {
            std::fs::remove_file(&new)?;
        }
        match &link {
            Some(target) => std::os::unix::fs::symlink(target, &new)?,
            None => {
                std::fs::copy(from, &new)?;
                std::fs::File::open(&new)?.sync_all()?;
            }
        }
        std::fs::rename(&new, to)
    })()
    .map_err(|e: std::io::Error| format!("install {}: {e}", to.display()))?;
    Ok(true)
}

/// Install the build in `staged`. Nothing is replaced unless all of it was built from this source,
/// and it counts as installed only once `trust` has let the system run the new programs.
#[cfg(unix)]
pub fn install(
    root: &Path,
    staged: &Path,
    prefix: &Path,
    arch: &str,
    trust: impl FnOnce() -> Result<(), String>,
) -> Result<usize, String> {
    refuse_shared(staged, prefix)?;
    let record = read_record(staged)?;
    if record.source_sha256 != native_source(root)? || !rdp_matches(root, staged)? {
        return Err(format!(
            "{} was not built from the source in {}",
            staged.display(),
            root.display()
        ));
    }
    let mut paths = overlay_paths(root, staged, arch)?;
    if let Some(damaged) = replaced_programs(staged, &paths, &record).pop() {
        return Err(format!("{}: {damaged}", staged.display()));
    }
    if staged.join("usr").join(RDP_PROGRAMS).is_dir() {
        files(&staged.join("usr"), RDP_PROGRAMS, &mut paths)?;
    }
    let mut replaced = 0;
    for path in &paths {
        let path = Path::new("usr").join(path);
        replaced += usize::from(replace(&staged.join(&path), &prefix.join(&path))?);
    }
    trust()?;
    write_record(prefix, &record)?;
    Ok(replaced)
}

#[cfg(not(unix))]
pub fn install(
    _: &Path,
    _: &Path,
    _: &Path,
    _: &str,
    _: impl FnOnce() -> Result<(), String>,
) -> Result<usize, String> {
    Err("Linux programs are installed on Linux".into())
}

/// Services still running a program this catalog replaced: unit, process, and the user of a session.
pub fn outdated_services(prefix: &Path, proc: &Path) -> Vec<(String, String, Option<u32>)> {
    let programs = read_record(prefix).map_or_else(|_| BTreeMap::new(), |r| r.programs);
    let mut found = Vec::new();
    for process in std::fs::read_dir(proc).into_iter().flatten().flatten() {
        let running = std::fs::read_link(process.path().join("exe")).unwrap_or_default();
        let replaced = running.to_str().and_then(|p| p.strip_suffix(" (deleted)"));
        let cgroup = std::fs::read_to_string(process.path().join("cgroup")).unwrap_or_default();
        let unit = cgroup.trim().rsplit('/').next().unwrap_or_default();
        if replaced.is_some_and(|p| programs.contains_key(p.trim_start_matches('/')))
            && unit.ends_with(".service")
        {
            let user = cgroup
                .split_once("/user@")
                .and_then(|(_, rest)| rest.split_once(".service/"))
                .and_then(|(uid, _)| uid.parse().ok());
            let pid = process.file_name().to_string_lossy().into_owned();
            found.push((unit.to_owned(), pid, user));
        }
    }
    found
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

    const ARCH: &str = "x86_64";

    fn install(root: &Path, staged: &Path, live: &Path) -> Result<usize, String> {
        super::install(root, staged, live, ARCH, || Ok(()))
    }

    fn outdated(root: &Path, live: &Path) -> Result<Vec<String>, String> {
        super::outdated(root, live, ARCH)
    }

    fn put(path: &Path, data: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A source tree, and a finished build of its whole catalog.
    fn fixture() -> (tempfile::TempDir, tempfile::TempDir) {
        let (root, staged) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        put(
            &root.path().join("usr/share/mios/mios.toml"),
            include_bytes!("../../../../usr/share/mios/mios.toml"),
        );
        put(&root.path().join("src/mios-rs/a/main.rs"), b"fn main() {}");
        put(&root.path().join("tools/native/b.rs"), b"");
        put(&root.path().join(RDP_SOURCE).join("main.rs"), b"");
        let config = crate::resolved_native_config(root.path()).unwrap();
        let mut programs = Vec::new();
        for category in config.categories.values() {
            for binary in &category.binaries {
                if !crate::supports_platform(&config, binary, "linux") {
                    continue;
                }
                let program = format!("{}/{binary}", category.install_dir);
                let at = |path: &str| staged.path().join(path.trim_start_matches('/'));
                put(&at(&program), &crate::native_catalog_tests::static_pie());
                let mut directories = category.compat_dirs.clone();
                directories.extend(category.expose_bin.then(|| "/usr/bin".to_owned()));
                for name in std::iter::once(binary.clone())
                    .chain(crate::alias_names(&config, binary, "linux"))
                {
                    for directory in directories.iter().chain([&category.install_dir]) {
                        let link = at(&format!("{directory}/{name}"));
                        if !link.exists() && std::fs::read_link(&link).is_err() {
                            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
                            symlink(&program, link).unwrap();
                        }
                    }
                }
                programs.push(program.trim_start_matches('/').to_owned());
            }
        }
        let source = native_source(root.path()).unwrap();
        finish_build(root.path(), staged.path(), source, &programs, || Ok(())).unwrap();
        (root, staged)
    }

    /// Compiles nothing: every tool call of the real build is answered from a fixture toolchain.
    #[test]
    fn a_build_records_what_another_machine_needs_to_install_it() {
        // The build finds rustup on PATH, so this test runs itself again in a process of its own.
        const TOOLS: &str = "MIOS_TEST_FIXTURE_TOOLCHAIN";
        let Some(tools) = std::env::var_os(TOOLS) else {
            return build_with_fixture_toolchain(TOOLS);
        };
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let at = |path: &str| Path::new(&tools).join(path);
        let (staged, live) = (at("staged"), at("live"));
        std::fs::create_dir(&live).unwrap();
        crate::native_build::build_linux(&root, &at("out"), &staged, ARCH, || Ok(())).unwrap();
        assert_eq!(outdated(&root, &staged).unwrap(), [""; 0]);
        assert!(install(&root, &staged, &live).unwrap() > 0);
    }

    fn build_with_fixture_toolchain(variable: &str) {
        let tools = tempfile::tempdir().unwrap();
        let at = |path: &str| tools.path().join(path);
        put(&at("program"), &crate::native_catalog_tests::static_pie());
        put(&at("lib/rustlib/fixture/bin/rust-lld"), b"");
        put(&at("libstd-fixture"), b"");
        let rustup = r#"#!/bin/bash
[[ "$1" == run ]] || exit 0
case "$*" in
    *-vV) echo "host: fixture" ;;
    *--print*) echo TOOLS ;;
    *" build "*)
        while (($#)); do
            case "$1" in --bin) bin="$2" ;; --target-dir) out="$2" ;; esac
            shift
        done
        mkdir -p "$out/x86_64-unknown-linux-musl/release"
        cp TOOLS/program "$out/x86_64-unknown-linux-musl/release/$bin" ;;
esac
"#;
        let rustup = rustup.replace("TOOLS", &tools.path().to_string_lossy());
        put(&at("bin/rustup"), rustup.as_bytes());
        let path = std::env::var("PATH").unwrap();
        let test = "linux_install::tests::a_build_records_what_another_machine_needs_to_install_it";
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .env("PATH", format!("{}:{path}", at("bin").display()))
            .env(variable, tools.path())
            .output()
            .unwrap();
        let shown = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            output.status.success() && shown.contains("1 passed"),
            "{shown}"
        );
    }

    #[test]
    fn a_finished_build_replaces_only_what_changed() {
        let (root, staged) = fixture();
        let live = tempfile::tempdir().unwrap();
        let (root, staged, live) = (root.path(), staged.path(), live.path());
        put(&live.join("usr/bin/miosd"), b"old");
        put(
            &live.join("usr/libexec/mios/miosd"),
            b"a stale copy that hides the new program",
        );
        put(
            &live.join("usr/bin/mios-gen"),
            &crate::native_catalog_tests::static_pie(),
        );
        let unchanged = std::fs::metadata(live.join("usr/bin/mios-gen"))
            .unwrap()
            .ino();
        assert!(!outdated(root, live).unwrap().is_empty());

        install(root, staged, live).unwrap();
        assert_eq!(outdated(root, live).unwrap(), [""; 0]);
        assert_eq!(
            std::fs::read_link(live.join("usr/libexec/mios/miosd")).unwrap(),
            Path::new("/usr/bin/miosd")
        );
        let kept = std::fs::metadata(live.join("usr/bin/mios-gen"))
            .unwrap()
            .ino();
        assert_eq!(kept, unchanged);
        assert_eq!(install(root, staged, live).unwrap(), 0);

        put(&live.join("usr/bin/mios-gen"), b"somebody's candidate");
        assert_eq!(outdated(root, live).unwrap().len(), 1);
    }

    #[test]
    fn programs_are_outdated_when_what_they_are_built_from_changed() {
        let (root, staged) = fixture();
        let (root, staged) = (root.path(), staged.path());
        let source = root.join("src/mios-rs/a/main.rs");
        for same in [
            "fn main() {}\n#[cfg(test)]\n// Why.\n#[allow(dead_code)]\nmod tests {\n    fn a() {}\n}\n",
            "fn main() {}\n#[cfg(all(test, unix))]\nmod tests {\n    fn b() {}\n}\n",
        ] {
            put(&source, same.as_bytes());
            put(&root.join("tools/native/b/tests/b.rs"), same.as_bytes());
            assert_eq!(outdated(root, staged).unwrap(), [""; 0], "{same}");
        }
        for changed in [
            "fn main() { }\n",
            "fn main() {}\n#[cfg(test)]\nmod tests {\n}\nfn b() {}\n",
            "fn main() {}\n#[cfg(not(test))]\nmod b {\n}\n",
            "fn main() {}\n#[cfg(test)]\nuse b::{\n};\nmod b {\n}\n",
        ] {
            put(&source, changed.as_bytes());
            assert_eq!(outdated(root, staged).unwrap().len(), 1, "{changed}");
        }
        // The source changed while it was compiled: what it became is not what was built.
        let before = native_source(root).unwrap();
        put(&source, b"fn main() {}\n");
        assert!(finish_build(root, staged, before, &[], || Ok(())).is_err());
        assert_eq!(outdated(root, staged).unwrap(), [""; 0]);
    }

    #[test]
    fn programs_are_outdated_when_the_catalog_or_its_links_changed() {
        let (root, staged) = fixture();
        let (root, staged) = (root.path(), staged.path());
        let catalog = root.join("usr/share/mios/mios.toml");
        let current = std::fs::read_to_string(&catalog).unwrap();
        for (from, to) in [
            ("aliases.mios-build-tail]", "aliases.mios-build-end]"),
            (
                "\"mios-ssh-ca\", \"mios-open-terminal-shell\"]\ninstall_dir = \"/usr/libexec/mios\"",
                "\"mios-ssh-ca\", \"mios-open-terminal-shell\"]\ninstall_dir = \"/usr/bin\"",
            ),
        ] {
            assert!(current.contains(from));
            put(&catalog, current.replace(from, to).as_bytes());
            assert_eq!(outdated(root, staged).unwrap().len(), 1, "{to}");
        }
        put(&catalog, current.as_bytes());
        assert_eq!(outdated(root, staged).unwrap(), [""; 0]);
        let link = staged.join("usr/libexec/mios/miosd");
        std::fs::remove_file(&link).unwrap();
        put(&link, b"a stale copy that hides the new program");
        assert_eq!(outdated(root, staged).unwrap().len(), 1);
    }

    #[test]
    fn programs_the_system_does_not_trust_yet_are_not_installed() {
        let (root, staged) = fixture();
        let live = tempfile::tempdir().unwrap();
        let (root, staged, live) = (root.path(), staged.path(), live.path());
        let refused = super::install(root, staged, live, ARCH, || Err("no trust".into()));
        assert_eq!(refused.unwrap_err(), "no trust");
        assert!(!outdated(root, live).unwrap().is_empty());
        assert_eq!(install(root, staged, live).unwrap(), 0);
        assert_eq!(outdated(root, live).unwrap(), [""; 0]);
    }

    #[test]
    fn a_damaged_unfinished_or_foreign_build_replaces_nothing() {
        let (root, staged) = fixture();
        let live = tempfile::tempdir().unwrap();
        let refused = || {
            let error = install(root.path(), staged.path(), live.path()).unwrap_err();
            assert_eq!(std::fs::read_dir(live.path()).unwrap().count(), 0);
            error
        };
        let program = staged.path().join("usr/bin/miosd");
        let good = std::fs::read(&program).unwrap();
        put(&program, &[&good[..], b"more"].concat());
        assert!(refused().contains("miosd is not the program that was built"));
        put(&program, &good);
        for (path, mode) in [("usr/bin", 0o1777), ("usr/bin/miosd", 0o775), ("", 0o757)] {
            let path = staged.path().join(path);
            let set = |mode| {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap()
            };
            set(mode);
            assert!(refused().contains("others can change it"));
            set(0o755);
        }
        put(&root.path().join("src/mios-rs/a/main.rs"), b"fn main() { }");
        assert!(refused().contains("not built from the source"));
        std::fs::remove_file(staged.path().join(RECORD)).unwrap();
        assert!(refused().contains("no finished native build"));
    }

    #[test]
    fn the_rdp_server_is_installed_and_identified_as_stage_71_records_it() {
        let (root, staged) = fixture();
        let live = tempfile::tempdir().unwrap();
        let (root, staged, live) = (root.path(), staged.path(), live.path());
        let source = root.join(RDP_SOURCE);
        put(&source.join("crates/A.toml"), b"");
        put(&source.join("crates/a.rs"), b"");
        put(&source.join("target/debug/built.rs"), b"");
        // The stage's own line, so the two cannot drift apart.
        let stage = include_str!("../../../../automation/71-bake-rdp-server.sh");
        let line = stage.lines().find(|l| l.starts_with("SRC_HASH=")).unwrap();
        let output = std::process::Command::new("bash")
            .args(["-c", &format!("{line}; printf %s \"$SRC_HASH\"")])
            .env("SRC", &source)
            .env("LC_ALL", "en_US.UTF-8")
            .output()
            .unwrap();
        let hash = String::from_utf8(output.stdout).unwrap();
        let programs = staged.join("usr").join(RDP_PROGRAMS);
        let server = format!("{:x}", Sha256::digest(b"server"));
        let build =
            serde_json::json!({"source_sha256": hash, "binaries": {"mios-rdp-server": server}});
        put(&programs.join("build.json"), build.to_string().as_bytes());
        put(&programs.join("mios-rdp-server"), b"half a ser");
        assert!(install(root, staged, live).is_err());
        put(&programs.join("mios-rdp-server"), b"server");
        install(root, staged, live).unwrap();
        let installed = live.join("usr").join(RDP_PROGRAMS).join("mios-rdp-server");
        assert!(installed.exists());
        assert!(rdp_matches(root, live).unwrap());
        put(&source.join("crates/a.rs"), b"// changed");
        assert!(!rdp_matches(root, live).unwrap());
        // Its own stage builds it: the catalog stage has nothing to compile.
        assert_eq!(outdated(root, live).unwrap(), [""; 0]);
    }

    #[test]
    fn only_services_running_a_replaced_catalog_program_are_outdated() {
        let (_, staged) = fixture();
        let proc = tempfile::tempdir().unwrap();
        for (pid, exe, cgroup) in [
            (
                "11",
                "/usr/libexec/mios/mios-node (deleted)",
                "/system.slice/mios-node.service",
            ),
            ("12", "/usr/bin/miosd", "/system.slice/current.service"),
            (
                "13",
                "/usr/sbin/sshd (deleted)",
                "/system.slice/sshd.service",
            ),
            (
                "14",
                "/usr/bin/miosd (deleted)",
                "/user.slice/user-0.slice/session-3.scope",
            ),
            (
                "15",
                "/usr/bin/miosd (deleted)",
                "/user.slice/user-1000.slice/user@1000.service/app.slice/mios-appmenu.service",
            ),
        ] {
            let process = proc.path().join(pid);
            put(&process.join("cgroup"), format!("0::{cgroup}\n").as_bytes());
            symlink(exe, process.join("exe")).unwrap();
        }
        let mut found = outdated_services(staged.path(), proc.path());
        found.sort();
        assert_eq!(
            found,
            [
                (
                    "mios-appmenu.service".to_owned(),
                    "15".to_owned(),
                    Some(1000)
                ),
                ("mios-node.service".to_owned(), "11".to_owned(), None),
            ]
        );
    }
}
