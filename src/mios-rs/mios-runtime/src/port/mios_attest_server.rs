// AI-hint: Appraises blade TPM quotes against enrolled keys and PCR baselines, then issues short-lived join credentials or quarantines the blade.
// AI-doc: usr/share/doc/mios/manual/ch76-remote-attestation.md
// AI-related: usr/libexec/mios/mios-attest-server, usr/lib/systemd/system/mios-attest.service
use crate::support::{quiet_pipe, Json, Outcome};
use chrono::{SecondsFormat, TimeDelta, Utc};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-attest-server", main)];

const CONFIGS: [&str; 2] = ["/etc/mios/mios.toml", "/usr/share/mios/mios.toml"];
const STATE: &str = "/var/lib/mios/cluster";
const PCRS: [(&str, &str); 3] = [
    ("0", "Firmware/BIOS"),
    ("7", "Secure Boot"),
    ("11", "Unified Kernel Image"),
];
const TAMPER: [&str; 5] = ["none", "signature", "pcr", "digest", "nonce"];
/// A quote is under 1 KiB; the cap keeps a hostile request from holding memory.
const MAX_BODY: usize = 64 << 10;
/// Requests are answered one at a time, so a silent client may hold the server no longer than this.
const PATIENCE: Duration = Duration::from_secs(10);
const USAGE: &str = "usage: mios-attest-server [-h] [--config CONFIG] [--mock] [--dry-run] [-v] {serve,verify-quote,status,generate-quote} ...";
const HELP: &str = "Remote TPM 2.0 quote verifier and cluster onboarding daemon (RFC 9334 RATS)

commands:
  serve [--host HOST] [--port PORT]          Run the attestation verifier daemon
  verify-quote BLADE_ID QUOTE_FILE NONCE     Verify one TPM quote file
  status                                     Display the enrolled blades
  generate-quote BLADE_ID NONCE [--output FILE] [--tamper {none,signature,pcr,digest,nonce}]
                                             Generate a TPM 2.0 quote fixture for testing

options:
  -h, --help            show this help message and exit
  -c, --config CONFIG   Path to mios.toml configuration file
  --mock                Enable mock hardware blade fixtures and keys
  --dry-run             Simulate attestation without writing state
  -v, --verbose         Enable verbose diagnostics
  --host HOST           Listen address (default: 0.0.0.0)
  -p, --port PORT       Listen port (default: [ports].attest)
  -o, --output FILE     Output file path (default: stdout)
  --tamper KIND         Simulate quote tampering for negative testing";

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

fn field<'a>(table: &'a Json, key: &str) -> &'a str {
    table.get(key).and_then(Json::as_str).unwrap_or_default()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `bytes.fromhex`: whitespace may separate whole bytes.
fn unhex(digits: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    for run in digits.split_ascii_whitespace() {
        for pair in run.as_bytes().chunks(2) {
            let [high, low] = pair else { return None };
            let nibble = |digit: &u8| char::from(*digit).to_digit(16);
            bytes.push((nibble(high)? << 4 | nibble(low)?) as u8);
        }
    }
    Some(bytes)
}

fn token_hex(size: usize) -> Result<String, String> {
    let mut bytes = vec![0; size];
    fs::File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(|error| format!("No random source: {error}"))?;
    Ok(hex(&bytes))
}

fn after(hours: i64, minutes: i64) -> Json {
    let when = Utc::now() + TimeDelta::hours(hours) + TimeDelta::minutes(minutes);
    text(when.to_rfc3339_opts(SecondsFormat::Micros, false))
}

fn pcr_list() -> Json {
    Json::List([0, 7, 11].map(Json::Int).into())
}

fn composite_digest(pcrs: &Json) -> Result<String, String> {
    let mut hasher = Sha256::new();
    for (pcr, _) in PCRS {
        let value = match pcrs.get(pcr) {
            Some(Json::Str(value)) if !value.is_empty() => value,
            None | Some(Json::Null | Json::Str(_)) => {
                return Err(format!("Missing measurement for PCR {pcr}"))
            }
            Some(_) => return Err(format!("PCR {pcr} is not text")),
        };
        hasher.update(unhex(value).ok_or_else(|| format!("PCR {pcr} is not hexadecimal"))?);
    }
    Ok(hex(&hasher.finalize()))
}

/// Stands in for TPM2_Quote: an HMAC over digest and nonce, keyed by the enrolled EK fingerprint.
fn sign(ek_fingerprint: &str, digest: &str, nonce: &str) -> Result<String, String> {
    let ek = ek_fingerprint.trim().to_lowercase();
    let ek = ek.strip_prefix("sha256:").unwrap_or(&ek);
    let key = unhex(ek).unwrap_or_else(|| ek.as_bytes().to_vec());
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).map_err(|error| error.to_string())?;
    mac.update(digest.as_bytes());
    mac.update(nonce.as_bytes());
    Ok(hex(&mac.finalize().into_bytes()))
}

