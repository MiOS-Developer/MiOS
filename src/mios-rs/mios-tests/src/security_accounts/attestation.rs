// AI-hint: Tests of machine attestation, enrolment and sealed secrets, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/security_accounts.rs
use crate::support::*;
use serde_json::{json, Value};
use std::{
    error::Error,
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::{symlink, PermissionsExt},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const CASES: &[Case] = &[
    (
        "attest: a quote is judged on the command line",
        judges_quotes,
    ),
    (
        "attest: the daemon issues a challenge and judges the answer",
        daemon,
    ),
    (
        "attest: the unit stays off until Keylime",
        attest_unit_is_off,
    ),
    (
        "attest: systemd can parse the unit",
        systemd_parses_the_unit,
    ),
    ("blade: declared blades become admission manifests", blades),
    ("blade: a bad declaration is refused", bad_blades),
    (
        "secret: stored privately, given only to a private descriptor",
        secrets,
    ),
    ("secret: never given to a terminal", secret_on_a_terminal),
    ("secret: the scan refuses leaked credentials", secret_scan),
    (
        "mok: keys come from the settings and are made once",
        mok_keys,
    ),
    ("mok: the scripts report and queue a key", mok_enrolment),
    ("mok: enrolling the ublue key", mok_ublue),
    ("mok: settings are complete and required", mok_settings),
    (
        "security-enroll: fails closed and leaves one audit line",
        security_enroll,
    ),
    (
        "security-enroll: clevis settings match the script",
        clevis_settings,
    ),
];
#[test]
fn attestation() {
    table(CASES);
}

const EK: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const OTHER_EK: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

/// Mock blades, and nothing written to this machine's /var/lib/mios.
fn attest(command: &str) -> Run {
    miosd("mios-attest-server").args([command, "--mock", "--dry-run"])
}
fn quote(nonce: &str, tamper: &str) -> Result<String, Box<dyn Error>> {
    attest("generate-quote")
        .args(["blade-mock-01", nonce, "--tamper", tamper])
        .ok()
}

fn judges_quotes() -> Check {
    miosd("mios-attest-server").args(["--help"]).ok()?;
    has(
        &attest("status").ok()?,
        &["RATS Attestation Registry Status", "blade-mock-01"],
    )?;
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("quote.json");
    let file = file.to_str().unwrap();
    let good = "a1b2c3d4".repeat(8);
    for (id, tamper, nonce, why) in [
        ("blade-mock-01", "none", good.as_str(), ""),
        (
            "blade-mock-01",
            "signature",
            &good,
            "Invalid quote signature",
        ),
        ("blade-mock-01", "pcr", &good, "baseline mismatch"),
        ("blade-mock-01", "digest", &good, "Tampered PCR digest"),
        ("blade-mock-01", "none", &"9".repeat(64), "Nonce mismatch"),
        ("blade-999", "none", &good, "not enrolled"),
    ] {
        attest("generate-quote")
            .args(["blade-mock-01", &good, "--tamper", tamper, "--output", file])
            .ok()?;
        let verdict = attest("verify-quote").args([id, file, nonce]);
        if why.is_empty() {
            let keys = [
                "Verdict: APPROVED",
                "headscale_preauth_key",
                "k3s_join_token",
            ];
            has(&verdict.ok()?, &keys)?;
        } else {
            has(&verdict.refused(why)?, &["QUARANTINED"])?;
        }
    }
    Ok(())
}

struct Daemon(Child, u16);
impl Drop for Daemon {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}
impl Daemon {
    fn start() -> Result<Daemon, Box<dyn Error>> {
        let end = Instant::now() + Duration::from_secs(60);
        while Instant::now() < end {
            // Another program can take the port before the daemon does; then it exits and the next one is tried.
            let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
            let child = Command::new("bash")
                .current_dir(repo())
                .args(["tools/lib/miosd.sh", "mios-attest-server", "serve"])
                .args(["--mock", "--dry-run", "--host", "127.0.0.1", "--port"])
                .arg(port.to_string())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            let mut daemon = Daemon(child, port);
            while Instant::now() < end && daemon.0.try_wait()?.is_none() {
                if let Ok((200, reply)) = daemon.ask("GET", "/health", &Value::Null) {
                    has(&reply.to_string(), &["mios-attest-server"])?;
                    return Ok(daemon);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        Err("the daemon never answered /health".into())
    }
    fn ask(&self, method: &str, path: &str, body: &Value) -> Result<(u16, Value), Box<dyn Error>> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.1))?;
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        let body = body.to_string();
        let size = body.len();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nContent-Length: {size}\r\n\r\n{body}"
        )?;
        let mut reply = String::new();
        stream.read_to_string(&mut reply)?;
        let (head, body) = reply.split_once("\r\n\r\n").ok_or("no reply")?;
        let status = head.split(' ').nth(1).ok_or("no status")?.parse()?;
        Ok((status, serde_json::from_str(body)?))
    }
}

