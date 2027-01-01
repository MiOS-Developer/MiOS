// AI-hint: `mios-gen gnome-login` -- GNOME remote login's RDP sign-in ([remote.gnome]): `ensure` generates the GNOME Remote Desktop system daemon's handshake credentials into the root-only secrets.env when they are unset (the user name from [remote.gnome].username_source, a random password), never printing them; `show` prints them once, on a terminal, for the operator's RDP client; `stamp`/`unstamp` keep the secret-free provisioning record the availability report reads (mios_service_core::remote_avail::Provisioned). mios-rdp gnome drives it at boot.
// AI-related: usr/libexec/mios/mios-rdp, usr/share/mios/mios.toml, tools/native/mios-service-core/src/remote_avail.rs, tools/native/mios-gen/src/guacamole.rs, usr/lib/systemd/system/mios-rdp-gnome.service, src/mios-rs/mios-tests/src/remote_desktop_streaming/rdp_gnome.rs
// AI-functions: settings, value_of, ensure, show, stamp, unstamp, run
//! The handshake credentials are GNOME Remote Desktop's own (NLA before the GDM greeter), not a
//! Linux login: they live only in secrets.env (Law 11, 0600 root) and in the daemon's store,
//! where `mios-rdp gnome` hands them over on stdin. Guacamole reads them server-side for this
//! host's own GNOME connection.

use mios_service_core::remote_avail::{self, Provisioned};
use std::fs;
use std::path::{Path, PathBuf};
use toml::Value;

pub const TARGET: &str = "[remote.gnome].credentials_file";

/// The [remote.gnome] provider table, as the provisioner and the availability report name it.
pub const PROVIDER: &str = "remote.gnome";

fn at<'a>(data: &'a Value, dotted: &str) -> Option<&'a Value> {
    dotted.split('.').try_fold(data, |v, k| v.get(k))
}

fn env_key(k: &str) -> bool {
    let b = k.as_bytes();
    !b.is_empty()
        && b[0].is_ascii_uppercase()
        && b.iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_')
}

fn account_name(u: &str) -> bool {
    let b = u.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && (b[0].is_ascii_lowercase() || b[0] == b'_')
        && b.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b'-')
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub credentials_file: String,
    pub username_key: String,
    pub password_key: String,
    pub generate: bool,
    pub username_source: String,
    /// The account name username_source resolves to ("" when it names nothing).
    pub username: String,
    pub password_bytes: usize,
}

/// [remote.gnome]'s sign-in fields from a merged SSOT.
pub fn settings(data: &Value) -> Result<Settings, String> {
    let g = at(data, PROVIDER)
        .filter(|g| g.is_table())
        .ok_or("[remote.gnome] is missing from the SSOT")?;
    let text = |k: &str| -> Result<String, String> {
        g.get(k)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("[remote.gnome].{k} must be a string"))
    };
    let credentials_file = text("credentials_file")?;
    if !credentials_file.starts_with('/') || credentials_file.contains("..") {
        return Err(format!(
            "[remote.gnome].credentials_file = {credentials_file:?}: an absolute path"
        ));
    }
    let (username_key, password_key) = (text("username_key")?, text("password_key")?);
    for (k, v) in [
        ("username_key", &username_key),
        ("password_key", &password_key),
    ] {
        if !env_key(v) {
            return Err(format!(
                "[remote.gnome].{k} = {v:?}: a secrets.env key name ([A-Z][A-Z0-9_]*)"
            ));
        }
    }
    if username_key == password_key {
        return Err("[remote.gnome].username_key and password_key must differ".into());
    }
    let generate = match g.get("generate_credentials") {
        None => true,
        Some(v) => v
            .as_bool()
            .ok_or("[remote.gnome].generate_credentials must be a boolean")?,
    };
    let username_source = text("username_source")?;
    // Only the account NAME is read from the source (never its table: [identity] carries credentials).
    let username = at(data, &username_source)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let password_bytes = g
        .get("password_bytes")
        .and_then(Value::as_integer)
        .ok_or("[remote.gnome].password_bytes must be an integer")?;
    if !(16..=64).contains(&password_bytes) {
        return Err(format!(
            "[remote.gnome].password_bytes = {password_bytes}: 16..64 random bytes"
        ));
    }
    Ok(Settings {
        credentials_file,
        username_key,
        password_key,
        generate,
        username_source,
        username,
        password_bytes: password_bytes as usize,
    })
}