struct Blade {
    id: String,
    mesh_ip: String,
    ek: String,
    roles: Json,
    /// In PCRS order. None is not appraised.
    baselines: [Option<String>; 3],
}

impl Blade {
    fn new(id: &str, mesh_ip: &str, ek: &str, roles: Option<&Json>, golden: Option<&Json>) -> Self {
        let baselines = [0, 1, 2].map(|index| match golden {
            None => Some(default_baseline(index)),
            Some(table @ Json::Dict(_)) => table.get(PCRS[index].0).map(|value| match value {
                Json::Str(value) => value.clone(),
                // Text no measurement equals, so a mistyped baseline refuses instead of going unchecked.
                other => format!("invalid {}", other.dumps(false, true)),
            }),
            Some(_) => Some("invalid".into()),
        });
        Blade {
            id: id.into(),
            mesh_ip: mesh_ip.into(),
            ek: ek.into(),
            roles: roles
                .cloned()
                .unwrap_or_else(|| Json::List(vec![text("worker")])),
            baselines,
        }
    }
}

fn default_baseline(index: usize) -> String {
    ["0", "7", "a"][index].repeat(64)
}

fn mock_blades() -> [Blade; 2] {
    let blade = |id, ip, ek, roles: [&str; 2], uki: &str| {
        let roles = Json::List(roles.map(text).into());
        let mut blade = Blade::new(id, ip, ek, Some(&roles), None);
        blade.baselines[2] = Some(uki.repeat(64));
        blade
    };
    [
        blade(
            "blade-mock-01",
            "10.42.0.101",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ["compute", "worker"],
            "a",
        ),
        blade(
            "blade-mock-02",
            "10.42.0.102",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ["control-plane", "storage"],
            "b",
        ),
    ]
}

fn read_toml(path: &Path) -> Outcome<Json> {
    Ok(toml::from_str(&fs::read_to_string(path)?)?)
}

struct Verifier {
    state: PathBuf,
    dry_run: bool,
    verbose: bool,
    enrolled: Vec<Blade>,
    attested: Vec<String>,
    quarantined: Vec<String>,
}

