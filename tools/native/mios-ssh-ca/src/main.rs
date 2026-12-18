// AI-hint: MiOS user SSH CA signer: init the CA key, print its public key, and serve tailnet-only certificate issuance to verified cloud nodes; `mesh-identity` provisions this node's mesh SSH identity, the Guacamole SSH key and a WSL guest's own host-key trust (mesh.rs).
// AI-related: tools/native/mios-ssh-ca/src/lib.rs, tools/native/mios-ssh-ca/src/mesh.rs, usr/share/mios/mios.toml [ssh.ca] [ssh.mesh], usr/lib/systemd/system/mios-ssh-ca.service, usr/lib/systemd/system/mios-ssh-mesh-identity.service, usr/lib/mios/mios_credentials.py
// AI-functions: main, run, init, generate_key, generate_typed_key, pubkey, serve, handle, issue, accepted_key, sign, respond, mesh_identity, mesh_login, DeadlineReader

#![forbid(unsafe_code)]

mod mesh;
mod request;

use mios_ssh_ca::{
    authorize, host_principals, load_config, next_serial, next_serial_file, parse_request_body,
    parse_self, parse_whois, read_body, read_head, run_bounded, ApiError, Config, Tailscale,
    HOST_ROUTE, ROUTE,
};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const USAGE: &str =
    "usage: mios-ssh-ca [--root DIR] <init|pubkey|init-host|pubkey-host|serve|request --dir DIR [--socket PATH] [--force] [--quiet]|host-cert [--socket PATH] [--force] [--quiet] [--reload-sshd]|mesh-identity [--quiet]|mesh-share|mesh-login --identity PATH --key-type TYPE --comment TEXT [--authorize LINE]...>";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mios-ssh-ca: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut root = None;
    if args.first().map(String::as_str) == Some("--root") {
        if args.len() < 2 {
            return Err(USAGE.into());
        }
        root = Some(PathBuf::from(args.remove(1)));
        args.remove(0);
    }
    let Some((command, rest)) = args.split_first() else {
        return Err(USAGE.into());
    };
    // The login's half runs as the login and reads no SSOT: its arguments are the whole plan.
    if command == "mesh-login" {
        return mesh_login(rest);
    }
    if command == "mesh-identity" {
        return mesh_identity(root.as_deref(), rest);
    }
    if command == "mesh-share" {
        if !rest.is_empty() {
            return Err(USAGE.into());
        }
        return mesh_share(root.as_deref());
    }
    if !matches!(command.as_str(), "request" | "host-cert") && !rest.is_empty() {
        return Err(USAGE.into());
    }
    let cfg = load_config(root.as_deref())?;
    match command.as_str() {
        "init" => init(&cfg),
        "pubkey" => pubkey(&cfg),
        "init-host" => init_host(&cfg),
        "pubkey-host" => pubkey_host(&cfg),
        "serve" => serve(&cfg),
        "request" => request::run(
            &cfg,
            root.as_deref(),
            &request::Options::parse(rest).ok_or(USAGE)?,
        ),
        "host-cert" => request::run_host(&cfg, &request::HostOptions::parse(rest).ok_or(USAGE)?),
        _ => Err(USAGE.into()),
    }
}

fn keygen_timeout(cfg: &Config) -> Duration {
    cfg.limits.read_timeout
}

/// Create the CA key if it is absent. It is generated beside key_file and
/// hard-linked into place, which fails rather than replaces: an existing key
/// (or anything else at that path) is never overwritten.
fn init(cfg: &Config) -> Result<(), String> {
    let key = &cfg.key_file;
    let comment = format!("mios-user-ca@{}", cfg.signer);
    if generate_key(key, &comment, keygen_timeout(cfg))? {
        println!("mios-ssh-ca: created {}", key.display());
    } else {
        println!("mios-ssh-ca: {} exists; left untouched", key.display());
    }
    Ok(())
}

