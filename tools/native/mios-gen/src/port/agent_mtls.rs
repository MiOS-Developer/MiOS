// AI-hint: Provisions the agent mTLS PKI set by [security.mtls]: a self-signed CA, kept across runs so exchanged trust holds, and a freshly issued client+server leaf.
// AI-related: usr/share/mios/security/README.md, tools/native/mios-gen/src/port/support.rs
use super::support;
use mios_service_core::headless::utc_stamp;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

pub const TOOLS: &[super::Tool] = &[("provision-agent-mtls.py", run)];

const CA_DAYS: i64 = 3650;

/// The signing configuration of both certificates; the leaf's name is appended. OpenSSL adds key identifiers unless told `none`.
const CONFIG: &str = "\
[ca]
default_ca = issue
[issue]
database = index
new_certs_dir = .
rand_serial = yes
policy = policy
[policy]
commonName = supplied
[req]
distinguished_name = dn
[dn]
[root]
basicConstraints = critical,CA:TRUE,pathlen:0
keyUsage = critical,digitalSignature,keyCertSign,cRLSign
subjectKeyIdentifier = none
authorityKeyIdentifier = none
[leaf]
basicConstraints = critical,CA:FALSE
subjectAltName = @names
extendedKeyUsage = clientAuth,serverAuth
subjectKeyIdentifier = none
authorityKeyIdentifier = none
[names]
";

struct Cfg {
    ca_cert: PathBuf,
    ca_key: PathBuf,
    cert: PathBuf,
    key: PathBuf,
    cn: String,
    days: i64,
}

fn filled(value: String) -> Option<String> {
    Some(value).filter(|v| !v.is_empty())
}

/// A variable that is not UTF-8 is an error: ignoring it would write the keys somewhere else.
fn env(name: &str) -> Result<Option<String>, String> {
    std::env::var_os(name)
        .map(|v| {
            v.into_string()
                .map_err(|v| format!("{name}={v:?} is not UTF-8"))
        })
        .transpose()
        .map(|v| v.and_then(filled))
}

/// Settings from the SSOT text; `dir` and `cn` are the environment's overrides.
fn settings(ssot: &str, dir: Option<String>, cn: Option<String>) -> Result<Cfg, String> {
    let ssot: toml::Value = toml::from_str(ssot).map_err(|e| e.to_string())?;
    // A quoted number or an unquoted name is taken for what it says.
    let set = |key| {
        let value = support::at(&ssot, &format!("security.mtls.{key}"))?;
        filled(
            value
                .as_str()
                .map_or_else(|| value.to_string(), String::from),
        )
    };
    let dir = dir.or(set("dir"));
    let dir = PathBuf::from(dir.unwrap_or_else(|| "/etc/mios/mtls".into()));
    let file = |key, name| set(key).map_or_else(|| dir.join(name), PathBuf::from);
    let hostname = || {
        let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        filled(name.trim().to_owned())
    };
    Ok(Cfg {
        ca_cert: file("ca_file", "ca.crt"),
        ca_key: dir.join("ca.key"),
        cert: file("cert_file", "agent.crt"),
        key: file("key_file", "agent.key"),
        cn: cn
            .or(set("common_name"))
            .or_else(hostname)
            .unwrap_or_else(|| "mios-agent".into()),
        days: match set("validity_days").map_or(Ok(0.0), |days| days.trim().parse::<f64>()) {
            Ok(0.0) => 825,
            Ok(days) => days as i64,
            Err(e) => return Err(format!("[security.mtls].validity_days: {e}")),
        },
    })
}

