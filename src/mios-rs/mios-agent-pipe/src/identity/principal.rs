// AI-hint: Signs and verifies this service's agent passports, and the signed "on whose behalf" block of delegated agent messages.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/identity/principal.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs
use crate::{
    app::{App, Part},
    info, py,
    server::settings::Settings,
    warning,
};
use base64::{
    alphabet,
    engine::{
        general_purpose::{GeneralPurpose, NO_PAD, STANDARD},
        Engine,
    },
};
use ed25519_dalek::{
    pkcs8::{DecodePrivateKey, DecodePublicKey},
    Signature, Signer, SigningKey, Verifier, VerifyingKey,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

/// The message metadata key that carries the delegation block.
pub const METADATA_KEY: &str = "mios_principal";

/// The table name delegation blocks are signed under.
const TABLE: &str = "a2a_delegation";

/// What tells one content of a file from another: device, inode, modification time, size.
#[derive(Clone, Copy, PartialEq)]
struct FileState(u64, u64, (i64, i64), u64);

/// None when the file cannot be looked up.
fn file_state(path: &Path) -> Option<FileState> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = (meta.mtime(), meta.mtime_nsec());
    Some(FileState(meta.dev(), meta.ino(), modified, meta.size()))
}

/// The last attempt to read the private key: the file's state before it, and the key it gave.
type PrivateRead = (Option<FileState>, Option<SigningKey>);

/// The passport settings, and the keys already read from disk. Each key is kept with the state of
/// its file, so a rotation takes effect at once: the replaced key must stop verifying.
pub struct PassportKeys {
    enable: bool,
    algo: String,
    key_dir: PathBuf,
    agent_name: String,
    private: Mutex<Option<PrivateRead>>,
    public: Mutex<HashMap<PathBuf, (FileState, VerifyingKey)>>,
}

impl Part for PassportKeys {
    fn build(app: &App) -> Self {
        let settings = app.part::<Settings>();
        PassportKeys {
            enable: settings.passport_enable,
            algo: settings.passport_algo.clone(),
            key_dir: settings.passport_key_dir.clone().into(),
            agent_name: settings.passport_agent_name.clone(),
            private: Mutex::default(),
            public: Mutex::default(),
        }
    }
}

impl PassportKeys {
    /// The path of one of an agent's key files; None for a name that could leave the key directory.
    /// Names arrive in messages and requests, so every key path is built here.
    fn key_file(&self, agent: &str, file: &str) -> Option<PathBuf> {
        is_agent_name(agent).then(|| self.key_dir.join(agent).join(file))
    }
}

/// The whole name matches `[a-z0-9][a-z0-9_-]{0,62}`, the names `mios-passport` makes keys for.
fn is_agent_name(name: &str) -> bool {
    name.len() <= 63
        && !name.starts_with(['_', '-'])
        && !name.is_empty()
        && name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

/// The hex SHA-256 of a text.
pub(crate) fn text_digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

/// `sha256:` and the digest of `table:` plus the canonical fields; the `mios-passport` command
/// computes the same, so each side verifies what the other signed.
fn op_hash(table: &str, fields: &Value) -> String {
    op_hash_of(table, fields, |canonical| canonical)
}

/// `op_hash` for fields whose canonical text `finish` still completes.
pub(crate) fn op_hash_of(
    table: &str,
    fields: &Value,
    finish: impl FnOnce(String) -> String,
) -> String {
    let mut fields = fields.as_object().cloned().unwrap_or_default();
    fields.shift_remove("passport");
    let canonical = finish(py::json(&Value::Object(fields)).compact(true, true));
    format!("sha256:{}", text_digest(&format!("{table}:{canonical}")))
}

/// What a passport's signature covers.
fn signed_text(agent: &str, ts: &str, nonce: &str, op_hash: &str) -> String {
    format!("{agent}\n{ts}\n{nonce}\n{op_hash}")
}

/// `base64.b64decode(text)`: characters outside the alphabet and padding inside the data are
/// skipped; the padding at the end must complete the last group.
pub(crate) fn b64decode(text: &str) -> Result<Vec<u8>, String> {
    const LENIENT: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD,
        NO_PAD.with_decode_allow_trailing_bits(true),
    );
    if !text.is_ascii() {
        return Err("string argument should contain only ASCII characters".into());
    }
    let (mut data, mut pads) = (Vec::new(), 0);
    for byte in text.bytes() {
        match byte {
            b'=' => pads += 1,
            b'+' | b'/' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => {
                pads = 0;
                data.push(byte);
            }
            _ => {}
        }
    }
    match data.len() % 4 {
        1 => Err(format!(
            "Invalid base64-encoded string: number of data characters ({}) cannot be 1 more than a multiple of 4",
            data.len()
        )),
        rest @ (2 | 3) if rest + pads < 4 => Err("Incorrect padding".into()),
        _ => LENIENT.decode(data).map_err(|e| e.to_string()),
    }
}

