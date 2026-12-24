// AI-hint: Downloads and verifies what the Xbox build needs: the bounded downloader, integrity checks, file-name rules, the Windows update set, and the drivers and guest tools inside the virtio-win package.
// AI-related: usr/libexec/mios/win/xbox/fetch.py, tools/native/mios-install/src/xbox/manifest.rs, tools/native/mios-install/src/xbox/resolve_vendor.rs
use super::{
    base::sha256_file,
    manifest::{signature_tool, verify_file},
    resolve::{self, redact, Call, Http, ResolveError},
    resolve_vendor::{rpm_header, rpm_header_extent},
    value::{repr, Value},
    xml::{self, Element},
};
use mios_runtime::support;
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

pub const TOOLS: &[mios_runtime::Tool] = &[];

const USER_AGENT: &str = "MiOS fetch (xb-15)";
const CHUNK: usize = 1 << 20;
const COMMAND_TIMEOUT_S: u64 = 1800;

/// An artefact could not be fetched or does not verify: the build must abort.
#[derive(Clone, Debug, PartialEq)]
pub struct FetchError(pub String);

pub type Result<T> = std::result::Result<T, FetchError>;

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FetchError {}

impl From<ResolveError> for FetchError {
    fn from(error: ResolveError) -> Self {
        Self(error.0)
    }
}

pub fn refuse<T>(why: impl Into<String>) -> Result<T> {
    Err(FetchError(why.into()))
}

/// Names the path an I/O error is about.
pub fn at(path: &Path) -> impl Fn(io::Error) -> FetchError + '_ {
    move |error| FetchError(format!("{}: {error}", path.display()))
}

/// Payload downloads; tests replace them.
pub trait Download {
    fn tries(&self) -> u32;
    /// `url` as the file `dest`, which appears only when complete and, with `size`, of exactly that size.
    fn get(&self, url: &str, dest: &Path, size: Option<u64>) -> Result<()>;
}

pub struct Downloader {
    pub tries: u32,
}

impl Download for Downloader {
    fn tries(&self) -> u32 {
        self.tries.max(1)
    }

    fn get(&self, url: &str, dest: &Path, size: Option<u64>) -> Result<()> {
        let mut part = dest.as_os_str().to_owned();
        part.push(".part");
        let part = Path::new(&part);
        let mut attempt = 1;
        let failed = loop {
            let got = stream(url, part, size).and_then(|n| {
                if size.is_none_or(|size| size == n) {
                    fs::rename(part, dest)?;
                }
                Ok(n)
            });
            let wrong = match (&got, size) {
                (Ok(n), Some(size)) if *n > size => format!("more than the resolved {size} bytes"),
                (Ok(n), Some(size)) if *n < size => format!("got {n} bytes, resolved size {size}"),
                (Ok(_), _) => return Ok(()),
                (Err(_), _) => String::new(),
            };
            let _ = fs::remove_file(part);
            match got {
                Ok(_) => return refuse(format!("{}: {wrong}", redact(url))),
                Err(error) if attempt >= self.tries() => break error,
                Err(_) => std::thread::sleep(Duration::from_secs((1 << attempt.min(5)).min(30))),
            }
            attempt += 1;
        };
        refuse(format!(
            "GET {} failed after {attempt} tries: {failed}",
            redact(url)
        ))
    }
}

/// Streams the body to `path`, synced, and returns its length: at most one byte past `size`.
fn stream(url: &str, path: &Path, size: Option<u64>) -> io::Result<u64> {
    let web = ["http://", "https://"].iter().any(|s| url.starts_with(s));
    if !web || !url.chars().all(|c| c.is_ascii_graphic()) {
        return Err(io::Error::other(
            "not an http or https URL in printable ASCII",
        ));
    }
    let mut file = File::create(path)?;
    // The URL may carry a signed token, so it goes in on stdin and not in argv. The limits bound a stall, not the
    // whole transfer.
    let mut child = Command::new("curl")
        .args("-q -sSfL --globoff --path-as-is --max-redirs 10 --proto =http,https".split(' '))
        .args("--connect-timeout 120 --speed-limit 1 --speed-time 120 -K -".split(' '))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| io::Error::other(format!("curl: {e}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        let url = url.replace('\\', "\\\\").replace('"', "\\\"");
        // A curl that died early says why on stderr.
        let _ = write!(stdin, "user-agent = \"{USER_AGENT}\"\nheader = \"Accept-Encoding: identity\"\nurl = \"{url}\"\n");
    }
    let limit = size.map_or(u64::MAX, |size| size.saturating_add(1));
    let copied = match child.stdout.take() {
        Some(body) => {
            let mut body = io::BufReader::with_capacity(CHUNK, body).take(limit);
            io::copy(&mut body, &mut file).and_then(|n| file.sync_all().map(|()| n))
        }
        None => Ok(0),
    };
    let cut = !matches!(&copied, Ok(n) if *n < limit);
    if cut {
        let _ = child.kill();
    }
    let done = child.wait_with_output()?;
    if !cut && !done.status.success() {
        let why = String::from_utf8_lossy(&done.stderr);
        return Err(io::Error::other(why.trim().to_owned()));
    }
    copied
}

/// Checks `path` against the manifest and removes it when it does not match. An Authenticode anchor without a
/// signature tool on this host is checked by size here; the worker and the guest both check its signature before use.
pub fn verify(manifest: &Value, artifact: &str, path: &Path, member: Option<&str>) -> Result<()> {
    let integrity = &manifest["artifacts"][artifact]["integrity"];
    let checked = if integrity["kind"].text() == "authenticode" && signature_tool().is_none() {
        match fs::metadata(path) {
            Ok(st) if size_of(integrity) == Some(st.len()) => Ok(()),
            Ok(st) => Err(format!(
                "{}: size {} != published {}",
                base_name(path),
                st.len(),
                integrity["size"]
            )),
            Err(error) => Err(error.to_string()),
        }
    } else {
        let checked = verify_file(manifest, artifact, path, member);
        checked.map(drop).map_err(|error| error.to_string())
    };
    checked.or_else(|why| {
        let _ = fs::remove_file(path);
        refuse(format!("[{artifact}] {why}"))
    })
}

/// The size a manifest row lists.
pub fn size_of(row: &Value) -> Option<u64> {
    row["size"].to_string().parse().ok()
}

/// Whether `path` is a regular file with the row's size and sha256.
pub fn matches_row(path: &Path, row: &Value) -> bool {
    fs::metadata(path).is_ok_and(|st| st.is_file() && size_of(row) == Some(st.len()))
        && sha256_file(path).is_ok_and(|sha256| sha256 == row["sha256"].text())
}

fn base_name(path: &Path) -> std::borrow::Cow<'_, str> {
    path.file_name().unwrap_or_default().to_string_lossy()
}

