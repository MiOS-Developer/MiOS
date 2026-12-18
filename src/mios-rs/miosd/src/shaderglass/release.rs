// AI-hint: miosd shaderglass release: host install (newest release vs GitHub's sha256, WineCap via rootless podman, staged tree swapped into update_dir) and the image bake (the [build.pins] release, WineCap by make, GPL-3 source beside it).
// AI-related: src/mios-rs/miosd/src/shaderglass.rs, src/mios-rs/miosd/src/shaderglass/zip.rs, usr/share/mios/shaderglass/winecap-build/Containerfile, usr/share/mios/shaderglass/patches/, usr/share/mios/mios.toml [desktop.shaderglass] [build.pins.shaderglass], automation/65-bake-hyprland.sh
//! Two steps, so root never runs the network or the builder: `install` (as the desktop user) resolves,
//! downloads, verifies, extracts, builds WineCap and stages the complete tree with its INSTALLED.json;
//! it then installs the stage when it can write update_dir (or --dest), else prints the root step,
//! `install --from-stage <dir>`, which re-verifies every staged file against that record before it
//! swaps the tree in (the previous one is kept as <dir>.prev). Neither step writes the image's own
//! install_dir: a destination on a read-only filesystem (a deployed bootc /usr) is refused up front.
//! That tree is the image build's: `bake` (automation/65-bake-hyprland.sh) takes the [build.pins] release
//! the build fetched, builds WineCap with the toolchain installed into the build (no podman there) and
//! writes install_dir and, first, the GPL-3 section 6 Corresponding Source under an image root.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use regex::Regex;
use serde_json::{json, Value as Json};
use sha2::{Digest, Sha256};
use toml::Value as Toml;

use super::{zip, Channel, Config, WinecapSource};

#[derive(Clone, Debug, PartialEq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub tag: String,
    pub published_at: String,
    pub prerelease: bool,
    pub html_url: String,
    pub asset: Asset,
}

impl Release {
    pub fn to_json(&self) -> Json {
        json!({
            "tag": self.tag, "published_at": self.published_at, "prerelease": self.prerelease,
            "html_url": self.html_url,
            "asset": {"name": self.asset.name, "url": self.asset.url, "size": self.asset.size, "sha256": self.asset.sha256},
        })
    }
}

/// owner/repo of a github.com repository URL.
pub fn github_repo(url: &str) -> Result<String, String> {
    let rest = url
        .strip_prefix("https://github.com/")
        .ok_or_else(|| format!("{url}: not an https://github.com/ repository"))?;
    let rest = rest.trim_end_matches('/').trim_end_matches(".git");
    let parts: Vec<&str> = rest.split('/').collect();
    let ok = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    };
    if parts.len() != 2 || !ok(parts[0]) || !ok(parts[1]) {
        return Err(format!("{url}: not a github.com owner/repo URL"));
    }
    Ok(rest.to_owned())
}

/// The newest release of `channel` (by published_at; drafts never count) and its one asset matching
/// `pattern`, which must carry GitHub's sha256 digest and download from this repository's release URL.
/// "Latest + fail loudly": a newest release without such an asset is an error, never a silent fallback
/// to an older one.
pub fn select(
    releases: &Json,
    channel: &Channel,
    pattern: &Regex,
    repo: &str,
) -> Result<Release, String> {
    let list = releases
        .as_array()
        .ok_or("releases: expected a JSON array (GitHub /releases)")?;
    let newest = list
        .iter()
        .filter(|r| r.get("draft").and_then(Json::as_bool) != Some(true))
        .filter(|r| {
            *channel == Channel::Newest
                || r.get("prerelease").and_then(Json::as_bool) == Some(false)
        })
        .filter(|r| {
            r.get("tag_name")
                .and_then(Json::as_str)
                .is_some_and(|t| !t.is_empty())
        })
        .max_by(|a, b| {
            let p = |r: &Json| {
                r.get("published_at")
                    .and_then(Json::as_str)
                    .unwrap_or("")
                    .to_owned()
            };
            p(a).cmp(&p(b))
        })
        .ok_or_else(|| format!("{repo}: no published release in channel {channel:?}"))?;
    let tag = newest["tag_name"].as_str().unwrap_or_default().to_owned();
    if !tag
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"-_.+".contains(&c))
    {
        return Err(format!(
            "{repo}: release tag {tag:?} has unexpected characters"
        ));
    }
    let matching: Vec<&Json> = newest
        .get("assets")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter(|a| {
            a.get("name")
                .and_then(Json::as_str)
                .is_some_and(|n| pattern.is_match(n))
        })
        .collect();
    let [a] = matching.as_slice() else {
        return Err(format!(
            "{repo} {tag}: {} assets match {} (exactly one is required)",
            matching.len(),
            pattern.as_str()
        ));
    };
    let name = a["name"].as_str().unwrap_or_default().to_owned();
    let sha256 = a
        .get("digest")
        .and_then(Json::as_str)
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|d| d.len() == 64 && d.bytes().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| format!("{repo} {tag}: GitHub publishes no sha256 digest for {name}; refusing to download it"))?;
    let url = a
        .get("browser_download_url")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_owned();
    let expected = format!("https://github.com/{repo}/releases/download/{tag}/");
    if !url.starts_with(&expected) || url.len() == expected.len() || url.contains("..") {
        return Err(format!(
            "{repo} {tag}: asset URL {url:?} is not under {expected}"
        ));
    }
    Ok(Release {
        tag,
        published_at: newest
            .get("published_at")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_owned(),
        prerelease: newest
            .get("prerelease")
            .and_then(Json::as_bool)
            .unwrap_or(false),
        html_url: newest
            .get("html_url")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_owned(),
        asset: Asset {
            name,
            url,
            size: a.get("size").and_then(Json::as_u64).unwrap_or(0),
            sha256,
        },
    })
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn curl(url: &str, out: &Path, api: bool) -> Result<(), String> {
    let mut c = Command::new("curl");
    c.args([
        "-fsSL",
        "--proto",
        "=https",
        "--tlsv1.2",
        "--retry",
        "3",
        "--connect-timeout",
        "20",
    ]);
    if api {
        c.args([
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "X-GitHub-Api-Version: 2022-11-28",
        ]);
    }
    let st = c
        .arg("-o")
        .arg(out)
        .arg(url)
        .stdin(Stdio::null())
        .status()
        .map_err(|e| format!("curl: {e}"))?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("download failed ({st}): {url}"))
    }
}

pub fn fetch_releases(cfg: &Config, work: &Path) -> Result<Json, String> {
    let repo = github_repo(&cfg.source_repository)?;
    let file = work.join("releases.json");
    curl(
        &format!(
            "{}/repos/{repo}/releases?per_page=30",
            cfg.github_api.trim_end_matches('/')
        ),
        &file,
        true,
    )?;
    serde_json::from_slice(&std::fs::read(&file).map_err(|e| e.to_string())?)
        .map_err(|e| format!("releases JSON: {e}"))
}

/// The installed tag's peeled commit as upstream advertises it.
fn advertised_commit(repo_url: &str, tag: &str) -> Result<String, String> {
    let out = Command::new("git")
        .args([
            "ls-remote",
            repo_url,
            &format!("refs/tags/{tag}^{{}}"),
            &format!("refs/tags/{tag}"),
        ])
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("git ls-remote: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let peeled = text
        .lines()
        .find(|l| l.ends_with(&format!("refs/tags/{tag}^{{}}")));
    let line = peeled
        .or_else(|| text.lines().next())
        .ok_or_else(|| format!("{repo_url}: tag {tag} not advertised"))?;
    let sha = line.split_whitespace().next().unwrap_or("");
    if sha.len() != 40 || !sha.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("{repo_url}: bad commit id for {tag}"));
    }
    Ok(sha.to_owned())
}