fn init_host(cfg: &Config) -> Result<(), String> {
    let key = &cfg.host_ca.key_file;
    let comment = format!("mios-host-ca@{}", cfg.host_ca.signer);
    if generate_key(key, &comment, keygen_timeout(cfg))? {
        println!("mios-ssh-ca: created {}", key.display());
    } else {
        println!("mios-ssh-ca: {} exists; left untouched", key.display());
    }
    Ok(())
}

/// Generate an ed25519 key at `key` unless something is already there. It is
/// made beside the target and hard-linked into place, which fails rather than
/// replaces. Returns whether a key was created.
pub(crate) fn generate_key(key: &Path, comment: &str, timeout: Duration) -> Result<bool, String> {
    generate_typed_key(key, "ed25519", comment, timeout, false)
}

/// [`generate_key`] of `key_type`; `with_public` also links `<key>.pub` when none is there.
pub(crate) fn generate_typed_key(
    key: &Path,
    key_type: &str,
    comment: &str,
    timeout: Duration,
    with_public: bool,
) -> Result<bool, String> {
    if key.symlink_metadata().is_ok() {
        return Ok(false);
    }
    let dir = key
        .parent()
        .filter(|d| d.is_dir())
        .ok_or_else(|| format!("{} has no directory", key.display()))?;
    let tmp = tempfile::Builder::new()
        .prefix(".mios-ssh-ca-")
        .tempdir_in(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let fresh = tmp.path().join("key");
    run_bounded(
        Command::new("ssh-keygen")
            .args(["-q", "-t", key_type, "-N", "", "-C", comment, "-f"])
            .arg(&fresh),
        timeout,
    )?;
    match std::fs::hard_link(&fresh, key) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(format!("{}: {e}", key.display())),
    }
    if with_public {
        let public = PathBuf::from(format!("{}.pub", key.display()));
        match std::fs::hard_link(tmp.path().join("key.pub"), &public) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", public.display())),
        }
    }
    Ok(true)
}

fn pubkey_of(key_file: &Path, init_cmd: &str, timeout: Duration) -> Result<(), String> {
    let out = run_bounded(
        Command::new("ssh-keygen").arg("-y").arg("-f").arg(key_file),
        timeout,
    )
    .map_err(|e| {
        format!(
            "cannot read {} ({e}); run `mios-ssh-ca {init_cmd}` first",
            key_file.display()
        )
    })?;
    let line = String::from_utf8_lossy(&out);
    println!("{}", line.trim());
    Ok(())
}

fn pubkey(cfg: &Config) -> Result<(), String> {
    pubkey_of(&cfg.key_file, "init", keygen_timeout(cfg))
}

fn pubkey_host(cfg: &Config) -> Result<(), String> {
    pubkey_of(
        &cfg.host_ca.key_file,
        "init-host",
        cfg.host_ca.limits.read_timeout,
    )
}

fn serve(cfg: &Config) -> Result<(), String> {
    if !cfg.enabled && !cfg.host_ca.enabled {
        eprintln!("mios-ssh-ca: [ssh.ca].enabled and [ssh.host_ca].enabled are false; not serving");
        return Ok(());
    }
    let ts = Tailscale {
        timeout: cfg.limits.read_timeout.max(cfg.host_ca.limits.read_timeout),
    };
    let (me, self_user) = parse_self(&ts.status()?)?;
    let serve_user = cfg.enabled && me.eq_ignore_ascii_case(&cfg.signer);
    let serve_host = cfg.host_ca.enabled && me.eq_ignore_ascii_case(&cfg.host_ca.signer);
    if !serve_user && !serve_host {
        eprintln!("mios-ssh-ca: this node is {me:?}, not the signer; not serving",);
        return Ok(());
    }
    if serve_user && !cfg.key_file.is_file() {
        return Err(format!(
            "{} is absent; run `mios-ssh-ca init` on the signer",
            cfg.key_file.display()
        ));
    }
    if serve_host && !cfg.host_ca.key_file.is_file() {
        return Err(format!(
            "{} is absent; run `mios-ssh-ca init-host` on the signer",
            cfg.host_ca.key_file.display()
        ));
    }
    let ip = ts.ipv4()?;
    let listener = TcpListener::bind(SocketAddr::from((ip, cfg.port)))
        .map_err(|e| format!("bind {ip}:{}: {e}", cfg.port))?;
    let bound = listener
        .local_addr()
        .map_err(|e| format!("bind {ip}:{}: {e}", cfg.port))?;
    if serve_user {
        eprintln!("mios-ssh-ca: serving {ROUTE} on {bound}");
    }
    if serve_host {
        eprintln!("mios-ssh-ca: serving {HOST_ROUTE} on {bound}");
    }
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => handle(stream, cfg, &ts, self_user),
            Err(e) => eprintln!("mios-ssh-ca: accept: {e}"),
        }
    }
    Ok(())
}

