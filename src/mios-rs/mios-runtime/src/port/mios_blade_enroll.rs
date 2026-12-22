// AI-hint: Validates the declared blade registry, checks TPM endorsement keys against it and writes admission manifests.
// AI-related: usr/libexec/mios/mios-blade-enroll, usr/share/doc/mios/manual/ch74-blade-pre-enrollment.md
use crate::support::{self, Json};
use base64::Engine;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, net::IpAddr, net::Ipv4Addr, path::Path};
use toml::{Table, Value};

pub const TOOLS: &[crate::Tool] = &[("mios-blade-enroll", main)];

const DEFAULT_ADMISSION_DIR: &str = "/var/lib/mios/cluster/admission";
const EK_KEYS: [&str; 5] = [
    "ek_fingerprint",
    "tpm_ek_fingerprint",
    "ek_sha256",
    "ek_cert",
    "ek_certificate",
];

const MOCK_BLADES: &str = r#"
[blade-mock-01]
architecture = "x86_64"
mac = "52:54:00:ab:cd:01"
serial = "MOCK-CHASSIS-0001"
wireguard_ip = "10.42.0.101"
wireguard_pubkey = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
ek_fingerprint = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
roles = ["compute", "worker"]
[blade-mock-01.pcr_baselines]
0 = "0000000000000000000000000000000000000000000000000000000000000000"
7 = "7777777777777777777777777777777777777777777777777777777777777777"
11 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
[blade-mock-02]
architecture = "aarch64"
mac = "52:54:00:ab:cd:02"
serial = "MOCK-CHASSIS-0002"
wireguard_ip = "10.42.0.102"
wireguard_pubkey = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB="
ek_fingerprint = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
roles = ["control-plane", "storage"]
[blade-mock-02.pcr_baselines]
0 = "0000000000000000000000000000000000000000000000000000000000000000"
7 = "7777777777777777777777777777777777777777777777777777777777777777"
11 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
"#;

#[derive(Debug)]
struct Blade {
    architecture: &'static str,
    mac: String,
    serial: String,
    ip: String,
    pubkey: String,
    ek: String,
    roles: Vec<String>,
    pcrs: Vec<(String, Json)>,
}

fn manifest(id: &str, blade: &Blade) -> Result<String, String> {
    let quoted = |text: &str| Json::Str(text.into()).dumps(false, true);
    let roles = blade.roles.iter().cloned().map(Json::Str).collect();
    let text = format!(
        r#"{{
        "$schema": "https://mios.dev/schemas/blade-admission-v1.json",
        "schema_version": "1.0",
        "policy_type": "tpm2-rats-hardware-admission",
        "blade_id": "{id}",
        "status": "pre-enrolled",
        "admission_verdict": "APPROVED",
        "hardware": {{"architecture": "{}", "mac_address": "{}", "chassis_serial": {}}},
        "networking": {{"wireguard_ip": {}, "wireguard_pubkey": {}}},
        "security": {{
            "tpm_ek_fingerprint": "{}",
            "allowed_pcr_baselines": {},
            "rat_profile": "rfc9334-tpm2-quote"
        }},
        "authorized_roles": {},
        "created_at": "{}",
        "zero_touch_eligible": true
        }}"#,
        blade.architecture,
        blade.mac,
        quoted(&blade.serial),
        quoted(&blade.ip),
        quoted(&blade.pubkey),
        blade.ek,
        Json::Dict(blade.pcrs.clone()).dumps(false, true),
        Json::List(roles).dumps(false, true),
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false),
    );
    let parsed = Json::parse(&text).map_err(|e| e.to_string())?;
    Ok(parsed.pretty(2, false, true))
}

/// Unused low bits in the last character are allowed: keys written by hand often set them.
fn unbase64(text: &str) -> Result<Vec<u8>, String> {
    let kept: String = text.split_whitespace().collect();
    let config = base64::engine::GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true);
    base64::engine::GeneralPurpose::new(&base64::alphabet::STANDARD, config)
        .decode(kept)
        .map_err(|e| e.to_string())
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Fingerprint of the first PEM block, so a chain file names its leaf certificate.
fn pem_fingerprint(pem: &str) -> Result<String, String> {
    let body = pem
        .split_once("-----BEGIN")
        .and_then(|(_, rest)| rest.split_once("-----"))
        .and_then(|(_, rest)| rest.split_once("-----END"))
        .map_or(Err("no complete PEM block".into()), |(body, _)| {
            unbase64(body)
        });
    match body {
        Ok(der) if der.is_empty() => Err("PEM decoding resulted in 0 bytes".into()),
        other => other,
    }
    .map(|der| sha256(&der))
    .map_err(|e| format!("Failed to decode PEM certificate body: {e}"))
}