fn run(cmd: &mut Command, what: &str) -> Result<String, String> {
    let out = cmd
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("{what}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{what} failed ({})", out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// ELF64 x86-64 shared object exporting __wine_spec_nt_header and linking libpipewire: what ShaderGlass
/// loads with LoadLibrary("WineCap.dll") under Wine (load_so_dll).
pub fn check_winecap(data: &[u8]) -> Result<(), String> {
    if data.len() < 64 || &data[..4] != b"\x7fELF" || data[4] != 2 || data[5] != 1 {
        return Err("WineCap.dll is not a 64-bit little-endian ELF object".into());
    }
    if u16::from_le_bytes([data[16], data[17]]) != 3
        || u16::from_le_bytes([data[18], data[19]]) != 62
    {
        return Err("WineCap.dll is not an x86-64 shared object".into());
    }
    let has = |needle: &[u8]| data.windows(needle.len()).any(|w| w == needle);
    if !has(b"__wine_spec_nt_header") {
        return Err(
            "WineCap.dll does not export __wine_spec_nt_header (not a Winelib library)".into(),
        );
    }
    if !has(b"libpipewire-0.3.so") {
        return Err("WineCap.dll does not link libpipewire-0.3".into());
    }
    Ok(())
}

/// The Fedora release this host is built on, for the builder's base image: PLATFORM_ID=platform:f<N>
/// (MiOS rebrands NAME/ID but VERSION_ID carries the base's upstream release; MiOS' own release is
/// IMAGE_VERSION), else VERSION_ID on Fedora itself.
pub fn fedora_release(os_release: &str) -> Result<String, String> {
    let field = |k: &str| {
        os_release
            .lines()
            .find_map(|l| l.strip_prefix(k).and_then(|v| v.strip_prefix('=')))
            .map(|v| v.trim().trim_matches('"').to_owned())
    };
    let digits = |v: &str| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit());
    if let Some(n) = field("PLATFORM_ID")
        .and_then(|p| p.strip_prefix("platform:f").map(str::to_owned))
        .filter(|n| digits(n))
    {
        return Ok(n);
    }
    if field("ID").as_deref() == Some("fedora") {
        if let Some(v) = field("VERSION_ID").filter(|v| digits(v)) {
            return Ok(v);
        }
    }
    Err("os-release names no Fedora release (PLATFORM_ID=platform:f<N>)".into())
}

fn host_fedora_release() -> Result<String, String> {
    let text = std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
        .map_err(|e| format!("os-release: {e}"))?;
    fedora_release(&text)
}

/// Clone `tag` of `repo_url` into `src` and check the commit against the one upstream advertises for it.
/// Returns that commit.
fn checkout(repo_url: &str, tag: &str, src: &Path) -> Result<String, String> {
    let want = advertised_commit(repo_url, tag)?;
    run(
        Command::new("git")
            .args([
                "-c",
                "advice.detachedHead=false",
                "clone",
                "--quiet",
                "--depth",
                "1",
                "--branch",
                tag,
            ])
            .arg(repo_url)
            .arg(src),
        "git clone",
    )?;
    let got = run(
        Command::new("git")
            .arg("-C")
            .arg(src)
            .args(["rev-parse", "HEAD"]),
        "git rev-parse",
    )?;
    if got.trim() != want {
        return Err(format!(
            "INTEGRITY: cloned {} but upstream advertises {want} for {tag}",
            got.trim()
        ));
    }
    Ok(want)
}

/// Apply the repository-relative MiOS `patches` (read under `patch_root`) to the checkout, failing loudly with
/// the patch that no longer applies.
fn apply_patches(
    src: &Path,
    patches: &[String],
    patch_root: &Path,
    tag: &str,
    commit: &str,
) -> Result<(), String> {
    for p in patches {
        let path = patch_root.join(p);
        let check = Command::new("git")
            .arg("-C")
            .arg(src)
            .args(["apply", "--check"])
            .arg(&path)
            .status();
        if !check.is_ok_and(|s| s.success()) {
            return Err(format!(
                "MiOS patch {p} no longer applies to ShaderGlass {tag} ({commit}): rebase it"
            ));
        }
        run(
            Command::new("git")
                .arg("-C")
                .arg(src)
                .arg("apply")
                .arg(&path),
            "git apply",
        )?;
    }
    Ok(())
}

/// The `{"path", "sha256"}` record of each MiOS patch, read under `patch_root`.
fn patch_records(patches: &[String], patch_root: &Path) -> Result<Vec<Json>, String> {
    patches
        .iter()
        .map(|p| {
            let data = std::fs::read(patch_root.join(p)).map_err(|e| format!("{p}: {e}"))?;
            Ok(json!({"path": p, "sha256": sha256_hex(&data)}))
        })
        .collect()
}

/// winecap.source with `auto` decided: build when there are MiOS patches, else the release's prebuilt one.
fn winecap_source(cfg: &Config) -> WinecapSource {
    match cfg.winecap.source {
        WinecapSource::Auto if cfg.winecap.patches.is_empty() => WinecapSource::Release,
        WinecapSource::Auto => WinecapSource::Build,
        ref s => s.clone(),
    }
}

/// The release's own WineCap.dll (winecap.source = release).
fn prebuilt_winecap(list: &[zip::Entry], data: &[u8], asset: &str) -> Result<Vec<u8>, String> {
    let e = zip::find(list, "WineCap.dll")?
        .ok_or_else(|| format!("{asset} ships no WineCap.dll (set winecap.source = \"build\")"))?;
    zip::read(data, e)
}

/// Extract [desktop.shaderglass].install_files from the verified release zip into `tree` (0644), checking the
/// exe is a Windows executable and the LICENSE still names the licence. Returns the zip's entries and the
/// sha256 of every file written.
fn stage_release_files(
    cfg: &Config,
    data: &[u8],
    asset: &str,
    tree: &Path,
) -> Result<(Vec<zip::Entry>, serde_json::Map<String, Json>), String> {
    let list = zip::entries(data)?;
    std::fs::create_dir_all(tree).map_err(|e| format!("{}: {e}", tree.display()))?;
    let mut files = serde_json::Map::new();
    for name in &cfg.install_files {
        let required = name == &cfg.exe || name == "LICENSE";
        let Some(e) = zip::find(&list, name)? else {
            if required {
                return Err(format!("{asset} has no {name}"));
            }
            continue;
        };
        let body = zip::read(data, e)?;
        if name == &cfg.exe && !body.starts_with(b"MZ") {
            return Err(format!("{name} is not a Windows executable"));
        }
        if name == "LICENSE" {
            let text = String::from_utf8_lossy(&body);
            if let Some(m) = cfg
                .license_markers
                .iter()
                .find(|m| !text.contains(m.as_str()))
            {
                return Err(format!("LICENSE no longer contains {m:?}; refusing to install (review the licence change)"));
            }
        }
        write_file(&tree.join(name), &body, 0o644)?;
        files.insert(name.clone(), json!(sha256_hex(&body)));
    }
    Ok((list, files))
}

/// Clone the tag (commit checked against ls-remote), apply the MiOS patches (failing loudly), build
/// WineCap/ in the builder image. Returns (WineCap.dll bytes, commit, toolchain lines).
fn build_winecap(
    cfg: &Config,
    tag: &str,
    base: &Path,
    work: &Path,
) -> Result<(Vec<u8>, String, Vec<String>), String> {
    if unsafe { libc::geteuid() } == 0 {
        return Err("WineCap is built by rootless podman: run `miosd shaderglass install` as the desktop user (it stages the tree and prints the root step)".into());
    }
    let b = &cfg.winecap.builder;
    let src = work.join("src");
    let want = checkout(&cfg.source_repository, tag, &src)?;
    apply_patches(&src, &cfg.winecap.patches, &super::mios_root(), tag, &want)?;
    let base_image = b
        .base_image
        .replace("{fedora_release}", &host_fedora_release()?);
    let store = base.join("storage");
    let runroot = super::runtime_root()?.join("winecap-build");
    std::fs::create_dir_all(&store).map_err(|e| format!("{}: {e}", store.display()))?;
    super::ensure_private_dir(&runroot)?;
    let lock = heavy_lock(
        std::env::var("HEAVY_LOCK").ok().as_deref(),
        &b.heavy_lock,
        base,
    );
    let scoped = |args: &[String]| -> Command {
        let mut c = Command::new("flock");
        c.arg(&lock)
            .args(["systemd-run", "--user", "--scope", "--quiet", "--collect"])
            .args([
                "-p",
                &format!("MemoryMax={}", b.scope_memory_max),
                "-p",
                "MemorySwapMax=0",
                "--",
            ])
            .args([
                "env",
                "-u",
                "CONTAINER_HOST",
                "-u",
                "DOCKER_HOST",
                "podman",
                "--root",
            ])
            .arg(&store)
            .arg("--runroot")
            .arg(&runroot)
            .args(args);
        c
    };
    let mut build: Vec<String> = vec![
        "build".into(),
        "--layers".into(),
        "--memory".into(),
        b.container_memory.clone(),
    ];
    build.extend([
        "--build-arg".into(),
        format!("MIOS_WINECAP_BUILD_BASE={base_image}"),
    ]);
    build.extend([
        "--build-arg".into(),
        format!("MIOS_WINECAP_BUILD_PACKAGES={}", b.packages.join(" ")),
    ]);
    build.extend([
        "-t".into(),
        b.image.clone(),
        b.containerfile_dir.display().to_string(),
    ]);
    run(&mut scoped(&build), "podman build (WineCap builder)")?;
    let wc = src.join("WineCap");
    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    let runargs: Vec<String> = vec![
        "run".into(),
        "--rm".into(),
        "--network=none".into(),
        "--memory".into(),
        b.container_memory.clone(),
        "--cpus".into(),
        b.container_cpus.to_string(),
        "--userns=keep-id".into(),
        "--user".into(),
        format!("{uid}:{gid}"),
        "-v".into(),
        format!("{}:/src:Z", wc.display()),
        b.image.clone(),
    ];
    let log = run(&mut scoped(&runargs), "WineCap make (builder)")?;
    let dll =
        std::fs::read(wc.join("WineCap.dll")).map_err(|e| format!("built WineCap.dll: {e}"))?;
    let toolchain = log
        .lines()
        .filter(|l| l.starts_with("winegcc: ") || l.starts_with("pipewire: "))
        .map(str::to_owned)
        .collect();
    Ok((dll, want, toolchain))
}

/// The flock file heavy builder steps serialize on: HEAVY_LOCK, else the SSOT's heavy_lock, else (that
/// lock's directory does not exist on this host, so no other heavy job can hold it) <work_root>/heavy.lock.
pub fn heavy_lock(env: Option<&str>, ssot: &str, work_root: &Path) -> String {
    if let Some(e) = env.filter(|e| e.starts_with('/')) {
        return e.to_owned();
    }
    if Path::new(ssot).parent().is_some_and(Path::is_dir) {
        return ssot.to_owned();
    }
    let fallback = work_root.join("heavy.lock");
    eprintln!(
        "[miosd shaderglass] {ssot}: no such directory on this host; serializing on {}",
        fallback.display()
    );
    fallback.display().to_string()
}

pub struct Opts {
    pub channel: Option<Channel>,
    pub releases_json: Option<PathBuf>,
    pub archive: Option<PathBuf>,
    pub winecap: Option<PathBuf>,
    pub dest: Option<PathBuf>,
    pub stage_only: bool,
    pub dry_run: bool,
    pub force: bool,
}

/// The writable work root: work_root (MIOS_SHADERGLASS_WORK overrides it for one run), or
/// $XDG_CACHE_HOME/mios/shaderglass when this user cannot write there. It holds the per-run stages and
/// the builder's own image store.
fn work_base(cfg: &Config) -> PathBuf {
    let preferred = std::env::var_os("MIOS_SHADERGLASS_WORK")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| cfg.winecap.builder.work_root.clone());
    if std::fs::create_dir_all(&preferred).is_ok() && writable(&preferred) {
        preferred
    } else {
        super::cache_home().join("mios/shaderglass")
    }
}

