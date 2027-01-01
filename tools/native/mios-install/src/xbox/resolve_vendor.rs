// AI-hint: Resolves the newest release of every Xbox image input other than Windows itself (guest drivers and agent, display host, converter, installers, shell tools, cursor), each with the integrity anchor its upstream publishes.
// AI-related: usr/libexec/mios/win/xbox/resolve_latest.py, tools/native/mios-install/src/xbox/resolve.rs, automation/69-bake-lookingglass-client.sh
use super::{
    base::sha256_bytes,
    resolve::{
        fetch, hex, location, redact, Call, Http, ResolveError, Response, GET, HEAD, REDIRECT,
    },
    value::{repr, Dict, Value},
};
use crate::dict;
use regex::Regex;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap},
};

pub const TOOLS: &[mios_runtime::Tool] = &[];

type Result<T> = std::result::Result<T, ResolveError>;

/// Takes the resolver inputs, the client and the artefacts resolved so far.
pub type Resolver = fn(&Value, &dyn Http, &Value) -> Result<Value>;

/// Every resolver after `windows_uup`, in order: `qemu_ga` is anchored by the `virtio_win` before it.
pub const RESOLVERS: &[(&str, Resolver)] = &[
    ("virtio_win", |cfg, http, _| resolve_virtio(cfg, http)),
    ("qemu_ga", |cfg, http, done| {
        resolve_qemu_ga(cfg, http, &done["virtio_win"])
    }),
    ("looking_glass_host", |cfg, http, _| {
        resolve_lg(cfg, http, "host")
    }),
    ("looking_glass_idd", |cfg, http, _| {
        resolve_lg(cfg, http, "idd")
    }),
    ("winfsp", |cfg, http, _| resolve_winfsp(cfg, http)),
    ("webview2", |cfg, http, _| resolve_webview2(cfg, http)),
    ("uup_converter", |cfg, http, _| resolve_converter(cfg, http)),
    ("pwsh", |cfg, http, _| {
        resolve_github_asset(cfg, http, "pwsh", false)
    }),
    ("oh_my_posh", |cfg, http, _| {
        resolve_github_asset(cfg, http, "oh_my_posh", false)
    }),
    ("fastfetch", |cfg, http, _| {
        resolve_github_asset(cfg, http, "fastfetch", false)
    }),
    ("cursor_windows", |cfg, http, _| {
        resolve_github_asset(cfg, http, "cursor", true)
    }),
];

fn refuse<T>(why: impl Into<String>) -> Result<T> {
    Err(ResolveError(why.into()))
}

/// Lead, signature and main header of the driver RPM are about 1 MB; more than this is not release metadata.
const RPM_HEADER_MAX: usize = 8 << 20;
const RPM_LEAD: &[u8] = b"\xed\xab\xee\xdb";
const NAME: u32 = 1000;
const VERSION: u32 = 1001;
const RELEASE: u32 = 1002;
const FILE_SIZES: u32 = 1028;
const FILE_MODES: u32 = 1030;
const FILE_DIGESTS: u32 = 1035;
const DIR_INDEXES: u32 = 1116;
const BASE_NAMES: u32 = 1117;
const DIR_NAMES: u32 = 1118;
const LONG_FILE_SIZES: u32 = 5008;
const DIGEST_ALGO: u32 = 5011;
/// In the signature header: the sha256 of the main header, in hex.
const SIG_SHA256: u32 = 273;
const ALGO_SHA256: u64 = 8;

/// One header structure of an RPM: where each tag's values lie in its data store.
struct Section<'a> {
    index: HashMap<u32, (u32, usize, usize)>,
    store: &'a [u8],
    end: usize,
}

fn number(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0, |n, byte| n << 8 | u64::from(*byte))
}

/// The big-endian u32 at `at`; the caller has checked the bounds.
fn word(data: &[u8], at: usize) -> usize {
    number(&data[at..at + 4]) as usize
}

impl<'a> Section<'a> {
    fn parse(data: &'a [u8], at: usize, what: &str) -> Result<Self> {
        if data.get(at..at + 4) != Some(b"\x8e\xad\xe8\x01") {
            return refuse(format!(
                "RPM {what} header magic missing (not an RPM, or truncated)"
            ));
        }
        if at + 16 > data.len() {
            return refuse(format!("RPM {what} header truncated"));
        }
        let (count, size) = (word(data, at + 8), word(data, at + 12));
        let start = at + 16 + 16 * count;
        let end = start + size;
        if count > 200_000 || end > data.len() {
            return refuse(format!(
                "RPM {what} header is larger than the {} bytes read",
                data.len()
            ));
        }
        let index = data[at + 16..start].as_chunks::<16>().0.iter().map(|row| {
            let at = (word(row, 4) as u32, word(row, 8), word(row, 12));
            (word(row, 0) as u32, at)
        });
        Ok(Self {
            index: index.collect(),
            store: &data[start..end],
            end,
        })
    }

    /// A tag's numbers; none when the header lacks it.
    fn ints(&self, tag: u32) -> Result<Vec<u64>> {
        let Some(&(kind, at, count)) = self.index.get(&tag) else {
            return Ok(Vec::new());
        };
        let width = match kind {
            3 => 2,
            4 => 4,
            5 => 8,
            _ => return refuse(format!("RPM header: unsupported tag type {kind}")),
        };
        match self.store.get(at..at + width * count) {
            Some(raw) => Ok(raw.chunks_exact(width).map(number).collect()),
            None => refuse(format!("RPM header: tag {tag} lies outside the header")),
        }
    }

    /// A tag's texts; none when the header lacks it.
    fn texts(&self, tag: u32) -> Result<Vec<String>> {
        let Some(&(kind, at, count)) = self.index.get(&tag) else {
            return Ok(Vec::new());
        };
        let count = match kind {
            6 | 9 => 1,
            8 => count,
            _ => return refuse(format!("RPM header: unsupported tag type {kind}")),
        };
        let mut rest = self.store.get(at..).unwrap_or_default();
        let mut texts = Vec::new();
        for _ in 0..count {
            let Some(end) = rest.iter().position(|byte| *byte == 0) else {
                return refuse(format!("RPM header: tag {tag} lies outside the header"));
            };
            texts.push(String::from_utf8_lossy(&rest[..end]).into_owned());
            rest = &rest[end + 1..];
        }
        Ok(texts)
    }

    fn text(&self, tag: u32) -> Result<String> {
        Ok(self.texts(tag)?.into_iter().next().unwrap_or_default())
    }
}

/// How many leading bytes of the file its headers take, from the leading bytes alone.
pub fn rpm_header_extent(data: &[u8]) -> Result<usize> {
    if !data.starts_with(RPM_LEAD) || data.len() < 112 {
        return refuse("not an RPM (lead magic missing)");
    }
    let start = (112 + 16 * word(data, 104) + word(data, 108)).next_multiple_of(8);
    if data.len() < start + 16 {
        return refuse("RPM signature header larger than the bytes read");
    }
    let end = start + 16 + 16 * word(data, start + 8) + word(data, start + 12);
    if end > RPM_HEADER_MAX {
        return refuse(format!(
            "RPM header of {end} bytes exceeds {RPM_HEADER_MAX} (not release metadata)"
        ));
    }
    Ok(end)
}