fn bytes_fingerprint(raw: &[u8]) -> Result<String, String> {
    if raw.is_empty() {
        return Err("Certificate payload is empty (0 bytes)".into());
    }
    match std::str::from_utf8(raw) {
        Ok(text) if text.contains("-----BEGIN") => pem_fingerprint(text),
        _ => Ok(sha256(raw)),
    }
}

fn hex_only(text: &str) -> String {
    text.chars()
        .filter(|c| !(c.is_whitespace() || matches!(c, ':' | '-')))
        .collect::<String>()
        .to_lowercase()
}

fn is_hex64(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The SHA-256 fingerprint `value` names: a certificate file, PEM text or hex digits.
fn endorsement_key(value: &str, id: &str) -> Result<String, String> {
    let given = value.trim();
    let refuse = |why: String| Err(format!("Blade '{id}': {why}"));
    if given.is_empty() {
        return refuse("Empty TPM EK fingerprint or certificate is strictly forbidden".into());
    }
    if given.contains('*') {
        return refuse(
            "Wildcard ('*') TPM EK certificates or fingerprints are strictly forbidden".into(),
        );
    }
    if Path::new(given).is_file() {
        return std::fs::read(given)
            .map_err(|e| e.to_string())
            .and_then(|raw| bytes_fingerprint(&raw))
            .or_else(|e| {
                refuse(format!(
                    "Failed reading TPM EK certificate file '{given}': {e}"
                ))
            });
    }
    if given.contains("-----BEGIN") {
        return pem_fingerprint(given);
    }
    let lower = given.to_lowercase();
    let digits = match lower.strip_prefix("sha256:") {
        Some(rest) => rest,
        None if lower.starts_with("urn:") => lower.rsplit(':').next().unwrap_or_default(),
        None => &lower,
    };
    let digits = hex_only(digits);
    let count = digits.chars().count();
    if count != 64 {
        return refuse(format!(
            "Malformed TPM EK fingerprint length: expected 64 hex characters, got {count} ('{given}')"
        ));
    }
    if !is_hex64(&digits) {
        return refuse(format!(
            "Malformed TPM EK fingerprint: contains non-hexadecimal characters ('{given}')"
        ));
    }
    Ok(digits)
}

/// The first of `keys` with a value Python counts as true.
fn first<'a>(table: &'a Table, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .filter_map(|key| table.get(*key))
        .find(|value| match value {
            Value::String(text) => !text.is_empty(),
            Value::Integer(number) => *number != 0,
            Value::Float(number) => *number != 0.0,
            Value::Boolean(flag) => *flag,
            Value::Array(rows) => !rows.is_empty(),
            Value::Table(rows) => !rows.is_empty(),
            Value::Datetime(_) => true,
        })
}

fn plain(value: &Value) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    text.trim().to_owned()
}

/// Python's quoting of a string in a list, so control characters never reach the terminal.
fn quoted(text: &str) -> String {
    let mark = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut shown = String::from(mark);
    for letter in text.chars() {
        match letter {
            '\'' | '"' if letter != mark => shown.push(letter),
            _ if (letter as u32) < 0xa0
                && letter.is_control()
                && !matches!(letter, '\t' | '\n' | '\r') =>
            {
                shown.push_str(&format!("\\x{:02x}", letter as u32));
            }
            _ => shown.extend(letter.escape_debug()),
        }
    }
    shown.push(mark);
    shown
}

fn is_mac(text: &str) -> bool {
    text.len() == 17
        && text.bytes().enumerate().all(|(at, b)| match at % 3 {
            2 => matches!(b, b':' | b'-'),
            _ => b.is_ascii_hexdigit(),
        })
}

/// An address, or an address with a prefix length, netmask or hostmask.
fn check_ip(text: &str) -> Result<(), String> {
    let (address, prefix) = match text.split_once('/') {
        Some((address, prefix)) => (address, Some(prefix)),
        None => (text, None),
    };
    // IPv6 may carry a zone, which the standard parser refuses.
    let bare = match address.split_once('%') {
        Some((bare, zone)) if bare.contains(':') && !zone.is_empty() && !zone.contains('%') => bare,
        _ => address,
    };
    let sound = bare.parse::<IpAddr>().is_ok_and(|ip| {
        prefix.is_none_or(|prefix| {
            let length = prefix.bytes().all(|b| b.is_ascii_digit())
                && prefix
                    .parse::<u32>()
                    .is_ok_and(|n| n <= if ip.is_ipv4() { 32 } else { 128 });
            let contiguous = |mask: u32| mask.leading_ones() + mask.trailing_zeros() == 32;
            length
                || ip.is_ipv4()
                    && prefix
                        .parse::<Ipv4Addr>()
                        .is_ok_and(|mask| contiguous(mask.into()) || contiguous(!u32::from(mask)))
        })
    });
    let kind = if prefix.is_some() {
        "interface"
    } else {
        "address"
    };
    sound
        .then_some(())
        .ok_or_else(|| format!("'{text}' does not appear to be an IPv4 or IPv6 {kind}"))
}

