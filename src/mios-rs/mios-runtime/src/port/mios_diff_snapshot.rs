// AI-hint: The shutdown hook that writes what /etc/mios and the git tree at / changed, without secrets, to one small file per boot; it never holds up the shutdown.
// AI-related: usr/libexec/mios/mios-diff-snapshot, usr/lib/systemd/system/mios-diff-snapshot.service, src/mios-rs/mios-runtime/src/port/diff_accrual.rs, src/mios-rs/mios-tests/src/units_and_boot/changes_and_git.rs
use crate::support::{which, Outcome};
use regex::Regex;
use std::{
    fmt::Write as _,
    fs,
    io::{Read, Write as _},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub const TOOLS: &[crate::Tool] = &[("mios-diff-snapshot", main)];

/// An empty variable counts as unset.
fn setting(name: &str, default: &str) -> String {
    let set = std::env::var(format!("MIOS_DIFF_SNAPSHOT_{name}"));
    set.ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.into())
}

/// A whole number of at least `least`; anything but digits is the default.
fn count(name: &str, default: u64, least: u64) -> u64 {
    let set = setting(name, "");
    let digits = !set.is_empty() && set.bytes().all(|b| b.is_ascii_digit());
    let set = if digits { set.parse().ok() } else { None };
    set.unwrap_or(default).max(least)
}

fn say(line: &str) {
    eprintln!("mios-diff-snapshot: {line}");
}

/// Whether the name alone says that the file holds secrets.
fn is_secret(rel: &str) -> bool {
    let low = rel.to_lowercase();
    let base = low.rsplit('/').next().unwrap_or_default();
    let inside = [
        "secrets.env",
        ".env.secret",
        ".git-credentials",
        "password",
        "passwd",
        "passphrase",
        "token",
        "secret",
        "credential",
        "session-key",
    ];
    let ends = [
        ".netrc",
        ".key",
        ".pem",
        ".p12",
        ".pfx",
        ".jks",
        "credstore",
    ];
    let starts = [
        "id_rsa",
        "id_ed25519",
        "id_ecdsa",
        "authorized_keys",
        "shadow",
        "gshadow",
        "sudoers",
    ];
    let folders = ["/secrets/", "/.secrets/", "/private/", "/credstore/"];
    inside.iter().any(|part| base.contains(part))
        || ends.iter().any(|part| base.ends_with(part))
        || starts.iter().any(|part| base.starts_with(part))
        || folders.iter().any(|part| low.contains(part))
}

/// Takes secrets out of text, line by line: keys in PEM form, passwords in addresses,
/// Authorization values, and the value of every name that says it is a secret.
struct Redactor {
    begin: Regex,
    end: Regex,
    address: Regex,
    authorization: Regex,
    secret: Regex,
}

impl Redactor {
    fn new() -> Result<Self, regex::Error> {
        Ok(Self {
            begin: Regex::new("-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----")?,
            end: Regex::new("-----END [A-Z0-9 ]*PRIVATE KEY-----")?,
            address: Regex::new(r"[A-Za-z][A-Za-z0-9+.-]*://[^/\s:@]+:[^/\s@]+@")?,
            authorization: Regex::new(r"([Bb]earer|[Bb]asic)\s+[A-Za-z0-9._~+/=-]+")?,
            secret: Regex::new(concat!(
                r#"(?i)^(?:[+-]?\s*(?:export\s+)?["']?[a-z0-9_.-]*"#,
                "(?:password|passwd|passphrase|secret|token|api_?key|private_?key|access_?key|",
                "auth_?key|signing_?key|session_?key|encryption_?key|master_?key|credential|",
                "password_?hash|mios_ai_key)",
                r#"["']?\s*)[:=]\s*."#,
            ))?,
        })
    }

    fn clean(&self, text: &str) -> String {
        let (mut out, mut in_key) = (String::new(), false);
        for line in text.lines() {
            if self.begin.is_match(line) {
                in_key = true;
                out += "[REDACTED-PRIVATE-KEY]\n";
            } else if in_key {
                in_key = !self.end.is_match(line);
            } else {
                let line = self.address.replace_all(line, "REDACTED_URL_CRED@");
                let line = self.authorization.replace_all(&line, "[REDACTED-AUTH]");
                match line
                    .find([':', '='])
                    .filter(|_| self.secret.is_match(&line))
                {
                    Some(at) => {
                        let sign = if line[at..].starts_with('=') {
                            "="
                        } else {
                            ": "
                        };
                        out += &line[..at];
                        out += sign;
                        out += "[REDACTED]";
                    }
                    None => out += &line,
                }
                out.push('\n');
            }
        }
        out
    }
}

/// The regular files at most four folders deep, sorted. Links are left out.
fn files(dir: &Path) -> Vec<PathBuf> {
    let (mut found, mut pending) = (Vec::new(), vec![(dir.to_owned(), 1)]);
    while let Some((dir, depth)) = pending.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_file() => found.push(entry.path()),
                Ok(kind) if kind.is_dir() && depth < 4 => pending.push((entry.path(), depth + 1)),
                _ => {}
            }
        }
    }
    found.sort_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
    found
}