/// What `agent` has seen of `peer`'s work, as it goes into the claims; None unless it is whole, in range and about the
/// two of them.
fn routing_attestation_claim(value: &Value, agent: &str, peer: &str) -> Option<Value> {
    let value = value.as_object()?;
    let number = |name| value.get(name).filter(|value| !value.is_boolean());
    // `py::int` caps what is larger: no such count is real, and the capped one would be signed as if it were.
    let real = |count: &i64| (0..i64::MAX).contains(count);
    let count = |name| number(name).and_then(py::int).filter(real);
    let named = |name, wanted| value.get(name).and_then(Value::as_str) == Some(wanted);
    let (successes, failures) = (count("observed_successes")?, count("observed_failures")?);
    let quality = number("quality").and_then(py::float)?;
    let source = "local_observed_delegation_outcomes";
    let whole = number("version").and_then(Value::as_f64) == Some(1.0)
        && named("peer_id", peer)
        && named("evaluator", agent)
        && named("source", source)
        && (successes > 0 || failures > 0)
        && (0.0..=1.0).contains(&quality);
    whole.then(|| {
        json!({
            "version": 1, "peer_id": peer, "evaluator": agent, "observed_successes": successes,
            "observed_failures": failures, "quality": quality, "source": source,
        })
    })
}

/// Whether the claim is exactly what its own values give, a whole number being equal to its float as in Python.
fn attested(claims: &Value) -> bool {
    let given = &claims["routing_attestation"];
    let [agent, peer] = ["agent", "peer"].map(|name| py::str_or_empty(&claims[name]));
    let Some(Value::Object(seen)) = routing_attestation_claim(given, &agent, &peer) else {
        return false;
    };
    let same = |(name, value): (&String, &Value)| match value.as_f64() {
        Some(number) => given[name].as_f64() == Some(number),
        None => given[name] == *value,
    };
    given
        .as_object()
        .is_some_and(|given| given.len() == seen.len())
        && seen.iter().all(same)
}

/// `{"claims", "passport"}`, signed as this service (Python's `agent` and `sign_fn` arguments);
/// the passport is null without a key, which leaves the claims unsigned but attributable.
pub fn build_metadata(
    app: &Arc<App>,
    principal: &str,
    peer_id: &str,
    context_id: Option<&str>,
    text: &str,
    routing_attestation: Option<&Value>,
) -> Value {
    let agent = &app.part::<PassportKeys>().agent_name;
    let mut claims = json!({
        "agent": agent,
        "principal": principal,
        "peer": peer_id,
        "context": context_id.unwrap_or_default(),
        "text_sha256": text_digest(text),
    });
    let seen = routing_attestation.and_then(|seen| routing_attestation_claim(seen, agent, peer_id));
    if let Some(seen) = seen {
        claims["routing_attestation"] = seen;
    }
    let passport = passport_sign(app, TABLE, &claims);
    json!({"claims": claims, "passport": passport})
}

