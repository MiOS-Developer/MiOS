// AI-hint: Builds the Windows MiOS Portal app folder from the latest upstream Windows release and the rendered product tree, and verifies a built folder against both.
// AI-related: usr/libexec/mios/mios-portal-winpack, usr/libexec/mios/mios-portal-tree, usr/libexec/mios/mios-dotfiles-render, usr/share/mios/mios.toml
use crate::support::{self, at, Json};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-portal-winpack", main)];

const USAGE: &str = "usage: mios-portal-winpack [-h] {build,verify} ...";
const HELP: &str = "
Build and verify the Windows MiOS Portal app folder.

  mios-portal-winpack build --out DIR [--package FILE] [--home-url URL | --allow-local-home] [--root MIOS_ROOT]
  mios-portal-winpack verify --dir DIR [--root MIOS_ROOT]

build   takes the latest release's Windows package (or --package), checks it against that release's SHA256SUMS and
        writes DIR/app (the install folder), DIR/package (the verified package) and DIR/manifest.json.
        --out must be absent or empty. The Windows home page is --home-url, else [desktop.portal.gecko].home_url_windows,
        else home_url_form with this host's MagicDNS suffix; with none of them the build fails, unless
        --allow-local-home keeps home_url (which Windows refuses).
verify  derives DIR/app again from DIR/package, the recorded home URL and the current tree, offline, and fails on any
        missing, extra or different file.";

const TREE: &str = "src/mios-portal";
const APP: &str = "app";
const PACKAGE: &str = "package";
const MANIFEST: &str = "manifest.json";

// Where the browser engine reads each thing in a packaged build: layout facts, not settings.
const OMNI: &str = "browser/omni.ja";
const BRANDING_DIR: &str = "chrome/browser/content/branding/";
const BRANDING_PREFS: &str = "defaults/preferences/firefox-branding.js";
const SHARED_CSS: &str = "chrome/browser/skin/classic/browser/browser-shared.css";
const SHARED_INC: &str = "src/browser/themes/custom/shared/shared.inc.css";
const ICON_DIR: &str = "browser/chrome/icons/default/";
const APP_PREFS_DIR: &str = "browser/defaults/preferences/";
const POLICIES: &str = "distribution/policies.json";
/// Read instead of the compiled-in app data when `-app <this file>` is the first argument.
const APP_INI: &str = "browser/application.ini";
const UPSTREAM_INI: &str = "application.ini";
const DIST_INI: &str = "distribution/distribution.ini";
const CHANNEL_PREFS: &str = "defaults/pref/channel-prefs.js";
const HOME_BY: [&str; 4] = [
    "--home-url",
    "[desktop.portal.gecko].home_url_windows",
    "tailscale",
    "--allow-local-home",
];
/// Characters that Unicode compatibility mapping turns into one of `/?#@:`, so a browser could read another host.
const HOST_LOOKALIKES: &str = "\u{2047}\u{2048}\u{2049}\u{2100}\u{2101}\u{2105}\u{2106}\u{2a74}\u{fe13}\u{fe16}\u{fe55}\u{fe56}\u{fe5f}\u{fe6b}\u{ff03}\u{ff0f}\u{ff1a}\u{ff1f}\u{ff20}";
const LICENSE: &str = "/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */\n\n";

type Res<T> = Result<T, String>;
type Hashes = BTreeMap<String, String>;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

macro_rules! bail {
    ($($message:tt)*) => { return Err(format!($($message)*)) };
}

fn log(text: &str) {
    let _ = writeln!(io::stdout(), "[mios-portal-winpack] {text}");
}

fn regex(pattern: &str) -> Res<Regex> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

fn sha256(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn sha256_file(path: &Path) -> Res<String> {
    let mut hash = Sha256::new();
    let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    io::copy(&mut file, &mut hash).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(format!("{:x}", hash.finalize()))
}

fn utf8<'a>(raw: &'a [u8], label: &str) -> Res<&'a str> {
    std::str::from_utf8(raw).map_err(|e| format!("{label}: {e}"))
}

/// The output of a filter program that must succeed. It ends with this program, so a killed build leaves no download running.
fn filter(argv: &[&str], input: &[u8], label: &str) -> Res<Vec<u8>> {
    use std::os::unix::process::CommandExt;
    let failed = |e: io::Error| format!("{label}: {}: {e}", argv[0]);
    let mut command = Command::new(argv[0]);
    command.args(&argv[1..]).stdin(Stdio::piped());
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    // SAFETY: prctl is a bare system call, safe between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let mut child = command.spawn().map_err(failed)?;
    let pipe = child.stdin.take();
    let done = std::thread::scope(|scope| {
        // A program that stops reading early says why by its status.
        scope.spawn(move || pipe.map(|mut pipe| pipe.write_all(input)));
        child.wait_with_output()
    });
    let done = done.map_err(failed)?;
    if !done.status.success() {
        let said = String::from_utf8_lossy(&done.stderr);
        bail!("{label}: {}: {}", argv[0], said.trim());
    }
    Ok(done.stdout)
}

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn object<K: Into<String>>(rows: impl IntoIterator<Item = (K, Json)>) -> Json {
    Json::Dict(rows.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

fn list<'a>(rows: impl IntoIterator<Item = &'a String>) -> Json {
    Json::List(rows.into_iter().map(text).collect())
}

fn change(from: &[u8], to: &[u8]) -> Json {
    object([("from", text(sha256(from))), ("to", text(sha256(to)))])
}

/// `form` with each `{name}` filled; `{{` and `}}` are braces.
fn fill_form(form: &str, values: &[(&str, &str)]) -> Res<String> {
    let mut out = String::new();
    let mut rest = form;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        let (brace, tail) = rest[i..].split_at(1);
        rest = if let Some(tail) = tail.strip_prefix(brace) {
            out.push_str(brace);
            tail
        } else {
            let named = tail.split_once('}').filter(|_| brace == "{");
            let (name, tail) = named.ok_or("a single brace")?;
            let value = values.iter().find(|row| row.0 == name);
            out.push_str(value.ok_or_else(|| format!("no value for {{{name}}}"))?.1);
            tail
        };
    }
    Ok(out + rest)
}

fn is_plain(name: &str, extra_first: bool) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    !name.is_empty()
        && name.chars().all(word)
        && (extra_first || name.starts_with(|c: char| c.is_ascii_alphanumeric()))
}

fn is_dns(name: &str) -> bool {
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    name.len() <= 253 && name.split('.').all(label)
}

fn is_sha256(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_release(version: &str) -> bool {
    let parts: Vec<_> = version.split('.').collect();
    let number = |p: &&str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    (2..=3).contains(&parts.len()) && parts.iter().all(number)
}

fn is_relative(path: &str) -> bool {
    !path.contains(['\\', ':']) && path.split('/').all(|part| !["", ".", ".."].contains(&part))
}

/// An https URL that can stand in a JS string and a JSON value unescaped: no credentials, quotes or spaces.
fn is_home(url: &str) -> bool {
    let refused = |c: char| c.is_whitespace() || c.is_control() || "\"'\\<>".contains(c);
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let named = match host.strip_prefix('[') {
        Some(v6) => v6
            .split_once(']')
            .is_some_and(|(ip, _)| ip.parse::<std::net::Ipv6Addr>().is_ok()),
        None => {
            !host.split(':').next().unwrap_or_default().is_empty() && !host.contains(['[', ']'])
        }
    };
    let foreign = |c: char| c == '@' || HOST_LOOKALIKES.contains(c);
    scheme.eq_ignore_ascii_case("https")
        && named
        && !host.contains(foreign)
        && !url.contains(refused)
}

/// Every file below `dir` by its relative path; a link is listed and never followed.
fn walk(dir: &Path) -> Res<BTreeMap<String, PathBuf>> {
    let mut found = BTreeMap::new();
    let mut todo = vec![dir.to_owned()];
    while let Some(here) = todo.pop() {
        let failed = |e: io::Error| format!("{}: {e}", here.display());
        let rows = match fs::read_dir(&here) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            rows => rows.map_err(failed)?,
        };
        for row in rows {
            let row = row.map_err(failed)?;
            if row.file_type().map_err(failed)?.is_dir() {
                todo.push(row.path());
            } else if let Ok(rel) = row.path().strip_prefix(dir) {
                found.insert(rel.to_string_lossy().into_owned(), row.path());
            }
        }
    }
    Ok(found)
}

fn absolute(path: &str) -> Res<PathBuf> {
    let full = std::path::absolute(path).map_err(|e| format!("{path:?}: {e}"))?;
    let mut out = PathBuf::new();
    for part in full.components() {
        if part == Component::ParentDir {
            out.pop();
        } else {
            out.push(part);
        }
    }
    Ok(out)
}

/// `${MIOS_*}` references filled as the installed environment carries them; one left over is an error.
fn expand_refs(merged: &toml::Value, value: &str) -> Res<String> {
    use mios_resolver::{emit, runtime, stack_offset_of};
    if !value.contains("${") {
        return Ok(value.into());
    }
    let mut exports = emit::build_exports_map(merged, stack_offset_of(merged));
    emit::resolve_cross_references(&mut exports);
    runtime::expand_refs_with(value, |name| exports.get(name).cloned())
        .ok()
        .filter(|out| !out.contains("${"))
        .ok_or_else(|| format!("unresolved reference in {value:?}"))
}

/// The settings and the rendered product tree of one MiOS root.
struct Ctx {
    root: PathBuf,
    src: PathBuf,
    merged: toml::Value,
    exe: String,
    omit: BTreeSet<String>,
    /// home_url as the committed tree carries it: that tree is the vendor layer's render, whatever a host layer says.
    local_home: String,
    timeout: i64,
}

struct Home {
    url: String,
    by: String,
}

impl Ctx {
    fn new(root: &str) -> Res<Ctx> {
        let root = absolute(root)?;
        let vendor_toml = root.join("usr/share/mios/mios.toml");
        if !vendor_toml.is_file() {
            bail!(
                "{} is absent -- --root must be a MiOS tree",
                vendor_toml.display()
            );
        }
        let mut ctx = Ctx {
            src: root.join(TREE),
            merged: mios_resolver::resolve_merged(Some(&root), false).map_err(|e| e.to_string())?,
            exe: String::new(),
            omit: BTreeSet::new(),
            local_home: String::new(),
            timeout: 0,
            root,
        };
        for key in ["product_details_url", "archive_url", "artifact_app_name"] {
            ctx.builder(key)?;
        }
        for key in [
            "name",
            "short_name",
            "vendor",
            "brand",
            "icon_source",
            "app_id",
            "binary",
        ] {
            ctx.gecko(key)?;
        }
        for key in ["name", "vendor"] {
            let value = ctx.gecko(key)?;
            if value.contains(|c| "\r\n;#[]=\\/:*?\"<>|".contains(c))
                || value.ends_with('.')
                || value != value.trim()
            {
                bail!("[desktop.portal.gecko].{key} = {value:?} cannot be an application.ini value and a Windows folder name");
            }
        }
        for key in ["binary", "brand", "app_id"] {
            let value = ctx.gecko(key)?;
            if !is_plain(value, false) {
                bail!("[desktop.portal.gecko].{key} = {value:?} must be a plain name");
            }
        }
        for key in [
            "package",
            "install_dir",
            "profile_dir",
            "app_user_model_id",
            "prefs_file",
            "window_icon",
            "home_service",
            "home_url_form",
        ] {
            ctx.win(key)?;
        }
        ctx.names("tailscale_cli").ok_or(
            "[desktop.portal.gecko.windows].tailscale_cli must be a list of CLI names or paths",
        )?;
        let service = ctx.win("home_service")?;
        let served = at(&ctx.merged, "tailscale.services")
            .and_then(|t| t.get(service)?.get("enabled")?.as_bool());
        if served != Some(true) {
            bail!("[desktop.portal.gecko.windows].home_service {service:?} is not an enabled [tailscale.services] Service");
        }
        if !is_dns(service) || service.contains('.') {
            bail!("[desktop.portal.gecko.windows].home_service {service:?} is not a DNS label");
        }
        ctx.positive("tailscale.status", "timeout_ms")?;
        ctx.timeout = ctx.positive("network.retry", "total_timeout_sec")?;
        for key in ["prefs_file", "window_icon"] {
            let value = ctx.win(key)?;
            if !is_plain(value, true) || value == "." || value == ".." {
                bail!("[desktop.portal.gecko.windows].{key} must be a plain file name");
            }
        }
        let omit = ctx.names("omit").unwrap_or_default();
        ctx.omit = omit.iter().cloned().collect();
        if ctx.names("omit").is_none() || ctx.omit.len() != omit.len() {
            bail!("[desktop.portal.gecko.windows].omit must be a list of distinct package paths");
        }
        if let Some(bad) = omit.iter().find(|o| !is_relative(o)) {
            bail!(
                "[desktop.portal.gecko.windows].omit entry {bad:?} is not a relative package path"
            );
        }
        ctx.exe = format!("{}.exe", ctx.builder("artifact_app_name")?);
        let vital = [
            &ctx.exe,
            OMNI,
            UPSTREAM_INI,
            CHANNEL_PREFS,
            "xul.dll",
            "mozglue.dll",
        ];
        if let Some(file) = vital.iter().find(|file| ctx.omit.contains(**file)) {
            bail!("[desktop.portal.gecko.windows].omit names a file the browser cannot start without: {file}");
        }
        if !ctx.src.join("install").is_dir() {
            bail!(
                "{}/install is absent -- render it with mios-dotfiles-render render",
                ctx.src.display()
            );
        }
        let mut vendor =
            mios_resolver::layers::merge_layer_files(&[vendor_toml]).map_err(|e| e.to_string())?;
        mios_resolver::ports::derive_ports(&mut vendor);
        let home = at(&vendor, "desktop.portal.gecko.home_url").and_then(toml::Value::as_str);
        ctx.local_home = expand_refs(&vendor, home.unwrap_or_default())
            .map_err(|e| format!("[desktop.portal.gecko].home_url: {e}"))?;
        if ctx.local_home.is_empty() {
            bail!("[desktop.portal.gecko].home_url is missing");
        }
        Ok(ctx)
    }

