// AI-hint: Install pinned vendor release binaries ([agent_cli.native_assets]) and give each launch a writable copy of the embedded runtime.
// AI-related: tools/native/mios-agent-relay/src/front/install.rs, usr/share/mios/mios.toml, usr/libexec/mios/mios-dev-agents
use super::common::*;
use super::install::*;
use crate::obj;
use mios_runtime::support::{self, Json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env::consts::ARCH,
    fs::{self, File, FileTimes},
    io::ErrorKind,
    os::unix::{
        ffi::OsStrExt,
        fs::{symlink, MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The release whose payload unpacks a runtime of its own at first start.
const GROK: &str = "grok";
const RUNTIME_ENV: &str = "GROK_AGENT_HOST_RUNTIME_DIR";
/// `os.defpath`
const PLAIN_PATH: &str = "/bin:/usr/bin";

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
fn is_link(path: &Path) -> bool {
    path.is_symlink()
}
/// `path.is_file()` that is no link itself.
fn plain_file(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|info| info.is_file())
}
fn children(path: &Path) -> Res<Vec<PathBuf>> {
    near(path, fs::read_dir(path))?
        .map(|entry| Ok(near(path, entry)?.path()))
        .collect()
}
/// Everything below ROOT, never through a link, a directory before what it holds.
fn tree(root: &Path) -> Res<Vec<PathBuf>> {
    let (mut found, mut open) = (Vec::new(), vec![root.to_owned()]);
    while let Some(directory) = open.pop() {
        for path in children(&directory)? {
            if path.is_dir() && !is_link(&path) {
                open.push(path.clone());
            }
            found.push(path);
        }
    }
    Ok(found)
}
fn mtime_ns(path: &Path) -> Res<i128> {
    let info = near(path, path.symlink_metadata())?;
    Ok(i128::from(info.mtime()) * 1_000_000_000 + i128::from(info.mtime_nsec()))
}

/// The regular file NAME below ROOT, reached without a link on the way.
fn receipt_path(root: &Path, name: &str) -> Res<PathBuf> {
    let parts = name.split('/');
    if name.is_empty() || parts.clone().any(|part| matches!(part, "" | "." | "..")) {
        return fail("Grok runtime receipt has an invalid path");
    }
    let mut path = root.to_owned();
    for part in parts {
        path.push(part);
        if is_link(&path) {
            return fail("Grok runtime receipt path traverses a symlink");
        }
    }
    if is_link(root) {
        return fail("Grok runtime receipt path traverses a symlink");
    }
    if !path.is_file() {
        return fail("Grok runtime receipt path is not a contained regular file");
    }
    Ok(path)
}

/// Bring the vendor's nanosecond receipt to whole seconds, which is all an OCI or tar layer keeps.
///
/// The receipt and SHA256SUMS must first name the same files with their exact bytes, sizes and times:
/// nothing is touched until all of them hold.
fn normalize_receipt(root: &Path) -> Res<()> {
    let (marker, sums) = (root.join(".unpacked"), root.join("SHA256SUMS"));
    if !plain_file(&marker) || !plain_file(&sums) {
        return fail("Grok runtime has no regular vendor receipt or checksums");
    }
    let mut checksums = BTreeMap::new();
    for line in near(&sums, fs::read_to_string(&sums))?.lines() {
        let row = line.split_once("  ./").filter(|row| is_hex(row.0));
        let fresh = row.is_some_and(|(digest, name)| {
            checksums
                .insert(name.to_owned(), digest.to_owned())
                .is_none()
        });
        if !fresh {
            return fail("Grok runtime has a malformed or duplicate checksum");
        }
    }
    let mut records = Vec::new();
    let mut seen = BTreeSet::new();
    let text = near(&marker, fs::read_to_string(&marker))?;
    for line in text.lines() {
        let mut fields = line.splitn(3, ' ');
        let mut number = || {
            fields
                .next()
                .filter(|field| matches(r"[0-9]+", field))?
                .parse::<u64>()
                .ok()
        };
        let (Some(size), Some(time), Some(name)) = (number(), number(), fields.next()) else {
            return fail("Grok runtime has a malformed unpack receipt");
        };
        let Some(digest) = checksums.get(name).filter(|_| seen.insert(name)) else {
            return fail("Grok runtime receipt does not match vendor checksums");
        };
        let path = receipt_path(root, name)?;
        let info = near(&path, path.metadata())?;
        let accessed = near(&path, info.accessed())?;
        if info.len() != size || mtime_ns(&path)? != i128::from(time) || sha256(&path)? != *digest {
            return fail("Grok runtime receipt or checksum does not match extracted bytes");
        }
        records.push((path, accessed, size, time / 1_000_000_000, name));
    }
    if records.is_empty() || seen.len() != checksums.len() {
        return fail("Grok runtime receipt and checksum sets differ");
    }
    let mut receipt = String::new();
    for (path, accessed, size, seconds, name) in &records {
        let modified = UNIX_EPOCH + Duration::from_secs(*seconds);
        set_times(path, *accessed, modified)?;
        if mtime_ns(path)? != i128::from(*seconds) * 1_000_000_000 {
            return fail("Grok runtime cannot preserve normalized vendor timestamps");
        }
        receipt += &format!("{size} {seconds}000000000 {name}\n");
    }
    near(&marker, fs::write(&marker, receipt))
}
fn set_times(path: &Path, accessed: SystemTime, modified: SystemTime) -> Res<()> {
    let times = FileTimes::new()
        .set_accessed(accessed)
        .set_modified(modified);
    near(
        path,
        File::open(path).and_then(|file| file.set_times(times)),
    )
}

/// Unpack the pinned program's embedded runtime into CONTENT, without any account state.
///
/// Its normal start unpacks the runtime before it asks for a sign-in, and a fresh private home holds
/// none, so no provider task can run here.
fn prepare_runtime(program: &Path, content: &Path, stage: &Path) -> Res<()> {
    let (home, runtime) = (stage.join("grok-isolated-home"), content.join("runtime"));
    near(&home, fs::create_dir(&home))?;
    near(&runtime, fs::create_dir(&runtime))?;
    let mut start = Command::new(program);
    start
        .args(["--no-auto-update", "-p"])
        .arg("MiOS offline runtime initialization: do not execute tools.")
        .env_clear()
        .env("HOME", &home)
        .env("GROK_HOME", home.join(".grok"))
        .env("PATH", PLAIN_PATH)
        .env("GROK_DISABLE_AUTOUPDATER", "1")
        .env(RUNTIME_ENV, &runtime);
    let done = capture(start, None, Duration::from_secs(90))?;
    if done.code == 0 || !text(&done.stderr).contains("Not signed in") {
        return fail("Grok embedded runtime did not reach the expected unauthenticated gate");
    }
    let mut entries = children(&runtime)?;
    let is_root = |path: &PathBuf| path.is_dir() && !is_link(path) && is_hex(&file_name(path));
    let roots: Vec<PathBuf> = entries
        .iter()
        .filter(|path| is_root(path))
        .cloned()
        .collect();
    let [root] = &roots[..] else {
        return fail("Grok embedded runtime does not have one digest root");
    };
    let node = root.join("node/bin/node");
    if !plain_file(&node) || !plain_file(&root.join(".unpacked")) || !executable(&node) {
        return fail("Grok embedded runtime missing the vetted node or unpack marker");
    }
    normalize_receipt(root)?;
    // Per-start host markers belong only to this disposable start.
    let digest = file_name(root);
    entries.retain(|path| path != root && file_name(path) != format!(".lock-{digest}"));
    for path in entries {
        if !file_name(&path).starts_with(&format!(".host-{digest}@")) || !plain_file(&path) {
            return fail("Grok embedded runtime has an unexpected root entry");
        }
        near(&path, fs::remove_file(&path))?;
    }
    let manifest = protect(root)?;
    for path in [root, &runtime] {
        set_mode(path, 0o755)?;
    }
    let path = content.join("official-runtime-manifest.tsv");
    near(&path, fs::write(&path, manifest))
}

/// Make everything below ROOT read-only and list it, one tab-separated row for each entry.
fn protect(root: &Path) -> Res<String> {
    let mut paths = tree(root)?;
    paths.sort();
    if paths.len() < 100 {
        return fail("Grok embedded runtime manifest unexpectedly small");
    }
    let inside = realpath(root)?;
    let mut rows = String::new();
    for path in paths {
        let info = near(&path, path.symlink_metadata())?;
        let fields = if info.is_symlink() {
            if !realpath(&path)?.starts_with(&inside) {
                return fail("Grok embedded runtime symlink escapes digest root");
            }
            format!("link\t{}", near(&path, fs::read_link(&path))?.display())
        } else if info.is_file() {
            let runs = info.mode() & 0o111 != 0;
            let digest = sha256(&path)?;
            set_mode(&path, if runs { 0o555 } else { 0o444 })?;
            let runs = if runs { "True" } else { "False" };
            format!("file\t{}\t{digest}\t{runs}", info.len())
        } else if info.is_dir() {
            set_mode(&path, 0o755)?;
            "dir".into()
        } else {
            return fail("Grok embedded runtime contains an unsupported entry");
        };
        let name = path.strip_prefix(root).unwrap_or(&path).display();
        rows += &format!("{name}\t{fields}\n");
    }
    Ok(rows)
}

/// Install one pinned vendor payload; no remote installer runs and no user state is read.
pub fn install_release(cfg: &Json, name: &str) -> Res<()> {
    let release = need(cfg, &format!("native_assets.{name}"))?;
    let version = word(release, "version")?;
    if !matches("[A-Za-z0-9.-]+", version) {
        return fail("Invalid native CLI release version");
    }
    let Some(asset @ Json::Dict(_)) = release.get(ARCH) else {
        return fail(format!("{name}: no pinned asset for this architecture"));
    };
    let digest = word(asset, "sha256")?;
    let native = Path::new(word(cfg, "linux_prefix")?).join("native");
    near(&native, fs::create_dir_all(&native))?;
    let destination = native.join(format!("{name}-{version}"));
    let program = destination.join(name);
    let receipt = obj! { "version" => version, "sha256" => digest };
    if destination.exists() {
        let known = json_file(&destination.join(".mios-release.json"));
        if !executable(&program) || known.ok() != Some(receipt) {
            return fail(format!(
                "{name}: existing payload has missing or different provenance"
            ));
        }
    } else {
        let temporary = scratch_in(&native, &format!(".{name}-"))?;
        let stage = temporary.path();
        let (payload, mut content) = (stage.join("asset"), stage.join("content"));
        download_agent_asset(word(asset, "url")?, digest, &payload)?;
        match word(release, "format")? {
            "binary" => {
                near(&content, fs::create_dir(&content))?;
                let program = content.join(name);
                near(&program, fs::rename(&payload, &program))?;
            }
            "tar.gz" => {
                extract_all(&payload, &content)?;
                // The vendor's archive has one dist-package root, which its own installer strips.
                let rows = children(&content)?;
                content = match &rows[..] {
                    [only] if only.is_dir() && !is_link(only) => only.clone(),
                    _ => PathBuf::new(),
                };
                if file_name(&content) != "dist-package" {
                    return fail(format!("{name}: unexpected vendor archive root"));
                }
            }
            _ => return fail(format!("{name}: unknown native asset format")),
        }
        let candidate = content.join(name);
        if !plain_file(&candidate) {
            return fail(format!("{name}: unexpected vendor asset layout"));
        }
        set_mode(&candidate, 0o755)?;
        let home = stage.join("home");
        near(&home, fs::create_dir(&home))?;
        let mut probe = Command::new(&candidate);
        probe
            .arg("--version")
            .env_clear()
            .env("HOME", &home)
            .env("PATH", PLAIN_PATH)
            .env("GROK_HOME", home.join(".grok"));
        let done = capture(probe, None, Duration::from_secs(30))?;
        let said = text(&done.stdout);
        if done.code != 0 || !said.split_whitespace().any(|word| word == version) {
            return fail(format!("{name}: vendor release version probe failed"));
        }
        if name == GROK {
            prepare_runtime(&candidate, &content, stage)?;
        }
        let proof = content.join(".mios-release.json");
        near(&proof, fs::write(&proof, receipt.dumps(false, true) + "\n"))?;
        near(&destination, fs::rename(&content, &destination))?;
    }
    if name == GROK {
        add_missing_runtime(&native, &destination, &program, digest)?;
    }
    let link = native.join(name);
    if link.exists() && !is_link(&link) {
        return fail(format!(
            "{name}: refusing to replace unmanaged native executable"
        ));
    }
    let temporary = native.join(format!(".{name}-{}.link", std::process::id()));
    let placed = symlink(&program, &temporary).and_then(|()| fs::rename(&temporary, &link));
    if placed.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    near(&link, placed)
}

/// An image may carry this exact release without its runtime. The program is checked against its pinned
/// digest again before it runs.
fn add_missing_runtime(native: &Path, at: &Path, program: &Path, digest: &str) -> Res<()> {
    const MANIFEST: &str = "official-runtime-manifest.tsv";
    if !at.join("runtime").is_dir() {
        if sha256(program)? != digest {
            return fail("Grok existing payload checksum mismatch");
        }
        let temporary = scratch_in(native, ".grok-runtime-")?;
        let content = temporary.path().join("content");
        near(&content, fs::create_dir(&content))?;
        prepare_runtime(program, &content, temporary.path())?;
        for name in [MANIFEST, "runtime"] {
            near(&content, fs::rename(content.join(name), at.join(name)))?;
        }
    }
    if !at.join(MANIFEST).is_file() {
        return fail("Grok protected embedded runtime is missing its manifest");
    }
    Ok(())
}

/// `mios agents --ensure-native-releases`: bring the pinned releases of an image that already has its npm
/// tools up to date.
pub fn ensure_releases(cfg: &Json) -> Res<()> {
    // SAFETY: geteuid cannot fail and has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return fail("Native CLI reconciliation needs root");
    }
    super::clients::project_agent_wrappers(Some(&install_releases(cfg)?))
}
/// Install every pinned release; returns CFG with only their rows.
fn install_releases(cfg: &Json) -> Res<Json> {
    let releases = cfg.get("native_assets").map_or(&[][..], JsonExt::rows);
    let pinned = |row: &&Json| releases.iter().any(|(name, _)| name == row.s("name"));
    let rows: Vec<Json> = cfg.list("tools").iter().filter(pinned).cloned().collect();
    if rows.len() != releases.len() || rows.iter().any(|row| row.s("kind") != "native") {
        return fail("Native release assets must match native agent catalog entries");
    }
    for row in &rows {
        install_release(cfg, row.s("name"))?;
    }
    Ok(cfg.clone().with(&obj! { "tools" => rows }))
}

/// npm packages can carry any build host's owner, which rootless Podman cannot unpack: the payload is
/// root's. Links are changed themselves, never what they point to.
pub fn normalize_npm_owner(prefix: &Path) -> Res<()> {
    let npm = prefix.join("npm");
    if is_link(&npm) || is_link(prefix) {
        return fail("Global agent CLI npm prefix must not be a symlink");
    }
    if npm.exists() {
        run(Command::new("chown")
            .args(["-hR", "-P", "--", "0:0"])
            .arg(&npm))?;
    }
    Ok(())
}

/// Whether a program put into PATH can run there; the file access policy blocks some home directories.
fn runs_programs(path: &Path) -> bool {
    if fs::create_dir_all(path).is_err() || !reachable(path) {
        return false;
    }
    let probe = path.join(".mios-exec-probe");
    let written =
        fs::write(&probe, "#!/bin/sh\nexit 0\n").is_ok() && set_mode(&probe, 0o755).is_ok();
    let words = [&*probe.to_string_lossy()];
    let mut ran = false;
    // Another thread's child may hold the new file open for a moment.
    for _ in 0..if written { 20 } else { 0 } {
        match support::run(&words, None, Some(Duration::from_secs(2))) {
            Err(error) if error.kind() == ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(Duration::from_millis(10));
            }
            done => {
                ran = done.is_ok_and(|done| done.code == 0);
                break;
            }
        }
    }
    let _ = fs::remove_file(&probe);
    ran
}
/// Writable and searchable for this process.
fn reachable(path: &Path) -> bool {
    std::ffi::CString::new(path.as_os_str().as_bytes()).is_ok_and(|text| {
        // SAFETY: `text` is a valid C string for the whole call.
        unsafe { libc::access(text.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
    })
}

/// Where this user may both write and run programs: the IDE's agent directory, then ~/.local/share/mios.
/// The file access policy blocks ~/.cache and the runtime directory, so they come last.
fn staging_directory(prefix: Option<&str>) -> Res<PathBuf> {
    let home = home();
    let mut rows: Vec<PathBuf> = Vec::new();
    rows.extend(prefix.map(|prefix| Path::new(prefix).join("grok-host-runtime")));
    rows.push(home.join(".local/share/mios/grok-host-runtime"));
    rows.extend(
        env("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|path| path.is_dir() && reachable(path))
            .map(|path| path.join("mios-grok-runtime")),
    );
    let cache = env("XDG_CACHE_HOME").map_or_else(|| home.join(".cache"), PathBuf::from);
    let last = cache.join("mios/grok-host-runtime");
    rows.push(last.clone());
    match rows.into_iter().find(|path| runs_programs(path)) {
        Some(path) => Ok(path),
        None => {
            let parent = last.parent().unwrap_or(&last);
            near(parent, fs::create_dir_all(parent))?;
            Ok(last)
        }
    }
}

/// A copy keeps the vendor's read-only modes; its user must be able to write it and run its programs.
fn make_usable(root: &Path) -> Res<()> {
    set_mode(root, 0o755)?;
    let mut open = vec![root.to_owned()];
    while let Some(directory) = open.pop() {
        for path in children(&directory)? {
            let Ok(info) = path.symlink_metadata() else {
                continue;
            };
            if info.is_dir() {
                set_mode(&path, 0o755)?;
                open.push(path);
            } else if !info.is_symlink() {
                let runs = info.permissions().mode() & 0o111 != 0;
                set_mode(&path, if runs { 0o755 } else { 0o644 })?;
            }
        }
    }
    Ok(())
}

/// Before NAME starts: copy the read-only runtime in the image to a directory it can write its host
/// markers to, and point the launch there.
pub fn stage_runtime(cfg: &Json, row: &Json) -> Res<Option<PathBuf>> {
    if row.s("name") != GROK {
        return Ok(None);
    }
    let merged = merged()?;
    let ide = support::at(&merged, "ide.agents.prefix").and_then(|v| v.as_str());
    let ide = match ide.filter(|prefix| !prefix.is_empty()) {
        Some(prefix) => {
            let names = exports()?;
            let filled =
                mios_resolver::runtime::expand_refs_with(prefix, |name| names.get(name).cloned());
            Some(filled.map_err(|error| error.to_string())?)
        }
        None => None,
    };
    let staged = stage_from(cfg, row, ide.as_deref())?;
    if let Some(path) = &staged {
        std::env::set_var(RUNTIME_ENV, path);
    }
    Ok(staged)
}
fn stage_from(cfg: &Json, row: &Json, ide: Option<&str>) -> Res<Option<PathBuf>> {
    let linux_prefix = Path::new(word(cfg, "linux_prefix")?);
    let version = word(cfg, &format!("native_assets.{GROK}.version"))?;
    let mut baked = linux_prefix.join(format!("native/{GROK}-{version}/runtime"));
    let declared = row.get("env").map(|env| env.s(RUNTIME_ENV)).unwrap_or("");
    if !declared.is_empty() && Path::new(declared).is_dir() {
        baked = declared.into();
    }
    let prefix = realpath(linux_prefix)?;
    if let Some(current) = env(RUNTIME_ENV).map(PathBuf::from) {
        let real = realpath(&current)?;
        let own = current.is_dir() && real != realpath(&baked)? && !real.starts_with(&prefix);
        if own && runs_programs(&current) {
            make_usable(&current)?;
            return Ok(Some(current));
        }
    }
    if !baked.is_dir() {
        return Ok(None);
    }
    let staged = staging_directory(ide)?;
    if realpath(&staged)?.starts_with(&prefix) {
        return fail("Grok runtime staging refused a path under [agent_cli].linux_prefix");
    }
    if staged.exists() {
        make_usable(&staged)?;
        near(&staged, fs::remove_dir_all(&staged))?;
    }
    // The program checks its receipt, so the copy keeps every file's time.
    run(Command::new("cp")
        .args(["-dRT", "--preserve=mode,timestamps", "--"])
        .args([&baked, &staged]))?;
    make_usable(&staged)?;
    Ok(Some(staged))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arr;

    /// A vendor program: `--version`, and a first start that unpacks a runtime and asks for a sign-in.
    const VENDOR: &str = r#"#!/bin/sh
MODE=mode
[ "$1" != --version ] || { echo "cli 2.0.25"; exit 0; }
names=$(tr '\0' '\n' < /proc/$$/environ | cut -d= -f1 | sort | tr '\n' ' ')
[ "$names" = "GROK_AGENT_HOST_RUNTIME_DIR GROK_DISABLE_AUTOUPDATER GROK_HOME HOME PATH " ] || { echo "$names" >&2; exit 1; }
id=$(printf 'a%.0s' $(seq 64)); at=$GROK_AGENT_HOST_RUNTIME_DIR; root=$at/$id
mkdir -p "$root/node/bin"; echo node > "$root/node/bin/node"; chmod 755 "$root/node/bin/node"
count=100; [ $MODE != small ] || count=5
for i in $(seq $count); do echo "$i" > "$root/entry-$i"; done
cd "$root"; touch -d '2023-11-14 22:13:20.123456789 UTC' node/bin/node entry-*
find . -type f | sort > ../list
while read -r f; do sha256sum "$f"; done < ../list > ../sums
while read -r f; do echo "$(stat -c %s "$f") 1700000000123456789 ${f#./}"; done < ../list > ../unpacked
rm ../list; mv ../sums SHA256SUMS; mv ../unpacked .unpacked
: > "$at/.lock-$id"; : > "$at/.host-$id@once"
case $MODE in
escape) ln -s /etc/passwd escape ;;
extra) : > "$at/other" ;;
second) mkdir "$at/$(printf 'b%.0s' $(seq 64))" ;;
nonode) chmod 644 node/bin/node ;;
tampered) echo other > entry-1 ;;
signed) exit 0 ;;
esac
ln -s entry-1 inside
echo "Error: Not signed in." >&2; exit 1
"#;

    struct Vendor(PathBuf);
    impl Vendor {
        /// The configuration of a release NAME whose asset runs in MODE.
        fn cfg(&self, name: &str, format: &str, mode: &str) -> Json {
            let made = self.0.join("made");
            let _ = fs::remove_dir_all(&made);
            fs::create_dir_all(&made).unwrap();
            let program = made.join(if format == "binary" { "asset" } else { name });
            fs::write(
                &program,
                VENDOR.replace("MODE=mode", &format!("MODE={mode}")),
            )
            .unwrap();
            let asset = made.join("asset");
            if format == "tar.gz" {
                let root = if mode == "root" {
                    "unexpected"
                } else {
                    "dist-package"
                };
                run(Command::new("tar")
                    .current_dir(&made)
                    .args(["-czf", "asset", "--transform"])
                    .arg(format!("s,^,{root}/,"))
                    .arg(name))
                .unwrap();
            }
            let digest = sha256(&asset).unwrap();
            let url = format!("file://{}", asset.display());
            obj! {
                "linux_prefix" => self.0.join("prefix").display().to_string(),
                "tools" => arr![obj! { "name" => name, "kind" => "native" }],
                "native_assets" => obj! { name => obj! {
                    "version" => "2.0.25", "format" => format,
                    ARCH => obj! { "url" => url, "sha256" => digest },
                } },
            }
        }
        fn native(&self) -> PathBuf {
            self.0.join("prefix/native")
        }
        fn clear(&self) {
            let _ = fs::remove_dir_all(self.0.join("prefix"));
        }
    }
    fn why<T: std::fmt::Debug>(result: Res<T>) -> String {
        result.unwrap_err().to_string()
    }

    /// Runs again in a process of its own: it starts programs it has just written and sets HOME.
    #[test]
    fn releases_are_verified_protected_and_staged() {
        let Some(base) = env("RELEASE_FIXTURE") else {
            let held = tempfile::tempdir().unwrap();
            let base = held.path().canonicalize().unwrap();
            let done = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("front::release::tests::releases_are_verified_protected_and_staged")
                .env("RELEASE_FIXTURE", &base)
                .env("HOME", base.join("home"))
                .env_remove("XDG_RUNTIME_DIR")
                .env_remove("XDG_CACHE_HOME")
                .env_remove(RUNTIME_ENV)
                .output()
                .unwrap();
            let said = text(&done.stdout) + &text(&done.stderr);
            assert!(done.status.success(), "{said}");
            return;
        };
        let vendor = Vendor(base.into());
        payloads(&vendor);
        runtimes(&vendor);
        receipts(&vendor.0);
        staging(&vendor.0);
    }

    fn payloads(vendor: &Vendor) {
        let native = vendor.native();
        for format in ["binary", "tar.gz"] {
            vendor.clear();
            let cfg = vendor.cfg("cli", format, "good");
            install_release(&cfg, "cli").unwrap();
            // What is there already is neither fetched nor started again.
            fs::remove_file(vendor.0.join("made/asset")).unwrap();
            let kept = install_releases(&cfg).unwrap();
            assert_eq!(kept.list("tools").len(), 1);
            let program = native.join("cli-2.0.25/cli");
            assert_eq!(fs::read_link(native.join("cli")).unwrap(), program);
            assert!(fs::read_to_string(&program).unwrap().contains("MODE=good"));
            assert_eq!(children(&native).unwrap().len(), 2, "{format}");
        }
        let missing = "existing payload has missing or different provenance";
        let proof = native.join("cli-2.0.25/.mios-release.json");
        let good = fs::read_to_string(&proof).unwrap();
        let cfg = vendor.cfg("cli", "binary", "good");
        assert_eq!(why(install_release(&cfg, "cli")), format!("cli: {missing}"));
        fs::remove_file(&proof).unwrap();
        assert_eq!(why(install_release(&cfg, "cli")), format!("cli: {missing}"));
        let digest = cfg
            .at("native_assets.cli")
            .unwrap()
            .get(ARCH)
            .unwrap()
            .s("sha256");
        assert!(
            good.starts_with("{\"version\": \"2.0.25\", \"sha256\": \""),
            "{good}"
        );

        let change = |key: &str, value: Json| {
            let mut release = cfg.at("native_assets.cli").unwrap().clone();
            release.put(key, value);
            cfg.clone()
                .with(&obj! { "native_assets" => obj! { "cli" => release } })
        };
        let url = format!("file://{}", vendor.0.join("made/asset").display());
        for (cfg, want) in [
            (
                change("version", "../x".to_json()),
                "Invalid native CLI release version".to_owned(),
            ),
            (
                change("version", "1.0.0".to_json()),
                "cli: vendor release version probe failed".into(),
            ),
            (
                change("format", "zip".to_json()),
                "cli: unknown native asset format".into(),
            ),
            (
                change(ARCH, Json::Null),
                "cli: no pinned asset for this architecture".into(),
            ),
            (
                change(ARCH, obj! { "url" => &url, "sha256" => "0".repeat(64) }),
                format!("Agent asset SHA-256 mismatch: {url}"),
            ),
            (
                change(ARCH, obj! { "url" => &url, "sha256" => &digest[1..] }),
                "SSOT agent asset SHA-256 is missing or invalid".into(),
            ),
        ] {
            vendor.clear();
            assert_eq!(why(install_release(&cfg, "cli")), want);
            assert!(!native.join("cli").exists(), "{want}");
        }
        vendor.clear();
        fs::create_dir_all(&native).unwrap();
        fs::write(native.join("cli"), "own").unwrap();
        assert_eq!(
            why(install_release(&cfg, "cli")),
            "cli: refusing to replace unmanaged native executable"
        );
        vendor.clear();
        let cfg = vendor.cfg("cli", "tar.gz", "root");
        assert_eq!(
            why(install_release(&cfg, "cli")),
            "cli: unexpected vendor archive root"
        );
        assert!(children(&native).unwrap().is_empty());

        // Every pinned release needs its own native row; other rows stay out of the answer.
        let unmatched = "Native release assets must match native agent catalog entries";
        let rows = |rows: Json| cfg.clone().with(&obj! { "tools" => rows });
        assert_eq!(why(install_releases(&rows(arr![]))), unmatched);
        let npm = rows(arr![obj! { "name" => "cli", "kind" => "npm" }]);
        assert_eq!(why(install_releases(&npm)), unmatched);
        let mut none = rows(arr![obj! { "name" => "codex", "kind" => "npm" }]);
        none.put("native_assets", obj! {});
        assert!(install_releases(&none).unwrap().list("tools").is_empty());
    }

    fn runtimes(vendor: &Vendor) {
        for (mode, want) in [
            (
                "escape",
                "Grok embedded runtime symlink escapes digest root",
            ),
            (
                "extra",
                "Grok embedded runtime has an unexpected root entry",
            ),
            (
                "second",
                "Grok embedded runtime does not have one digest root",
            ),
            (
                "nonode",
                "Grok embedded runtime missing the vetted node or unpack marker",
            ),
            ("small", "Grok embedded runtime manifest unexpectedly small"),
            (
                "tampered",
                "Grok runtime receipt or checksum does not match extracted bytes",
            ),
            (
                "signed",
                "Grok embedded runtime did not reach the expected unauthenticated gate",
            ),
        ] {
            vendor.clear();
            let cfg = vendor.cfg(GROK, "binary", mode);
            assert_eq!(why(install_release(&cfg, GROK)), want, "{mode}");
            assert!(children(&vendor.native()).unwrap().is_empty(), "{mode}");
        }
        vendor.clear();
        let cfg = vendor.cfg(GROK, "binary", "good");
        let at = vendor.native().join("grok-2.0.25");
        let (runtime, manifest) = (at.join("runtime"), at.join("official-runtime-manifest.tsv"));
        // The second round finds the release without its runtime, as an older image has it.
        for _ in 0..2 {
            install_release(&cfg, GROK).unwrap();
            assert_eq!(children(&runtime).unwrap().len(), 2);
            let root = runtime.join("a".repeat(64));
            let node = root.join("node/bin/node");
            assert_eq!(node.metadata().unwrap().mode() & 0o777, 0o555);
            assert_eq!(
                root.join("entry-1").metadata().unwrap().mode() & 0o777,
                0o444
            );
            assert_eq!(mtime_ns(&node).unwrap(), 1_700_000_000_000_000_000);
            let rows = fs::read_to_string(&manifest).unwrap();
            let digest = sha256(&node).unwrap();
            for row in [
                format!("node/bin/node\tfile\t5\t{digest}\tTrue"),
                "node/bin\tdir".into(),
                "inside\tlink\tentry-1".into(),
            ] {
                assert!(rows.lines().any(|line| line == row), "{row}\n{rows}");
            }
            assert_eq!(rows.lines().count(), 106);
            let names: Vec<&Path> = rows
                .lines()
                .map(|r| Path::new(r.split('\t').next().unwrap()))
                .collect();
            assert!(names.is_sorted());
            fs::remove_dir_all(&runtime).unwrap();
        }
        fs::create_dir(&runtime).unwrap();
        fs::remove_file(&manifest).unwrap();
        assert_eq!(
            why(install_release(&cfg, GROK)),
            "Grok protected embedded runtime is missing its manifest"
        );
        fs::remove_dir(&runtime).unwrap();
        fs::write(at.join(GROK), "#!/bin/sh\n").unwrap();
        assert_eq!(
            why(install_release(&cfg, GROK)),
            "Grok existing payload checksum mismatch"
        );
    }

    fn receipts(base: &Path) {
        let root = base.join("receipt");
        fs::create_dir(&root).unwrap();
        let (file, outside) = (root.join("node"), base.join("outside"));
        let odd = UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789);
        for path in [&file, &outside] {
            fs::write(path, "vendor").unwrap();
            set_times(path, odd, odd).unwrap();
        }
        symlink(&outside, root.join("link")).unwrap();
        let digest = sha256(&file).unwrap();
        let write = |sums: &str, receipt: &str| {
            fs::write(root.join("SHA256SUMS"), sums.replace('D', &digest)).unwrap();
            fs::write(
                root.join(".unpacked"),
                receipt.replace('T', "1700000000123456789"),
            )
            .unwrap();
        };
        assert!(why(normalize_receipt(&root)).contains("no regular vendor receipt"));
        for (sums, receipt, want) in [
            ("D  ./../outside\n", "6 T ../outside\n", "invalid path"),
            ("D  .//node\n", "6 T /node\n", "invalid path"),
            ("D  ./link\n", "6 T link\n", "path traverses a symlink"),
            ("D  ./gone\n", "6 T gone\n", "not a contained regular file"),
            ("D  node\n", "6 T node\n", "malformed or duplicate checksum"),
            (
                "D  ./node\nD  ./node\n",
                "6 T node\n",
                "malformed or duplicate checksum",
            ),
            ("D  ./node\n", "6 -1 node\n", "malformed unpack receipt"),
            ("D  ./node\n", "6 T\n", "malformed unpack receipt"),
            (
                "D  ./node\n",
                "6 T other\n",
                "does not match vendor checksums",
            ),
            (
                "D  ./node\n",
                "6 T node\n6 T node\n",
                "does not match vendor checksums",
            ),
            (
                "D  ./node\n",
                "7 T node\n",
                "does not match extracted bytes",
            ),
            (
                "D  ./node\n",
                "6 1 node\n",
                "does not match extracted bytes",
            ),
            (
                &format!("{}  ./node\n", "0".repeat(64)),
                "6 T node\n",
                "does not match extracted bytes",
            ),
            ("D  ./node\nD  ./more\n", "6 T node\n", "sets differ"),
            ("", "", "sets differ"),
        ] {
            write(sums, receipt);
            let error = why(normalize_receipt(&root));
            assert!(error.contains(want), "{sums}{receipt}: {error}");
            for path in [&file, &outside] {
                assert_eq!(
                    mtime_ns(path).unwrap(),
                    1_700_000_000_123_456_789,
                    "{receipt}"
                );
            }
        }
        write("D  ./node\n", "6 T node\n");
        normalize_receipt(&root).unwrap();
        assert_eq!(mtime_ns(&file).unwrap(), 1_700_000_000_000_000_000);
        let receipt = fs::read_to_string(root.join(".unpacked")).unwrap();
        assert_eq!(receipt, "6 1700000000000000000 node\n");
    }

    fn staging(base: &Path) {
        let prefix = base.join("image");
        let baked = prefix.join("native/grok-2.0.25/runtime");
        let tree = baked.join("a".repeat(64));
        fs::create_dir_all(&tree).unwrap();
        let old = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for (name, mode) in [("node", 0o555), ("data", 0o444)] {
            fs::write(tree.join(name), "vendor").unwrap();
            set_times(&tree.join(name), old, old).unwrap();
            set_mode(&tree.join(name), mode).unwrap();
        }
        symlink("node", tree.join("link")).unwrap();
        set_mode(&baked, 0o555).unwrap();
        let cfg = obj! { "linux_prefix" => prefix.display().to_string(),
        "native_assets" => obj! { "grok" => obj! { "version" => "2.0.25" } } };
        let declared = |path: &Path| obj! { "name" => GROK, "env" => obj! { RUNTIME_ENV => path.display().to_string() } };
        let row = declared(&baked);
        let share = base.join("home/.local/share/mios/grok-host-runtime");
        let ide = base.join("ide");
        for (prefix, want) in [(None, share), (ide.to_str(), ide.join("grok-host-runtime"))] {
            // A second launch replaces what the first one left.
            for _ in 0..2 {
                let staged = stage_from(&cfg, &row, prefix).unwrap().unwrap();
                assert_eq!(staged, want);
                let copy = staged.join("a".repeat(64));
                let mode = |name: &str| copy.join(name).metadata().unwrap().mode() & 0o777;
                assert_eq!(
                    [mode("node"), mode("data"), mode("")],
                    [0o755, 0o644, 0o755]
                );
                assert_eq!(fs::read_to_string(copy.join("node")).unwrap(), "vendor");
                assert_eq!(fs::read_link(copy.join("link")).unwrap(), Path::new("node"));
                assert_eq!(
                    mtime_ns(&copy.join("node")).unwrap(),
                    1_700_000_000_000_000_000
                );
                assert_eq!(children(&staged).unwrap().len(), 1);
                fs::write(staged.join(".host-marker"), "").unwrap();
            }
        }
        assert_eq!(tree.join("node").metadata().unwrap().mode() & 0o777, 0o555);

        // A launch that already has its own writable copy keeps it; the image's own path does not count.
        let own = base.join("own");
        fs::create_dir(&own).unwrap();
        fs::write(own.join("kept"), "").unwrap();
        std::env::set_var(RUNTIME_ENV, &own);
        assert_eq!(stage_from(&cfg, &row, None).unwrap(), Some(own.clone()));
        assert!(own.join("kept").exists());
        std::env::set_var(RUNTIME_ENV, &baked);
        assert_ne!(stage_from(&cfg, &row, None).unwrap(), Some(baked));

        std::env::remove_var(RUNTIME_ENV);
        let inside = prefix.to_str();
        assert_eq!(
            why(stage_from(&cfg, &row, inside)),
            "Grok runtime staging refused a path under [agent_cli].linux_prefix"
        );
        let mut other = cfg.clone();
        other.put("linux_prefix", base.join("none").display().to_string());
        let bare = declared(&base.join("none"));
        assert_eq!(stage_from(&other, &bare, None).unwrap(), None);
        // Other programs are left alone before anything is read.
        assert_eq!(
            stage_runtime(&cfg, &obj! { "name" => "codex" }).unwrap(),
            None
        );

        let npm = base.join("packages");
        normalize_npm_owner(&npm).unwrap();
        fs::create_dir(&npm).unwrap();
        symlink(&own, npm.join("npm")).unwrap();
        assert_eq!(
            why(normalize_npm_owner(&npm)),
            "Global agent CLI npm prefix must not be a symlink"
        );
        if uid() == 0 {
            fs::remove_file(npm.join("npm")).unwrap();
            fs::create_dir(npm.join("npm")).unwrap();
            let outside = base.join("outside");
            symlink(&outside, npm.join("npm/link")).unwrap();
            fs::write(npm.join("npm/tool"), "").unwrap();
            for path in [&outside, &npm.join("npm/tool"), &npm.join("npm/link")] {
                std::os::unix::fs::lchown(path, Some(795_995), Some(89_939)).unwrap();
            }
            normalize_npm_owner(&npm).unwrap();
            let owner = |path: &Path| {
                let info = path.symlink_metadata().unwrap();
                (info.uid(), info.gid())
            };
            assert_eq!(owner(&npm.join("npm/tool")), (0, 0));
            assert_eq!(owner(&npm.join("npm/link")), (0, 0));
            assert_eq!(owner(&outside), (795_995, 89_939));
        }
    }
}
