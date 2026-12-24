// AI-hint: What every latest-version resolver shares: the bounded metadata HTTP client, its retry rules, digest and redirect checks, and the resolver inputs from the merged SSOT with the refusal of pinned versions.
// AI-related: usr/libexec/mios/win/xbox/resolve_latest.py, tools/native/mios-install/src/xbox/value.rs
use super::{
    base::ROOT,
    value::{repr, Value},
};
use crate::dict;
use mios_runtime::support::Json;
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
    time::Duration,
};

pub const TOOLS: &[mios_runtime::Tool] = &[];

pub const SCHEMA: &str = "mios.xbox.build-manifest/1";
pub const MANIFEST_NAME: &str = "build-manifest.json";
pub const SSOT_OUTPUT_ROOTS: &[&str] = &["/usr/share/mios", "/usr/lib/mios", "/etc/mios"];
const USER_AGENT: &str = "MiOS resolve_latest (xb-06)";

/// Channel to the update service's ring, sorted. An unknown channel is an error, not a silent Retail.
const RINGS: &[(&str, &str)] = &[
    ("beta", "Beta"),
    ("canary", "Canary"),
    ("dev", "Dev"),
    ("release_preview", "ReleasePreview"),
    ("releasepreview", "ReleasePreview"),
    ("retail", "Retail"),
    ("rp", "ReleasePreview"),
];
/// Endpoints and trust anchors in [windows.xbox.resolve]; every other input is in the [windows.xbox] tree itself.
const RESOLVE_KEYS: &[&str] = &[
    "uupdump_api",
    "lg_downloads",
    "lg_client_build_record",
    "github_api",
    "edge_products_api",
    "webview2_signer",
    "lg_signer",
];
/// [windows.xbox.shell.<tool>]: the newest GitHub release of each.
pub const SHELL_TOOLS: &[&str] = &["pwsh", "oh_my_posh", "fastfetch"];

const PIN_KEY: &str = r"(^|_)(version|build|uuid|tag|commit|sha256|sha1|md5|release)$";
const PIN_URL: &str = r"(?i)stable-virtio|archive-virtio|archive-qemu-ga|/releases/(tag|download)/|virtio-win-\d|qemu-ga-win-\d|/artifact/B\d|winfsp-\d"; // pin-gate:allow

/// A resolver could not produce a verified latest version: the build must abort.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolveError(pub String);

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ResolveError {}

impl From<regex::Error> for ResolveError {
    fn from(error: regex::Error) -> Self {
        Self(error.to_string())
    }
}

