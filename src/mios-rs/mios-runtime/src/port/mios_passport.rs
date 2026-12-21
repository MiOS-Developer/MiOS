// AI-hint: Agent passports: provisions, rotates and publishes per-agent Ed25519 keys, and signs, hashes and verifies the envelopes that bind an agent to a database write.
// AI-related: usr/libexec/mios/mios-passport, usr/lib/mios/agent-pipe/mios_pipe/identity/principal.py, usr/lib/systemd/system/mios-passport-provision.service
use crate::support::{float_repr, run, Finished, Json, Outcome};
use base64::{
    alphabet,
    engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD},
    Engine,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-passport", main)];

const HELP: &str = "usage: mios-passport COMMAND [options]

MiOS agent passport (Ed25519) CLI

  provision [--agent NAME] [--force]  generate missing keypairs, all agents by default; --force rotates
  list [--json]                       list agent_keypair rows
  show AGENT                          print public key + kid as JSON
  public-key AGENT                    print the PEM public key
  sign --agent NAME --payload JSON [--table T]
                                      print a signed envelope for the payload
  verify --envelope JSON [--payload JSON] [--table T]
                                      exit 0 valid, 2 invalid, 3 no public key
  rotate AGENT                        replace an agent's key and retire the old kid
  hash --payload JSON [--table T]     print the op_hash of a payload

JSON is @path, - for stdin, or the literal text; T defaults to external.
";

/// DER header of a SubjectPublicKeyInfo holding a 32-byte Ed25519 key.
const PUBLIC_DER: [u8; 12] = [48, 42, 48, 5, 6, 3, 43, 101, 112, 3, 33, 0];
const PEM_BEGIN: &str = "-----BEGIN PUBLIC KEY-----";
const PEM_END: &str = "-----END PUBLIC KEY-----";

/// Command, options that take a value, flags, required options, whether it takes an AGENT.
type Shape = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
    &'static [&'static str],
    bool,
);
const COMMANDS: &[Shape] = &[
    ("provision", &["--agent"], &["--force"], &[], false),
    ("list", &[], &["--json"], &[], false),
    ("show", &[], &[], &[], true),
    ("public-key", &[], &[], &[], true),
    (
        "sign",
        &["--agent", "--payload", "--table"],
        &[],
        &["--agent", "--payload"],
        false,
    ),
    (
        "verify",
        &["--envelope", "--payload", "--table"],
        &[],
        &["--envelope"],
        false,
    ),
    ("rotate", &[], &[], &[], true),
    (
        "hash",
        &["--payload", "--table"],
        &[],
        &["--payload"],
        false,
    ),
];

fn main(args: &[String]) -> i32 {
    let command = args.first().map_or("", String::as_str);
    let result = match COMMANDS.iter().find(|shape| shape.0 == command) {
        _ if ["-h", "--help"].contains(&command) => emit(HELP),
        None => return usage("expected a command"),
        Some(shape) => match options(shape, &args[1..]) {
            Err(problem) => return usage(&format!("{command}: {problem}")),
            Ok(None) => emit(HELP),
            Ok(Some(given)) => Passports::from_env().command(command, &given),
        },
    };
    result.unwrap_or_else(|error| {
        let failed = if ["sign", "rotate"].contains(&command) {
            format!("{command} failed: ")
        } else {
            String::new()
        };
        eprintln!("mios-passport: {failed}{error}");
        1
    })
}

fn usage(problem: &str) -> i32 {
    eprintln!("{HELP}\nmios-passport: error: {problem}");
    2
}

fn emit(text: &str) -> Outcome<i32> {
    let mut out = std::io::stdout();
    out.write_all(text.as_bytes())?;
    out.flush()?;
    Ok(0)
}

/// None when help was asked for; the AGENT argument is stored under "--agent".
fn options(shape: &Shape, args: &[String]) -> Result<Option<HashMap<String, String>>, String> {
    let (_, valued, flags, required, takes_agent) = *shape;
    let mut given = HashMap::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(name, value)| (name, Some(value)));
        if arg == "-h" || arg == "--help" {
            return Ok(None);
        } else if valued.contains(&name) {
            let value = inline
                .or_else(|| {
                    let next = args.next().map(String::as_str);
                    next.filter(|next| *next == "-" || !next.starts_with('-'))
                })
                .ok_or_else(|| format!("argument {name}: expected one argument"))?;
            given.insert(name.to_owned(), value.to_owned());
        } else if flags.contains(&arg.as_str()) {
            given.insert(arg.clone(), String::new());
        } else if takes_agent && !arg.starts_with('-') && !given.contains_key("--agent") {
            given.insert("--agent".into(), arg.clone());
        } else {
            return Err(format!("unrecognized argument: {arg}"));
        }
    }
    if takes_agent && !given.contains_key("--agent") {
        return Err("an agent name is required".into());
    }
    match required.iter().find(|name| !given.contains_key(**name)) {
        Some(name) => Err(format!("{name} is required")),
        None => Ok(Some(given)),
    }
}