    fn setting(&self, table: &str, key: &str) -> Res<&str> {
        at(&self.merged, table)
            .and_then(|t| t.get(key)?.as_str())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format!("[{table}].{key} is missing"))
    }
    fn builder(&self, key: &str) -> Res<&str> {
        self.setting("desktop.portal.builder", key)
    }
    fn gecko(&self, key: &str) -> Res<&str> {
        self.setting("desktop.portal.gecko", key)
    }
    fn win(&self, key: &str) -> Res<&str> {
        self.setting("desktop.portal.gecko.windows", key)
    }
    /// A list of non-empty strings of the Windows table.
    fn names(&self, key: &str) -> Option<Vec<String>> {
        let rows = at(&self.merged, "desktop.portal.gecko.windows")?.get(key)?;
        let rows = rows.as_array()?.iter();
        rows.map(|row| row.as_str().filter(|s| !s.is_empty()).map(str::to_owned))
            .collect()
    }
    fn positive(&self, table: &str, key: &str) -> Res<i64> {
        at(&self.merged, table)
            .and_then(|t| t.get(key)?.as_integer())
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("[{table}].{key} must be a positive integer"))
    }

    /// The committed render must be the settings' render, judged on the vendor layer alone.
    fn check_render(&self) -> Res<()> {
        let prefix = format!("{TREE}/");
        let renders_here = |surface: &toml::Value| {
            let target = surface.get("target").and_then(toml::Value::as_str);
            target.is_some_and(|t| t.starts_with(&prefix))
        };
        let registry = at(&self.merged, "dotfiles.registry").and_then(toml::Value::as_table);
        let surfaces: Vec<_> = registry
            .into_iter()
            .flatten()
            .filter(|row| renders_here(row.1))
            .map(|row| row.0)
            .collect();
        if surfaces.is_empty() {
            bail!("no [dotfiles.registry.*] surface renders into {prefix}");
        }
        let renderer = self.root.join("usr/libexec/mios/mios-dotfiles-render");
        let mut command = if renderer.is_file() {
            Command::new(&renderer)
        } else {
            let mut own = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
            own.args(["run", "mios-dotfiles-render"]);
            own
        };
        let status = command
            .arg("check")
            .args(surfaces)
            .env("MIOS_THEME_ROOT", &self.root)
            .env("MIOS_TOML_ROOT", &self.root)
            .env(
                "MIOS_VENDOR_TOML",
                self.root.join("usr/share/mios/mios.toml"),
            )
            .env("MIOS_HOST_TOML", "/dev/null.toml")
            .env("MIOS_USER_TOML", "/dev/null.toml")
            .env_remove("MIOS_TOML")
            .stdout(Stdio::null())
            .status()
            .map_err(|e| format!("{}: {e}", renderer.display()))?;
        if !status.success() {
            bail!("the committed product tree drifted from the SSOT (mios-dotfiles-render check)");
        }
        Ok(())
    }

    /// One rendered product file with its version sentinel filled, as the Linux build fills it; binary files pass as they are.
    fn product(&self, rel: &str, version: &str) -> Res<Vec<u8>> {
        let raw = fs::read(self.src.join(rel)).map_err(|e| format!("{TREE}/{rel}: {e}"))?;
        if raw[..raw.len().min(8192)].contains(&0) {
            return Ok(raw);
        }
        let new = utf8(&raw, rel)?.replace("@BUILD:firefox_version@", version);
        if let Some(left) = regex("@BUILD:[a-z0-9_]+@")?.find(&new) {
            bail!(
                "{rel} needs {} but the resolved versions do not carry it",
                left.as_str()
            );
        }
        if regex("@MIOS:[a-z0-9_.-]+@")?.is_match(&new) {
            bail!("{rel} still carries an unrendered @MIOS:...@ token");
        }
        Ok(new.into_bytes())
    }

    fn branding_prefs(&self, version: &str) -> Res<Vec<u8>> {
        let brand = self.gecko("brand")?;
        self.product(
            &format!("src/browser/branding/{brand}/pref/firefox-branding.js"),
            version,
        )
    }

    fn source_commit(&self) -> Json {
        let root = self.root.to_string_lossy();
        support::run(
            &["git", "-C", &root, "rev-parse", "HEAD"],
            None,
            Some(Duration::from_secs(30)),
        )
        .ok()
        .filter(|done| done.code == 0)
        .map(|done| String::from_utf8_lossy(&done.stdout).trim().to_owned())
        .filter(|sha| (40..=64).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit()))
        .map_or(Json::Null, Json::Str)
    }

    /// GET `url` to `dest`, or return it. The time limit is on connecting and on silence, not on the whole transfer.
    fn fetch(&self, url: &str, dest: Option<&Path>) -> Res<Vec<u8>> {
        let limit = self.timeout.to_string();
        let dest = dest.map(Path::to_string_lossy);
        let mut argv = vec!["curl", "-q", "-gfsSL", "--connect-timeout", &limit];
        argv.extend(["--speed-limit", "1", "--speed-time", &limit]);
        if let Some(path) = &dest {
            argv.extend(["-o", path]);
        }
        argv.extend(["--url", url]);
        filter(&argv, b"", url)
    }

    fn latest_version(&self) -> Res<String> {
        let base = self.builder("product_details_url")?.trim_end_matches('/');
        let url = format!("{base}/firefox_versions.json");
        let doc = Json::parse(&String::from_utf8_lossy(&self.fetch(&url, None)?)).ok();
        let version = doc
            .as_ref()
            .and_then(|d| d.get("LATEST_FIREFOX_VERSION")?.as_str())
            .ok_or_else(|| format!("product-details has no LATEST_FIREFOX_VERSION ({url})"))?;
        if !is_release(version) {
            bail!("latest version {version:?} is not a release version");
        }
        Ok(version.into())
    }

    fn package_path(&self, version: &str) -> Res<String> {
        let app = self.builder("artifact_app_name")?;
        let rel = fill_form(self.win("package")?, &[("app", app), ("version", version)])
            .map_err(|e| format!("[desktop.portal.gecko.windows].package: {e}"))?;
        if rel.starts_with('/') || rel.split('/').any(|part| part == "..") {
            bail!("[desktop.portal.gecko.windows].package expands to an unsafe path {rel:?}");
        }
        Ok(rel)
    }

    fn release_url(&self, version: &str, rel: &str) -> Res<String> {
        let base = self.builder("archive_url")?.trim_end_matches('/');
        let mut url = format!("{base}/releases/{version}/");
        for byte in rel.bytes() {
            if byte.is_ascii_alphanumeric() || b"/_.-~".contains(&byte) {
                url.push(byte as char);
            } else {
                url.push_str(&format!("%{byte:02X}"));
            }
        }
        Ok(url)
    }

    /// The one checksum the release lists for the package.
    fn listed_sha256(&self, sums_url: &str, rel: &str) -> Res<String> {
        let sums = self.fetch(sums_url, None)?;
        let sums = String::from_utf8_lossy(&sums);
        let mut found = sums.lines().filter_map(|line| {
            let (hash, name) = line.trim().split_once(char::is_whitespace)?;
            (name.trim() == rel).then(|| hash.to_lowercase())
        });
        match (found.next(), found.next()) {
            (Some(hash), None) if is_sha256(&hash) => Ok(hash),
            _ => Err(format!("{sums_url} has no single sha256 entry for {rel}")),
        }
    }

    /// The MagicDNS suffix and the CLI entry that named it, or what each CLI that exists here answered.
    fn magicdns_suffix(&self) -> Res<Result<(String, String), Vec<String>>> {
        let limit = Duration::from_millis(self.positive("tailscale.status", "timeout_ms")? as u64);
        let mut wanted = self.names("tailscale_cli").unwrap_or_default();
        let host_cli = at(&self.merged, "tailscale.status.windows_cli");
        wanted.extend(host_cli.and_then(|v| v.as_str().map(str::to_owned)));
        let (mut seen, mut tried) = (BTreeSet::new(), Vec::new());
        for want in wanted {
            let Some(path) = expand_windows(&want)?.and_then(|path| find_program(&path)) else {
                continue;
            };
            if !seen.insert(path.clone()) {
                continue;
            }
            let failure = match support::run(
                &[&path.to_string_lossy(), "status", "--json"],
                None,
                Some(limit),
            ) {
                Err(e) => e.to_string(),
                Ok(done) if done.timed_out => format!("no answer in {} ms", limit.as_millis()),
                Ok(done) if done.code != 0 => format!("exit {}", done.code),
                Ok(done) => match Json::parse(&String::from_utf8_lossy(&done.stdout)) {
                    Ok(doc @ Json::Dict(_)) => {
                        let named = |d: &Json| {
                            d.get("MagicDNSSuffix")
                                .and_then(Json::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                        };
                        let suffix = named(&doc)
                            .or_else(|| named(doc.get("CurrentTailnet")?))
                            .unwrap_or_default();
                        let suffix = suffix.trim().trim_end_matches('.').to_lowercase();
                        if suffix.contains('.') && is_dns(&suffix) {
                            return Ok(Ok((suffix, want)));
                        }
                        "no MagicDNSSuffix (logged out, or MagicDNS off)".into()
                    }
                    _ => "status is not JSON".into(),
                },
            };
            tried.push(format!("{want}: {failure}"));
        }
        Ok(Err(tried))
    }

    fn resolve_home(&self, given: Option<&str>, allow_local: bool) -> Res<Home> {
        let home = |url: String, by: String| Ok(Home { url, by });
        if let Some(url) = given {
            if !is_home(url) {
                bail!("--home-url {url:?} is not an https URL");
            }
            return home(url.into(), HOME_BY[0].into());
        }
        if let Ok(own) = self.gecko("home_url_windows") {
            let url = expand_refs(&self.merged, own).map_err(|e| format!("{}: {e}", HOME_BY[1]))?;
            if !is_home(&url) {
                bail!("{} {url:?} is not an https URL", HOME_BY[1]);
            }
            return home(url, HOME_BY[1].into());
        }
        match self.magicdns_suffix()? {
            Ok((suffix, cli)) => {
                let label = self.win("home_service")?;
                let form = "[desktop.portal.gecko.windows].home_url_form";
                let values = [("label", label), ("suffix", suffix.as_str())];
                let url = fill_form(self.win("home_url_form")?, &values)
                    .map_err(|e| format!("{form}: {e}"))?;
                if !is_home(&url) {
                    bail!("{form} makes {url:?}, not an https URL");
                }
                home(url, format!("tailscale ({cli}): MagicDNSSuffix"))
            }
            Err(_) if allow_local => home(self.local_home.clone(), HOME_BY[3].into()),
            Err(tried) => {
                let tried = match tried.is_empty() {
                    true => "no tailscale CLI found".into(),
                    false => tried.join("; "),
                };
                Err(format!("no Windows home URL: give --home-url, set [desktop.portal.gecko].home_url_windows, or run where a tailscale CLI names the MagicDNS suffix (tried: {tried}). The Windows app cannot reach {} (the WSL relay refuses it); --allow-local-home builds with it anyway", self.local_home))
            }
        }
    }

    /// The home URL a manifest records, checked without asking tailscale.
    fn recorded_home(&self, home: &Json) -> Res<Home> {
        let field = |key| home.get(key).and_then(Json::as_str);
        let (Json::Dict(rows), Some(url), Some(by)) = (home, field("url"), field("resolved_by"))
        else {
            bail!("{MANIFEST}: windows.home must be {{url, resolved_by}}");
        };
        if rows.len() != 2 {
            bail!("{MANIFEST}: windows.home must be {{url, resolved_by}}");
        }
        let known = |b: &&str| by == *b || by.starts_with(&format!("{b} "));
        if !HOME_BY.iter().any(known) {
            bail!(
                "{MANIFEST}: windows.home.resolved_by {by:?} is not one of {}",
                HOME_BY.join(", ")
            );
        }
        if by == HOME_BY[3] {
            if url != self.local_home {
                bail!("{MANIFEST}: windows.home.url {url:?} is not home_url, which --allow-local-home keeps");
            }
        } else if !is_home(url) {
            bail!("{MANIFEST}: windows.home.url {url:?} is not an https URL");
        }
        Ok(Home {
            url: url.into(),
            by: by.into(),
        })
    }
}

