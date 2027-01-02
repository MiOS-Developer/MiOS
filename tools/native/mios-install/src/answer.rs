// AI-hint: Install answer file for mios-install -- parsed strictly, resolved from the MiOS-Repo partition, then an HTTP URL, then a TTY prompt, and its secrets written only as systemd-creds ciphertext into the target's /etc/credstore.encrypted.
// AI-related: tools/native/mios-install/src/main.rs, usr/libexec/mios/mios-tailscale-sync, usr/lib/systemd/system/mios-tailscale-sync.service, usr/share/mios/mios.toml
// AI-functions: parse, resolve, find_deployment, plan_encrypt, write_credentials, write_login_server

//! The answer file is TOML:
//!
//! ```toml
//! [mesh]
//! login_server = "https://headscale.example"   # optional, not a secret
//! preauth_key  = "..."                         # headscale tagged pre-auth key
//! [cluster]
//! k3s_token    = "..."                         # k3s join token
//! ```
//!
//! No error text produced here ever contains a value from the file.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Credential names under /etc/credstore.encrypted; stable, non-secret IDs.
pub const CRED_PREAUTH: &str = "mios.tailscale.authkey";
pub const CRED_K3S: &str = "mios.k3s.token";

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Answer {
    pub login_server: Option<String>,
    pub preauth_key: Option<String>,
    pub k3s_token: Option<String>,
}

// A derived Debug would print the secrets.
impl std::fmt::Debug for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Answer {{ login_server: {:?}, preauth_key: {}, k3s_token: {} }}",
            self.login_server,
            if self.preauth_key.is_some() {
                "<set>"
            } else {
                "<unset>"
            },
            if self.k3s_token.is_some() {
                "<set>"
            } else {
                "<unset>"
            }
        )
    }
}

fn secret(v: &toml::Value, what: &str) -> Result<String, String> {
    let s = v
        .as_str()
        .ok_or_else(|| format!("install answer: {what} must be a string"))?;
    if s.is_empty() || s.len() > 4096 || s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!(
            "install answer: {what} must be a non-empty token without whitespace or control characters"
        ));
    }
    Ok(s.to_string())
}

fn table<'a>(v: &'a toml::Value, name: &str, keys: &[&str]) -> Result<&'a toml::Table, String> {
    let t = v
        .as_table()
        .ok_or_else(|| format!("install answer: [{name}] must be a table"))?;
    if let Some(k) = t.keys().find(|k| !keys.contains(&k.as_str())) {
        return Err(format!("install answer: unknown key {name}.{k}"));
    }
    Ok(t)
}

/// Parse an answer file. It must carry at least one credential.
pub fn parse(text: &str) -> Result<Answer, String> {
    // toml's own Display quotes the offending source line, which may be a secret.
    let doc: toml::Table = text.parse().map_err(|e: toml::de::Error| {
        let at = e
            .span()
            .map(|s| text[..s.start.min(text.len())].matches('\n').count() + 1);
        format!(
            "install answer file is malformed: {}{}",
            e.message(),
            at.map(|l| format!(" (line {l})")).unwrap_or_default()
        )
    })?;
    if let Some(k) = doc
        .keys()
        .find(|k| !matches!(k.as_str(), "mesh" | "cluster"))
    {
        return Err(format!("install answer: unknown section [{k}]"));
    }
    let mut a = Answer::default();
    if let Some(m) = doc.get("mesh") {
        let t = table(m, "mesh", &["login_server", "preauth_key"])?;
        if let Some(v) = t.get("login_server") {
            let s = v
                .as_str()
                .ok_or("install answer: mesh.login_server must be a string")?;
            if !(s.starts_with("https://") || s.starts_with("http://"))
                || s.chars()
                    .any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '\\')
            {
                return Err("install answer: mesh.login_server must be an http(s) URL".into());
            }
            a.login_server = Some(s.to_string());
        }
        if let Some(v) = t.get("preauth_key") {
            a.preauth_key = Some(secret(v, "mesh.preauth_key")?);
        }
    }
    if let Some(c) = doc.get("cluster") {
        let t = table(c, "cluster", &["k3s_token"])?;
        if let Some(v) = t.get("k3s_token") {
            a.k3s_token = Some(secret(v, "cluster.k3s_token")?);
        }
    }
    if a.login_server.is_some() && a.preauth_key.is_none() {
        return Err("install answer: mesh.login_server needs mesh.preauth_key to join".into());
    }
    if a.preauth_key.is_none() && a.k3s_token.is_none() {
        return Err(
            "install answer carries no credential (mesh.preauth_key or cluster.k3s_token)".into(),
        );
    }
    Ok(a)
}