struct Passports {
    enabled: bool,
    algo: String,
    key_dir: PathBuf,
    agents: Vec<String>,
    pg_query: String,
}

impl Passports {
    fn from_env() -> Self {
        let env = |name: &str, default: &str| std::env::var(name).unwrap_or(default.into());
        let mut agents = env("MIOS_PASSPORT_AGENTS", "");
        if agents.trim().is_empty() {
            agents = "agent-pipe,hermes,mios-daemon,opencode,cron-director".into();
        }
        Passports {
            enabled: !["false", "0", "no"]
                .contains(&env("MIOS_PASSPORT_ENABLE", "true").to_lowercase().as_str()),
            algo: env("MIOS_PASSPORT_ALGO", "ed25519"),
            key_dir: env("MIOS_PASSPORT_KEY_DIR", "/var/lib/mios/agent-passports").into(),
            agents: agents
                .split(',')
                .map(|agent| agent.trim().to_owned())
                .filter(|agent| !agent.is_empty())
                .collect(),
            pg_query: env("MIOS_PG_QUERY_BIN", "/usr/libexec/mios/mios-pg-query"),
        }
    }

    fn command(&self, command: &str, given: &HashMap<String, String>) -> Outcome<i32> {
        let option = |name: &str| given.get(name).map(String::as_str);
        let agent = option("--agent").unwrap_or_default();
        let table = option("--table").unwrap_or("external");
        let payload = || json_argument(option("--payload").unwrap_or_default());
        match command {
            "provision" => Ok(self.provision(agent, given.contains_key("--force"))),
            "list" => self.list(given.contains_key("--json")),
            "show" => {
                let pem = self.public_key(agent)?.ok_or_else(|| self.no_key(agent))?;
                let shown = Json::Dict(vec![
                    ("agent".into(), Json::Str(agent.into())),
                    ("kid".into(), Json::Str(self.kid(agent)?)),
                    ("alg".into(), Json::Str(self.algo.clone())),
                    ("public_key_pem".into(), Json::Str(pem)),
                ]);
                emit(&(shown.pretty(2, false, true) + "\n"))
            }
            "public-key" => emit(&self.public_key(agent)?.ok_or_else(|| self.no_key(agent))?),
            "sign" => {
                let hash = op_hash(or_external(table), &payload()?)?;
                emit(&(self.sign(agent, &hash)?.pretty(2, false, true) + "\n"))
            }
            "verify" => {
                let envelope =
                    Json::parse(&json_argument(option("--envelope").unwrap_or_default())?)?;
                let expected = match option("--payload") {
                    Some(_) => Some(op_hash(or_external(table), &payload()?)?),
                    None => None,
                };
                let (code, reason) = self.verify(&envelope, expected.as_deref())?;
                let field = |name: &str| envelope.get(name).cloned().unwrap_or(Json::Null);
                let verdict = Json::Dict(vec![
                    ("ok".into(), Json::Bool(code == 0)),
                    ("reason".into(), Json::Str(reason)),
                    ("agent".into(), field("agent")),
                    ("kid".into(), field("kid")),
                ]);
                emit(&(verdict.pretty(2, false, true) + "\n"))?;
                Ok(code)
            }
            "rotate" => {
                let kid = self.write_keypair(agent)?;
                eprintln!("mios-passport: rotated {agent} -> {kid}");
                Ok(0)
            }
            _ => emit(&(op_hash(table, &payload()?)? + "\n")),
        }
    }