#[derive(Debug)]
pub struct RpmFile {
    pub sha256: String,
    pub size: u64,
    pub regular: bool,
}

#[derive(Debug)]
pub struct Rpm {
    pub name: String,
    pub version: String,
    pub release: String,
    pub header_sha256: String,
    /// By path without the leading slash.
    pub files: BTreeMap<String, RpmFile>,
}

/// The headers of an RPM; a prefix of the file is enough. The sha256 the signature header records for the main header
/// must verify, and the file digests must be sha256.
pub fn rpm_header(data: &[u8]) -> Result<Rpm> {
    if !data.starts_with(RPM_LEAD) {
        return refuse("not an RPM (lead magic missing)");
    }
    let signature = Section::parse(data, 96, "signature")?;
    let start = signature.end.next_multiple_of(8);
    let main = Section::parse(data, start, "main")?;
    if !signature.index.contains_key(&SIG_SHA256) {
        return refuse("RPM signature header carries no sha256 of the main header");
    }
    let header_sha256 = signature.text(SIG_SHA256)?.to_lowercase();
    if sha256_bytes(&data[start..main.end]) != header_sha256 {
        return refuse("RPM main header does not match the sha256 in its signature header (tampered or truncated)");
    }
    let algo = main.ints(DIGEST_ALGO)?.first().copied().unwrap_or(1);
    if algo != ALGO_SHA256 {
        return refuse(format!(
            "RPM file digests use hash algorithm {algo}, not sha256"
        ));
    }
    let (names, dirs) = (main.texts(BASE_NAMES)?, main.texts(DIR_NAMES)?);
    let (dir_of, modes) = (main.ints(DIR_INDEXES)?, main.ints(FILE_MODES)?);
    let digests = main.texts(FILE_DIGESTS)?;
    let mut sizes = main.ints(LONG_FILE_SIZES)?;
    if sizes.is_empty() {
        sizes = main.ints(FILE_SIZES)?;
    }
    if [dir_of.len(), digests.len(), sizes.len(), modes.len()] != [names.len(); 4] {
        return refuse("RPM header file arrays disagree in length");
    }
    let mut files = BTreeMap::new();
    for (i, name) in names.iter().enumerate() {
        let Some(dir) = dirs.get(dir_of[i] as usize) else {
            return refuse("RPM header names a directory it does not list");
        };
        let file = RpmFile {
            sha256: digests[i].to_lowercase(),
            size: sizes[i],
            regular: modes[i] & 0o170000 == 0o100000,
        };
        let path = format!("{dir}{name}");
        files.insert(path.trim_start_matches('/').to_owned(), file);
    }
    Ok(Rpm {
        name: main.text(NAME)?,
        version: main.text(VERSION)?,
        release: main.text(RELEASE)?,
        header_sha256,
        files,
    })
}

/// The one regular file of that name, below `under` when that is not empty.
fn rpm_member<'a>(rpm: &'a Rpm, name: &str, under: &str) -> Result<(&'a str, &'a RpmFile)> {
    let hits: Vec<_> = rpm
        .files
        .iter()
        .filter(|(path, file)| {
            let below = path.strip_prefix(under);
            file.regular
                && path.rsplit('/').next() == Some(name)
                && (under.is_empty() || below.is_some_and(|rest| rest.starts_with('/')))
        })
        .collect();
    let [(path, file)] = hits[..] else {
        let place = match under {
            "" => String::new(),
            _ => format!(" under {under}"),
        };
        return refuse(format!(
            "RPM {}-{}: {} regular files named {}{place} (need exactly one)",
            rpm.name,
            rpm.version,
            hits.len(),
            repr(name)
        ));
    };
    if file.sha256.len() != 64 || !file.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return refuse(format!("RPM {path}: no sha256 file digest"));
    }
    Ok((path, file))
}

/// The driver release: the redirect names its directory, and CHECKSUM there is the only digest upstream publishes (of
/// the RPM that carries every member the build uses). The RPM's own header adds a sha256 per file; the fetch step
/// requires the same header in the RPM that CHECKSUM verified, which is what anchors these pins.
pub fn resolve_virtio(cfg: &Value, http: &dyn Http) -> Result<Value> {
    let iso = cfg["virtio_iso"].to_string();
    let reply = fetch(http, &iso, &REDIRECT)?;
    let to = url_join(&iso, location(&reply, "virtio-win latest-virtio")?);
    let Some(m) = Regex::new(r"/virtio-win-(\d+\.\d+\.\d+)-(\d+)/")?.captures(&to) else {
        return refuse(format!(
            "virtio-win latest-virtio redirect has no version: {to}"
        ));
    };
    let ver = &m[1];
    let version = format!("{ver}-{}", &m[2]);
    let dir = to[..=to.rfind('/').unwrap_or(0)].replacen("http://", "https://", 1);
    let sums = fetch(http, &format!("{dir}CHECKSUM"), &GET)?.text();
    let rpm = format!("virtio-win-{version}.noarch.rpm");
    let line = Regex::new(r"(?m)^([0-9A-Fa-f]+)\s+\*?(\S+)\s*$")?;
    let listed = line.captures_iter(&sums).filter(|m| m[2] == rpm).last();
    let Some(sum) = listed.map(|m| m[1].to_owned()) else {
        return refuse(format!(
            "virtio-win {version}: CHECKSUM does not list {rpm}"
        ));
    };
    let algo = match sum.len() {
        32 => "md5",
        40 => "sha1",
        64 => "sha256",
        _ => return refuse(format!("virtio-win CHECKSUM entry for {rpm} is malformed")),
    };
    let url = format!("{dir}{rpm}");
    let first = |size| {
        let call = Call {
            ok: &[200, 206],
            prefix: Some(size),
            ..GET
        };
        fetch(http, &url, &call)
    };
    let mut head = first(1 << 20)?.body;
    let need = rpm_header_extent(&head)?;
    if need > head.len() {
        head = first(need)?.body;
    }
    head.truncate(need);
    let info = rpm_header(&head)?;
    let built = format!("{}-{}", info.version, info.release);
    if (info.name.as_str(), &built) != ("virtio-win", &version) {
        return refuse(format!(
            "virtio-win {rpm}: the RPM header names {}-{built}",
            info.name
        ));
    }
    let (mut members, mut digests) = (Dict::new(), Dict::new());
    let installer = "usr/share/virtio-win/installer";
    for (role, name, under) in [
        ("iso", format!("virtio-win-{ver}.iso"), ""),
        ("guest_tools", cfg["virtio_bundle"].to_string(), installer),
        ("gt_msi", cfg["virtio_gt_msi"].to_string(), installer),
        (
            "qemu_ga",
            cfg["qemu_ga_msi"].to_string(),
            "usr/share/virtio-win/guest-agent",
        ),
    ] {
        let (path, file) = rpm_member(&info, &name, under)?;
        let size = i64::try_from(file.size).unwrap_or(i64::MAX);
        members.insert(role, path);
        digests.insert(path, dict! {"sha256" => &file.sha256, "size" => size});
    }
    Ok(dict! {
        "version" => version,
        "source" => &dir,
        "fetch" => url,
        "members" => members,
        "member_digests" => digests,
        "rpm_header_sha256" => info.header_sha256,
        "integrity" => dict! {
            "kind" => algo,
            "value" => hex(algo, &sum.into(), &format!("virtio-win {rpm}"))?,
            "of" => rpm,
            "source" => format!("{dir}CHECKSUM"),
            "chain" => "CHECKSUM (the only digest upstream publishes) -> RPM; RPM header (its signature-header sha256 verified) -> member_digests (sha256 per file: ISO, guest-tools bundle, gt MSI, qemu-ga MSI); the ISO -> driver tree; the bundle -> SPICE agent MSI (Burn manifest SHA-1). The gt and qemu-ga MSIs and the bundle are NOT Authenticode-signed: sha256 is their anchor",
        },
    })
}