/// The value of `key` in a secrets.env text as mios-rdp reads it: the last `KEY=` line wins,
/// verbatim; None for no line or an empty value.
pub fn value_of<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    text.lines()
        .rev()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .find_map(|l| l.strip_prefix(prefix.as_str()))
        .filter(|v| !v.is_empty())
}

/// URL-safe base64 without padding of `n` bytes from the kernel's CSPRNG: [A-Za-z0-9_-] only,
/// so the value is bare-safe (Law 10) and needs no quoting anywhere it is read.
fn random_secret(n: usize) -> Result<String, String> {
    use std::io::Read;
    let mut buf = vec![0u8; n];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .map_err(|e| format!("/dev/urandom: {e}"))?;
    let s = remote_avail::b64_encode(&buf)
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_");
    buf.iter_mut().for_each(|b| *b = 0);
    Ok(s)
}

/// The secrets file's text, or None when it does not exist yet. Refused, as every reader
/// refuses it: a symlink, not a regular file, readable by group or others, or owned by
/// anyone but the caller (root, for the real one).
#[cfg(unix)]
fn read_private(path: &Path) -> Result<Option<String>, String> {
    use std::os::unix::fs::MetadataExt;
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if !meta.file_type().is_file() {
        return Err(format!("{}: not a regular file -- refused", path.display()));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(format!(
            "{}: mode {:04o} is readable by group or others -- refused; chmod 0600 it (Law 11)",
            path.display(),
            meta.mode() & 0o7777
        ));
    }
    let me = rustix::process::geteuid().as_raw();
    if meta.uid() != me {
        return Err(format!(
            "{}: owned by uid {}, not this caller (uid {me}) -- run it as root",
            path.display(),
            meta.uid()
        ));
    }
    fs::read_to_string(path)
        .map(Some)
        .map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(not(unix))]
fn read_private(path: &Path) -> Result<Option<String>, String> {
    Err(format!(
        "{}: secrets.env is kept on Linux only",
        path.display()
    ))
}