    /// Rows of one SQL statement; none when the database cannot answer, so the key files keep working offline.
    fn pg(&self, sql: &str) -> Vec<Vec<String>> {
        let done = match run(&[&self.pg_query, sql], None, Some(Duration::from_secs(15))) {
            Ok(done) if !done.timed_out => done,
            Ok(_) => {
                eprintln!("mios-passport: pgvector unreachable: timed out after 15 seconds");
                return Vec::new();
            }
            Err(error) => {
                eprintln!(
                    "mios-passport: pgvector unreachable: {}: {error}",
                    self.pg_query
                );
                return Vec::new();
            }
        };
        if done.code != 0 {
            let error: String = String::from_utf8_lossy(&done.stderr)
                .chars()
                .take(300)
                .collect();
            eprintln!("mios-passport: pgvector error: {}", error.trim_end());
            return Vec::new();
        }
        String::from_utf8_lossy(&done.stdout)
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| line.split('\t').map(str::to_owned).collect())
            .collect()
    }

    fn agent_dir(&self, agent: &str) -> Outcome<PathBuf> {
        if !valid_agent(agent) {
            return Err(format!("invalid agent name: '{agent}'").into());
        }
        Ok(self.key_dir.join(agent))
    }

    fn no_key(&self, agent: &str) -> String {
        let path = self.key_dir.join(agent).join("public.key");
        format!(
            "no public key for agent '{agent}' (neither {} nor agent_keypair row)",
            path.display()
        )
    }

    /// The key file, else the live agent_keypair row, else None.
    fn public_key(&self, agent: &str) -> Outcome<Option<String>> {
        let path = self.agent_dir(agent)?.join("public.key");
        let pem = if path.exists() {
            read(&path)?
        } else {
            let rows = self.pg(&format!(
                "SELECT replace(public_key_pem, E'\\n', E'\\x01') FROM agent_keypair \
                 WHERE agent = {} AND retired = false ORDER BY provisioned_at DESC LIMIT 1;",
                quoted(agent)
            ));
            match rows.first() {
                Some(row) => row[0].replace('\x01', "\n"),
                None => return Ok(None),
            }
        };
        normal_public_pem(&pem)
            .map(Some)
            .ok_or_else(|| format!("the public key of {agent} is not an Ed25519 PEM key").into())
    }

    fn kid(&self, agent: &str) -> Outcome<String> {
        let path = self.agent_dir(agent)?.join("kid");
        let kid = if path.exists() {
            read(&path)?
        } else {
            String::new()
        };
        Ok(match kid.trim() {
            "" => format!("{agent}-v1"),
            kid => kid.to_owned(),
        })
    }

    fn sign(&self, agent: &str, hash: &str) -> Outcome<Json> {
        let text = |value: &str| Json::Str(value.to_owned());
        if !self.enabled {
            return Ok(Json::Dict(vec![
                ("disabled".into(), Json::Bool(true)),
                ("agent".into(), text(agent)),
            ]));
        }
        let key = self.agent_dir(agent)?.join("private.key");
        fs::File::open(&key).map_err(|error| format!("{}: {error}", key.display()))?;
        let mut nonce = [0; 16];
        fs::File::open("/dev/urandom")?.read_exact(&mut nonce)?;
        let nonce = STANDARD.encode(nonce);
        let ts = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let work = tempfile::tempdir()?;
        let message = held(
            work.path(),
            "message",
            &signed_text(agent, &ts, &nonce, hash),
        )?;
        // The empty passphrase makes an encrypted key fail instead of prompting.
        let key = key.to_string_lossy();
        let signature = succeeded(openssl(
            &[
                "pkeyutl", "-sign", "-rawin", "-passin", "pass:", "-inkey", &key, "-in", &message,
            ],
            None,
        )?)?;
        if signature.len() != 64 {
            return Err(format!("the private key of {agent} is not an Ed25519 key").into());
        }
        Ok(Json::Dict(vec![
            ("agent".into(), text(agent)),
            ("ts".into(), text(&ts)),
            ("nonce".into(), text(&nonce)),
            ("op_hash".into(), text(hash)),
            ("alg".into(), text(&self.algo)),
            ("kid".into(), Json::Str(self.kid(agent)?)),
            ("sig".into(), Json::Str(STANDARD.encode(signature))),
        ]))
    }

    /// The exit status and reason: 0 valid, 2 invalid, 3 no public key.
    /// `expected` is the hash of the payload the caller holds; without it only attribution is proven.
    fn verify(&self, envelope: &Json, expected: Option<&str>) -> Outcome<(i32, String)> {
        let invalid = |reason: String| Ok((2, reason));
        let field = |name| {
            envelope
                .get(name)
                .and_then(Json::as_str)
                .filter(|v| !v.is_empty())
        };
        let (Some(agent), Some(ts), Some(nonce), Some(hash), Some(signature)) = (
            field("agent"),
            field("ts"),
            field("nonce"),
            field("op_hash"),
            field("sig"),
        ) else {
            return invalid("envelope_missing_field".into());
        };
        if let Some(alg) = envelope
            .get("alg")
            .filter(|alg| alg.as_str() != Some("ed25519"))
        {
            let named = alg
                .as_str()
                .map_or_else(|| alg.dumps(false, true), str::to_owned);
            return invalid(format!("unsupported_alg:{named}"));
        }
        if let Some(expected) = expected.filter(|expected| *expected != hash) {
            return invalid(format!("op_hash_mismatch:got_{hash}_want_{expected}"));
        }
        let Some(pem) = self.public_key(agent)? else {
            return Ok((3, format!("no_public_key:{}", self.no_key(agent))));
        };
        let signature = match signature_bytes(signature) {
            Ok(bytes) if bytes.len() == 64 => bytes,
            Ok(_) => return invalid("invalid_signature".into()),
            Err(error) => return invalid(format!("verify_error:{error}")),
        };
        let work = tempfile::tempdir()?;
        let key = held(work.path(), "key", pem.as_bytes())?;
        let message = held(work.path(), "message", &signed_text(agent, ts, nonce, hash))?;
        let signature = held(work.path(), "signature", &signature)?;
        let done = openssl(
            &[
                "pkeyutl", "-verify", "-rawin", "-pubin", "-inkey", &key, "-in", &message,
                "-sigfile", &signature,
            ],
            None,
        )?;
        let refused = "Signature Verification Failure";
        if String::from_utf8_lossy(&done.stdout).contains(refused) {
            return invalid("invalid_signature".into());
        }
        match succeeded(done) {
            Ok(_) => Ok((0, "ok".into())),
            Err(error) => invalid(format!("verify_error:{error}")),
        }
    }

    /// Replace the agent's keypair on disk, then in the registry; returns the new kid.
    fn write_keypair(&self, agent: &str) -> Outcome<String> {
        let dir = self.agent_dir(agent)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(&dir)
            .map_err(|error| format!("{}: {error}", dir.display()))?;
        let kid_path = dir.join("kid");
        let version = if kid_path.exists() {
            read(&kid_path)?
                .trim()
                .strip_prefix(&format!("{agent}-v"))
                .and_then(|version| version.parse::<u64>().ok())
                .map_or(2, |version| version.saturating_add(1))
        } else {
            1
        };
        let kid = format!("{agent}-v{version}");
        let private = succeeded(openssl(&["genpkey", "-algorithm", "ed25519"], None)?)?;
        let public = succeeded(openssl(&["pkey", "-pubout"], Some(&private))?)?;
        let public = normal_public_pem(&String::from_utf8_lossy(&public))
            .ok_or("openssl gave no Ed25519 public key")?;
        replace(&dir.join("private.key"), &private, 0o600)?;
        replace(&dir.join("public.key"), public.as_bytes(), 0o644)?;
        fs::write(&kid_path, &kid)?;
        self.pg(&format!(
            "UPDATE agent_keypair SET retired = true, rotated_at = now() \
             WHERE agent = {} AND retired = false;",
            quoted(agent)
        ));
        self.pg(&format!(
            "INSERT INTO agent_keypair (agent, kid, alg, public_key_pem, provisioned_at, retired) \
             VALUES ({}, {}, {}, {}, now(), false);",
            quoted(agent),
            quoted(&kid),
            quoted(&self.algo),
            quoted(&public)
        ));
        Ok(kid)
    }

    fn provision(&self, only: &str, force: bool) -> i32 {
        let one = [only.to_owned()];
        let agents = if only.is_empty() {
            &self.agents[..]
        } else {
            &one
        };
        let (mut new, mut kept) = (0, 0);
        for agent in agents {
            if !valid_agent(agent) {
                eprintln!("mios-passport: skip invalid agent name '{agent}'");
                continue;
            }
            let keep = !force && self.key_dir.join(agent).join("private.key").exists();
            let written = if keep {
                self.kid(agent)
            } else {
                self.write_keypair(agent)
            };
            match written {
                Err(error) => eprintln!("mios-passport: provision {agent} failed: {error}"),
                Ok(kid) if keep => {
                    kept += 1;
                    eprintln!("  [=] {agent}  kid={kid}  (kept)");
                }
                Ok(kid) => {
                    new += 1;
                    let how = if force {
                        "force-rotated"
                    } else {
                        "first-provision"
                    };
                    eprintln!("  [+] {agent}  kid={kid}  ({how})");
                }
            }
        }
        eprintln!("mios-passport: provisioned {new} new keypair(s); {kept} kept");
        0
    }

    fn list(&self, json: bool) -> Outcome<i32> {
        const COLUMNS: [&str; 6] = [
            "agent",
            "kid",
            "alg",
            "provisioned_at",
            "rotated_at",
            "retired",
        ];
        let mut rows = self.pg(&format!(
            "SELECT {} FROM agent_keypair ORDER BY agent, provisioned_at;",
            COLUMNS.join(", ")
        ));
        rows.iter_mut().for_each(|row| row.resize(6, String::new()));
        if json {
            let rows = rows.into_iter().map(|row| {
                let cells = COLUMNS.iter().zip(row).map(|(name, cell)| {
                    let cell = match *name {
                        "retired" => Json::Bool(cell == "t"),
                        _ => Json::Str(cell),
                    };
                    (name.to_string(), cell)
                });
                Json::Dict(cells.collect())
            });
            return emit(&(Json::List(rows.collect()).pretty(2, false, true) + "\n"));
        }
        if rows.is_empty() {
            eprintln!("mios-passport: no agent_keypair rows");
        }
        let lines = rows.iter().map(|row| {
            let state = if row[5] == "t" { "retired" } else { "live" };
            format!(
                "{:<20}  {:<24}  {:<8}  {state:<7}  {}\n",
                row[0], row[1], row[2], row[3]
            )
        });
        emit(&lines.collect::<String>())
    }
}