#[derive(Clone, Debug, Default)]
pub struct Response {
    pub status: u16,
    /// By lower-case name; the first of a repeated header.
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn new(status: u16, headers: &[(&str, &str)], body: impl Into<Vec<u8>>) -> Self {
        let headers = headers
            .iter()
            .map(|(name, value)| (name.to_ascii_lowercase(), value.to_string()));
        Self {
            status,
            headers: headers.collect(),
            body: body.into(),
        }
    }
    pub fn json(&self) -> Result<Value, ResolveError> {
        serde_json::from_slice::<Json>(&self.body)
            .map(Value::from)
            .map_err(|e| ResolveError(format!("invalid JSON from upstream: {e}")))
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// How one upstream call is made and which answers it takes.
#[derive(Clone, Copy, Debug)]
pub struct Call {
    pub head: bool,
    pub follow: bool,
    pub ok: &'static [u16],
    pub tries: u32,
    /// Ask for the file's first N bytes and never read more, whatever the server sends.
    pub prefix: Option<usize>,
    /// 4xx statuses this upstream uses for passing faults: retried like a 5xx.
    pub retry: &'static [u16],
}

pub const GET: Call = Call {
    head: false,
    follow: true,
    ok: &[200],
    tries: 3,
    prefix: None,
    retry: &[],
};
pub const HEAD: Call = Call { head: true, ..GET };
/// A HEAD whose answer is the redirect itself.
pub const REDIRECT: Call = Call {
    follow: false,
    ok: &[301, 302, 303, 307, 308],
    ..HEAD
};
/// The UUP Dump API answers a failed live update scan with 400 and serves the same request a minute later.
pub const UUP: Call = Call {
    retry: &[400],
    ..GET
};

pub enum Failure {
    Refused(ResolveError),
    /// No usable answer: worth another try.
    Transport(String),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Transport(error.to_string())
    }
}

/// Every network call and wait of the resolvers; tests replace both.
pub trait Http {
    fn request(&self, url: &str, call: &Call) -> Result<Response, Failure>;
    fn sleep(&self, seconds: f64) {
        std::thread::sleep(Duration::from_secs_f64(seconds));
    }
}

/// Metadata only, never a payload download.
const MAX_BODY: usize = 8 << 20;
const ERROR_BODY_MAX: usize = 64 << 10;

pub struct Curl;

impl Http for Curl {
    fn request(&self, url: &str, call: &Call) -> Result<Response, Failure> {
        // curl takes a URL without a scheme as plain http.
        let scheme = url.split_once("://").map(|(name, _)| name);
        let web = scheme.is_some_and(|s| ["http", "https"].contains(&&*s.to_ascii_lowercase()));
        if !web || !url.chars().all(|c| c.is_ascii_graphic()) {
            return Err(Failure::Transport(
                "not an http or https URL in printable ASCII".into(),
            ));
        }
        // The URL may carry a signed token, so it goes in on stdin and not in argv.
        let mut config = format!(
            "url = \"{}\"\nuser-agent = \"{USER_AGENT}\"\nheader = \"Accept: application/json, text/html, */*\"\n",
            url.replace('\\', "\\\\").replace('"', "\\\"")
        );
        if let Some(size) = call.prefix {
            config.push_str(&format!(
                "header = \"Range: bytes=0-{}\"\n",
                size.saturating_sub(1)
            ));
        }
        if call.head {
            config.push_str("head\n");
        }
        if call.follow {
            config.push_str("location\nmax-redirs = 10\n");
        }
        // The limits bound a stall, not the whole transfer.
        let mut child = Command::new("curl")
            .args([
                "-q",
                "-sSi",
                "--globoff",
                "--path-as-is",
                "--suppress-connect-headers",
            ])
            .args(["--proto", "=http,https", "--connect-timeout", "60"])
            .args(["--speed-limit", "1", "--speed-time", "60", "-K", "-"])
            .args(["-w", "%{stderr}\\n%{size_download}"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Failure::Transport(format!("curl: {e}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(config.as_bytes()); // a curl that died early says why on stderr
        }
        let read = child
            .stdout
            .take()
            .map(|out| read_reply(BufReader::new(out), call));
        let (mut reply, cut) = read
            .unwrap_or_else(|| Ok(Default::default()))
            .unwrap_or_default();
        if cut {
            let _ = child.kill();
        }
        let done = child.wait_with_output()?;
        let notes = String::from_utf8_lossy(&done.stderr);
        let (why, size) = notes.rsplit_once('\n').unwrap_or((&notes, ""));
        if reply.status == 0 || !cut && !done.status.success() && reply.status < 300 {
            return Err(Failure::Transport(why.trim().to_owned()));
        }
        if let (false, Ok(size)) = (cut, size.parse()) {
            reply.body.truncate(size); // -i also prints the trailers of a chunked body
        }
        if reply.body.len() > MAX_BODY && call.prefix.is_none() {
            return Err(Failure::Refused(ResolveError(format!(
                "{}: response larger than {MAX_BODY} bytes (not metadata)",
                redact(url)
            ))));
        }
        Ok(reply)
    }
}

/// The last reply of `curl -i` output, and whether reading stopped at the call's limit. Status 0: there was none.
fn read_reply(mut from: impl BufRead, call: &Call) -> io::Result<(Response, bool)> {
    let mut reply = Response::default();
    loop {
        let mut line = Vec::new();
        if from.read_until(b'\n', &mut line)? == 0 {
            return Ok((Response::default(), false));
        }
        let line = String::from_utf8_lossy(&line);
        let line = line.trim_end();
        if reply.status == 0 {
            let status = line.split(' ').nth(1).and_then(|code| code.parse().ok());
            reply.status = status.ok_or(io::ErrorKind::InvalidData)?;
        } else if let Some((name, value)) = line.split_once(':') {
            let name = name.to_ascii_lowercase();
            let first = reply.headers.entry(name);
            first.or_insert_with(|| value.trim().to_owned());
        } else if line.is_empty() {
            let moved = reply.status / 100 == 3 && reply.headers.contains_key("location");
            if reply.status >= 200 && !(moved && call.follow) {
                break;
            }
            reply = Response::default(); // an interim reply or a redirect curl follows
        }
    }
    let limit = match reply.status {
        300.. => ERROR_BODY_MAX,
        _ => call.prefix.unwrap_or(MAX_BODY + 1),
    };
    // A broken body still leaves the status; curl's exit code tells.
    let _ = from.take(limit as u64).read_to_end(&mut reply.body);
    let cut = reply.body.len() >= limit;
    Ok((reply, cut))
}

/// 429 has its own budget: the upstream's Retry-After, else this schedule. Rate windows last tens of seconds, longer
/// than the transport backoff.
const RATE_LIMIT_WAITS_S: &[f64] = &[15.0, 30.0, 60.0, 120.0];
const RATE_LIMIT_MAX_WAIT_S: f64 = 300.0;

/// The reason an upstream put in an error body (`response.error` or `message`), else "".
fn upstream_error(reply: &Response) -> String {
    let body = reply.json().unwrap_or_default();
    let why = [&body["response"]["error"], &body["message"]];
    let why = why.into_iter().find(|why| why.truthy());
    let why = why.map(Value::to_string).unwrap_or_default();
    why.chars()
        .filter(|c| c.is_alphanumeric() || "_ .:/-".contains(*c))
        .take(120)
        .collect()
}

/// One upstream call with bounded backoff: `tries` attempts on 5xx and transport errors and, apart from that, the
/// rate-limit budget on 429.
pub fn fetch(http: &dyn Http, url: &str, call: &Call) -> Result<Response, ResolveError> {
    let (mut attempt, mut limited) = (0, 0);
    let last = loop {
        let last = match http.request(url, call) {
            Err(Failure::Refused(error)) => return Err(error),
            Err(Failure::Transport(why)) => why,
            Ok(reply) if call.ok.contains(&reply.status) => return Ok(reply),
            Ok(reply) => {
                let mut last = format!("HTTP {}", reply.status);
                let why = upstream_error(&reply);
                if !why.is_empty() {
                    last.push_str(&format!(" ({why})"));
                }
                if reply.status == 429 {
                    let Some(scheduled) = RATE_LIMIT_WAITS_S.get(limited) else {
                        break last;
                    };
                    // Delta-seconds only; the date form takes the schedule.
                    let asked = reply.headers.get("retry-after");
                    let asked = asked.and_then(|text| text.trim().parse::<f64>().ok());
                    let wait = asked.map_or(*scheduled, |seconds| seconds.max(0.0));
                    http.sleep(wait.min(RATE_LIMIT_MAX_WAIT_S));
                    limited += 1;
                    continue;
                }
                if reply.status < 500 && !call.retry.contains(&reply.status) {
                    break last;
                }
                last
            }
        };
        attempt += 1;
        if attempt >= call.tries {
            break last;
        }
        http.sleep(2f64.powi(attempt as i32).min(30.0));
    };
    let method = if call.head { "HEAD" } else { "GET" };
    Err(ResolveError(format!(
        "{method} {} failed: {last}",
        redact(url)
    )))
}

/// The URL without a query that carries a short-lived signature.
pub fn redact(url: &str) -> String {
    let whole = url.split('#').next().unwrap_or_default();
    match whole.split_once('?') {
        Some((path, query)) if query.contains("P4=") => format!("{path}?<signed>"),
        _ => url.to_owned(),
    }
}

/// The digest in lower case, or a refusal when it is missing or malformed.
pub fn hex(algo: &str, value: &Value, what: &str) -> Result<String, ResolveError> {
    let size = match algo {
        "sha256" => 64,
        "sha1" => 40,
        "md5" => 32,
        _ => 0,
    };
    let digest = text(value).trim().to_lowercase();
    let whole = digest
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if size == 0 || digest.len() != size || !whole {
        return Err(ResolveError(format!(
            "{what}: upstream {algo} is missing or malformed ({}); refusing unverifiable input",
            value.repr()
        )));
    }
    Ok(digest)
}

pub fn location<'a>(reply: &'a Response, what: &str) -> Result<&'a str, ResolveError> {
    let to = reply.headers.get("location").filter(|to| !to.is_empty());
    to.map(String::as_str).ok_or_else(|| {
        ResolveError(format!(
            "{what}: expected a redirect carrying the resolved artefact, got none"
        ))
    })
}

/// `str(value or "")`
fn text(value: &Value) -> String {
    if value.truthy() {
        value.to_string()
    } else {
        String::new()
    }
}

/// `Name_publisherid`, a Windows package family name.
pub fn is_app_pfn(text: &str) -> bool {
    text.split_once('_').is_some_and(|(name, publisher)| {
        name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
            && publisher.len() == 13
            && publisher
                .bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
    })
}

/// SSOT locale (en_US.UTF-8) to the update service's language id (en-us).
fn lang_tag(locale: &Value) -> Result<String, ResolveError> {
    let form = Regex::new(r"^([a-z]{2,3})[_-]([A-Za-z]{2,4})(?:\.[\w-]+)?(?:@\w+)?$")?;
    match form.captures(text(locale).trim()) {
        Some(m) => Ok(format!("{}-{}", &m[1], &m[2]).to_lowercase()),
        None => Err(ResolveError(format!(
            "SSOT locale {} does not map to a UUP language id",
            locale.repr()
        ))),
    }
}

/// The resolvers' inputs, one flat table, from the merged SSOT. A missing or pinned value is an error.
pub fn load_config(data: &Value, profile: &str) -> Result<Value, ResolveError> {
    let refuse = |why: String| Err(ResolveError(why));
    let github = Regex::new(r"^https://github\.com/([\w.-]+/[\w.-]+?)(?:\.git)?/?$")?;
    let repo_of = |url: &Value| github.captures(&text(url)).map(|m| m[1].to_owned());
    let at = |path: &Value| data.at(if path.truthy() { path.text() } else { "-" });

    let xb = &data["windows"]["xbox"];
    let (src, resolve) = (&xb["source"], &xb["resolve"]);
    let ed = &data["editions"][profile]["autounattend"];
    let or_edition = |key: &str, other: &str| {
        let own = &src[key];
        if own.truthy() { own } else { &ed[other] }.clone()
    };
    let lang_ref = &src["language_ref"];
    let lang = match &src["language"] {
        own if own.truthy() => Some(own),
        _ if lang_ref.truthy() => at(lang_ref),
        _ => None,
    };
    let lang = lang
        .filter(|lang| lang.truthy())
        .map(lang_tag)
        .transpose()?;
    let guest = &xb["guest_tools"];
    let bundle = &guest["virtio_win_guest_tools"];
    let converter = &xb["build"]["converter"];
    let mut cfg = dict! {
        "profile" => profile,
        "uup_provider" => &src["provider"],
        "uup_channel" => or_edition("channel", "uup_channel"),
        "uup_arch" => or_edition("arch", "uup_arch"),
        "uup_edition" => &src["edition"],
        "uup_lang" => lang,
        "virtio_iso" => &xb["drivers"]["virtio_win"]["upstream"],
        "qemu_ga_dir" => &guest["qemu_ga"]["upstream"],
        "qemu_ga_msi" => &guest["qemu_ga"]["package"],
        "virtio_gt_msi" => &bundle["file"],
        "virtio_bundle" => &bundle["bundle"],
        "winfsp_repo" => repo_of(&guest["winfsp"]["upstream"]),
        "winfsp_asset" => &guest["winfsp"]["asset"],
        "webview2_fwlink" => &xb["baked"]["webview2"]["upstream"],
        "converter_upstream" => &converter["upstream"],
        "converter_subdir" => &converter["subdir"],
        "converter_channel" => &converter["channel"],
        "converter_entry" => &converter["entry"],
    };
    let mut set = |key: String, value: Value| {
        if let Value::Dict(rows) = &mut cfg {
            rows.insert(key, value);
        }
    };
    for tool in SHELL_TOOLS {
        let shell = &xb["shell"][tool];
        set(format!("{tool}_repo"), repo_of(&shell["upstream"]).into());
        set(format!("{tool}_asset"), shell["asset"].clone());
    }
    // The Windows cursor comes from the Linux theme's own upstream.
    let idn = &xb["identity"];
    let cursor = at(&idn["cursor_ref"]).cloned().unwrap_or_default();
    let named = Regex::new(r"^[\w.-]+/[\w.-]+$")?;
    let repo = at(&idn["cursor_repo_ref"]).filter(|repo| named.is_match(repo.text()));
    set("cursor_repo".into(), repo.into());
    set("cursor_asset".into(), cursor["asset"].clone());

    // Capabilities are baked offline, so each needs its package from the same update.
    let features = &xb["features"];
    let (caps, fod) = (&features["capabilities_add"], &features["capability_fod"]);
    let mut metadata = Value::from("");
    let mut packages = Value::dict();
    if caps.truthy() {
        metadata = features["fod_metadata"].clone();
        let package = |cap: &str| (cap.to_owned(), text(&fod[cap]["package"]));
        packages = caps.rows().iter().map(|cap| package(cap.text())).collect();
        let named = packages
            .as_dict()
            .is_some_and(|rows| rows.items().all(|row| row.1.truthy()));
        if !named || !packages.truthy() || !metadata.truthy() {
            return refuse("SSOT is missing resolver inputs: windows.xbox.features.capability_fod.<capability>.package / features.fod_metadata for every features.capabilities_add entry (capabilities are baked offline)".into());
        }
    }
    set("fod_packages".into(), packages);
    set("fod_metadata".into(), metadata);

    // Inbox apps of the same update: the edition's own file list has none of them.
    let apps = src.get("apps").cloned().unwrap_or(Value::List(Vec::new()));
    let names = apps.rows().iter().map(Value::text);
    let named = names.clone().all(is_app_pfn);
    let distinct: BTreeSet<_> = names.map(str::to_lowercase).collect();
    if apps.as_list().is_none() || !named || distinct.len() != apps.rows().len() {
        return refuse("windows.xbox.source.apps must be a list of distinct package family names (Name_publisherid)".into());
    }
    let mut frameworks = String::new();
    if apps.truthy() {
        frameworks = text(&src["app_frameworks"]);
        if let Err(e) = fancy_regex::Regex::new(&frameworks) {
            return refuse(format!(
                "windows.xbox.source.app_frameworks is not a regular expression ({e})"
            ));
        }
        if frameworks.is_empty() {
            return refuse("SSOT is missing resolver inputs: windows.xbox.source.app_frameworks (the apps' framework packages)".into());
        }
    }
    set("app_packages".into(), apps);
    set("app_frameworks".into(), frameworks.into());
    for key in RESOLVE_KEYS {
        set((*key).into(), resolve[key].clone());
    }

    let mut missing: Vec<_> = cfg
        .as_dict()
        .into_iter()
        .flat_map(|rows| rows.items())
        .filter(|(key, value)| match value {
            Value::Null => true,
            Value::Str(text) => text.is_empty() && key != "fod_metadata" && key != "app_frameworks",
            _ => false,
        })
        .map(|row| row.0.as_str())
        .collect();
    if !missing.is_empty() {
        missing.sort_unstable();
        return refuse(format!(
            "SSOT is missing resolver inputs: {} ([windows.xbox.source|drivers|guest_tools|baked] / [windows.xbox.resolve])",
            missing.join(", ")
        ));
    }
    if cfg["uup_provider"].text() != "uupdump" {
        return refuse(format!(
            "windows.xbox.source.provider {} is not supported (uupdump)",
            cfg["uup_provider"].repr()
        ));
    }
    if !github.is_match(cfg["converter_upstream"].text()) {
        return refuse(format!(
            "windows.xbox.build.converter.upstream {} is not a GitHub repository URL",
            cfg["converter_upstream"].repr()
        ));
    }

    let mut pins = Vec::new();
    if let Some(build) = src
        .get("build")
        .filter(|build| build.to_string().to_lowercase() != "latest")
    {
        pins.push(format!("windows.xbox.source.build={}", build.repr()));
    }
    let pin_key = Regex::new(PIN_KEY)?;
    let keys = resolve.as_dict().into_iter().flat_map(|rows| rows.keys());
    pins.extend(
        keys.filter(|key| pin_key.is_match(key))
            .map(|key| format!("{ROOT}.resolve.{key}")),
    );
    let pin_url = Regex::new(PIN_URL)?;
    for key in ["virtio_iso", "qemu_ga_dir", "webview2_fwlink"]
        .iter()
        .chain(RESOLVE_KEYS)
    {
        if pin_url.is_match(cfg[key].text()) {
            pins.push(format!("{key}={}", cfg[key]));
        }
    }
    let mut floats = |what: &str, table: &Value| {
        if let Some(channel) = table
            .get("channel")
            .filter(|channel| channel.text() != "latest")
        {
            pins.push(format!(
                "{what}.channel={} (expected 'latest')",
                channel.repr()
            ));
        }
    };
    for (path, table) in [
        ("drivers.virtio_win", &xb["drivers"]["virtio_win"]),
        ("guest_tools.qemu_ga", &guest["qemu_ga"]),
        ("guest_tools.winfsp", &guest["winfsp"]),
        ("build.converter", converter),
    ] {
        floats(&format!("{ROOT}.{path}"), table);
    }
    for tool in SHELL_TOOLS {
        floats(&format!("{ROOT}.shell.{tool}"), &xb["shell"][tool]);
    }
    let cursor_at = idn["cursor_ref"].text();
    floats(cursor_at, &cursor);
    let versioned = Regex::new(r"\d+\.\d+")?;
    for tool in SHELL_TOOLS {
        let asset = &cfg[format!("{tool}_asset").as_str()];
        if versioned.is_match(&text(asset)) {
            pins.push(format!(
                "{ROOT}.shell.{tool}.asset={} (a glob, never a version)",
                asset.repr()
            ));
        }
    }
    if versioned.is_match(&text(&cfg["cursor_asset"])) {
        pins.push(format!(
            "{cursor_at}.asset={} (an asset name, never a version)",
            cfg["cursor_asset"].repr()
        ));
    }
    for (key, path, channel) in [
        ("virtio_iso", "drivers.virtio_win", "/latest-virtio/"),
        ("qemu_ga_dir", "guest_tools.qemu_ga", "/latest-qemu-ga"),
    ] {
        if !cfg[key].to_string().contains(channel) {
            let channel = channel.trim_matches('/');
            pins.push(format!(
                "{ROOT}.{path}.upstream={} (must be the {channel} channel)",
                cfg[key]
            ));
        }
    }
    if !pins.is_empty() {
        return refuse(format!(
            "SSOT pins a version (pins are forbidden; resolve latest at build time): {}",
            pins.join("; ")
        ));
    }

    let channel = cfg["uup_channel"]
        .to_string()
        .trim()
        .to_lowercase()
        .replace([' ', '-'], "_");
    let Some((_, ring)) = RINGS.iter().find(|row| row.0 == channel) else {
        let known: Vec<_> = RINGS.iter().map(|row| repr(row.0)).collect();
        return refuse(format!(
            "unknown source channel {}; expected one of [{}]",
            cfg["uup_channel"].repr(),
            known.join(", ")
        ));
    };
    if !["amd64", "arm64"].contains(&cfg["uup_arch"].text()) {
        return refuse(format!(
            "unsupported source arch {}",
            cfg["uup_arch"].repr()
        ));
    }
    if let Value::Dict(rows) = &mut cfg {
        rows.insert("uup_ring", *ring);
    }
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xbox::testing::{live, repo};
    use std::{cell::RefCell, net::TcpListener};

    /// Plays its answers in turn, repeats the last one, and notes the waits.
    struct Fake(Vec<Option<Response>>, RefCell<(usize, Vec<f64>)>);
    impl Http for Fake {
        fn request(&self, _: &str, _: &Call) -> Result<Response, Failure> {
            let mut seen = self.1.borrow_mut();
            let answer = &self.0[seen.0.min(self.0.len() - 1)];
            seen.0 += 1;
            answer
                .clone()
                .ok_or(Failure::Transport("unreachable".into()))
        }
        fn sleep(&self, seconds: f64) {
            self.1.borrow_mut().1.push(seconds);
        }
    }
    fn play(answers: Vec<Option<Response>>, call: Call) -> (Result<u16, String>, usize, Vec<f64>) {
        let fake = Fake(answers, RefCell::default());
        let got = fetch(&fake, "https://u.test/x?P4=SECRET", &call);
        let (calls, waits) = fake.1.into_inner();
        (got.map(|r| r.status).map_err(|e| e.0), calls, waits)
    }
    fn answer(status: u16, headers: &[(&str, &str)], body: &str) -> Option<Response> {
        Some(Response::new(status, headers, body))
    }

    #[test]
    fn retries_follow_the_two_budgets() {
        let ok = || answer(200, &[], "{}");
        let late = |after: &str| answer(429, &[("Retry-After", after)], "");
        let passing = vec![
            late("7"),
            late("99999"),
            late("Wed, 21 Oct 2026 07:28:00 GMT"),
            None,
            ok(),
        ];
        assert_eq!(
            play(passing, GET),
            (Ok(200), 5, vec![7.0, 300.0, 60.0, 2.0])
        );
        let (got, calls, waits) = play(vec![late("")], GET);
        assert_eq!(
            got.unwrap_err(),
            "GET https://u.test/x?<signed> failed: HTTP 429"
        );
        assert_eq!((calls, waits), (5, vec![15.0, 30.0, 60.0, 120.0]));
        let (got, _, waits) = play(vec![None], Call { tries: 6, ..HEAD });
        assert_eq!(
            got.unwrap_err(),
            "HEAD https://u.test/x?<signed> failed: unreachable"
        );
        assert_eq!(waits, [2.0, 4.0, 8.0, 16.0, 30.0]);
        let refused = || {
            answer(
                400,
                &[],
                r#"{"response":{"error":"WU_REQUEST_FAILED <b>"}}"#,
            )
        };
        let (got, calls, _) = play(vec![refused()], GET);
        assert!(got.unwrap_err().ends_with("HTTP 400 (WU_REQUEST_FAILED b)") && calls == 1);
        assert_eq!(play(vec![refused(), ok()], UUP).0, Ok(200));
        // Every budget is bounded; only the update API may retry a 400.
        for (status, call, want) in [
            (503, GET, vec![2.0, 4.0]),
            (404, GET, vec![]),
            (400, GET, vec![]),
            (400, Call { tries: 5, ..UUP }, vec![2.0, 4.0, 8.0, 16.0]),
        ] {
            let body = r#"{"response":{"error":"WU_REQUEST_FAILED"}}"#;
            let (got, calls, waits) = play(vec![answer(status, &[], body)], call);
            let why = format!("HTTP {status} (WU_REQUEST_FAILED)");
            assert!(got.unwrap_err().ends_with(&why));
            assert_eq!((calls, waits), (want.len() + 1, want), "{status}");
        }
    }

    #[test]
    fn curl_stops_at_the_limit_and_keeps_the_redirect() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.local_addr().unwrap());
        std::thread::spawn(move || {
            for peer in server.incoming() {
                let mut peer = peer.unwrap();
                let mut asked = Vec::new();
                let mut from = BufReader::new(peer.try_clone().unwrap());
                while !asked.ends_with(b"\r\n\r\n") {
                    from.read_until(b'\n', &mut asked).unwrap();
                }
                let asked = String::from_utf8(asked).unwrap();
                let head = match asked.split(' ').nth(1).unwrap() {
                    "/go" => "302 Found\r\nLocation: /end?a={1}\r\nLocation: /second\r\nContent-Length: 0",
                    "/end?a={1}" => "200 OK\r\nX-Seen: yes\r\nContent-Length: 14",
                    "/none" => "404 Not Found\r\nContent-Length: 14",
                    "/denied" => "400 Bad Request\r\nContent-Length: 14",
                    "/flood" => "400 Bad Request",
                    "/short" => "200 OK\r\nContent-Length: 99",
                    "/trailer" => "200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\nX-T: v\r\n",
                    _ => "200 OK",
                };
                let endless = !head.contains("\r\n");
                let close = if head.contains("chunked") {
                    ""
                } else {
                    "\r\nConnection: close"
                };
                let _ = write!(peer, "HTTP/1.1 {head}{close}\r\n\r\n");
                if !asked.starts_with("HEAD")
                    && (endless || head.contains("Content-Length: "))
                    && !head.starts_with("302")
                {
                    let _ = peer.write_all(b"HTTP/1.1 body\n");
                    while endless && peer.write_all(&[b'x'; 65536]).is_ok() {}
                }
            }
        });
        let ask = |path: &str, call: &Call| fetch(&Curl, &format!("{base}{path}"), call);
        let once = Call { tries: 1, ..GET };
        let end = ask("/go", &once).unwrap();
        assert_eq!(
            (end.text().as_str(), end.headers["x-seen"].as_str()),
            ("HTTP/1.1 body\n", "yes")
        );
        assert_eq!(
            location(&ask("/go", &REDIRECT).unwrap(), "x").unwrap(),
            "/end?a={1}"
        );
        assert!(ask("/go", &HEAD).unwrap().body.is_empty());
        let part = ask(
            "/endless",
            &Call {
                prefix: Some(5),
                ..GET
            },
        )
        .unwrap();
        assert_eq!(part.body, b"HTTP/");
        let why = |path: &str| ask(path, &once).unwrap_err().0;
        assert!(why("/endless").ends_with("response larger than 8388608 bytes (not metadata)"));
        assert!(why("/none").ends_with("failed: HTTP 404"));
        // An error body is kept, up to a limit.
        for (path, size) in [("/denied", 14), ("/flood", ERROR_BODY_MAX)] {
            let got = Curl.request(&format!("{base}{path}"), &once).ok().unwrap();
            assert_eq!((got.status, got.body.len()), (400, size));
        }
        assert!(why("/short").contains("curl: (18)"));
        assert!(why("/a\nhead").contains("printable ASCII"));
        assert_eq!(ask("/trailer", &once).unwrap().body, b"ok");
        let bare = fetch(&Curl, &format!("{}/end?a={{1}}", &base[7..]), &once);
        assert!(bare.unwrap_err().0.contains("not an http"));
    }