/// A fresh run directory under `base`.
fn work_dir(base: &Path) -> Result<PathBuf, String> {
    let dir = base.join("stage").join(format!(
        "run-{}-{}",
        super::picker::now_ms(),
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

/// Whether this process can create files in `dir` (probe file created and removed).
fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".miosd-shaderglass-probe-{}", std::process::id()));
    let ok = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    if ok {
        let _ = std::fs::remove_file(&probe);
    }
    ok
}

fn write_file(path: &Path, data: &[u8], mode: u32) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let mut f = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(data)
        .and_then(|_| f.sync_all())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Resolve, verify and stage (and install when possible). Returns a human summary.
pub fn install(cfg: &Config, o: &Opts) -> Result<String, String> {
    // Updates go to update_dir: the image's install_dir is read-only on a deployed (bootc) host.
    let dest = o.dest.clone().unwrap_or_else(|| cfg.update_dir.clone());
    if !o.stage_only && !o.dry_run {
        refuse_read_only(&dest, read_only_fs)?;
    }
    let base = work_base(cfg);
    let work = work_dir(&base)?;
    let out = install_run(cfg, o, &dest, &base, &work);
    // The run directory holds the clone (hundreds of MB), the zip and the tree: only a staged tree that a root
    // step (or --stage-only) still needs survives the run.
    match &out {
        Ok((_, true)) => prune_run_dir(&work),
        _ => {
            let _ = std::fs::remove_dir_all(&work);
        }
    }
    out.map(|(msg, _)| msg)
}

/// Everything in a run directory but its `tree`.
fn prune_run_dir(work: &Path) {
    for e in std::fs::read_dir(work).into_iter().flatten().flatten() {
        if e.file_name() == "tree" {
            continue;
        }
        let p = e.path();
        let _ = match e.file_type() {
            Ok(t) if t.is_dir() => std::fs::remove_dir_all(&p),
            _ => std::fs::remove_file(&p),
        };
    }
}

/// `install` in its run directory `work`: the message, and whether the staged tree must outlive the run.
fn install_run(
    cfg: &Config,
    o: &Opts,
    dest: &Path,
    base: &Path,
    work: &Path,
) -> Result<(String, bool), String> {
    let channel = o.channel.clone().unwrap_or_else(|| cfg.channel.clone());
    let repo = github_repo(&cfg.source_repository)?;
    let releases = match &o.releases_json {
        Some(p) => {
            serde_json::from_slice(&std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?)
                .map_err(|e| format!("{}: {e}", p.display()))?
        }
        None => fetch_releases(cfg, work)?,
    };
    let rel = select(&releases, &channel, &cfg.asset_pattern, &repo)?;
    let source = winecap_source(cfg);
    let patches: Vec<Json> = if source == WinecapSource::Build {
        patch_records(&cfg.winecap.patches, &super::mios_root())?
    } else {
        Vec::new()
    };
    if !o.force {
        // The tree panes run (the image's, or an earlier update), unless --dest names another one.
        let installed: Option<(PathBuf, Json)> = match &o.dest {
            Some(d) => std::fs::read(d.join("INSTALLED.json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<Json>(&b).ok())
                .map(|r| (d.clone(), r)),
            None => super::active_tree(cfg).and_then(|t| t.record.map(|r| (t.dir, r))),
        };
        if let Some((dir, i)) = installed {
            let same = i.pointer("/release/tag").and_then(Json::as_str) == Some(rel.tag.as_str())
                && i.pointer("/release/asset/sha256").and_then(Json::as_str)
                    == Some(rel.asset.sha256.as_str())
                && i.pointer("/winecap/source").and_then(Json::as_str) == Some(source.as_str())
                && i.pointer("/winecap/patches") == Some(&Json::Array(patches.clone()));
            if same {
                return Ok((
                    format!(
                        "ShaderGlass {} is already installed at {} (use --force to reinstall)",
                        rel.tag,
                        dir.display()
                    ),
                    false,
                ));
            }
        }
    }
    eprintln!("[miosd shaderglass] resolved {repo} {} ({}, published {}, channel {channel:?}): {} sha256 {}", rel.tag,
        if rel.prerelease { "pre-release" } else { "release" }, rel.published_at, rel.asset.name, rel.asset.sha256);
    if o.dry_run {
        return Ok((serde_json::to_string_pretty(&json!({"release": rel.to_json(), "winecap": source.as_str(), "patches": patches, "dest": dest}))
            .unwrap_or_default(), false));
    }
    let archive = match &o.archive {
        Some(p) => p.clone(),
        None => {
            let f = work.join(&rel.asset.name);
            curl(&rel.asset.url, &f, false)?;
            f
        }
    };
    let data = std::fs::read(&archive).map_err(|e| format!("{}: {e}", archive.display()))?;
    let got = sha256_hex(&data);
    if got != rel.asset.sha256 {
        if o.archive.is_none() {
            let _ = std::fs::remove_file(&archive);
        }
        return Err(format!(
            "INTEGRITY: {} sha256 {got} != GitHub's {}",
            rel.asset.name, rel.asset.sha256
        ));
    }
    let tree = work.join("tree");
    let (list, mut files) = stage_release_files(cfg, &data, &rel.asset.name, &tree)?;
    let (dll, commit, toolchain) = match (&source, &o.winecap) {
        (_, Some(p)) => (
            std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?,
            Json::Null,
            vec!["--winecap supplied".to_owned()],
        ),
        (WinecapSource::Release, None) => (
            prebuilt_winecap(&list, &data, &rel.asset.name)?,
            Json::Null,
            vec![format!("prebuilt in {}", rel.asset.name)],
        ),
        _ => {
            let (d, c, t) = build_winecap(cfg, &rel.tag, base, work)?;
            (d, json!(c), t)
        }
    };
    check_winecap(&dll)?;
    write_file(&tree.join("WineCap.dll"), &dll, 0o644)?;
    files.insert("WineCap.dll".into(), json!(sha256_hex(&dll)));
    let record = json!({
        "resolved_by": "miosd shaderglass install",
        "installed_ms": super::picker::now_ms(),
        "repository": cfg.source_repository,
        "channel": channel.as_str(),
        "release": rel.to_json(),
        "source_commit": commit,
        "winecap": {"source": source.as_str(), "patches": patches, "toolchain": toolchain},
        "files": files,
    });
    write_file(
        &tree.join("INSTALLED.json"),
        &serde_json::to_vec_pretty(&record).map_err(|e| e.to_string())?,
        0o644,
    )?;
    if o.stage_only {
        return Ok((
            format!("ShaderGlass {} staged at {}", rel.tag, tree.display()),
            true,
        ));
    }
    let parent = dest.parent().ok_or("install_dir has no parent")?;
    // A first update creates update_dir's parent when this user may (else the root step does).
    if !(std::fs::create_dir_all(parent).is_ok() && writable(parent)) {
        let exe = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "miosd".into());
        return Ok((
            format!(
                "ShaderGlass {} verified and staged at {}.\nInstall it (root, no network): {}",
                rel.tag,
                tree.display(),
                root_step(&exe, &tree, dest, &cfg.update_dir)
            ),
            true,
        ));
    }
    Ok((install_stage(&tree, dest)?, false))
}

/// The root step `install` prints when it cannot write the destination's parent: the same destination, so a
/// `--dest` the operator gave is never swapped for the default one.
pub fn root_step(exe: &str, tree: &Path, dest: &Path, default_dest: &Path) -> String {
    let q = |p: &Path| {
        let s = p.display().to_string();
        if s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/._-+@%:,".contains(&c))
        {
            s
        } else {
            format!("'{}'", s.replace('\'', r"'\''"))
        }
    };
    let mut step = format!(
        "sudo {} shaderglass install --from-stage {}",
        q(Path::new(exe)),
        q(tree)
    );
    if dest != default_dest {
        step.push_str(&format!(" --dest {}", q(dest)));
    }
    step
}

/// Whether `path` -- or, while it does not exist yet, its nearest existing ancestor -- is on a read-only
/// filesystem (statvfs ST_RDONLY), e.g. a deployed bootc image's /usr.
pub fn read_only_fs(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Some(existing) = path.ancestors().find(|p| p.exists()) else {
        return false;
    };
    let Ok(c) = std::ffi::CString::new(existing.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is NUL-terminated and `st` is a valid, writable statvfs.
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        libc::statvfs(c.as_ptr(), &mut st) == 0 && st.f_flag & libc::ST_RDONLY != 0
    }
}

/// Refuse an install whose destination is on a read-only filesystem before anything is downloaded or built,
/// naming where ShaderGlass comes from instead.
pub fn refuse_read_only(dest: &Path, read_only: impl Fn(&Path) -> bool) -> Result<(), String> {
    let at = dest.parent().unwrap_or(dest);
    if read_only(at) {
        return Err(format!(
            "{} is on a read-only filesystem (a bootc image's /usr belongs to the image): the image bakes ShaderGlass into [desktop.shaderglass].install_dir and `install` puts updates into update_dir; give a writable --dest",
            dest.display()
        ));
    }
    Ok(())
}

/// One [build.pins.<pin>] release, as the image bake takes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Pin {
    /// "build.pins.<pin>"
    pub table: String,
    /// owner/repo
    pub repo: String,
    pub tag: String,
    /// The asset name, {version} substituted.
    pub asset: String,
    pub sha256: String,
}