/// (verdict, reason, claims); the verdict is None when the metadata has no delegation block.
/// A true verdict means the claims name the agent whose key signed them.
pub fn verify(
    app: &Arc<App>,
    metadata: Option<&Value>,
    delivered_text: &str,
) -> (Option<bool>, String, Value) {
    let Some(block) = metadata
        .and_then(|metadata| metadata.get(METADATA_KEY))
        .and_then(Value::as_object)
    else {
        return (None, "absent".into(), Value::Object(Map::new()));
    };
    let claims = block
        .get("claims")
        .filter(|claims| claims.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    if claims["text_sha256"].as_str() != Some(&text_digest(delivered_text)) {
        return (Some(false), "text_digest_mismatch".into(), claims);
    }
    if claims.get("routing_attestation").is_some() && !attested(&claims) {
        return (Some(false), "invalid_routing_attestation".into(), claims);
    }
    let Some(passport) = block
        .get("passport")
        .filter(|passport| passport.is_object())
    else {
        return (Some(false), "unsigned".into(), claims);
    };
    let (ok, reason) = passport_verify(app, passport, Some((TABLE, &claims)));
    if ok && py::str_or_empty(&claims["agent"]) != py::str_or_empty(&passport["agent"]) {
        return (Some(false), "agent_mismatch".into(), claims);
    }
    (Some(ok), reason, claims)
}

/// The file's first PEM block, without the text and further blocks that may surround it; the
/// key parsers accept nothing but the block.
pub(crate) fn pem_block(raw: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(raw);
    let block = &text[text.find("-----BEGIN ")?..];
    let end = block.find("-----END ")?;
    let line = block[end..].find(['\r', '\n']);
    Some(block[..line.map_or(block.len(), |line| end + line)].to_owned())
}

/// This service's private key. A missing or unusable one is not read again until its file changes.
pub fn passport_load_priv(app: &Arc<App>) -> Option<SigningKey> {
    let keys = app.part::<PassportKeys>();
    if !keys.enable {
        return None;
    }
    let path = keys.key_file(&keys.agent_name, "private.key");
    let mut last = keys.private.lock().unwrap_or_else(PoisonError::into_inner);
    // Looked up before reading, so a key replaced in between is read again next time.
    let state = path.as_deref().and_then(file_state);
    if let Some((_, key)) = last.as_ref().filter(|(read, _)| *read == state) {
        return key.clone();
    }
    let key = read_private(&keys.agent_name, path.as_deref());
    *last = Some((state, key.clone()));
    key
}

/// `path` is None for an invalid agent name.
fn read_private(agent: &str, path: Option<&Path>) -> Option<SigningKey> {
    let Some(path) = path else {
        warning!(
            "passport: {} is not a valid agent name -- writes will be unsigned",
            py::repr_str(agent)
        );
        return None;
    };
    let read = std::fs::read(path);
    if matches!(&read, Err(e) if e.kind() == ErrorKind::NotFound) {
        warning!(
            "passport: no private key at {} for agent {agent} -- writes will be unsigned until `mios-passport provision` runs",
            path.display()
        );
        return None;
    }
    let key = read
        .map_err(|e| e.to_string())
        .and_then(|raw| pem_block(&raw).ok_or_else(|| "no PEM block".to_owned()))
        .and_then(|pem| SigningKey::from_pkcs8_pem(&pem).map_err(|e| e.to_string()));
    match key {
        Ok(key) => {
            info!(
                "passport: loaded private key for {agent} from {}",
                path.display()
            );
            Some(key)
        }
        Err(e) => {
            warning!(
                "passport: failed to load private key: {}: {e}",
                path.display()
            );
            None
        }
    }
}

/// The id of this service's current key.
pub fn passport_kid(app: &Arc<App>) -> String {
    agent_kid(app, &app.part::<PassportKeys>().agent_name)
}

/// The id on file for an agent's current key; `<agent>-v1` until a rotation writes one.
pub fn agent_kid(app: &Arc<App>, agent: &str) -> String {
    app.part::<PassportKeys>()
        .key_file(agent, "kid")
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|kid| py::strip(&kid).to_owned())
        .filter(|kid| !kid.is_empty())
        .unwrap_or_else(|| format!("{agent}-v1"))
}

/// An agent's public key; an invalid name has none, and only keys that were found are remembered.
pub fn passport_load_public(app: &Arc<App>, agent: &str) -> Option<VerifyingKey> {
    let keys = app.part::<PassportKeys>();
    let path = keys.key_file(agent, "public.key")?;
    let mut known = keys.public.lock().unwrap_or_else(PoisonError::into_inner);
    let state = file_state(&path);
    if let Some((_, key)) = known.get(&path).filter(|(read, _)| Some(*read) == state) {
        return Some(*key);
    }
    let read = std::fs::read(&path);
    if matches!(&read, Err(e) if e.kind() == ErrorKind::NotFound) {
        return None;
    }
    let key = read
        .map_err(|e| e.to_string())
        .and_then(|raw| pem_block(&raw).ok_or_else(|| "no PEM block".to_owned()))
        .and_then(|pem| VerifyingKey::from_public_key_pem(&pem).map_err(|e| e.to_string()));
    match key {
        Ok(key) => {
            if let Some(state) = state {
                known.insert(path, (state, key));
            }
            Some(key)
        }
        Err(e) => {
            warning!(
                "passport: pub key load failed for {agent}: {}: {e}",
                path.display()
            );
            None
        }
    }
}

/// The passport envelope for a row, or None when signing is off or has no key.
pub fn passport_sign(app: &Arc<App>, table: &str, fields: &Value) -> Option<Value> {
    let keys = app.part::<PassportKeys>();
    let key = passport_load_priv(app)?;
    let op_hash = op_hash(table, fields);
    let nonce = STANDARD.encode(rand::random::<[u8; 16]>());
    let ts = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let signature = key.sign(signed_text(&keys.agent_name, &ts, &nonce, &op_hash).as_bytes());
    Some(json!({
        "agent": keys.agent_name,
        "ts": ts,
        "nonce": nonce,
        "op_hash": op_hash,
        "alg": keys.algo,
        "kid": passport_kid(app),
        "sig": STANDARD.encode(signature.to_bytes()),
    }))
}

/// (ok, reason); `payload` is the (table, fields) the envelope must have been signed over.
pub fn passport_verify(
    app: &Arc<App>,
    envelope: &Value,
    payload: Option<(&str, &Value)>,
) -> (bool, String) {
    let expected = payload.map(|(table, fields)| op_hash(table, fields));
    passport_verify_hash(app, envelope, expected.as_deref())
}