/// %VAR% references filled from the environment; None when one is unset, as that candidate does not exist here.
fn expand_windows(path: &str) -> Res<Option<String>> {
    let mut missing = path.is_empty();
    let out = regex("%([A-Za-z_][A-Za-z0-9_()]*)%")?.replace_all(path, |m: &regex::Captures| {
        let value = std::env::var(&m[1]).unwrap_or_default();
        missing |= value.is_empty();
        value
    });
    Ok((!missing).then(|| out.into_owned()))
}

fn find_program(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let runs = |path: &PathBuf| {
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if name.contains(['/', '\\']) {
        return Some(PathBuf::from(name)).filter(runs);
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(runs)
}

/// The offset and length of each entry of a Mozilla archive: "MAR1", the index offset, the blobs, then the index of
/// offset, length, mode and NUL-terminated name, all big-endian.
fn mar_entries(path: &Path) -> Res<BTreeMap<String, (u64, u64)>> {
    let label = path.display();
    let failed = |e: io::Error| format!("{label}: {e}");
    let mut file = File::open(path).map_err(failed)?;
    let size = file.metadata().map_err(failed)?.len();
    let mut head = Vec::new();
    (&mut file).take(8).read_to_end(&mut head).map_err(failed)?;
    let word = |raw: &[u8], at: usize| {
        let bytes = raw.get(at..at + 4)?.try_into().ok()?;
        Some(u64::from(u32::from_be_bytes(bytes)))
    };
    let index_at = word(&head, 4)
        .filter(|_| head.starts_with(b"MAR1"))
        .ok_or_else(|| format!("{label} is not a MAR archive"))?;
    let mut index = Vec::new();
    file.seek(SeekFrom::Start(index_at)).map_err(failed)?;
    file.read_to_end(&mut index).map_err(failed)?;
    let mut data = word(&index, 0)
        .and_then(|n| index.get(4..4 + n as usize))
        .ok_or_else(|| format!("{label}: truncated MAR index"))?;
    let mut out = BTreeMap::new();
    while !data.is_empty() {
        let end = data.iter().skip(12).position(|b| *b == 0);
        let (Some(offset), Some(length), Some(end)) = (word(data, 0), word(data, 4), end) else {
            bail!("{label}: malformed MAR index");
        };
        let name = utf8(&data[12..12 + end], "MAR entry name")?.to_owned();
        data = &data[13 + end..];
        if !is_relative(&name) {
            bail!("{label}: unsafe MAR entry name {name:?}");
        }
        if offset + length > index_at.min(size) {
            bail!("{label}: MAR entry {name} lies outside the archive");
        }
        if out.insert(name.clone(), (offset, length)).is_some() {
            bail!("{label}: duplicate MAR entry {name}");
        }
    }
    Ok(out)
}

fn mar_read(file: &mut File, entry: (u64, u64)) -> Res<Vec<u8>> {
    let mut blob = Vec::new();
    file.seek(SeekFrom::Start(entry.0))
        .and_then(|_| file.take(entry.1).read_to_end(&mut blob))
        .map_err(|e| format!("package: {e}"))?;
    let program = if blob.starts_with(b"\xfd7zXZ\0") {
        "xz"
    } else if blob.starts_with(b"BZh") {
        "bzip2"
    } else {
        bail!("MAR entry is neither xz nor bzip2");
    };
    filter(&[program, "-dc"], &blob, "MAR entry")
}

fn crc32(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut n = 0;
        while n < 256 {
            let mut c = n as u32;
            let mut bit = 0;
            while bit < 8 {
                c = (c >> 1) ^ (0xEDB8_8320 * (c & 1));
                bit += 1;
            }
            table[n] = c;
            n += 1;
        }
        table
    };
    !data.iter().fold(!0, |c, b| {
        TABLE[((c ^ u32::from(*b)) & 255) as usize] ^ (c >> 8)
    })
}

const GZIP_HEAD: [u8; 10] = [31, 139, 8, 0, 0, 0, 0, 0, 0, 255];

/// The raw deflate stream of `data`.
fn deflate(data: &[u8]) -> Res<Vec<u8>> {
    let packed = filter(&["gzip", "-9nc"], data, "compress")?;
    let body = packed.get(GZIP_HEAD.len()..packed.len().saturating_sub(8));
    body.map(<[u8]>::to_vec)
        .ok_or_else(|| "gzip gave no stream".into())
}

const LOCAL: &[u8] = b"PK\x03\x04";
const CENTRAL: &[u8] = b"PK\x01\x02";
const END: &[u8] = b"PK\x05\x06";

fn le(data: &[u8], at: usize, size: usize) -> Res<usize> {
    let bytes = data.get(at..at + size).ok_or("truncated zip record")?;
    Ok(bytes.iter().rev().fold(0, |n, b| n << 8 | usize::from(*b)))
}

fn put(data: &mut [u8], at: usize, value: usize) {
    data[at..at + 4].copy_from_slice(&(value as u32).to_le_bytes());
}

struct Entry {
    name: String,
    /// The central directory record, whole.
    record: Vec<u8>,
    /// The local header and data, up to the next entry.
    span: (usize, usize),
}

/// A browser jar: a plain zip, or the "optimized" layout -- u32 readahead length, central directory, end record, then the
/// local entries. The browser reads the central directory at offset 4 when it finds one there and prefetches the first
/// `readahead` bytes, so that length must end on an entry.
struct Jar<'a> {
    data: &'a [u8],
    label: String,
    /// In central directory order.
    entries: Vec<Entry>,
    /// Indices of `entries` by place in the file.
    order: Vec<usize>,
    /// The readahead length and the end of the end record, when optimized.
    optimized: Option<(usize, usize)>,
    comment: &'a [u8],
}

impl<'a> Jar<'a> {
    fn new(data: &'a [u8], label: &str) -> Res<Jar<'a>> {
        let fail = |what: &str| format!("{label}: {what}");
        let optimized = !data.starts_with(LOCAL) && data.get(4..8) == Some(CENTRAL);
        let mut at = 4;
        if !optimized {
            let end = data.windows(4).rposition(|w| w == END);
            let end = end.filter(|e| e + 22 <= data.len());
            at = le(
                data,
                end.ok_or_else(|| fail("no zip end-of-central-directory record"))? + 16,
                4,
            )?;
        }
        let first = at;
        let mut entries = Vec::new();
        while data.get(at..at + 4) == Some(CENTRAL) {
            let name = le(data, at + 28, 2)?;
            let size = 46 + name + le(data, at + 30, 2)? + le(data, at + 32, 2)?;
            let record = data
                .get(at..at + size)
                .ok_or_else(|| fail("truncated central directory"))?;
            for field in [20, 24, 42] {
                if le(record, field, 4)? == 0xFFFF_FFFF {
                    return Err(fail("zip64 entries are not supported"));
                }
            }
            entries.push(Entry {
                name: utf8(&record[46..46 + name], label)?.into(),
                record: record.into(),
                span: (le(record, 42, 4)?, 0),
            });
            at += size;
        }
        if data.get(at..at + 4) != Some(END) {
            return Err(fail("central directory is not followed by its end record"));
        }
        let end = at + 22 + le(data, at + 20, 2)?;
        let comment = data
            .get(at + 22..end)
            .ok_or_else(|| fail("truncated end record"))?;
        if le(data, at + 10, 2)? != entries.len() {
            return Err(fail("end record counts a different number of entries"));
        }
        if entries
            .iter()
            .map(|e| &e.name)
            .collect::<BTreeSet<_>>()
            .len()
            != entries.len()
        {
            return Err(fail("duplicate entry names"));
        }
        let mut order: Vec<usize> = (0..entries.len()).collect();
        order.sort_by_key(|i| entries[*i].span.0);
        let mut next = if optimized { data.len() } else { first };
        for i in order.iter().rev() {
            let start = entries[*i].span.0;
            if start >= next || data.get(start..start + 4) != Some(LOCAL) {
                bail!(
                    "{label}: entry {} has no local header at its offset",
                    entries[*i].name
                );
            }
            entries[*i].span.1 = next;
            next = start;
        }
        let mut jar = Jar {
            data,
            label: label.into(),
            entries,
            order,
            optimized: None,
            comment,
        };
        if optimized {
            if !jar.order.is_empty() && next != end {
                return Err(fail(
                    "optimized jar has bytes between its end record and the first entry",
                ));
            }
            let ahead = le(data, 0, 4)?;
            if ahead != end && !jar.entries.iter().any(|e| e.span.1 == ahead) {
                bail!("{label}: readahead length {ahead} does not end on an entry boundary");
            }
            jar.optimized = Some((ahead, end));
        }
        Ok(jar)
    }

    fn names(&self) -> Vec<&str> {
        self.order
            .iter()
            .map(|i| self.entries[*i].name.as_str())
            .collect()
    }

    /// Where an entry's data begins, after its local header.
    fn body(&self, entry: &Entry) -> Res<usize> {
        let at = entry.span.0;
        Ok(at + 30 + le(self.data, at + 26, 2)? + le(self.data, at + 28, 2)?)
    }

    /// Every entry's payload, checked against its size and CRC. All deflated entries go through one gzip, as one member each.
    fn payloads(&self) -> Res<BTreeMap<&str, Vec<u8>>> {
        let mut members = Vec::new();
        let mut out = BTreeMap::new();
        for entry in &self.entries {
            let from = self.body(entry)?;
            let raw = self.data.get(from..from + le(&entry.record, 20, 4)?);
            let raw = raw.ok_or_else(|| format!("{}: {} is cut off", self.label, entry.name))?;
            match le(&entry.record, 10, 2)? {
                0 => {
                    out.insert(entry.name.as_str(), raw.to_vec());
                }
                8 => {
                    members.extend(GZIP_HEAD);
                    members.extend(raw);
                    members.extend(&entry.record[16..20]);
                    members.extend(&entry.record[24..28]);
                }
                other => {
                    return Err(format!(
                        "{}: {} uses compression method {other}",
                        self.label, entry.name
                    ))
                }
            }
        }
        let inflated = if members.is_empty() {
            Vec::new()
        } else {
            // Its status is not needed: a damaged member shows below, by name.
            support::run(&["gzip", "-dc"], Some(&members), None)
                .map_err(|e| format!("{}: gzip: {e}", self.label))?
                .stdout
        };
        let mut rest = inflated.as_slice();
        for entry in &self.entries {
            let size = le(&entry.record, 24, 4)?;
            if le(&entry.record, 10, 2)? == 8 {
                let (raw, tail) = rest.split_at(size.min(rest.len()));
                rest = tail;
                out.insert(&entry.name, raw.to_vec());
            }
            let raw = &out[entry.name.as_str()];
            if raw.len() != size || crc32(raw) as usize != le(&entry.record, 16, 4)? {
                bail!("{}: {} fails its CRC/size check", self.label, entry.name);
            }
        }
        Ok(out)
    }

    /// The same jar with the payloads in `replace` swapped in: same entries, order, compression methods and layout; every
    /// other entry's local bytes are copied as they are.
    fn repack(&self, replace: &BTreeMap<String, Vec<u8>>) -> Res<Vec<u8>> {
        let shift = match self.optimized {
            Some((_, end)) => end,
            None => self.order.first().map_or(0, |i| self.entries[*i].span.0),
        };
        let mut body = Vec::new();
        let mut records: Vec<_> = self.entries.iter().map(|e| e.record.clone()).collect();
        let mut readahead = shift;
        for i in &self.order {
            let entry = &self.entries[*i];
            let record = &mut records[*i];
            put(record, 42, shift + body.len());
            if let Some(raw) = replace.get(&entry.name) {
                let packed = match le(record, 10, 2)? {
                    8 => deflate(raw)?,
                    _ => raw.clone(),
                };
                let mut local = self.data[entry.span.0..self.body(entry)?].to_vec();
                // Sizes and CRC sit in the headers, so no data descriptor follows (flag bit 3).
                local[6] &= !8;
                record[8] &= !8;
                for (header, at) in [(&mut local, 14), (record, 16)] {
                    put(header, at, crc32(raw) as usize);
                    put(header, at + 4, packed.len());
                    put(header, at + 8, raw.len());
                }
                body.extend(local);
                body.extend(packed);
            } else {
                body.extend(&self.data[entry.span.0..entry.span.1]);
            }
            if self
                .optimized
                .is_some_and(|(ahead, _)| ahead == entry.span.1)
            {
                readahead = shift + body.len();
            }
        }
        let directory = records.concat();
        let directory_at = match self.optimized {
            Some(_) => 4,
            None => shift + body.len(),
        };
        let count = (records.len() as u16).to_le_bytes();
        let mut end = [END, &[0; 4], &count, &count, &[0; 8]].concat();
        put(&mut end, 12, directory.len());
        put(&mut end, 16, directory_at);
        end.extend((self.comment.len() as u16).to_le_bytes());
        end.extend(self.comment);
        Ok(match self.optimized {
            Some(_) => [
                &(readahead as u32).to_le_bytes()[..],
                &directory,
                &end,
                &body,
            ]
            .concat(),
            None => [&self.data[..shift], &body, &directory, &end].concat(),
        })
    }

    /// The repacked jar parses, passes every CRC, carries the new payloads and leaves every other entry's bytes alone.
    fn check_repack(&self, packed: &[u8], replace: &BTreeMap<String, Vec<u8>>) -> Res<()> {
        let label = format!("{} (repacked)", self.label);
        let new = Jar::new(packed, &label)?;
        if new.names() != self.names() || new.optimized.is_some() != self.optimized.is_some() {
            bail!("{label}: repack changed the entry list, order or layout");
        }
        let payloads = new.payloads()?;
        for (a, b) in self.order.iter().zip(&new.order) {
            let (old, now) = (&self.entries[*a], &new.entries[*b]);
            if let Some(raw) = replace.get(&old.name) {
                if payloads[old.name.as_str()] != *raw {
                    bail!("{label}: {} does not carry the rebranded payload", old.name);
                }
            } else if self.data[old.span.0..old.span.1] != packed[now.span.0..now.span.1] {
                bail!("{label}: untouched entry {} changed bytes", old.name);
            }
        }
        Ok(())
    }
}

const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

fn png_size(data: &[u8]) -> Option<(usize, usize)> {
    let word =
        |at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize);
    (data.starts_with(PNG_MAGIC) && data.get(12..16)? == b"IHDR")
        .then(|| Some((word(16)?, word(20)?)))?
}