/// Bounds the whole request, not each read: a peer trickling one byte per
/// interval still runs out of time.
struct DeadlineReader<'a> {
    stream: &'a TcpStream,
    deadline: Instant,
}

impl Read for DeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        (&mut &*self.stream).read(buf)
    }
}

fn handle(stream: TcpStream, cfg: &Config, ts: &Tailscale, self_user: i64) {
    let _ = stream.set_write_timeout(Some(cfg.limits.read_timeout));
    let mut node = None;
    let result = issue(&stream, cfg, ts, self_user, &mut node);
    let who = node.as_deref().unwrap_or("an unidentified peer");
    let (status, body) = match result {
        Ok((body, key_id)) => {
            eprintln!("mios-ssh-ca: issued {key_id} to {who}");
            (200, body)
        }
        Err(e) => {
            eprintln!("mios-ssh-ca: refused {who}: {}", e.code);
            (e.status, e.body())
        }
    };
    respond(stream, status, &body, cfg.limits.max_body_bytes);
}

fn issue(
    stream: &TcpStream,
    cfg: &Config,
    ts: &Tailscale,
    self_user: i64,
    node: &mut Option<String>,
) -> Result<(Value, String), ApiError> {
    let max_head = cfg
        .limits
        .max_header_bytes
        .max(cfg.host_ca.limits.max_header_bytes);
    let max_timeout = cfg.limits.read_timeout.max(cfg.host_ca.limits.read_timeout);
    let mut reader = DeadlineReader {
        stream,
        deadline: Instant::now() + max_timeout,
    };
    let head = read_head(&mut reader, max_head)?;
    let is_host = match head.path.as_str() {
        p if p == ROUTE && cfg.enabled => false,
        p if p == HOST_ROUTE && cfg.host_ca.enabled => true,
        _ => {
            return Err(ApiError::new(
                404,
                "not_found",
                "unknown certificate endpoint",
            ));
        }
    };
    if head.method != "POST" {
        return Err(ApiError::new(405, "method_not_allowed", "use POST"));
    }
    let peer_ip = stream
        .peer_addr()
        .map_err(|_| ApiError::new(403, "unidentified_peer", "the caller's address is unknown"))?
        .ip()
        .to_string();
    let unidentified = || {
        ApiError::new(
            403,
            "unidentified_peer",
            "the caller is not a node of this tailnet",
        )
    };
    let peer = ts
        .whois(&peer_ip)
        .ok()
        .and_then(|w| parse_whois(&w).ok())
        .ok_or_else(unidentified)?;
    if mios_ssh_ca::valid_label(&peer.name) {
        *node = Some(peer.name.clone());
    }
    let (glob, tags, max_body, key_file, validity_s) = if is_host {
        (
            &cfg.host_ca.hostname_glob,
            &cfg.host_ca.trusted_tags,
            cfg.host_ca.limits.max_body_bytes,
            &cfg.host_ca.key_file,
            cfg.host_ca.validity_s,
        )
    } else {
        (
            &cfg.hostname_glob,
            &cfg.trusted_tags,
            cfg.limits.max_body_bytes,
            &cfg.key_file,
            cfg.validity_s,
        )
    };
    authorize(&peer, self_user, glob, tags)?;
    let body = read_body(&mut reader, &head, max_body)?;
    let key = parse_request_body(&body)?;

    let work = tempfile::Builder::new()
        .prefix("mios-ssh-ca-")
        .tempdir()
        .map_err(|_| ApiError::new(500, "server_error", "no scratch directory"))?;
    let key_path = work.path().join("key.pub");
    std::fs::write(&key_path, format!("{key}\n"))
        .map_err(|_| ApiError::new(500, "server_error", "could not stage the key"))?;
    accepted_key(&key_path, cfg)?;

    let state_dir = key_file.parent().unwrap_or(Path::new("/"));
    let issued_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if is_host {
        let principals = host_principals(&peer)?;
        let serial = next_serial_file(state_dir, "host-serial").map_err(|e| {
            eprintln!("mios-ssh-ca: host-serial: {e}");
            ApiError::new(500, "server_error", "the serial could not be reserved")
        })?;
        let key_id = format!("{}-host-{serial}", peer.name);
        let certificate = sign_host(cfg, &key_path, &key_id, &principals, serial)?;
        Ok((
            json!({
                "certificate": certificate,
                "principals": principals,
                "valid_before": issued_at + validity_s,
                "key_id": key_id,
            }),
            key_id,
        ))
    } else {
        let serial = next_serial(state_dir).map_err(|e| {
            eprintln!("mios-ssh-ca: serial: {e}");
            ApiError::new(500, "server_error", "the serial could not be reserved")
        })?;
        let key_id = format!("{}-{serial}", peer.name);
        let certificate = sign(cfg, &key_path, &key_id, serial)?;
        Ok((
            json!({
                "certificate": certificate,
                "principals": [cfg.principal],
                "valid_before": issued_at + validity_s,
                "key_id": key_id,
            }),
            key_id,
        ))
    }
}