    #[test]
    fn digests_redirects_and_signed_urls() {
        let digest = Value::from(" D41D8CD98F00B204E9800998ECF8427E ");
        assert_eq!(
            hex("md5", &digest, "x").unwrap(),
            "d41d8cd98f00b204e9800998ecf8427e"
        );
        assert_eq!(
            hex("sha1", &Value::Null, "UUP file a").unwrap_err().0,
            "UUP file a: upstream sha1 is missing or malformed (None); refusing unverifiable input"
        );
        assert!(location(&Response::default(), "x").is_err());
        assert_eq!(redact("http://h/f?P1=1&P4=s#z"), "http://h/f?<signed>");
        assert_eq!(redact("http://h/f?id=1"), "http://h/f?id=1");
    }

    const SSOT: &str = r#"
        locale.lang = "en_US.UTF-8"
        cursor = {asset = "C-Windows.zip", repo = "o/c"}
        editions.mios-xbox.autounattend = {uup_channel = "Release Preview", uup_arch = "amd64"}
        [windows.xbox]
        source = {provider = "uupdump", edition = "professional", language_ref = "locale.lang", apps = ["A.b_8wekyb3d8bbwe"], app_frameworks = "^F"}
        drivers.virtio_win.upstream = "https://v.test/latest-virtio/v.iso"
        guest_tools.qemu_ga = {upstream = "https://v.test/latest-qemu-ga/", package = "q.msi"}
        guest_tools.virtio_win_guest_tools = {file = "gt.msi", bundle = "gt.exe"}
        guest_tools.winfsp = {upstream = "https://github.com/winfsp/winfsp.git", asset = "*.msi"}
        baked.webview2.upstream = "https://m.test/fw"
        build.converter = {upstream = "https://github.com/a/b", subdir = "s", channel = "latest", entry = "e"}
        identity = {cursor_ref = "cursor", cursor_repo_ref = "cursor.repo"}
        features = {capabilities_add = ["Ssh"], fod_metadata = "M.cab", capability_fod.Ssh.package = "P"}
        shell.pwsh = {upstream = "https://github.com/p/p", asset = "*.msi"}
        shell.oh_my_posh = {upstream = "https://github.com/o/o/", asset = "o.exe"}
        shell.fastfetch = {upstream = "https://github.com/f/f", asset = "f.zip"}
        resolve = {uupdump_api = "u", lg_downloads = "l", lg_client_build_record = "r", github_api = "g", edge_products_api = "e", webview2_signer = "w", lg_signer = "s"}
    "#;