fn adler32(data: &[u8]) -> u32 {
    let (a, b) = data.iter().fold((1, 0), |(a, b), x| {
        let a = (a + u32::from(*x)) % 65521;
        (a, (b + a) % 65521)
    });
    b << 16 | a
}

fn paeth(left: u8, up: u8, corner: u8) -> u8 {
    let guess = i16::from(left) + i16::from(up) - i16::from(corner);
    let off = |v: u8| (guess - i16::from(v)).abs();
    if off(left) <= off(up) && off(left) <= off(corner) {
        left
    } else if off(up) <= off(corner) {
        up
    } else {
        corner
    }
}

/// Straight RGBA.
#[derive(Clone)]
struct Image {
    width: usize,
    height: usize,
    pixels: Vec<[u8; 4]>,
}

impl Image {
    fn decode(data: &[u8]) -> Res<Image> {
        let (width, height) = png_size(data).ok_or("not a PNG image")?;
        let kind = data.get(24..29).ok_or("truncated PNG")?;
        let channels = match kind {
            [8, 0, 0, 0, 0] => 1,
            [8, 2, 0, 0, 0] => 3,
            [8, 4, 0, 0, 0] => 2,
            [8, 6, 0, 0, 0] => 4,
            _ => {
                return Err("only 8-bit grey or RGB PNG images without interlacing are read".into())
            }
        };
        let mut stream = Vec::new();
        let mut rest = &data[8..];
        while let Some(size) = rest.first_chunk().map(|n| u32::from_be_bytes(*n) as usize) {
            let chunk = rest.get(4..8 + size).ok_or("truncated PNG")?;
            if rest.get(8 + size..12 + size) != Some(&crc32(chunk).to_be_bytes()) {
                bail!("a PNG chunk fails its CRC");
            }
            match &chunk[..4] {
                b"IDAT" => stream.extend(&chunk[4..]),
                b"tRNS" => bail!("PNG images with a transparent colour are not read"),
                _ => {}
            }
            rest = &rest[12 + size..];
        }
        // gzip complains about the missing trailer after writing everything; the length and checksum judge the result.
        let member = [&GZIP_HEAD, stream.get(2..).unwrap_or_default()].concat();
        let raw = support::run(&["gzip", "-dc"], Some(&member), None)
            .map_err(|e| format!("gzip: {e}"))?;
        let raw = raw.stdout;
        let row = width * channels;
        if width == 0
            || raw.len() != height * (row + 1)
            || !stream.ends_with(&adler32(&raw).to_be_bytes())
        {
            bail!("damaged PNG data");
        }
        let mut pixels = Vec::with_capacity(width * height);
        let mut above = vec![0; row];
        for line in raw.chunks(row + 1) {
            let mut now = line[1..].to_vec();
            for x in 0..row {
                let left = if x < channels { 0 } else { now[x - channels] };
                let corner = if x < channels { 0 } else { above[x - channels] };
                let guess = match line[0] {
                    0 => 0,
                    1 => left,
                    2 => above[x],
                    3 => ((u16::from(left) + u16::from(above[x])) / 2) as u8,
                    4 => paeth(left, above[x], corner),
                    _ => bail!("unknown PNG filter"),
                };
                now[x] = now[x].wrapping_add(guess);
            }
            pixels.extend(now.chunks(channels).map(|p| match *p {
                [v] => [v, v, v, 255],
                [v, a] => [v, v, v, a],
                [r, g, b] => [r, g, b, 255],
                _ => [p[0], p[1], p[2], p[3]],
            }));
            above = now;
        }
        Ok(Image {
            width,
            height,
            pixels,
        })
    }

    fn encode(&self) -> Res<Vec<u8>> {
        let row = self.width * 4;
        let mut raw = Vec::with_capacity(self.height * (row + 1));
        let mut above = vec![0; row];
        for line in self.pixels.chunks(self.width) {
            let line = line.concat();
            raw.push(4);
            raw.extend((0..row).map(|x| {
                let (left, corner) = if x < 4 {
                    (0, 0)
                } else {
                    (line[x - 4], above[x - 4])
                };
                line[x].wrapping_sub(paeth(left, above[x], corner))
            }));
            above = line;
        }
        let mut head = Vec::new();
        head.extend((self.width as u32).to_be_bytes());
        head.extend((self.height as u32).to_be_bytes());
        head.extend([8, 6, 0, 0, 0]);
        let stream = [
            &[0x78, 0xDA],
            &deflate(&raw)?[..],
            &adler32(&raw).to_be_bytes(),
        ]
        .concat();
        let mut out = PNG_MAGIC.to_vec();
        for (kind, body) in [(b"IHDR", head), (b"IDAT", stream), (b"IEND", Vec::new())] {
            let chunk = [&kind[..], &body].concat();
            out.extend((body.len() as u32).to_be_bytes());
            out.extend(&chunk);
            out.extend(crc32(&chunk).to_be_bytes());
        }
        Ok(out)
    }

    /// Lanczos resampling with premultiplied alpha, in the fixed-point arithmetic of the image library the Linux build's
    /// icons come from, so both builds carry the same pixels.
    fn resize(&self, width: usize, height: usize) -> Image {
        if (width, height) == (self.width, self.height) {
            return self.clone();
        }
        let mut premultiplied = self.pixels.clone();
        for [r, g, b, a] in &mut premultiplied {
            for c in [r, g, b] {
                let t = u32::from(*c) * u32::from(*a) + 128;
                *c = ((t + (t >> 8)) >> 8) as u8;
            }
        }
        // Each pass resamples rows and transposes, so two of them do both directions.
        let turned = resample(&premultiplied, self.width, width);
        let mut pixels = resample(&turned, self.height, height);
        for [r, g, b, a] in &mut pixels {
            if *a != 0 && *a != 255 {
                for c in [r, g, b] {
                    *c = (255 * u32::from(*c) / u32::from(*a)).min(255) as u8;
                }
            }
        }
        Image {
            width,
            height,
            pixels,
        }
    }
}

fn resample(pixels: &[[u8; 4]], from: usize, to: usize) -> Vec<[u8; 4]> {
    const BITS: u32 = 22;
    let sinc = |x: f64| match x {
        0.0 => 1.0,
        _ => (x * std::f64::consts::PI).sin() / (x * std::f64::consts::PI),
    };
    let scale = from as f64 / to as f64;
    let stretch = scale.max(1.0);
    let reach = 3.0 * stretch;
    let mut out = Vec::with_capacity(pixels.len() / from * to);
    for x in 0..to {
        let center = (x as f64 + 0.5) * scale;
        let first = (center - reach + 0.5).max(0.0) as usize;
        let last = ((center + reach + 0.5) as usize).min(from);
        let weights: Vec<f64> = (first..last)
            .map(|i| (i as f64 - center + 0.5) * (1.0 / stretch))
            .map(|d| match (-3.0..3.0).contains(&d) {
                true => sinc(d) * sinc(d / 3.0),
                false => 0.0,
            })
            .collect();
        let sum: f64 = weights.iter().sum();
        let weights: Vec<i32> = weights
            .iter()
            .map(|w| (w / sum * f64::from(1 << BITS)).round() as i32)
            .collect();
        for row in pixels.chunks(from) {
            let mut total = [1i32 << (BITS - 1); 4];
            for (pixel, weight) in row[first..last].iter().zip(&weights) {
                for (sum, c) in total.iter_mut().zip(pixel) {
                    *sum += i32::from(*c) * weight;
                }
            }
            out.push(total.map(|sum| (sum >> BITS).clamp(0, 255) as u8));
        }
    }
    out
}

/// The brand mark and the words written over the upstream's.
struct Brand<'a> {
    ctx: &'a Ctx,
    mark: Image,
    ico: Vec<u8>,
}