/// The last path segment of a URL, "" when it has none.
pub fn url_name(url: &str) -> &str {
    let whole = url.split(['?', '#']).next().unwrap_or_default();
    let rest = whole.split_once("://").map_or(whole, |(_, rest)| rest);
    rest.rsplit_once('/').map_or("", |(_, name)| name)
}

/// A file name joined onto a work directory. It starts with a letter or digit, so it is never empty, "." or "..", and
/// it has no separator. `also` holds characters allowed after the first besides letters, digits, "_", "." and "-".
pub fn safe_name<'a>(name: &'a str, what: &str, also: &str, label: &str) -> Result<&'a str> {
    let rest = |c: char| c.is_alphanumeric() || "_.-".contains(c) || also.contains(c);
    if name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(rest) {
        return Ok(name);
    }
    refuse(format!("[{what}] unsafe {label} {}", repr(name)))
}

/// The manifest's entry for an artefact, which must carry an integrity anchor.
pub fn artifact<'a>(manifest: &'a Value, name: &str) -> Result<&'a Value> {
    let entry = &manifest["artifacts"][name];
    if entry["integrity"].truthy() {
        return Ok(entry);
    }
    refuse(format!(
        "build-manifest.json has no verified entry for {name} (run resolve_latest.py first)"
    ))
}

/// A value the rendered spec must have.
pub fn setting(spec: &Value, dotted: &str) -> Result<String> {
    match spec.at(dotted) {
        Some(value) => Ok(value.to_string()),
        None => refuse(format!("xbox-spec.json has no {dotted}")),
    }
}

/// The update service's `get.php` answer for `query`, with fresh signed URLs in its `files`.
pub fn live_answer(spec: &Value, query: &str, tries: u32, http: &dyn Http) -> Result<Value> {
    let api = setting(spec, "spec.resolve.uupdump_api")?;
    let url = format!("{}/get.php?{query}", api.trim_end_matches('/'));
    let call = Call {
        tries,
        ..resolve::UUP
    };
    Ok(resolve::fetch(http, &url, &call)?.json()?["response"].clone())
}

/// The URL of a live file, which must still be the resolved one.
pub fn live_url<'a>(live: &'a Value, row: &Value, label: &str) -> Result<&'a str> {
    if live["sha256"].text().to_lowercase() != row["sha256"].text() {
        return refuse(format!(
            "[windows_uup] {label}: live sha256 differs from the resolved list"
        ));
    }
    let url = live["url"].text();
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return refuse(format!("[windows_uup] {label}: no download URL"));
    }
    Ok(url)
}

/// The Windows update set in `dest`. The live file set must be exactly the resolved one; a file an interrupted fetch
/// already verified is kept.
pub fn fetch_uup(
    manifest: &Value,
    spec: &Value,
    dest: &Path,
    dl: &dyn Download,
    http: &dyn Http,
) -> Result<()> {
    let art = artifact(manifest, "windows_uup")?;
    let query = format!(
        "id={}&lang={}&edition={}",
        art["uuid"], art["lang"], art["edition"]
    );
    let rows = art["files"].rows().iter();
    let want: BTreeMap<&str, &Value> = rows.map(|row| (row["name"].text(), row)).collect();
    let names: BTreeSet<&str> = want.keys().copied().collect();
    let refresh = || {
        let got = live_answer(spec, &query, dl.tries(), http)?;
        let files = &got["files"];
        let Some(live) = files.as_dict().filter(|files| !files.is_empty()) else {
            return refuse(format!(
                "[windows_uup] get.php returned no file list ({})",
                got["error"]
            ));
        };
        let live: BTreeSet<&str> = live.keys().collect();
        let differ = live.symmetric_difference(&names).count();
        if differ > 0 {
            return refuse(format!("[windows_uup] the live file set differs from the resolved one ({differ} names); re-resolve (the build moved on)"));
        }
        Ok(files.clone())
    };
    let mut files = refresh()?;
    fs::create_dir_all(dest).map_err(at(dest))?;
    for (name, row) in want {
        if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
            return refuse(format!("[windows_uup] unsafe file name {}", repr(name)));
        }
        let path = dest.join(name);
        if matches_row(&path, row) {
            continue;
        }
        let Some(size) = size_of(row) else {
            return refuse(format!("[windows_uup] {name}: no resolved size"));
        };
        // A signed URL expires: a failed download gets a fresh one, twice.
        let mut left = 2;
        while let Err(error) = dl.get(live_url(&files[name], row, name)?, &path, Some(size)) {
            if left == 0 {
                return Err(error);
            }
            left -= 1;
            http.sleep(5.0);
            files = refresh()?;
        }
        verify(manifest, "windows_uup", &path, Some(name))?;
    }
    Ok(())
}

fn run(argv: &[&str]) -> Result<()> {
    let done = support::run(argv, None, Some(Duration::from_secs(COMMAND_TIMEOUT_S)))
        .map_err(|error| FetchError(format!("{} failed: {error}", argv[0])))?;
    if done.code != 0 {
        return refuse(format!(
            "{} failed rc={}: {}",
            argv[0],
            done.code,
            tail(&done.stderr)
        ));
    }
    Ok(())
}