    fn load(change: &str, to: &str) -> Result<Value, String> {
        assert!(SSOT.contains(change));
        let tree = SSOT.replacen(change, to, 1).parse::<toml::Table>().unwrap();
        load_config(&toml::Value::Table(tree).into(), "mios-xbox").map_err(|e| e.0)
    }

    #[test]
    fn config_comes_from_the_ssot() {
        let cfg = load("", "").unwrap();
        let known = [
            ("uup_ring", "ReleasePreview"),
            ("uup_lang", "en-us"),
            ("winfsp_repo", "winfsp/winfsp"),
            ("oh_my_posh_repo", "o/o"),
            ("cursor_repo", "o/c"),
            ("cursor_asset", "C-Windows.zip"),
        ];
        for (key, value) in known {
            assert_eq!(cfg[key].text(), value, "{key}");
        }
        assert_eq!(cfg["fod_packages"].repr(), "{'Ssh': 'P'}");
        assert_eq!(cfg["app_frameworks"].text(), "^F");
        let none = load("apps = [\"A.b_8wekyb3d8bbwe\"], ", "").unwrap();
        assert_eq!(none["app_packages"].repr(), "[]");
    }

    #[test]
    fn missing_malformed_and_pinned_values_are_refused() {
        for (change, to, why) in [
            ("edition = \"professional\", ", "", "missing resolver inputs: uup_edition ("),
            ("capability_fod.Ssh.package = \"P\"", "capability_fod = {}", "capability_fod.<capability>.package"),
            ("[\"A.b_8wekyb3d8bbwe\"]", "[\"A.b\"]", "distinct package family names"),
            ("[\"A.b_8wekyb3d8bbwe\"]", "[\"A.b_8wekyb3d8bbwe\", \"A.b_8wekyb3d8bbwe\"]", "distinct package family names"),
            ("[\"A.b_8wekyb3d8bbwe\"]", "\"A.b_8wekyb3d8bbwe\"", "distinct package family names"),
            ("\"^F\"", "\"(\"", "is not a regular expression"),
            ("en_US.UTF-8", "english", "locale 'english' does not map"),
            ("Release Preview", "nightly", "unknown source channel 'nightly'; expected one of ['beta', 'canary',"),
            ("\"amd64\"", "\"x86\"", "unsupported source arch 'x86'"),
            ("\"*.msi\"}\n        shell.oh", "\"P-7.4.msi\"}\n        shell.oh", "shell.pwsh.asset='P-7.4.msi' (a glob"),
            ("https://github.com/p/p\"", "https://p.test/p\"", "missing resolver inputs: pwsh_repo ("),
            ("\"https://github.com/p/p\",", "\"https://github.com/p/p\", channel = \"7.4\",", "windows.xbox.shell.pwsh.channel='7.4' (expected 'latest')"),
            ("latest-virtio", "stable-virtio", "virtio_iso=https://v.test/stable-virtio/v.iso; windows.xbox.drivers.virtio_win.upstream="),
            ("channel = \"latest\"", "channel = \"v2\"", "build.converter.channel='v2' (expected 'latest')"),
            ("lg_signer =", "lg_sha256 = \"a\", lg_signer =", "pins are forbidden; resolve latest at build time): windows.xbox.resolve.lg_sha256"),
            ("source = {", "source = {build = \"26100.1\", ", "windows.xbox.source.build='26100.1'"),
            ("latest-qemu-ga/", "archive-qemu-ga/qemu-ga-win-110.2.3-2.el10/", "windows.xbox.guest_tools.qemu_ga.upstream="),
            ("lg_signer =", "winfsp_version = \"2.1\", lg_signer =", "windows.xbox.resolve.winfsp_version"),
            ("uupdump_api = \"u\", ", "", "missing resolver inputs: uupdump_api ("),
            ("repo = \"o/c\"", "repo = \"o/c\", channel = \"v2.0.7\"", "cursor.channel='v2.0.7' (expected 'latest')"),
            ("C-Windows.zip", "C-2.0.7-Windows.zip", "cursor.asset='C-2.0.7-Windows.zip' (an asset name"),
            (", repo = \"o/c\"", "", "missing resolver inputs: cursor_repo ("),
        ] {
            let got = load(change, to).unwrap_err();
            assert!(got.contains(why), "{got}");
        }
    }