/// `passport_verify` with the `op_hash` that the payload has.
pub fn passport_verify_hash(
    app: &Arc<App>,
    envelope: &Value,
    expected: Option<&str>,
) -> (bool, String) {
    match check_passport(app, envelope, expected) {
        Ok(()) => (true, "ok".into()),
        Err(reason) => (false, reason),
    }
}

fn check_passport(app: &Arc<App>, envelope: &Value, expected: Option<&str>) -> Result<(), String> {
    let envelope = envelope.as_object().ok_or("envelope_not_dict")?;
    let field = |name| {
        envelope
            .get(name)
            .filter(|value| py::truthy(value))
            .ok_or("envelope_missing_field")
    };
    let (agent, ts, nonce) = (field("agent")?, field("ts")?, field("nonce")?);
    let (declared, sig) = (field("op_hash")?, field("sig")?);
    if let Some(alg) = envelope.get("alg").filter(|alg| *alg != "ed25519") {
        return Err(format!("unsupported_alg:{}", py::str(alg)));
    }
    if expected.is_some_and(|expected| *declared != expected) {
        return Err("op_hash_mismatch".into());
    }
    let agent = py::str(agent);
    let key = passport_load_public(app, &agent).ok_or_else(|| format!("no_public_key:{agent}"))?;
    let sig = b64decode(&py::str(sig)).map_err(|e| format!("verify_error:{e}"))?;
    let text = signed_text(&agent, &py::str(ts), &py::str(nonce), &py::str(declared));
    check_signature(&key, text.as_bytes(), &sig)
}