impl Pin {
    /// [build.pins.<[desktop.shaderglass.bake].pin>] for `arch` (`uname -m`): the same repository as
    /// source_repository, an asset the host's asset_pattern takes, and a sha256 to prove it with.
    pub fn from_ssot(doc: &Toml, cfg: &Config, arch: &str) -> Result<Pin, String> {
        let table = format!("build.pins.{}", cfg.bake.pin);
        let s = |v: &Toml, k: &str| v.get(k).and_then(Toml::as_str).map(str::to_owned);
        let t = super::get(doc, &table)
            .filter(|v| v.is_table())
            .ok_or_else(|| format!("[{table}] is missing ([desktop.shaderglass.bake].pin)"))?;
        let raw = match s(t, "repository") {
            Some(r) => r,
            None => {
                let from = s(t, "repository_from")
                    .ok_or_else(|| format!("[{table}] names no repository"))?;
                super::get(doc, &from)
                    .and_then(Toml::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| format!("[{table}].repository_from {from:?} names nothing"))?
            }
        };
        let repo = if raw.contains("://") {
            github_repo(&raw)?
        } else {
            raw.trim_end_matches(".git").to_owned()
        };
        let want = github_repo(&cfg.source_repository)?;
        if repo != want {
            return Err(format!(
                "[{table}] pins {repo}, but [desktop.shaderglass].source_repository is {want}"
            ));
        }
        let version = s(t, "version")
            .filter(|v| {
                !v.is_empty()
                    && v.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_.+".contains(&c))
            })
            .ok_or_else(|| format!("[{table}].version must be a release version"))?;
        let tag = format!("{}{version}", s(t, "tag_prefix").unwrap_or_default());
        let a = t
            .get("assets")
            .and_then(|x| x.get(arch))
            .filter(|v| v.is_table())
            .ok_or_else(|| {
                format!("[{table}.assets.{arch}] is missing: no ShaderGlass release for {arch}")
            })?;
        let asset = s(a, "name")
            .ok_or_else(|| format!("[{table}.assets.{arch}].name is missing"))?
            .replace("{version}", &version);
        if !cfg.asset_pattern.is_match(&asset) {
            return Err(format!(
                "[{table}] asset {asset:?} does not match [desktop.shaderglass].asset_pattern"
            ));
        }
        let sha256 = s(a, "sha256")
            .filter(|h| {
                h.len() == 64
                    && h.bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            })
            .ok_or_else(|| {
                format!("[{table}.assets.{arch}].sha256 must be 64 lowercase hex digits")
            })?;
        Ok(Pin {
            table,
            repo,
            tag,
            asset,
            sha256,
        })
    }
}

pub struct BakeOpts {
    /// The image root: install_dir and bake.source_dir are written under it.
    pub root: PathBuf,
    /// The pinned release zip.
    pub archive: PathBuf,
    /// Where the tag is cloned from (source_repository, or a mirror).
    pub source_url: String,
    /// Where the repository-relative winecap.patches are read.
    pub patch_root: PathBuf,
    /// The make that builds WineCap/ (`<make> -C WineCap all`).
    pub make: String,
}

/// An absolute SSOT path under an image root.
fn under(root: &Path, abs: &Path) -> PathBuf {
    root.join(abs.strip_prefix("/").unwrap_or(abs))
}

/// A scratch directory, removed when dropped.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// "<label>: <name-version-release>" of each installed package, for the record.
fn rpm_versions(pkgs: &[(&str, &str)]) -> Vec<String> {
    pkgs.iter()
        .map(|(label, pkg)| {
            let v = Command::new("rpm")
                .args(["-q", "--qf", "%{NAME}-%{VERSION}-%{RELEASE}", pkg])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
                .filter(|v| !v.is_empty());
            format!(
                "{label}: {}",
                v.unwrap_or_else(|| format!("{pkg} (not in an rpm database)"))
            )
        })
        .collect()
}