    /// The version pins in a [windows.xbox] table and in pipeline files, as (rule, place). A line with the marker
    /// `pin-gate:allow` is skipped: the gates' own deny lists.
    fn pins(xbox: &Value, files: &[(String, String)]) -> Vec<(String, String)> {
        const CHANNELS: &str =
            "latest stable evergreen dev beta releasepreview retail canary current detect";
        let rules = [
            ("stable-virtio", r"(?i)stable-virtio"),
            (
                "virtio-version",
                r"(?i)archive-virtio/|virtio-win-0\.1\.\d+|qemu-ga-win-\d+\.\d+",
            ),
            ("uup-build", r"(?<![\d.])2\d{4}\.\d{1,5}(?![\d.])"),
            (
                "uup-build",
                r#"(?i)(?:\b(?:uup_?build|UupBuild|BuildNumber)\b|-Build\b)\s*[:=]?\s*['"]?\d{5}\b"#,
            ),
            (
                "looking-glass",
                r"(?i)looking-glass\.io/artifact/(?!stable\b|bleeding\b)[\w.\-]+|looking-glass-(host|idd)-?(setup)?-?B\d+",
            ),
            (
                "commit",
                r"(?i)\b(commit|checkout|rev|revision|ref)\b\W{0,6}[0-9a-f]{40}\b",
            ),
            ("release-url", r"/releases/download/v?\d[\w.\-]*/"),
            (
                "version-literal",
                r#"(?i)\b[\w\-]*version\b['"]?\s*[:=]\s*['"]v?\d+(\.\d+){1,3}['"]"#,
            ),
        ];
        let rules = rules.map(|(id, form)| (id, fancy_regex::Regex::new(form).unwrap()));
        let build_key = Regex::new("(?i)(?:^|_)(?:uup_?)?build$").unwrap();
        let pin_key = Regex::new(
            "(?i)(?:^|_)(version|build|commit|rev|revision|tag|sha256|sha|checksum|digest)$",
        )
        .unwrap();
        let mut found = Vec::new();
        // List rows go by the key of their list.
        let mut todo = vec![("windows.xbox".to_owned(), "", xbox)];
        while let Some((path, key, node)) = todo.pop() {
            let rows = node.as_dict().into_iter().flat_map(|rows| rows.items());
            todo.extend(rows.map(|(key, row)| (format!("{path}.{key}"), key.as_str(), row)));
            todo.extend(
                node.rows()
                    .iter()
                    .map(|row| (format!("{path}[]"), key, row)),
            );
            if node.as_dict().is_some() || node.as_list().is_some() {
                continue;
            }
            let value = node.to_string().trim().to_lowercase();
            let floats = value.is_empty() || CHANNELS.split(' ').any(|channel| channel == value);
            if pin_key.is_match(key) && !matches!(node, Value::Bool(_)) && !floats {
                found.push(("ssot".to_owned(), path.clone()));
            }
            for (id, rule) in &rules {
                // A build number is a pin only where it selects the build, not in an "available from" note.
                let applies =
                    *id != "version-literal" && (*id != "uup-build" || build_key.is_match(key));
                if applies && rule.is_match(node.text()).unwrap() {
                    found.push((format!("ssot-{id}"), path.clone()));
                }
            }
        }
        for (name, text) in files {
            for (n, line) in text
                .lines()
                .enumerate()
                .filter(|row| !row.1.contains("pin-gate:allow"))
            {
                let hits = rules.iter().filter(|rule| rule.1.is_match(line).unwrap());
                found.extend(hits.map(|rule| (rule.0.to_owned(), format!("{name}:{}", n + 1))));
            }
        }
        found
    }