impl Verifier {
    fn load(state: &Path, configs: &[PathBuf], mock: bool, dry_run: bool, verbose: bool) -> Self {
        let mut this = Verifier {
            state: state.into(),
            dry_run,
            verbose,
            enrolled: Vec::new(),
            attested: Vec::new(),
            quarantined: Vec::new(),
        };
        let mut manifests: Vec<PathBuf> = fs::read_dir(state.join("admission"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.to_string_lossy().ends_with(".json"))
            .collect();
        manifests.sort();
        for path in manifests {
            match fs::read_to_string(&path)
                .map_err(Into::into)
                .and_then(|body| Json::parse(&body))
            {
                Ok(manifest) => this.enroll_manifest(&manifest, &path),
                Err(error) => this.log(&format!(
                    "Warning: Failed reading manifest {}: {error}",
                    path.display()
                )),
            }
        }
        for path in configs.iter().filter(|path| path.is_file()) {
            match read_toml(path) {
                Ok(config) => this.enroll_config(&config, path),
                Err(error) => this.log(&format!(
                    "Warning: Failed parsing {}: {error}",
                    path.display()
                )),
            }
        }
        if mock || this.enrolled.is_empty() {
            for blade in mock_blades() {
                if this.blade(&blade.id).is_none() {
                    this.enrolled.push(blade);
                }
            }
            this.log(&format!(
                "Loaded mock blade registry ({} blades active)",
                this.enrolled.len()
            ));
        }
        this
    }

    fn log(&self, message: &str) {
        if self.verbose {
            let _ = writeln!(std::io::stderr(), "[mios-attest] {message}");
        }
    }

    fn blade(&self, id: &str) -> Option<&Blade> {
        self.enrolled.iter().find(|blade| blade.id == id)
    }

    fn enroll(&mut self, blade: Blade) {
        match self.enrolled.iter_mut().find(|old| old.id == blade.id) {
            Some(old) => *old = blade,
            None => self.enrolled.push(blade),
        }
    }

    fn enroll_manifest(&mut self, manifest: &Json, path: &Path) {
        let id = field(manifest, "blade_id");
        if id.is_empty() {
            return;
        }
        let part = |key| manifest.get(key).unwrap_or(&Json::Null);
        let security = part("security");
        self.enroll(Blade::new(
            id,
            field(part("networking"), "wireguard_ip"),
            field(security, "tpm_ek_fingerprint"),
            manifest.get("authorized_roles"),
            security.get("allowed_pcr_baselines"),
        ));
        self.log(&format!(
            "Loaded manifest for blade '{id}' from {}",
            path.display()
        ));
    }

    fn enroll_config(&mut self, config: &Json, path: &Path) {
        let Some(Json::Dict(blades)) = config.get("cluster").and_then(|c| c.get("blades")) else {
            return;
        };
        for (id, row) in blades {
            if !matches!(row, Json::Dict(_)) {
                continue;
            }
            let ek = match field(row, "ek_fingerprint") {
                "" => field(row, "tpm_ek_fingerprint"),
                ek => ek,
            };
            self.enroll(Blade::new(
                id,
                field(row, "wireguard_ip"),
                ek,
                row.get("roles"),
                row.get("pcr_baselines"),
            ));
            self.log(&format!("Loaded blade '{id}' from {}", path.display()));
        }
    }

    fn record(&self, kind: &str, id: &str, row: &Json) {
        if self.dry_run {
            return;
        }
        let write = || -> Outcome<()> {
            // The id comes from the network: it names a file here and never a path elsewhere.
            if id.contains('/') {
                return Err("the blade ID is not a file name".into());
            }
            let folder = self.state.join(kind);
            fs::create_dir_all(&folder)?;
            fs::write(
                folder.join(format!("{id}.json")),
                row.pretty(2, false, true),
            )?;
            Ok(())
        };
        if let Err(error) = write() {
            self.log(&format!("Warning: Could not write {kind} record: {error}"));
        }
    }

    fn quarantine(&mut self, id: &str, reason: &str) {
        self.attested.retain(|other| other != id);
        if !self.quarantined.iter().any(|other| other == id) {
            self.quarantined.push(id.into());
        }
        let _ = writeln!(
            std::io::stderr(),
            "[-] [SECURITY VIOLATION] Blade '{id}' quarantined: {reason} (Admission REFUSED)"
        );
        let row = dict([
            ("blade_id", text(id)),
            ("verdict", text("QUARANTINED")),
            ("reason", text(reason)),
            ("quarantined_at", after(0, 0)),
            ("action", text("CLUSTER_ADMISSION_REFUSED")),
        ]);
        self.record("quarantine", id, &row);
    }

    fn challenge(&mut self, id: &str) -> Result<Json, String> {
        if self.blade(id).is_none() {
            self.quarantine(
                id,
                "Unknown / un-enrolled blade requested attestation challenge",
            );
            return Err(format!(
                "Blade '{id}' is not enrolled in cluster SSOT registry"
            ));
        }
        let nonce = token_hex(32)?;
        self.log(&format!("Issued challenge nonce for blade '{id}': {nonce}"));
        Ok(dict([
            ("blade_id", text(id)),
            ("nonce", text(nonce)),
            ("pcr_list", pcr_list()),
            ("issued_at", after(0, 0)),
            ("expires_at", after(0, 5)),
        ]))
    }

    /// The credentials for an approved quote, or why the blade is now quarantined.
    fn verify(&mut self, id: &str, quote: &Json, nonce: &str) -> Result<Json, String> {
        self.log(&format!("Appraising TPM quote for blade '{id}'"));
        let credentials = self
            .appraise(id, quote, nonce)
            .inspect_err(|reason| self.quarantine(id, reason))?;
        self.log(&format!("Attestation SUCCESS for blade '{id}'"));
        self.quarantined.retain(|other| other != id);
        if !self.attested.iter().any(|other| other == id) {
            self.attested.push(id.into());
        }
        self.record("attested", id, &credentials);
        Ok(credentials)
    }

    fn appraise(&self, id: &str, quote: &Json, nonce: &str) -> Result<Json, String> {
        let blade = self
            .blade(id)
            .ok_or_else(|| format!("Blade '{id}' is not enrolled in cluster SSOT registry"))?;
        let quoted = field(quote, "nonce");
        if quoted.is_empty() {
            return Err(format!("Missing nonce in quote payload from blade '{id}'"));
        }
        if quoted != nonce {
            return Err(format!("Nonce mismatch (replay attack defense triggered): expected '{nonce}', quote contained '{quoted}'"));
        }
        let none = Json::Dict(Vec::new());
        let pcrs = quote.get("pcrs").unwrap_or(&none);
        if !matches!(pcrs, Json::Dict(_)) {
            return Err("Malformed quote: 'pcrs' dictionary missing or invalid".into());
        }
        if let Some((pcr, _)) = PCRS.iter().find(|(pcr, _)| pcrs.get(pcr).is_none()) {
            return Err(format!("Quote is missing required PCR {pcr} measurement"));
        }
        let digest = composite_digest(pcrs)
            .map_err(|error| format!("Failed computing composite PCR digest: {error}"))?;
        match quote.get("pcr_digest") {
            None | Some(Json::Null) => {}
            Some(Json::Str(said)) if said.is_empty() || said.eq_ignore_ascii_case(&digest) => {}
            Some(said) => {
                let said = said
                    .as_str()
                    .map_or_else(|| said.dumps(false, true), str::to_owned);
                return Err(format!(
                    "Tampered PCR digest: declared '{said}' != computed '{digest}'"
                ));
            }
        }
        if blade.ek.is_empty() {
            return Err(format!("Blade '{id}' has no enrolled TPM EK fingerprint"));
        }
        let signature = field(quote, "quote_signature");
        if signature.is_empty() {
            return Err(format!(
                "Quote from blade '{id}' is unsigned (missing quote_signature)"
            ));
        }
        if !signature.eq_ignore_ascii_case(&sign(&blade.ek, &digest, nonce)?) {
            return Err(format!("Invalid quote signature: cryptographic verification failed against enrolled EK fingerprint for blade '{id}' (tampered quote or rogue key)"));
        }
        for ((pcr, label), baseline) in PCRS.iter().zip(&blade.baselines) {
            let baseline = baseline.as_deref().unwrap_or_default().to_lowercase();
            let actual = field(pcrs, pcr).to_lowercase();
            if !baseline.is_empty() && actual != baseline {
                return Err(format!("PCR {pcr} ({label}) baseline mismatch: actual='{actual}', baseline='{baseline}'"));
            }
        }
        Ok(dict([
            (
                "$schema",
                text("https://mios.dev/schemas/blade-attestation-v1.json"),
            ),
            ("verdict", text("APPROVED")),
            ("blade_id", text(id)),
            ("attested_at", after(0, 0)),
            ("expires_at", after(24, 0)),
            ("roles", blade.roles.clone()),
            ("headscale_preauth_key", text(token_hex(24)?)),
            ("k3s_join_token", text(token_hex(32)?)),
        ]))
    }

    fn generate(&self, id: &str, nonce: &str, tamper: &str) -> Result<Json, String> {
        let blade = self
            .blade(id)
            .ok_or_else(|| format!("Blade '{id}' not enrolled"))?;
        let [firmware, boot, mut uki] = [0, 1, 2].map(|index| {
            blade.baselines[index]
                .clone()
                .unwrap_or_else(|| default_baseline(index))
        });
        if tamper == "pcr" {
            uki = "f".repeat(64);
        }
        let pcrs = dict([("0", text(firmware)), ("7", text(boot)), ("11", text(uki))]);
        let mut digest = composite_digest(&pcrs)?;
        if tamper == "digest" {
            digest = "deadbeef".repeat(8);
        }
        let signature = match tamper {
            "signature" => "0".repeat(64),
            _ => sign(&blade.ek, &digest, nonce)?,
        };
        let nonce = match tamper {
            "nonce" => token_hex(32)?,
            _ => nonce.into(),
        };
        Ok(dict([
            ("blade_id", text(id)),
            ("nonce", text(nonce)),
            ("ak_handle", text("0x81010002")),
            ("pcr_list", pcr_list()),
            ("pcrs", pcrs),
            ("pcr_digest", text(digest)),
            ("quote_signature", text(signature)),
        ]))
    }

    fn answer(&mut self, method: &str, url: &str, body: Result<&[u8], String>) -> (u16, Json) {
        let error = |status, message: &str| (status, dict([("error", text(message))]));
        let path = url.split('?').next().unwrap_or_default();
        let path = path.trim_end_matches('/');
        let names =
            |ids: &mut dyn Iterator<Item = &String>| Json::List(ids.cloned().map(text).collect());
        let request = match method {
            "GET" => {
                return match path {
                    "" | "/health" => (
                        200,
                        dict([
                            ("status", text("healthy")),
                            ("service", text("mios-attest-server")),
                            ("rfc", Json::Int(9334)),
                            ("profile", text("tpm2-rats-quote-v1")),
                        ]),
                    ),
                    "/status" => (
                        200,
                        dict([
                            (
                                "enrolled_blades",
                                names(&mut self.enrolled.iter().map(|blade| &blade.id)),
                            ),
                            ("attested_blades", names(&mut self.attested.iter())),
                            ("quarantined_blades", names(&mut self.quarantined.iter())),
                        ]),
                    ),
                    _ => error(404, "Not Found"),
                }
            }
            "POST" => {
                let parsed = body.and_then(|bytes| match bytes {
                    [] => Ok(Json::Null),
                    _ => serde_json::from_slice(bytes).map_err(|error| error.to_string()),
                });
                match parsed {
                    Ok(request) => request,
                    Err(why) => return error(400, &format!("Invalid JSON payload: {why}")),
                }
            }
            _ => return error(501, "Unsupported method"),
        };
        let id = field(&request, "blade_id");
        match path {
            "/v1/attest/challenge" if id.is_empty() => error(400, "Missing required 'blade_id'"),
            "/v1/attest/challenge" => match self.challenge(id) {
                Ok(challenge) => (200, challenge),
                Err(why) => (
                    403,
                    dict([("error", text(why)), ("verdict", text("QUARANTINED"))]),
                ),
            },
            "/v1/attest/verify" => {
                let nonce = field(&request, "nonce");
                match request.get("quote") {
                    Some(quote @ Json::Dict(rows))
                        if !(rows.is_empty() || id.is_empty() || nonce.is_empty()) =>
                    {
                        match self.verify(id, quote, nonce) {
                            Ok(credentials) => (200, credentials),
                            Err(why) => (403, refusal(id, why)),
                        }
                    }
                    _ => error(400, "Missing 'blade_id', 'quote', or 'nonce'"),
                }
            }
            _ => error(404, "Not Found"),
        }
    }

    fn serve(&mut self, host: &str, port: u16) -> i32 {
        let listen = || -> Outcome<TcpListener> {
            let v4: Vec<_> = (host, port)
                .to_socket_addrs()?
                .filter(|address| address.is_ipv4())
                .collect();
            Ok(TcpListener::bind(&v4[..])?)
        };
        let listener = match listen() {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("[-] ERROR: Cannot listen on {host}:{port}: {error}");
                return 1;
            }
        };
        let handler: extern "C" fn(libc::c_int) = stop;
        // SAFETY: the handler makes only async-signal-safe calls; an inherited ignore stays ignored.
        unsafe {
            if libc::signal(libc::SIGINT, handler as libc::sighandler_t) == libc::SIG_IGN {
                libc::signal(libc::SIGINT, libc::SIG_IGN);
            }
        }
        let _ = writeln!(
            std::io::stdout(),
            "[+] MiOS RFC 9334 RATS Attestation Daemon running on http://{host}:{port}"
        );
        loop {
            let done = listener
                .accept()
                .inspect_err(|_| {
                    // Out of descriptors, for one: wait rather than spin.
                    std::thread::sleep(Duration::from_millis(100));
                })
                .and_then(|(stream, _)| self.exchange(stream));
            if let Err(error) = done {
                self.log(&format!("Warning: Connection failed: {error}"));
            }
        }
    }