fn daemon() -> Check {
    let daemon = Daemon::start()?;
    let blade = json!({"blade_id": "blade-mock-01"});
    let (status, challenge) = daemon.ask("POST", "/v1/attest/challenge", &blade)?;
    let nonce = challenge["nonce"].as_str().unwrap_or_default();
    assert!(status == 200 && nonce.len() >= 32, "{status} {challenge}");
    for (tamper, code, verdict) in [("signature", 403, "QUARANTINED"), ("none", 200, "APPROVED")] {
        let quote: Value = serde_json::from_str(&quote(nonce, tamper)?)?;
        let answer = json!({"blade_id": "blade-mock-01", "nonce": nonce, "quote": quote});
        let (status, reply) = daemon.ask("POST", "/v1/attest/verify", &answer)?;
        assert_eq!(
            (status, &reply["verdict"]),
            (code, &json!(verdict)),
            "{reply}"
        );
        for key in ["headscale_preauth_key", "k3s_join_token"] {
            assert_eq!(reply[key].is_string(), code == 200, "{tamper}: {key}");
        }
    }
    Ok(())
}

const ATTEST_UNIT: &str = "usr/lib/systemd/system/mios-attest.service";

fn attest_unit_is_off() -> Check {
    let unit = text(ATTEST_UNIT);
    let gate = "ConditionPathExists=/usr/share/doc/mios/keylime-ready";
    let off = |unit: &str| {
        unit_values(unit, "Unit", "ConditionPathExists") == [gate.split_once('=').unwrap().1]
            && !unit.lines().any(|line| line.trim().starts_with("WantedBy"))
    };
    assert!(off(unit), "{unit}");
    let ungated = unit.replace(gate, "");
    for planted in [
        format!("{ungated}\n[Install]\n{gate}\n"),
        unit.replace("[Unit]", "[Unit]\nConditionPathExists=/etc/mios/other"),
        format!("{unit}\n[Install]\nWantedBy=multi-user.target\n"),
        ungated,
    ] {
        assert!(!off(&planted), "{planted}");
    }
    for (key, value) in [
        ("ExecStart", "/usr/libexec/mios/mios-attest-server serve"),
        ("Restart", "always"),
        ("StandardOutput", "journal"),
    ] {
        assert_eq!(unit_values(unit, "Service", key), [value]);
    }
    let program = fs::read_link(repo().join("usr/libexec/mios/mios-attest-server"))?;
    assert_eq!(program, Path::new("../../bin/miosd"));
    Ok(())
}

fn systemd_parses_the_unit() -> Check {
    if !installed("systemd-analyze") {
        return skip("systemd-analyze is missing");
    }
    let complaints = |unit: &Path| -> Result<usize, Box<dyn Error>> {
        let done = run("systemd-analyze")
            .args(["verify"])
            .args([unit])
            .done()?;
        let about = unit.display().to_string();
        let said = done.err.lines();
        Ok(said.filter(|line| line.starts_with(&about)).count())
    };
    let dir = tempfile::tempdir()?;
    let broken = dir.path().join("broken.service");
    write(&broken, &format!("{}\nNoSuchKey=1\n", text(ATTEST_UNIT)));
    assert_eq!(complaints(&repo().canonicalize()?.join(ATTEST_UNIT))?, 0);
    assert_eq!(complaints(&broken)?, 1);
    Ok(())
}