/// The end of a command's stderr.
fn tail(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let skip = text.chars().count().saturating_sub(300);
    text.chars().skip(skip).collect()
}

/// `dir`, new and empty.
fn fresh(dir: &Path) -> Result<()> {
    let _ = fs::remove_dir_all(dir);
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent).map_err(at(parent))?;
    }
    fs::create_dir(dir).map_err(at(dir))
}

/// The bytes only: the copy gets this process's default mode.
fn copy_bytes(from: &Path, to: &Path) -> Result<()> {
    let mut source = File::open(from).map_err(at(from))?;
    let mut target = File::create(to).map_err(at(to))?;
    io::copy(&mut source, &mut target).map_err(at(to))?;
    Ok(())
}

/// The members taken from the package; the guest agent has a channel of its own.
const VIRTIO_ROLES: [&str; 3] = ["iso", "guest_tools", "gt_msi"];

/// The ISO, guest-tools bundle and driver MSI of a virtio-win RPM that already passed CHECKSUM, below `ex`. Its header
/// must be the resolved one, which is what anchors the sha256 pins, and each member must match its pin. Any mismatch
/// removes what was extracted.
fn extract_rpm_members(manifest: &Value, rpm: &Path, ex: &Path) -> Result<[PathBuf; 3]> {
    let art = artifact(manifest, "virtio_win")?;
    let members = VIRTIO_ROLES.map(|role| art["members"][role].text());
    let pin = |member: &str| &art["member_digests"][member];
    let unpinned = |member: &&str| member.is_empty() || !pin(member).truthy();
    if members.iter().any(unpinned) || !art["rpm_header_sha256"].truthy() {
        return refuse(
            "[virtio_win] build-manifest.json records no sha256 per virtio-win member (re-resolve)",
        );
    }
    let mut file = File::open(rpm).map_err(at(rpm))?;
    let mut head = Vec::new();
    let mut read_to = |head: &mut Vec<u8>, size: usize| {
        let missing = size.saturating_sub(head.len()) as u64;
        let read = Read::by_ref(&mut file).take(missing).read_to_end(head);
        read.map_err(at(rpm))
    };
    read_to(&mut head, CHUNK)?;
    let named = |e: ResolveError| FetchError(format!("[virtio_win] {}: {e}", base_name(rpm)));
    let need = rpm_header_extent(&head).map_err(named)?;
    read_to(&mut head, need)?;
    let info = rpm_header(&head[..need.min(head.len())]).map_err(named)?;
    if info.header_sha256 != art["rpm_header_sha256"].text() {
        return refuse(
            "[virtio_win] the downloaded RPM's header is not the resolved one (re-resolve)",
        );
    }
    for member in members {
        let pin = pin(member);
        if !info.files.get(member).is_some_and(|file| {
            file.sha256 == pin["sha256"].text() && Some(file.size) == size_of(pin)
        }) {
            return refuse(format!(
                "[virtio_win] {member}: the RPM header digest differs from the resolved one"
            ));
        }
    }
    fresh(ex)?;
    let extracted = unpack(rpm, ex, &members).and_then(|()| {
        for member in members {
            let path = ex.join(member);
            if path.is_symlink() || !matches_row(&path, pin(member)) {
                return refuse(format!("[virtio_win] {member}: missing, or its sha256/size differs from the RPM header pin"));
            }
        }
        Ok(members.map(|member| ex.join(member)))
    });
    if extracted.is_err() {
        let _ = fs::remove_dir_all(ex);
    }
    extracted
}

/// `rpm2cpio | cpio`, each under its own time limit.
fn unpack(rpm: &Path, ex: &Path, members: &[&str]) -> Result<()> {
    let limited = |program: &str| {
        let mut command = Command::new("timeout");
        command.args(["--foreground", &COMMAND_TIMEOUT_S.to_string(), program]);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    };
    let failed =
        |program: &str, why: String| FetchError(format!("[virtio_win] {program} failed: {why}"));
    let mut reader = limited("rpm2cpio")
        .arg(rpm)
        .spawn()
        .map_err(|e| failed("rpm2cpio", e.to_string()))?;
    let archive = reader.stdout.take().map_or_else(Stdio::null, Stdio::from);
    let cpio = limited("cpio")
        .args(["-idm", "--no-absolute-filenames", "--quiet"])
        .args(members.iter().map(|member| format!("./{member}")))
        .current_dir(ex)
        .stdin(archive)
        .output();
    // The pipe is closed by now, so the reader ends even when cpio did not start.
    for (program, done) in [("rpm2cpio", reader.wait_with_output()), ("cpio", cpio)] {
        let done = done.map_err(|e| failed(program, e.to_string()))?;
        if !done.status.success() {
            let why = format!("{}: {}", done.status, tail(&done.stderr));
            return Err(failed(program, why));
        }
    }
    Ok(())
}

pub struct Virtio {
    pub gt_msi: PathBuf,
    pub spice_msi: PathBuf,
    pub drivers: PathBuf,
}