    /// One HTTP/1.0 request and its reply. The body is refused by its declared length, before it is read.
    fn exchange(&mut self, mut stream: TcpStream) -> std::io::Result<()> {
        let mut end = Instant::now() + PATIENCE;
        stream.set_write_timeout(Some(PATIENCE))?;
        let mut data = Vec::new();
        let head = loop {
            if let Some(size) = head_size(&data) {
                break size;
            }
            if data.len() > MAX_BODY || !fill(&mut stream, &mut data, end)? {
                return Ok(());
            }
        };
        let lines = String::from_utf8_lossy(&data[..head]).into_owned();
        let mut lines = lines.lines();
        let words: Vec<_> = lines.next().unwrap_or_default().split(' ').collect();
        let declared = lines
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .map_or(Ok(0), |(_, size)| size.trim().parse::<usize>());
        let size = match declared {
            Err(error) => Err(format!("Content-Length: {error}")),
            Ok(size) if size > MAX_BODY => Err("body too large".into()),
            Ok(size) => Ok(size),
        };
        if let Ok(size) = size {
            while data.len() < head + size && fill(&mut stream, &mut data, end)? {}
        }
        let body = size.map(|size| &data[head..data.len().min(head + size)]);
        let refused = body.is_err();
        let (method, status, reply) = match words[..] {
            [method, url, version] if version.starts_with("HTTP/1.") => {
                let (status, reply) = self.answer(method, url, body);
                self.log(&format!("{:?} {status}", format!("{method} {url}")));
                (method, status, reply)
            }
            _ => ("", 400, dict([("error", text("Bad request syntax"))])),
        };
        let reason = match status {
            200 => "OK",
            400 => "Bad Request",
            403 => "Forbidden",
            404 => "Not Found",
            _ => "Not Implemented",
        };
        let reply = reply.pretty(2, false, true);
        let mut out = format!(
            "HTTP/1.0 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            reply.len()
        );
        if method != "HEAD" {
            out.push_str(&reply);
        }
        stream.write_all(out.as_bytes())?;
        if refused {
            // Closing on unread bytes resets the connection, which can cost the client the reply.
            stream.shutdown(Shutdown::Write)?;
            end = Instant::now() + Duration::from_secs(1);
            while fill(&mut stream, &mut data, end)? {
                data.clear();
            }
        }
        Ok(())
    }