fn validate(id: &str, table: &Table) -> Result<Blade, String> {
    if id.is_empty() {
        return Err("Missing blade ID".into());
    }
    if id.contains('*') {
        return Err(format!("Wildcard in blade ID is forbidden: '{id}'"));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(format!(
            "Invalid blade ID '{id}': must be alphanumeric with hyphens or underscores"
        ));
    }
    let required = |keys: &[&str], what: &str| {
        first(table, keys)
            .map(plain)
            .ok_or_else(|| format!("Blade '{id}' is missing required {what}"))
    };

    let ek = match first(table, &EK_KEYS).or_else(|| table.get("ek_certificate")) {
        Some(Value::String(text)) => endorsement_key(text, id)?,
        Some(other) => {
            return Err(format!(
                "Blade '{id}': Invalid TPM EK data type: expected string, got {}",
                other.type_str()
            ))
        }
        None => {
            return Err(format!(
                "Blade '{id}' is missing required TPM EK fingerprint/certificate"
            ))
        }
    };

    let mac = required(&["mac", "mac_address", "ethernet_mac"], "MAC address")?;
    if mac.contains('*') {
        return Err(format!(
            "Wildcard MAC address is forbidden for blade '{id}'"
        ));
    }
    if !is_mac(&mac) {
        return Err(format!(
            "Invalid MAC address format '{mac}' for blade '{id}' (expected standard XX:XX:XX:XX:XX:XX)"
        ));
    }

    let arch = required(&["architecture", "arch"], "architecture")?.to_lowercase();
    let architecture = match arch.as_str() {
        "x86_64" | "amd64" => "x86_64",
        "aarch64" | "arm64" => "aarch64",
        _ => {
            return Err(format!(
                "Unsupported architecture '{arch}' for blade '{id}': must be 'x86_64' or 'aarch64'"
            ))
        }
    };

    let serial = required(&["serial", "chassis_serial"], "chassis serial")?;
    if serial.is_empty() || serial.contains('*') {
        return Err(format!(
            "Wildcard or empty chassis serial is forbidden for blade '{id}'"
        ));
    }

    let ip = required(&["wireguard_ip", "mesh_ip", "ip"], "wireguard/mesh IP")?;
    if ip.contains('*') {
        return Err(format!(
            "Wildcard wireguard/mesh IP is forbidden for blade '{id}'"
        ));
    }
    check_ip(&ip).map_err(|e| format!("Invalid wireguard/mesh IP '{ip}' for blade '{id}': {e}"))?;

    let pubkey = first(table, &["wireguard_pubkey", "mesh_pubkey", "pubkey"]).map(plain);
    if let Some(key) = &pubkey {
        unbase64(key)
            .and_then(|raw| match raw.len() {
                32 => Ok(()),
                size => Err(format!(
                    "WireGuard public key must decode to 32 bytes, got {size}"
                )),
            })
            .map_err(|e| format!("Invalid WireGuard public key for blade '{id}': {e}"))?;
    }

    let mut roles: Vec<String> = match first(table, &["roles", "authorized_roles"]) {
        Some(Value::String(text)) => text.split(',').map(|role| role.trim().into()).collect(),
        Some(Value::Array(rows)) => rows.iter().map(plain).collect(),
        _ => Vec::new(),
    };
    roles.retain(|role| !role.is_empty());
    if roles.is_empty() {
        roles.push("worker".into());
    }

    let none = Table::new();
    let declared = match first(table, &["pcr_baselines", "pcrs"]) {
        Some(Value::Table(rows)) => rows,
        Some(_) => return Err(format!("Blade '{id}': pcr_baselines must be a table")),
        None => &none,
    };
    let mut pcrs = Vec::new();
    for number in ["0", "7", "11"] {
        let digest = match first(declared, &[number, &format!("pcr{number}")]).map(plain) {
            Some(given) => Some(hex_only(&given))
                .filter(|digest| is_hex64(digest))
                .ok_or_else(|| {
                    format!("Blade '{id}': PCR {number} baseline must be a 64 hex SHA-256 digest, got '{given}'")
                })?,
            None => "0".repeat(64),
        };
        pcrs.push((number.to_owned(), Json::Str(digest)));
    }

    Ok(Blade {
        architecture,
        mac,
        serial,
        ip,
        pubkey: pubkey.unwrap_or_default(),
        ek,
        roles,
        pcrs,
    })
}