/// Copy the flat directory `from` (files, and one level of subdirectories) into `dest`, replacing what was
/// there: assembled beside it first, so a failure leaves the old one.
fn replace_dir(from: &Path, dest: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let parent = dest.parent().ok_or("no parent")?;
    let name = dest.file_name().and_then(|n| n.to_str()).ok_or("no name")?;
    let new = parent.join(format!(".{name}.new-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&new);
    let copy = |src: &Path, dst: &Path| -> Result<(), String> {
        std::fs::create_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
        std::fs::set_permissions(dst, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("{}: {e}", dst.display()))?;
        for e in std::fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))? {
            let e = e.map_err(|e| e.to_string())?;
            if e.file_type().map_err(|e| e.to_string())?.is_file() {
                let data = std::fs::read(e.path())
                    .map_err(|err| format!("{}: {err}", e.path().display()))?;
                write_file(&dst.join(e.file_name()), &data, 0o644)?;
            }
        }
        Ok(())
    };
    let result = (|| {
        copy(from, &new)?;
        for e in std::fs::read_dir(from).map_err(|e| e.to_string())? {
            let e = e.map_err(|e| e.to_string())?;
            if e.file_type().map_err(|e| e.to_string())?.is_dir() {
                copy(&e.path(), &new.join(e.file_name()))?;
            }
        }
        if dest.exists() {
            std::fs::remove_dir_all(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
        }
        std::fs::rename(&new, dest)
            .map_err(|e| format!("{} -> {}: {e}", new.display(), dest.display()))
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&new);
    }
    result
}

/// The image build's ShaderGlass: the pinned release zip (its [build.pins] sha256 checked again), the files
/// install takes, WineCap built from the same tag plus the MiOS patches with the `make` on PATH (winegcc from
/// wine-devel; no podman in an image build) and INSTALLED.json, swapped into <root>/<install_dir>; and beside
/// it, before it, the GPL-3 section 6 Corresponding Source in <root>/<bake.source_dir>: the tag's source
/// archive (git archive of the commit upstream advertises, made before any patch), the MiOS patches and
/// SOURCE.json saying how the binaries come from them. Nothing under `root` changes unless every step passed.
pub fn bake(cfg: &Config, pin: &Pin, o: &BakeOpts) -> Result<String, String> {
    let named = o.archive.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if named != pin.asset {
        return Err(format!(
            "{}: the bake takes the pinned asset {} ([{}])",
            o.archive.display(),
            pin.asset,
            pin.table
        ));
    }
    let data = std::fs::read(&o.archive).map_err(|e| format!("{}: {e}", o.archive.display()))?;
    let got = sha256_hex(&data);
    if got != pin.sha256 {
        return Err(format!(
            "INTEGRITY: {} sha256 {got} != [{}] {}",
            pin.asset, pin.table, pin.sha256
        ));
    }
    let work = Scratch(std::env::temp_dir().join(format!(
        "mios-shaderglass-bake-{}-{}",
        super::picker::now_ms(),
        std::process::id()
    )));
    super::ensure_private_dir(&work.0)?;
    let tree = work.0.join("tree");
    let (list, mut files) = stage_release_files(cfg, &data, &pin.asset, &tree)?;

    // The source of both binaries: the tag at the commit upstream advertises, archived before any patch.
    let src = work.0.join("src");
    let commit = checkout(&o.source_url, &pin.tag, &src)?;
    let source = work.0.join("source");
    std::fs::create_dir_all(source.join("patches")).map_err(|e| e.to_string())?;
    let archive_name = format!("ShaderGlass-{}.tar.gz", pin.tag);
    run(
        Command::new("git")
            .arg("-C")
            .arg(&src)
            .args(["archive", "--format=tar.gz"])
            .arg(format!("--prefix=ShaderGlass-{}/", pin.tag))
            .arg("-o")
            .arg(source.join(&archive_name))
            .arg("HEAD"),
        "git archive",
    )?;
    let archive_sha = sha256_hex(
        &std::fs::read(source.join(&archive_name)).map_err(|e| format!("{archive_name}: {e}"))?,
    );
    let winecap = winecap_source(cfg);
    let used: &[String] = if winecap == WinecapSource::Build {
        &cfg.winecap.patches
    } else {
        &[]
    };
    let patches = patch_records(used, &o.patch_root)?;
    let mut shipped = Vec::new();
    for p in used {
        let file = Path::new(p)
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("{p}: no file name"))?;
        let dst = source.join("patches").join(file);
        if dst.exists() {
            return Err(format!(
                "two MiOS patches are called {file}: the Corresponding Source keeps one directory"
            ));
        }
        let body = std::fs::read(o.patch_root.join(p)).map_err(|e| format!("{p}: {e}"))?;
        write_file(&dst, &body, 0o644)?;
        shipped.push(
            json!({"file": format!("patches/{file}"), "from": p, "sha256": sha256_hex(&body)}),
        );
    }
    let (dll, toolchain) = if winecap == WinecapSource::Build {
        apply_patches(&src, used, &o.patch_root, &pin.tag, &commit)?;
        let wc = src.join("WineCap");
        run(
            Command::new(&o.make)
                .arg("-C")
                .arg(&wc)
                .arg("all")
                .env("WINEDEBUG", "-all")
                .stdin(Stdio::null()),
            &format!("{} -C WineCap all", o.make),
        )?;
        let dll =
            std::fs::read(wc.join("WineCap.dll")).map_err(|e| format!("built WineCap.dll: {e}"))?;
        let mut t = rpm_versions(&[("winegcc", "wine-devel"), ("pipewire", "pipewire-devel")]);
        t.push(format!("make: {}", o.make));
        (dll, t)
    } else {
        (
            prebuilt_winecap(&list, &data, &pin.asset)?,
            vec![format!("prebuilt in {}", pin.asset)],
        )
    };
    check_winecap(&dll)?;
    write_file(&tree.join("WineCap.dll"), &dll, 0o644)?;
    files.insert("WineCap.dll".into(), json!(sha256_hex(&dll)));
    let built = if winecap == WinecapSource::Build {
        "built from the archive's WineCap/ with patches/ applied in order (git apply), then `make -C WineCap all` (winegcc, libpipewire-0.3, gio-unix-2.0)".to_owned()
    } else {
        format!("upstream's prebuilt WineCap.dll in {}", pin.asset)
    };
    let corresponding = json!({"dir": cfg.bake.source_dir, "archive": archive_name, "sha256": archive_sha, "patches": shipped});
    let record = json!({
        "resolved_by": "miosd shaderglass bake",
        "installed_ms": super::picker::now_ms(),
        "repository": cfg.source_repository,
        "pin": pin.table,
        "release": {
            "tag": pin.tag,
            "html_url": format!("https://github.com/{}/releases/tag/{}", pin.repo, pin.tag),
            "asset": {
                "name": pin.asset,
                "url": format!("https://github.com/{}/releases/download/{}/{}", pin.repo, pin.tag, pin.asset),
                "size": data.len(),
                "sha256": pin.sha256,
            },
        },
        "source_commit": commit,
        "winecap": {"source": winecap.as_str(), "patches": patches, "toolchain": toolchain},
        "corresponding_source": corresponding,
        "files": files,
    });
    write_file(
        &tree.join("INSTALLED.json"),
        &serde_json::to_vec_pretty(&record).map_err(|e| e.to_string())?,
        0o644,
    )?;
    let about = json!({
        "component": "ShaderGlass",
        "license": "GPL-3.0 (LICENSE in the archive and beside the binaries)",
        "repository": cfg.source_repository,
        "tag": pin.tag,
        "commit": commit,
        "archive": {"name": archive_name, "sha256": archive_sha, "made_by": "git archive --format=tar.gz of the commit"},
        "patches": record["corresponding_source"]["patches"],
        "binaries": {
            cfg.exe.clone(): format!("upstream's release build of this tag in {} (sha256 {})", pin.asset, pin.sha256),
            "WineCap.dll": built,
        },
        "toolchain": record["winecap"]["toolchain"],
        "installed": cfg.install_dir,
    });
    write_file(
        &source.join("SOURCE.json"),
        &serde_json::to_vec_pretty(&about).map_err(|e| e.to_string())?,
        0o644,
    )?;
    // The Corresponding Source lands first: the binaries are never in the image without it.
    let source_dest = under(&o.root, &cfg.bake.source_dir);
    replace_dir(&source, &source_dest)?;
    let dest = under(&o.root, &cfg.install_dir);
    install_stage(&tree, &dest)?;
    // The image carries one tree: no rollback copy.
    if let Some(n) = dest.file_name().and_then(|n| n.to_str()) {
        let prev = dest.with_file_name(format!("{n}.prev"));
        if prev.exists() {
            std::fs::remove_dir_all(&prev).map_err(|e| format!("{}: {e}", prev.display()))?;
        }
    }
    Ok(format!(
        "baked ShaderGlass {} ({commit}) into {}; Corresponding Source in {}",
        pin.tag,
        dest.display(),
        source_dest.display()
    ))
}

