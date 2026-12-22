// AI-hint: Renders [registry] mirrors and pull retries from mios.toml into /etc/containers, and wraps image pulls and registry probes with bounded rate-limit recovery.
// AI-related: usr/lib/systemd/system/mios-registry-config.service, usr/share/doc/mios/manual/system.md
//! render  writes the drop-ins atomically, or removes the mirror one when no mirror is configured.
//! pull    bounded `podman pull` with the [registry].on_rate_limit policy. Quadlet pulls do not pass
//!         through it: they get their retries from the rendered containers.conf.d drop-in.
//! probe   tries registry URLs in order with bounded backoff on rate limits and transport errors.
//! check   exits 0 (the unit's presence probe).
use crate::support::{self, Json};
use regex::Regex;
use std::{
    env, fs,
    io::Write,
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-registry-config", main)];

const MAX_RETRIES: i64 = 10;
const MAX_BACKOFF_SECONDS: f64 = 60.0;

/// The message for stderr and the exit status.
type Failure = (String, i32);

fn fail<T>(message: impl Into<String>) -> Result<T, Failure> {
    Err((message.into(), 1))
}

fn matches(pattern: &str, text: &str) -> bool {
    Regex::new(pattern).is_ok_and(|re| re.is_match(text))
}

fn rate_limited(text: &str) -> bool {
    matches("(?i)toomanyrequests|429|rate limit", text)
}

/// Run `program` (a command with its leading arguments) and collect its output.
fn output(program: &str, args: &[&str]) -> Result<Output, Failure> {
    let mut words = program.split_whitespace().chain(args.iter().copied());
    Command::new(words.next().unwrap_or_default())
        .args(words)
        .stdin(Stdio::inherit())
        .output()
        .map_err(|error| (format!("cannot run {program:?}: {error}"), 1))
}

/// Where [registry] values come from: the $MIOS_TOML_GET command when set, else the merged mios.toml.
enum Source {
    Getter(String),
    Merged(Option<toml::Value>),
}

impl Source {
    fn open() -> Self {
        if let Ok(getter) = env::var("MIOS_TOML_GET") {
            return Source::Getter(getter);
        }
        // An operator who may not read a secrets layer still gets every other value.
        let merged = mios_resolver::resolve_merged(None, false).or_else(|strict| {
            mios_resolver::resolve_merged_readable(None, false)
                .map(|(merged, _)| merged)
                .map_err(|_| strict)
        });
        Source::Merged(
            merged
                .inspect_err(|error| {
                    eprintln!("[mios-registry-config] using defaults, mios.toml: {error}")
                })
                .ok(),
        )
    }

    fn text(&self, key: &str, default: &str) -> Result<String, Failure> {
        let value = match self {
            Source::Getter(getter) => {
                let done = output(getter, &["registry", key, default])?;
                String::from_utf8_lossy(&done.stdout).into_owned()
            }
            Source::Merged(merged) => {
                match merged.as_ref().and_then(|m| m.get("registry")?.get(key)) {
                    Some(toml::Value::String(text)) => text.clone(),
                    Some(value) => serde_json::to_string(value).unwrap_or_default(),
                    None => String::new(),
                }
            }
        };
        let value = value.trim();
        Ok(if value.is_empty() { default } else { value }.to_owned())
    }

    fn json(&self, key: &str, default: Json) -> Result<Json, Failure> {
        let text = self.text(key, &default.dumps(false, true))?;
        Ok(Json::parse(&text).unwrap_or(default))
    }
}

/// The validated pull settings.
struct Settings {
    retries: i32,
    delay: String,
    policy: String,
    auth: String,
}

impl Settings {
    fn read(source: &Source) -> Result<Self, Failure> {
        let raw = source.json("retries", Json::Int(3))?;
        let retries = match raw {
            Json::Int(count) => count,
            Json::Float(count) => count as i64,
            Json::Bool(on) => on.into(),
            _ => {
                return fail(format!(
                    "[registry].retries must be an integer 0..{MAX_RETRIES} (bounded): {}",
                    raw.dumps(false, true)
                ))
            }
        };
        if !(0..=MAX_RETRIES).contains(&retries) {
            return fail(format!(
                "[registry].retries must be 0..{MAX_RETRIES} (bounded): {retries}"
            ));
        }
        let delay = source.text("retry_delay", "10s")?;
        if !matches("^[0-9]+[smh]?$", &delay) {
            return fail(format!(
                "[registry].retry_delay must look like 10s: {delay}"
            ));
        }
        let policy = source.text("on_rate_limit", "use-local")?;
        if !["use-local", "fail"].contains(&policy.as_str()) {
            return fail(format!(
                "[registry].on_rate_limit must be one of use-local, fail: {policy:?}"
            ));
        }
        // A set but blank MIOS_REGISTRY_AUTH_FILE hides REGISTRY_AUTH_FILE and means [registry].auth_file.
        let named = env::var("MIOS_REGISTRY_AUTH_FILE").or_else(|_| env::var("REGISTRY_AUTH_FILE"));
        let auth = match named.as_deref().map(str::trim) {
            Ok(path) if !path.is_empty() => path.to_owned(),
            _ => source.text("auth_file", "")?,
        };
        let clean = auth.starts_with('/')
            && !auth.contains(['\r', '\n', '\0'])
            && !auth.split('/').any(|part| part == "..");
        if !auth.is_empty() && !clean {
            return fail(format!("[registry].auth_file must be a clean absolute path without newlines or traversal: {auth:?}"));
        }
        Ok(Settings {
            retries: retries as i32,
            delay,
            policy,
            auth,
        })
    }

    fn delay_seconds(&self) -> f64 {
        let digits = self.delay.trim_end_matches(['s', 'm', 'h']);
        let unit = match self.delay.as_bytes().last() {
            Some(b'm') => 60.0,
            Some(b'h') => 3600.0,
            _ => 1.0,
        };
        digits.parse().unwrap_or(0.0) * unit
    }
}

#[derive(Debug, PartialEq)]
struct Mirror {
    location: String,
    mirror: String,
    insecure: bool,
}

fn mirror(entry: &Json) -> Result<Mirror, Failure> {
    if !matches!(entry, Json::Dict(_)) {
        return fail("[registry].mirrors entry must be a table");
    }
    let host = |key| {
        let text = entry.get(key).and_then(Json::as_str).unwrap_or_default();
        text.trim().to_owned()
    };
    let (location, mirror) = (host("location"), host("mirror"));
    if location.contains('@') || mirror.contains('@') {
        return fail("[registry].mirrors entry must not embed credentials ('@')");
    }
    let valid = |text: &str| matches("^[A-Za-z0-9.:_/-]+$", text);
    if !valid(&location) || !valid(&mirror) {
        return fail(format!(
            "[registry].mirrors entry has an invalid location/mirror: {location:?}, {mirror:?}"
        ));
    }
    let insecure = match entry.get("insecure") {
        None | Some(Json::Null | Json::Bool(false) | Json::Int(0)) => false,
        Some(Json::Float(number)) => *number != 0.0,
        Some(Json::Str(text)) => !text.is_empty(),
        Some(Json::List(rows)) => !rows.is_empty(),
        Some(Json::Dict(rows)) => !rows.is_empty(),
        Some(_) => true,
    };
    Ok(Mirror {
        location,
        mirror,
        insecure,
    })
}

/// The install-time environment mirrors of docker.io, then the configured ones, without repeats.
fn mirrors(source: &Source) -> Result<Vec<Mirror>, Failure> {
    let insecure = env::var("MIOS_REGISTRY_MIRROR_INSECURE").unwrap_or_default();
    let insecure = ["1", "true", "yes"].contains(&insecure.trim().to_lowercase().as_str());
    let mut entries: Vec<Json> = env::var("MIOS_REGISTRY_MIRROR")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .map(|host| {
            Json::Dict(vec![
                ("location".into(), Json::Str("docker.io".into())),
                ("mirror".into(), Json::Str(host.into())),
                ("insecure".into(), Json::Bool(insecure)),
            ])
        })
        .collect();
    if let Json::List(configured) = source.json("mirrors", Json::List(Vec::new()))? {
        entries.extend(configured);
    }
    let mut kept: Vec<Mirror> = Vec::new();
    for entry in &entries {
        let new = mirror(entry)?;
        if !kept
            .iter()
            .any(|old| (&old.location, &old.mirror) == (&new.location, &new.mirror))
        {
            kept.push(new);
        }
    }
    Ok(kept)
}

fn mirror_conf(mirrors: &[Mirror]) -> String {
    let mut text = String::from(
        "# Generated by mios-registry-config from [registry] in mios.toml; do not edit.\n",
    );
    let mut done: Vec<&str> = Vec::new();
    for Mirror { location, .. } in mirrors {
        if done.contains(&location.as_str()) {
            continue;
        }
        done.push(location);
        text += &format!("\n[[registry]]\nprefix = \"{location}\"\nlocation = \"{location}\"\n");
        for row in mirrors.iter().filter(|row| row.location == *location) {
            text += &format!(
                "\n[[registry.mirror]]\nlocation = \"{}\"\ninsecure = {}\n",
                row.mirror, row.insecure
            );
        }
    }
    text
}

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut file = tempfile::Builder::new()
        .prefix(".mios-registry-")
        .tempfile_in(dir)?;
    file.write_all(text.as_bytes())?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o644))?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn render(source: &Source) -> Result<i32, Failure> {
    if source.json("enable", Json::Bool(true))? == Json::Bool(false) {
        println!("[mios-registry-config] disabled");
        return Ok(0);
    }
    let mirrors = mirrors(source)?;
    let Settings { retries, delay, .. } = Settings::read(source)?;
    let etc = env::var_os("MIOS_CONTAINERS_ETC").unwrap_or_else(|| "/etc/containers".into());
    let etc = PathBuf::from(etc);
    let path = etc.join("registries.conf.d/50-mios-mirror.conf");
    ["registries.conf.d", "containers.conf.d"]
        .iter()
        .try_for_each(|dir| fs::create_dir_all(etc.join(dir)))
        .and_then(|()| {
            if !mirrors.is_empty() {
                return write_atomic(&path, &mirror_conf(&mirrors));
            }
            match fs::remove_file(&path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            }
        })
        .and_then(|()| {
            write_atomic(
                &etc.join("containers.conf.d/50-mios-pull-retry.conf"),
                &format!("# Generated by mios-registry-config from [registry]; do not edit.\n[engine]\nretry = {retries}\nretry_delay = \"{delay}\"\n"),
            )
        })
        .map_err(|error| (format!("cannot write under {}: {error}", etc.display()), 1))?;
    println!(
        "[mios-registry-config] rendered {} mirror(s), retries={retries}",
        mirrors.len()
    );
    Ok(0)
}