/// ssh-keygen must read the line as a plain public key, not a certificate.
fn accepted_key(path: &Path, cfg: &Config) -> Result<(), ApiError> {
    let out = run_bounded(
        Command::new("ssh-keygen").arg("-l").arg("-f").arg(path),
        keygen_timeout(cfg),
    )
    .map_err(|_| {
        ApiError::new(
            400,
            "invalid_public_key",
            "ssh-keygen does not read public_key as a key",
        )
    })?;
    if String::from_utf8_lossy(&out).contains("-CERT)") {
        return Err(ApiError::new(
            400,
            "certificate_not_key",
            "a certificate was sent; send the plain public key",
        ));
    }
    Ok(())
}

fn sign_host(
    cfg: &Config,
    key_path: &Path,
    key_id: &str,
    principals: &[String],
    serial: u64,
) -> Result<String, ApiError> {
    let failed = |e: String| {
        eprintln!("mios-ssh-ca: host signing failed: {e}");
        ApiError::new(
            500,
            "server_error",
            "the host certificate could not be signed",
        )
    };
    let joined = principals.join(",");
    run_bounded(
        Command::new("ssh-keygen")
            .arg("-q")
            .arg("-s")
            .arg(&cfg.host_ca.key_file)
            .arg("-h")
            .args(["-I", key_id, "-n", &joined])
            .arg("-V")
            .arg(format!("+{}s", cfg.host_ca.validity_s))
            .arg("-z")
            .arg(serial.to_string())
            .arg(key_path),
        cfg.host_ca.limits.read_timeout,
    )
    .map_err(failed)?;
    let cert_path = key_path.with_file_name("key-cert.pub");
    let cert = std::fs::read_to_string(&cert_path).map_err(|e| failed(e.to_string()))?;
    Ok(cert.trim().to_string())
}

fn sign(cfg: &Config, key_path: &Path, key_id: &str, serial: u64) -> Result<String, ApiError> {
    let failed = |e: String| {
        eprintln!("mios-ssh-ca: signing failed: {e}");
        ApiError::new(500, "server_error", "the certificate could not be signed")
    };
    run_bounded(
        Command::new("ssh-keygen")
            .arg("-q")
            .arg("-s")
            .arg(&cfg.key_file)
            .args(["-I", key_id, "-n", &cfg.principal])
            .arg("-V")
            .arg(format!("+{}s", cfg.validity_s))
            .args(["-O", "clear", "-O", "permit-pty", "-z"])
            .arg(serial.to_string())
            .arg(key_path),
        keygen_timeout(cfg),
    )
    .map_err(failed)?;
    let cert_path = key_path.with_file_name("key-cert.pub");
    let cert = std::fs::read_to_string(&cert_path).map_err(|e| failed(e.to_string()))?;
    Ok(cert.trim().to_string())
}