/// Re-verify a staged tree against its INSTALLED.json and swap it into `dest` (previous tree kept as .prev).
pub fn install_stage(tree: &Path, dest: &Path) -> Result<String, String> {
    use std::os::unix::fs::PermissionsExt;
    let record: Json = serde_json::from_slice(
        &std::fs::read(tree.join("INSTALLED.json")).map_err(|e| format!("stage: {e}"))?,
    )
    .map_err(|e| format!("stage INSTALLED.json: {e}"))?;
    let files = record
        .get("files")
        .and_then(Json::as_object)
        .ok_or("stage INSTALLED.json has no files")?;
    if !files.contains_key("WineCap.dll") {
        return Err("stage has no WineCap.dll".into());
    }
    let parent = dest.parent().ok_or("install_dir has no parent")?;
    let base = dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("install_dir has no name")?;
    let new = parent.join(format!(".{base}.new-{}", std::process::id()));
    std::fs::create_dir_all(&new).map_err(|e| format!("{}: {e}", new.display()))?;
    std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| e.to_string())?;
    let mut names: Vec<&String> = files.keys().collect();
    names.sort();
    for name in names {
        if name.contains('/') || name.starts_with('.') {
            return Err(format!("stage lists an unsafe name {name:?}"));
        }
        let data = std::fs::read(tree.join(name)).map_err(|e| format!("stage {name}: {e}"))?;
        if Some(sha256_hex(&data).as_str()) != files[name].as_str() {
            let _ = std::fs::remove_dir_all(&new);
            return Err(format!(
                "INTEGRITY: staged {name} does not match its INSTALLED.json digest"
            ));
        }
        write_file(&new.join(name), &data, 0o644)?;
    }
    write_file(
        &new.join("INSTALLED.json"),
        &std::fs::read(tree.join("INSTALLED.json")).map_err(|e| e.to_string())?,
        0o644,
    )?;
    let prev = parent.join(format!("{base}.prev"));
    if dest.exists() {
        if prev.exists() {
            std::fs::remove_dir_all(&prev).map_err(|e| format!("{}: {e}", prev.display()))?;
        }
        std::fs::rename(dest, &prev)
            .map_err(|e| format!("{} -> {}: {e}", dest.display(), prev.display()))?;
    }
    if let Err(e) = std::fs::rename(&new, dest) {
        if prev.exists() {
            let _ = std::fs::rename(&prev, dest);
        }
        return Err(format!("{} -> {}: {e}", new.display(), dest.display()));
    }
    Ok(format!(
        "installed ShaderGlass {} into {} (previous tree: {})",
        record
            .pointer("/release/tag")
            .and_then(Json::as_str)
            .unwrap_or("?"),
        dest.display(),
        if prev.exists() {
            prev.display().to_string()
        } else {
            "none".into()
        }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO: &str = "mausimus/ShaderGlass";

    fn pattern() -> Regex {
        Regex::new(r"^ShaderGlass-[0-9][0-9A-Za-z.+-]*-win-x64\.zip$").unwrap()
    }

    fn rel(tag: &str, pre: bool, published: &str, asset: &str, digest: Option<&str>) -> Json {
        json!({
            "tag_name": tag, "prerelease": pre, "draft": false, "published_at": published,
            "html_url": format!("https://github.com/{REPO}/releases/tag/{tag}"),
            "assets": [
                {"name": asset, "size": 47047313, "digest": digest.map(|d| format!("sha256:{d}")),
                 "browser_download_url": format!("https://github.com/{REPO}/releases/download/{tag}/{asset}")},
                {"name": "ShaderGlass-src.tar.gz", "digest": "sha256:00", "browser_download_url": "x"},
            ]
        })
    }

    fn fixture() -> Json {
        let d = "1677879ad8c20405e1022a26679bda9af07ee11d99a45c0734760c4bd88c70d5";
        json!([
            rel("v1.3.0", false, "2026-03-19T03:14:06Z", "ShaderGlass-1.3.0-win-x64.zip", Some(&"d6".repeat(32))),
            rel("v1.3.1", true, "2026-10-18T07:37:59Z", "ShaderGlass-1.3.1-beta-win-x64.zip", Some(d)),
            {"tag_name": "v9.9.9", "draft": true, "prerelease": false, "published_at": "2027-01-01T00:00:00Z", "assets": []},
            rel("v1.2.3", false, "2025-12-07T06:23:05Z", "ShaderGlass-1.2.3.1-win-x64.zip", Some(&"92".repeat(32))),
        ])
    }

    #[test]
    fn newest_takes_prereleases_stable_does_not_drafts_never() {
        let n = select(&fixture(), &Channel::Newest, &pattern(), REPO).unwrap();
        assert_eq!(
            (n.tag.as_str(), n.prerelease, n.asset.name.as_str()),
            ("v1.3.1", true, "ShaderGlass-1.3.1-beta-win-x64.zip")
        );
        assert_eq!(
            n.asset.sha256,
            "1677879ad8c20405e1022a26679bda9af07ee11d99a45c0734760c4bd88c70d5"
        );
        let s = select(&fixture(), &Channel::Stable, &pattern(), REPO).unwrap();
        assert_eq!(s.tag, "v1.3.0", "stable skips the pre-release");
        assert!(s
            .asset
            .url
            .starts_with("https://github.com/mausimus/ShaderGlass/releases/download/v1.3.0/"));
    }

    #[test]
    fn newest_release_without_a_verifiable_asset_fails_loudly() {
        let mut f = fixture();
        f.as_array_mut().unwrap().push(rel(
            "v1.4.0",
            true,
            "2026-11-01T00:00:00Z",
            "ShaderGlass-1.4.0-win-x64.zip",
            None,
        ));
        let e = select(&f, &Channel::Newest, &pattern(), REPO).unwrap_err();
        assert!(
            e.contains("v1.4.0") && e.contains("no sha256 digest"),
            "{e}"
        );
        // ...and does not fall back to v1.3.1.
        let mut two = fixture();
        let mut r = rel(
            "v1.4.0",
            false,
            "2026-11-01T00:00:00Z",
            "ShaderGlass-1.4.0-win-x64.zip",
            Some(&"ab".repeat(32)),
        );
        r["assets"].as_array_mut().unwrap().push(json!({"name": "ShaderGlass-1.4.0-arm-win-x64.zip", "digest": "sha256:00",
            "browser_download_url": format!("https://github.com/{REPO}/releases/download/v1.4.0/b.zip")}));
        two.as_array_mut().unwrap().push(r);
        assert!(select(&two, &Channel::Stable, &pattern(), REPO)
            .unwrap_err()
            .contains("2 assets match"));
        let mut foreign = fixture();
        foreign[1]["assets"][0]["browser_download_url"] =
            json!("https://evil.example/ShaderGlass-1.3.1-beta-win-x64.zip");
        assert!(select(&foreign, &Channel::Newest, &pattern(), REPO)
            .unwrap_err()
            .contains("not under"));
        assert!(select(
            &json!({"message": "API rate limit exceeded"}),
            &Channel::Newest,
            &pattern(),
            REPO
        )
        .is_err());
        assert!(select(&json!([]), &Channel::Newest, &pattern(), REPO)
            .unwrap_err()
            .contains("no published release"));
    }

    #[test]
    fn heavy_lock_prefers_the_override_then_the_ssot_then_the_work_root() {
        let d = tempfile::tempdir().unwrap();
        let ssot = d.path().join("heavy.lock").display().to_string();
        let work = d.path().join("work");
        assert_eq!(heavy_lock(Some("/run/x.lock"), &ssot, &work), "/run/x.lock");
        assert_eq!(
            heavy_lock(Some("relative.lock"), &ssot, &work),
            ssot,
            "a relative override is ignored"
        );
        assert_eq!(heavy_lock(None, &ssot, &work), ssot);
        let missing = d
            .path()
            .join("no/such/dir/heavy.lock")
            .display()
            .to_string();
        assert_eq!(
            heavy_lock(None, &missing, &work),
            work.join("heavy.lock").display().to_string()
        );
    }

    #[test]
    fn the_builder_follows_the_hosts_fedora_release_not_the_mios_version() {
        let mios = "NAME=\"MiOS\"\nVERSION=\"0.3.0\"\nID=mios\nID_LIKE=\"fedora coreos\"\nVERSION_ID=\"44\"\nIMAGE_VERSION=\"0.3.0\"\nPLATFORM_ID=\"platform:f44\"\n";
        assert_eq!(fedora_release(mios).unwrap(), "44");
        assert_eq!(fedora_release("ID=fedora\nVERSION_ID=45\n").unwrap(), "45");
        assert_eq!(
            fedora_release("ID=fedora\nVERSION_ID=45\nPLATFORM_ID=\"platform:f45\"\n").unwrap(),
            "45"
        );
        // Negative controls: a rebranded VERSION_ID alone, another distribution, a malformed platform.
        assert!(fedora_release("ID=mios\nVERSION_ID=\"0.3.0\"\n").is_err());
        assert!(fedora_release("ID=ubuntu\nVERSION_ID=\"22.04\"\n").is_err());
        assert!(fedora_release("PLATFORM_ID=\"platform:el9\"\nID=rhel\n").is_err());
        assert!(fedora_release("PLATFORM_ID=platform:f4x\n").is_err());
    }

    #[test]
    fn github_repo_urls() {
        assert_eq!(
            github_repo("https://github.com/mausimus/ShaderGlass").unwrap(),
            REPO
        );
        assert_eq!(
            github_repo("https://github.com/mausimus/ShaderGlass.git/").unwrap(),
            REPO
        );
        for bad in [
            "http://github.com/a/b",
            "https://gitlab.com/a/b",
            "https://github.com/a",
            "https://github.com/a/b/c",
            "https://github.com/a/b;x",
        ] {
            assert!(github_repo(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn winecap_must_be_a_winelib_x86_64_object() {
        let mut elf = vec![0u8; 128];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[16] = 3;
        elf[18] = 62;
        let mut good = elf.clone();
        good.extend_from_slice(b"\0libpipewire-0.3.so.0\0__wine_spec_nt_header\0");
        assert!(check_winecap(&good).is_ok());
        assert!(check_winecap(&elf)
            .unwrap_err()
            .contains("__wine_spec_nt_header"));
        let mut pe = good.clone();
        pe[..2].copy_from_slice(b"MZ");
        assert!(
            check_winecap(&pe).is_err(),
            "a PE dll is not what WineCap.dll must be"
        );
        let mut arm = good;
        arm[18] = 183;
        assert!(check_winecap(&arm).is_err());
    }

    #[test]
    fn the_root_step_keeps_the_destination_it_was_given() {
        let tree = Path::new("/var/lib/mios-build/shaderglass/stage/run-1-2/tree");
        let def = Path::new("/usr/local/lib/mios/shaderglass");
        assert_eq!(
            root_step("/usr/bin/miosd", tree, def, def),
            "sudo /usr/bin/miosd shaderglass install --from-stage /var/lib/mios-build/shaderglass/stage/run-1-2/tree"
        );
        // A --dest the operator chose: the root step installs there, not into the default.
        let custom = root_step("/usr/bin/miosd", tree, Path::new("/opt/sg it's"), def);
        assert!(
            custom.ends_with(r" --dest '/opt/sg it'\''s'"),
            "quoted for the shell: {custom}"
        );
    }

    #[test]
    fn a_read_only_destination_is_refused_before_anything_is_fetched() {
        let d = tempfile::tempdir().unwrap();
        assert!(!read_only_fs(d.path()), "a temp directory is writable");
        assert!(
            !read_only_fs(&d.path().join("not/yet/there")),
            "a missing path answers for its nearest existing ancestor"
        );
        let usr = Path::new("/usr/lib/mios/shaderglass");
        let e = refuse_read_only(usr, |p| {
            p.starts_with("/usr") && !p.starts_with("/usr/local")
        })
        .unwrap_err();
        assert!(
            e.contains("read-only")
                && e.contains("update_dir")
                && e.contains(&usr.display().to_string()),
            "{e}"
        );
        assert!(
            refuse_read_only(Path::new("/usr/local/lib/mios/shaderglass"), |p| p
                .starts_with("/usr")
                && !p.starts_with("/usr/local"))
            .is_ok()
        );
        assert!(refuse_read_only(&d.path().join("sg"), read_only_fs).is_ok());
    }

    #[test]
    fn a_kept_stage_keeps_only_its_tree() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let work = d.path().join("run-1-2");
        let pack = work.join("src/.git/objects/pack");
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::write(pack.join("pack-1.pack"), b"x").unwrap();
        std::fs::set_permissions(
            pack.join("pack-1.pack"),
            std::fs::Permissions::from_mode(0o444),
        )
        .unwrap();
        std::fs::create_dir_all(work.join("tree")).unwrap();
        std::fs::write(work.join("tree/INSTALLED.json"), b"{}").unwrap();
        std::fs::write(work.join("ShaderGlass-9.9.9-win-x64.zip"), b"zip").unwrap();
        std::fs::write(work.join("releases.json"), b"[]").unwrap();
        prune_run_dir(&work);
        let left: Vec<_> = std::fs::read_dir(&work)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["tree"], "the clone and the zip are gone");
        assert!(work.join("tree/INSTALLED.json").exists());
    }

    #[test]
    fn stage_install_reverifies_and_keeps_the_previous_tree() {
        let d = tempfile::tempdir().unwrap();
        let tree = d.path().join("tree");
        std::fs::create_dir_all(&tree).unwrap();
        let files = [
            ("ShaderGlass.exe", b"MZexe".as_slice()),
            ("WineCap.dll", b"elf".as_slice()),
            ("LICENSE", b"GPL".as_slice()),
        ];
        let mut map = serde_json::Map::new();
        for (n, b) in files {
            std::fs::write(tree.join(n), b).unwrap();
            map.insert(n.into(), json!(sha256_hex(b)));
        }
        std::fs::write(
            tree.join("INSTALLED.json"),
            json!({"release": {"tag": "v1"}, "files": map}).to_string(),
        )
        .unwrap();
        let dest = d.path().join("shaderglass");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("old"), b"old").unwrap();
        let msg = install_stage(&tree, &dest).unwrap();
        assert!(msg.contains("v1"), "{msg}");
        assert_eq!(
            std::fs::read(dest.join("ShaderGlass.exe")).unwrap(),
            b"MZexe"
        );
        assert!(
            d.path().join("shaderglass.prev/old").exists(),
            "previous tree kept"
        );
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(dest.join("WineCap.dll"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
        assert_eq!(
            std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
            0o755
        );
        // A staged file changed after staging: refused, the installed tree stays.
        std::fs::write(tree.join("WineCap.dll"), b"tampered").unwrap();
        assert!(install_stage(&tree, &dest)
            .unwrap_err()
            .contains("INTEGRITY"));
        assert_eq!(std::fs::read(dest.join("WineCap.dll")).unwrap(), b"elf");
    }

    fn vendor_doc() -> Toml {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../usr/share/mios/mios.toml");
        std::fs::read_to_string(path).unwrap().parse().unwrap()
    }

    fn set(doc: &mut Toml, path: &[&str], v: Toml) {
        let mut cur = doc;
        for p in &path[..path.len() - 1] {
            cur = &mut cur[*p];
        }
        cur.as_table_mut()
            .unwrap()
            .insert(path[path.len() - 1].to_owned(), v);
    }

    #[test]
    fn the_vendor_pin_is_the_release_the_image_bakes() {
        let doc = vendor_doc();
        let cfg = Config::from_ssot(&doc).unwrap();
        assert!(cfg.bake.enabled, "full-profile images bake ShaderGlass");
        assert_eq!(
            cfg.bake.source_dir,
            Path::new("/usr/share/mios/sources/shaderglass")
        );
        let pin = Pin::from_ssot(&doc, &cfg, "x86_64").unwrap();
        assert_eq!(pin.table, "build.pins.shaderglass");
        assert_eq!(pin.repo, REPO, "the pin names source_repository");
        assert!(pin.tag.starts_with('v'), "{}", pin.tag);
        assert_eq!(
            pin.asset,
            format!("ShaderGlass-{}-win-x64.zip", &pin.tag[1..])
        );
        assert!(cfg.asset_pattern.is_match(&pin.asset));
        assert_eq!(pin.sha256.len(), 64);
        // Upstream ships x86-64 Windows builds only.
        assert!(Pin::from_ssot(&doc, &cfg, "aarch64")
            .unwrap_err()
            .contains("no ShaderGlass release for aarch64"));
        let pins = ["build", "pins", "shaderglass"];
        let asset = ["build", "pins", "shaderglass", "assets", "x86_64"];
        let bad = |path: &[&str], k: &str, v: &str| {
            let mut d = doc.clone();
            let mut full = path.to_vec();
            full.push(k);
            set(&mut d, &full, Toml::String(v.into()));
            Pin::from_ssot(&d, &cfg, "x86_64").unwrap_err()
        };
        assert!(
            bad(&pins, "repository", "someone/ShaderGlass").contains("pins someone/ShaderGlass")
        );
        assert!(bad(&pins, "version", "1.3 2").contains("release version"));
        assert!(bad(&asset, "sha256", &"A".repeat(64)).contains("64 lowercase hex"));
        assert!(
            bad(&asset, "name", "ShaderGlass-{version}-win-arm64.zip").contains("asset_pattern")
        );
        let mut other = cfg.clone();
        other.bake.pin = "nope".into();
        assert!(Pin::from_ssot(&doc, &other, "x86_64")
            .unwrap_err()
            .contains("[build.pins.nope] is missing"));
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "tag.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn fake_winecap() -> Vec<u8> {
        let mut elf = vec![0u8; 128];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[16] = 3;
        elf[18] = 62;
        elf.extend_from_slice(b"\0libpipewire-0.3.so.0\0__wine_spec_nt_header\0");
        elf
    }

    const PATCH: &str = "diff --git a/WineCap/WineCap.cpp b/WineCap/WineCap.cpp\n--- a/WineCap/WineCap.cpp\n+++ b/WineCap/WineCap.cpp\n@@ -1 +1 @@\n-capture();\n+capture_with_restore_token();\n";

    /// An upstream repository tagged v9.9.9, its release zip, a MiOS patch and a stub make that only succeeds
    /// on the patched source (copying `built` in as WineCap.dll): everything `bake` takes, under `d`.
    struct Bench {
        cfg: Config,
        pin: Pin,
        opts: BakeOpts,
        commit: String,
        zip_winecap: Vec<u8>,
    }

    fn bench(d: &Path, built: &[u8]) -> Bench {
        let up = d.join("upstream");
        std::fs::create_dir_all(up.join("WineCap")).unwrap();
        git(&up, &["init", "-q"]);
        std::fs::write(up.join("WineCap/WineCap.cpp"), "capture();\n").unwrap();
        std::fs::write(up.join("WineCap/Makefile"), "all:\n").unwrap();
        std::fs::write(
            up.join("LICENSE"),
            "GNU GENERAL PUBLIC LICENSE\nVersion 3\n",
        )
        .unwrap();
        git(&up, &["add", "-A"]);
        git(&up, &["commit", "-q", "-m", "release"]);
        git(&up, &["tag", "-a", "v9.9.9", "-m", "v9.9.9"]);
        let commit = git(&up, &["rev-parse", "v9.9.9^{}"]);
        // A later commit on the branch: the bake must take the tag, not the tip.
        std::fs::write(up.join("WineCap/WineCap.cpp"), "unreleased();\n").unwrap();
        git(&up, &["commit", "-q", "-am", "after the release"]);

        let patch_root = d.join("mios");
        let rel = "usr/share/mios/shaderglass/patches/winecap-test.patch";
        std::fs::create_dir_all(patch_root.join(rel).parent().unwrap()).unwrap();
        std::fs::write(patch_root.join(rel), PATCH).unwrap();

        let dll = d.join("built-WineCap.dll");
        std::fs::write(&dll, built).unwrap();
        let make = d.join("make");
        std::fs::write(
            &make,
            format!(
                "#!/bin/sh\nset -e\n[ \"$1\" = -C ] && [ \"$3\" = all ] || exit 64\n[ \"$WINEDEBUG\" = -all ] || exit 65\ngrep -qx 'capture_with_restore_token();' \"$2/WineCap.cpp\" || {{ echo 'unpatched source' >&2; exit 1; }}\ncp '{}' \"$2/WineCap.dll\"\n",
                dll.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&make, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut cfg = Config::from_ssot(&vendor_doc()).unwrap();
        cfg.winecap.source = WinecapSource::Build;
        cfg.winecap.patches = vec![rel.into()];
        let license = cfg.license_markers.join("\n");
        let zip_winecap = b"upstream prebuilt WineCap, not ours".to_vec();
        let data = zip::build(&[
            (
                "ShaderGlass.exe",
                b"MZ\x90\x00 release build".as_slice(),
                true,
            ),
            ("LICENSE", license.as_bytes(), true),
            ("README.txt", b"readme".as_slice(), false),
            ("WineCap.dll", zip_winecap.as_slice(), true),
            ("ShaderGlass.exe.asc", b"sig".as_slice(), false),
        ]);
        let asset = "ShaderGlass-9.9.9-win-x64.zip";
        std::fs::create_dir_all(d.join("dl")).unwrap();
        std::fs::write(d.join("dl").join(asset), &data).unwrap();
        let pin = Pin {
            table: "build.pins.shaderglass".into(),
            repo: REPO.into(),
            tag: "v9.9.9".into(),
            asset: asset.into(),
            sha256: sha256_hex(&data),
        };
        let opts = BakeOpts {
            root: d.join("root"),
            archive: d.join("dl").join(asset),
            source_url: format!("file://{}", up.display()),
            patch_root,
            make: make.display().to_string(),
        };
        Bench {
            cfg,
            pin,
            opts,
            commit,
            zip_winecap,
        }
    }

    #[test]
    fn bake_installs_the_pinned_release_with_its_corresponding_source() {
        let d = tempfile::tempdir().unwrap();
        let elf = fake_winecap();
        let b = bench(d.path(), &elf);
        let msg = bake(&b.cfg, &b.pin, &b.opts).unwrap();
        assert!(msg.contains("v9.9.9") && msg.contains(&b.commit), "{msg}");

        let root = &b.opts.root;
        let tree = root.join("usr/lib/mios/shaderglass");
        assert_eq!(
            std::fs::read(tree.join("WineCap.dll")).unwrap(),
            elf,
            "WineCap is the one built from the patched tag, not the release's prebuilt one"
        );
        assert_eq!(
            std::fs::read(tree.join("ShaderGlass.exe")).unwrap(),
            b"MZ\x90\x00 release build"
        );
        assert!(tree.join("LICENSE").exists() && tree.join("README.txt").exists());
        assert!(
            !tree.join("ShaderGlass.exe.asc").exists(),
            "only install_files"
        );
        assert!(
            !root.join("usr/lib/mios/shaderglass.prev").exists(),
            "an image carries one tree"
        );
        let rec: Json =
            serde_json::from_slice(&std::fs::read(tree.join("INSTALLED.json")).unwrap()).unwrap();
        assert_eq!(rec["resolved_by"], "miosd shaderglass bake");
        assert_eq!(rec["pin"], "build.pins.shaderglass");
        assert_eq!(rec["release"]["tag"], "v9.9.9");
        assert_eq!(rec["release"]["asset"]["sha256"], b.pin.sha256.as_str());
        assert_eq!(rec["source_commit"], b.commit.as_str());
        assert_eq!(rec["winecap"]["source"], "build");
        assert_eq!(
            rec["files"]["WineCap.dll"],
            sha256_hex(&elf).as_str(),
            "{rec}"
        );
        assert_ne!(sha256_hex(&elf), sha256_hex(&b.zip_winecap));

        // GPL-3 section 6: the tag's source exactly as upstream tagged it, and the patches applied to it.
        let src = root.join("usr/share/mios/sources/shaderglass");
        let archive = src.join("ShaderGlass-v9.9.9.tar.gz");
        let bytes = std::fs::read(&archive).unwrap();
        assert_eq!(
            rec["corresponding_source"]["sha256"],
            sha256_hex(&bytes).as_str()
        );
        assert_eq!(
            rec["corresponding_source"]["dir"],
            "/usr/share/mios/sources/shaderglass"
        );
        assert_eq!(
            std::fs::read_to_string(src.join("patches/winecap-test.patch")).unwrap(),
            PATCH
        );
        let about: Json =
            serde_json::from_slice(&std::fs::read(src.join("SOURCE.json")).unwrap()).unwrap();
        assert_eq!(about["commit"], b.commit.as_str());
        assert_eq!(about["patches"][0]["file"], "patches/winecap-test.patch");
        let x = d.path().join("x");
        std::fs::create_dir_all(&x).unwrap();
        assert!(Command::new("tar")
            .arg("-xzf")
            .arg(&archive)
            .arg("-C")
            .arg(&x)
            .status()
            .unwrap()
            .success());
        let unpacked = x.join("ShaderGlass-v9.9.9");
        assert_eq!(
            std::fs::read_to_string(unpacked.join("WineCap/WineCap.cpp")).unwrap(),
            "capture();\n",
            "the archive is the tagged commit, unpatched"
        );
        assert!(Command::new("git")
            .arg("-C")
            .arg(&unpacked)
            .args(["apply", "--check"])
            .arg(src.join("patches/winecap-test.patch"))
            .status()
            .unwrap()
            .success());

        // The launcher runs the baked tree when no update is installed.
        let mut host = b.cfg.clone();
        host.install_dir = tree.clone();
        host.update_dir = root.join("usr/local/lib/mios/shaderglass");
        let active = super::super::active_tree(&host).expect("the baked tree is in use");
        assert_eq!(active.dir, tree);
        assert_eq!(active.origin, super::super::Origin::Image);
        assert_eq!(active.tag().as_deref(), Some("v9.9.9"));

        // Baking again replaces both directories whole.
        std::fs::write(src.join("stale"), b"x").unwrap();
        bake(&b.cfg, &b.pin, &b.opts).unwrap();
        assert!(!src.join("stale").exists());
        assert!(!root.join("usr/lib/mios/shaderglass.prev").exists());
    }

    #[test]
    fn bake_takes_the_releases_winecap_when_told_to() {
        let d = tempfile::tempdir().unwrap();
        let mut b = bench(d.path(), b"never built");
        b.cfg.winecap.source = WinecapSource::Release;
        let prebuilt = fake_winecap();
        let data = zip::build(&[
            ("ShaderGlass.exe", b"MZ release".as_slice(), true),
            (
                "LICENSE",
                b"GNU GENERAL PUBLIC LICENSE\nVersion 3".as_slice(),
                true,
            ),
            ("WineCap.dll", prebuilt.as_slice(), true),
        ]);
        std::fs::write(&b.opts.archive, &data).unwrap();
        b.pin.sha256 = sha256_hex(&data);
        b.opts.make = "/nonexistent/make".into();
        bake(&b.cfg, &b.pin, &b.opts).unwrap();
        let tree = b.opts.root.join("usr/lib/mios/shaderglass");
        assert_eq!(std::fs::read(tree.join("WineCap.dll")).unwrap(), prebuilt);
        let src = b.opts.root.join("usr/share/mios/sources/shaderglass");
        assert!(src.join("ShaderGlass-v9.9.9.tar.gz").exists());
        assert_eq!(
            std::fs::read_dir(src.join("patches")).unwrap().count(),
            0,
            "no patch was used, none is shipped"
        );
    }

    #[test]
    fn a_bake_that_fails_leaves_the_image_untouched() {
        let cases: Vec<(&str, Box<dyn Fn(&mut Bench, &Path)>, &str)> = vec![
            (
                "archive digest",
                Box::new(|b, _| b.pin.sha256 = "0".repeat(64)),
                "INTEGRITY",
            ),
            (
                "archive name",
                Box::new(|b, _| b.pin.asset = "ShaderGlass-9.9.8-win-x64.zip".into()),
                "pinned asset",
            ),
            (
                "tag",
                Box::new(|b, _| b.pin.tag = "v0.0.1".into()),
                "not advertised",
            ),
            (
                "stale patch",
                Box::new(|b, _| {
                    std::fs::write(
                        b.opts.patch_root.join(&b.cfg.winecap.patches[0]),
                        PATCH.replace("-capture();", "-capture_v2();"),
                    )
                    .unwrap()
                }),
                "no longer applies",
            ),
            (
                "make",
                Box::new(|b, d| {
                    let f = d.join("false-make");
                    std::fs::write(&f, "#!/bin/sh\nexit 2\n").unwrap();
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
                    b.opts.make = f.display().to_string();
                }),
                "WineCap all failed",
            ),
            (
                "not winelib",
                Box::new(|_, d| {
                    std::fs::write(d.join("built-WineCap.dll"), b"MZ a PE dll").unwrap()
                }),
                "ELF",
            ),
        ];
        for (what, change, want) in cases {
            let d = tempfile::tempdir().unwrap();
            let mut b = bench(d.path(), &fake_winecap());
            change(&mut b, d.path());
            let e = bake(&b.cfg, &b.pin, &b.opts).unwrap_err();
            assert!(e.contains(want), "{what}: {e}");
            assert!(
                !b.opts.root.exists(),
                "{what}: nothing under the image root"
            );
        }
    }
}