/// `invalid_signature` unless `sig` is this key's signature of `message`.
pub(crate) fn check_signature(
    key: &VerifyingKey,
    message: &[u8],
    sig: &[u8],
) -> Result<(), String> {
    Signature::from_slice(sig)
        .and_then(|sig| key.verify(message, &sig))
        .map_err(|_| "invalid_signature".into())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The private key is the bytes 0 to 31.
    pub(crate) const PRIVATE: &str = "-----BEGIN PRIVATE KEY-----\n\
        MC4CAQAwBQYDK2VwBCIEIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4f\n\
        -----END PRIVATE KEY-----\n";
    pub(crate) const PUBLIC: &str = "-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAA6EHv/POEL4dcN0Y50vAmWfk1jCbpQ1fHdyGZBJVMbg=
-----END PUBLIC KEY-----
";

    /// An App whose key directory holds that key as agent-pipe's.
    pub(crate) fn keyed_app() -> (tempfile::TempDir, Arc<App>) {
        let dir = tempfile::tempdir().unwrap();
        let own = dir.path().join("agent-pipe");
        std::fs::create_dir(&own).unwrap();
        std::fs::write(own.join("private.key"), PRIVATE).unwrap();
        std::fs::write(own.join("public.key"), PUBLIC).unwrap();
        std::fs::write(own.join("kid"), "agent-pipe-v3\n").unwrap();
        let env = [("MIOS_PASSPORT_KEY_DIR", dir.path().to_str().unwrap())];
        let app = App::for_test("", &env);
        (dir, app)
    }

    /// Fields, and the envelope the Python service signed for them as table `tbl`.
    fn signed_by_python() -> (Value, Value) {
        (
            json!({"z": [1, 2.5, null, true, 1e20, 1e-7], "é": "naïve \u{7f} 😀", "a": {"k": "v"}, "passport": "old"}),
            json!({
                "agent": "agent-pipe",
                "ts": "2026-12-21T23:45:42Z",
                "nonce": "tesqEP4WnzmHihmVvxyoNA==",
                "op_hash": "sha256:02c02abba2a897ac6c8552699a8f0a1f5f580c25676d5d8e178b7e705708a15e",
                "alg": "ed25519",
                "kid": "agent-pipe-v3",
                "sig": "XLmFlG7u1bAsDKL1MRp5iy3gDfeuJuYa5TPIG9fMu568SIXYqx4tLokkP6rADfxVkE3+cywDpIDABPpo2lJwCg==",
            }),
        )
    }

    fn app_with(dir: &Path, more: &[(&str, &str)]) -> Arc<App> {
        let dir = [("MIOS_PASSPORT_KEY_DIR", dir.to_str().unwrap())];
        App::for_test("", &[&dir, more].concat())
    }

    #[test]
    fn only_what_was_signed_verifies() {
        let (dir, app) = keyed_app();
        let (fields, envelope) = signed_by_python();

        // Python's own digests, whole numbers up to 2 to the power 64 included.
        let digests = r#"
            tbl {"p": 9223372036854775808, "q": [18446744073709551615, -9223372036854775808], "passport": 1} => ed1c0675f5d040dfd88a847d999bf2e86846bcf1500894b9a5f3c05a0ebff297
            t {"b": [18446744073709551615, -9223372036854775808, 1e19]} => 6815bee5697464356e8d2e97683f59440414c6cdcb2a232a6de5073720e312ad
            a2a_delegation {"b": 1, "a": "x"} => 974e8a192749cfab35cd21978cc357976c8acd9ef65bc9c4e466b4b831fac203
        "#;
        for line in digests.trim().lines() {
            let (row, digest) = line.trim().split_once(" => ").unwrap();
            let (table, row) = row.split_once(' ').unwrap();
            let got = op_hash(table, &serde_json::from_str(row).unwrap());
            assert_eq!(got, format!("sha256:{digest}"), "{line}");
        }
        assert_eq!(json!(op_hash("tbl", &fields)), envelope["op_hash"]);
        let hi = "8f434346648f6b96df89dda901c5176b10a6d83961dd3c1ac88b59b2dc327aa4";
        assert_eq!(text_digest("hi"), hi);
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(text_digest(""), empty);

        // A bare envelope of another agent with the same key, and its signature.
        std::fs::create_dir(dir.path().join("a")).unwrap();
        std::fs::write(dir.path().join("a/public.key"), PUBLIC).unwrap();
        let golden = "5yegKwdXcmt75LXMXyKQ1dmA2v1iacsQDEMTaeL5NR/G/I/xPw5l0hX1uIYBBuOH1TtULmxAy2TDNqfLM1DrDg==";
        let key = passport_load_priv(&app).unwrap();
        let signature = key.sign(signed_text("a", "ts", "n", "sha256:x").as_bytes());
        let signature = STANDARD.encode(signature.to_bytes());
        assert_eq!(signature, golden, "golden signature");
        let bare =
            json!({"agent": "a", "ts": "ts", "nonce": "n", "op_hash": "sha256:x", "sig": golden});

        let ours = passport_sign(&app, "tbl", &fields).unwrap();
        assert_eq!(ours["op_hash"], envelope["op_hash"], "our digest");
        assert_eq!(ours["kid"], "agent-pipe-v3", "our key id");
        assert_ne!(ours["nonce"], envelope["nonce"], "our nonce");

        let sig = envelope["sig"].as_str().unwrap();
        let spaced = format!("{}-_ !={}=", &sig[..10], &sig[10..]);
        let longer = format!("{sig}QQ==");
        let one_more = "verify_error:Invalid base64-encoded string: number of data characters (1) cannot be 1 more than a multiple of 4";
        let not_ascii = "verify_error:string argument should contain only ASCII characters";
        let padding = "verify_error:Incorrect padding";
        for (envelope, name, value, expected) in [
            (&envelope, "sig", sig, "ok"),
            (&envelope, "sig", "c2ln", "invalid_signature"),
            (&envelope, "sig", "a b=c=", "invalid_signature"),
            (&envelope, "sig", "abc", padding),
            (&envelope, "sig", sig.trim_end_matches('='), padding),
            (&envelope, "sig", "é", not_ascii),
            (&envelope, "sig", "A", one_more),
            (&envelope, "sig", &spaced, "ok"),
            (&envelope, "sig", &longer, "invalid_signature"),
            (&envelope, "ts", "later", "invalid_signature"),
            (&envelope, "nonce", "0", "envelope_missing_field"),
            (&envelope, "alg", "null", "unsupported_alg:None"),
            (&envelope, "alg", "rsa", "unsupported_alg:rsa"),
            (&envelope, "agent", "bob", "no_public_key:bob"),
            (&bare, "nonce", "n", "ok"),
            (&bare, "nonce", "m", "invalid_signature"),
            (&bare, "agent", "zz", "no_public_key:zz"),
        ] {
            let mut changed = envelope.clone();
            changed[name] = serde_json::from_str(value).unwrap_or(json!(value));
            let got = passport_verify(&app, &changed, None);
            let expected = (expected == "ok", expected.into());
            assert_eq!(got, expected, "{name}: {value} in {envelope}");
        }
        for (label, envelope, table, reason) in [
            ("Python's", &envelope, "tbl", "ok"),
            ("ours", &ours, "tbl", "ok"),
            ("ours for another table", &ours, "other", "op_hash_mismatch"),
            ("no object", &json!("nope"), "tbl", "envelope_not_dict"),
        ] {
            let got = passport_verify(&app, envelope, Some((table, &fields)));
            assert_eq!(got, (reason == "ok", reason.into()), "{label}");
        }

        // A delegation block binds the text and every claim.
        let block = build_metadata(&app, "ann", "peer1", None, "dö it", None);
        let claims = json!({
            "agent": "agent-pipe", "principal": "ann", "peer": "peer1", "context": "",
            "text_sha256": "8809efd2a3b2b35e8c390ba948022ffb28eff1fb9eda12f0b6a172b343930c97",
        });
        assert_eq!(block["claims"], claims, "delegation claims");
        let digest = "sha256:5abf0037d194baaf0b236c5fec059c879902186997815b844cc63a1d6dac64c7";
        assert_eq!(block["passport"]["op_hash"], digest, "delegation");
        let mut forged = block.clone();
        forged["claims"]["principal"] = json!("mallory");
        let mut other = claims.clone();
        other["agent"] = json!("a");
        let other = json!({"claims": other, "passport": passport_sign(&app, TABLE, &other)});
        let unsigned = json!({"claims": claims, "passport": null});
        let mut bad_signature = block.clone();
        bad_signature["passport"]["sig"] = json!("deadbeef");
        let mut nobody = block.clone();
        nobody["passport"]["agent"] = json!("");
        let empty = build_metadata(&app, "", "peer1", None, "", None);
        for (label, block, text, reason) in [
            ("as signed", &block, "dö it", "ok"),
            ("text", &block, "do more", "text_digest_mismatch"),
            ("claim", &forged, "dö it", "op_hash_mismatch"),
            ("no passport", &unsigned, "dö it", "unsigned"),
            ("no passport, text", &unsigned, "x", "text_digest_mismatch"),
            ("signature", &bad_signature, "dö it", "invalid_signature"),
            ("no agent", &nobody, "dö it", "envelope_missing_field"),
            ("no text", &empty, "", "ok"),
            ("text for none", &empty, "x", "text_digest_mismatch"),
            ("other agent", &other, "dö it", "agent_mismatch"),
        ] {
            let got = verify(&app, Some(&json!({METADATA_KEY: block})), text);
            let claims = block["claims"].clone();
            assert_eq!(
                got,
                (Some(reason == "ok"), reason.into(), claims),
                "{label}"
            );
        }

        for (claim, other) in [
            ("principal", "user:mallory"),
            ("peer", "evil-peer"),
            ("context", "ctx-hijacked"),
            ("agent", "imposter-head"),
        ] {
            let mut changed = block.clone();
            changed["claims"][claim] = json!(other);
            let (verdict, reason, _) = verify(&app, Some(&json!({METADATA_KEY: changed})), "dö it");
            assert_eq!(
                (verdict, &*reason),
                (Some(false), "op_hash_mismatch"),
                "changed {claim}"
            );
        }
        for (field, value, reason) in [
            ("agent", None, "envelope_missing_field"),
            ("ts", None, "envelope_missing_field"),
            ("nonce", None, "envelope_missing_field"),
            ("op_hash", None, "envelope_missing_field"),
            ("sig", None, "envelope_missing_field"),
            (
                "nonce",
                Some("AAAAAAAAAAAAAAAAAAAAAA=="),
                "invalid_signature",
            ),
            ("ts", Some("2099-01-01T00:00:00Z"), "invalid_signature"),
            ("alg", Some("none"), "unsupported_alg:none"),
            ("alg", Some("hs256"), "unsupported_alg:hs256"),
        ] {
            let mut passport = block["passport"].clone();
            match value {
                Some(value) => passport[field] = json!(value),
                None => drop(passport.as_object_mut().unwrap().shift_remove(field)),
            }
            let got = passport_verify(&app, &passport, Some((TABLE, &claims)));
            assert_eq!(got, (false, reason.into()), "{field}: {value:?}");
        }
        let other_nonce = build_metadata(&app, "ann", "peer1", None, "dö it", None);
        let nonces = [&block, &other_nonce].map(|block| {
            let nonce = block["passport"]["nonce"].as_str().unwrap();
            STANDARD.decode(nonce).unwrap()
        });
        assert_eq!(nonces[0].len(), 16);
        assert_ne!(nonces[0], nonces[1]);

        // What this service has seen of the peer's work is signed with the rest, or left out: the Python's digests.
        // Claims that say anything else about it are refused, signed or not.
        let bare = &digest["sha256:".len()..][..12];
        let bad = "invalid_routing_attestation";
        for (change, signed, reason) in [
            (r#"{}"#, "c83537491c67", "unsigned"),
            (r#"{"quality": 1}"#, "5766beed2a0f", "unsigned"),
            (r#"{"quality": 0}"#, "b39aef3eb687", "unsigned"),
            (r#"{"quality": -0.0}"#, "261f91ef1e2d", "unsigned"),
            (r#"{"quality": 1.01}"#, bare, bad),
            (r#"{"quality": -0.1}"#, bare, bad),
            (r#"{"quality": "0.5"}"#, "1593b2666f35", bad),
            (r#"{"quality": "x"}"#, bare, bad),
            (r#"{"quality": "nan"}"#, bare, bad),
            (r#"{"quality": null}"#, bare, bad),
            (r#"{"quality": true}"#, bare, bad),
            (r#"{"version": 1.0}"#, "c83537491c67", "unsigned"),
            (r#"{"version": 2}"#, bare, bad),
            (r#"{"version": "1"}"#, bare, bad),
            (r#"{"version": true}"#, bare, bad),
            (r#"{"observed_successes": 0}"#, "bb7a8ae5d114", "unsigned"),
            (
                r#"{"observed_successes": 0, "observed_failures": 0}"#,
                bare,
                bad,
            ),
            (r#"{"observed_successes": -1}"#, bare, bad),
            (r#"{"observed_successes": 2.9}"#, "9c7df933bb51", bad),
            (r#"{"observed_successes": "3"}"#, "c83537491c67", bad),
            (r#"{"observed_successes": false}"#, bare, bad),
            (r#"{"observed_successes": 1e300}"#, bare, bad),
            (r#"{"observed_failures": null}"#, bare, bad),
            (r#"{"observed_failures": [1]}"#, bare, bad),
            (r#"{"peer_id": "peer2"}"#, bare, bad),
            (r#"{"peer_id": null}"#, bare, bad),
            (r#"{"evaluator": "x"}"#, bare, bad),
            (r#"{"source": "x"}"#, bare, bad),
            (r#"{"more": 1}"#, "c83537491c67", bad),
            ("null", bare, bad),
            ("[]", bare, bad),
        ] {
            let mut seen = json!({
                "version": 1, "peer_id": "peer1", "evaluator": "agent-pipe",
                "source": "local_observed_delegation_outcomes",
                "observed_successes": 3, "observed_failures": 1, "quality": 0.75,
            });
            match serde_json::from_str(change).unwrap() {
                Value::Object(changes) => seen.as_object_mut().unwrap().extend(changes),
                other => seen = other,
            }
            let ours = build_metadata(&app, "ann", "peer1", None, "dö it", Some(&seen));
            let got = ours["passport"]["op_hash"].as_str().unwrap();
            assert_eq!(&got["sha256:".len()..][..12], signed, "{change}");
            let sent = json!({METADATA_KEY: ours});
            assert_eq!(verify(&app, Some(&sent), "dö it").1, "ok", "{change}");

            let mut given = claims.clone();
            given["routing_attestation"] = seen;
            let sent = json!({METADATA_KEY: {"claims": given, "passport": null}});
            assert_eq!(verify(&app, Some(&sent), "dö it").1, reason, "{change}");
            let passport = passport_sign(&app, TABLE, &given);
            let sent = json!({METADATA_KEY: {"claims": given, "passport": passport}});
            let reason = if reason == bad { bad } else { "ok" };
            assert_eq!(verify(&app, Some(&sent), "dö it").1, reason, "{change}");
        }
        for no_claims in [
            r#"{"claims":["bad"],"passport":{"sig":"z"}}"#,
            r#"{"passport":{"sig":"z"}}"#,
        ] {
            let block: Value = serde_json::from_str(no_claims).unwrap();
            let got = verify(&app, Some(&json!({METADATA_KEY: block})), "");
            let refused = (Some(false), "text_digest_mismatch".into(), json!({}));
            assert_eq!(got, refused, "{no_claims}");
        }
        let no_block = json!({METADATA_KEY: 1}).to_string();
        for metadata in ["", "\"text\"", "{}", &no_block] {
            let given: Option<Value> = serde_json::from_str(metadata).ok();
            assert_eq!(given.is_none(), metadata.is_empty(), "{metadata:?}");
            let got = verify(&app, given.as_ref(), "");
            assert_eq!(got, (None, "absent".into(), json!({})), "{metadata:?}");
        }
    }

    #[test]
    fn keys_come_from_their_directory_as_their_files_are_now() {
        use ed25519_dalek::pkcs8::{spki::der::pem::LineEnding, EncodePrivateKey, EncodePublicKey};
        use std::time::{Duration, UNIX_EPOCH};

        let (longest, too_long) = ("a".repeat(63), "a".repeat(64));
        for name in ["agent-pipe", "a", "9", "9_b-", &longest] {
            assert!(is_agent_name(name), "{name}");
        }
        let refused = "|.|..|.hidden|-a|_a|Agent|aGent|a.b|a..b|a/b|../agent-pipe|a\\b|a b|a\n|a\0|\u{e9}|a\u{661}";
        for name in refused.split('|').chain([too_long.as_str()]) {
            assert!(!is_agent_name(name), "{name:?}");
        }

        // Every name below reaches a real, usable key when it is joined into a path.
        let (dir, _) = keyed_app();
        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        let own = dir.path().join("agent-pipe");
        let absolute = own.to_str().unwrap();
        for name in ["../agent-pipe", "../nested/../agent-pipe", absolute] {
            assert!(nested.join(name).join("public.key").exists(), "{name}");
            let app = app_with(&nested, &[("MIOS_PASSPORT_AGENT_NAME", name)]);
            assert_eq!(app.part::<PassportKeys>().agent_name, name);
            assert!(passport_load_public(&app, name).is_none(), "{name}");
            assert!(passport_load_priv(&app).is_none(), "{name}");
            assert_eq!(passport_kid(&app), format!("{name}-v1"));
            assert_eq!(passport_sign(&app, "t", &json!({})), None, "{name}");
            let (_, mut envelope) = signed_by_python();
            envelope["agent"] = json!(name);
            let refused = (false, format!("no_public_key:{name}"));
            assert_eq!(passport_verify(&app, &envelope, None), refused);
        }

        let off = app_with(dir.path(), &[("MIOS_PASSPORT_ENABLE", "No")]);
        assert_eq!(passport_sign(&off, "t", &json!({})), None, "switched off");
        let public = passport_load_public(&off, "agent-pipe");
        assert!(public.is_some(), "switched off");

        let around =
            |key: &str| [b"caf\xe9\r\n", key.as_bytes(), b"\nnote\n", key.as_bytes()].concat();
        std::fs::write(own.join("private.key"), around(PRIVATE)).unwrap();
        std::fs::write(own.join("public.key"), around(PUBLIC)).unwrap();
        let app = app_with(dir.path(), &[]);
        let envelope = passport_sign(&app, "t", &json!({})).expect("text around the key");
        let (verified, why) = passport_verify(&app, &envelope, None);
        assert!(verified, "text around the key: {why}");

        // Without a key the claims go out unsigned, and are refused.
        let dir = tempfile::tempdir().unwrap();
        let app = app_with(dir.path(), &[]);
        assert_eq!(passport_kid(&app), "agent-pipe-v1", "no key id on file");
        let block = build_metadata(&app, "", "p", Some("c"), "t", None);
        assert_eq!(block["claims"]["context"], "c", "no key");
        assert_eq!(block["passport"], Value::Null, "no key");
        let (verdict, reason, _) = verify(&app, Some(&json!({METADATA_KEY: block})), "t");
        assert_eq!((verdict, &*reason), (Some(false), "unsigned"), "no key");

        let own = dir.path().join("agent-pipe");
        std::fs::create_dir(&own).unwrap();
        let fields = json!({"x": 1});
        let sign = || passport_sign(&app, "tbl", &fields);
        let check = |envelope: &Value| passport_verify(&app, envelope, Some(("tbl", &fields))).1;
        // The times are set, so that each case differs from the one before only as its label says.
        let write = |name: &str, text: &str, rename: bool, nanos: u64| {
            let path = own.join(name);
            let target = path.with_extension(if rename { "new" } else { "key" });
            std::fs::write(&target, text).unwrap();
            let file = std::fs::File::options().write(true).open(&target).unwrap();
            let time = Duration::from_secs(1_700_000_000) + Duration::from_nanos(nanos);
            file.set_modified(UNIX_EPOCH + time).unwrap();
            std::fs::rename(&target, &path).unwrap();
        };
        let provision = |seed: u8, tail: &str, rename: bool, nanos: u64| {
            let key = SigningKey::from_bytes(&[seed; 32]);
            let private = key.to_pkcs8_pem(LineEnding::LF).unwrap();
            let public = key.verifying_key().to_public_key_pem(LineEnding::LF);
            let private = format!("{}{tail}", private.as_str());
            let public = format!("{}{tail}", public.unwrap());
            write("private.key", &private, rename, nanos);
            write("public.key", &public, rename, nanos);
            private
        };

        let mut old: Option<Value> = None;
        for (seed, (label, tail, rename, nanos)) in (1..).zip([
            ("appears later", "", false, 0),
            ("replaced in place, one nanosecond newer", "", false, 1),
            ("replaced by rename, same time and size", "", true, 1),
            ("replaced in place, same time, longer", "\n", false, 1),
        ]) {
            provision(seed, tail, rename, nanos);
            if let Some(old) = &old {
                assert_eq!(check(old), "invalid_signature", "{label}: old message");
            }
            let new = sign().expect(label);
            assert_eq!(check(&new), "ok", "{label}: new message");
            old = Some(new);
        }

        let last = old.unwrap();
        std::fs::remove_file(own.join("public.key")).unwrap();
        assert_eq!(check(&last), "no_public_key:agent-pipe", "removed");
        assert!(sign().is_some(), "the private key is still there");
        std::fs::remove_file(own.join("private.key")).unwrap();
        assert_eq!(sign(), None, "private key removed");

        // A failed read of the private key is remembered with the file; one of a public key is not.
        let good = provision(9, "", false, 2);
        let bad = "x".repeat(good.len());
        for (label, text, nanos, signs) in [
            ("damaged", &bad, 3, false),
            ("repaired, but looks unchanged", &good, 3, false),
            ("repaired", &good, 4, true),
            ("damaged and shorter", &"damaged".to_owned(), 4, false),
        ] {
            write("private.key", text, false, nanos);
            let verified = sign().map(|envelope| check(&envelope));
            let expected = signs.then(|| "ok".to_owned());
            assert_eq!(verified, expected, "private key {label}");
        }
    }
}