/// Replace `path` with `body` through a same-directory rename (never half a file), mode `mode`.
#[cfg(unix)]
fn write_atomic(path: &Path, body: &str, mode: u32) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = path
        .parent()
        .ok_or_else(|| format!("{}: no directory", path.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| format!("{}: no file name", path.display()))?
        .to_string_lossy()
        .into_owned();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let res = (|| -> std::io::Result<()> {
        let _ = fs::remove_file(&tmp);
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)?;
        f.write_all(body.as_bytes())?;
        f.set_permissions(fs::Permissions::from_mode(mode))?;
        f.sync_all()?;
        fs::rename(&tmp, path)?;
        fs::File::open(dir)?.sync_all()
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res.map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(not(unix))]
fn write_atomic(path: &Path, _body: &str, _mode: u32) -> Result<(), String> {
    Err(format!("{}: written on Linux only", path.display()))
}

/// Generate whichever of the two keys is unset; a set key is never touched. Returns what was
/// done, naming keys only -- a value never reaches the output.
pub fn ensure(st: &Settings, path: &Path) -> Result<String, String> {
    let text = read_private(path)?.unwrap_or_default();
    let missing: Vec<&str> = [st.username_key.as_str(), st.password_key.as_str()]
        .into_iter()
        .filter(|k| value_of(&text, k).is_none())
        .collect();
    if missing.is_empty() {
        return Ok(format!(
            "{}: {} and {} are set -- kept",
            path.display(),
            st.username_key,
            st.password_key
        ));
    }
    if !st.generate {
        return Ok(format!(
            "{}: {} unset and [remote.gnome].generate_credentials = false -- the operator sets them",
            path.display(),
            missing.join(", ")
        ));
    }
    let mut out = String::new();
    for line in text.lines() {
        let bare = line.strip_suffix('\r').unwrap_or(line);
        // A line assigning a missing key holds no value (the last one would win): replaced.
        if missing.iter().any(|k| bare.starts_with(&format!("{k}="))) {
            continue;
        }
        out.push_str(bare);
        out.push('\n');
    }
    let mut made = Vec::new();
    for key in &missing {
        let value = if *key == st.username_key {
            if !account_name(&st.username) {
                return Err(format!(
                    "{}: [remote.gnome].username_source = {:?} names no account name -- nothing written",
                    st.username_key, st.username_source
                ));
            }
            made.push(format!("{key} (from {})", st.username_source));
            st.username.clone()
        } else {
            made.push(format!("{key} ({} random bytes)", st.password_bytes));
            random_secret(st.password_bytes)?
        };
        out.push_str(&format!("{key}={value}\n"));
    }
    write_atomic(path, &out, 0o600)?;
    Ok(format!(
        "generated {} into {} (0600); never printed -- `mios-rdp gnome credentials` shows them",
        made.join(" and "),
        path.display()
    ))
}

/// The sign-in for the operator's RDP client. Only the file's owner (root) reads it, and only
/// onto a terminal unless `pipe` says otherwise, so it never lands in a log by accident.
pub fn show(
    st: &Settings,
    path: &Path,
    port: Option<u16>,
    pipe: bool,
    to_terminal: bool,
) -> Result<String, String> {
    let text = read_private(path)?.ok_or_else(|| {
        format!(
            "{}: no sign-in yet -- mios-rdp-gnome.service generates it (or run `mios-rdp gnome` as root)",
            path.display()
        )
    })?;
    let (Some(user), Some(pass)) = (
        value_of(&text, &st.username_key),
        value_of(&text, &st.password_key),
    ) else {
        return Err(format!(
            "{}: {} or {} is unset -- mios-rdp-gnome.service generates them (or run `mios-rdp gnome` as root)",
            path.display(),
            st.username_key,
            st.password_key
        ));
    };
    if !pipe && !to_terminal {
        return Err(
            "stdout is not a terminal: the sign-in is shown on a terminal only (pass --pipe to write it anyway)"
                .into(),
        );
    }
    let at_port = port.map(|p| format!(" on port {p}")).unwrap_or_default();
    Ok(format!(
        "GNOME remote login{at_port} -- GNOME Remote Desktop's RDP sign-in (Windows App, mstsc, FreeRDP):\n  \
         user name: {user}\n  password:  {pass}\n\
         The GDM greeter then asks for the Linux account's own login.\n"
    ))
}

/// Write the provisioning record (secret-free, world-readable) once the daemon holds the sign-in.
pub fn stamp(data: &Value, root: &Path, port: u16) -> Result<String, String> {
    let (transport, path, keys) = remote_avail::provision_spec(data, PROVIDER)?;
    let file = root.join(path.trim_start_matches('/'));
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let mut body = serde_json::to_string_pretty(&Provisioned::new(&transport, port, &keys))
        .map_err(|e| e.to_string())?;
    body.push('\n');
    write_atomic(&file, &body, 0o644)?;
    Ok(format!(
        "recorded {transport} provisioned on port {port} in {}",
        file.display()
    ))
}

pub fn unstamp(data: &Value, root: &Path) -> Result<String, String> {
    let (transport, path, _) = remote_avail::provision_spec(data, PROVIDER)?;
    let file = root.join(path.trim_start_matches('/'));
    match fs::remove_file(&file) {
        Ok(()) => Ok(format!("removed the {transport} record {}", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(format!("no {transport} record at {}", file.display()))
        }
        Err(e) => Err(format!("{}: {e}", file.display())),
    }
}

/// The port this host serves GNOME remote login on (the availability report's answer).
fn served_port(data: &Value, root: &Path) -> Option<u16> {
    use remote_avail::{report, HostFacts, Live};
    let (transport, _, _) = remote_avail::provision_spec(data, PROVIDER).ok()?;
    let facts = HostFacts::probe(&root.join("sys"), &root.join("proc"));
    let rep = report(data, None, &facts, &Live::default(), None).ok()?;
    rep.data
        .iter()
        .flat_map(|s| s.transports.iter())
        .find(|t| t.name == transport)
        .map(|t| t.port)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Ensure,
    Show { pipe: bool },
    Stamp { port: u16 },
    Unstamp,
}

/// `mios-gen gnome-login`: vendor + host tiers only (root code takes nothing from a user tier).
pub fn run(root: &Path, secrets: Option<PathBuf>, action: &Action) -> Result<String, String> {
    use std::io::IsTerminal;
    let data = mios_resolver::resolve_projection(root).map_err(|e| e.to_string())?;
    let st = settings(&data)?;
    let path = secrets.unwrap_or_else(|| root.join(st.credentials_file.trim_start_matches('/')));
    match action {
        Action::Ensure => ensure(&st, &path),
        Action::Show { pipe } => show(
            &st,
            &path,
            served_port(&data, root),
            *pipe,
            std::io::stdout().is_terminal(),
        ),
        Action::Stamp { port } => stamp(&data, root, *port),
        Action::Unstamp => unstamp(&data, root),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const SSOT: &str = r#"
[identity]
username = "fake-operator"
[ports]
rdp_gnome = 8340
[remote.gnome]
enabled = true
credentials_file = "/etc/mios/secrets.env"
username_key = "MIOS_RDP_GNOME_USER"
password_key = "MIOS_RDP_GNOME_PASSWORD"
generate_credentials = true
username_source = "identity.username"
password_bytes = 24
stamp_file = "/var/lib/mios/rdp-gnome.json"
[remote.transports.grd-remote-login]
protocol = "rdp"
port = "rdp_gnome"
unit = "gnome-remote-desktop.service"
scope = "system"
provided_by = "remote.gnome"
secrets = ["remote.gnome.username_key", "remote.gnome.password_key"]
stamp = "remote.gnome.stamp_file"
provisioner = "mios-rdp-gnome.service"
"#;

    fn data() -> Value {
        toml::from_str(SSOT).unwrap()
    }

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn unset_credentials_are_generated_root_only_and_never_printed() {
        let st = settings(&data()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("secrets.env");
        let msg = ensure(&st, &f).unwrap();
        let text = fs::read_to_string(&f).unwrap();
        assert_eq!(mode(&f), 0o600);
        assert_eq!(
            value_of(&text, "MIOS_RDP_GNOME_USER"),
            Some("fake-operator")
        );
        let pass = value_of(&text, "MIOS_RDP_GNOME_PASSWORD")
            .unwrap()
            .to_owned();
        // 24 bytes -> 32 URL-safe base64 characters, bare-safe (Law 10).
        assert_eq!(pass.len(), 32);
        assert!(pass
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'));
        assert!(
            !msg.contains(&pass) && !msg.contains("fake-operator"),
            "{msg}"
        );
        assert!(
            msg.contains("MIOS_RDP_GNOME_PASSWORD (24 random bytes)"),
            "{msg}"
        );
        // A second run keeps both: the daemon and Guacamole keep working with the same sign-in.
        let again = ensure(&st, &f).unwrap();
        assert!(again.ends_with("-- kept"), "{again}");
        assert_eq!(fs::read_to_string(&f).unwrap(), text);
        // Two hosts never share a generated password.
        let g = dir.path().join("other.env");
        ensure(&st, &g).unwrap();
        assert_ne!(
            value_of(&fs::read_to_string(&g).unwrap(), "MIOS_RDP_GNOME_PASSWORD"),
            Some(pass.as_str())
        );
    }

    #[test]
    fn an_operator_value_and_other_lines_are_kept_and_only_the_unset_key_is_written() {
        let st = settings(&data()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("secrets.env");
        fs::write(&f, "# operator\nOTHER=keep-me\nMIOS_RDP_GNOME_USER=fake-chosen\nMIOS_RDP_GNOME_PASSWORD=\n").unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o600)).unwrap();
        let msg = ensure(&st, &f).unwrap();
        let text = fs::read_to_string(&f).unwrap();
        assert!(
            text.starts_with("# operator\nOTHER=keep-me\nMIOS_RDP_GNOME_USER=fake-chosen\n"),
            "{text}"
        );
        assert_eq!(
            text.matches("MIOS_RDP_GNOME_PASSWORD=").count(),
            1,
            "{text}"
        );
        assert!(value_of(&text, "MIOS_RDP_GNOME_PASSWORD").is_some());
        assert!(
            !msg.contains("MIOS_RDP_GNOME_USER ("),
            "the operator's user name is not regenerated: {msg}"
        );
    }

    #[test]
    fn a_loose_or_linked_file_is_refused_and_left_alone() {
        let st = settings(&data()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("secrets.env");
        fs::write(&f, "OTHER=x\n").unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(ensure(&st, &f)
            .unwrap_err()
            .contains("readable by group or others"));
        assert_eq!(fs::read_to_string(&f).unwrap(), "OTHER=x\n");
        let link = dir.path().join("link.env");
        std::os::unix::fs::symlink(&f, &link).unwrap();
        assert!(ensure(&st, &link)
            .unwrap_err()
            .contains("not a regular file"));
    }

    #[test]
    fn generation_off_writes_nothing_and_a_bad_source_names_itself() {
        let mut d = data();
        d["remote"]["gnome"]["generate_credentials"] = Value::Boolean(false);
        let st = settings(&d).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("secrets.env");
        assert!(ensure(&st, &f)
            .unwrap()
            .contains("generate_credentials = false"));
        assert!(!f.exists());
        let mut d = data();
        d["remote"]["gnome"]["username_source"] = Value::String("identity.nothing".into());
        let st = settings(&d).unwrap();
        assert!(ensure(&st, &f)
            .unwrap_err()
            .contains("names no account name"));
        assert!(!f.exists());
        for (k, v) in [
            ("password_bytes", Value::Integer(8)),
            ("username_key", Value::String("lower".into())),
            ("credentials_file", Value::String("rel/secrets.env".into())),
        ] {
            let mut d = data();
            d["remote"]["gnome"][k] = v;
            assert!(settings(&d).is_err(), "{k}");
        }
    }

    #[test]
    fn show_needs_the_sign_in_and_a_terminal_or_pipe() {
        let st = settings(&data()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("secrets.env");
        assert!(show(&st, &f, Some(8340), true, false)
            .unwrap_err()
            .contains("no sign-in yet"));
        fs::write(
            &f,
            "MIOS_RDP_GNOME_USER=fake-operator\nMIOS_RDP_GNOME_PASSWORD=fake-pass\n",
        )
        .unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o600)).unwrap();
        let err = show(&st, &f, Some(8340), false, false).unwrap_err();
        assert!(
            err.contains("not a terminal") && !err.contains("fake-pass"),
            "{err}"
        );
        let out = show(&st, &f, Some(8340), true, false).unwrap();
        assert!(
            out.contains("user name: fake-operator")
                && out.contains("password:  fake-pass")
                && out.contains("port 8340")
        );
        assert_eq!(
            show(&st, &f, None, false, true)
                .unwrap()
                .matches("fake-pass")
                .count(),
            1
        );
    }

    #[test]
    fn the_record_is_secret_free_and_the_availability_report_reads_it() {
        let d = data();
        let root = tempfile::tempdir().unwrap();
        let msg = stamp(&d, root.path(), 8340).unwrap();
        let f = root.path().join("var/lib/mios/rdp-gnome.json");
        assert!(msg.contains("8340"), "{msg}");
        assert_eq!(mode(&f), 0o644);
        match remote_avail::read_stamp(&f) {
            remote_avail::Stamp::Record(p) => {
                assert_eq!(
                    (p.transport.as_str(), p.port, p.credentials),
                    ("grd-remote-login", 8340, true)
                );
                assert_eq!(
                    p.secret_keys,
                    ["MIOS_RDP_GNOME_USER", "MIOS_RDP_GNOME_PASSWORD"]
                );
            }
            other => panic!("{other:?}"),
        }
        assert!(unstamp(&d, root.path()).unwrap().starts_with("removed"));
        assert!(!f.exists());
        assert!(unstamp(&d, root.path())
            .unwrap()
            .starts_with("no grd-remote-login record"));
    }
}