fn load() -> Result<Cfg, String> {
    let (dir, cn) = (env("MIOS_MTLS_DIR")?, env("MIOS_MTLS_CN")?);
    let path = env("MIOS_TOML")?.map_or_else(
        || support::root().join("usr/share/mios/mios.toml"),
        PathBuf::from,
    );
    let ssot = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Err(e.to_string()),
        text => Ok(text.unwrap_or_default()),
    };
    ssot.and_then(|text| settings(&text, dir, cn))
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn openssl(work: &Path, args: &[&str]) -> Result<(), String> {
    let out = Command::new("openssl")
        .args(args)
        .current_dir(work)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("openssl: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    Err(format!("openssl {}: {}", args[0], why.trim()))
}

/// `cn` for both -subj and a configuration value, which share the backslash escape.
fn escaped(cn: &str) -> Result<String, String> {
    if !cn.bytes().all(|b| (b' '..=b'~').contains(&b)) {
        return Err(format!("common name {cn:?} is not printable ASCII"));
    }
    Ok(cn.chars().fold(String::new(), |mut out, c| {
        if !c.is_ascii_alphanumeric() {
            out.push('\\');
        }
        out.push(c);
        out
    }))
}

/// Writes a new P-256 key and its certificate to `key` and `cert`, signed by `ca` (certificate,
/// key) or by itself.
fn issue(
    cn: &str,
    days: i64,
    ca: Option<(&Path, &Path)>,
    cert: &Path,
    key: &Path,
) -> Result<(), String> {
    if days < 0 {
        return Err(format!("validity_days {days} ends before it starts"));
    }
    let cn = escaped(cn)?;
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let work = dir.path();
    let config = format!("{CONFIG}DNS.1 = {cn}\n");
    for (name, text) in [("conf", config.as_str()), ("index", "")] {
        std::fs::write(work.join(name), text).map_err(|e| e.to_string())?;
    }
    let curve = "ec_paramgen_curve:P-256";
    openssl(
        work,
        &[
            "genpkey",
            "-algorithm",
            "EC",
            "-pkeyopt",
            curve,
            "-out",
            "key",
        ],
    )?;
    let subject = format!("/CN={cn}");
    openssl(
        work,
        &[
            "req", "-new", "-config", "conf", "-key", "key", "-subj", &subject, "-out", "csr",
        ],
    )?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();
    // A minute early, for a peer whose clock runs behind.
    let start = utc_stamp(now - 60).replace(['-', 'T', ':'], "");
    let days = days.to_string();
    let mut args = vec![
        "ca",
        "-batch",
        "-notext",
        "-config",
        "conf",
        "-md",
        "sha256",
        "-startdate",
        &start,
        "-days",
        &days,
        "-in",
        "csr",
        "-out",
        "cert",
        "-passin",
        "pass:",
    ];
    let absolute = |path: &Path| {
        std::path::absolute(path)
            .map(|p| p.display().to_string())
            .map_err(|e| format!("{}: {e}", path.display()))
    };
    let signer = ca
        .map(|(cert, key)| Ok::<_, String>((absolute(cert)?, absolute(key)?)))
        .transpose()?;
    match &signer {
        Some((cert, key)) => {
            args.extend(["-extensions", "leaf", "-cert", cert, "-keyfile", key]);
        }
        None => args.extend(["-extensions", "root", "-selfsign", "-keyfile", "key"]),
    }
    openssl(work, &args)?;
    install(&work.join("cert"), cert, 0o644)?;
    install(&work.join("key"), key, 0o600)
}

/// Copies `from` to `to`, whose mode is set before it holds anything.
fn install(from: &Path, to: &Path, mode: u32) -> Result<(), String> {
    let copy = || -> std::io::Result<()> {
        let data = std::fs::read(from)?;
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = std::fs::File::create(to)?;
        #[cfg(unix)]
        file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(mode))?;
        #[cfg(not(unix))]
        let _ = mode;
        file.write_all(&data)
    };
    copy().map_err(|e| format!("{}: {e}", to.display()))
}

/// Issues the leaf, minting the CA first when there is none; says whether it did.
fn provision(cfg: &Cfg) -> Result<bool, String> {
    let minted = !(cfg.ca_cert.exists() && cfg.ca_key.exists());
    if minted {
        issue("MiOS Agent CA", CA_DAYS, None, &cfg.ca_cert, &cfg.ca_key)?;
    }
    let ca = Some((cfg.ca_cert.as_path(), cfg.ca_key.as_path()));
    issue(&cfg.cn, cfg.days, ca, &cfg.cert, &cfg.key)?;
    Ok(minted)
}