fn content_length(reply: &Response) -> Option<i64> {
    reply.headers.get("content-length")?.trim().parse().ok()
}

/// The guest agent MSI. It is unsigned and upstream publishes no digest for it, so its anchor is the sha256 the
/// resolved driver release records for it; an MSI that release does not carry (the size differs) is refused.
pub fn resolve_qemu_ga(cfg: &Value, http: &dyn Http, virtio: &Value) -> Result<Value> {
    let dir = format!("{}/", cfg["qemu_ga_dir"].to_string().trim_end_matches('/'));
    let msi = cfg["qemu_ga_msi"].to_string();
    let reply = fetch(http, &format!("{dir}{msi}"), &REDIRECT)?;
    let to = url_join(&dir, location(&reply, "qemu-ga latest-qemu-ga")?);
    let Some(m) = Regex::new(r"/qemu-ga-win-([0-9][\w.\-]*?)/")?.captures(&to) else {
        return refuse(format!("qemu-ga latest redirect has no version: {to}"));
    };
    let url = to.replacen("http://", "https://", 1);
    let Some(size) = content_length(&fetch(http, &url, &HEAD)?) else {
        return refuse("qemu-ga: upstream did not report a size");
    };
    let (release, member) = (&virtio["version"], virtio["members"]["qemu_ga"].text());
    let pin = &virtio["member_digests"][member];
    if !pin.truthy() {
        return refuse(format!("virtio-win {release} records no sha256 for {msi}"));
    }
    if pin["size"].as_int() != Some(size) {
        return refuse(format!(
            "latest-qemu-ga {} ({size} bytes) is not the {msi} of virtio-win {release} ({} bytes): upstream publishes no digest for it, so it cannot be anchored; the build waits for a virtio-win release that carries it",
            &m[1], pin["size"]
        ));
    }
    Ok(dict! {
        "version" => &m[1],
        "source" => &url,
        "fetch" => &url,
        "integrity" => dict! {
            "kind" => "sha256",
            "value" => hex("sha256", &pin["sha256"], &format!("qemu-ga {member}"))?,
            "size" => size,
            "source" => format!(
                "virtio-win {release} RPM header FILEDIGESTS of {member} (the RPM is anchored by {})",
                virtio["integrity"]["source"]
            ),
            "signed" => false,
        },
    })
}

/// (commit, version) of the display client this host built.
fn client_ref(path: &str) -> Result<(String, String)> {
    let read = std::fs::read_to_string(path).map_err(|e| e.to_string());
    let record = read.and_then(|text| Value::parse_json(&text).map_err(|e| e.to_string()));
    let record = record.map_err(|e| {
        ResolveError(format!(
            "Looking Glass client build record {path} unreadable ({e}); the guest host app must match it"
        ))
    })?;
    let commit = record["commit"].text().to_lowercase();
    let version = record["version"].text().to_owned();
    if !Regex::new(r"^[0-9a-f]{7,40}$")?.is_match(&commit)
        && !Regex::new(r"^B\d+(-rc\d+)?$")?.is_match(&version)
    {
        return refuse(format!(
            "Looking Glass client build record {path} has neither a commit nor a release tag"
        ));
    }
    Ok((commit, version))
}

/// The `kind` (host or idd) build of the client's own commit, because the protocol must match. The redirect carries
/// its sha256; the installer inside is checked against `lg_signer` later.
pub fn resolve_lg(cfg: &Value, http: &dyn Http, kind: &str) -> Result<Value> {
    let (commit, version) = client_ref(&cfg["lg_client_build_record"].to_string())?;
    let base = cfg["lg_downloads"].to_string();
    let page = fetch(http, &base, &GET)?.text();
    let aid = if commit.is_empty() {
        if !page.contains(&format!("/artifact/{version}/{kind}")) {
            return refuse(format!(
                "no Looking Glass {kind} release {version} on {base}"
            ));
        }
        version.clone()
    } else {
        let link = Regex::new(&format!(
            r"/artifact/(B\d+[\w.]*-\d+-([0-9a-f]{{7,40}}))/{kind}"
        ))?;
        let builds: BTreeSet<_> = link
            .captures_iter(&page)
            .map(|m| (m[1].to_owned(), m[2].to_owned()))
            .collect();
        let ours = |hash: &str| commit.starts_with(hash) || hash.starts_with(&commit);
        let named = builds.into_iter().find(|(_, hash)| ours(hash));
        let found = match named {
            Some((aid, _)) => Some(aid),
            // The link of a release names no commit; the other cell of its row does.
            None => {
                let row = Regex::new(r"(?is)<tr\b[^>]*>.*?</tr>")?;
                let source = Regex::new(
                    r"(?i)https://github\.com/gnif/LookingGlass/commit/([0-9a-f]{7,40})",
                )?;
                let link = Regex::new(&format!("/artifact/([^/\"'<>]+)/{kind}"))?;
                let rows = row.find_iter(&page).map(|row| row.as_str());
                let rows = rows.filter(|row| {
                    let mut hashes = source.captures_iter(row);
                    hashes.any(|m| ours(&m[1].to_lowercase()))
                });
                let links = rows.flat_map(|row| link.captures_iter(row));
                links.map(|m| m[1].to_owned()).min()
            }
        };
        match found {
            Some(aid) => aid,
            None => {
                let short: String = commit.chars().take(12).collect();
                return refuse(format!(
                    "no Looking Glass {kind} build for client commit {short} on {base}"
                ));
            }
        }
    };
    let url = url_join(&base, &format!("/artifact/{aid}/{kind}"));
    let reply = fetch(http, &url, &REDIRECT)?;
    let to = location(&reply, &url)?;
    let digest = Regex::new(&format!("/artifact/file/{kind}/([0-9A-Fa-f]+)/"))?;
    let Some(m) = digest.captures(to) else {
        return refuse(format!("{url}: redirect carries no SHA-256 ({})", repr(to)));
    };
    let value = hex(
        "sha256",
        &m[1].into(),
        &format!("Looking Glass {kind} {aid}"),
    )?;
    Ok(dict! {
        "version" => aid,
        "client_commit" => commit,
        "client_version" => version,
        "source" => &url,
        "fetch" => &url,
        "signer" => cfg["lg_signer"].to_string(),
        "integrity" => dict! {
            "kind" => "sha256",
            "value" => value,
            "source" => "looking-glass.io artifact redirect",
        },
    })
}

fn github_api(cfg: &Value) -> String {
    let api = cfg["github_api"].to_string();
    format!("{}/repos", api.trim_end_matches('/'))
}