/// The virtio-win package: the driver MSI, the SPICE agent MSI carved from the guest-tools bundle, and the driver tree.
pub fn fetch_virtio(
    manifest: &Value,
    spec: &Value,
    work: &Path,
    dl: &dyn Download,
) -> Result<Virtio> {
    let url = artifact(manifest, "virtio_win")?["fetch"].text();
    let rpm = work.join(safe_name(url_name(url), "virtio_win", "", "file name")?);
    if !rpm.is_file() {
        dl.get(url, &rpm, None)?;
    }
    // CHECKSUM is the only digest upstream publishes; the RPM header adds a sha256 per member.
    verify(manifest, "virtio_win", &rpm, None)?;
    let [iso, bundle, driver_msi] = extract_rpm_members(manifest, &rpm, &work.join("virtio-rpm"))?;
    let tool = |key: &str| setting(spec, &format!("spec.guest_tools.{key}"));
    let msi_dir = work.join("virtio-msi");
    fresh(&msi_dir)?;
    // The driver MSI, never the bundle itself: run silently, the bundle fails.
    let gt_msi = msi_dir.join(tool("virtio_win_guest_tools.file")?);
    copy_bytes(&driver_msi, &gt_msi)?;
    let spice_msi = msi_dir.join(tool("spice_vdagent.package")?);
    let product = tool("spice_vdagent.product")?;
    carve_burn_msi(&bundle, &product, &work.join("burn"), &spice_msi)?;
    let drivers = stage_virtio_drivers(&iso, &spec["spec"]["drivers"]["virtio_win"], work)?;
    Ok(Virtio {
        gt_msi,
        spice_msi,
        drivers,
    })
}

/// Every well-formed cabinet in `data`: its magic, zero reserved fields, version 1.3 and a size that fits.
fn cabinets(mut data: &[u8]) -> Vec<&[u8]> {
    let mut found = Vec::new();
    while let Some(start) = data.windows(4).position(|w| w == b"MSCF") {
        data = &data[start..];
        let mut next = 4;
        if let Some(head) = data.get(..36) {
            let size = u32::from_le_bytes([head[8], head[9], head[10], head[11]]) as usize;
            let reserved = [&head[4..8], &head[12..16], &head[20..24]].concat();
            let sound = head[24..26] == [3, 1] && reserved.iter().all(|b| *b == 0);
            if sound && (36..=data.len()).contains(&size) {
                found.push(&data[..size]);
                next = size;
            }
        }
        data = &data[next..];
    }
    found
}

/// The manifest of a Burn bundle, and the directory its attached container was extracted to.
fn burn_payloads(bundle: &Path, work: &Path) -> Result<(Element, PathBuf)> {
    let data = fs::read(bundle).map_err(at(bundle))?;
    let cabs = cabinets(&data);
    let [ui, attached, ..] = cabs[..] else {
        return refuse(format!(
            "[virtio_win] {} is not a Burn bundle with an attached container",
            base_name(bundle)
        ));
    };
    fresh(work)?;
    let extract = |name: &str, body: &[u8]| -> Result<PathBuf> {
        let (cab, dir) = (work.join(format!("{name}.cab")), work.join(name));
        fs::create_dir(&dir).map_err(at(&dir))?;
        fs::write(&cab, body).map_err(at(&cab))?;
        let into = format!("-o{}", dir.display());
        run(&[
            "7z",
            "e",
            "-y",
            "-bd",
            "-ssc-",
            &into,
            &cab.to_string_lossy(),
        ])?;
        Ok(dir)
    };
    let manifest = extract("c0", ui)?.join("0");
    let payloads = extract("c1", attached)?;
    if !manifest.is_file() {
        return refuse("[virtio_win] the Burn UX container carries no manifest");
    }
    let root = xml::parse(&fs::read(&manifest).map_err(at(&manifest))?)
        .map_err(|e| FetchError(format!("[virtio_win] Burn manifest is not XML ({e})")))?;
    Ok((root, payloads))
}

/// Copies to `dest` the bundle's one 64-bit MSI that carries `product`, after its SHA-1 matched the bundle's manifest.
fn carve_burn_msi(bundle: &Path, product: &str, work: &Path, dest: &Path) -> Result<()> {
    let (root, files) = burn_payloads(bundle, work)?;
    let named = |tag: &'static str| root.iter().filter(move |e| e.local() == tag);
    let mut hits = Vec::new();
    for package in named("MsiPackage") {
        if package.get("InstallCondition").unwrap_or_default().trim() != "VersionNT64" {
            continue;
        }
        for link in package
            .children
            .iter()
            .filter(|e| e.local() == "PayloadRef")
        {
            let payload = named("Payload").filter(|p| p.get("Id") == link.get("Id"));
            let Some(payload) = payload.last() else {
                continue;
            };
            // A plain name only: the source stays inside the container's directory.
            let name = payload.get("SourcePath").unwrap_or_default();
            let source = files.join(name);
            if Path::new(name).file_name() != Some(name.as_ref()) || !source.is_file() {
                continue;
            }
            let body = fs::read(&source).map_err(at(&source))?;
            let product = product.as_bytes();
            if !product.is_empty() && !body.windows(product.len()).any(|w| w == product) {
                continue;
            }
            let want = payload.get("Hash").unwrap_or_default().to_lowercase();
            if format!("{:x}", Sha1::digest(&body)) != want {
                return refuse(format!(
                    "[virtio_win] Burn payload {} does not match its manifest SHA-1",
                    payload.get("FilePath").unwrap_or_default()
                ));
            }
            hits.push(source);
        }
    }
    let [source] = &hits[..] else {
        return refuse(format!(
            "[virtio_win] {} 64-bit MSI packages carry {} in {} (need exactly one)",
            hits.len(),
            repr(product),
            base_name(bundle)
        ));
    };
    if let Some(dir) = dest.parent() {
        fs::create_dir_all(dir).map_err(at(dir))?;
    }
    copy_bytes(source, dest)?;
    let _ = fs::remove_dir_all(work);
    Ok(())
}