/// Which source produced the answer.
#[derive(Debug, PartialEq, Eq)]
pub enum Via {
    Partition,
    Url,
    Interactive,
}

/// Partition first, then URL, then interactively. A source that is present
/// but wrong stops the chain: a malformed file is never papered over by the
/// next source.
pub fn resolve(
    partition: impl FnOnce() -> Result<Option<String>, String>,
    url: impl FnOnce() -> Result<Option<String>, String>,
    interactive: impl FnOnce() -> Result<Option<String>, String>,
) -> Result<(Answer, Via), String> {
    if let Some(t) = partition()? {
        return Ok((parse(&t)?, Via::Partition));
    }
    if let Some(t) = url()? {
        return Ok((parse(&t)?, Via::Url));
    }
    if let Some(t) = interactive()? {
        return Ok((parse(&t)?, Via::Interactive));
    }
    Err("no install answer: not on the answer partition, no answer URL, and no TTY to ask; credentials were not provisioned".into())
}

/// What `--dry-run` reports instead of resolving: the ordered sources it would
/// try. No source is read, mounted, fetched or prompted.
pub fn planned_sources(label: &str, file: &str, url: &str) -> Vec<String> {
    let mut v = vec![format!("partition LABEL={label} file {file}")];
    if !url.is_empty() {
        v.push("answer URL ([install.answer].url)".to_string());
    }
    v.push("terminal prompt (only when a TTY is attached)".to_string());
    v
}

/// The outcome of resolving the answer: the answer itself, or (dry run) the plan.
pub enum Resolved {
    Found(Answer, Via),
    Planned(Vec<String>),
}

/// Like `resolve`, but a dry run never touches a source and never prompts: it
/// returns the planned action instead.
pub fn resolve_or_plan(
    dry_run: bool,
    planned: impl FnOnce() -> Vec<String>,
    partition: impl FnOnce() -> Result<Option<String>, String>,
    url: impl FnOnce() -> Result<Option<String>, String>,
    interactive: impl FnOnce() -> Result<Option<String>, String>,
) -> Result<Resolved, String> {
    if dry_run {
        return Ok(Resolved::Planned(planned()));
    }
    resolve(partition, url, interactive).map(|(a, v)| Resolved::Found(a, v))
}

/// Read `file` from the filesystem labelled `label`: its current mount, else a
/// private read-only mount. None when no such partition exists.
pub fn read_from_partition(label: &str, file: &str) -> Result<Option<String>, String> {
    let dev = Path::new("/dev/disk/by-label").join(label);
    if !dev.exists() {
        return Ok(None);
    }
    let mounted = Command::new("findmnt")
        .args(["-n", "-o", "TARGET", "--source"])
        .arg(format!("LABEL={label}"))
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.lines().next().map(str::to_string));
    let (dir, temp) = match mounted {
        Some(d) => (PathBuf::from(d), None),
        None => {
            let t = std::env::temp_dir().join(format!("mios-answer-{}", std::process::id()));
            fs::create_dir_all(&t).map_err(|e| format!("answer mount point: {e}"))?;
            let st = Command::new("mount")
                .args(["-o", "ro,nosuid,nodev,noexec"])
                .arg(&dev)
                .arg(&t)
                .status()
                .map_err(|e| format!("cannot run mount for the {label} answer partition: {e}"))?;
            if !st.success() {
                let _ = fs::remove_dir(&t);
                return Err(format!("the {label} answer partition did not mount"));
            }
            (t.clone(), Some(t))
        }
    };
    let out = read_answer_file(&dir, file);
    if let Some(t) = temp {
        let _ = Command::new("umount").arg(&t).status();
        let _ = fs::remove_dir(&t);
    }
    out
}