fn valid_agent(agent: &str) -> bool {
    let word = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    (1..=63).contains(&agent.len())
        && agent.bytes().all(|c| word(c) || c == b'_' || c == b'-')
        && agent.bytes().next().is_some_and(word)
}

fn or_external(table: &str) -> &str {
    if table.is_empty() {
        "external"
    } else {
        table
    }
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn read(path: &Path) -> Outcome<String> {
    fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()).into())
}

fn json_argument(spec: &str) -> Outcome<String> {
    match spec.strip_prefix('@') {
        Some(path) => read(Path::new(path)),
        None if spec == "-" => Ok(std::io::read_to_string(std::io::stdin())?),
        None => Ok(spec.to_owned()),
    }
}

/// sha256 of `table:` and the payload's sorted compact JSON, without its own top-level passport.
fn op_hash(table: &str, payload: &str) -> Outcome<String> {
    // Json holds i64 and f64 only, and a digit lost here would change the hash. So each number
    // travels as the string "n<text Python prints>" and each string as "s<itself>".
    let tokens = regex::Regex::new(
        r#"(?s)"(?:[^"\\]|\\.)*"|-?(?:0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?|NaN|-?Infinity"#,
    )?;
    let tagged = tokens.replace_all(payload, |found: &regex::Captures| {
        let token = &found[0];
        let after = payload[found.get(0).map_or(0, |all| all.end())..].trim_start();
        match token.strip_prefix('"') {
            Some(rest) => format!("\"s{rest}"),
            // A number is no key: left bare, the parser refuses it.
            None if after.starts_with(':') => token.into(),
            None if token == "-0" => "\"n0\"".into(),
            None if found.get(1).or(found.get(2)).is_some() => {
                format!("\"n{}\"", token.parse().map_or(token.into(), python_float))
            }
            None => format!("\"n{token}\""),
        }
    });
    let mut fields = match Json::parse(&tagged)? {
        Json::Dict(fields) => fields,
        Json::Null => Vec::new(),
        Json::List(rows) if rows.is_empty() => Vec::new(),
        _ => return Err("the payload is not a JSON object".into()),
    };
    fields.retain(|field| field.0 != "spassport");
    let canonical = Json::Dict(fields).compact(true, true);
    let canonical = regex::Regex::new(r#""(?:s((?:[^"\\]|\\.)*")|n([^"]*)")"#)?.replace_all(
        &canonical,
        |found: &regex::Captures| match found.get(1) {
            Some(text) => format!("\"{}", text.as_str()),
            None => found[2].to_owned(),
        },
    );
    let digest = Sha256::digest(format!("{table}:{canonical}"));
    Ok(format!("sha256:{digest:x}"))
}