const BLADES: &str = r#"[cluster.blades.blade-compute-01]
architecture = "x86_64"
mac = "52:54:00:12:34:56"
serial = "SN-1"
wireguard_ip = "10.42.0.10/24"
wireguard_pubkey = "3cE4Wl5k5yQeM/9p2h+o0+o5k/3j1w4h8y1m8x0n4u8="
ek_fingerprint = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
roles = ["compute", "worker"]
pcr_baselines = { 0 = "0000000000000000000000000000000000000000000000000000000000000000", 7 = "7777777777777777777777777777777777777777777777777777777777777777", 11 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }
[cluster.blades.blade-storage-02]
architecture = "aarch64"
mac = "52:54:00:ab:cd:ef"
serial = "SN-2"
wireguard_ip = "10.42.0.12/24"
ek_fingerprint = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
roles = ["storage"]
"#;

fn blades() -> Check {
    let enroll = |args: &[&str]| miosd("mios-blade-enroll").args(args);
    let dir = tempfile::tempdir()?;
    let path = |name: &str| dir.path().join(name).display().to_string();
    let config = path("blades.toml");
    fs::write(&config, BLADES)?;
    has(
        &enroll(&["--help"]).ok()?,
        &["Declarative SSOT blade pre-enrollment registry"],
    )?;
    enroll(&["status", "--config", "usr/share/mios/mios.toml"]).ok()?;

    for (from, first, second) in [
        (
            &["--config", &config][..],
            "blade-compute-01",
            "blade-storage-02",
        ),
        (&["--mock"], "blade-mock-01", "blade-mock-02"),
    ] {
        has(&enroll(&["status"]).args(from).ok()?, &[first, second])?;
        let count = "Successfully parsed and validated 2 blade declaration(s)";
        let parsed = enroll(&["parse"]).args(from).ok()?;
        has(&parsed, &[count, first, second])?;
        let verify = |ek: &str| enroll(&["verify-ek", first, ek]).args(from);
        has(&verify(EK).ok()?, &["[OK] TPM EK fingerprint verified"])?;
        verify(OTHER_EK).refused("TPM EK fingerprint mismatch")?;
        verify("*").refused("strictly forbidden")?;
        let out = path(first);
        enroll(&["manifest-all", "--dir", &out]).args(from).ok()?;
        for id in [first, second] {
            assert!(Path::new(&out).join(format!("{id}.json")).is_file(), "{id}");
        }
    }

    let out = path("deep/one.json");
    enroll(&["manifest", "blade-compute-01", "--output", &out])
        .args(["--config", &config])
        .ok()?;
    let made: Value = serde_json::from_str(&fs::read_to_string(out)?)?;
    let baselines = json!({"0": "0".repeat(64), "7": "7".repeat(64), "11": "a".repeat(64)});
    for (field, want) in [
        ("/blade_id", json!("blade-compute-01")),
        ("/status", json!("pre-enrolled")),
        ("/admission_verdict", json!("APPROVED")),
        ("/hardware/architecture", json!("x86_64")),
        ("/hardware/mac_address", json!("52:54:00:12:34:56")),
        ("/security/tpm_ek_fingerprint", json!(EK)),
        ("/security/allowed_pcr_baselines", baselines),
        ("/authorized_roles", json!(["compute", "worker"])),
    ] {
        assert_eq!(made.pointer(field), Some(&want), "{field}");
    }
    assert!(made["created_at"].is_string());
    Ok(())
}

fn bad_blades() -> Check {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("blades.toml");
    let key = format!("ek_fingerprint = \"{EK}\"\n");
    for (good, bad, why) in [
        (
            key.as_str(),
            "ek_fingerprint = \"*\"\n",
            "Wildcard ('*') TPM EK certificates or fingerprints are strictly forbidden",
        ),
        (
            &key,
            "ek_fingerprint = \"\"\n",
            "missing required TPM EK fingerprint",
        ),
        (&key, "", "missing required TPM EK fingerprint"),
        ("12:34:56", "12:34:ZZ", "Invalid MAC address format"),
    ] {
        assert!(BLADES.contains(good));
        write(&config, &BLADES.replace(good, bad));
        miosd("mios-blade-enroll")
            .args(["parse", "--config"])
            .args([&config])
            .refused(why)?;
    }
    Ok(())
}