/// The tables under `node` by blade ID, in file order; a repeated ID keeps its last table.
fn declarations(node: &Value, only_candidates: bool) -> Vec<(String, &Table)> {
    let rows: Vec<(String, &Value)> = match node {
        Value::Table(rows) => rows.iter().map(|(key, row)| (key.clone(), row)).collect(),
        Value::Array(rows) => rows
            .iter()
            .enumerate()
            .map(|(at, row)| (format!("blade-{at:02}"), row))
            .collect(),
        _ => Vec::new(),
    };
    let hardware = [
        "mac",
        "mac_address",
        "wireguard_ip",
        "mesh_ip",
        "chassis_serial",
    ];
    let mut found: Vec<(String, &Table)> = Vec::new();
    for (key, row) in rows {
        let Value::Table(table) = row else { continue };
        let mut marks = EK_KEYS.iter().chain(&hardware);
        if only_candidates && !marks.any(|mark| table.contains_key(*mark)) {
            continue;
        }
        let id = first(table, &["id"]).map_or(key.trim().to_owned(), plain);
        match found.iter_mut().find(|row| row.0 == id) {
            Some(row) => row.1 = table,
            None => found.push((id, table)),
        }
    }
    found
}

fn registry(data: &Value, mock: bool) -> Result<BTreeMap<String, Blade>, String> {
    // [blade] and [blades] also hold settings, so only tables with hardware keys count there.
    let mut raw = [
        ("cluster.blades", false),
        ("cluster.blade", false),
        ("blades", true),
        ("blade", true),
    ]
    .iter()
    .filter_map(|(path, filter)| Some(declarations(support::at(data, path)?, *filter)))
    .find(|found| !found.is_empty())
    .unwrap_or_default();
    let fixtures: Value = toml::from_str(MOCK_BLADES).map_err(|e| e.to_string())?;
    if mock {
        for fixture in declarations(&fixtures, false) {
            if raw.iter().all(|row| row.0 != fixture.0) {
                raw.push(fixture);
            }
        }
    }
    raw.into_iter()
        .map(|(id, table)| validate(&id, table).map(|blade| (id, blade)))
        .collect()
}

/// Settings in [settings_page].fixed keep the value `trusted` (the files only root writes) has.
fn keep_fixed(data: &mut Value, trusted: &Value) {
    let named = support::at(trusted, "settings_page.fixed").and_then(Value::as_array);
    let names = named.into_iter().flatten().filter_map(Value::as_str);
    for dotted in names.filter(|name| !name.is_empty()) {
        let want = support::at(trusted, dotted);
        let (parents, leaf) = dotted.rsplit_once('.').unwrap_or(("", dotted));
        let mut node = data.as_table_mut();
        for part in parents.split('.').filter(|part| !part.is_empty()) {
            node = node.and_then(|table| {
                if want.is_some() && !table.get(part).is_some_and(Value::is_table) {
                    table.insert(part.into(), Value::Table(Table::new()));
                }
                table.get_mut(part)?.as_table_mut()
            });
        }
        match (node, want) {
            (Some(table), Some(want)) => drop(table.insert(leaf.into(), want.clone())),
            (Some(table), None) => drop(table.remove(leaf)),
            (None, _) => {}
        }
    }
}