/// What the command printed when it succeeded in time.
fn output(limit: u64, program: &str, args: &[&str]) -> Option<String> {
    let done = Command::new("timeout")
        .args([&limit.to_string(), program])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&done.stdout).into_owned();
    done.status.success().then_some(text)
}

fn settings_part(out: &mut String, dir: &str, vendor: &str, hide: &Redactor) -> Outcome<()> {
    *out += "\n[etc-config-inventory]\n";
    let root = Path::new(dir);
    if !root.is_dir() {
        writeln!(out, "status=missing path={dir}")?;
        return Ok(());
    }
    if fs::read_dir(root).is_err() {
        writeln!(out, "status=unreadable path={dir}")?;
        say(&format!(
            "warning: etc source unreadable ({dir}); continuing fail-open"
        ));
        return Ok(());
    }
    let files = files(root);
    if files.is_empty() {
        writeln!(out, "status=empty path={dir}")?;
        return Ok(());
    }
    let mut parts = String::from("\n[etc-config-diffs]\n");
    for path in &files {
        let rel = path.strip_prefix(root)?.to_string_lossy();
        if is_secret(&rel) {
            writeln!(out, "  {rel} [REDACTED-SECRET-FILE]")?;
            writeln!(parts, "--- [REDACTED-SECRET-FILE: {rel}] ---")?;
            continue;
        }
        let Ok(file) = fs::File::open(path) else {
            writeln!(out, "  {rel} [UNREADABLE]")?;
            writeln!(parts, "--- [UNREADABLE: {rel}] ---")?;
            say(&format!("warning: skipping unreadable config file {rel}"));
            continue;
        };
        writeln!(out, "  {rel}")?;
        let shipped = Path::new(vendor).join(&*rel);
        if shipped.is_file() && fs::File::open(&shipped).is_ok() && which("diff").is_some() {
            // diff exits 1 when the files differ.
            let found = Command::new("diff")
                .arg("-u")
                .args([&shipped, path])
                .output();
            let found = found.map(|done| done.stdout).unwrap_or_default();
            if !found.is_empty() {
                let found = hide.clean(&String::from_utf8_lossy(&found));
                write!(parts, "--- diff: {rel} ---\n{found}")?;
            }
        } else {
            let mut text = Vec::new();
            writeln!(parts, "--- file: {rel} ---")?;
            match file.take(65536).read_to_end(&mut text) {
                Ok(_) => parts += &hide.clean(&String::from_utf8_lossy(&text)),
                Err(_) => writeln!(parts, "[READ-ERROR: {rel}]")?,
            }
            parts.push('\n');
        }
    }
    *out += &parts;
    Ok(())
}