    #[test]
    fn settings_and_pipeline_files_pin_no_version() {
        let ids = |toml: &str, line: &str| {
            let tree = toml.parse::<toml::Table>().unwrap();
            let found = pins(
                &toml::Value::Table(tree).into(),
                &[("f".into(), line.into())],
            );
            found.into_iter().map(|pin| pin.0).collect::<Vec<_>>()
        };
        const DRIVERS: &str = "https://fedorapeople.org/groups/virt/virtio-win/direct-downloads";
        let commit = "0123456789abcdef0123456789abcdef01234567";
        for (toml, line) in [
            ("source = {channel = 'dev', build = 'latest'}", "$build = $Spec.source.build   # resolved at build time"),
            (&format!("drivers.virtio_win = {{upstream = '{DRIVERS}/latest-virtio/virtio-win.iso', channel = 'latest'}}"), &format!("Resolve -Channel 'latest' -Feed '{DRIVERS}/latest-virtio/'")),
            ("guest_tools.looking_glass_host.channel = 'stable'", "Write-Host \"host 10.0.2.15 build $($Manifest.windows.build)\""),
            ("x_1 = {id = 1, builds = '26300.8553+'}", "$u = 'stable-virtio'   # pin-gate:allow (a deny-list pattern)"),
        ] {
            assert_eq!(ids(toml, line), [""; 0], "{toml} {line}");
        }
        for (toml, want) in [
            (
                format!("drivers.virtio_win.upstream = '{DRIVERS}/stable-virtio/virtio-win.iso'"),
                &["ssot-stable-virtio"][..],
            ),
            (
                "source.build = '29683.1000'".into(),
                &["ssot", "ssot-uup-build"],
            ),
            ("guest_tools.qemu_ga.version = '105.0.2'".into(), &["ssot"]),
            (
                format!("drivers.looking_glass_idd.commit = '{commit}'"),
                &["ssot"],
            ),
        ] {
            assert_eq!(ids(&toml, ""), want, "{toml}");
        }
        for (want, line) in [
            ("stable-virtio", &*format!("$u = '{DRIVERS}/stable-virtio/virtio-win.iso'")),
            ("virtio-version", &format!("$u = '{DRIVERS}/archive-virtio/virtio-win-0.1.285-1/virtio-win.iso'")),
            ("uup-build", "$UupBuild = '29683.1000'"),
            ("uup-build", r"& .\mios-uup-fetch.ps1 -Build 29683"),
            ("looking-glass", "$lg = 'https://looking-glass.io/artifact/B7/host'"),
            ("commit", &format!("git checkout {commit}")),
            ("release-url", "$w = 'https://github.com/winfsp/winfsp/releases/download/v2.1/winfsp-2.1.25156.msi'"),
            ("version-literal", "$qemuGaVersion = \"105.0.2\""),
        ] {
            assert!(ids("", line).iter().any(|id| id == want), "{line}");
        }

        let mut files = vec![repo().join("automation/21-virt.sh")];
        for dir in ["build", "xbox"] {
            let rows = std::fs::read_dir(repo().join("usr/share/mios/windows").join(dir)).unwrap();
            files.extend(
                rows.map(|row| row.unwrap().path())
                    .filter(|path| path.is_file()),
            );
        }
        let files: Vec<_> = files
            .iter()
            .map(|path| {
                let text = String::from_utf8_lossy(&std::fs::read(path).unwrap()).into_owned();
                (path.display().to_string(), text)
            })
            .collect();
        assert!(files.len() > 2);
        assert_eq!(pins(&live().0["windows"]["xbox"], &files), []);
    }
}