fn pull(source: &Source, image: &str) -> Result<i32, Failure> {
    let set = Settings::read(source)?;
    let podman = env::var("MIOS_PODMAN").unwrap_or_else(|_| "podman".into());
    let retries = set.retries.to_string();
    let mut args = vec!["pull", "--retry", &retries, "--retry-delay", &set.delay];
    if !set.auth.is_empty() {
        args.extend(["--authfile", &set.auth]);
    }
    args.push(image);
    let done = output(&podman, &args)?;
    if done.status.success() {
        return Ok(0);
    }
    let said = String::from_utf8_lossy(&[done.stderr, done.stdout].concat()).into_owned();
    if !rate_limited(&said) {
        eprint!("{said}");
        let signal = -done.status.signal().unwrap_or(0);
        return Err((
            format!("pull of {image} failed (not a rate limit)"),
            done.status.code().unwrap_or(signal),
        ));
    }
    let have = output(&podman, &["image", "exists", image])?
        .status
        .success();
    if set.policy == "use-local" && have {
        eprintln!("[mios-registry-config] rate limited pulling {image} after {retries} retries; using local copy");
        return Ok(0);
    }
    Err((
        format!(
            "RATE-LIMITED pulling {image} after {retries} retries (policy={}, local copy={}); configure [registry].mirrors or auth_file",
            set.policy,
            if have { "yes" } else { "no" }
        ),
        75,
    ))
}