/// float_repr, with the last digit of an exact tie rounded to even as Python does (…499.25 is …499.2).
fn python_float(value: f64) -> String {
    let text = float_repr(value);
    match text.split_once('.') {
        Some((_, decimals)) if !text.contains('e') => format!("{value:.*}", decimals.len()),
        _ => text,
    }
}

/// Base64 as Python reads it: line breaks and other characters outside the alphabet are skipped.
fn signature_bytes(text: &str) -> Result<Vec<u8>, base64::DecodeError> {
    let digits = text
        .bytes()
        .filter(|c| c.is_ascii_alphanumeric() || b"+/=".contains(c));
    let lenient = GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true);
    GeneralPurpose::new(&alphabet::STANDARD, lenient).decode(digits.collect::<Vec<u8>>())
}

/// The signed bytes. Changing them breaks every passport already issued.
fn signed_text(agent: &str, ts: &str, nonce: &str, hash: &str) -> Vec<u8> {
    format!("{agent}\n{ts}\n{nonce}\n{hash}").into_bytes()
}

/// The key re-encoded as PEM, or None unless `text` holds an Ed25519 public key.
fn normal_public_pem(text: &str) -> Option<String> {
    let body = text.split_once(PEM_BEGIN)?.1.split_once(PEM_END)?.0;
    let body: String = body.split_whitespace().collect();
    let der = STANDARD.decode(&body).ok()?;
    (der.len() == 44 && der.starts_with(&PUBLIC_DER))
        .then(|| format!("{PEM_BEGIN}\n{body}\n{PEM_END}\n"))
}