fn git_part(out: &mut String, root: &str, limit: u64, hide: &Redactor) -> Outcome<()> {
    *out += "\n[git-status]\n";
    if which("git").is_none() {
        *out += "status=git-missing\n";
        return Ok(());
    }
    if !Path::new(root).join(".git").exists() {
        writeln!(out, "status=no-git-repo root={root}")?;
        return Ok(());
    }
    let git = |args: &[&str]| {
        let all = [&["-C", root, "-c", "safe.directory=*"], args].concat();
        output(limit, "git", &all)
    };
    let head = git(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".into());
    writeln!(out, "root={root} head={}", head.trim_end())?;
    let secret = [
        "secrets.env*",
        ".git-credentials*",
        ".netrc*",
        ".key",
        ".pem",
        ".p12",
        ".pfx",
        "password*",
        "passwd*",
        "secret*",
        "token*",
        "credential*",
    ]
    .map(|name| format!(":(exclude)*{name}"));
    let mut args = vec!["diff", "--no-ext-diff", "--", "."];
    args.extend(secret.iter().map(String::as_str));
    for (what, title, args, none) in [
        ("status", "", &["status", "--porcelain=v1"][..], "clean\n"),
        ("diff", "\n[git-diff]\n", &args, "no-unstaged-diff\n"),
    ] {
        *out += title;
        match git(args) {
            Some(text) if text.trim().is_empty() => *out += none,
            Some(text) => *out += &hide.clean(&text),
            None => {
                writeln!(out, "status=git-{what}-failed")?;
                say(&format!(
                    "warning: git {what} failed in {root}; continuing fail-open"
                ));
            }
        }
    }
    Ok(())
}

fn kernel(name: &str) -> String {
    let text = fs::read_to_string(format!("/proc/sys/kernel/{name}"));
    text.map_or("unknown".into(), |text| text.trim().to_owned())
}

/// Everything the snapshot holds, before it is cut to size.
fn body(keep: u64, size: u64, limit: u64) -> Outcome<String> {
    let hide = Redactor::new()?;
    let etc = setting("ETC_DIR", "/etc/mios");
    let git = setting("GIT_ROOT", "/");
    let mut out = format!(
        "schema=mios-boot-diff-v1\ntimestamp_utc={}\nhostname={}\nkernel={}\nboot_id={}\n\
         etc_dir={etc}\ngit_root={git}\nmax_bytes={size}\nkeep={keep}\n",
        chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ"),
        kernel("hostname"),
        kernel("osrelease"),
        kernel("random/boot_id"),
    );
    let vendor = setting("VENDOR_ETC_DIR", "/usr/share/mios");
    settings_part(&mut out, &etc, &vendor, &hide)?;
    git_part(&mut out, &git, limit, &hide)?;
    if setting("SKIP_SYSTEM", "0") != "1" && which("bootc").is_some() {
        out += "\n[bootc-status]\n";
        match output(limit, "bootc", &["status", "--format=humanreadable"]) {
            Some(text) => {
                let text: Vec<_> = text.lines().take(40).collect();
                out += &hide.clean(&text.join("\n"));
            }
            None => out += "status=unavailable\n",
        }
    }
    Ok(out)
}

/// At most `size` bytes of it, with a note at the cut.
fn cut(mut body: Vec<u8>, size: u64) -> Vec<u8> {
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    if body.len() > size {
        let note = format!("\n[TRUNCATED: exceeded MAX_BYTES={size}]\n");
        body.truncate(size.saturating_sub(note.len()));
        body.extend(note.bytes());
    }
    body
}

/// Removes all but the newest; the names sort by time.
fn prune(dir: &Path, keep: u64) {
    let mut old: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("boot-diff-")
                && name.ends_with(".txt")
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
        .map(|entry| entry.path())
        .collect();
    old.sort();
    let spare = old
        .len()
        .saturating_sub(keep.try_into().unwrap_or(usize::MAX));
    for path in &old[..spare] {
        let _ = fs::remove_file(path);
    }
}

fn snapshot() -> Outcome<()> {
    let on = setting("ENABLE", "true");
    if ["0", "false", "no", "off"].contains(&&*on.to_lowercase()) {
        say(&format!("disabled (MIOS_DIFF_SNAPSHOT_ENABLE={on})"));
        return Ok(());
    }
    let keep = count("KEEP", 10, 1);
    let size = count("MAX_BYTES", 1_048_576, 1024);
    let limit = count("TIMEOUT", 15, 1);
    let dir = PathBuf::from(setting("DIR", "/var/lib/mios/snapshots/boot-diffs"));
    let lost = |what: &str, error: &dyn std::fmt::Display| {
        format!("cannot {what} {}: {error}", dir.display())
    };
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|e| lost("create", &e))?;
    // Only its owner can read a temporary file, and it is gone when a step below fails.
    let mut file = tempfile::Builder::new()
        .prefix(".boot-diff-")
        .tempfile_in(&dir)
        .map_err(|e| lost("write in", &e))?;
    // Not before that: it would give back the right to write that someone took away.
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    let stamp = match setting("STAMP", "") {
        none if none.is_empty() => {
            let now = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
            format!("{now}-{}", std::process::id())
        }
        set => set.replace(
            |c: char| !(c.is_ascii_alphanumeric() || "._-".contains(c)),
            "_",
        ),
    };
    let body = cut(body(keep, size, limit)?.into_bytes(), size);
    file.write_all(&body).map_err(|e| lost("write in", &e))?;
    let target = dir.join(format!("boot-diff-{stamp}.txt"));
    file.persist(&target).map_err(|e| lost("write in", &e))?;
    prune(&dir, keep);
    say(&format!("wrote {}", target.display()));
    Ok(())
}

fn main(_: &[String]) -> i32 {
    if let Err(error) = snapshot() {
        say(&format!("warning: {error}; failing open"));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_secret_files() {
        for (rel, secret) in [
            ("profile.toml", false),
            ("keys.txt", false),
            ("a/secrets.env.bak", true),
            ("ID_RSA.pub", true),
            ("host.netrc", true),
            ("shadow-", true),
            ("unshadow", false),
            ("a/private/x", true),
            ("private/x", false),
            ("my-token.txt", true),
        ] {
            assert_eq!(is_secret(rel), secret, "{rel}");
        }
    }

    #[test]
    fn secrets_leave_the_text_and_the_rest_stays() {
        let hide = Redactor::new().unwrap();
        for (text, clean) in [
            ("mode = new", "mode = new\n"),
            ("+Api_Key :  x y", "+Api_Key : [REDACTED]\n"),
            (
                " export DB_PASSWORD=a=b",
                " export DB_PASSWORD=[REDACTED]\n",
            ),
            (
                "\"client_secret\": \"x\",",
                "\"client_secret\": [REDACTED]\n",
            ),
            ("-password_hash: $6$x", "-password_hash: [REDACTED]\n"),
            ("TOKEN=", "TOKEN=\n"),
            ("note: the token=x", "note: the token=x\n"),
            (
                "Authorization: Basic eHg=",
                "Authorization: [REDACTED-AUTH]\n",
            ),
            ("url=redis://u:pw@h/0", "url=REDACTED_URL_CRED@h/0\n"),
            (
                "a\n-----BEGIN EC PRIVATE KEY-----\nx\n-----END EC PRIVATE KEY-----\nb",
                "a\n[REDACTED-PRIVATE-KEY]\nb\n",
            ),
        ] {
            assert_eq!(hide.clean(text), clean, "{text}");
        }
    }
}