/// A link that starts miosd as one of the programs built into it, as the image ships them.
fn built_in(dir: &Path, program: &str) -> std::path::PathBuf {
    // native.sh ends in `exec PATH`; here that only names the path.
    let find = "exec() { readlink -f \"$1\"; exit; }; . tools/lib/native.sh miosd";
    let miosd = run("bash").args(["-c", find]).ok().unwrap();
    fs::create_dir_all(dir).unwrap();
    symlink(miosd.trim(), dir.join(program)).unwrap();
    dir.join(program)
}

const SECRET: &str = "tok_live_sec_7894561230abcdef";
/// A command line that ends in `miosd secret`, with the file store in place of a running keyring.
fn secret(dir: &Path, shell: &str) -> Result<Run, Box<dyn Error>> {
    stand_in(dir, "secret-tool", "#!/bin/sh\nexit 1\n");
    let set = "secret set --service s --key k --value".split(' ');
    native("miosd")
        .args(set.chain([SECRET]))
        .env("XDG_RUNTIME_DIR", dir)
        .path_first(dir)
        .ok()?;
    let get = "bash tools/lib/native.sh miosd secret get --service s --key k";
    Ok(run("bash")
        .args(["-c", &shell.replace("GET", get)])
        .env("XDG_RUNTIME_DIR", dir)
        .path_first(dir))
}

fn secrets() -> Check {
    native("miosd").args(["secret", "--help"]).ok()?;
    let dir = tempfile::tempdir()?;
    let dir = dir.path();
    let given = secret(dir, "GET --fd 3 3>&1 >/dev/null")?.ok()?;
    assert_eq!(given, format!("{SECRET}\n"));
    let refused = secret(dir, "GET --fd 1")?.refused("stdio is never a secret channel")?;
    lacks(&refused, &[SECRET])?;
    for (path, mode) in [("mios/keyring/s", 0o700), ("mios/keyring/s/k", 0o600)] {
        let found = fs::metadata(dir.join(path))?.permissions().mode() & 0o777;
        assert_eq!(found, mode, "{path}: {found:o}");
    }
    Ok(())
}

fn secret_on_a_terminal() -> Check {
    if !installed("script") {
        return skip("script (util-linux) is missing");
    }
    let dir = tempfile::tempdir()?;
    let said = secret(dir.path(), "script -qec 'GET --fd 3 3>/dev/tty' /dev/null")?
        .refused("it is a terminal")?;
    lacks(&said, &[SECRET])
}

fn secret_scan() -> Check {
    let dir = tempfile::tempdir()?;
    // Joined here, so that this file itself holds nothing a scan would flag.
    let key = ["-----BEGIN RSA PRIVATE", " KEY-----\nMIIEow\n"].concat();
    let github = format!("GITHUB_TOKEN=ghp_{}", "a1b2c3".repeat(6));
    let api = format!("API=sk-proj-{}", "12345678".repeat(4));
    for (content, strict, found) in [
        ("[server]\nport = 8080\n", true, false),
        (&key, false, true),
        (&github, false, true),
        (&api, false, true),
        ("DATABASE_PASSWORD=\"plain_words_here\"", false, false),
        ("DATABASE_PASSWORD=\"plain_words_here\"", true, true),
    ] {
        write(&dir.path().join("app.conf"), content);
        let scan = native("miosd")
            .args(["secret", "scan"])
            .args(strict.then_some("--strict"))
            .args([dir.path()]);
        if found {
            scan.refused("1 credential leaks detected")?;
        } else {
            scan.ok()?;
        }
    }
    Ok(())
}

const MOK: &str = r#"[security.secureboot]
key_dir = "/etc/pki/mios-module-signing"
days = 30
rsa_bits = 2048
org = "MiOS-Test"
ca_cn = "Test CA"
signing_cn = "Test Signing"
log_dir = "/var/log/mios"
mok_candidates = ["/etc/pki/mios/mok.der"]
ublue_certs = ["/etc/pki/akmods/certs/akmods-ublue.der"]
"#;
const GEN: &str = "automation/generate-mok-key.sh";
const ENROLL: &str = "automation/enroll-mok.sh";
const UBLUE: &str = "usr/libexec/mios/sec/mios-enroll-secure-boot";