    fn status(&self) {
        let rule = "-".repeat(80);
        println!("=== MiOS RFC 9334 RATS Attestation Registry Status ===");
        println!("Total Enrolled Blades:     {}", self.enrolled.len());
        println!("Total Attested (Approved): {}", self.attested.len());
        println!("Total Quarantined:         {}", self.quarantined.len());
        println!(
            "{rule}\nBLADE ID           MESH IP          TPM EK FINGERPRINT         STATUS\n{rule}"
        );
        for blade in &self.enrolled {
            let ek: Vec<char> = blade.ek.chars().collect();
            let part = |chars: &[char]| chars.iter().collect::<String>();
            let shown = match ek.len() {
                0..24 => blade.ek.clone(),
                size => format!("{}...{}", part(&ek[..10]), part(&ek[size - 10..])),
            };
            println!(
                "{:<18} {:<16} {shown:<26} ENROLLED",
                blade.id, blade.mesh_ip
            );
        }
    }
}

/// Reads what has arrived; false once the client has closed.
fn fill(stream: &mut TcpStream, data: &mut Vec<u8>, end: Instant) -> std::io::Result<bool> {
    let left = end.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(std::io::ErrorKind::TimedOut.into());
    }
    stream.set_read_timeout(Some(left))?;
    let mut chunk = [0; 4096];
    let size = stream.read(&mut chunk)?;
    data.extend_from_slice(&chunk[..size]);
    Ok(size > 0)
}