fn load(path: Option<&str>) -> Result<Value, String> {
    let Some(path) = path.filter(|path| !path.is_empty()) else {
        let mut data = support::config().map_err(|e| e.to_string())?;
        let trusted = mios_resolver::resolve_below_user(None).map_err(|e| e.to_string())?;
        keep_fixed(&mut data, &trusted);
        return Ok(data);
    };
    if !Path::new(path).is_file() {
        return Err(format!("Configuration file not found: {path}"));
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    // The parser's own text quotes the source line, which may hold a credential.
    toml::from_str(&text).map_err(|e| {
        let start = e.span().map_or(0, |span| span.start);
        let line = text.bytes().take(start).filter(|b| *b == b'\n').count() + 1;
        format!("{path}: {} (at line {line})", e.message())
    })
}

const HELP: &str = "\
Declarative SSOT blade pre-enrollment registry and TPM EK fingerprint parser.

positional arguments:
  {parse,verify-ek,manifest,manifest-all,status}
                        Available subcommands
    parse               Parse and validate declared blades from config
    verify-ek           Verify TPM EK certificate or fingerprint against
                        declared registry
    manifest            Generate hardware admission policy for a specific
                        blade
    manifest-all        Generate admission policies for all declared blades
    status              Display enrolled blades and validation state
";

/// Subcommand, its positionals, and the options it takes beside --help, --config, --mock and --verbose.
type Scope = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
);
const ROOT: Scope = ("", &[], &["--dry-run"]);
const COMMANDS: [Scope; 5] = [
    ("parse", &[], &["--dry-run"]),
    ("verify-ek", &["blade_id", "cert_or_fingerprint"], &[]),
    ("manifest", &["blade_id"], &["--output", "--dry-run"]),
    ("manifest-all", &[], &["--dir", "--dry-run"]),
    ("status", &[], &[]),
];
/// Long name, short name, value name, help.
const OPTIONS: [(&str, &str, &str, &str); 7] = [
    ("--help", "-h", "", "show this help message and exit"),
    ("--output", "-o", "OUTPUT", "Output manifest file path"),
    ("--dir", "-d", "DIR", "Target directory"),
    (
        "--config",
        "-c",
        "CONFIG",
        "Path to mios.toml or test config",
    ),
    ("--mock", "", "", "Enable mock hardware blade fixtures"),
    (
        "--dry-run",
        "",
        "",
        "Simulate actions without writing files",
    ),
    ("--verbose", "-v", "", "Enable verbose logging"),
];

#[derive(Default)]
struct Args {
    command: &'static str,
    /// Long option name to its value; a flag's value is empty.
    options: BTreeMap<&'static str, String>,
    positional: Vec<String>,
}

fn options(
    scope: &Scope,
) -> impl Iterator<Item = &'static (&'static str, &'static str, &'static str, &'static str)> {
    let extras = scope.2;
    OPTIONS.iter().filter(move |row| {
        !matches!(row.0, "--output" | "--dir" | "--dry-run") || extras.contains(&row.0)
    })
}

fn usage(scope: &Scope) -> String {
    let mut line = "usage: mios-blade-enroll".to_owned();
    let mut add = |word: &str| {
        line.push(' ');
        line.push_str(word);
    };
    if !scope.0.is_empty() {
        add(scope.0);
    }
    for (long, short, value, _) in options(scope) {
        match (*short, *value) {
            (short, "") if !short.is_empty() => add(&format!("[{short}]")),
            (_, "") => add(&format!("[{long}]")),
            (_, value) => add(&format!("[{long} {value}]")),
        }
    }
    scope.1.iter().for_each(|name| add(name));
    if scope.0.is_empty() {
        add("{parse,verify-ek,manifest,manifest-all,status} ...");
    }
    line
}

fn help(scope: &Scope) -> i32 {
    println!("{}\n", usage(scope));
    if scope.0.is_empty() {
        println!("{HELP}");
    }
    println!("options:");
    for (long, short, value, what) in options(scope) {
        let names = [*short, *long].join(if short.is_empty() { "" } else { ", " });
        println!("  {:<21} {what}", format!("{names} {value}").trim());
    }
    0
}