/// A scratch root with its own settings, a stand-in mokutil and mios-mok.
struct Mok(tempfile::TempDir);
impl Mok {
    fn new(settings: &str) -> Mok {
        let mok = Mok(tempfile::tempdir().unwrap());
        write(&mok.path("usr/share/mios/mios.toml"), settings);
        built_in(&mok.path("bin"), "mios-mok");
        let mokutil = "#!/bin/sh\ncase $1 in --sb-state) echo \"${SB:-SecureBoot enabled}\" ;;
--list-enrolled) echo \"$ENROLLED\" ;; --list-new) echo \"$NEW\" ;; *) echo \"$@\" >>\"$CALLS\" ;; esac\n";
        stand_in(&mok.path("bin"), "mokutil", mokutil);
        mok
    }
    fn path(&self, path: &str) -> std::path::PathBuf {
        self.0.path().join(path)
    }
    fn run(&self, script: &str, says: (&str, &str)) -> Run {
        run("bash")
            .args([script])
            .env("MIOS_ROOT", self.0.path())
            .env("CALLS", self.path("calls"))
            .env(says.0, says.1)
            .path_first(&self.path("bin"))
    }
    /// What mokutil was asked to change.
    fn calls(&self) -> String {
        fs::read_to_string(self.path("calls")).unwrap_or_default()
    }
}
const QUIET: (&str, &str) = ("NEW", "");

fn x509(der: &Path, show: &str) -> Result<String, Box<dyn Error>> {
    run("openssl")
        .args(["x509", "-inform", "DER", "-noout", "-sha256", show, "-in"])
        .args([der])
        .ok()
}

fn mok_keys() -> Check {
    if !installed("openssl") {
        return skip("openssl is missing");
    }
    let mok = Mok::new(MOK);
    mok.run(GEN, QUIET).ok()?;
    let keys = mok.path("etc/pki/mios-module-signing");
    for name in "ca.key signing.key ca.der signing.der ca.crt signing.crt".split(' ') {
        assert!(keys.join(name).is_file(), "{name}");
    }
    assert!(!keys.join("ca.csr").exists());
    let mode = fs::metadata(keys.join("ca.key"))?.permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    for (name, subject) in [("ca.der", "Test CA"), ("signing.der", "Test Signing")] {
        has(
            &x509(&keys.join(name), "-subject")?,
            &[subject, "MiOS-Test"],
        )?;
    }
    mok.run(GEN, QUIET).refused("already exists")?;
    Ok(())
}

fn mok_enrolment() -> Check {
    if !installed("openssl") {
        return skip("openssl is missing");
    }
    let mok = Mok::new(MOK);
    mok.run(GEN, QUIET).ok()?;
    let ca = mok.path("etc/pki/mios-module-signing/ca.der");
    let print = x509(&ca, "-fingerprint")?;
    let print = print.trim().split_once('=').unwrap().1;
    let same = format!("  SHA256 Fingerprint: {print}");
    let other = "  Subject: O=x, CN=Test CA\n  SHA256 Fingerprint: 00:11";
    let key = ["--key", ca.to_str().unwrap()];
    let import = format!("--import {} --root-pw", ca.display());
    for (says, status, code, queued) in [
        (QUIET, "Not-enrolled", 0, true),
        (("ENROLLED", same.as_str()), "Enrolled", 0, false),
        (("NEW", &same), "Pending", 0, false),
        (("ENROLLED", other), "Conflict", 3, false),
        (("SB", "SecureBoot disabled"), "No-secureboot", 0, false),
    ] {
        let shown = mok.run(ENROLL, says).args(["--status"]).args(key).ok()?;
        assert_eq!(shown.trim(), status);
        assert_eq!(mok.calls(), "", "--status changes nothing");
        let done = mok.run(ENROLL, says).args(key).done()?;
        assert_eq!(done.code, code, "{status}: {}{}", done.out, done.err);
        assert_eq!(mok.calls().contains(&import), queued, "{status}");
        fs::remove_file(mok.path("calls")).ok();
    }
    let missing = mok
        .run(ENROLL, QUIET)
        .args(["--status", "--key", "/none.der"]);
    assert_eq!(missing.ok()?.trim(), "Error");
    let none = mok.run(ENROLL, QUIET).done()?;
    assert_eq!(none.code, 2, "no key at any configured place: {}", none.out);
    Ok(())
}