#[derive(Debug, Default, PartialEq)]
struct Probe {
    /// The first URL that answered with a 2xx status.
    ok: Option<String>,
    rate_limited: bool,
    attempts: u32,
    error: String,
}

/// GET each URL until one answers 2xx; a rate limit or transport error is retried, any other status moves on.
fn probe_urls(
    urls: &[String],
    retries: i32,
    base_delay: f64,
    mut sleep: impl FnMut(f64),
) -> Result<Probe, Failure> {
    let mut result = Probe::default();
    for url in urls {
        for attempt in 0..=retries {
            result.attempts += 1;
            if !matches(r"(?i)^https?://[^/?#@\s]+([/?#]\S*)?$", url) {
                result.error = "a probe URL must be http(s) without credentials or spaces".into();
                break;
            }
            // The transfer stops at --max-filesize; the status is still reported.
            let done = output(
                "curl -q -sS -g -L --max-redirs 10 --proto =http,https --max-time 5 --max-filesize 1048576",
                &["-w", "\n%{http_code}\n%header{retry-after}", "--url", url],
            )?;
            let text = String::from_utf8_lossy(&done.stdout);
            let mut parts = text.rsplitn(3, '\n');
            let retry_after = parts.next().unwrap_or_default().trim();
            let status: u16 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            let body = parts.next().unwrap_or_default();
            let mut wait = None;
            match status {
                200..=299 => {
                    result.ok = Some(url.clone());
                    return Ok(result);
                }
                0 => {
                    let why = String::from_utf8_lossy(&done.stderr);
                    result.error = format!("{url}: {}", why.trim());
                }
                _ => {
                    let shown: String = body.trim().chars().take(120).collect();
                    result.error = format!("HTTP {status} from {url} ({shown})");
                    if status != 429 && !rate_limited(body) {
                        break;
                    }
                    result.rate_limited = true;
                    if matches("^[0-9]+$", retry_after) {
                        wait = retry_after.parse().ok();
                    }
                }
            }
            if attempt < retries {
                let wait: f64 = wait.unwrap_or(base_delay * 2f64.powi(attempt));
                sleep(wait.min(MAX_BACKOFF_SECONDS));
            }
        }
    }
    Ok(result)
}