/// The length of a request's head with its closing blank line, once that has arrived.
fn head_size(data: &[u8]) -> Option<usize> {
    let ends = |mark: &[u8]| {
        let at = data.windows(mark.len()).position(|part| part == mark)?;
        Some(at + mark.len())
    };
    ends(b"\n\r\n").into_iter().chain(ends(b"\n\n")).min()
}

fn refusal(id: &str, why: String) -> Json {
    dict([
        ("verdict", text("QUARANTINED")),
        ("blade_id", text(id)),
        ("error", text(why)),
    ])
}

extern "C" fn stop(_: libc::c_int) {
    let note = b"\n[!] Stopping attestation daemon...\n";
    // SAFETY: write and _exit are async-signal-safe and `note` is valid for its length.
    unsafe {
        libc::write(1, note.as_ptr().cast(), note.len());
        libc::_exit(0);
    }
}

fn default_port() -> u16 {
    let named = |path: &&str| {
        let config = read_toml(Path::new(path)).ok()?;
        let ports = config.get("ports")?;
        ["attest", "attest_server"]
            .iter()
            .find_map(|key| match ports.get(key)? {
                Json::Int(port) => u16::try_from(*port).ok().filter(|port| *port > 0),
                Json::Str(port) => port.trim().parse().ok(),
                _ => None,
            })
    };
    CONFIGS.iter().find_map(named).unwrap_or(8443)
}

#[derive(Default)]
struct Args {
    help: bool,
    mock: bool,
    dry_run: bool,
    verbose: bool,
    config: String,
    host: Option<String>,
    port: Option<u16>,
    output: String,
    tamper: Option<String>,
    command: String,
    operands: Vec<String>,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut out = Args::default();
    let mut rest = args.iter();
    let mut literal = false;
    while let Some(arg) = rest.next() {
        if literal || !arg.starts_with('-') || arg == "-" {
            if out.command.is_empty() {
                if !["serve", "verify-quote", "status", "generate-quote"].contains(&arg.as_str()) {
                    return Err(format!("argument command: invalid choice: '{arg}' (choose from 'serve', 'verify-quote', 'status', 'generate-quote')"));
                }
                out.command = arg.clone();
            } else {
                out.operands.push(arg.clone());
            }
            continue;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_owned())),
            _ => (arg.as_str(), None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| rest.next().filter(|next| !next.starts_with('-')).cloned())
                .ok_or_else(|| format!("argument {name}: expected one argument"))
        };
        match (arg.as_str(), name, out.command.as_str()) {
            ("--", ..) => literal = true,
            ("-h" | "--help", ..) => {
                out.help = true;
                return Ok(out);
            }
            ("--mock", ..) => out.mock = true,
            ("--dry-run", ..) => out.dry_run = true,
            ("-v" | "--verbose", ..) => out.verbose = true,
            (_, "-c" | "--config", _) => out.config = value()?,
            (_, "--host", "serve") => out.host = Some(value()?),
            (_, "-p" | "--port", "serve") => {
                let port = value()?;
                out.port =
                    Some(port.trim().parse().map_err(|_| {
                        format!("argument --port/-p: invalid port value: '{port}'")
                    })?);
            }
            (_, "-o" | "--output", "generate-quote") => out.output = value()?,
            (_, "--tamper", "generate-quote") => {
                let kind = value()?;
                if !TAMPER.contains(&kind.as_str()) {
                    return Err(format!(
                        "argument --tamper: invalid choice: '{kind}' (choose from '{}')",
                        TAMPER.join("', '")
                    ));
                }
                out.tamper = Some(kind);
            }
            _ => return Err(format!("unrecognized arguments: {arg}")),
        }
    }
    let wanted: &[&str] = match out.command.as_str() {
        "verify-quote" => &["blade_id", "quote_file", "nonce"],
        "generate-quote" => &["blade_id", "nonce"],
        _ => &[],
    };
    if let Some(missing) = wanted.get(out.operands.len()..).filter(|m| !m.is_empty()) {
        return Err(format!(
            "the following arguments are required: {}",
            missing.join(", ")
        ));
    }
    match out.operands.get(wanted.len()..) {
        Some(extra) if !extra.is_empty() => {
            Err(format!("unrecognized arguments: {}", extra.join(" ")))
        }
        _ => Ok(out),
    }
}