fn mok_ublue() -> Check {
    let mok = Mok::new(MOK);
    mok.run(UBLUE, QUIET).refused("no akmods MOK cert found")?;
    write(&mok.path("etc/pki/akmods/certs/akmods-ublue.der"), "x");
    let done = mok
        .run(UBLUE, ("ENROLLED", "Subject: CN=ublue akmods"))
        .ok()?;
    has(&done, &["already appears enrolled"])?;
    assert_eq!(mok.calls(), "");
    Ok(())
}

fn mok_settings() -> Check {
    let status = |mok: &Mok| mok.run(ENROLL, QUIET).args(["--status"]);
    // Every value is read before the first answer, so this passes only when all are there.
    let shipped = Mok::new(text("usr/share/mios/mios.toml"));
    assert_eq!(status(&shipped).ok()?.trim(), "Not-enrolled");
    status(&Mok::new("[other]\nx = 1\n")).refused("[security.secureboot]")?;
    for line in MOK.lines().skip(1) {
        let key = line.split(' ').next().unwrap();
        status(&Mok::new(&MOK.replace(line, "")))
            .refused(&format!("secureboot].{key} is missing"))?;
    }
    Ok(())
}

/// mios-security-enroll in a private folder, seeing none of this machine's programs but these.
fn enroll_tool(dir: &Path, args: &[&str]) -> Run {
    let bin = dir.join("bin");
    let program = bin.join("mios-security-enroll");
    if !program.exists() {
        built_in(&bin, "mios-security-enroll");
        let path = std::env::var_os("PATH").unwrap();
        for tool in ["cat", "sha256sum", "timeout"] {
            let mut real = std::env::split_paths(&path).map(|at| at.join(tool));
            symlink(real.find(|at| at.is_file()).expect(tool), bin.join(tool)).unwrap();
        }
    }
    run(program)
        .args(args)
        .env("PATH", &bin)
        .env("HOME", dir)
        .env("XDG_RUNTIME_DIR", dir.join("run"))
        .env("MIOS_SECURITY_AUDIT_LOG", dir.join("audit.jsonl"))
        .env("MIOS_AKMODS_CERTS", dir.join("akmods.der"))
        .env("MIOS_GNOME_KEYRING", bin.join("gnome-keyring-daemon"))
        .env("MIOS_SELINUX_PKG_DIR", dir.join("pkg"))
        .env("MIOS_SELINUX_STATE", dir.join("state"))
}
/// The one audit line of a run, and nothing more.
fn audited(dir: &Path) -> Result<Value, Box<dyn Error>> {
    let log = fs::read_to_string(dir.join("audit.jsonl"))?;
    fs::remove_file(dir.join("audit.jsonl"))?;
    Ok(serde_json::from_str(&log)?)
}