/// The converter at the newest commit of its default branch. No digest is published for a source archive, so the
/// anchor is that commit's git tree: the fetch step must reproduce exactly the listed blobs.
pub fn resolve_converter(cfg: &Value, http: &dyn Http) -> Result<Value> {
    let upstream = cfg["converter_upstream"].to_string();
    let form = Regex::new(r"^https://github\.com/([\w.-]+/[\w.-]+?)(?:\.git)?/?$")?;
    let Some(m) = form.captures(&upstream) else {
        return refuse(format!(
            "converter upstream {} is not a GitHub repository URL",
            repr(&upstream)
        ));
    };
    let repo = &m[1];
    let sub = cfg["converter_subdir"].to_string();
    let sub = sub.trim_matches('/');
    let api = format!("{}/{repo}", github_api(cfg));
    let ask = |path: &str| fetch(http, &format!("{api}{path}"), &GET)?.json();

    let about = ask("")?;
    let branch = about["default_branch"].text();
    if branch.is_empty() {
        return refuse(format!("{repo}: no default branch"));
    }
    let sha = ask(&format!("/commits/{}", url_quote(branch)))?["sha"]
        .text()
        .to_lowercase();
    if !Regex::new("^[0-9a-f]{40}$")?.is_match(&sha) {
        return refuse(format!("{repo}@{branch}: malformed commit id"));
    }
    let short = &sha[..12];
    let tree = ask(&format!("/git/trees/{sha}?recursive=1"))?;
    if tree["truncated"].truthy() {
        return refuse(format!(
            "{repo}@{short}: git tree listing truncated; cannot anchor every file"
        ));
    }
    let mut files = Vec::new();
    for entry in tree["tree"].rows() {
        let path = entry["path"].text();
        let below = path.strip_prefix(sub).and_then(|p| p.strip_prefix('/'));
        if let ("blob", Some(below)) = (entry["type"].text(), below) {
            files.push(dict! {
                "path" => below,
                "git_sha1" => hex("sha1", &entry["sha"], &format!("{repo}:{path}"))?,
                "size" => entry["size"].as_int().unwrap_or(0),
            });
        }
    }
    let entry = cfg["converter_entry"].to_string();
    if !files.iter().any(|file| file["path"].text() == entry) {
        return refuse(format!(
            "{repo}@{short}: {sub}/ has no converter entry script"
        ));
    }
    let files = Value::List(files);
    let listing = files.json().compact(true, true);
    Ok(dict! {
        "version" => format!("{branch}@{short}"),
        "commit" => &sha,
        "repo" => repo,
        "subdir" => sub,
        "branch" => branch,
        "source" => format!("https://github.com/{repo}/tree/{sha}/{sub}"),
        "fetch" => format!("{api}/tarball/{sha}"),
        "files" => files,
        "integrity" => dict! {
            "kind" => "git-tree",
            "files_digest" => sha256_bytes(listing.as_bytes()),
            "source" => "GitHub git tree of the resolved commit (blob SHA-1 per file)",
        },
    })
}

/// The newest release of `who` and its one asset that matches the glob. With `older` a newest release without
/// such an asset gives way to the newest stable one that has it, with its digest.
fn newest_asset(
    cfg: &Value,
    http: &dyn Http,
    repo: &str,
    who: &str,
    asset: &Value,
    older: bool,
) -> Result<(Value, Value)> {
    let url = format!("{}/{repo}/releases", github_api(cfg));
    let mut release = fetch(http, &format!("{url}/latest"), &GET)?.json()?;
    let unfinished = |release: &Value| release["draft"].truthy() || release["prerelease"].truthy();
    if unfinished(&release) {
        return refuse(format!("{who} releases/latest returned a draft/prerelease"));
    }
    let form = asset.to_string();
    let named = glob(&form)?;
    let matching = |release: &Value| -> Vec<Value> {
        let assets = release["assets"].rows().iter();
        let assets = assets.filter(|a| named.is_match(a["name"].text()));
        assets.cloned().collect()
    };
    let mut assets = matching(&release);
    if older && assets.is_empty() && !release["tag_name"].text().is_empty() {
        let listed = fetch(http, &format!("{url}?per_page=20"), &GET)?.json()?;
        let complete = listed.rows().iter().find_map(|release| {
            let assets = matching(release);
            let digest = assets.first()?["digest"].text();
            let good = assets.len() == 1
                && digest.starts_with("sha256:")
                && !unfinished(release)
                && !release["tag_name"].text().is_empty();
            good.then(|| (release.clone(), assets))
        });
        (release, assets) = complete.unwrap_or((release, assets));
    }
    let tag = release["tag_name"].text();
    match &assets[..] {
        [found] if !tag.is_empty() => {
            let found = found.clone();
            Ok((release, found))
        }
        _ => refuse(format!(
            "{who} latest release {}: expected exactly one {form} asset, got {}",
            repr(tag),
            assets.len()
        )),
    }
}

/// The sha256 GitHub publishes for a release asset.
fn asset_sha256(asset: &Value, who: &str) -> Result<String> {
    let what = format!("{who} {}", asset["name"].text());
    match asset["digest"].text().strip_prefix("sha256:") {
        Some(digest) => hex("sha256", &digest.into(), &what),
        None => refuse(format!("{what}: GitHub published no sha256 digest")),
    }
}

pub fn resolve_winfsp(cfg: &Value, http: &dyn Http) -> Result<Value> {
    let repo = cfg["winfsp_repo"].to_string();
    let repo = repo.trim_matches('/');
    let (release, asset) = newest_asset(cfg, http, repo, "WinFsp", &cfg["winfsp_asset"], false)?;
    let name = asset["name"].text();
    let version = name.strip_prefix("winfsp-").unwrap_or(name);
    Ok(dict! {
        "version" => version.strip_suffix(".msi").unwrap_or(version),
        "tag" => &release["tag_name"],
        "source" => release["html_url"].text(),
        "fetch" => asset["browser_download_url"].to_string(),
        "size" => &asset["size"],
        "integrity" => dict! {
            "kind" => "sha256",
            "value" => asset_sha256(&asset, "WinFsp")?,
            "source" => "GitHub release asset digest",
            "signer_expected" => "authenticode (WinFsp)",
        },
    })
}