fn respond(mut stream: TcpStream, status: u16, body: &Value, drain_limit: usize) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Content Too Large",
        431 => "Request Header Fields Too Large",
        _ => "Internal Server Error",
    };
    let body = body.to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.flush();
    // Half-close, then drain what the peer is still sending (bounded): closing
    // with unread bytes makes the kernel answer RST, and a refused client
    // would lose the error object before reading it.
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let mut sink = [0u8; 4096];
    let mut drained = 0usize;
    while drained < drain_limit {
        match stream.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(n) => drained += n,
        }
    }
}

/// `mesh-identity`: this node's mesh SSH trust (mesh.rs) from the vendor and host tiers, run as
/// root (mios-ssh-mesh-identity.service). Prints what it changed, never key material.
fn mesh_identity(root: Option<&Path>, rest: &[String]) -> Result<(), String> {
    let quiet = match rest {
        [] => false,
        [flag] if flag == "--quiet" => true,
        _ => return Err(USAGE.into()),
    };
    let doc = mios_resolver::resolve_below_user(root).map_err(|e| e.to_string())?;
    let base = root.unwrap_or(Path::new("/"));
    let wsl =
        mios_service_core::remote_avail::HostFacts::probe(&base.join("sys"), &base.join("proc"))
            .wsl;
    // The name the web terminal hop trusts this guest's host key under: its kernel hostname.
    let hostname = if base == Path::new("/") {
        std::fs::read_to_string("/proc/sys/kernel/hostname")
    } else {
        std::fs::read_to_string(base.join("etc/hostname"))
    }
    .unwrap_or_default();
    let hostname = hostname.trim();
    let plan = mesh::Plan::from_doc(&doc, base, wsl, hostname)?;
    let account = mesh::Account::lookup(&plan.login)?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let login = |identity: &Path, comment: &str, extra: &[String]| {
        mesh::spawn_login(&exe, &account, identity, &plan.key_type, comment, extra)
    };
    let report = mesh::root_step(&plan, &account, hostname, &login)?;
    for line in &report {
        println!("mios-ssh-ca: {line}");
    }
    if report.is_empty() && !quiet {
        println!("mios-ssh-ca: the mesh SSH trust is current");
    }
    Ok(())
}

