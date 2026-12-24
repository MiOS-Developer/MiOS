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

/// `json.dumps(value, sort_keys=True, separators=(",", ":"))`, whole numbers up to 64 unsigned bits kept exact.
fn canonical(value: &Value) -> String {
    match value {
        Value::Number(n) if n.is_u64() => n.to_string(),
        Value::Array(rows) => {
            let rows: Vec<_> = rows.iter().map(canonical).collect();
            format!("[{}]", rows.join(","))
        }
        Value::Object(rows) => {
            let mut rows: Vec<_> = rows.iter().collect();
            rows.sort_by(|a, b| a.0.cmp(b.0));
            let pair = |(key, row): (&String, &Value)| {
                let key = canonical(&Value::String(key.clone()));
                format!("{key}:{}", canonical(row))
            };
            let rows: Vec<_> = rows.into_iter().map(pair).collect();
            format!("{{{}}}", rows.join(","))
        }
        other => py::json(other).compact(true, true),
    }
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
    let canonical = finish(canonical(&Value::Object(fields)));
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

/// `{"claims", "passport"}`, signed as this service (Python's `agent` and `sign_fn` arguments);
/// the passport is null without a key, which leaves the claims unsigned but attributable.
pub fn build_metadata(
    app: &Arc<App>,
    principal: &str,
    peer_id: &str,
    context_id: Option<&str>,
    text: &str,
) -> Value {
    let claims = json!({
        "agent": app.part::<PassportKeys>().agent_name,
        "principal": principal,
        "peer": peer_id,
        "context": context_id.unwrap_or_default(),
        "text_sha256": text_digest(text),
    });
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
    pub(crate) const PRIVATE: &str = "-----BEGIN PRIVATE KEY-----
MC4CAQAwBQYDK2VwBCIEIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4f
-----END PRIVATE KEY-----
";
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

    #[test]
    fn a_python_passport_verifies_and_our_own_does_too() {
        let (_dir, app) = keyed_app();
        let (fields, envelope) = signed_by_python();
        let ok = (true, "ok".to_owned());
        assert_eq!(passport_verify(&app, &envelope, Some(("tbl", &fields))), ok);
        let ours = passport_sign(&app, "tbl", &fields).unwrap();
        assert_eq!(ours["op_hash"], envelope["op_hash"]);
        assert_eq!(ours["kid"], "agent-pipe-v3");
        assert!(ours["nonce"] != envelope["nonce"]);
        assert_eq!(passport_verify(&app, &ours, Some(("tbl", &fields))), ok);
        assert_eq!(
            passport_verify(&app, &ours, Some(("other", &fields))).1,
            "op_hash_mismatch"
        );
        // Python's hash of integers up to 2 to the power 64.
        let whole = json!({"p": 1u64 << 63, "q": [u64::MAX, i64::MIN], "passport": 1});
        assert_eq!(
            op_hash("tbl", &whole),
            "sha256:ed1c0675f5d040dfd88a847d999bf2e86846bcf1500894b9a5f3c05a0ebff297"
        );
    }

    #[test]
    fn large_whole_numbers_are_hashed_exactly() {
        let fields = json!({"b": [u64::MAX, i64::MIN, 1e19]});
        let digest = "6815bee5697464356e8d2e97683f59440414c6cdcb2a232a6de5073720e312ad";
        assert_eq!(op_hash("t", &fields), format!("sha256:{digest}"));
    }

    #[test]
    fn a_changed_envelope_is_refused_with_the_python_reason() {
        let (_dir, app) = keyed_app();
        let (_, envelope) = signed_by_python();
        let sig = envelope["sig"].as_str().unwrap();
        let reason = |name: &str, value: Value| {
            let mut changed = envelope.clone();
            changed[name] = value;
            passport_verify(&app, &changed, None).1
        };
        for (value, expected) in [
            ("c2ln", "invalid_signature"),
            ("a b=c=", "invalid_signature"),
            ("abc", "verify_error:Incorrect padding"),
            (sig.trim_end_matches('='), "verify_error:Incorrect padding"),
            ("é", "verify_error:string argument should contain only ASCII characters"),
            ("A", "verify_error:Invalid base64-encoded string: number of data characters (1) cannot be 1 more than a multiple of 4"),
            (&format!("{}-_ !={}=", &sig[..10], &sig[10..]), "ok"),
            (&format!("{sig}QQ=="), "invalid_signature"),
        ] {
            assert_eq!(reason("sig", json!(value)), expected, "{value}");
        }
        assert_eq!(reason("ts", json!("later")), "invalid_signature");
        assert_eq!(reason("nonce", json!(0)), "envelope_missing_field");
        assert_eq!(reason("alg", json!(null)), "unsupported_alg:None");
        assert_eq!(reason("alg", json!("rsa")), "unsupported_alg:rsa");
        assert_eq!(reason("agent", json!("bob")), "no_public_key:bob");
        assert_eq!(
            passport_verify(&app, &json!("nope"), None).1,
            "envelope_not_dict"
        );
    }

    #[test]
    fn an_agent_name_never_leaves_the_key_directory() {
        let longest = "a".repeat(63);
        for name in ["agent-pipe", "a", "9", "9_b-", &longest] {
            assert!(is_agent_name(name), "{name}");
        }
        let too_long = "a".repeat(64);
        let refused = [
            "",
            ".",
            "..",
            ".hidden",
            "-a",
            "_a",
            "Agent",
            "aGent",
            "a.b",
            "a..b",
            "a/b",
            "../agent-pipe",
            "a\\b",
            "a b",
            "a\n",
            "a\0",
            "\u{e9}",
            "a\u{661}",
            &too_long,
        ];
        for name in refused {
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
            let env = [
                ("MIOS_PASSPORT_KEY_DIR", nested.to_str().unwrap()),
                ("MIOS_PASSPORT_AGENT_NAME", name),
            ];
            let app = App::for_test("", &env);
            assert_eq!(app.part::<PassportKeys>().agent_name, name);
            assert!(passport_load_public(&app, name).is_none(), "{name}");
            assert!(passport_load_priv(&app).is_none(), "{name}");
            assert_eq!(passport_kid(&app), format!("{name}-v1"));
            assert!(passport_sign(&app, "t", &json!({})).is_none());
            let (_, mut envelope) = signed_by_python();
            envelope["agent"] = json!(name);
            assert_eq!(
                passport_verify(&app, &envelope, None),
                (false, format!("no_public_key:{name}"))
            );
        }
    }

    #[test]
    fn a_key_file_may_hold_text_around_its_key() {
        let (dir, _) = keyed_app();
        let own = dir.path().join("agent-pipe");
        let around =
            |key: &str| [b"caf\xe9\r\n", key.as_bytes(), b"\nnote\n", key.as_bytes()].concat();
        std::fs::write(own.join("private.key"), around(PRIVATE)).unwrap();
        std::fs::write(own.join("public.key"), around(PUBLIC)).unwrap();
        let app = App::for_test(
            "",
            &[("MIOS_PASSPORT_KEY_DIR", dir.path().to_str().unwrap())],
        );
        let envelope = passport_sign(&app, "t", &json!({})).unwrap();
        assert!(passport_verify(&app, &envelope, None).0);
    }

    #[test]
    fn a_delegation_block_binds_the_text_and_every_claim() {
        let (_dir, app) = keyed_app();
        let block = build_metadata(&app, "ann", "peer1", None, "dö it");
        assert_eq!(
            block["claims"],
            json!({
                "agent": "agent-pipe", "principal": "ann", "peer": "peer1", "context": "",
                "text_sha256": "8809efd2a3b2b35e8c390ba948022ffb28eff1fb9eda12f0b6a172b343930c97",
            })
        );
        assert_eq!(
            block["passport"]["op_hash"],
            "sha256:5abf0037d194baaf0b236c5fec059c879902186997815b844cc63a1d6dac64c7"
        );
        let check = |block: &Value, text| {
            let (verdict, reason, claims) =
                verify(&app, Some(&json!({METADATA_KEY: block.clone()})), text);
            (verdict, reason, claims == block["claims"])
        };
        assert_eq!(check(&block, "dö it"), (Some(true), "ok".into(), true));
        assert_eq!(
            check(&block, "do more"),
            (Some(false), "text_digest_mismatch".into(), true)
        );
        let mut forged = block.clone();
        forged["claims"]["principal"] = json!("mallory");
        assert_eq!(
            check(&forged, "dö it"),
            (Some(false), "op_hash_mismatch".into(), true)
        );
        for metadata in [
            None,
            Some(json!("text")),
            Some(json!({})),
            Some(json!({METADATA_KEY: 1})),
        ] {
            assert_eq!(
                verify(&app, metadata.as_ref(), ""),
                (None, "absent".into(), json!({}))
            );
        }
        let no_claims = json!({METADATA_KEY: {"claims": ["bad"], "passport": {"sig": "z"}}});
        assert_eq!(
            verify(&app, Some(&no_claims), ""),
            (Some(false), "text_digest_mismatch".into(), json!({}))
        );
    }

    #[test]
    fn without_a_usable_key_claims_go_out_unsigned_and_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let env = [("MIOS_PASSPORT_KEY_DIR", dir.path().to_str().unwrap())];
        let app = App::for_test("", &env);
        assert_eq!(passport_kid(&app), "agent-pipe-v1");
        let block = build_metadata(&app, "", "p", Some("c"), "t");
        assert!(block["passport"].is_null());
        assert_eq!(
            verify(&app, Some(&json!({METADATA_KEY: block})), "t").1,
            "unsigned"
        );
        std::fs::create_dir(dir.path().join("agent-pipe")).unwrap();
        let path = dir.path().join("agent-pipe/private.key");
        std::fs::write(&path, PRIVATE).unwrap();
        assert!(passport_load_priv(&app).is_some(), "provisioned later");
        std::fs::write(&path, "damaged").unwrap();
        assert!(passport_load_priv(&app).is_none(), "damaged");

        let (dir, _) = keyed_app();
        let off = App::for_test(
            "",
            &[
                ("MIOS_PASSPORT_KEY_DIR", dir.path().to_str().unwrap()),
                ("MIOS_PASSPORT_ENABLE", "No"),
            ],
        );
        assert_eq!(passport_sign(&off, "t", &json!({})), None);
        assert!(passport_load_public(&off, "agent-pipe").is_some());
    }

    #[test]
    fn a_changed_key_file_takes_effect_at_once() {
        use ed25519_dalek::pkcs8::{spki::der::pem::LineEnding, EncodePrivateKey, EncodePublicKey};
        use std::time::{Duration, UNIX_EPOCH};

        let dir = tempfile::tempdir().unwrap();
        let own = dir.path().join("agent-pipe");
        std::fs::create_dir(&own).unwrap();
        let env = [("MIOS_PASSPORT_KEY_DIR", dir.path().to_str().unwrap())];
        let app = App::for_test("", &env);
        let fields = json!({"x": 1});
        let sign = || passport_sign(&app, "tbl", &fields);
        let check = |envelope: &Value| passport_verify(&app, envelope, Some(("tbl", &fields))).1;
        // The times are set, so that each case differs from the one before only as its label says.
        let write = |name: &str, text: &str, rename: bool, nanos: u64| {
            let path = own.join(name);
            let target = path.with_extension(if rename { "new" } else { "key" });
            std::fs::write(&target, text).unwrap();
            let file = std::fs::File::options().write(true).open(&target).unwrap();
            let time =
                UNIX_EPOCH + Duration::from_secs(1_700_000_000) + Duration::from_nanos(nanos);
            file.set_modified(time).unwrap();
            std::fs::rename(&target, &path).unwrap();
        };
        let provision = |seed: u8, tail: &str, rename: bool, nanos: u64| {
            let key = SigningKey::from_bytes(&[seed; 32]);
            let private = key.to_pkcs8_pem(LineEnding::LF).unwrap();
            let public = key.verifying_key().to_public_key_pem(LineEnding::LF);
            let private = format!("{}{tail}", private.as_str());
            write("private.key", &private, rename, nanos);
            write(
                "public.key",
                &format!("{}{tail}", public.unwrap()),
                rename,
                nanos,
            );
            private
        };

        assert_eq!(sign(), None, "no key yet");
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
        assert_eq!(
            check(&last),
            "no_public_key:agent-pipe",
            "public key removed"
        );
        assert!(sign().is_some(), "the private key is still there");
        std::fs::remove_file(own.join("private.key")).unwrap();
        assert_eq!(sign(), None, "private key removed");

        // A failed read of the private key is remembered with the file; one of a public key is not.
        let good = provision(9, "", false, 2);
        let bad = "x".repeat(good.len());
        write("private.key", &bad, false, 3);
        assert_eq!(sign(), None, "damaged private key");
        write("private.key", &good, false, 3);
        assert_eq!(
            sign(),
            None,
            "a file that looks unchanged is not read again"
        );
        write("private.key", &good, false, 4);
        assert_eq!(
            check(&sign().expect("repaired")),
            "ok",
            "repaired private key"
        );
    }
}