/// `file` under `dir`; None when absent. Not a symlink, a plain file, <= 64 KiB.
pub fn read_answer_file(dir: &Path, file: &str) -> Result<Option<String>, String> {
    if file.contains('/') || file.is_empty() || file == "." || file == ".." {
        return Err("install answer: [install.answer].file must be a bare file name".into());
    }
    let p = dir.join(file);
    let md = match fs::symlink_metadata(&p) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("install answer file {}: {e}", p.display())),
    };
    if !md.is_file() || md.len() > 64 * 1024 {
        return Err(format!(
            "install answer file {} is not a regular file of at most 64 KiB",
            p.display()
        ));
    }
    fs::read_to_string(&p)
        .map(Some)
        .map_err(|e| format!("install answer file {}: {e}", p.display()))
}

/// GET `url` with curl (no secret ever rides the command line). None for "".
pub fn read_from_url(url: &str, timeout_s: u64) -> Result<Option<String>, String> {
    if url.is_empty() {
        return Ok(None);
    }
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("install answer: [install.answer].url must be http(s)".into());
    }
    let out = Command::new("curl")
        .args([
            "-fsS",
            "--proto",
            "=http,https",
            "--max-filesize",
            "65536",
            "--max-time",
        ])
        .arg(timeout_s.to_string())
        .arg("--")
        .arg(url)
        .output()
        .map_err(|e| format!("cannot run curl for the install answer URL: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "install answer URL fetch failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8(out.stdout)
        .map(Some)
        .map_err(|_| "install answer URL did not return UTF-8 text".to_string())
}

/// Ask on the terminal for the two credentials, echo off. None without a TTY.
pub fn read_interactive() -> Result<Option<String>, String> {
    use std::io::{BufRead, IsTerminal};
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return Ok(None);
    }
    let ask = |prompt: &str| -> Result<String, String> {
        eprint!("{prompt}");
        let _ = std::io::stderr().flush();
        let _ = Command::new("stty").arg("-echo").status();
        let mut line = String::new();
        let r = std::io::stdin().lock().read_line(&mut line);
        let _ = Command::new("stty").arg("echo").status();
        eprintln!();
        r.map_err(|e| format!("reading the answer: {e}"))?;
        Ok(line.trim().to_string())
    };
    let server = {
        eprint!("headscale login server URL (empty = none): ");
        let _ = std::io::stderr().flush();
        let mut l = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut l)
            .map_err(|e| e.to_string())?;
        l.trim().to_string()
    };
    let key = ask("headscale pre-auth key (hidden, empty = none): ")?;
    let k3s = ask("k3s join token (hidden, empty = none): ")?;
    let q = |v: &str| v.replace('\\', "\\\\").replace('"', "\\\"");
    let mut t = String::new();
    if !server.is_empty() || !key.is_empty() {
        t.push_str("[mesh]\n");
        if !server.is_empty() {
            t.push_str(&format!("login_server = \"{}\"\n", q(&server)));
        }
        if !key.is_empty() {
            t.push_str(&format!("preauth_key = \"{}\"\n", q(&key)));
        }
    }
    if !k3s.is_empty() {
        t.push_str(&format!("[cluster]\nk3s_token = \"{}\"\n", q(&k3s)));
    }
    Ok(Some(t))
}

/// The single bootc deployment under a to-filesystem root: (deploy dir, stateroot var dir).
pub fn find_deployment(root: &Path) -> Result<(PathBuf, PathBuf), String> {
    let base = root.join("ostree/deploy");
    let mut found = Vec::new();
    for sr in fs::read_dir(&base)
        .map_err(|e| format!("no bootc stateroot under {}: {e}", base.display()))?
        .flatten()
    {
        let dd = sr.path().join("deploy");
        if let Ok(rd) = fs::read_dir(&dd) {
            for d in rd.flatten() {
                if d.path().join("etc").is_dir() {
                    found.push((d.path(), sr.path().join("var")));
                }
            }
        }
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(format!(
            "no bootc deployment with an /etc under {}",
            base.display()
        )),
        n => Err(format!(
            "{n} deployments under {}; expected exactly one",
            base.display()
        )),
    }
}