/// `mesh-share`: this node's public half of the mesh SSH trust as a host-tier TOML table
/// ([ssh.mesh.peers.<node>]: the login's mesh identity, this sshd's host key, the names and
/// port the other nodes dial it by). Saved on every other node as its own file under
/// /etc/mios/mios.d/, the next `mesh-identity` there authorizes the identity and trusts the
/// host key. Public keys only: no private key is read or printed.
fn mesh_share(root: Option<&Path>) -> Result<(), String> {
    let doc = mios_resolver::resolve_below_user(root).map_err(|e| e.to_string())?;
    let base = root.unwrap_or(Path::new("/"));
    let wsl =
        mios_service_core::remote_avail::HostFacts::probe(&base.join("sys"), &base.join("proc"))
            .wsl;
    let hostname = std::fs::read_to_string(if base == Path::new("/") {
        PathBuf::from("/proc/sys/kernel/hostname")
    } else {
        base.join("etc/hostname")
    })
    .unwrap_or_default();
    let hostname = hostname.trim();
    let plan = mesh::Plan::from_doc(&doc, base, wsl, hostname)?;
    let account = mesh::Account::lookup(&plan.login)?;
    let identity = plan.identity_in(&account.home);
    let public = |path: PathBuf| -> Result<String, String> {
        let text = std::fs::read_to_string(&path).map_err(|e| {
            format!(
                "{}: {e} (run mios-ssh-ca mesh-identity first)",
                path.display()
            )
        })?;
        mesh::peer_key(text.trim())
            .ok_or_else(|| format!("{} is not one public key", path.display()))
    };
    let login_key = public(identity.with_extension(match identity.extension() {
        Some(ext) => format!("{}.pub", ext.to_string_lossy()),
        None => "pub".into(),
    }))?;
    let host_key = public(plan.host_keys_dir.join("ssh_host_ed25519_key.pub"))?;
    let settings = mios_service_core::tailnet::Settings::from_doc(&doc, wsl)?;
    let view = mios_service_core::tailnet::View::discover(&settings);
    let reach = view.reach();
    let suffix = doc
        .get("guacamole")
        .and_then(|g| g.get("guest_suffix"))
        .and_then(toml::Value::as_str)
        .unwrap_or_default();
    let port = doc
        .get("terminal")
        .and_then(|t| t.get("sessions"))
        .and_then(|s| s.get("ssh_port"))
        .and_then(toml::Value::as_integer)
        .unwrap_or(22);
    let mut table = toml::Table::new();
    table.insert("login_key".into(), login_key.into());
    table.insert("host_key".into(), host_key.into());
    // A WSL guest is dialled on its Windows host's address and checked by its own name
    // (HostKeyAlias "<host><guest_suffix>", the selector's name for it): no names, no port.
    let node = if plan.guest_alias.is_some() {
        format!("{}{suffix}", reach.host)
    } else {
        let mut names: Vec<toml::Value> = Vec::new();
        if let Some(own) = view.own() {
            if let Some(dns) = own.get("DNSName").and_then(serde_json::Value::as_str) {
                let dns = dns.trim_end_matches('.');
                if !dns.is_empty() {
                    names.push(dns.into());
                }
            }
            for ip in own
                .get("TailscaleIPs")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
            {
                names.push(ip.into());
            }
        }
        table.insert("names".into(), names.into());
        table.insert("port".into(), port.into());
        if reach.host.is_empty() {
            hostname.to_owned()
        } else {
            reach.host.clone()
        }
    };
    if node.is_empty() || !mios_ssh_ca::valid_label(&node) {
        return Err(format!(
            "this node has no plain name to share under ({node:?})"
        ));
    }
    let mut peers = toml::Table::new();
    peers.insert(node.clone(), table.into());
    let mut mesh = toml::Table::new();
    mesh.insert("peers".into(), peers.into());
    let mut ssh = toml::Table::new();
    ssh.insert("mesh".into(), mesh.into());
    let mut doc_out = toml::Table::new();
    doc_out.insert("ssh".into(), ssh.into());
    println!(
        "# mios-ssh-ca mesh-share of {node}: save on every OTHER MiOS node as\n# /etc/mios/mios.d/45-mesh-peer-{node}.toml, then run: systemctl start mios-ssh-mesh-identity\n{}",
        toml::to_string(&doc_out).map_err(|e| e.to_string())?
    );
    Ok(())
}

/// `mesh-login`: the login's half of `mesh-identity`, run as the login (mesh.rs login_step).
fn mesh_login(rest: &[String]) -> Result<(), String> {
    let (mut identity, mut key_type, mut comment, mut extra) = (None, None, None, Vec::new());
    let mut args = rest.iter();
    while let Some(flag) = args.next() {
        let value = args.next().ok_or(USAGE)?.clone();
        match flag.as_str() {
            "--identity" => identity = Some(PathBuf::from(value)),
            "--key-type" => key_type = Some(value),
            "--comment" => comment = Some(value),
            "--authorize" => extra.push(value),
            _ => return Err(USAGE.into()),
        }
    }
    let (Some(identity), Some(key_type), Some(comment)) = (identity, key_type, comment) else {
        return Err(USAGE.into());
    };
    if !identity.is_absolute() {
        return Err("--identity must be an absolute path".into());
    }
    for line in mesh::login_step(&identity, &key_type, &comment, &extra)? {
        println!("{line}");
    }
    Ok(())
}