impl<'a> Brand<'a> {
    fn new(ctx: &'a Ctx) -> Res<Brand<'a>> {
        let path = ctx.root.join(ctx.gecko("icon_source")?);
        let mark = fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|data| Image::decode(&data))
            .map_err(|e| format!("[desktop.portal.gecko].icon_source {}: {e}", path.display()))?;
        for key in ["name", "short_name", "vendor"] {
            let value = ctx.gecko(key)?;
            if value.contains(['\r', '\n', '{', '}']) || value != value.trim() {
                bail!(
                    "[desktop.portal.gecko].{key} = {value:?} cannot be written into a brand file"
                );
            }
        }
        let big = mark.resize(512, 512);
        let sizes = [16, 24, 32, 48, 64, 128, 256];
        let mut ico = vec![0, 0, 1, 0, sizes.len() as u8, 0];
        let mut images = Vec::new();
        for size in sizes {
            let png = big.resize(size, size).encode()?;
            // 256 is written as 0.
            ico.extend([size as u8, size as u8, 0, 0, 0, 0, 32, 0]);
            ico.extend((png.len() as u32).to_le_bytes());
            ico.extend(((6 + 16 * sizes.len() + images.len()) as u32).to_le_bytes());
            images.extend(png);
        }
        ico.extend(images);
        Ok(Brand { ctx, mark, ico })
    }

    /// The mark as a PNG, centred on a clear canvas when that is not square.
    fn logo(&self, width: usize, height: usize) -> Res<Vec<u8>> {
        let side = width.min(height);
        let logo = self.mark.resize(side, side);
        let mut canvas = Image {
            width,
            height,
            pixels: vec![[0; 4]; width * height],
        };
        let (left, top) = ((width - side) / 2, (height - side) / 2);
        for (y, row) in logo.pixels.chunks(side).enumerate() {
            let at = (top + y) * width + left;
            canvas.pixels[at..at + side].copy_from_slice(row);
        }
        canvas.encode()
    }

    /// A Fluent brand file with every term set; a term with no setting fails, so no upstream name is left behind.
    fn ftl(&self, raw: &[u8], label: &str) -> Res<Vec<u8>> {
        let assigned = regex(r"^(-?[A-Za-z][A-Za-z0-9_-]*)\s*=")?;
        let mut out = Vec::new();
        for line in utf8(raw, label)?.split('\n') {
            if let Some(m) = assigned.captures(line) {
                let key = match &m[1] {
                    "-brand-shorter-name" => "short_name",
                    "-brand-short-name"
                    | "-brand-shortcut-name"
                    | "-brand-full-name"
                    | "-brand-product-name" => "name",
                    "-vendor-short-name" => "vendor",
                    "trademarkInfo" => {
                        out.push("trademarkInfo = { \"\" }".into());
                        continue;
                    }
                    term => {
                        return Err(format!(
                            "{label}: brand term {term} has no [desktop.portal.gecko] mapping"
                        ))
                    }
                };
                out.push(format!("{} = {}", &m[1], self.ctx.gecko(key)?));
            } else if line.starts_with([' ', '\t', '.', '[', '*']) && !line.trim().is_empty() {
                bail!(
                    "{label}: multi-line brand value {:?} is not supported",
                    line.trim()
                );
            } else {
                out.push(line.into());
            }
        }
        Ok(out.join("\n").into_bytes())
    }

    fn properties(&self, raw: &[u8], label: &str) -> Res<Vec<u8>> {
        let mut out = Vec::new();
        for line in utf8(raw, label)?.split('\n') {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with(['#', '!']) {
                out.push(line.into());
                continue;
            }
            let name = trimmed
                .split(['=', ':'])
                .next()
                .unwrap_or_default()
                .trim_end();
            let key = match name {
                "brandShorterName" => "short_name",
                "brandShortName" | "brandFullName" => "name",
                "vendorShortName" => "vendor",
                _ => {
                    return Err(format!(
                        "{label}: brand key {name} has no [desktop.portal.gecko] mapping"
                    ))
                }
            };
            out.push(format!("{name}={}", self.ctx.gecko(key)?));
        }
        Ok(out.join("\n").into_bytes())
    }