/// argparse's reading of the command line; Err is an exit status, its message already shown.
fn parse_args(argv: &[String]) -> Result<Args, i32> {
    let mut scope = &ROOT;
    let mut args = Args::default();
    let mut unknown = Vec::new();
    let mut literal = false;
    let fail = |scope: &Scope, why: String| {
        let name = ["mios-blade-enroll", scope.0].join(" ");
        eprintln!("{}\n{}: error: {why}", usage(scope), name.trim());
        2
    };
    let mut rest = argv.iter().peekable();
    while let Some(arg) = rest.next() {
        if !literal && arg == "--" {
            literal = true;
            continue;
        }
        // Text with a space, such as a PEM block, is a value even though it starts with dashes.
        // So is a negative number.
        let number = |text: &str| {
            let (whole, part) = text.split_once('.').unwrap_or(("", text));
            !part.is_empty() && (whole.bytes().chain(part.bytes())).all(|b| b.is_ascii_digit())
        };
        let dashed = |text: &str| {
            text.strip_prefix('-')
                .is_some_and(|rest| !rest.is_empty() && !rest.contains(' ') && !number(rest))
        };
        let (name, mut inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        if literal || !(dashed(arg) || dashed(name) && inline.is_some()) {
            if scope.0.is_empty() {
                scope = COMMANDS.iter().find(|row| row.0 == arg).ok_or_else(|| {
                    let why = format!("argument subcommand: invalid choice: '{arg}' (choose from parse, verify-ek, manifest, manifest-all, status)");
                    fail(scope, why)
                })?;
                args.command = scope.0;
            } else if args.positional.len() < scope.1.len() {
                args.positional.push(arg.clone());
            } else {
                unknown.push(arg.as_str());
            }
            continue;
        }
        let mut matched: Vec<_> = Vec::new();
        if name.starts_with("--") {
            let exact = options(scope).find(|row| row.0 == name);
            matched = exact.map_or_else(
                || {
                    options(scope)
                        .filter(|row| row.0.starts_with(name))
                        .collect()
                },
                |row| vec![row],
            );
            if matched.len() > 1 {
                let names: Vec<_> = matched.iter().map(|row| row.0).collect();
                let why = format!("ambiguous option: {name} could match {}", names.join(", "));
                return Err(fail(scope, why));
            }
        } else {
            // Joined short options: flags, then at most one that takes the remainder as its value.
            inline = None;
            for (at, letter) in arg.char_indices().skip(1) {
                let Some(row) = options(scope).find(|row| row.1 == format!("-{letter}")) else {
                    matched.clear();
                    break;
                };
                matched.push(row);
                if !row.2.is_empty() {
                    let value = &arg[at + 1..];
                    inline = (!value.is_empty())
                        .then(|| value.strip_prefix('=').unwrap_or(value).to_owned());
                    break;
                }
            }
        }
        if matched.is_empty() {
            unknown.push(arg.as_str());
        }
        for (long, _, wants, _) in matched {
            let value = if !wants.is_empty() {
                let next = || rest.next_if(|next| !dashed(next)).cloned();
                inline
                    .take()
                    .or_else(next)
                    .ok_or_else(|| fail(scope, format!("argument {long}: expected one argument")))?
            } else if let (true, Some(value)) = (name.starts_with("--"), &inline) {
                let why = format!("argument {long}: ignored explicit argument '{value}'");
                return Err(fail(scope, why));
            } else {
                String::new()
            };
            if *long == "--help" {
                return Err(help(scope));
            }
            args.options.insert(long, value);
        }
    }
    let missing = &scope.1[args.positional.len()..];
    if !missing.is_empty() {
        let why = format!(
            "the following arguments are required: {}",
            missing.join(", ")
        );
        return Err(fail(scope, why));
    }
    if !unknown.is_empty() {
        let why = format!("unrecognized arguments: {}", unknown.join(" "));
        return Err(fail(&ROOT, why));
    }
    if scope.0.is_empty() {
        return Err(help(&ROOT));
    }
    Ok(args)
}

fn main(argv: &[String]) -> i32 {
    support::quiet_pipe();
    let args = match parse_args(argv) {
        Ok(args) => args,
        Err(status) => return status,
    };
    match execute(&args) {
        Ok(()) => 0,
        Err(why) => {
            eprintln!("{why}");
            1
        }
    }
}

fn write_manifest(path: &Path, text: &str) -> Result<(), String> {
    path.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(path, format!("{text}\n")))
        .map_err(|e| {
            format!(
                "[ERROR] Failed writing manifest file '{}': {e}",
                path.display()
            )
        })
}