/// The offline browser runtime installer: the short link names the current object on the publisher's CDN, and the
/// runtime ships with the browser's Stable train, whose version the enterprise API publishes. No digest is published,
/// so the anchor is the Authenticode signer plus the size.
pub fn resolve_webview2(cfg: &Value, http: &dyn Http) -> Result<Value> {
    let link = cfg["webview2_fwlink"].to_string();
    let reply = fetch(http, &link, &REDIRECT)?;
    let to = location(&reply, "WebView2 fwlink")?;
    let place = to.split(['?', '#']).next().unwrap_or_default();
    let (scheme, rest) = place.split_once("://").unwrap_or_default();
    let (netloc, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = netloc.rsplit('@').next().unwrap_or_default();
    let host = host.split(':').next().unwrap_or_default();
    if !scheme.eq_ignore_ascii_case("https")
        || !host.to_lowercase().ends_with(".microsoft.com")
        || !path.contains("WebView2")
    {
        return refuse(format!(
            "WebView2 fwlink redirected off Microsoft's CDN or to a non-WebView2 object: {}",
            redact(to)
        ));
    }
    let head = fetch(http, to, &HEAD)?;
    let Some(size) = content_length(&head) else {
        return refuse("WebView2: CDN did not report a size");
    };
    let products = fetch(http, &cfg["edge_products_api"].to_string(), &GET)?.json()?;
    let arch = match cfg["uup_arch"].text() {
        "amd64" => "x64",
        _ => "arm64",
    };
    let mut products = products.rows().iter().rev();
    let stable = products.find(|product| product["Product"].text() == "Stable");
    let releases = stable.map_or(&[][..], |product| product["Releases"].rows());
    let mut versions: Vec<_> = releases
        .iter()
        .filter(|r| r["Platform"].text() == "Windows" && r["Architecture"].text() == arch)
        .map(|r| r["ProductVersion"].text())
        .collect();
    let digits = Regex::new(r"\d+")?;
    versions.sort_by_key(|version| {
        let parts = digits.find_iter(version);
        Reverse(
            parts
                .map(|part| part.as_str().parse::<u64>().unwrap_or(0))
                .collect::<Vec<_>>(),
        )
    });
    let version = versions.first().copied().unwrap_or_default();
    if !Regex::new(r"^\d+\.\d+\.\d+\.\d+$")?.is_match(version) {
        return refuse(
            "WebView2: Edge Stable version not resolvable from the enterprise products API",
        );
    }
    let header = |name| head.headers.get(name).cloned().unwrap_or_default();
    Ok(dict! {
        "version" => version,
        "source" => link,
        "fetch" => format!("https://{netloc}{path}"),
        "last_modified" => header("last-modified"),
        "etag" => header("etag"),
        "integrity" => dict! {
            "kind" => "authenticode",
            "signer" => cfg["webview2_signer"].to_string(),
            "size" => size,
            "source" => "Microsoft publishes no digest for the evergreen standalone installer",
        },
    })
}

/// The newest release's one asset that matches the SSOT glob of `tool`, anchored by the sha256 GitHub publishes for
/// it. With `observed_ok` an asset without any digest is taken too: its sha256 is then observed at download.
pub fn resolve_github_asset(
    cfg: &Value,
    http: &dyn Http,
    tool: &str,
    observed_ok: bool,
) -> Result<Value> {
    let repo = cfg[format!("{tool}_repo").as_str()].to_string();
    let repo = repo.trim_matches('/');
    let form = &cfg[format!("{tool}_asset").as_str()];
    // PowerShell publishes some releases before their Windows installer.
    let (release, asset) = newest_asset(cfg, http, repo, repo, form, tool == "pwsh")?;
    let what = format!("{repo} {}", asset["name"].text());
    let observed = observed_ok && !asset["digest"].truthy();
    let digest = match observed {
        true => None,
        false => Some(asset_sha256(&asset, repo)?),
    };
    let url = asset["browser_download_url"].text();
    if !url.starts_with(&format!("https://github.com/{repo}/releases/download/")) {
        return refuse(format!(
            "{what}: download URL {} is not this repository's release asset",
            repr(url)
        ));
    }
    let integrity = match (digest, asset["size"].as_int()) {
        (Some(value), _) => dict! {
            "kind" => "sha256",
            "value" => value,
            "source" => "GitHub release asset digest",
        },
        (None, Some(size @ 1..)) => dict! {
            "kind" => "sha256-observed",
            "size" => size,
            "source" => "upstream publishes no digest: the sha256 is OBSERVED at download (not publisher authentication)",
        },
        _ => {
            return refuse(format!(
                "{what}: no digest and no size: nothing to check the download against"
            ))
        }
    };
    let tag = release["tag_name"].text();
    Ok(dict! {
        "version" => tag.strip_prefix('v').unwrap_or(tag),
        "tag" => tag,
        "source" => release["html_url"].text(),
        "asset" => &asset["name"],
        "fetch" => url,
        "size" => &asset["size"],
        "integrity" => integrity,
    })
}

/// Where a redirect or link `to` leads from the page `base`.
fn url_join(base: &str, to: &str) -> String {
    if let Some((scheme, rest)) = to.split_once("://") {
        if !scheme.contains(['/', '?', '#']) {
            return format!("{}://{rest}", scheme.to_lowercase());
        }
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("https", base));
    if to.starts_with("//") {
        return format!("{scheme}:{to}");
    }
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let (host, dir) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (to_path, tail) = to.split_at(to.find(['?', '#']).unwrap_or(to.len()));
    let whole = match dir.rfind('/') {
        Some(end) if !to.starts_with('/') => format!("{}{to_path}", &dir[..=end]),
        _ => format!("/{}", to_path.trim_start_matches('/')),
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in whole.split('/').skip(1) {
        match part {
            "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    if whole.ends_with("/.") || whole.ends_with("/..") {
        parts.push("");
    }
    format!("{scheme}://{host}/{}{tail}", parts.join("/"))
}

/// Percent-encodes all but unreserved characters and the slash.
fn url_quote(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, byte| {
        if byte.is_ascii_alphanumeric() || b"_.-~/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
        out
    })
}

/// A shell glob over a whole name: `*`, `?`, `[set]` and `[!set]`.
fn glob(form: &str) -> Result<Regex> {
    let mut out = String::from("(?s)^");
    let mut rest = form.chars();
    while let Some(c) = rest.next() {
        let after = rest.as_str();
        let (not, set) = match after.strip_prefix('!') {
            Some(set) => ("^", set),
            None => ("", after),
        };
        // A bracket that opens the set is a member of it.
        let end = set.char_indices().skip(1).find(|at| at.1 == ']');
        match (c, end) {
            ('*', _) => out.push_str(".*"),
            ('?', _) => out.push('.'),
            ('[', Some((end, _))) => {
                let members = regex::escape(&set[..end]).replace("\\-", "-");
                out.push_str(&format!("[{not}{members}]"));
                rest = set[end + 1..].chars();
            }
            _ => out.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    Ok(Regex::new(&(out + "$"))?)
}

#[cfg(test)]
mod tests {
    use super::super::resolve::Failure;
    use super::*;
    use crate::xbox::testing::rpm_header;

    const DIR: &str = "https://v.test/d/archive-virtio/virtio-win-0.1.302-1/";
    const COMMIT: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
    const API: &str = "GET https://api.test/repos/o/r";

    const ROOT: &str = "usr/share/virtio-win";
    /// The driver package's ISO, bundle, MSI and agent: path, sha256, size.
    const FILES: [(&str, &str, u32); 4] = [
        (
            "guest-agent/ga.msi",
            "d4f0bc5a29de06b510f9aa428f1eedba926012b591fef7a518e776a7c9bd1824",
            5,
        ),
        (
            "installer/gt.exe",
            "1e6ed65d77d6364eeaed5a745ba5c4985ae2b700dd85d7cf7f027bdf294a33fc",
            6,
        ),
        (
            "installer/gt.msi",
            "90a6401c0b04754f52f374c3a98710ba88e9215d132bdbc98e01dd245a90e695",
            6,
        ),
        (
            "virtio-win-0.1.302.iso",
            "e0e4548df88a35d5854d052281c5deedad16f286f82cb2c23f2f9dea494834ac",
            3,
        ),
    ];

    /// The headers of that package, 840 bytes.
    fn rpm() -> Vec<u8> {
        let files = FILES.map(|(rel, sha, size)| (format!("{ROOT}/{rel}"), sha, size));
        let files = files
            .each_ref()
            .map(|file| (file.0.as_str(), file.1, file.2));
        rpm_header("virtio-win", "0.1.302", "1", &files)
    }
    /// Makes the signature header vouch for the changed main header.
    fn sign(mut data: Vec<u8>) -> Vec<u8> {
        let digest = sha256_bytes(&data[200..]);
        data[128..192].copy_from_slice(digest.as_bytes());
        data
    }

    #[derive(Default)]
    struct Fake(HashMap<String, Response>);
    impl Fake {
        fn with(mut self, call: &str, header: (&str, &str), body: impl Into<Vec<u8>>) -> Self {
            let status = if header.0 == "Location" { 302 } else { 200 };
            let reply = Response::new(status, &[header], body);
            self.0.insert(call.into(), reply);
            self
        }
        fn json(self, call: &str, body: Value) -> Self {
            self.with(call, ("", ""), body.json().dumps(false, true))
        }
    }
    impl Http for Fake {
        fn request(&self, url: &str, call: &Call) -> std::result::Result<Response, Failure> {
            let method = if call.head { "HEAD" } else { "GET" };
            let mut reply = self.0[&format!("{method} {url}")].clone();
            reply.body.truncate(call.prefix.unwrap_or(usize::MAX));
            Ok(reply)
        }
    }
    fn why(got: Result<Value>) -> String {
        got.unwrap_err().0
    }

    fn drivers(rpm: Vec<u8>, agent_size: &str) -> (Value, Fake) {
        let cfg = dict! {
            "virtio_iso" => "https://v.test/d/latest-virtio/virtio-win.iso",
            "virtio_bundle" => "gt.exe",
            "virtio_gt_msi" => "gt.msi",
            "qemu_ga_dir" => "https://v.test/d/latest-qemu-ga",
            "qemu_ga_msi" => "ga.msi",
        };
        let sum = "66f65c16ab3e8dfe12c2855a0d1ac303";
        let file = "virtio-win-0.1.302-1.noarch.rpm";
        let http = Fake::default()
            .with(
                "HEAD https://v.test/d/latest-virtio/virtio-win.iso",
                (
                    "Location",
                    "../archive-virtio/virtio-win-0.1.302-1/virtio-win.iso",
                ),
                "",
            )
            .with(
                &format!("GET {DIR}CHECKSUM"),
                ("", ""),
                format!("00  a.src.rpm\n{sum}  {file}\n"),
            )
            .with(&format!("GET {DIR}{file}"), ("", ""), rpm)
            .with(
                "HEAD https://v.test/d/latest-qemu-ga/ga.msi",
                (
                    "Location",
                    "http://v.test/a/qemu-ga-win-110.2.3-2.el10/ga.msi",
                ),
                "",
            )
            .with(
                "HEAD https://v.test/a/qemu-ga-win-110.2.3-2.el10/ga.msi",
                ("Content-Length", agent_size),
                "",
            );
        (cfg, http)
    }

    #[test]
    fn drivers_and_agent_are_pinned_by_the_rpm_header() {
        let (cfg, http) = drivers(rpm(), "5");
        let virtio = resolve_virtio(&cfg, &http).unwrap();
        let at = |dotted: &str| virtio.at(dotted).unwrap().to_string();
        assert_eq!(at("version"), "0.1.302-1");
        assert_eq!(at("fetch"), format!("{DIR}virtio-win-0.1.302-1.noarch.rpm"));
        assert_eq!(at("integrity.kind"), "md5");
        assert_eq!(
            at("rpm_header_sha256"),
            "710cb02098af2369215c52e30ddd0697b60f262052926aec0a5ebcc55b709685"
        );
        assert_eq!(virtio["members"].repr(), "{'iso': 'usr/share/virtio-win/virtio-win-0.1.302.iso', 'guest_tools': 'usr/share/virtio-win/installer/gt.exe', 'gt_msi': 'usr/share/virtio-win/installer/gt.msi', 'qemu_ga': 'usr/share/virtio-win/guest-agent/ga.msi'}");
        assert!(at("integrity.chain").contains("NOT Authenticode-signed"));
        let digests = virtio["member_digests"].as_dict().unwrap();
        assert_eq!(digests.items().count(), 4);
        for (file, sha, size) in FILES {
            let pin = &virtio["member_digests"][&*format!("{ROOT}/{file}")];
            assert_eq!(
                (pin["sha256"].text(), pin["size"].as_int()),
                (sha, Some(size as i64))
            );
        }
        let agent = resolve_qemu_ga(&cfg, &http, &virtio).unwrap();
        // Unsigned upstream: the header's sha256 is the anchor, and no signature is claimed.
        assert_eq!(agent["integrity"]["kind"].text(), "sha256");
        assert_eq!(agent["integrity"]["signed"], false.into());
        assert!(!agent.repr().to_lowercase().contains("authenticode"));
        assert_eq!(agent["version"].text(), "110.2.3-2.el10");
        assert_eq!(
            agent["integrity"]["value"].text(),
            "d4f0bc5a29de06b510f9aa428f1eedba926012b591fef7a518e776a7c9bd1824"
        );
        let (_, other) = drivers(rpm(), "6");
        let refused = why(resolve_qemu_ga(&cfg, &other, &virtio));
        assert!(refused.starts_with("latest-qemu-ga 110.2.3-2.el10 (6 bytes) is not the ga.msi of virtio-win 0.1.302-1 (5 bytes)"));
        assert!(refused.contains("cannot be anchored"));
    }

    #[test]
    fn a_damaged_rpm_header_is_refused() {
        let change = |at: usize, to: u8| {
            let mut data = rpm();
            data[at] = to;
            data
        };
        let short = rpm()[..831].to_vec();
        let sha = "0".repeat(64);
        let two = [
            "usr/share/virtio-win/installer/gt.exe",
            "usr/share/virtio-win/installer/gt.msi",
            "usr/share/virtio-win/virtio-win-0.1.302.iso",
            "usr/share/virtio-win/guest-agent/ga.msi",
            "usr/share/virtio-win/guest-agent/old/ga.msi",
        ]
        .map(|path| (path, &*sha, 1));
        // In the main header's index: the digest algorithm, a directory index, and where the base names start.
        for (data, expect) in [
            (
                change(600, 0),
                "does not match the sha256 in its signature header (tampered or truncated)",
            ),
            (
                rpm_header("virtio-win", "0.1.302", "1", &two),
                "2 regular files named 'ga.msi'",
            ),
            (short, "RPM main header is larger than the 831 bytes read"),
            (b"<html>".repeat(30), "not an RPM"),
            (
                change(108, 1),
                "signature header larger than the bytes read",
            ),
            (sign(change(839, 1)), "use hash algorithm 1, not sha256"),
            (
                sign(change(200 + 16 + 160, b'x')),
                "the RPM header names xirtio-win-0.1.302-1",
            ),
            (
                sign(change(200 + 16 + 160 + 311, 9)),
                "names a directory it does not list",
            ),
            (
                sign(change(200 + 16 + 7 * 16 + 9, 9)),
                "tag 1117 lies outside the header",
            ),
        ] {
            let (cfg, http) = drivers(data, "5");
            let got = why(resolve_virtio(&cfg, &http));
            assert!(got.contains(expect), "{got}");
        }
    }

    #[test]
    fn the_display_build_follows_the_client_commit() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("client.json");
        std::fs::write(&record, r#"{"commit": "CDBA29F2aa", "version": "B7"}"#).unwrap();
        let cfg = dict! {
            "lg_client_build_record" => record.to_string_lossy().into_owned(),
            "lg_downloads" => "https://l.test/downloads",
        };
        let page =
            "/artifact/B7/host /artifact/B7-826-236efcb1/host /artifact/B7-829-cdba29f2/host";
        let sha = "AB".repeat(32);
        let http = Fake::default()
            .with("GET https://l.test/downloads", ("", ""), page)
            .with(
                "HEAD https://l.test/artifact/B7-829-cdba29f2/host",
                ("Location", &format!("/artifact/file/host/{sha}/1/x.bin")),
                "",
            )
            .with(
                "HEAD https://l.test/artifact/B7/host",
                ("Location", "/none"),
                "",
            );
        let host = resolve_lg(&cfg, &http, "host").unwrap();
        assert_eq!(host["version"].text(), "B7-829-cdba29f2");
        assert_eq!(host["integrity"]["value"].text(), sha.to_lowercase());
        assert_eq!(
            why(resolve_lg(&cfg, &http, "idd")),
            "no Looking Glass idd build for client commit cdba29f2aa on https://l.test/downloads"
        );
        // A release's own link has no commit in it: its row of the table names that.
        let row = |commit: &str, build: &str| {
            format!("<TR class=x><td><a href=\"https://github.com/gnif/LookingGlass/commit/{commit}\">c</a></td>\n\
                <td><a href=\"/artifact/{build}/host\">Host</a></td></TR>")
        };
        let page = [
            "<table>",
            &row("00000000dead", "B7-999"),
            &row("CDBA29F2aa77", "B8-rc1"),
        ]
        .concat();
        let rows = |page: &str| {
            let to = format!("/artifact/file/host/{sha}/1/x.bin");
            let link = "HEAD https://l.test/artifact/B8-rc1/host";
            Fake::default()
                .with("GET https://l.test/downloads", ("", ""), page)
                .with(link, ("Location", &to), "")
        };
        let host = resolve_lg(&cfg, &rows(&page), "host").unwrap();
        assert_eq!(host["version"].text(), "B8-rc1");
        for (page, kind) in [(&page, "idd"), (&row("00000000dead", "B7-999"), "host")] {
            let got = why(resolve_lg(&cfg, &rows(page), kind));
            assert!(got.starts_with("no Looking Glass"), "{got}");
        }
        std::fs::write(&record, r#"{"version": "B7"}"#).unwrap();
        assert_eq!(
            why(resolve_lg(&cfg, &http, "host")),
            "https://l.test/artifact/B7/host: redirect carries no SHA-256 ('/none')"
        );
        std::fs::write(&record, "{}").unwrap();
        assert!(
            why(resolve_lg(&cfg, &http, "host")).ends_with("neither a commit nor a release tag")
        );
    }

    #[test]
    fn the_converter_is_anchored_by_its_git_tree() {
        let cfg = dict! {
            "github_api" => "https://api.test/",
            "converter_upstream" => "https://github.com/o/r.git",
            "converter_subdir" => "sub",
            "converter_entry" => "run.cmd",
        };
        let blob = |path: &str| dict! {"path" => path, "type" => "blob", "sha" => "0".repeat(40), "size" => 3};
        let http = |tree: Value| {
            Fake::default()
                .json(API, dict! {"default_branch" => "a b"})
                .json(&format!("{API}/commits/a%20b"), dict! {"sha" => COMMIT})
                .json(&format!("{API}/git/trees/{COMMIT}?recursive=1"), tree)
        };
        let whole =
            dict! {"tree" => vec![blob("sub/run.cmd"), blob("sub/\u{e9}"), blob("other/x")]};
        let got = resolve_converter(&cfg, &http(whole)).unwrap();
        assert_eq!(got["version"].text(), "a b@a1b2c3d4e5f6");
        assert_eq!(got["files"].rows().len(), 2);
        assert_eq!(
            got["integrity"]["files_digest"].text(),
            "616f69f199bad1e15b3640087b56dbfc344fc5b12d7a2d455652f6b7b3990bd0"
        );
        let cut = dict! {"truncated" => true};
        assert!(why(resolve_converter(&cfg, &http(cut))).contains("listing truncated"));
        let bare = dict! {"tree" => vec![blob("sub/other")]};
        assert!(why(resolve_converter(&cfg, &http(bare)))
            .contains("sub/ has no converter entry script"));
    }

    #[test]
    fn a_release_asset_needs_a_digest_unless_observation_is_allowed() {
        let cfg = dict! {
            "github_api" => "https://api.test",
            "x_repo" => "o/r",
            "x_asset" => "P-*-x64.msi",
            "winfsp_repo" => "o/r",
            "winfsp_asset" => "P-[0-9]*",
        };
        let release = |digest: Option<&str>, url: &str, more: &str| {
            let asset = dict! {
                "name" => "P-7.9-x64.msi",
                "size" => 5,
                "digest" => digest,
                "browser_download_url" => format!("https://github.com/{url}/releases/download/v7.9/P"),
            };
            let assets = vec![asset, dict! {"name" => more}];
            let release = dict! {"tag_name" => "v7.9", "assets" => assets};
            Fake::default().json(&format!("{API}/releases/latest"), release)
        };
        let digest = format!("sha256:{}", "c".repeat(64));
        let good = release(Some(&digest), "o/r", "P-7.9-arm64.msi");
        let got = resolve_github_asset(&cfg, &good, "x", false).unwrap();
        assert_eq!((got["version"].text(), got["tag"].text()), ("7.9", "v7.9"));
        assert_eq!(got["asset"].text(), "P-7.9-x64.msi");
        assert_eq!(
            got["integrity"],
            dict! {"kind" => "sha256", "value" => &digest[7..], "source" => "GitHub release asset digest"}
        );
        assert_eq!(
            why(resolve_winfsp(&cfg, &good)),
            "WinFsp latest release 'v7.9': expected exactly one P-[0-9]* asset, got 2"
        );
        let bare = release(None, "o/r", "");
        let seen = resolve_github_asset(&cfg, &bare, "x", true).unwrap();
        assert_eq!(seen["integrity"]["kind"].text(), "sha256-observed");
        assert_eq!(seen["integrity"]["size"], Value::Int(5));
        let source = seen["integrity"]["source"].text();
        assert!(source.contains("not publisher authentication"));
        assert_eq!(
            why(resolve_github_asset(&cfg, &bare, "x", false)),
            "o/r P-7.9-x64.msi: GitHub published no sha256 digest"
        );
        // Only the cursor may go without a digest.
        for (row, tool) in [
            ("pwsh", "pwsh"),
            ("oh_my_posh", "oh_my_posh"),
            ("fastfetch", "fastfetch"),
            ("cursor_windows", "cursor"),
        ] {
            let cfg = [
                ("api", "https://api.test"),
                ("repo", "o/r"),
                ("asset", "P-*-x64.msi"),
            ];
            let cfg = cfg.map(|(key, value)| match key {
                "api" => ("github_api".to_owned(), value),
                key => (format!("{tool}_{key}"), value),
            });
            let resolver = RESOLVERS.iter().find(|known| known.0 == row).unwrap().1;
            let got = resolver(&cfg.into_iter().collect(), &bare, &Value::dict());
            assert_eq!(got.is_ok(), tool == "cursor", "{row}");
        }
        let elsewhere = release(Some(&digest), "evil/r", "");
        assert!(why(resolve_github_asset(&cfg, &elsewhere, "x", true))
            .contains("is not this repository's release asset"));
        let one = |digest: &str, size: i64| {
            let url = "https://github.com/o/r/releases/download/v8/P";
            vec![
                dict! {"name" => "P-8-x64.msi", "size" => size, "digest" => digest, "browser_download_url" => url},
            ]
        };
        let none = "o/r latest release 'v8': expected exactly one P-*-x64.msi asset, got 0";
        for (flag, assets, want) in [
            (
                "draft",
                vec![],
                "o/r releases/latest returned a draft/prerelease",
            ),
            (
                "prerelease",
                vec![],
                "o/r releases/latest returned a draft/prerelease",
            ),
            ("-", vec![dict! {"name" => "P-8-arm64.msi"}], none),
            (
                "-",
                one("md5:0", 5),
                "o/r P-8-x64.msi: GitHub published no sha256 digest",
            ),
            (
                "-",
                one("", 0),
                "o/r P-8-x64.msi: no digest and no size: nothing to check the download against",
            ),
        ] {
            let release = dict! {"tag_name" => "v8", flag => true, "assets" => assets};
            let release = Fake::default().json(&format!("{API}/releases/latest"), release);
            assert_eq!(why(resolve_github_asset(&cfg, &release, "x", true)), want);
        }
    }

    #[test]
    fn powershell_comes_from_the_newest_stable_release_with_an_installer() {
        let cfg = |tool: &str| -> Value {
            let rows = [("repo", "o/r"), ("asset", "P-*-x64.msi")];
            let rows = rows.map(|(key, value)| (format!("{tool}_{key}"), value));
            let api = ("github_api".to_owned(), "https://api.test");
            rows.into_iter().chain([api]).collect()
        };
        let digest = format!("sha256:{}", "c".repeat(64));
        let release = |tag: &str, flag: &str, digest: &str, names: &[&str]| {
            let asset = |name: &&str| {
                let url = format!("https://github.com/o/r/releases/download/{tag}/{name}");
                dict! {"name" => *name, "size" => 5, "digest" => digest, "browser_download_url" => url}
            };
            let assets: Vec<Value> = names.iter().map(asset).collect();
            dict! {"tag_name" => tag, flag => true, "assets" => assets}
        };
        let newest = release("v7.7.1", "-", &digest, &["P-7.7.1-x64.zip"]);
        let passed_over = [
            newest.clone(),
            release("v7.7.0", "prerelease", &digest, &["P-7.7.0-x64.msi"]),
            release("v7.6.13", "draft", &digest, &["P-7.6.13-x64.msi"]),
            release("v7.6.12", "-", "", &["P-7.6.12-x64.msi"]),
            release("v7.6.11", "-", &digest, &["P-a-x64.msi", "P-b-x64.msi"]),
            release("", "-", &digest, &["P-x64-x64.msi"]),
        ];
        let good = release(
            "v7.6.10",
            "-",
            &digest,
            &["P-7.6.10-x64.msi", "P-7.6.10-arm64.msi"],
        );
        let http = |listed: Value| {
            Fake::default()
                .json(&format!("{API}/releases/latest"), newest.clone())
                .json(&format!("{API}/releases?per_page=20"), listed)
        };
        let both = http([&passed_over[..], &[good]].concat().into());
        let got = resolve_github_asset(&cfg("pwsh"), &both, "pwsh", false).unwrap();
        let seen = ["version", "tag", "asset"].map(|key| got[key].text());
        assert_eq!(seen, ["7.6.10", "v7.6.10", "P-7.6.10-x64.msi"]);
        let none = "o/r latest release 'v7.7.1': expected exactly one P-*-x64.msi asset, got 0";
        for (tool, http) in [
            ("pwsh", http(passed_over.to_vec().into())),
            ("pwsh", http(dict! {"message" => "no list"})),
            ("fastfetch", both),
        ] {
            assert_eq!(
                why(resolve_github_asset(&cfg(tool), &http, tool, false)),
                none
            );
        }
    }

    #[test]
    fn the_runtime_installer_stays_on_its_publishers_cdn() {
        let cfg = dict! {
            "webview2_fwlink" => "https://go.test/fw",
            "edge_products_api" => "https://e.test/p",
            "uup_arch" => "amd64",
        };
        let build = |platform: &str, version: &str| dict! {"Platform" => platform, "Architecture" => "x64", "ProductVersion" => version};
        let products = vec![
            dict! {"Product" => "Beta", "Releases" => vec![build("Windows", "156.0.1.1")]},
            dict! {"Product" => "Stable", "Releases" => vec![build("Windows", "99.0.1.1"), build("Windows", "155.0.1.62"), build("MacOS", "155.0.1.99")]},
        ];
        let to = |to: &str| {
            Fake::default()
                .with("HEAD https://go.test/fw", ("Location", to), "")
                .with(&format!("HEAD {to}"), ("Content-Length", "12"), "")
                .json("GET https://e.test/p", products.clone().into())
        };
        let got =
            resolve_webview2(&cfg, &to("https://a.microsoft.com/WebView2/x.exe?P4=s")).unwrap();
        assert_eq!(got["version"].text(), "155.0.1.62");
        assert_eq!(
            got["fetch"].text(),
            "https://a.microsoft.com/WebView2/x.exe"
        );
        assert_eq!(got["integrity"]["size"], Value::Int(12));
        for bad in [
            "http://a.microsoft.com/WebView2",
            "https://amicrosoft.com/WebView2",
            "https://evil.test/a.microsoft.com/WebView2?P4=SECRET",
        ] {
            let got = why(resolve_webview2(&cfg, &to(bad)));
            assert!(
                got.contains("off Microsoft's CDN") && !got.contains("SECRET"),
                "{got}"
            );
        }
    }

    #[test]
    fn links_and_globs() {
        for (base, to, joined) in [
            ("https://h.x/a/b/c.iso", "../u/v", "https://h.x/a/u/v"),
            ("https://h.x/a/b/c.iso", "../../../w", "https://h.x/w"),
            ("https://h.x", "k?x=1/2", "https://h.x/k?x=1/2"),
            ("https://h.x/d", "//o/x", "https://o/x"),
            ("https://h.x/d/", "HTTP://o/x/../y", "http://o/x/../y"),
        ] {
            assert_eq!(url_join(base, to), joined);
        }
        for (form, name, hit) in [
            ("a.b", "axb", false),
            ("[!]a]c", "bc", true),
            ("[a", "[a", true),
            ("a?b", "a\nb", true),
        ] {
            assert_eq!(glob(form).unwrap().is_match(name), hit, "{form}");
        }
    }
}