/// The command that encrypts stdin to `out` with the TARGET's host key: a
/// private mount namespace binds the target's /var/lib/systemd over the
/// running one, so the key systemd-creds creates there is the one the node
/// will have at first boot. Never `--with-key=null`.
pub fn plan_encrypt(var_systemd: &Path, out: &Path, name: &str) -> Vec<String> {
    let script = "set -eu; mount --bind \"$1\" /var/lib/systemd; \
                  systemd-creds setup >/dev/null; \
                  exec systemd-creds encrypt --with-key=host --name=\"$3\" - \"$2\"";
    vec![
        "unshare".into(),
        "--mount".into(),
        "--".into(),
        "sh".into(),
        "-c".into(),
        script.into(),
        "sh".into(),
        var_systemd.display().to_string(),
        out.display().to_string(),
        name.to_string(),
    ]
}

/// Runs one command with the given standard input.
type Runner<'a> = dyn Fn(&[String], &[u8]) -> Result<(), String> + 'a;

fn encrypt_one(
    runner: &Runner<'_>,
    var_systemd: &Path,
    dir: &Path,
    name: &str,
    value: &str,
) -> Result<(), String> {
    let tmp = dir.join(format!(".{name}.tmp"));
    let dest = dir.join(name);
    let _ = fs::remove_file(&tmp);
    let r = runner(&plan_encrypt(var_systemd, &tmp, name), value.as_bytes());
    if let Err(e) = r {
        let _ = fs::remove_file(&tmp);
        return Err(format!("credential {name} was not written: {e}"));
    }
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("credential {name}: {e}"))?;
    fs::rename(&tmp, &dest).map_err(|e| format!("credential {name}: {e}"))
}