fn security_enroll() -> Check {
    let (boot, keyring, selinux) = ("enroll-secure-boot", "keyring-autounlock", "selinux-init");
    // The hash of pkg/a.pp as written below.
    let loaded = "a 2ec71fc955d0107a6e90d1ab4e6f00c9438b56d3e621ef018d57c8ef07bfae7f loaded\n";
    // The tool, "PATH: SCRIPT" for each file it finds, its exit code and audited reason, and what it did.
    #[rustfmt::skip]
    let rows = [
        (boot, "", 1, "no akmods MOK cert", ""),
        (boot, "akmods.der: ", 1, "mokutil not installed", ""),
        (boot, "akmods.der: \nbin/mokutil: echo 'Subject: CN=akmods ublue'", 0, "already enrolled", ""),
        (boot, "akmods.der: \nbin/mokutil: exit 3", 2, "--list-enrolled exited 3", ""),
        (boot, "akmods.der: \nbin/sudo: exec \"$@\"\nbin/mokutil: [ $1 = --list-enrolled ] || exit 5", 2, "--import exited 5", ""),
        (boot, "akmods.der: \nbin/sudo: exec \"$@\"\nbin/mokutil: echo $1 >>$HOME/did", 0, "import queued", "--list-enrolled\n--import\n"),
        (keyring, "bin/gnome-keyring-daemon: cat >/dev/null; exit 9", 2, "exited 9", ""),
        // No newline after the password: nobody could type it.
        (keyring, "bin/gnome-keyring-daemon: cat >$HOME/did", 0, "keyring unlocked", "pw-77"),
        (selinux, "bin/getenforce: echo Enforcing", 1, "semodule not found", ""),
        (selinux, "bin/getenforce: echo Disabled", 0, "SELinux disabled", ""),
        (selinux, "pkg/a.pp: \nbin/semodule: [ $1 = -l ]", 2, "semodule -i exited 1", ""),
        (selinux, "pkg/a.pp: \nbin/getenforce: echo Enforcing\nbin/semodule: ", 0, "reconciled", loaded),
        (selinux, "pkg/booleans.conf: x=on\nbin/semodule: \nbin/getsebool: echo 'x --> off'\nbin/setsebool: exit 1", 2, "setsebool -P x on failed", ""),
    ];
    for (tool, files, code, reason, did) in rows {
        let dir = tempfile::tempdir()?;
        let dir = dir.path();
        write(
            &dir.join(".config/mios/mios.toml"),
            "[identity]\ndefault_password = \"pw-77\"\n",
        );
        for (path, body) in files.lines().filter_map(|line| line.split_once(": ")) {
            stand_in(dir, path, &format!("#!/bin/sh\n{body}\n"));
        }
        let done = enroll_tool(dir, &[tool]).done()?;
        let line = audited(dir)?;
        let said = line["reason"].as_str().unwrap();
        assert!(said.contains(reason), "{tool}, expected {reason}: {line}");
        assert!(
            !line.to_string().contains("pw-77"),
            "the audit log holds the password"
        );
        assert_eq!(
            line["outcome"],
            if code == 0 { "ok" } else { "fail" },
            "{line}"
        );
        assert_eq!(done.code, code, "{line}\n{}", done.err);
        let wrote = ["did", "state/modules"].map(|at| fs::read_to_string(dir.join(at)));
        let wrote: String = wrote.into_iter().flatten().collect();
        assert_eq!(wrote, did, "{tool}: {reason}");
    }
    let dir = tempfile::tempdir()?;
    let unknown = enroll_tool(dir.path(), &["bogus"]).done()?;
    assert!(
        unknown.code == 2 && unknown.err.contains("usage:"),
        "{unknown:?}"
    );
    Ok(())
}

fn clevis_settings() -> Check {
    let script = "usr/libexec/mios/mios-clevis-luks-gen";
    if !installed("python3") {
        return skip("python3 is missing");
    }
    let dir = tempfile::tempdir()?;
    let dir = dir.path();
    let file = dir.join("luks.toml");
    let luks = |body: &str| format!("[security.luks]\n{body}\n");
    for (body, good) in [
        (text("usr/share/mios/mios.toml").to_owned(), true),
        (luks("enabled = false\npin = \"tpm2\"\npcrs = \"7\""), true),
        (luks("enabled = true\npin = \"tang\"\npcrs = [1, 7]"), true),
        (
            luks("enabled = true # c\npin = \"sss\"\npcrs = \"0, 7\""),
            true,
        ),
        ("[x]\na=1\n".into(), false),
        (luks("enabled = false\npin = \"tpm2\""), false),
        (
            luks("enabled = \"no\"\npin = \"tpm2\"\npcrs = \"7\""),
            false,
        ),
        (luks("enabled = true\npin = \"usb\"\npcrs = \"7\""), false),
        (luks("enabled = true\npin = \"tpm2\"\npcrs = \"24\""), false),
        (luks("enabled = true\npin = \"tpm2\"\npcrs = \"\""), false),
        (String::new(), false),
    ] {
        write(&file, &body);
        if body.is_empty() {
            fs::remove_file(&file)?;
        }
        let shown: String = body.chars().take(80).collect();
        let was = run("bash").args([script]).args([&file]).done()?;
        let now = enroll_tool(dir, &["clevis-luks-gen", file.to_str().unwrap()]).done()?;
        let codes = if good { (0, 0) } else { (1, 1) };
        assert_eq!(
            (was.code, now.code),
            codes,
            "{shown}\n{}{}",
            was.err,
            now.err
        );
        assert_eq!(was.out, now.out, "{shown}");
        assert_eq!(
            audited(dir)?["outcome"],
            if good { "ok" } else { "fail" },
            "{shown}"
        );
    }
    Ok(())
}