fn main(args: &[String]) -> i32 {
    let args = match parse(args) {
        Ok(args) => args,
        Err(why) => {
            eprintln!("{USAGE}\nmios-attest-server: error: {why}");
            return 2;
        }
    };
    if args.command != "serve" || args.help {
        quiet_pipe();
    }
    if args.help || args.command.is_empty() {
        println!("{USAGE}\n\n{HELP}");
        return 0;
    }
    let configs = match args.config.as_str() {
        "" => CONFIGS.map(PathBuf::from).to_vec(),
        path => vec![path.into()],
    };
    let mut verifier = Verifier::load(
        Path::new(STATE),
        &configs,
        args.mock,
        args.dry_run,
        args.verbose,
    );
    let done = match (args.command.as_str(), args.operands.as_slice()) {
        ("serve", _) => {
            let host = args.host.as_deref().unwrap_or("0.0.0.0");
            return verifier.serve(host, args.port.unwrap_or_else(default_port));
        }
        ("verify-quote", [id, file, nonce]) => verify_file(&mut verifier, id, file, nonce),
        ("generate-quote", [id, nonce]) => {
            let tamper = args.tamper.as_deref().unwrap_or("none");
            write_quote(&verifier, id, nonce, tamper, &args.output)
                .map_err(|why| format!("Failed generating quote: {why}"))
        }
        _ => {
            verifier.status();
            Ok(())
        }
    };
    match done {
        Ok(()) => 0,
        Err(why) => {
            eprintln!("[-] ERROR: {why}");
            1
        }
    }
}

fn verify_file(verifier: &mut Verifier, id: &str, file: &str, nonce: &str) -> Result<(), String> {
    if !Path::new(file).is_file() {
        return Err(format!("Quote file not found: {file}"));
    }
    let quote = fs::read_to_string(file)
        .map_err(Into::into)
        .and_then(|body| Json::parse(&body))
        .map_err(|error| format!("Failed parsing quote file as JSON: {error}"))?;
    let credentials = verifier.verify(id, &quote, nonce).map_err(|why| {
        let row = refusal(id, why.clone()).pretty(2, false, true);
        format!("Attestation failed: {why}\n{row}")
    })?;
    println!("[+] OK: Blade '{id}' RFC 9334 RATS attestation successful. Verdict: APPROVED");
    println!("{}", credentials.pretty(2, false, true));
    Ok(())
}