fn run(_: &[String]) -> i32 {
    if let Err(e) = openssl(Path::new("."), &["version"]) {
        eprintln!("[mtls] {e} -- install openssl where the agent runs, then re-run.");
        return 2;
    }
    match load().and_then(|cfg| provision(&cfg).map(|minted| (cfg, minted))) {
        Ok((cfg, minted)) => {
            let ca = if minted { "minted" } else { "reused" };
            println!("[mtls] CA {ca}: {}", cfg.ca_cert.display());
            println!(
                "[mtls] agent cert (CN={}, {}d): {}",
                cfg.cn,
                cfg.days,
                cfg.cert.display()
            );
            println!(
                "[mtls] share ca.crt with peers; configure the reverse proxy to require \
                 client certs (see usr/share/mios/security/README.md)."
            );
            0
        }
        Err(e) => {
            eprintln!("[mtls] {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(dir: &Path, ssot: &str) -> Cfg {
        settings(ssot, Some(dir.display().to_string()), None).unwrap()
    }

    #[test]
    fn settings_fall_back_as_documented() {
        let c = settings("", None, Some("a".into())).unwrap();
        assert_eq!(c.ca_cert, Path::new("/etc/mios/mtls/ca.crt"));
        assert_eq!((c.cn.as_str(), c.days), ("a", 825));

        let ssot = "[security.mtls]\ndir = '/d'\ncommon_name = 'b'\nvalidity_days = 30\nca_file = '/org/ca.pem'\n";
        let c = settings(ssot, None, None).unwrap();
        assert_eq!(c.ca_cert, Path::new("/org/ca.pem"));
        assert_eq!(c.ca_key, Path::new("/d/ca.key"));
        assert_eq!((c.cn.as_str(), c.days), ("b", 30));

        for (set, cn, days) in [
            ("common_name = 7\nvalidity_days = '30'", "7", 30),
            ("common_name = 'c'\nvalidity_days = 30.9", "c", 30),
            ("common_name = 'c'\nvalidity_days = ''", "c", 825),
        ] {
            let c = settings(&format!("[security.mtls]\n{set}"), None, None).unwrap();
            assert_eq!((c.cn.as_str(), c.days), (cn, days));
        }
        for bad in ["bad = = 1", "security.mtls.validity_days = 'x'"] {
            assert!(settings(bad, None, None).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_leaf_chains_to_a_ca_that_outlives_the_run() {
        let dir = tempfile::tempdir().unwrap();
        // Characters that mean something to -subj or to a configuration file.
        let cn = r#"a/b,c+d=$e # f;\"g"#;
        let ssot = format!("security.mtls.common_name = '{cn}'");
        let cfg = cfg(&dir.path().join("new"), &ssot);
        assert_eq!(provision(&cfg), Ok(true));
        let ca = std::fs::read(&cfg.ca_cert).unwrap();
        let leaf = std::fs::read(&cfg.cert).unwrap();
        assert_eq!(provision(&cfg), Ok(false));
        assert_eq!(std::fs::read(&cfg.ca_cert).unwrap(), ca);
        assert_ne!(std::fs::read(&cfg.cert).unwrap(), leaf);

        let verify = Command::new("openssl")
            .args(["verify", "-purpose", "sslclient", "-CAfile"])
            .args([&cfg.ca_cert, &cfg.cert])
            .output()
            .unwrap();
        assert!(verify.status.success(), "{verify:?}");

        #[cfg(unix)]
        for (path, want) in [
            (&cfg.ca_cert, 0o644),
            (&cfg.ca_key, 0o600),
            (&cfg.cert, 0o644),
            (&cfg.key, 0o600),
        ] {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, want, "{}", path.display());
        }
        let plain = "multiline,-esc_ctrl,-esc_msb";
        let subject = Command::new("openssl")
            .args(["x509", "-noout", "-subject", "-nameopt", plain, "-in"])
            .arg(&cfg.cert)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(subject.stdout).unwrap(),
            format!("subject=\n    commonName                = {cn}\n")
        );
        let extensions = |cert: &Path| {
            let names = "basicConstraints,keyUsage,extendedKeyUsage,subjectAltName";
            let out = Command::new("openssl")
                .args(["x509", "-noout", "-ext", names, "-in"])
                .arg(cert)
                .output()
                .unwrap();
            let text = String::from_utf8(out.stdout).unwrap();
            text.lines()
                .map(|l| l.trim().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            extensions(&cfg.ca_cert),
            [
                "X509v3 Basic Constraints: critical",
                "CA:TRUE, pathlen:0",
                "X509v3 Key Usage: critical",
                "Digital Signature, Certificate Sign, CRL Sign",
            ]
        );
        assert_eq!(
            extensions(&cfg.cert),
            [
                "X509v3 Basic Constraints: critical",
                "CA:FALSE",
                "X509v3 Subject Alternative Name:",
                &format!("DNS:{cn}"),
                "X509v3 Extended Key Usage:",
                "TLS Web Client Authentication, TLS Web Server Authentication",
            ]
        );
    }

    #[test]
    fn a_refused_leaf_leaves_only_the_ca() {
        let dir = tempfile::tempdir().unwrap();
        for (ssot, why) in [
            (
                "security.mtls.validity_days = -3",
                "validity_days -3 ends before it starts",
            ),
            (
                "security.mtls.common_name = 'h\u{e9}'",
                "common name \"h\u{e9}\" is not printable ASCII",
            ),
        ] {
            let cfg = cfg(dir.path(), ssot);
            assert_eq!(provision(&cfg).unwrap_err(), why);
            assert!(cfg.ca_key.exists() && !cfg.cert.exists() && !cfg.key.exists());
        }
    }
}