/// `work/drivers/<inf>/<os_dir>/<arch>`: the ISO directory of every driver the spec lists, found by its .inf name in any
/// case.
fn stage_virtio_drivers(iso: &Path, virtio: &Value, work: &Path) -> Result<PathBuf> {
    let (raw, drivers) = (work.join("drivers-raw"), work.join("drivers"));
    let Some(infs) = virtio["inf"].as_list() else {
        return refuse("xbox-spec.json has no spec.drivers.virtio_win.inf");
    };
    let place = format!(
        "{}/{}",
        setting(virtio, "os_dir")?,
        setting(virtio, "arch")?
    );
    fresh(&raw)?;
    let into = format!("-o{}", raw.display());
    let below = format!("*/{place}/*");
    run(&[
        "7z",
        "x",
        "-y",
        "-bd",
        "-ssc-",
        &into,
        &iso.to_string_lossy(),
        &below,
    ])?;
    let staged = (|| {
        let mut found = BTreeMap::new();
        inf_dirs(&raw, &mut found).map_err(at(&raw))?;
        fresh(&drivers)?;
        for inf in infs {
            let inf = inf.to_string();
            let Some(source) = found.get(&inf.to_lowercase()) else {
                return refuse(format!(
                    "[virtio_win] driver {inf} has no {place} .inf in the resolved ISO"
                ));
            };
            let target = drivers.join(&inf).join(&place);
            fs::create_dir_all(&target).map_err(at(&target))?;
            let (source, target) = (source.to_string_lossy(), target.to_string_lossy());
            run(&["cp", "-rLpT", "--", &source, &target])?;
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&raw);
    staged.map(|()| drivers)
}

/// Lower-case .inf stem to the directory that holds it; the deepest directory wins over the ones above it.
fn inf_dirs(dir: &Path, found: &mut BTreeMap<String, PathBuf>) -> io::Result<()> {
    let mut below = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if entry.file_type()?.is_dir() {
            below.push(entry.path());
        } else if let Some(stem) = name.strip_suffix(".inf") {
            found.insert(stem.to_owned(), dir.to_owned());
        }
    }
    below.iter().try_for_each(|dir| inf_dirs(dir, found))
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::resolve::{Failure, Response};
    use super::*;
    use crate::dict;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::{cell::RefCell, net::TcpListener};

    /// A package, gzipped: v.iso (one network driver), t.exe (the bundle below) and g.msi ("msi").
    pub(in crate::xbox) const RPM: &str = "H4sIAAAAAAAC/52SeVATVxzHN4DhUFRAGWt0KI7WGiXZ3ew5YiqOEQ9AvKgWRffEgJAQQlSOiqKIxTIYbAcPPAC1jQKloHiMAipSEQzIaGUYFBAUJB5oq4xV6CLb1nH8q+/Nb37v897v9/3tvt97cvJpsz0gDIlJazBqdT4btdHA/x0SYNjHWxkFXZJ/TwHAT3Bugpf+s0dBOAUxJMTgCExgFIZgFIPCMEnDFMiCBIgQHEpiFEqRiIrkEJBkYZZnGRJncRCBee4TdVwFWQIA7Ls+rCNwt8jDRX4ssscQOzgIftDGCSZciYN0yAOTRR7McxJMLrKnGP9czF8t8h/i+Zqh+PefNchhIruL8exQfck0kTmRFUPskTWkJ0E+6g6ogBQqEAYg8d8EbanQM7tlW/MHJ85DLELCiIrjMAzGcZCmWZ7HWQpmOAZFOFpFwAxLsjjG8hROgwhJYTDIMQiKszSK0wBFgxxFqyAWBBEVg/M0SkEghPMEx2AwTSIoQmAqhgBxHiUJFOdgjMURjCcgRsWjOI4AQstUNAWTKMbCGA9xBENAHMlxKhYlEILhCYqkQVrQQiiCZFAWomlBgIYRnFGhICr21KXrw3cUroiK1QJGBbeJA0wKbawOUMbFGpSx6ykDp/zvcpQAo9fqgPB4rf59mpNXutP7hd3AkxV10Y2zR99Djml8HOXE5zEVxa3SV4UDKfsnNS+Yu3zpnNCxzrtSZDrzCubC3ZujHPMNkhXtl48pgfDoNNmoypzhG+9tDaTxmKyQ6G7XawbTw5e22ke9AZ6W4B1OGezZiN/MrRv8nBdlarIXZk6MnHDfOVG9fpX64YWro3a9PuK/+tKNPRX2R84cyil3lr6IaOuakp2pide16pNO1Bx+WupreuxtTH2w8FaDYYNm/HnlxAsDfcbTh4++ab0060ZLVVvY721pzfrInn3n/Jsa0+5/X9rjWB4HZpQ6ZHsflJRVvE4p8l+r7q9N9jCEtHbObU1Y8N0WWeIUt0Tmzl8nFsd8s+TBmNrKR2W6m4qY8+zXntIe34v3Gk7cnwcetOnaVr8r+LLP/GZmh97LPjhJ0n/jqxm3fUp8V27h/F+9c7Ly8DrFrcOal71q2bOahkIKmBC/u97t1tYr1TubrtgsDb0tlk6zdOSc489KW45UnLmsH/C2Ov7paTqVHDu/5bVdkZshztqWkG9t1Nb3VQaZok7zF6MTfqxbbrNrfuIW7fVrwL7SmDqXUKajeGzwIp9J7LjUsDF7zcnssOuw/ED8Z3IzZcmVO2/WbN+8g4sISbJGuJetWldckh4la55R0hn3Nn7M3Vy/QKurTztdXqGemjRrhE/NXfW8Vd9KZyJVI6tsbMEpmaZhL+s3XTsenrzdmF8DrsWO5RZGHrd0L1wScGXkmt05YFVQWpNzrkuneb41aErRdLNZeX1bWG1jxL56ZEQgzpX8VJk43jRHbuLTLZEnbyfvntR+FS8867f+dLNxZ2BX+Q+h6zb+4hXMMaF7Vn4Bu8zoGN3REZO3of0aO2H/Tq/w7BzXupozvcYD52bP2yvP0y94NjWAe5BneZGVUnanu9qjXxKweJNvPbH/uSbzoH74tshqvcNRbyPj7p56bWJ8k7p7af/tApc8vFgG54J3xnZfbZp6qMeW/lbZZos0BM0Gxr2d3Df/UUdWiInhEpYV+U6Lemg451fZD/y8JqO6ywUA/ga8/tbr5gUAAA==";
    /// A bundle with a driver MSI, a 32-bit agent MSI and the 64-bit agent MSI, gzipped.
    const BUNDLE: &str = "H4sIAAAAAAAC/+1T0W6bMBQly8Ne9rYPGPPzFGyDDUwhkjFBywNdtlSbtDcPnMRaAhU4bfoFU6V9Zb+kbkKaVMlDVO1tM7J878H3noPxyX5Y/8c/PLIJTx/X++42/9Di3U7HetXGX8zsmPm7u6t6b26NbcHNji26RVZw8/que9ftx6u6zESpprLR9nq5KJsIzLW++ug4TT6XS9H0liqvq6aa6l5eLZ0btXYwhIHzWAkG/bG4XVSisEdFBK5vVO8KAjtVCzkWer5HPonGZH6CUBzHLMF0iBGhiBCUcpZC6sXcd30Ph9SFIQX2WOS/xEyVswjI5U9ZFLIA9qRa1XnbWJimvCq1UKWsI/BdrZnWwigunlDgnFCHjtShnToSpCxOXO4RHAyDAMUeQgz5BIYp9xLGAu4HjCbuOerQy9ThI3V4pw67PiRDF2JCQ0Y9Gg4JZkloTotDHscB44QnAQzPUYfPUsfnJhz0s0ZtO8pn/3hUNlosFqaiUFpVZQS+yboxwcUl9YDdJhGAPQR7ZH9RvsrpYR/D4+wZTrOhU2wXny/tFzCisxjxX/o+fMTmtKfqHBpvsFrvHP7HOnb4ztCydfhr67nDBbTePMEthDbQ20MIb5J35ilqdW30Z5ORzWay1LaL9zH1HgC4Vj2gbgYAAA==";

    pub(in crate::xbox) fn unpacked(text: &str) -> Vec<u8> {
        let mut data = Vec::new();
        let packed = STANDARD.decode(text).unwrap();
        flate2::read::GzDecoder::new(&packed[..])
            .read_to_end(&mut data)
            .unwrap();
        data
    }
    fn why<T>(got: Result<T>) -> String {
        got.err().unwrap().0
    }

    /// Answers one connection per reply, then stops listening.
    fn serve(replies: Vec<&'static str>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a.cab?P4=token", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let mut asked = Vec::new();
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    head.push(byte[0]);
                }
                asked.push(String::from_utf8(head).unwrap());
                let _ = stream.write_all(reply.as_bytes());
            }
            asked
        });
        (url, worker)
    }

    #[test]
    fn downloads_are_bounded_retried_and_never_partial() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a.cab");
        let good = "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc";
        let get = |tries, size, replies| {
            let (url, worker) = serve(replies);
            let got = Downloader { tries }.get(&url, &dest, size);
            (got.map_err(|e| e.0), url, worker.join().unwrap())
        };
        let gone = "HTTP/1.1 503 no\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let short = "HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nabc";
        let (got, _, asked) = get(2, Some(3), vec![gone, good]);
        assert_eq!((got, asked.len()), (Ok(()), 2));
        assert!(asked[0].contains(USER_AGENT));
        assert_eq!(fs::read(&dest).unwrap(), b"abc");
        fs::remove_file(&dest).unwrap();
        for (size, reply, want) in [
            (2, good, "more than the resolved 2 bytes"),
            (4, good, "got 3 bytes, resolved size 4"),
            (3, gone, "failed after 1 tries: curl: (22) "),
            (9, short, "failed after 1 tries: curl: (18) "),
        ] {
            let (got, url, _) = get(1, Some(size), vec![reply]);
            let error = got.unwrap_err();
            assert!(
                error.contains(&url.replace("P4=token", "<signed>")),
                "{error}"
            );
            assert!(error.contains(want), "{error}");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        }
        assert!(
            why(Downloader { tries: 1 }.get("file:///etc/hostname", &dest, None))
                .contains("not an http or https URL")
        );
    }

    struct Live(RefCell<Vec<Value>>);
    impl Http for Live {
        fn request(&self, url: &str, _: &Call) -> std::result::Result<Response, Failure> {
            assert_eq!(
                url,
                "https://api.test/get.php?id=u&lang=en-us&edition=professional"
            );
            let files = self.0.borrow_mut().remove(0);
            let body = dict! {"response" => dict! {"files" => files}};
            Ok(Response::new(200, &[], body.json().dumps(false, true)))
        }
        fn sleep(&self, _: f64) {}
    }
    /// Serves "x" for every URL but an expired one.
    struct Fake;
    impl Download for Fake {
        fn tries(&self) -> u32 {
            1
        }
        fn get(&self, url: &str, dest: &Path, _: Option<u64>) -> Result<()> {
            if url.contains("expired") {
                return refuse("HTTP 403");
            }
            let body = if url.contains("evil") { "y" } else { "x" };
            fs::write(dest, body).map_err(at(dest))
        }
    }

    #[test]
    fn the_update_set_is_the_resolved_one() {
        const X: &str = "2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881";
        let dir = tempfile::tempdir().unwrap();
        let spec =
            dict! {"spec" => dict! {"resolve" => dict! {"uupdump_api" => "https://api.test/"}}};
        let row = dict! {"name" => "a.esd", "sha256" => X, "size" => 1};
        let manifest = dict! {"artifacts" => dict! {"windows_uup" => dict! {
            "uuid" => "u", "lang" => "en-us", "edition" => "professional",
            "integrity" => dict! {"kind" => "sha256-per-file"}, "files" => vec![row],
        }}};
        let file = |sha256: &str, url: &str| dict! {"sha256" => sha256, "url" => url};
        let live = |url: &str| dict! {"a.esd" => file(&X.to_uppercase(), url)};
        let fetch = |replies: Vec<Value>| {
            fetch_uup(&manifest, &spec, dir.path(), &Fake, &Live(replies.into()))
        };
        let old = "https://expired.test/a";
        for (replies, want) in [
            (vec![Value::Null], "get.php returned no file list (None)"),
            (
                vec![dict! {"a.esd" => file(X, old), "b.cab" => file(X, old)}],
                "the live file set differs from the resolved one (1 names); re-resolve (the build moved on)",
            ),
            (
                vec![dict! {"a.esd" => file("00", old)}],
                "a.esd: live sha256 differs from the resolved list",
            ),
            (vec![live("ftp://x/a")], "a.esd: no download URL"),
            (
                vec![live("https://evil.test/a")],
                "a.esd: sha256/size mismatch against the resolved UUP file list",
            ),
        ] {
            assert_eq!(why(fetch(replies)), format!("[windows_uup] {want}"));
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        }
        assert_eq!(why(fetch(vec![live(old); 3])), "HTTP 403");
        fetch(vec![live(old), live(old), live("https://fresh.test/a")]).unwrap();
        assert_eq!(fs::read(dir.path().join("a.esd")).unwrap(), b"x");
        fetch(vec![live(old)]).unwrap(); // verified before: not fetched again
    }

    /// The manifest entry of the package, with its sha256 pins.
    pub(in crate::xbox) fn package(header: &str, pins: &Value) -> Value {
        let at = |name: &str| format!("usr/share/virtio-win/{name}");
        let members =
            dict! {"iso" => at("v.iso"), "guest_tools" => at("t.exe"), "gt_msi" => at("g.msi")};
        let md5 = format!("{:x}", md5::Md5::digest(unpacked(RPM)));
        dict! {"artifacts" => dict! {"virtio_win" => dict! {
            "integrity" => dict! {"kind" => "md5", "value" => md5}, "fetch" => "https://v.test/d/v.rpm",
            "members" => members, "rpm_header_sha256" => header, "member_digests" => pins,
        }}}
    }
    pub(in crate::xbox) fn header_and_pins() -> (String, Value) {
        let info = rpm_header(&unpacked(RPM)).unwrap();
        let pins = info.files.iter().map(|(path, file)| {
            let size = i64::try_from(file.size).unwrap();
            (path, dict! {"sha256" => &file.sha256, "size" => size})
        });
        (info.header_sha256, pins.collect())
    }

    #[test]
    fn package_members_match_the_header_pins() {
        let dir = tempfile::tempdir().unwrap();
        let (rpm, ex) = (dir.path().join("v.rpm"), dir.path().join("ex"));
        let data = unpacked(RPM);
        let (header, pins) = header_and_pins();
        let good = package(&header, &pins);
        let extract = |manifest: &Value, data: &[u8]| {
            fs::write(&rpm, data).unwrap();
            extract_rpm_members(manifest, &rpm, &ex)
        };
        let members = extract(&good, &data).unwrap();
        for ((_, path), member) in good["artifacts"]["virtio_win"]["members"]
            .as_dict()
            .unwrap()
            .items()
            .zip(members)
        {
            let pin = &pins[path.text()];
            assert_eq!(pin["sha256"].text(), sha256_file(&member).unwrap());
        }
        let payload = data.windows(2).position(|w| w == [0x1f, 0x8b]).unwrap();
        // The same headers over a changed payload.
        let mut archive = Vec::new();
        let mut unzip = flate2::read::GzDecoder::new(&data[payload..]);
        unzip.read_to_end(&mut archive).unwrap();
        let body = archive.windows(4).rposition(|w| w == b"msi\0").unwrap();
        archive[body + 1] = b'z';
        let mut zip = flate2::write::GzEncoder::new(data[..payload].to_vec(), Default::default());
        zip.write_all(&archive).unwrap();
        let tampered = zip.finish().unwrap();
        let mut other = pins.clone();
        let row = dict! {"sha256" => "f".repeat(64), "size" => 3};
        let rows = other.as_dict_mut().unwrap();
        rows.insert("usr/share/virtio-win/g.msi", row);
        for (manifest, data, want) in [
            (package(&header, &other), &data[..], "usr/share/virtio-win/g.msi: the RPM header digest differs from the resolved one"),
            (package("0", &pins), &data, "the downloaded RPM's header is not the resolved one (re-resolve)"),
            (package(&header, &Value::Null), &data, "build-manifest.json records no sha256 per virtio-win member (re-resolve)"),
            (good.clone(), b"x", "v.rpm: not an RPM (lead magic missing)"),
            (good.clone(), &tampered, "usr/share/virtio-win/g.msi: missing, or its sha256/size differs from the RPM header pin"),
        ] {
            assert_eq!(why(extract(&manifest, data)), format!("[virtio_win] {want}"));
        }
        let error = why(extract(&good, &data[..payload + 20]));
        assert!(
            error.starts_with("[virtio_win] rpm2cpio failed: "),
            "{error}"
        );
        assert!(!ex.exists());
    }

    #[test]
    fn the_package_becomes_installers_and_drivers() {
        struct Upstream;
        impl Download for Upstream {
            fn tries(&self) -> u32 {
                1
            }
            fn get(&self, _: &str, dest: &Path, _: Option<u64>) -> Result<()> {
                fs::write(dest, unpacked(RPM)).map_err(at(dest))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let (header, pins) = header_and_pins();
        let mut spec = dict! {"spec" => dict! {
            "drivers" => dict! {"virtio_win" => dict! {"os_dir" => "w11", "arch" => "amd64", "inf" => vec!["netkvm"]}},
            "guest_tools" => dict! {
                "virtio_win_guest_tools" => dict! {"file" => "gt.msi"},
                "spice_vdagent" => dict! {"product" => "Agent", "package" => "spice.msi"},
            },
        }};
        let manifest = package(&header, &pins);
        let got = fetch_virtio(&manifest, &spec, dir.path(), &Upstream).unwrap();
        let msi_dir = dir.path().join("virtio-msi");
        assert_eq!(got.gt_msi, msi_dir.join("gt.msi"));
        assert_eq!(got.spice_msi, msi_dir.join("spice.msi"));
        assert_eq!(fs::read(got.gt_msi).unwrap(), b"msi");
        assert_eq!(fs::read(got.spice_msi).unwrap(), b"MSI Agent 64");
        let inf = got.drivers.join("netkvm/w11/amd64/netkvm.inf");
        assert_eq!(fs::read(inf).unwrap(), b"n");
        let tree = spec.as_dict_mut().and_then(|d| d.get_mut("spec")).unwrap();
        tree.as_dict_mut().unwrap().remove("guest_tools");
        assert_eq!(
            why(fetch_virtio(&manifest, &spec, dir.path(), &Upstream)),
            "xbox-spec.json has no spec.guest_tools.virtio_win_guest_tools.file"
        );
    }

    #[test]
    fn one_64_bit_msi_is_carved_from_the_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let (bundle, dest) = (dir.path().join("good.exe"), dir.path().join("o/s.msi"));
        let data = unpacked(BUNDLE);
        let carve = |data: &[u8], product: &str| {
            fs::write(&bundle, data).unwrap();
            carve_burn_msi(&bundle, product, &dir.path().join("w"), &dest)
        };
        carve(&data, "Agent").unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"MSI Agent 64");
        assert!(!dir.path().join("w").exists());
        fs::remove_file(&dest).unwrap();
        let swap = |from: &[u8], to: &[u8]| {
            let mut data = data.clone();
            let start = data.windows(from.len()).position(|w| w == from).unwrap();
            data[start..start + from.len()].copy_from_slice(to);
            data
        };
        for (data, product, want) in [
            (
                data.clone(),
                "No Such",
                "0 64-bit MSI packages carry 'No Such' in good.exe (need exactly one)",
            ),
            (
                data.clone(),
                "",
                "2 64-bit MSI packages carry '' in good.exe (need exactly one)",
            ),
            (
                swap(b"MSI Agent 64", b"MSI Agent 65"),
                "Agent",
                "Burn payload vwi.p2 does not match its manifest SHA-1",
            ),
            (
                swap(b"\x03\x01", b"\x03\x02"),
                "Agent",
                "good.exe is not a Burn bundle with an attached container",
            ),
        ] {
            assert_eq!(why(carve(&data, product)), format!("[virtio_win] {want}"));
            assert!(!dest.exists());
        }
        let error = why(carve(
            &swap(b"</BurnManifest>", b"</BurnManifesX>"),
            "Agent",
        ));
        assert!(
            error.starts_with("[virtio_win] Burn manifest is not XML ("),
            "{error}"
        );
    }

    #[test]
    fn drivers_are_staged_by_inf_name() {
        let dir = tempfile::tempdir().unwrap();
        let (iso, tree) = (dir.path().join("d.zip"), dir.path().join("NetKVM"));
        for (path, text) in [
            ("w11/amd64/sub/a.sys", "s"),
            ("w11/amd64/netkvm.INF", "n"),
            ("w10/amd64/old.inf", "o"),
            ("w11/amd64/two.inf", "outer"),
            ("w11/amd64/sub/two.inf", "inner"),
        ] {
            let path = tree.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        run(&[
            "7z",
            "a",
            "-bd",
            iso.to_str().unwrap(),
            tree.to_str().unwrap(),
        ])
        .unwrap();
        let stage = |inf: &str| {
            let virtio = dict! {"os_dir" => "w11", "arch" => "amd64", "inf" => vec![inf]};
            stage_virtio_drivers(&iso, &virtio, dir.path())
        };
        let staged = stage("NetKvm").unwrap().join("NetKvm/w11/amd64");
        assert_eq!(fs::read(staged.join("netkvm.INF")).unwrap(), b"n");
        assert_eq!(fs::read(staged.join("sub/a.sys")).unwrap(), b"s");
        let staged = stage("two").unwrap().join("two/w11/amd64");
        assert_eq!(fs::read(staged.join("two.inf")).unwrap(), b"inner");
        assert_eq!(
            why(stage("old")),
            "[virtio_win] driver old has no w11/amd64 .inf in the resolved ISO"
        );
        assert!(!dir.path().join("drivers-raw").exists());
        fs::write(&iso, "").unwrap();
        assert!(why(stage("NetKvm")).starts_with("7z failed rc="));
    }

    #[test]
    fn names_stay_inside_the_work_directory() {
        let safe = |name: &str, also: &str| safe_name(name, "w", also, "file name").is_ok();
        for name in ["", ".", "..", "-a", "a b", "a/b", "é1", "a~b", "a\n"] {
            assert!(!safe(name, ""), "{name}");
        }
        assert!(safe("a.msi", "") && safe("aé_1-2", "") && safe("a~b", "~"));
        for (url, name) in [
            ("https://h/d/v.rpm?x=/y#/z", "v.rpm"),
            ("https://h", ""),
            ("https://h/d/", ""),
        ] {
            assert_eq!(url_name(url), name);
        }
    }

    #[test]
    fn an_unverified_file_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.exe");
        fs::write(&file, "abc").unwrap();
        let manifest = |kind: &str, size: i32| {
            let integrity = dict! {"kind" => kind, "size" => size, "value" => "00"};
            dict! {"artifacts" => dict! {"x" => dict! {"integrity" => integrity}}}
        };
        if signature_tool().is_none() {
            verify(&manifest("authenticode", 3), "x", &file, None).unwrap();
            assert_eq!(
                why(verify(&manifest("authenticode", 4), "x", &file, None)),
                "[x] a.exe: size 3 != published 4"
            );
            assert!(!file.exists());
            fs::write(&file, "abc").unwrap();
        }
        let error = why(verify(&manifest("md5", 3), "x", &file, None));
        assert!(error.starts_with("[x] a.exe: md5 "), "{error}");
        assert!(!file.exists());
    }
}