    /// The replacement for one branding asset, or None to keep the upstream's (which the manifest then lists).
    fn asset(&self, name: &str, raw: &[u8]) -> Res<Option<Vec<u8>>> {
        let base = name.rsplit('/').next().unwrap_or_default();
        if base.ends_with(".png") {
            return png_size(raw)
                .filter(|size| size.0 > 0 && size.1 > 0)
                .map(|(w, h)| self.logo(w, h))
                .transpose();
        }
        if base.ends_with(".ico") {
            return Ok(Some(self.ico.clone()));
        }
        if !base.ends_with(".svg") {
            return Ok(None);
        }
        let svg = String::from_utf8_lossy(raw);
        let Some(tag) = regex(r"<svg\b[^>]*>")?.find(&svg) else {
            return Ok(None);
        };
        let size = |name: &str| -> Res<Option<String>> {
            let found = regex(&format!(r#"\s{name}="([0-9.]+)(?:px)?""#))?.captures(tag.as_str());
            Ok(found.map(|m| m[1].to_owned()))
        };
        let (wide, high) = (size("width")?, size("height")?);
        let view =
            regex(r#"viewBox="\s*([-0-9.]+)[\s,]+([-0-9.]+)[\s,]+([0-9.]+)[\s,]+([0-9.]+)\s*""#)?;
        let shape: [String; 4] = match (view.captures(tag.as_str()), &wide, &high) {
            (Some(m), _, _) => [1, 2, 3, 4].map(|i| m[i].to_owned()),
            (None, Some(w), Some(h)) => ["0".into(), "0".into(), w.clone(), h.clone()],
            _ => return Ok(None),
        };
        let mut numbers = [0.0; 4];
        for (number, digits) in numbers.iter_mut().zip(&shape) {
            *number = digits
                .parse::<f64>()
                .map_err(|e| format!("{name}: {digits:?}: {e}"))?;
        }
        let show = |v: f64| {
            format!("{v:.6}")
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned()
        };
        let [x, y, w, h] = numbers.map(show);
        let size = match (wide, high) {
            (Some(w), Some(h)) => format!(" width=\"{w}\" height=\"{h}\""),
            _ => String::new(),
        };
        let open =
            format!("<svg xmlns=\"http://www.w3.org/2000/svg\"{size} viewBox=\"{x} {y} {w} {h}\"");
        let new = if base.contains("wordmark") {
            let name = self
                .ctx
                .gecko("name")?
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            let (line, font) = (show(numbers[1] + numbers[3] * 0.8), show(numbers[3] * 0.8));
            format!("{open} fill=\"context-fill\" fill-opacity=\"context-fill-opacity\"><text x=\"{x}\" y=\"{line}\" font-family=\"sans-serif\" font-size=\"{font}\" textLength=\"{w}\" lengthAdjust=\"spacingAndGlyphs\">{name}</text></svg>\n")
        } else if base.contains("logo") {
            use base64::Engine;
            let png = base64::engine::general_purpose::STANDARD.encode(self.logo(512, 512)?);
            format!("{open}><image x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" href=\"data:image/png;base64,{png}\"/></svg>\n")
        } else {
            return Ok(None);
        };
        Ok(Some(new.into_bytes()))
    }

    /// The browser's omni.ja rebranded, and what was done to it.
    fn omni(&self, data: &[u8], version: &str) -> Res<(Vec<u8>, Json)> {
        let jar = Jar::new(data, OMNI)?;
        let old = jar.payloads()?;
        let ftl = regex(r"^localization/[^/]+/branding/brand\.ftl$")?;
        let properties = regex(r"^chrome/[^/]+/locale/branding/brand\.properties$")?;
        let mut replace = BTreeMap::new();
        let mut kept = BTreeSet::new();
        let (mut terms, mut keys) = (false, false);
        for (name, raw) in &old {
            let label = format!("{OMNI}!{name}");
            let words = if ftl.is_match(name) {
                terms = true;
                self.ftl(raw, &label)?
            } else if properties.is_match(name) {
                keys = true;
                self.properties(raw, &label)?
            } else {
                if name.starts_with(BRANDING_DIR) && !name.ends_with('/') {
                    match self.asset(name, raw)? {
                        Some(new) => drop(replace.insert((*name).to_owned(), new)),
                        None => drop(kept.insert((*name).to_owned())),
                    }
                }
                continue;
            };
            if !words.iter().any(u8::is_ascii_alphabetic) {
                bail!("{label}: rebrand produced an empty file");
            }
            replace.insert((*name).to_owned(), words);
        }
        if !terms || !keys {
            bail!("{OMNI} carries no brand.ftl or brand.properties to rebrand");
        }
        let held = |name: &str| {
            old.get(name)
                .ok_or_else(|| format!("{OMNI} carries no {name}"))
        };
        let ours = self.ctx.branding_prefs(version)?;
        let label = format!("{OMNI}!{BRANDING_PREFS}");
        let prefs = check_branding_prefs(
            self.ctx.gecko("brand")?,
            held(BRANDING_PREFS)?,
            &ours,
            &label,
        )?;
        replace.insert(BRANDING_PREFS.into(), ours);
        let css = shared_css(held(SHARED_CSS)?, &self.ctx.product(SHARED_INC, version)?)?;
        replace.insert(SHARED_CSS.into(), css);
        let new = jar.repack(&replace)?;
        jar.check_repack(&new, &replace)?;
        let layout = if jar.optimized.is_some() {
            "optimized"
        } else {
            "zip"
        };
        let replaced = replace
            .iter()
            .map(|(n, raw)| (n.as_str(), change(&old[n.as_str()], raw)));
        let report = object([
            ("layout", text(layout)),
            ("entries", Json::Int(old.len() as i64)),
            ("untouched", Json::Int((old.len() - replace.len()) as i64)),
            ("source_sha256", text(sha256(data))),
            ("sha256", text(sha256(&new))),
            ("replaced", object(replaced)),
            ("branding_kept", list(&kept)),
            ("branding_prefs", list(&prefs)),
        ]);
        Ok((new, report))
    }
}

/// The MiOS branding prefs replace the release's file whole, so they must define every pref it defines: a caller that reads
/// one without a default throws.
fn check_branding_prefs(
    brand: &str,
    upstream: &[u8],
    ours: &[u8],
    label: &str,
) -> Res<BTreeSet<String>> {
    let pattern = regex(r#"(?m)^\s*(?:pref|sticky_pref|lockPref)\(\s*"([^"\\]+)""#)?;
    let names = |raw: &[u8]| -> BTreeSet<String> {
        let raw = String::from_utf8_lossy(raw);
        pattern
            .captures_iter(&raw)
            .map(|m| m[1].to_owned())
            .collect()
    };
    let (theirs, ours) = (names(upstream), names(ours));
    let missing: Vec<_> = theirs.difference(&ours).cloned().collect();
    if !missing.is_empty() {
        bail!("{TREE}/src/browser/branding/{brand}/pref/firefox-branding.js omits pref(s) that {label} defines: {} -- define each in usr/share/mios/theme/templates/portal-firefox-branding.js.tmpl (from [desktop.portal.gecko.policies])", missing.join(", "));
    }
    Ok(theirs)
}

/// The browser's style sheet with the MiOS rules after its @import block, the first place a rule may stand.
fn shared_css(css: &[u8], ours: &[u8]) -> Res<Vec<u8>> {
    let ours = utf8(ours, SHARED_INC)?;
    if ours.split('\n').any(|line| line.starts_with('%')) {
        bail!("{TREE}/{SHARED_INC} carries a preprocessor directive; the repack cannot expand it");
    }
    let lines: Vec<_> = utf8(css, SHARED_CSS)?.split('\n').collect();
    let last = lines
        .iter()
        .rposition(|line| line.trim_start().starts_with("@import"))
        .ok_or_else(|| format!("{OMNI}: {SHARED_CSS} has no @import block to follow"))?;
    let (head, tail) = lines.split_at(last + 1);
    let middle = ["", ours.trim_end_matches('\n'), ""];
    Ok([head, &middle, tail].concat().join("\n").into_bytes())
}

/// The Windows prefs file: `url` for every string pref the rendered pref files set to home_url.
fn windows_prefs(ctx: &Ctx, sources: &[&[u8]], url: &str) -> Res<Vec<u8>> {
    let line = regex(r#"(?m)^\s*pref\(\s*"([^"\\]+)"\s*,\s*("(?:[^"\\]|\\.)*")\s*\);\s*$"#)?;
    let mut names = BTreeSet::new();
    for raw in sources {
        for m in line.captures_iter(utf8(raw, "pref file")?) {
            if Json::parse(&m[2]).is_ok_and(|v| v.as_str() == Some(&ctx.local_home)) {
                names.insert(m[1].to_owned());
            }
        }
    }
    if !names.contains("browser.startup.homepage") {
        bail!(
            "no rendered pref file sets browser.startup.homepage to home_url ({})",
            ctx.local_home
        );
    }
    let mut out = format!(
        "{LICENSE}// Written by mios-portal-winpack: the Windows home page (manifest.json windows.home) for every pref the
// rendered mios-portal.js / firefox-branding.js set to home_url. Gecko reads this folder's files in reverse
// name order, so these follow mios-portal.js and win; the autoconfig takes the https homepage on Windows.\n"
    );
    let url = text(url).dumps(false, true);
    for name in names {
        out.push_str(&format!(
            "pref({}, {url});\n",
            text(name).dumps(false, true)
        ));
    }
    Ok(out.into_bytes())
}

/// policies.json with every string that is exactly home_url replaced by the Windows home URL.
fn windows_policies(ctx: &Ctx, raw: Vec<u8>, url: &str) -> Res<Vec<u8>> {
    fn swap(value: &mut Json, from: &str, to: &str) {
        match value {
            Json::Str(text) if text == from => *text = to.into(),
            Json::List(rows) => rows.iter_mut().for_each(|row| swap(row, from, to)),
            Json::Dict(rows) => rows.iter_mut().for_each(|row| swap(&mut row.1, from, to)),
            _ => {}
        }
    }
    if url == ctx.local_home {
        return Ok(raw);
    }
    let label = format!("{TREE}/install/{POLICIES}");
    let mut doc = Json::parse(utf8(&raw, &label)?).map_err(|e| format!("{label}: {e}"))?;
    let home = |doc: &Json| {
        let url = doc.get("policies")?.get("Homepage")?.get("URL")?;
        url.as_str().map(str::to_owned)
    };
    if home(&doc).as_ref() != Some(&ctx.local_home) {
        bail!(
            "{label} has no Homepage URL equal to home_url ({})",
            ctx.local_home
        );
    }
    swap(&mut doc, &ctx.local_home, url);
    Ok((doc.pretty(2, false, false) + "\n").into_bytes())
}

type Ini = Vec<(String, Vec<(String, String)>)>;

/// An INI file as the browser reads it; a line that is neither a section, a key of one nor a comment fails, as does a
/// repeated section or key.
fn parse_ini(raw: &[u8], label: &str) -> Res<Ini> {
    let mut out: Ini = Vec::new();
    for (i, line) in utf8(raw, label)?.lines().enumerate() {
        let (n, line) = (i + 1, line.trim());
        if line.is_empty() || line.starts_with([';', '#']) {
            continue;
        }
        let section = line.strip_prefix('[').and_then(|l| l.strip_suffix(']'));
        if let Some(name) = section.filter(|s| !s.is_empty() && !s.contains(']')) {
            if out.iter().any(|row| row.0 == name) {
                bail!("{label}:{n}: section [{name}] repeats");
            }
            out.push((name.into(), Vec::new()));
            continue;
        }
        let (Some((key, value)), Some(section)) = (line.split_once('='), out.last_mut()) else {
            bail!("{label}:{n}: {line:?} is not a key=value line of a section");
        };
        let key = key.trim();
        if section.1.iter().any(|row| row.0 == key) {
            bail!("{label}:{n}: key {key} repeats");
        }
        section.1.push((key.into(), value.trim().into()));
    }
    Ok(out)
}

fn ini_text(header: &[&str], sections: &Ini) -> Vec<u8> {
    let head: String = header.iter().map(|line| format!("; {line}\n")).collect();
    let body: Vec<_> = sections
        .iter()
        .map(|(name, keys)| {
            let keys: String = keys.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
            format!("[{name}]\n{keys}")
        })
        .collect();
    (head + &body.join("\n")).into_bytes()
}

fn ini_get<'a>(ini: &'a Ini, section: &str, key: &str) -> Option<&'a str> {
    let rows = &ini.iter().find(|row| row.0 == section)?.1;
    rows.iter()
        .find(|row| row.0 == key)
        .map(|row| row.1.as_str())
}

/// The release's application.ini with the MiOS identity, crash reporting off and no update URL. Every other value stays, so
/// add-on and engine version checks still match.
fn identity_ini(ctx: &Ctx, raw: &[u8]) -> Res<Ini> {
    let label = format!("{}'s {UPSTREAM_INI}", ctx.exe);
    let mut ini = parse_ini(raw, &label)?;
    for (section, key) in [
        ("App", "Vendor"),
        ("App", "Name"),
        ("App", "Version"),
        ("App", "BuildID"),
        ("App", "ID"),
        ("Gecko", "MinVersion"),
        ("Gecko", "MaxVersion"),
    ] {
        if ini_get(&ini, section, key).is_none_or(str::is_empty) {
            bail!("{label} has no [{section}] {key}");
        }
    }
    ini.retain(|row| row.0 != "AppUpdate");
    if !ini.iter().any(|row| row.0 == "Crash Reporter") {
        ini.push(("Crash Reporter".into(), Vec::new()));
    }
    for (section, keys) in &mut ini {
        if section == "Crash Reporter" {
            *keys = vec![("Enabled".into(), "0".into())];
        } else if section == "App" {
            if !keys.iter().any(|row| row.0 == "RemotingName") {
                let name = keys.iter().position(|row| row.0 == "Name").unwrap_or(0);
                keys.insert(name + 1, ("RemotingName".into(), String::new()));
            }
            for (key, value) in keys {
                match key.as_str() {
                    "Vendor" => *value = ctx.gecko("vendor")?.into(),
                    "Name" => *value = ctx.gecko("name")?.into(),
                    "RemotingName" => *value = ctx.gecko("binary")?.into(),
                    _ => {}
                }
            }
        }
    }
    Ok(ini)
}

/// Names [desktop.portal.gecko].brand as the update channel, as the native build does.
fn channel_prefs(ctx: &Ctx, raw: &[u8]) -> Res<Vec<u8>> {
    if !regex(r#"(?m)^\s*pref\(\s*"app\.update\.channel"\s*,"#)?
        .is_match(&String::from_utf8_lossy(raw))
    {
        bail!("the release's {CHANNEL_PREFS} sets no app.update.channel");
    }
    Ok(format!(
        "{LICENSE}// Written by mios-portal-winpack: the update channel is [desktop.portal.gecko].brand, as Surfer's
// --enable-update-channel=<brand> makes it in the native build. Do not add other prefs to this file.\n
pref(\"app.update.channel\", \"{}\");\n",
        ctx.gecko("brand")?
    )
    .into_bytes())
}

/// The part of the manifest the derivation decides, and the brand name the app data carries.
type Derived = (Vec<(&'static str, Json)>, String);

/// The one derivation build and verify share: gives `sink` every file of the app folder.
fn derive(
    ctx: &Ctx,
    package: &Path,
    version: &str,
    home: &Home,
    sink: &mut dyn FnMut(&str, &[u8]) -> Res<()>,
) -> Res<Derived> {
    let entries = mar_entries(package)?;
    let shown = package.display();
    let read = |file: &mut File, name: &str| {
        let entry = entries
            .get(name)
            .ok_or_else(|| format!("{shown} carries no {name}"))?;
        mar_read(file, *entry).map_err(|e| format!("{shown}: {name}: {e}"))
    };
    for need in [&ctx.exe, OMNI, UPSTREAM_INI, CHANNEL_PREFS] {
        if !entries.contains_key(need) {
            bail!("{shown} carries no {need}");
        }
    }
    let brand = Brand::new(ctx)?;
    let mut file = File::open(package).map_err(|e| format!("{shown}: {e}"))?;
    let ini = identity_ini(ctx, &read(&mut file, UPSTREAM_INI)?)?;

    let mut overlay = BTreeMap::new();
    for (rel, path) in walk(&ctx.src.join("install"))? {
        if !path.is_dir() {
            overlay.insert(
                rel.clone(),
                ctx.product(&format!("install/{rel}"), version)?,
            );
        }
    }
    let prefs_file = format!("{APP_PREFS_DIR}{}", ctx.win("prefs_file")?);
    for own in [prefs_file.as_str(), APP_INI, DIST_INI] {
        if overlay.contains_key(own) {
            bail!(
                "{TREE}/install/{own} would collide with the file mios-portal-winpack writes there"
            );
        }
    }
    let policies = overlay
        .remove(POLICIES)
        .ok_or_else(|| format!("{TREE}/install/{POLICIES} is absent"))?;
    let branding = ctx.branding_prefs(version)?;
    let rendered = overlay
        .iter()
        .filter(|(rel, _)| rel.starts_with(APP_PREFS_DIR) && rel.ends_with(".js"));
    let sources: Vec<&[u8]> = rendered
        .map(|row| row.1.as_slice())
        .chain([&branding[..]])
        .collect();
    let prefs = windows_prefs(ctx, &sources, &home.url)?;
    overlay.insert(prefs_file, prefs);
    overlay.insert(POLICIES.into(), windows_policies(ctx, policies, &home.url)?);
    overlay.insert(
        APP_INI.into(),
        ini_text(
            &[
                "Written by mios-portal-winpack from the release's application.ini ([desktop.portal.gecko] vendor, name,",
                "binary). firefox.exe reads this file instead of its compiled-in app data when it is started with",
                "-app <this file> as its FIRST argument (the Start Menu shortcut does): crash reporting off, no update URL.",
            ],
            &ini,
        ),
    );
    let global = [
        ("id", ctx.gecko("app_id")?),
        ("version", version),
        ("about", ctx.gecko("name")?),
    ];
    let global = global.map(|(k, v)| (k.to_owned(), v.to_owned())).to_vec();
    overlay.insert(
        DIST_INI.into(),
        ini_text(
            &[
                "Written by mios-portal-winpack: [desktop.portal.gecko] app_id is the distribution id, as the native",
                "build's --with-distribution-id makes it; version is the release this app folder was built from.",
            ],
            &vec![("Global".into(), global)],
        ),
    );
    for size in [16, 32, 48] {
        overlay.insert(
            format!("{ICON_DIR}default{size}.png"),
            brand.logo(size, size)?,
        );
    }
    for name in ["default", ctx.win("window_icon")?] {
        overlay.insert(format!("{ICON_DIR}{name}.ico"), brand.ico.clone());
    }
    if let Some(clash) = overlay.keys().find(|rel| entries.contains_key(*rel)) {
        bail!("the overlay would replace package file {clash}");
    }

    let mut omitted = Vec::new();
    for rel in &ctx.omit {
        if entries.contains_key(rel) {
            omitted.push(rel);
        } else {
            log(&format!("[desktop.portal.gecko.windows].omit: {rel} is not in this release (nothing to leave out)"));
        }
    }
    // The updater's own instructions, not an install file.
    let instructions = regex(r"^update(v[0-9]+)?\.manifest$")?;
    let (mut omni, mut replaced) = (Json::Null, Json::Null);
    for rel in entries.keys() {
        if ctx.omit.contains(rel) || instructions.is_match(rel) {
            continue;
        }
        let mut data = read(&mut file, rel)?;
        if rel == OMNI {
            (data, omni) = brand.omni(&data, version)?;
        } else if rel == CHANNEL_PREFS {
            let new = channel_prefs(ctx, &data)?;
            replaced = object([(rel.as_str(), change(&data, &new))]);
            data = new;
        }
        sink(rel, &data)?;
    }
    for (rel, data) in &overlay {
        sink(rel, data)?;
    }
    let app = |key: &str| ini_get(&ini, "App", key).unwrap_or_default();
    let identity = object([
        ("application_ini", text(APP_INI)),
        ("vendor", text(app("Vendor"))),
        ("name", text(app("Name"))),
        ("remoting_name", text(app("RemotingName"))),
        ("app_id", text(app("ID"))),
        ("distribution_id", text(ctx.gecko("app_id")?)),
        ("update_channel", text(ctx.gecko("brand")?)),
        (
            "crash_reporter",
            Json::Bool(ini_get(&ini, "Crash Reporter", "Enabled") != Some("0")),
        ),
        (
            "update_url",
            ini_get(&ini, "AppUpdate", "URL").map_or(Json::Null, text),
        ),
    ]);
    let written = overlay
        .iter()
        .map(|(rel, data)| (rel.as_str(), text(sha256(data))));
    let body = vec![
        ("overlay", object(written)),
        ("omni", object([(OMNI, omni)])),
        ("replaced", replaced),
        ("omitted", list(omitted)),
        ("identity", identity),
    ];
    Ok((body, app("Name").to_owned()))
}

/// `package` holds file, sha256, url and sha256sums.
fn manifest(
    ctx: &Ctx,
    version: &str,
    package: [Json; 4],
    files: &Hashes,
    (body, app_name): Derived,
    home: &Home,
) -> Res<Json> {
    let [file, sha, url, sums] = package;
    let path = text(format!("{PACKAGE}/{}", file.as_str().unwrap_or_default()));
    let (install, profile) = (ctx.win("install_dir")?, ctx.win("profile_dir")?);
    let app_ini = format!(
        "{}\\{}",
        install.trim_end_matches('\\'),
        APP_INI.replace('/', "\\")
    );
    // The shortcut passes these as they are, and -app is only read as the first one.
    let arguments = ["-app", &app_ini, "-profile", profile];
    let model_id = text(ctx.win("app_user_model_id")?);
    let taskbar = object([
        (
            "key",
            text(format!("Software\\Mozilla\\{app_name}\\TaskBarIDs")),
        ),
        ("value_name", text(install)),
        ("data", model_id.clone()),
    ]);
    let windows = object([
        ("install_dir", text(install)),
        ("profile_dir", text(profile)),
        ("shortcut_name", text(ctx.gecko("name")?)),
        ("app_user_model_id", model_id),
        ("arguments", Json::List(arguments.map(text).to_vec())),
        (
            "icon",
            text(format!("{ICON_DIR}{}.ico", ctx.win("window_icon")?)),
        ),
        ("taskbar_ids", taskbar),
        (
            "prefs_file",
            text(format!("{APP_PREFS_DIR}{}", ctx.win("prefs_file")?)),
        ),
        (
            "home",
            object([("url", text(&home.url)), ("resolved_by", text(&home.by))]),
        ),
    ]);
    let package = object([
        ("file", file),
        ("sha256", sha),
        ("url", url),
        ("sha256sums", sums),
        ("path", path),
    ]);
    let head = [
        ("product", text(ctx.gecko("name")?)),
        ("firefox_version", text(version)),
        ("executable", text(&ctx.exe)),
        ("app_dir", text(APP)),
        ("package", package),
        (
            "files",
            object(files.iter().map(|(rel, hash)| (rel.as_str(), text(hash)))),
        ),
        ("windows", windows),
    ];
    Ok(object(head.into_iter().chain(body)))
}

fn build(args: &Args) -> Res<()> {
    let ctx = Ctx::new(&args.root)?;
    ctx.check_render()?;
    let out = absolute(&args.dir)?;
    let taken = match fs::read_dir(&out) {
        Ok(mut rows) => rows.next().is_some(),
        Err(_) => out.exists(),
    };
    if taken {
        bail!(
            "{} exists and is not an empty directory -- build into a fresh one",
            out.display()
        );
    }
    let home = ctx.resolve_home(args.home_url.as_deref(), args.allow_local_home)?;
    log(&format!("Windows home {} ({})", home.url, home.by));
    let version = ctx.latest_version()?;
    let rel = ctx.package_path(&version)?;
    let sums_url = ctx.release_url(&version, "SHA256SUMS")?;
    let want = ctx.listed_sha256(&sums_url, &rel)?;
    let url = ctx.release_url(&version, &rel)?;
    let name = rel.rsplit('/').next().unwrap_or_default();
    let failed = |path: &Path, e: io::Error| format!("{}: {e}", path.display());
    let parent = out.parent().unwrap_or(&out);
    fs::create_dir_all(parent).map_err(|e| failed(parent, e))?;
    // Private until the operator opens it up, and removed whenever the build does not finish.
    let work = tempfile::Builder::new()
        .prefix(".mios-portal-winpack-")
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir_in(parent)
        .map_err(|e| failed(parent, e))?;
    let package = work.path().join(PACKAGE).join(name);
    fs::create_dir(work.path().join(PACKAGE)).map_err(|e| failed(&package, e))?;
    if let Some(given) = &args.package {
        let copy = || io::copy(&mut File::open(given)?, &mut File::create(&package)?);
        copy().map_err(|e| format!("{given}: {e}"))?;
        log(&format!("package {given}"));
    } else {
        log(&format!("downloading {url}"));
        ctx.fetch(&url, Some(&package))?;
    }
    let got = sha256_file(&package)?;
    if got != want {
        bail!("{name} sha256 {got} is not the {want} that {sums_url} lists");
    }
    let mut files = Hashes::new();
    let mut sink = |rel: &str, data: &[u8]| {
        if INTERRUPTED.load(Ordering::Relaxed) {
            return Err("interrupted".to_owned());
        }
        let path = work.path().join(APP).join(rel);
        let dir = path.parent().unwrap_or(&path);
        fs::create_dir_all(dir)
            .and_then(|()| fs::write(&path, data))
            .map_err(|e| failed(&path, e))?;
        files.insert(rel.into(), sha256(data));
        Ok(())
    };
    let body = derive(&ctx, &package, &version, &home, &mut sink)?;
    let record = [text(name), text(&got), text(&url), text(&sums_url)];
    let mut man = manifest(&ctx, &version, record, &files, body, &home)?;
    if let Json::Dict(rows) = &mut man {
        rows.push(("source_commit".into(), ctx.source_commit()));
    }
    let path = work.path().join(MANIFEST);
    fs::write(&path, man.pretty(2, true, true) + "\n").map_err(|e| failed(&path, e))?;
    if out.is_dir() {
        fs::remove_dir(&out).map_err(|e| failed(&out, e))?;
    }
    fs::rename(work.path(), &out).map_err(|e| failed(&out, e))?;
    let _ = work.keep();
    let count = |json: Option<&Json>| match json {
        Some(Json::Dict(rows)) => rows.len(),
        _ => 0,
    };
    let omni = man.get("omni").and_then(|o| o.get(OMNI));
    let untouched = omni
        .and_then(|o| o.get("untouched"))
        .map_or("0".into(), |n| n.dumps(false, true));
    log(&format!(
        "built {}: Firefox {version}, {} file(s) in {APP}/, {} overlay file(s), {OMNI} {} rebranded / {untouched} untouched entries",
        out.display(),
        files.len(),
        count(man.get("overlay")),
        count(omni.and_then(|o| o.get("replaced"))),
    ));
    Ok(())
}

fn verify(args: &Args) -> Res<()> {
    let ctx = Ctx::new(&args.root)?;
    let dir = absolute(&args.dir)?;
    let manifest_path = dir.join(MANIFEST);
    let man = fs::read_to_string(&manifest_path)
        .map_err(|e| e.to_string())
        .and_then(|raw| Json::parse(&raw).map_err(|e| e.to_string()))
        .map_err(|e| format!("{}: {e}", manifest_path.display()))?;
    let package = man.get("package");
    let field = |key: &str| package.and_then(|p| p.get(key));
    let version = man.get("firefox_version").and_then(Json::as_str);
    let name = field("file").and_then(Json::as_str);
    let sha = field("sha256").and_then(Json::as_str);
    let (Some(version), Some(name), Some(sha)) = (
        version.filter(|v| is_release(v)),
        name.filter(|n| !n.contains('/') && !["", ".", ".."].contains(n)),
        sha.filter(|s| is_sha256(s)),
    ) else {
        bail!("{MANIFEST} package fields are incomplete or unsafe");
    };
    if ctx.package_path(version)?.rsplit('/').next() != Some(name) {
        bail!(
            "{name} is not the package [desktop.portal.gecko.windows].package names for {version}"
        );
    }
    let path = dir.join(PACKAGE).join(name);
    if !path.is_file() || sha256_file(&path)? != sha {
        bail!("{PACKAGE}/{name} is missing or is not the package the manifest recorded");
    }
    let home = man.get("windows").and_then(|w| w.get("home"));
    let home = ctx.recorded_home(home.unwrap_or(&Json::Null))?;
    let mut expect = Hashes::new();
    let body = derive(&ctx, &path, version, &home, &mut |rel, data| {
        expect.insert(rel.into(), sha256(data));
        Ok(())
    })?;
    let mut found = Hashes::new();
    for (rel, path) in walk(&dir.join(APP))? {
        let hash = match path.is_symlink() {
            true => "a link".into(),
            false => sha256_file(&path)?,
        };
        found.insert(rel, hash);
    }
    let mut problems = Vec::new();
    for rel in expect.keys().filter(|rel| !found.contains_key(*rel)) {
        problems.push(format!(
            "{rel}: derived from the package and current tree, missing from {APP}/"
        ));
    }
    for rel in found.keys().filter(|rel| !expect.contains_key(*rel)) {
        problems.push(match ctx.omit.contains(rel) {
            true => format!("{rel}: [desktop.portal.gecko.windows].omit leaves it out (the native build does not ship it), but it is in {APP}/"),
            false => format!("{rel}: in {APP}/, not derived from the package and current tree"),
        });
    }
    for (rel, want) in &expect {
        if let Some(have) = found.get(rel).filter(|have| *have != want) {
            problems.push(format!("{rel}: {APP}/ {have:.12}, derived {want:.12}"));
        }
    }
    let kept = |key| field(key).cloned().unwrap_or(Json::Null);
    let record = [text(name), text(sha), kept("url"), kept("sha256sums")];
    let want = manifest(&ctx, version, record, &expect, body, &home)?;
    let keys: BTreeSet<&String> = [&want, &man]
        .into_iter()
        .filter_map(|doc| match doc {
            Json::Dict(rows) => Some(rows.iter().map(|row| &row.0)),
            _ => None,
        })
        .flatten()
        .filter(|key| *key != "source_commit")
        .collect();
    for key in keys {
        let shown = |doc: &Json| doc.get(key).map(|value| value.dumps(true, true));
        if shown(&want) != shown(&man) {
            problems.push(format!("{MANIFEST}: {key} differs from the derivation"));
        }
    }
    if !problems.is_empty() {
        for problem in problems.iter().take(200) {
            let _ = writeln!(io::stderr(), "[mios-portal-winpack] drift: {problem}");
        }
        bail!(
            "{} difference(s) between {} and the current {TREE}",
            problems.len(),
            dir.display()
        );
    }
    log(&format!(
        "verify: {} == package {sha:.12} + current {TREE} + home {} (Firefox {version}, {} file(s))",
        dir.display(),
        home.url,
        expect.len()
    ));
    Ok(())
}

struct Args {
    root: String,
    /// --out of build, --dir of verify.
    dir: String,
    package: Option<String>,
    home_url: Option<String>,
    allow_local_home: bool,
}

/// The MiOS tree this program is installed in: three levels above the directory it was called from.
fn default_root() -> String {
    let called = std::env::args().next().filter(|name| name.contains('/'));
    let paths = called
        .map(PathBuf::from)
        .into_iter()
        .chain(std::env::current_exe());
    paths
        .filter_map(|path| {
            Some(
                std::path::absolute(path)
                    .ok()?
                    .ancestors()
                    .nth(4)?
                    .to_owned(),
            )
        })
        .find(|root| root.join("usr/share/mios/mios.toml").is_file())
        .map_or("/".into(), |root| root.to_string_lossy().into_owned())
}

/// The options after the subcommand; None when help was asked for.
fn parse_args(building: bool, args: &[String]) -> Res<Option<Args>> {
    let known: &[&str] = match building {
        true => &[
            "--out",
            "--package",
            "--root",
            "--home-url",
            "--allow-local-home",
            "--help",
        ],
        false => &["--dir", "--root", "--help"],
    };
    let mut given: BTreeMap<&str, String> = BTreeMap::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        // An unambiguous beginning of an option names it.
        let hits: Vec<_> = known
            .iter()
            .filter(|k| name.len() > 2 && k.starts_with(name))
            .collect();
        let option = match (known.iter().find(|k| **k == name), hits.as_slice()) {
            (Some(option), _) => *option,
            (None, [option]) => **option,
            (None, []) if name == "-h" => "--help",
            (None, []) => bail!("unrecognized arguments: {arg}"),
            _ => bail!("ambiguous option: {arg}"),
        };
        let value = match option {
            "--help" => return Ok(None),
            "--allow-local-home" if value.is_some() => {
                return Err(format!("argument {option}: ignored explicit argument"))
            }
            "--allow-local-home" => String::new(),
            _ => value
                .or_else(|| {
                    args.next()
                        .filter(|v| !v.starts_with('-') || *v == "-")
                        .cloned()
                })
                .ok_or_else(|| format!("argument {option}: expected one argument"))?,
        };
        given.insert(option, value);
        if given.contains_key("--home-url") && given.contains_key("--allow-local-home") {
            bail!("argument {option}: --home-url and --allow-local-home exclude each other");
        }
    }
    let dir = if building { "--out" } else { "--dir" };
    Ok(Some(Args {
        dir: given
            .remove(dir)
            .ok_or_else(|| format!("the following arguments are required: {dir}"))?,
        root: given.remove("--root").unwrap_or_else(default_root),
        package: given.remove("--package").filter(|p| !p.is_empty()),
        home_url: given.remove("--home-url"),
        allow_local_home: given.contains_key("--allow-local-home"),
    }))
}

extern "C" fn interrupted(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

fn main(args: &[String]) -> i32 {
    let usage = |problem: &str| {
        let _ = writeln!(
            io::stderr(),
            "{USAGE}\nmios-portal-winpack: error: {problem}"
        );
        2
    };
    let help = || {
        let _ = writeln!(io::stdout(), "{USAGE}\n{HELP}");
        0
    };
    let building = match args.first().map(String::as_str) {
        Some("build") => true,
        Some("verify") => false,
        Some("-h" | "--help") => return help(),
        Some(other) => {
            return usage(&format!(
                "invalid choice: {other:?} (choose from build, verify)"
            ))
        }
        None => return usage("the following arguments are required: cmd"),
    };
    let args = match parse_args(building, &args[1..]) {
        Ok(Some(args)) => args,
        Ok(None) => return help(),
        Err(problem) => return usage(&problem),
    };
    let done = if building {
        // Ctrl-C ends the running child and then the build, which removes its working directory on the way out.
        // SAFETY: the handler only stores to an atomic.
        unsafe { libc::signal(libc::SIGINT, interrupted as *const () as libc::sighandler_t) };
        build(&args)
    } else {
        verify(&args)
    };
    match done {
        Ok(()) => 0,
        Err(problem) => {
            let _ = writeln!(io::stderr(), "[mios-portal-winpack] FAIL: {problem}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};

    /// The same three entries (a.js deflated, b.ftl and c.txt stored) as a plain zip and as an optimized jar.
    const PLAIN: &str = "UEsDBBQAAAAIAAAAIVA2n/MkEAAAAGMAAAAEAAAAYS5qcytLLFJIVLBVMLTmKqMREwBQSwMEFAAAAAAAAAAhULBNiOIEAAAABAAAAAUAAABiLmZ0bG9sZApQSwMEFAAAAAAAAAAhUMyLT9sFAAAABQAAAAUAAABjLnR4dGtlcHQKUEsBAhQDFAAAAAgAAAAhUDaf8yQQAAAAYwAAAAQAAAAAAAAAAAAAAIABAAAAAGEuanNQSwECFAMUAAAAAAAAACFQsE2I4gQAAAAEAAAABQAAAAAAAAAAAAAAgAEyAAAAYi5mdGxQSwECFAMUAAAAAAAAACFQzItP2wUAAAAFAAAABQAAAAAAAAAAAAAAgAFZAAAAYy50eHRQSwUGAAAAAAMAAwCYAAAAgQAAAAAA";
    const OPTIMIZED: &str = "5AAAAFBLAQIUAxQAAAAIAAAAIVA2n/MkEAAAAGMAAAAEAAAAAAAAAAAAAACAAbIAAABhLmpzUEsBAhQDFAAAAAAAAAAhULBNiOIEAAAABAAAAAUAAAAAAAAAAAAAAIAB5AAAAGIuZnRsUEsBAhQDFAAAAAAAAAAhUMyLT9sFAAAABQAAAAUAAAAAAAAAAAAAAIABCwEAAGMudHh0UEsFBgAAAAADAAMAmAAAAAQAAAAAAFBLAwQUAAAACAAAACFQNp/zJBAAAABjAAAABAAAAGEuanMrSyxSSFSwVTC05iqjERMAUEsDBBQAAAAAAAAAIVCwTYjiBAAAAAQAAAAFAAAAYi5mdGxvbGQKUEsDBBQAAAAAAAAAIVDMi0/bBQAAAAUAAAAFAAAAYy50eHRrZXB0Cg==";

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn a_repacked_jar_is_the_one_the_python_wrote() {
        let replace = BTreeMap::from([("b.ftl".to_owned(), b"new words\n".to_vec())]);
        for (jar, want) in [
            (
                PLAIN,
                "23b7060d3dd826d625ace657baaaef4a41a6370e31af903a75a054d75885f53d",
            ),
            (
                OPTIMIZED,
                "90b11602046232a13a4858d97db341b45e64df7e39ddcea5845511c0aac5fd24",
            ),
        ] {
            let data = STANDARD.decode(jar).unwrap();
            let old = Jar::new(&data, "j").unwrap();
            assert_eq!(old.payloads().unwrap()["a.js"], b"var a = 1;\n".repeat(9));
            let new = old.repack(&replace).unwrap();
            assert_eq!(sha256(&new), want);
            old.check_repack(&new, &replace).unwrap();
            // A deflated entry too: its packed bytes are gzip's own, its payload is what counts.
            let script = BTreeMap::from([("a.js".to_owned(), b"var b;\n".repeat(50))]);
            let new = old.repack(&script).unwrap();
            old.check_repack(&new, &script).unwrap();
            assert!(old.check_repack(&new, &replace).is_err());
        }
    }

    #[test]
    fn a_damaged_jar_is_refused_by_entry_name() {
        let mut data = STANDARD.decode(PLAIN).unwrap();
        let at = data.windows(4).position(|w| w == b"kept").unwrap();
        data[at] ^= 1;
        let error = Jar::new(&data, "j").unwrap().payloads().unwrap_err();
        assert_eq!(error, "j: c.txt fails its CRC/size check");
        data[36] ^= 0x10;
        let error = Jar::new(&data, "j").unwrap().payloads().unwrap_err();
        assert_eq!(error, "j: a.js fails its CRC/size check");
        assert!(Jar::new(&data[..100], "j").is_err());
        let mut ahead = STANDARD.decode(OPTIMIZED).unwrap();
        ahead[0] += 1;
        assert!(Jar::new(&ahead, "j").is_err());
    }

    #[test]
    fn icons_carry_the_pixels_the_python_made() {
        let image = Image {
            width: 7,
            height: 5,
            pixels: (0..35)
                .map(|i| (i % 7, i / 7))
                .map(|(x, y)| [x * 36, y * 60, x * y * 9, 40 + x * 31 + y * 7])
                .collect(),
        };
        let small = [
            [20, 20, 4, 62],
            [107, 18, 9, 135],
            [193, 19, 15, 208],
            [24, 120, 10, 74],
            [107, 119, 53, 147],
            [192, 119, 96, 220],
            [23, 219, 20, 86],
            [107, 221, 99, 159],
            [191, 219, 175, 232],
        ];
        assert_eq!(image.resize(3, 3).pixels, small);
        let tall = image.resize(4, 9).pixels;
        assert_eq!(
            tall[..4],
            [
                [15, 0, 0, 51],
                [73, 0, 0, 104],
                [141, 0, 0, 160],
                [203, 0, 0, 213]
            ]
        );
        assert_eq!(tall[35], [201, 244, 205, 243]);

        let mut png = image.encode().unwrap();
        assert_eq!(Image::decode(&png).unwrap().pixels, image.pixels);
        let last = png.len() - 20;
        png[last] ^= 1;
        assert!(Image::decode(&png).is_err());
    }

    #[test]
    fn an_archive_entry_may_not_leave_the_app_folder() {
        let archive = |name: &str, length: u32| {
            let mut index = [
                &8u32.to_be_bytes()[..],
                &length.to_be_bytes(),
                &[0, 0, 1, 0xA4],
            ]
            .concat();
            index.extend(name.bytes().chain([0]));
            let size = index.len() as u32;
            [
                b"MAR1",
                &12u32.to_be_bytes()[..],
                b"blob",
                &size.to_be_bytes(),
                &index,
            ]
            .concat()
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.mar");
        let read = |data: Vec<u8>| {
            fs::write(&path, data).unwrap();
            mar_entries(&path)
        };
        let good = read(archive("browser/omni.ja", 4)).unwrap();
        assert_eq!(good["browser/omni.ja"], (8, 4));
        for name in ["../x", "/x", "a//x", "C:x", "a\\x", ""] {
            assert!(read(archive(name, 4))
                .unwrap_err()
                .contains("unsafe MAR entry name"));
        }
        assert!(read(archive("x", 5))
            .unwrap_err()
            .ends_with("lies outside the archive"));
        assert!(read(b"MAR1".to_vec())
            .unwrap_err()
            .ends_with("is not a MAR archive"));
    }

    #[test]
    fn only_a_plain_https_url_is_a_home_page() {
        for good in [
            "https://portal.example.ts.net/",
            "HTTPS://h:8443/a?b#c",
            "https://[::1]/",
        ] {
            assert!(is_home(good), "{good}");
        }
        for bad in [
            "http://localhost:8700/",
            "https://",
            "https:/x",
            "https://user:word@h/",
            "https://h/\"",
            "https://h/a b",
            "https://[::1/",
            "https://a\u{ff0f}b/",
            "https://a\u{ff20}b/",
        ] {
            assert!(!is_home(bad), "{bad}");
        }
        let filled = fill_form(
            "https://{label}.{{{suffix}}}/",
            &[("label", "p"), ("suffix", "s")],
        );
        assert_eq!(filled.unwrap(), "https://p.{s}/");
        assert!(fill_form("{other}", &[("label", "p")]).is_err());
    }

    #[test]
    fn a_repeated_or_stray_ini_line_is_refused() {
        let ini = parse_ini(b"; note\n[App]\nName = A=B\n\n[XRE]\n", "f").unwrap();
        assert_eq!(ini_get(&ini, "App", "Name"), Some("A=B"));
        assert_eq!(
            ini_text(&["note"], &ini),
            b"; note\n[App]\nName=A=B\n\n[XRE]\n"
        );
        assert_eq!(
            parse_ini(b"[A]\nx=1\nx=2\n", "f").unwrap_err(),
            "f:3: key x repeats"
        );
        assert_eq!(
            parse_ini(b"[A]\n[A]\n", "f").unwrap_err(),
            "f:2: section [A] repeats"
        );
        assert!(parse_ini(b"x=1\n", "f").is_err());
    }

    #[test]
    fn arguments_and_a_foreign_root_fail_as_before() {
        assert_eq!(main(&[]), 2);
        assert_eq!(main(&strings(&["build"])), 2);
        assert_eq!(main(&strings(&["verify", "--dir", "x", "--out", "y"])), 2);
        let both = [
            "--out",
            "x",
            "--home-url",
            "https://h/",
            "--allow-local-home",
        ];
        assert!(parse_args(true, &strings(&both)).is_err());
        let args = parse_args(true, &strings(&["--ou=d", "--allow", "--root", "r"]));
        let args = args.unwrap().unwrap();
        assert_eq!(
            (args.dir.as_str(), args.root.as_str(), args.allow_local_home),
            ("d", "r", true)
        );
        let empty = tempfile::tempdir().unwrap();
        let root = empty.path().to_string_lossy();
        assert_eq!(
            main(&strings(&["verify", "--dir", "x", "--root", &root])),
            1
        );
    }
}