fn execute(args: &Args) -> Result<(), String> {
    let option = |name: &str| args.options.get(name).map(String::as_str);
    let (mock, dry_run, verbose) = (
        option("--mock").is_some(),
        option("--dry-run").is_some(),
        option("--verbose").is_some(),
    );
    let (unreadable, invalid, empty) = match args.command {
        "parse" => (
            "Failed parsing configuration",
            "Validation failed",
            "No blades declared in pre-enrollment registry.",
        ),
        "status" => (
            "Failed querying registry status",
            "Pre-enrollment registry invalid",
            "No blades declared in cluster pre-enrollment registry.",
        ),
        "verify-ek" => ("Failed loading registry", "Registry validation error", ""),
        _ => (
            "Failed loading registry",
            "Validation failed",
            "No blades declared; 0 admission manifests generated.",
        ),
    };
    let data = load(option("--config")).map_err(|e| format!("[ERROR] {unreadable}: {e}"))?;
    if mock && verbose {
        println!("[INFO] Mock mode active: loading mock blade fixtures");
    }
    let blades = registry(&data, mock).map_err(|e| format!("[ERROR] {invalid}: {e}"))?;

    if let Some(id) = args.positional.first() {
        let blade = blades.get(id).ok_or_else(|| match args.command {
            "verify-ek" => format!("[ERROR] Blade '{id}' is not enrolled in registry."),
            _ => format!("[ERROR] Blade '{id}' not found in declared registry."),
        })?;
        if let Some(candidate) = args.positional.get(1) {
            let found = endorsement_key(candidate, id)
                .map_err(|e| format!("[ERROR] Cryptographic validation error: {e}"))?;
            if found != blade.ek {
                return Err(format!(
                    "[FAIL] TPM EK fingerprint mismatch for blade '{id}'!\n  Declared:  {}\n  Candidate: {found}",
                    blade.ek
                ));
            }
            println!("[OK] TPM EK fingerprint verified for blade '{id}' (hash: {found})");
            return Ok(());
        }
        let text = manifest(id, blade)?;
        match option("--output").filter(|path| !path.is_empty()) {
            None => println!("{text}"),
            Some(path) if dry_run => {
                println!("[DRY-RUN] Would write hardware admission manifest to: {path}");
                if verbose {
                    println!("{text}");
                }
            }
            Some(path) => {
                write_manifest(Path::new(path), &text)?;
                println!("Wrote admission policy manifest for blade '{id}' to: {path}");
            }
        }
        return Ok(());
    }

    if blades.is_empty() {
        println!("{empty}");
        return Ok(());
    }
    match args.command {
        "parse" => {
            println!(
                "Successfully parsed and validated {} blade declaration(s):",
                blades.len()
            );
            for (id, blade) in &blades {
                println!(
                    "  [OK] Blade '{id}': arch={}, mac={}, ip={}, serial={}, roles=[{}], ek_fingerprint={}...{}",
                    blade.architecture,
                    blade.mac,
                    blade.ip,
                    blade.serial,
                    blade.roles.iter().map(|role| quoted(role)).collect::<Vec<_>>().join(", "),
                    &blade.ek[..16],
                    &blade.ek[56..]
                );
            }
        }
        "manifest-all" => {
            let folder = Path::new(option("--dir").unwrap_or(DEFAULT_ADMISSION_DIR));
            for (id, blade) in &blades {
                let path = folder.join(format!("{id}.json"));
                if dry_run {
                    println!(
                        "[DRY-RUN] Would write admission manifest for '{id}' to: {}",
                        path.display()
                    );
                } else {
                    write_manifest(&path, &manifest(id, blade)?)?;
                    println!("Generated admission policy manifest: {}", path.display());
                }
            }
            println!(
                "Completed manifest generation: {} policy file(s) processed.",
                blades.len()
            );
        }
        _ => {
            println!("=== MiOS Cluster Blade Pre-Enrollment Registry Status ===");
            println!("Total Enrolled Blades: {}\n", blades.len());
            println!(
                "{:<18} {:<9} {:<19} {:<16} {:<24} STATUS",
                "BLADE ID", "ARCH", "MAC ADDRESS", "MESH IP", "TPM EK FINGERPRINT"
            );
            println!("{}", "-".repeat(96));
            for (id, blade) in &blades {
                println!(
                    "{id:<18} {:<9} {:<19} {:<16} {:<24} VALID (pre-enrolled)",
                    blade.architecture,
                    blade.mac,
                    blade.ip,
                    format!("{}...{}", &blade.ek[..10], &blade.ek[54..])
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EK: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    fn checked(change: &str) -> Result<BTreeMap<String, Blade>, String> {
        let mut data: Table = toml::from_str(&format!(
            "[cluster.blades.a]\narch='AMD64'\nmac='52-54-00-12-34-56'\nserial='S'\nip='10.0.0.1/24'\nek_fingerprint='{EK}'"
        ))
        .unwrap();
        let change: Table = toml::from_str(change).unwrap();
        data["cluster"]["blades"]["a"]
            .as_table_mut()
            .unwrap()
            .extend(change);
        registry(&Value::Table(data), false)
    }

    #[test]
    fn bad_declarations_are_refused_with_the_python_messages() {
        assert_eq!(checked("").unwrap()["a"].architecture, "x86_64");
        for (change, why) in [
            ("ek_fingerprint='*'", "Blade 'a': Wildcard ('*') TPM EK certificates or fingerprints are strictly forbidden"),
            ("ek_fingerprint=''", "Blade 'a' is missing required TPM EK fingerprint/certificate"),
            ("ek_fingerprint='sha256:ab:cd'", "Blade 'a': Malformed TPM EK fingerprint length: expected 64 hex characters, got 4 ('sha256:ab:cd')"),
            ("mac='52:54:00:12:34:ZZ'", "Invalid MAC address format '52:54:00:12:34:ZZ' for blade 'a' (expected standard XX:XX:XX:XX:XX:XX)"),
            ("ip='10.0.0.1/33'", "Invalid wireguard/mesh IP '10.0.0.1/33' for blade 'a': '10.0.0.1/33' does not appear to be an IPv4 or IPv6 interface"),
            ("pubkey='AAAA'", "Invalid WireGuard public key for blade 'a': WireGuard public key must decode to 32 bytes, got 3"),
            ("id='../x'", "Invalid blade ID '../x': must be alphanumeric with hyphens or underscores"),
            ("pcrs={7='ab'}", "Blade 'a': PCR 7 baseline must be a 64 hex SHA-256 digest, got 'ab'"),
        ] {
            assert_eq!(checked(change).unwrap_err(), why);
        }
    }

    #[test]
    fn a_certificate_has_one_fingerprint_as_file_or_text() {
        // sha256(b"hello")
        let hello = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        let pem = "-----BEGIN CERTIFICATE-----\naGVs\nbG8=\n-----END CERTIFICATE-----\n";
        let folder = tempfile::tempdir().unwrap();
        for bytes in [pem, "hello"] {
            let path = folder.path().join("ek");
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(endorsement_key(path.to_str().unwrap(), "a").unwrap(), hello);
        }
        assert_eq!(endorsement_key(pem, "a").unwrap(), hello);
        assert_eq!(
            endorsement_key(
                "-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----",
                "a"
            )
            .unwrap_err(),
            "Failed to decode PEM certificate body: PEM decoding resulted in 0 bytes"
        );
        assert_eq!(
            pem_fingerprint(&format!("subject=x\n{pem}{pem}")).unwrap(),
            hello
        );
        assert!(unbase64("aGVsb").is_err());
    }

    #[test]
    fn roles_are_listed_as_python_strings() {
        for (role, shown) in [
            ("worker", "'worker'"),
            ("it's", "\"it's\""),
            ("'\"", "'\\'\"'"),
            ("a\\b\n\u{1b}é", "'a\\\\b\\n\\x1bé'"),
        ] {
            assert_eq!(quoted(role), shown);
        }
    }

    #[test]
    fn a_user_layer_cannot_change_fixed_settings() {
        let read = |text: &str| toml::from_str::<Value>(text).unwrap();
        for (fixed, own, base, kept) in [
            ("a.b", "a={b=2,c=3}", "a={b=1}", "a={b=1,c=3}"),
            ("a.b", "a={b=2,c=3}", "", "a={c=3}"),
            ("a.b", "a=5", "a={b=1}", "a={b=1}"),
            ("a", "a={b=2}", "a={b=1}", "a={b=1}"),
            ("x", "a={b=2}", "a={b=1}", "a={b=2}"),
        ] {
            let mut data = read(own);
            let trusted = read(&format!("{base}\nsettings_page={{fixed=['{fixed}']}}"));
            keep_fixed(&mut data, &trusted);
            assert_eq!(data, read(kept), "{fixed} {own} {base}");
        }
    }

    #[test]
    fn settings_tables_are_not_blades() {
        let data: Value = toml::from_str("[blades.hazards]\nx=1\n[blade.mesh]\ny=2").unwrap();
        assert!(registry(&data, false).unwrap().is_empty());
        assert_eq!(registry(&data, true).unwrap().len(), 2);
    }

    #[test]
    fn options_follow_argparse() {
        let read = |line: &str| {
            let argv: Vec<String> = line.split(' ').map(str::to_owned).collect();
            parse_args(&argv).map(|args| args.options)
        };
        for line in ["parse -vc/x", "-v parse --conf=/x", "parse -c /x --verb"] {
            let options = read(line).unwrap();
            assert_eq!(options["--config"], "/x");
            assert!(options.contains_key("--verbose"));
        }
        assert!(read("verify-ek -5 -.5").is_ok());
        for line in [
            "parse --d x",
            "status --dry-run",
            "parse -c",
            "status --mock=1",
        ] {
            assert_eq!(read(line).unwrap_err(), 2);
        }
    }

    #[test]
    fn manifests_are_written_only_without_dry_run() {
        let folder = tempfile::tempdir().unwrap();
        let config = folder.path().join("empty.toml");
        std::fs::write(&config, "").unwrap();
        let out = folder.path().join("deep/m.json");
        let call = |extra: &[&str]| {
            let mut argv = vec!["-c", config.to_str().unwrap(), "manifest", "--mock"];
            argv.extend(["-o", out.to_str().unwrap()]);
            argv.extend(extra);
            main(&argv.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(call(&["blade-mock-01", "--dry-run"]), 0);
        assert!(!out.exists());
        assert_eq!(call(&["blade-mock-09"]), 1);
        assert_eq!(call(&["blade-mock-01", "extra"]), 2);
        assert_eq!(call(&["blade-mock-01"]), 0);
        let made = Json::parse(&std::fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(
            made.get("blade_id").unwrap().as_str(),
            Some("blade-mock-01")
        );
    }
}