fn probe(source: &Source, urls: &[String]) -> Result<i32, Failure> {
    let set = Settings::read(source)?;
    let found = probe_urls(urls, set.retries, set.delay_seconds(), |seconds| {
        std::thread::sleep(Duration::from_secs_f64(seconds))
    })?;
    let (attempts, error) = (found.attempts, found.error);
    if let Some(url) = found.ok {
        println!("[mios-registry-config] probe OK {url} (attempts={attempts})");
        return Ok(0);
    }
    if found.rate_limited {
        let (retries, policy) = (set.retries, set.policy);
        return Err((
            format!("RATE-LIMITED probing registry after {attempts} attempts (retries={retries}, policy={policy}): {error}"),
            75,
        ));
    }
    fail(format!(
        "registry probe failed after {attempts} attempts: {error}"
    ))
}

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match words.as_slice() {
        ["check", ..] => Ok(0),
        ["render", ..] => render(&Source::open()),
        ["pull", image] => pull(&Source::open(), image),
        ["probe", _, ..] => probe(&Source::open(), &args[1..]),
        _ => Err((
            "usage: mios-registry-config render | check | pull IMAGE | probe URL [MIRROR_URL...]"
                .into(),
            2,
        )),
    };
    result.unwrap_or_else(|(message, code)| {
        eprintln!("[mios-registry-config] ERROR: {message}");
        code
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(toml: &str) -> Source {
        Source::Merged(Some(toml.parse().unwrap()))
    }

    #[test]
    fn mirrors_are_grouped_by_registry_and_deduplicated() {
        let rows = mirrors(&source(
            r#"[registry]
            mirrors = [{location="docker.io", mirror="m.x/hub"}, {location="quay.io", mirror="q.x", insecure=true},
                       {location="docker.io", mirror="m2.x"}, {location="docker.io", mirror="m.x/hub"}]"#,
        ))
        .unwrap();
        assert_eq!(
            mirror_conf(&rows),
            "# Generated by mios-registry-config from [registry] in mios.toml; do not edit.\n\
             \n[[registry]]\nprefix = \"docker.io\"\nlocation = \"docker.io\"\n\
             \n[[registry.mirror]]\nlocation = \"m.x/hub\"\ninsecure = false\n\
             \n[[registry.mirror]]\nlocation = \"m2.x\"\ninsecure = false\n\
             \n[[registry]]\nprefix = \"quay.io\"\nlocation = \"quay.io\"\n\
             \n[[registry.mirror]]\nlocation = \"q.x\"\ninsecure = true\n"
        );
    }

    #[test]
    fn unsafe_settings_are_refused_without_echoing_credentials() {
        let refused = mirrors(&source(
            r#"registry.mirrors = [{location="docker.io", mirror="u:secret@h"}]"#,
        ))
        .unwrap_err()
        .0;
        assert!(refused.contains("credentials") && !refused.contains("secret"));
        assert!(mirrors(&source(
            r#"registry.mirrors = [{location="docker.io", mirror='h"x'}]"#
        ))
        .is_err());
        for bad in [
            "retries = 99",
            "retries = -1",
            "retries = [1]",
            "retry_delay = '10x'",
            "on_rate_limit = 'maybe'",
            "auth_file = 'auth.json'",
            "auth_file = '/etc/../root/auth.json'",
        ] {
            assert!(
                Settings::read(&source(&format!("[registry]\n{bad}"))).is_err(),
                "{bad}"
            );
        }
        for (value, insecure) in [("[]", false), ("0.0", false), ("1", true)] {
            let toml =
                format!("registry.mirrors = [{{location='a', mirror='b', insecure={value}}}]");
            assert_eq!(mirrors(&source(&toml)).unwrap()[0].insecure, insecure);
        }
        let set = Settings::read(&source("[registry]\nretries = 2\nretry_delay = '2m'")).unwrap();
        assert_eq!((set.retries, set.delay_seconds()), (2, 120.0));
    }

    #[test]
    fn probe_honours_retry_after_then_fails_over() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let worker = std::thread::spawn(move || {
            for request in server.incoming_requests().take(10) {
                let (status, header) = match request.url() {
                    "/limited" => (429, "Retry-After: 9999"),
                    "/plain" => (403, "X-A: b"),
                    _ => (200, "X-A: b"),
                };
                let reply = tiny_http::Response::from_string("Rate Limit")
                    .with_status_code(status)
                    .with_header(header.parse::<tiny_http::Header>().unwrap());
                request.respond(reply).unwrap();
            }
        });
        let mut waits = Vec::new();
        let urls = ["/limited", "/plain", "/ok"].map(|path| base.clone() + path);
        let found = probe_urls(&urls, 2, 1.0, |s| waits.push(s)).unwrap();
        assert_eq!((found.ok, found.attempts), (Some(urls[2].clone()), 7));
        assert_eq!(waits, [60.0, 60.0, 1.0, 2.0]);

        waits.clear();
        let found = probe_urls(&urls[..1], 2, 1.0, |s| waits.push(s)).unwrap();
        worker.join().unwrap();
        assert_eq!(
            (found.ok, found.rate_limited, found.attempts),
            (None, true, 3)
        );
        assert_eq!(waits, [60.0, 60.0]);

        let refused = probe_urls(&["http://u:secret@h/".into()], 2, 1.0, |_| {}).unwrap();
        assert!(refused.ok.is_none() && !refused.error.contains("secret"));
    }
}