fn write_quote(
    verifier: &Verifier,
    id: &str,
    nonce: &str,
    tamper: &str,
    output: &str,
) -> Outcome<()> {
    let quote = verifier.generate(id, nonce, tamper)?.pretty(2, false, true);
    if output.is_empty() {
        println!("{quote}");
    } else {
        fs::write(output, quote)?;
        verifier.log(&format!("Wrote quote to {output}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock(state: &Path) -> Verifier {
        Verifier::load(state, &[], true, false, false)
    }

    #[test]
    fn quotes_carry_the_python_digest_and_signature() {
        let quote = mock(Path::new("/nonexistent"))
            .generate("blade-mock-01", "abc", "none")
            .unwrap();
        assert_eq!(
            field(&quote, "pcr_digest"),
            "bde22c472451c819ecf0bbbe3446d928b884dd39f97f2ca38e1f1845609c2a42"
        );
        assert_eq!(
            field(&quote, "quote_signature"),
            "76abe292f7bceda9171203335987a9ed59d0dd4b4de09743f94b0d60a3afc441"
        );
    }

    #[test]
    fn only_an_untouched_quote_is_approved_and_each_verdict_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let mut verifier = mock(dir.path());
        let id = "blade-mock-01";
        for (tamper, reason) in [
            ("signature", "Invalid quote signature"),
            ("pcr", "PCR 11 (Unified Kernel Image) baseline mismatch"),
            ("digest", "Tampered PCR digest"),
            ("nonce", "Nonce mismatch"),
        ] {
            let quote = verifier.generate(id, "abc", tamper).unwrap();
            let why = verifier.verify(id, &quote, "abc").unwrap_err();
            assert!(why.starts_with(reason), "{why}");
        }
        assert_eq!(verifier.quarantined, [id]);
        let row = fs::read_to_string(dir.path().join("quarantine/blade-mock-01.json")).unwrap();
        assert!(row.contains("\"action\": \"CLUSTER_ADMISSION_REFUSED\""));

        let quote = verifier.generate(id, "abc", "none").unwrap();
        let row = verifier.verify(id, &quote, "abc").unwrap();
        assert_eq!(field(&row, "headscale_preauth_key").len(), 48);
        assert_eq!(field(&row, "k3s_join_token").len(), 64);
        assert!(verifier.quarantined.is_empty());
        assert_eq!(
            fs::read_to_string(dir.path().join("attested/blade-mock-01.json")).unwrap(),
            row.pretty(2, false, true)
        );
    }

    #[test]
    fn a_real_registry_keeps_mock_blades_out_and_a_mistyped_baseline_refuses() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("admission")).unwrap();
        fs::write(
            dir.path().join("admission/a.json"),
            r#"{"blade_id":"a","security":{"tpm_ek_fingerprint":"SHA256:AB","allowed_pcr_baselines":{"0":5}}}"#,
        )
        .unwrap();
        fs::write(dir.path().join("admission/bad.json"), "{").unwrap();
        let config = dir.path().join("mios.toml");
        fs::write(
            &config,
            "[cluster.blades.z]\ntpm_ek_fingerprint='cd'\n[cluster.blades.b]\n",
        )
        .unwrap();
        let mut verifier = Verifier::load(dir.path(), &[config], false, true, false);
        let ids: Vec<_> = verifier.enrolled.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["a", "z", "b"]);

        let pcrs = dict([("0", text("00")), ("7", text("77")), ("11", text("aa"))]);
        let digest = composite_digest(&pcrs).unwrap();
        let signature = sign("ab", &digest, "n").unwrap();
        let quote = dict([
            ("nonce", text("n")),
            ("pcrs", pcrs),
            ("quote_signature", text(signature)),
        ]);
        let why = verifier.verify("a", &quote, "n").unwrap_err();
        assert!(why.starts_with("PCR 0 (Firmware/BIOS) baseline mismatch"));
        let why = verifier.verify("b", &quote, "n").unwrap_err();
        assert_eq!(why, "Blade 'b' has no enrolled TPM EK fingerprint");
    }

    #[test]
    fn requests_are_refused_as_the_python_did_and_an_id_cannot_leave_the_state_folder() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let mut verifier = mock(&state);
        let mut post = |path: &str, body: &str| {
            let (status, reply) = verifier.answer("POST", path, Ok(body.as_bytes()));
            (status, field(&reply, "error").to_owned())
        };
        assert_eq!(post("/v1/attest/challenge", "{").0, 400);
        assert_eq!(post("/v1/attest/challenge", "").0, 400);
        assert_eq!(post("/v1/attest/verify", "[]").0, 400);
        assert_eq!(post("/other", "{}").0, 404);
        assert_eq!(
            post("/v1/attest/challenge/", r#"{"blade_id":"../../x"}"#),
            (
                403,
                "Blade '../../x' is not enrolled in cluster SSOT registry".into()
            )
        );
        assert!(!dir.path().join("x.json").exists());
        let (status, reply) = verifier.answer("GET", "/status?x", Ok(b""));
        assert_eq!(
            (status, reply.dumps(false, true).as_str()),
            (
                200,
                r#"{"enrolled_blades": ["blade-mock-01", "blade-mock-02"], "attested_blades": [], "quarantined_blades": ["../../x"]}"#
            )
        );
    }
    #[test]
    fn a_declared_length_is_never_trusted_and_a_split_request_is_joined() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut verifier = mock(Path::new("/nonexistent"));
        verifier.dry_run = true;
        let mut ask = |parts: &[&str]| {
            let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (stream, _) = listener.accept().unwrap();
            std::thread::scope(|scope| {
                let server = scope.spawn(|| verifier.exchange(stream));
                for part in parts {
                    client.write_all(part.as_bytes()).unwrap();
                    std::thread::sleep(Duration::from_millis(20));
                }
                client.shutdown(Shutdown::Write).unwrap();
                let mut reply = String::new();
                client.read_to_string(&mut reply).unwrap();
                server.join().unwrap().unwrap();
                reply
            })
        };
        let path = "POST /v1/attest/challenge HTTP/1.1\r\n";
        for size in ["65537", "18446744073709551615", "-1", "x"] {
            let reply = ask(&[path, &format!("content-length: {size}\r\n\r\n"), "{}"]);
            assert!(reply.contains("Invalid JSON payload"), "{reply}");
            assert!(reply.starts_with("HTTP/1.0 400 Bad Request\r\n"), "{reply}");
        }
        let reply = ask(&[
            path,
            "Content-Length: 29\r\n\r",
            "\n{\"blade_id\":",
            " \"blade-mock-01\"}trailing",
        ]);
        assert!(reply.starts_with("HTTP/1.0 200 OK\r\n"), "{reply}");
        assert!(ask(&["HEAD / HTTP/1.1\r\n\r\n"]).ends_with("\r\n\r\n"));
        assert_eq!(ask(&["GET /health"]), "");
    }
}