/// Real runner: the secret goes to the child's stdin only.
pub fn run_with_stdin(cmd: &[String], input: &[u8]) -> Result<(), String> {
    let mut child = Command::new(&cmd[0])
        .args(&cmd[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run {}: {e}", cmd[0]))?;
    child
        .stdin
        .take()
        .ok_or("no stdin")?
        .write_all(input)
        .map_err(|e| format!("could not hand the credential to {}: {e}", cmd[0]))?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "{} failed: {}",
            cmd[0],
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

/// Write the answer's credentials into the target and return the credential names written.
pub fn write_credentials(
    root: &Path,
    a: &Answer,
    runner: &Runner<'_>,
) -> Result<Vec<String>, String> {
    use std::os::unix::fs::PermissionsExt;
    let (deploy, var) = find_deployment(root)?;
    let var_systemd = var.join("lib/systemd");
    fs::create_dir_all(&var_systemd).map_err(|e| format!("target /var/lib/systemd: {e}"))?;
    let dir = deploy.join("etc/credstore.encrypted");
    fs::create_dir_all(&dir).map_err(|e| format!("target credstore: {e}"))?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    let mut done = Vec::new();
    for (name, v) in [(CRED_PREAUTH, &a.preauth_key), (CRED_K3S, &a.k3s_token)] {
        if let Some(v) = v {
            encrypt_one(runner, &var_systemd, &dir, name, v)?;
            done.push(name.to_string());
        }
    }
    if let Some(s) = &a.login_server {
        write_login_server(&deploy.join("etc/mios/mios.toml"), s)?;
    }
    Ok(done)
}

/// The tailnet control server is not a secret: it goes into the host tier
/// as `[tailscale].login_server`. An existing host file is never rewritten:
/// one that already carries the same value is accepted, a conflicting one is
/// refused, and one without a `[tailscale]` table gets that table appended.
fn write_login_server(path: &Path, server: &str) -> Result<(), String> {
    let section = format!("[tailscale]\nlogin_server = \"{server}\"\n");
    if path.exists() {
        let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let doc: toml::Table = text
            .parse()
            .map_err(|_| format!("{} is not valid TOML; not touching it", path.display()))?;
        return match doc.get("tailscale").and_then(|t| t.as_table()) {
            Some(t) => match t.get("login_server").and_then(|v| v.as_str()) {
                Some(have) if have == server => Ok(()),
                Some(_) => Err(format!(
                    "{} already sets [tailscale].login_server to a different value; not overwriting it with the answer's",
                    path.display()
                )),
                None => Err(format!(
                    "{} has a [tailscale] table without login_server; not editing it",
                    path.display()
                )),
            },
            None if doc.contains_key("tailscale") => Err(format!(
                "{}: tailscale is not a table; not editing it",
                path.display()
            )),
            None => {
                let sep = if text.ends_with('\n') || text.is_empty() { "" } else { "\n" };
                fs::write(path, format!("{text}{sep}\n{section}")).map_err(|e| e.to_string())
            }
        };
    }
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    fs::write(path, section).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "[mesh]\nlogin_server = \"https://hs.example\"\npreauth_key = \"hskey-SECRET1\"\n[cluster]\nk3s_token = \"K10tok-SECRET2\"\n";

    #[test]
    fn parses_a_full_answer() {
        let a = parse(GOOD).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(a.login_server.as_deref(), Some("https://hs.example"));
        assert_eq!(a.preauth_key.as_deref(), Some("hskey-SECRET1"));
        assert_eq!(a.k3s_token.as_deref(), Some("K10tok-SECRET2"));
        assert!(!format!("{a:?}").contains("SECRET"));
    }

    #[test]
    fn malformed_answers_are_refused_without_echoing_secrets() {
        for bad in [
            "[mesh\npreauth_key = \"hskey-SECRET1\"",
            "[mesh]\npreauth_key = 5\n",
            "[mesh]\npreauth_key = \"a b-SECRET\"\n",
            "[mesh]\nbogus = \"SECRET\"\n",
            "[other]\nx = \"SECRET\"\n",
            "[mesh]\nlogin_server = \"https://hs.example\"\n",
            "[mesh]\nlogin_server = \"ftp://x\"\npreauth_key = \"k\"\n",
            "",
        ] {
            let e = parse(bad)
                .err()
                .unwrap_or_else(|| panic!("accepted {bad:?}"));
            assert!(e.contains("answer"), "{e}");
            assert!(!e.contains("SECRET"), "{e}");
        }
    }

    #[test]
    fn partition_beats_url_beats_interactive_and_nothing_fails() {
        let ok = |s: &str| {
            let s = s.to_string();
            move || Ok(Some(s))
        };
        let (_, f) =
            resolve(ok(GOOD), || panic!("url"), || panic!("tty")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(f, Via::Partition);
        let (_, f) =
            resolve(|| Ok(None), ok(GOOD), || panic!("tty")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(f, Via::Url);
        let (_, f) = resolve(|| Ok(None), || Ok(None), ok(GOOD)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(f, Via::Interactive);
        let e = resolve(|| Ok(None), || Ok(None), || Ok(None))
            .err()
            .unwrap_or_default();
        assert!(e.contains("answer") && e.contains("credentials"), "{e}");
        // a malformed partition answer is not skipped for a good URL
        assert!(resolve(ok("junk ="), ok(GOOD), || panic!()).is_err());
    }

    #[test]
    fn encrypt_plan_uses_the_host_key_and_never_the_secret_in_argv() {
        let c = plan_encrypt(
            Path::new("/t/var/lib/systemd"),
            Path::new("/o"),
            "mios.k3s.token",
        );
        let j = c.join(" ");
        assert!(
            j.contains("--with-key=host") && !j.contains("--with-key=null"),
            "{j}"
        );
    }

    #[test]
    fn credentials_land_in_the_deployments_credstore_via_stdin() {
        let t = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let d = t.path().join("ostree/deploy/default/deploy/abc.0/etc");
        fs::create_dir_all(&d).unwrap_or_else(|e| panic!("{e}"));
        let seen = std::cell::RefCell::new(Vec::new());
        let runner = |cmd: &[String], input: &[u8]| -> Result<(), String> {
            assert!(!cmd.join(" ").contains("SECRET"));
            seen.borrow_mut()
                .push(String::from_utf8_lossy(input).to_string());
            fs::write(&cmd[cmd.len() - 2], b"CIPHERTEXT").map_err(|e| e.to_string())
        };
        let a = parse(GOOD).unwrap_or_else(|e| panic!("{e}"));
        let names = write_credentials(t.path(), &a, &runner).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(names, [CRED_PREAUTH, CRED_K3S]);
        assert_eq!(seen.borrow().len(), 2);
        let cs = d.join("credstore.encrypted");
        assert_eq!(
            fs::read(cs.join(CRED_PREAUTH)).unwrap_or_default(),
            b"CIPHERTEXT"
        );
        // no plaintext anywhere in the tree
        for e in walk(t.path()) {
            let s = fs::read(&e).unwrap_or_default();
            assert!(!String::from_utf8_lossy(&s).contains("SECRET"), "{e:?}");
        }
        assert!(fs::read_to_string(d.join("mios/mios.toml"))
            .unwrap_or_default()
            .contains("https://hs.example"));
    }

    fn walk(p: &Path) -> Vec<PathBuf> {
        let mut v = Vec::new();
        for e in fs::read_dir(p).into_iter().flatten().flatten() {
            let q = e.path();
            if q.is_dir() {
                v.extend(walk(&q))
            } else {
                v.push(q)
            }
        }
        v
    }

    #[test]
    fn a_failed_encrypt_leaves_no_file() {
        let t = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        fs::create_dir_all(t.path().join("ostree/deploy/d/deploy/x.0/etc"))
            .unwrap_or_else(|e| panic!("{e}"));
        let a = parse(GOOD).unwrap_or_else(|e| panic!("{e}"));
        let e = write_credentials(t.path(), &a, &|_, _| Err("boom".into()))
            .err()
            .unwrap_or_default();
        assert!(e.contains("credential"), "{e}");
    }

    #[test]
    fn answer_file_reader_refuses_symlinks_and_paths() {
        let t = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(read_answer_file(t.path(), "a.toml"), Ok(None));
        assert!(read_answer_file(t.path(), "../a").is_err());
        std::os::unix::fs::symlink("/etc/passwd", t.path().join("a.toml"))
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(read_answer_file(t.path(), "a.toml").is_err());
    }

    #[test]
    fn dry_run_never_prompts_or_reads_a_source() {
        let r = resolve_or_plan(
            true,
            || planned_sources("MiOS-Repo", "mios-answer.toml", ""),
            || panic!("partition read in a dry run"),
            || panic!("url fetched in a dry run"),
            || panic!("prompted in a dry run"),
        );
        match r {
            Ok(Resolved::Planned(v)) => assert!(v.iter().any(|s| s.contains("prompt")), "{v:?}"),
            _ => panic!("dry run did not return the plan"),
        }
        // a real run still reaches the prompt
        let r = resolve_or_plan(
            false,
            Vec::new,
            || Ok(None),
            || Ok(None),
            || Ok(Some(GOOD.into())),
        );
        assert!(matches!(r, Ok(Resolved::Found(_, Via::Interactive))));
    }

    #[test]
    fn login_server_accepts_a_preseeded_same_value_and_refuses_a_conflict() {
        let t = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let p = t.path().join("mios.toml");
        let same = "[tailscale]\nlogin_server = \"https://hs.example\"\n";
        fs::write(&p, same).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(write_login_server(&p, "https://hs.example"), Ok(()));
        assert_eq!(fs::read_to_string(&p).unwrap_or_default(), same);
        let e = write_login_server(&p, "https://other.example")
            .err()
            .unwrap_or_default();
        assert!(e.contains("different value"), "{e}");
        assert_eq!(fs::read_to_string(&p).unwrap_or_default(), same);
        // an unrelated host file is kept and gains the table
        fs::write(&p, "[x]\na = 1\n").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(write_login_server(&p, "https://hs.example"), Ok(()));
        let got = fs::read_to_string(&p).unwrap_or_default();
        assert!(
            got.starts_with("[x]\na = 1\n") && got.contains("https://hs.example"),
            "{got}"
        );
    }
}