fn openssl(args: &[&str], input: Option<&[u8]>) -> Outcome<Finished> {
    let argv = [&["openssl"], args].concat();
    run(&argv, input, None).map_err(|error| format!("openssl: {error}").into())
}

fn succeeded(done: Finished) -> Outcome<Vec<u8>> {
    if done.code == 0 {
        return Ok(done.stdout);
    }
    let error = String::from_utf8_lossy(&done.stderr);
    Err(format!("openssl: {}", error.lines().next().unwrap_or("failed")).into())
}

/// openssl reads the message, key and signature of an Ed25519 operation from files only.
fn held(dir: &Path, name: &str, bytes: &[u8]) -> Outcome<String> {
    let path = dir.join(name);
    fs::write(&path, bytes)?;
    Ok(path.to_string_lossy().into_owned())
}

fn replace(path: &Path, bytes: &[u8], mode: u32) -> Outcome<()> {
    let new = path.with_extension("key.new");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(&new)?;
    // Before the bytes: a leftover file keeps its old mode and the umask may narrow a new one.
    file.set_permissions(fs::Permissions::from_mode(mode))?;
    file.write_all(bytes)?;
    Ok(fs::rename(&new, path)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEM: &str = "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEAyHzvocVU1JlIixZ/0i/7eg+c0av1wGRpaeWqgBSZm7E=\n-----END PUBLIC KEY-----\n";
    const HASH: &str = "sha256:fa701f5d9f3bccdd25b06a51c32e8cdc3727e1e0b9c1192e95efe393b7226230";

    fn passports(dir: &Path) -> Passports {
        Passports {
            enabled: true,
            algo: "ed25519".into(),
            key_dir: dir.into(),
            agents: vec!["one".into(), "Bad!".into()],
            pg_query: "/bin/false".into(),
        }
    }

    /// An envelope the Python program signed with the key above.
    fn issued() -> Json {
        Json::parse(&format!(
            r#"{{"agent":"hermes","ts":"2026-12-21T23:09:04Z","nonce":"4W4vW4cairvUOVEBeaubwg==","op_hash":"{HASH}","alg":"ed25519","kid":"hermes-v2","sig":"7q7xs1H6jwRHKalR3T9EV1Rb3sYEnc1r4g7pc11CaUWvooT7xSxLrh2H3edTZxFBzYUDOG+PDcdjLhLVOP/CBA=="}}"#
        ))
        .unwrap()
    }

    fn with(envelope: &Json, name: &str, value: &str) -> Json {
        let Json::Dict(mut fields) = envelope.clone() else {
            panic!()
        };
        fields.iter_mut().find(|f| f.0 == name).unwrap().1 = Json::Str(value.into());
        Json::Dict(fields)
    }

    #[test]
    fn hashes_are_the_ones_python_computes() {
        let payload = r#"{"b":[1,2.50,1e20,-0,-0.0,123456789012345678901,0.1234567890123456789,NaN],"a":"é\n\u007f😀 1.50","passport":{"x":1},"c":{"z":null,"a":true,"passport":1},"d":1,"d":[]}"#;
        assert_eq!(op_hash("t", payload).unwrap(), HASH);
        assert_eq!(
            op_hash("external", "[]").unwrap(),
            "sha256:87b7a21fd72549249a32347684246196f68a3bbbec0fc359bd1fe799b48de975"
        );
        assert_eq!(
            ["674859749287499.25", "2", "1e20", "1e-7", "-0.0"]
                .map(|n| python_float(n.parse().unwrap())),
            ["674859749287499.2", "2.0", "1e+20", "1e-07", "-0.0"]
        );
        for bad in [
            "[1]",
            "{bad",
            r#"{"a":01}"#,
            r#"{"a":-}"#,
            "{1:2}",
            r#"{"a":{NaN : 1}}"#,
            "",
        ] {
            assert!(op_hash("t", bad).is_err(), "{bad}");
        }
        let number = op_hash("t", r#"{"a":1}"#).unwrap();
        assert_ne!(number, op_hash("t", r#"{"a":"1"}"#).unwrap());
        assert_ne!(number, op_hash("t", r#"{"a":"n1"}"#).unwrap());
    }

    #[test]
    fn a_python_envelope_verifies_and_every_change_to_it_fails() {
        let dir = tempfile::tempdir().unwrap();
        let store = passports(dir.path());
        let good = issued();
        assert_eq!(store.verify(&good, None).unwrap().0, 3);
        fs::create_dir(dir.path().join("hermes")).unwrap();
        fs::write(dir.path().join("hermes/public.key"), PEM).unwrap();
        assert_eq!(store.verify(&good, Some(HASH)).unwrap(), (0, "ok".into()));
        let sig = good.get("sig").and_then(Json::as_str).unwrap();
        let wrapped = with(&good, "sig", &format!("{}\n{}\n", &sig[..64], &sig[64..]));
        assert_eq!(store.verify(&wrapped, None).unwrap().0, 0);
        for (name, value, reason) in [
            ("ts", "2026-12-21T23:09:05Z", "invalid_signature"),
            ("sig", "AAAA", "invalid_signature"),
            ("alg", "rsa", "unsupported_alg:rsa"),
            ("nonce", "", "envelope_missing_field"),
        ] {
            let verdict = store.verify(&with(&good, name, value), None).unwrap();
            assert_eq!(verdict, (2, reason.into()));
        }
        let other = store.verify(&good, Some("sha256:0")).unwrap();
        assert!(other.0 == 2 && other.1.starts_with("op_hash_mismatch:got_"));
        assert!(store.verify(&with(&good, "agent", "../x"), None).is_err());
        fs::write(dir.path().join("hermes/public.key"), "junk").unwrap();
        assert!(store.verify(&good, None).is_err());
    }

    #[test]
    fn provisioning_keeps_keys_and_rotation_replaces_them() {
        let dir = tempfile::tempdir().unwrap();
        let store = passports(dir.path());
        let file = |name: &str| dir.path().join("one").join(name);
        let mode = |name| fs::metadata(file(name)).unwrap().permissions().mode() & 0o777;
        assert_eq!(store.provision("", false), 0);
        assert!(!dir.path().join("Bad!").exists());
        assert_eq!((mode("private.key"), mode("public.key")), (0o600, 0o644));
        let first = fs::read(file("private.key")).unwrap();
        store.provision("", false);
        assert_eq!(fs::read(file("private.key")).unwrap(), first);
        let old = store.sign("one", "sha256:1").unwrap();
        assert_eq!(store.verify(&old, None).unwrap().0, 0);
        // A leftover from an interrupted run must not lend the new key its open mode.
        fs::write(file("private.key.new"), "x").unwrap();
        assert_eq!(store.write_keypair("one").unwrap(), "one-v2");
        assert_eq!(mode("private.key"), 0o600);
        assert_eq!(store.verify(&old, None).unwrap().0, 2);
        assert!(store.write_keypair("../x").is_err());
        assert!(store.sign("two", "sha256:1").is_err());
    }
}
