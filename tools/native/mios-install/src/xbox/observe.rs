// AI-hint: What the offline Xbox image gate can see: parsers for .reg text, policy templates, setup scripts and answer files, and the bounded walk that feeds them a rendered bundle.
// AI-related: usr/libexec/mios/win/xbox/conform.py, tools/native/mios-install/src/xbox/items.rs, tools/native/mios-install/src/xbox/image.rs
use super::{
    base::sha256_bytes,
    items::{canon_reg_path, canon_type, canon_value, text_deny_hits, Finding},
    value::Value,
    xml::{self, Element},
};
use crate::dict;
use base64::{
    alphabet,
    engine::{GeneralPurpose, GeneralPurposeConfig},
    Engine,
};
use mios_runtime::support::Outcome;
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::LazyLock,
};

pub const TOOLS: &[mios_runtime::Tool] = &[];

pub const SCRIPT_EXT: &[&str] = &[".ps1", ".psm1", ".cmd", ".bat", ".vbs", ".txt"];
/// A gate never walks a whole filesystem.
const MAX_INPUT_FILES: usize = 20000;
const MAX_TEXT_BYTES: u64 = 64 * 1024 * 1024;

/// The inputs were refused. The gate exits 1 for this one; any other error is a tool error and exits 2.
#[derive(Debug)]
pub struct Refused(pub String);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "conform: {}", self.0)
    }
}

impl std::error::Error for Refused {}

/// One registry value some input sets.
#[derive(Clone, Debug, PartialEq)]
pub struct Obs {
    pub scope: &'static str,
    /// Lower case, below the hive.
    pub path: String,
    /// Lower case; empty for the default value.
    pub name: String,
    pub vtype: String,
    pub value: Value,
    pub source: String,
}

/// An account the answer file creates, or the one it signs in. Its password is kept only as a digest.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Account {
    pub name: String,
    pub sha256: String,
    pub empty: bool,
    pub group: String,
    pub enabled: bool,
    pub persistent: bool,
    pub source: String,
}

/// A machine policy of an ADMX file: its key, its value name, and the numbers for Enabled and Disabled.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Policy {
    pub key: String,
    pub value: String,
    pub enabled: Option<i64>,
    pub disabled: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct Observations {
    pub reg: Vec<Obs>,
    /// Lower-case name -> (enabled or disabled, source).
    pub features: HashMap<String, Vec<(&'static str, String)>>,
    pub tasks: BTreeSet<String>,
    pub services: BTreeSet<String>,
    /// (lower-case relative path, real path) in the order found.
    pub files: Vec<(String, PathBuf)>,
    /// `base|where` -> INF text.
    pub infs: BTreeMap<String, String>,
    pub driver_bases: BTreeSet<String>,
    /// (source, text).
    pub script_text: Vec<(String, String)>,
    /// (sha256, context, source).
    pub credentials: Vec<(String, &'static str, String)>,
    pub answer_users: Vec<Account>,
    pub autologon: Option<Account>,
    pub build: Option<String>,
    pub branch: Option<String>,
    pub capabilities: BTreeSet<String>,
    /// (name, source).
    pub computer_names: Vec<(String, String)>,
    /// Lower-case paths an image listing named.
    pub listing: BTreeSet<String>,
    pub answer_seen: bool,
    /// The answer file's Themes elements: their fields, plus `pass` and `source`.
    pub themes: Vec<Value>,
    /// (command line, source).
    pub first_logon_commands: Vec<(String, String)>,
    /// (group, member, source).
    pub group_adds: Vec<(String, String, String)>,
    /// The image's own TerminalServer.admx, by policy name.
    pub admx: Option<BTreeMap<String, Policy>>,
    /// Package families staged under WindowsApps; None when that was not listed.
    pub provisioned_apps: Option<BTreeSet<String>>,
    pub findings: Vec<Finding>,
}

impl Observations {
    /// Record a registry value; one under a path that is no known hive is dropped.
    pub fn add_reg(&mut self, path: &str, name: &str, vtype: &str, value: Value, source: &str) {
        if let Some((scope, path)) = canon_reg_path(path) {
            self.reg.push(Obs {
                scope,
                path,
                name: name.to_lowercase(),
                vtype: canon_type(vtype),
                value,
                source: source.into(),
            });
        }
    }

    /// A path seen again keeps its place and names the newer file.
    pub fn add_file(&mut self, rel: String, path: PathBuf) {
        match self.files.iter_mut().find(|file| file.0 == rel) {
            Some(file) => file.1 = path,
            None => self.files.push((rel, path)),
        }
    }

    /// Record a password literal as its digest; a variable, placeholder or switch is none.
    fn add_credential(&mut self, value: &str, context: &'static str, source: &str) {
        let value = bare(value.trim());
        if !value.is_empty() && !PLACEHOLDER.is_match(value) {
            let digest = sha256_bytes(value.as_bytes());
            self.credentials.push((digest, context, source.into()));
        }
    }

    /// The Winlogon autologon password is a credential, not a registry value to report.
    fn add_set_value(&mut self, path: &str, name: &str, vtype: &str, data: &str, source: &str) {
        if ["defaultpassword", "autologonpassword"].contains(&name.to_lowercase().as_str()) {
            return self.add_credential(data, "Winlogon DefaultPassword", source);
        }
        let vtype = canon_type(vtype);
        let value = canon_value(&vtype, &data.into());
        self.add_reg(path, name, &vtype, value, source);
    }
}

fn pattern(text: &str) -> Regex {
    Regex::new(text).unwrap_or_else(|e| panic!("{text}: {e}"))
}

fn any_case(text: &str) -> Regex {
    pattern(&format!("(?i){text}"))
}

fn bare(text: &str) -> &str {
    text.trim_matches(['\'', '"'])
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or_default()
}

fn utf16(raw: &[u8]) -> String {
    let (pairs, odd) = raw.as_chunks();
    let units = pairs.iter().map(|pair| u16::from_le_bytes(*pair));
    let text = char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER));
    text.chain(odd.iter().map(|_| char::REPLACEMENT_CHARACTER))
        .collect()
}

// .reg text: rendered files and hive exports

static REG_VALUE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"^(?:@|"((?:[^"\\]|\\.)*)")\s*=\s*(.*)$"#));
static REG_HEX: LazyLock<Regex> = LazyLock::new(|| pattern(r"^hex(?:\(([0-9a-fA-F]+)\))?:(.*)$"));
static HEX_BYTE: LazyLock<Regex> = LazyLock::new(|| pattern("[0-9a-fA-F]{2}"));
static ESCAPED: LazyLock<Regex> = LazyLock::new(|| pattern(r"\\(.)"));

fn decode_hex(kind: &str, hex: &str) -> (&'static str, Value) {
    let raw: Vec<u8> = HEX_BYTE
        .find_iter(hex)
        .filter_map(|byte| u8::from_str_radix(byte.as_str(), 16).ok())
        .collect();
    let number = |size: usize| {
        let bytes = raw.iter().take(size).rev();
        bytes.fold(0u64, |sum, byte| sum << 8 | u64::from(*byte))
    };
    match kind.to_lowercase().as_str() {
        "1" => ("sz", utf16(&raw).trim_end_matches('\0').into()),
        "2" => ("expand_sz", utf16(&raw).trim_end_matches('\0').into()),
        "7" => {
            let text = utf16(&raw);
            let rows = text.split('\0').filter(|row| !row.is_empty());
            ("multi_sz", rows.collect::<Vec<_>>().into())
        }
        "4" => ("dword", canon_value("dword", &number(4).to_string().into())),
        "b" => ("qword", canon_value("qword", &number(8).to_string().into())),
        _ => {
            let hex: String = raw.iter().map(|byte| format!("{byte:02x}")).collect();
            ("binary", hex.into())
        }
    }
}

/// Every value the text sets. A key or value it deletes is not one.
pub fn parse_reg_text(text: &str, source: &str, obs: &mut Observations) -> Outcome<()> {
    let mut key: Option<String> = None;
    let mut lines = text.split('\n').map(str::trim).enumerate();
    while let Some((mut at, line)) = lines.next() {
        let mut line = line.to_owned();
        while line.ends_with('\\') {
            let Some((next, more)) = lines.next() else {
                break;
            };
            line.pop();
            line.push_str(more);
            at = next;
        }
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        let header = line.strip_prefix('[').and_then(|l| l.strip_suffix(']'));
        if let Some(name) = header.filter(|name| !name.is_empty()) {
            let deleted = name.len() > 1 && name.starts_with('-');
            key = (!deleted).then(|| name.to_owned());
            continue;
        }
        let (Some(key), Some(found)) = (&key, REG_VALUE.captures(&line)) else {
            continue;
        };
        let unescape = |text: &str| ESCAPED.replace_all(text, "$1").into_owned();
        let name = unescape(found.get(1).map_or("", |name| name.as_str()));
        let data = found[2].trim();
        let source = format!("{source}:{}", at + 1);
        if let Some(text) = data.strip_prefix('"') {
            let text = unescape(text.strip_suffix('"').unwrap_or(text));
            obs.add_reg(key, &name, "sz", text.into(), &source);
        } else if data.to_ascii_lowercase().starts_with("dword:") {
            let digits = data[6..].trim();
            let digits = digits.strip_prefix("0x").unwrap_or(digits);
            let number = i64::from_str_radix(digits, 16)
                .map_err(|_| format!("{source}: {name} is no hexadecimal dword"))?;
            obs.add_reg(key, &name, "dword", number.into(), &source);
        } else if let Some(hex) = REG_HEX.captures(data) {
            let (kind, value) = decode_hex(hex.get(1).map_or("3", |k| k.as_str()), &hex[2]);
            obs.add_reg(key, &name, kind, value, &source);
        }
    }
    Ok(())
}

/// The machine policies of an ADMX file by name.
pub fn parse_admx(text: &str) -> Outcome<BTreeMap<String, Policy>> {
    let root =
        xml::parse(text.as_bytes()).map_err(|e| format!("ADMX is not well-formed XML ({e})"))?;
    let attr = |e: &Element, name| e.get(name).unwrap_or_default().to_owned();
    let number = |policy: &Element, tag| {
        let set = policy.children.iter().rev().filter(|e| e.local() == tag);
        set.filter_map(|e| e.children.iter().find(|d| d.local() == "decimal"))
            .find_map(|d| d.get("value")?.parse::<u32>().ok())
            .map(i64::from)
    };
    let policies = root.iter().filter(|e| e.local() == "policy");
    Ok(policies
        .filter(|e| e.get("name").is_some_and(|name| !name.is_empty()))
        .map(|e| {
            let policy = Policy {
                key: attr(e, "key"),
                value: attr(e, "valueName"),
                enabled: number(e, "enabledValue"),
                disabled: number(e, "disabledValue"),
            };
            (attr(e, "name"), policy)
        })
        .collect())
}

// Scripts: cmd, PowerShell and decoded answer-file blobs

static PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(\*|%[^%]*%|\$\S*|__\w+__|\{\{.*\}\}|<.*>|@\w+|/\w+)$"));
static REG_ADD: LazyLock<Regex> = LazyLock::new(|| any_case(r"\breg(?:\.exe)?\s+add\s+(.*)$"));
static PS_PROPERTY: LazyLock<Regex> =
    LazyLock::new(|| any_case(r"\b(?:(?:Set|New)-ItemProperty(?:Value)?|sp)\b(.*)$"));
static NUMBER: LazyLock<Regex> = LazyLock::new(|| pattern("^(?:-?[0-9]+|0x[0-9a-fA-F]+)$"));
static FEATURES: LazyLock<[(Regex, &str); 4]> = LazyLock::new(|| {
    let cmdlet = |verb: &str| {
        any_case(&format!(
            r#"\b{verb}-WindowsOptionalFeature\b.*?-FeatureName\s+['"]?([\w.\-]+(?:['"]?\s*,\s*['"]?[\w.\-]+)*)"#
        ))
    };
    let dism = |verb: &str| {
        any_case(&format!(
            r"\bdism(?:\.exe)?\b.*?/{verb}-feature\b.*?/featurename:([\w.\-]+)"
        ))
    };
    [
        (cmdlet("Enable"), "enabled"),
        (cmdlet("Disable"), "disabled"),
        (dism("enable"), "enabled"),
        (dism("disable"), "disabled"),
    ]
});
static CAPABILITY: LazyLock<Regex> = LazyLock::new(|| {
    any_case(
        r#"(?:Add-WindowsCapability\b.*?-Name\s+|/add-capability\b.*?/capabilityname:)("[^"]+"|'[^']+'|[\w.~\-]+)"#,
    )
});
static TASKS: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    [
        r#"\bschtasks(?:\.exe)?\s+/create\b.*?/tn\s+("[^"]+"|'[^']+'|\S+)"#,
        r#"\bRegister-ScheduledTask\b.*?-TaskName\s+("[^"]+"|'[^']+'|\S+)"#,
    ]
    .map(any_case)
});
static SERVICES: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    [
        r#"\bsc(?:\.exe)?\s+create\s+("[^"]+"|\S+)"#,
        r#"\bNew-Service\b.*?-Name\s+("[^"]+"|'[^']+'|\S+)"#,
    ]
    .map(any_case)
});
/// The first group is the password.
static CREDENTIALS: LazyLock<[(Regex, &str); 6]> = LazyLock::new(|| {
    let word = r#"("[^"]*"|'[^']*'|[A-Za-z0-9!@#%^&*_~\-]+)"#;
    let any = r#"("[^"]*"|'[^']*'|\S+)"#;
    let secure = r"\bConvertTo-SecureString\b.*?";
    let user = r#"\bnet(?:\.exe)?\s+user\s+(?:"[^"]+"|\S+)\s+"#;
    let printed = r"(?:(?:\(|\b(?:echo|write-output)\s+)?";
    let string = r"(?:-String[\s:=]+)?";
    let literal = "SecureString literal";
    [
        (format!("{user}{any}"), "net user"),
        (format!(r"\s/rp\s+{any}"), "schtasks /rp"),
        (format!(r"{secure}{string}{word}.*?-AsPlainText\b"), literal),
        (format!(r"{secure}-AsPlainText\b.*?{string}{word}"), literal),
        (
            format!(r"{printed}{word}\s*\)?)\s*\|\s*{secure}-AsPlainText\b"),
            "SecureString literal (piped)",
        ),
        (
            format!(r"-(?:Password|PlainPassword)[\s:=]+{word}"),
            "-Password literal",
        ),
    ]
    .map(|(text, context)| (any_case(&text), context))
});
static SECURE_STRING: LazyLock<Regex> =
    LazyLock::new(|| any_case(r"\bConvertTo-SecureString\b(.*?)(?:$|[;|&])"));
static AS_PLAIN_TEXT: LazyLock<Regex> = LazyLock::new(|| any_case(r"-AsPlainText\b"));
static NET_LOCALGROUP: LazyLock<Regex> = LazyLock::new(|| {
    any_case(
        r#"\bnet(?:\.exe)?\s+localgroup\s+("[^"]+"|'[^']+'|\S+)\s+("[^"]+"|'[^']+'|\S+)\s+/add\b"#,
    )
});
static ADD_GROUP_MEMBER: LazyLock<Regex> =
    LazyLock::new(|| any_case(r"\bAdd-LocalGroupMember\b(.*)$"));
/// A setup step counts as done unless its body throws, so a state-changing cmdlet told to stay silent turns its
/// failure into a success. Matched per pipeline segment: probes and cleanups may stay silent.
static FALSE_OK: LazyLock<Regex> = LazyLock::new(|| {
    any_case(concat!(
        r"(?:^|[|;{(]|\btry\b)\s*&?\s*(?:Set-Service|Start-Service|Restart-Service|New-Service",
        r"|Enable-NetFirewallRule|Set-NetFirewallRule|New-NetFirewallRule|Register-ScheduledTask",
        r"|Start-ScheduledTask|Add-WindowsCapability|Enable-WindowsOptionalFeature",
        r"|Add-LocalGroupMember|Disable-LocalUser|Set-NetConnectionProfile|Set-ItemProperty",
        r"|New-ItemProperty)\b[^|;{}\r\n]*?-(?:ErrorAction|EA)\s*:?\s*(?:SilentlyContinue|Ignore|0)\b",
    ))
});
/// A command that disables the built-in Administrator.
pub static RID500_RE: LazyLock<Regex> = LazyLock::new(|| {
    any_case(
        r#"(net(?:\.exe)?\s+user\s+\S+\s+/active:no|Disable-LocalUser\b|-500['"\s]?\)?\s*\|\s*Disable-LocalUser)"#,
    )
});

/// Split cmd or PowerShell arguments. Backslashes are literal, as in Windows paths, except that \" inside a quoted
/// argument is a quote; a doubled quote is one too.
fn tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current: Option<String> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            tokens.extend(current.take());
            continue;
        }
        let token = current.get_or_insert_default();
        if c != '"' && c != '\'' {
            token.push(c);
            continue;
        }
        while let Some(inner) = chars.next() {
            let escape = inner == c || (c == '"' && inner == '\\');
            if escape && chars.next_if_eq(&c).is_some() {
                token.push(c);
            } else if inner == c {
                break;
            } else {
                token.push(inner);
            }
        }
    }
    tokens.extend(current);
    tokens
}

/// The (group, member) pairs a line adds, lower case; a well-known group SID becomes its English name and variables
/// are skipped.
fn group_adds(line: &str) -> Vec<(String, String)> {
    let mut found: Vec<_> = NET_LOCALGROUP
        .captures_iter(line)
        .map(|m| (bare(&m[1]).to_lowercase(), bare(&m[2]).to_lowercase()))
        .collect();
    if let Some(m) = ADD_GROUP_MEMBER.captures(line) {
        let args = tokens(&m[1]);
        let arg = |name: &str| {
            let given = args.windows(2).rev().find(|pair| {
                pair[0].starts_with('-')
                    && !pair[1].starts_with('-')
                    && pair[0].trim_start_matches('-').eq_ignore_ascii_case(name)
            });
            given.map(|pair| bare(&pair[1])).filter(|v| !v.is_empty())
        };
        let group = arg("group").or_else(|| arg("name")).or_else(|| arg("sid"));
        if let (Some(group), Some(members)) = (group, arg("member")) {
            if !group.starts_with('$') && !members.starts_with('$') {
                let members = members.split(',').map(|one| one.trim().to_lowercase());
                found.extend(members.map(|one| (group.to_lowercase(), one)));
            }
        }
    }
    for (group, _) in &mut found {
        let name = match group.as_str() {
            "s-1-5-32-544" => "administrators",
            "s-1-5-32-545" => "users",
            "s-1-5-32-555" => "remote desktop users",
            _ => continue,
        };
        *group = name.into();
    }
    found
}

fn reg_add(args: &str, obs: &mut Observations, source: &str) {
    let args = tokens(args);
    let Some((key, args)) = args.split_first() else {
        return;
    };
    let (mut name, mut vtype, mut data) = (None, "sz", "");
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let next = args.as_slice().first();
        match (arg.to_lowercase().as_str(), next) {
            ("/v", Some(value)) => name = Some(value.as_str()),
            ("/t", Some(value)) => vtype = value,
            ("/d", Some(value)) => data = value,
            ("/ve", _) => {
                name = Some("");
                continue;
            }
            _ => continue,
        }
        args.next();
    }
    if let Some(name) = name {
        obs.add_set_value(key, name, vtype, data, source);
    }
}

/// Set-ItemProperty and New-ItemProperty with named (`-Name x`, `-Name:x`) or positional arguments.
fn ps_property(args: &str, obs: &mut Observations, source: &str) {
    let args = tokens(args);
    let mut given: [Option<&str>; 4] = [None; 4];
    let slot = |name: &str| match name.to_lowercase().as_str() {
        "path" | "literalpath" | "pspath" => Some(0),
        "name" | "property" => Some(1),
        "value" => Some(2),
        "type" | "propertytype" => Some(3),
        _ => None,
    };
    let mut positional = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if !arg.starts_with('-') {
            positional.push(bare(arg));
            continue;
        }
        let joined = arg[1..]
            .split_once([':', '='])
            .filter(|(name, _)| !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphabetic()));
        if let Some((name, value)) = joined {
            if let Some(slot) = slot(name) {
                given[slot] = Some(bare(value));
            }
            continue;
        }
        let next = args
            .as_slice()
            .first()
            .filter(|next| !next.starts_with('-'));
        if let (Some(slot), Some(value)) = (slot(arg.trim_start_matches('-')), next) {
            given[slot] = Some(bare(value));
            args.next();
        }
    }
    let at = |i: usize| given[i].or_else(|| positional.get(i).copied());
    let (Some(path), Some(name), Some(value)) = (at(0), at(1), at(2)) else {
        return;
    };
    // A variable has no value here; a string that merely holds a `$`, or a `$(...)`, is a literal.
    let variable = value.strip_prefix('$');
    if variable.is_some_and(|rest| !rest.trim_start().starts_with('(')) {
        return;
    }
    let vtype = match given[3].unwrap_or_default().to_lowercase().as_str() {
        "dword" => "dword",
        "qword" => "qword",
        "string" => "sz",
        "expandstring" => "expand_sz",
        "binary" => "binary",
        "multistring" => "multi_sz",
        _ if NUMBER.is_match(value) => "dword",
        _ => "sz",
    };
    obs.add_set_value(path, name, vtype, value, source);
}

/// The literal given to ConvertTo-SecureString, whatever switches come before it.
fn secure_literal(args: &[String]) -> Option<&str> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let next = args.as_slice().first();
        match arg.to_lowercase().as_str() {
            low if low.starts_with("-string:") || low.starts_with("-string=") => {
                return Some(&arg[8..]);
            }
            "-string" if next.is_some() => return next.map(String::as_str),
            "-erroraction" | "-warningaction" | "-informationaction" | "-ea" | "-wa" => {
                args.next();
            }
            low if low.starts_with('-') => {}
            _ => return Some(arg),
        }
    }
    None
}

/// Whether Windows Setup itself runs this script, as SYSTEM, from Windows\Setup\Scripts.
pub fn is_stage_script(source: &str) -> bool {
    let path = source.split('#').next().unwrap_or_default();
    let path = path.replace('\\', "/").to_lowercase();
    path.contains("windows/setup/scripts/") && path.ends_with(".ps1")
}

/// (first line number, text) with lines ending in a backtick, caret or pipe joined to the next.
fn joined_lines(text: &str) -> Vec<(usize, String)> {
    let mut lines = Vec::new();
    let mut open: Option<(usize, String)> = None;
    for (at, raw) in text.split('\n').enumerate() {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let line = raw.trim_end();
        let (_, joined) = open.get_or_insert_with(|| (at + 1, String::new()));
        if let Some(line) = line.strip_suffix(['`', '^']) {
            joined.push_str(line);
        } else {
            joined.push_str(raw);
            if !line.ends_with('|') {
                lines.extend(open.take());
                continue;
            }
        }
        joined.push(' ');
    }
    lines.extend(open);
    lines
}

pub fn parse_script(text: &str, source: &str, obs: &mut Observations) {
    obs.script_text.push((source.into(), text.into()));
    let stage_script = is_stage_script(source);
    for (at, line) in joined_lines(text) {
        let line = line.trim();
        let comment = line.starts_with("::") || line.starts_with('#');
        if line.is_empty() || comment || line.to_lowercase().starts_with("rem ") {
            continue;
        }
        let source = &format!("{source}:{at}");
        if let Some(m) = REG_ADD.captures(line) {
            reg_add(&m[1], obs, source);
        }
        if let Some(m) = PS_PROPERTY.captures(line) {
            ps_property(&m[1], obs, source);
        }
        for (rule, state) in FEATURES.iter() {
            for m in rule.captures_iter(line) {
                for name in m[1].split(',') {
                    let name = bare(name.trim()).to_lowercase();
                    let seen = obs.features.entry(name).or_default();
                    seen.push((*state, source.clone()));
                }
            }
        }
        let names = CAPABILITY.captures_iter(line);
        obs.capabilities
            .extend(names.map(|m| bare(&m[1]).to_lowercase()));
        for m in TASKS.iter().flat_map(|rule| rule.captures_iter(line)) {
            let name = bare(&m[1]).rsplit(['/', '\\']).next();
            obs.tasks.insert(name.unwrap_or_default().to_lowercase());
        }
        for m in SERVICES.iter().flat_map(|rule| rule.captures_iter(line)) {
            obs.services.insert(bare(&m[1]).to_lowercase());
        }
        for (rule, context) in CREDENTIALS.iter() {
            for m in rule.captures_iter(line) {
                if *context != "net user" || !m[1].starts_with('/') {
                    obs.add_credential(&m[1], context, source);
                }
            }
        }
        for m in SECURE_STRING.captures_iter(line) {
            if AS_PLAIN_TEXT.is_match(&m[1]) {
                let args = tokens(&m[1]);
                if let Some(value) = secure_literal(&args).filter(|v| !v.starts_with('$')) {
                    obs.add_credential(value, "SecureString literal", source);
                }
            }
        }
        for (id, _) in text_deny_hits(line) {
            let what = match id {
                "deny.pnputil-nvidia-inf" => "GPU vendor display driver INF referenced in script",
                "deny.gpu-driver-script" => {
                    "a script installs a GPU vendor display driver (DISM /Add-Driver, Add-WindowsDriver, \
                     PnPUtil or DevCon with an NVIDIA/AMD/Intel display INF or vendor driver directory)"
                }
                _ => "legacy literal in a pipeline input",
            };
            obs.findings.push(Finding::new(id, what, source));
        }
        let adds = group_adds(line).into_iter();
        obs.group_adds
            .extend(adds.map(|(group, member)| (group, member, source.clone())));
        if stage_script && FALSE_OK.is_match(line) {
            obs.findings.push(Finding::new(
                "deny.false-ok-step",
                "a SetupComplete step silences a state-changing cmdlet \
                 (-ErrorAction SilentlyContinue/Ignore): its failure is recorded as ok",
                source,
            ));
        }
    }
}

// The answer file

macro_rules! uns {
    ($tag:literal) => {
        concat!("{urn:schemas-microsoft-com:unattend}", $tag)
    };
}

/// Padding is required; stray bits in the last character are not an error.
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
);

fn decode_blob(text: &str) -> Option<String> {
    let text: String = text.split_whitespace().collect();
    let raw = BASE64.decode(text).ok()?;
    if raw.get(1) == Some(&0) {
        return Some(utf16(&raw));
    }
    String::from_utf8(raw).ok()
}

/// Base64 the way Python's b64decode reads it: other ASCII characters and padding inside the data are skipped.
fn decode_lenient(text: &str) -> Option<Vec<u8>> {
    let digit = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '+' | '/');
    let mut kept: String = text.chars().filter(digit).collect();
    let end = text.chars().rev().take_while(|c| !digit(c));
    let given = end.filter(|c| *c == '=').count();
    let missing = (4 - kept.len() % 4) % 4;
    kept.push_str(&"=".repeat(missing));
    let decoded = BASE64.decode(kept).ok();
    decoded.filter(|_| text.is_ascii() && given >= missing)
}

/// The password of a Password or AdministratorPassword element; its obscured form is base64 UTF-16 of the password
/// and the element's name. One that does not decode is taken as written.
fn password(element: Option<&Element>, suffix: &str) -> String {
    let Some(value) = element.and_then(|e| e.findtext(uns!("Value"))) else {
        return String::new();
    };
    let plain = element.and_then(|e| e.findtext(uns!("PlainText")));
    if !plain.is_some_and(|plain| plain.trim().eq_ignore_ascii_case("false")) {
        return value.into();
    }
    let Some(raw) = decode_lenient(value) else {
        return value.into();
    };
    let text = utf16(&raw);
    if text.contains(char::REPLACEMENT_CHARACTER) {
        return value.into();
    }
    text.strip_suffix(suffix).unwrap_or(&text).into()
}

/// An unattend answer file: what it sets, the scripts it carries, and its accounts.
pub fn parse_answer_file(path: &Path, source: &str, obs: &mut Observations) -> Outcome<()> {
    let data = read_up_to(path, MAX_TEXT_BYTES)?;
    obs.answer_seen = true;
    for (id, line) in text_deny_hits(&String::from_utf8_lossy(&data)) {
        let at = format!("{source}:{line}");
        obs.findings
            .push(Finding::new(id, "legacy literal in the answer file", at));
    }
    let root = match xml::parse(&data) {
        Ok(root) => root,
        Err(e) => {
            let what = format!("answer file is not well-formed XML ({e})");
            obs.findings
                .push(Finding::new("answer.parse", what, source));
            return Ok(());
        }
    };
    let is_base64 = |c: char| c.is_ascii_alphanumeric() || c.is_whitespace() || "+/=".contains(c);
    for element in root.iter().filter(|e| !e.text.is_empty()) {
        let (tag, text) = (element.local(), element.text.as_str());
        let file = element.get("path").filter(|path| !path.is_empty());
        if tag == "Path" || tag == "CommandLine" {
            parse_script(text, &format!("{source}#{tag}"), obs);
        } else if let Some(path) = file.filter(|_| tag == "File") {
            parse_script(text, &format!("{source}#File:{path}"), obs);
        } else if tag != "Value" && text.trim().len() > 64 && text.chars().all(is_base64) {
            if let Some(script) = decode_blob(text) {
                parse_script(&script, &format!("{source}#{tag}(base64)"), obs);
            }
        }
    }
    for name in root.iter_tag(uns!("ComputerName")) {
        let name = name.text.trim().to_owned();
        obs.computer_names
            .push((name, format!("{source}#ComputerName")));
    }
    for commands in root.iter_tag(uns!("FirstLogonCommands")) {
        for line in commands.iter_tag(uns!("CommandLine")) {
            let line = line.text.trim().to_owned();
            obs.first_logon_commands
                .push((line, format!("{source}#FirstLogonCommands")));
        }
    }
    for settings in root.iter_tag(uns!("settings")) {
        let shell = settings
            .iter_tag(uns!("component"))
            .filter(|e| e.get("name") == Some("Microsoft-Windows-Shell-Setup"));
        for theme in shell.flat_map(|e| e.findall(uns!("Themes"))) {
            let field = |path| theme.findtext(path).unwrap_or_default().trim();
            obs.themes.push(dict! {
                "ThemeName" => field(uns!("ThemeName")),
                "DesktopBackground" => field(uns!("DesktopBackground")),
                "WindowColor" => field(uns!("WindowColor")),
                "UWPAppsUseLightTheme" => field(uns!("UWPAppsUseLightTheme")),
                "pass" => settings.get("pass").unwrap_or_default(),
                "source" => format!("{source}#Themes"),
            });
        }
    }
    let account = |name: &str, password: String, at: &str| Account {
        name: name.into(),
        sha256: sha256_bytes(password.as_bytes()),
        empty: password.is_empty(),
        source: format!("{source}#{at}"),
        ..Default::default()
    };
    for component in root.iter_tag(uns!("component")) {
        for users in component.iter_tag(uns!("UserAccounts")) {
            if let Some(element) = users.find(uns!("AdministratorPassword")) {
                let password = password(Some(element), "AdministratorPassword");
                obs.answer_users
                    .push(account("<RID-500>", password, "AdministratorPassword"));
            }
            for local in users.iter_tag(uns!("LocalAccount")) {
                let text = |path| local.findtext(path).unwrap_or_default();
                let password = password(local.find(uns!("Password")), "Password");
                obs.answer_users.push(Account {
                    group: text(uns!("Group")).into(),
                    ..account(text(uns!("Name")), password, "LocalAccount")
                });
            }
        }
        if let Some(logon) = component.find(uns!("AutoLogon")) {
            let text = |path| logon.findtext(path).unwrap_or_default();
            let count = match text(uns!("LogonCount")) {
                "" => 0,
                count => count.trim().parse::<i64>().map_err(|_| {
                    format!("{source}#AutoLogon: LogonCount {count:?} is no number")
                })?,
            };
            let password = password(logon.find(uns!("Password")), "Password");
            obs.autologon = Some(Account {
                enabled: text(uns!("Enabled")).trim().eq_ignore_ascii_case("true"),
                persistent: count > 1000,
                ..account(text(uns!("Username")), password, "AutoLogon")
            });
        }
    }
    Ok(())
}

// Rendered inputs

fn read_up_to(path: &Path, limit: u64) -> Outcome<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)
        .and_then(|file| file.take(limit).read_to_end(&mut data))
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    Ok(data)
}

/// Every file below `root` with its path relative to it, each directory's files before its subdirectories, in name
/// order. Linked directories are not followed.
pub fn bounded_walk(root: &Path) -> Outcome<Vec<(PathBuf, String)>> {
    let real = root.canonicalize()?;
    if real == Path::new("/") {
        return Err(Refused("refusing to walk /".into()).into());
    }
    let mut files = Vec::new();
    let mut todo = vec![real.clone()];
    while let Some(dir) = todo.pop() {
        let Ok(entries) = dir.read_dir() else {
            continue;
        };
        let mut paths: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        let (dirs, plain): (Vec<_>, Vec<_>) = paths.into_iter().partition(|path| path.is_dir());
        for path in plain {
            if files.len() == MAX_INPUT_FILES {
                let what = format!("more than {MAX_INPUT_FILES} files under {}", root.display());
                return Err(Refused(what).into());
            }
            let rel = path.strip_prefix(&real)?.to_string_lossy().into_owned();
            files.push((path, rel));
        }
        todo.extend(dirs.into_iter().rev().filter(|dir| !dir.is_symlink()));
    }
    Ok(files)
}

/// UTF-16 or UTF-8 text without its byte order mark.
pub fn read_text(path: &Path) -> Outcome<String> {
    let raw = read_up_to(path, MAX_TEXT_BYTES)?;
    let text = if raw.starts_with(b"\xff\xfe") || raw.get(1) == Some(&0) {
        utf16(&raw)
    } else {
        String::from_utf8_lossy(&raw).into_owned()
    };
    Ok(text.trim_start_matches('\u{feff}').to_owned())
}

pub fn is_answer_file(path: &Path) -> Outcome<bool> {
    let xml = path.to_string_lossy().to_lowercase().ends_with(".xml");
    let schema = b"urn:schemas-microsoft-com:unattend";
    Ok(xml
        && read_up_to(path, 4096)?
            .windows(schema.len())
            .any(|w| w == schema))
}

fn read_manifest(text: &str, rel: &str, obs: &mut Observations) {
    let Some(manifest) = Value::parse_json(text)
        .ok()
        .filter(|m| m.as_dict().is_some())
    else {
        let what = "build-manifest.json is not JSON";
        obs.findings.push(Finding::new("manifest.parse", what, rel));
        return;
    };
    let field = |key: &str| {
        let found = [&manifest["windows"][key], &manifest[key]];
        let found = found.into_iter().find(|value| value.truthy());
        found.map(Value::to_string)
    };
    obs.build = field("build").or(obs.build.take());
    obs.branch = field("branch").or(obs.branch.take());
}

/// Record one input file by what its name and content say it is.
fn ingest_file(path: &Path, rel: &str, obs: &mut Observations) -> Outcome<()> {
    let low = rel.replace('\\', "/").to_lowercase();
    let name = basename(&low);
    obs.add_file(low.clone(), path.into());
    if let Some(base) = name.strip_suffix(".inf") {
        obs.driver_bases.insert(base.into());
        obs.infs.insert(format!("{base}|{rel}"), read_text(path)?);
    } else if is_answer_file(path)? {
        parse_answer_file(path, rel, obs)?;
    } else if name.ends_with(".reg") {
        parse_reg_text(&read_text(path)?, rel, obs)?;
    } else if SCRIPT_EXT.iter().any(|ext| name.ends_with(ext)) {
        parse_script(&read_text(path)?, rel, obs);
    } else if name.ends_with(".xml") && format!("/{low}").contains("/tasks/") {
        obs.tasks.insert(name.into());
    } else if name == "terminalserver.admx" {
        obs.admx = Some(parse_admx(&read_text(path)?)?);
    } else if name == "build-manifest.json" {
        read_manifest(&read_text(path)?, rel, obs);
    }
    if format!("/{low}").contains("/system32/tasks/") {
        obs.tasks.insert(name.into());
    }
    Ok(())
}

pub fn collect_rendered(inputs: &[impl AsRef<Path>]) -> Outcome<Observations> {
    let mut obs = Observations::default();
    for input in inputs.iter().map(AsRef::as_ref) {
        if input.is_dir() {
            for (path, rel) in bounded_walk(input)? {
                ingest_file(&path, &rel, &mut obs)?;
            }
        } else if let Some(name) = input.file_name().filter(|_| input.is_file()) {
            ingest_file(input, &name.to_string_lossy(), &mut obs)?;
        } else {
            return Err(Refused(format!("input not found: {}", input.display())).into());
        }
    }
    Ok(obs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;

    fn found(ids: &[Finding]) -> Vec<String> {
        ids.iter()
            .map(|f| format!("{} {}", f.id, f.source))
            .collect()
    }

    #[test]
    fn a_stage_script_yields_what_it_changes() {
        let script = concat!(
            "# reg add HKCU\\No /v no\r\n",
            "reg.exe add \"HKCU\\Soft ware\\A\" /v \"a \\\"b\\\"\" /t REG_DWORD /d 0x1F /f\r\n",
            "Set-ItemProperty -Path:HKLM:\\SYSTEM\\Setup `\r\n",
            "  -Name N -Value \"5\" -ErrorAction SilentlyContinue\r\n",
            "sp 'HKLM:\\SOFTWARE\\X' Y $value\r\n",
            "Enable-WindowsOptionalFeature -Online -FeatureName 'One', Two\r\n",
            "schtasks /create /tn \"MiOS\\Task One\" /ru mios /rp hunter2\r\n",
            "net user bob %PW% & net localgroup Users bob /add\r\n",
            "Add-LocalGroupMember -SID S-1-5-32-544 -Member 'Bob, Eve'\r\n",
            "ConvertTo-SecureString -ErrorAction \"Stop\" 'hunter2' -AsPlainText\r\n",
            "reg add HKLM\\SOFTWARE\\W /v DefaultPassword /d hunter2\r\n",
        );
        let source = "Windows/Setup/Scripts/a.ps1";
        let mut obs = Observations::default();
        parse_script(script, source, &mut obs);
        let reg: Vec<_> = obs.reg.iter().map(|o| (o.scope, o.path.as_str())).collect();
        assert_eq!(reg, [("user", "soft ware\\a"), ("system", "setup")]);
        assert_eq!(obs.reg[0].name, "a \"b\"");
        assert_eq!(obs.reg[0].value, Value::Int(31));
        assert_eq!(obs.reg[1].source, format!("{source}:3"));
        assert_eq!(obs.features["one"], [("enabled", format!("{source}:6"))]);
        assert!(obs.features.contains_key("two") && obs.tasks.contains("task one"));
        let adds: Vec<_> = obs.group_adds.iter().map(|g| (&*g.0, &*g.1)).collect();
        assert_eq!(
            adds,
            [
                ("users", "bob"),
                ("administrators", "bob"),
                ("administrators", "eve")
            ]
        );
        assert_eq!(
            found(&obs.findings),
            [format!("deny.false-ok-step {source}:3")]
        );
        let digest = sha256_bytes(b"hunter2");
        let secrets = obs.credentials.iter().filter(|c| c.0 == digest);
        let secrets: Vec<_> = secrets.map(|c| c.1).collect();
        assert_eq!(
            secrets,
            [
                "schtasks /rp",
                "SecureString literal",
                "Winlogon DefaultPassword"
            ]
        );
    }

    #[test]
    fn a_setup_step_may_not_silence_a_change() {
        let stage = "Windows/Setup/Scripts/mios-xbox-setup.ps1";
        let silent = |line: &str, source: &str| {
            let mut obs = Observations::default();
            parse_script(line, source, &mut obs);
            let ids = obs.findings.iter().map(|f| f.id.as_str());
            ids.filter(|id| *id == "deny.false-ok-step").count()
        };
        for (line, bad) in [
            ("Set-Service -Name sshd -StartupType Automatic -ErrorAction SilentlyContinue", true),
            ("Start-Service -Name sshd -ErrorAction SilentlyContinue", true),
            ("Restart-Service -Name sshd -ErrorAction SilentlyContinue", true),
            ("Enable-NetFirewallRule -Name 'RemoteDesktop-UserMode-In-TCP' -ErrorAction SilentlyContinue", true),
            ("Set-NetFirewallRule -Name 'MiOS-RDP' -Enabled True -EA 0", true),
            ("Start-Service -Name qemu-ga -ErrorAction Ignore", true),
            ("Start-Service -Name looking-glass-host -EA 0", true),
            ("New-Service -Name 'MiOS' -BinaryPathName 'x.exe' -ErrorAction SilentlyContinue", true),
            // Probes, cleanups and logged failures.
            ("Get-NetFirewallRule -Name 'WINRM-HTTP-In-TCP*' -ErrorAction SilentlyContinue | Disable-NetFirewallRule", false),
            ("Remove-NetFirewallRule -Name 'MiOS-WinRM-HTTP' -ErrorAction SilentlyContinue", false),
            ("if (-not (Get-LocalGroupMember -SID 'S-1-5-32-545' -Member 'u' -ErrorAction SilentlyContinue)) { Add-LocalGroupMember -SID 'S-1-5-32-545' -Member 'u' }", false),
            ("try { Start-Service -Name 'MSDTC' } catch { Write-MiOSLog 'x' }", false),
            ("Set-Service -Name 'x' -StartupType Automatic -ErrorAction Stop", false),
        ] {
            assert_eq!(silent(line, stage), usize::from(bad), "{line}");
        }
        let line = "Start-Service -Name sshd -EA 0";
        for (source, count) in [
            ("Program Files/MiOS/Set-MiOSWallpaper.ps1", 0),
            (
                "install.wim:/Windows/Setup/Scripts/mios-xbox-firstlogon.ps1",
                1,
            ),
        ] {
            assert_eq!(silent(line, source), count, "{source}");
        }
    }

    #[test]
    fn reg_text_yields_typed_values() {
        let text = "[HKEY_LOCAL_MACHINE\\MiOS_SYS\\ControlSet001\\X]\r\n\"q\\\\\"=\"a\\\"b\"\r\n@=hex(7):41,00,\\\r\n  00,00,42,00\r\n\"gone\"=-\r\n[-HKEY_CURRENT_USER\\Z]\r\n\"n\"=dword:1\r\n[HKEY_CURRENT_USER\\Z]\r\n\"n\"=hex(b):ff,ff,ff,ff,ff,ff,ff,ff\r\n\"d\"=dword:0x0000001f\r\n";
        let mut obs = Observations::default();
        parse_reg_text(text, "r", &mut obs).unwrap();
        let rows = obs.reg.iter().map(|o| {
            let value = o.value.repr();
            format!(
                "{} {} {:?} {} {value} {}",
                o.scope, o.path, o.name, o.vtype, o.source
            )
        });
        assert_eq!(
            rows.collect::<Vec<_>>(),
            [
                r#"system currentcontrolset\x "q\\" sz 'a"b' r:2"#,
                r#"system currentcontrolset\x "" multi_sz ['A', 'B'] r:4"#,
                r#"user z "n" qword '18446744073709551615' r:9"#,
                r#"user z "d" dword 31 r:10"#,
            ]
        );
        let bad = parse_reg_text("[HKCU\\Z]\n\"n\"=dword:zz", "r", &mut obs);
        assert_eq!(
            bad.unwrap_err().to_string(),
            "r:2: n is no hexadecimal dword"
        );
    }

    #[test]
    fn a_bundle_yields_its_answer_file_and_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, data: &[u8]| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, data).unwrap();
        };
        let utf16le =
            |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        let script = "reg add HKCU\\A /v B /t REG_SZ /d in-a-blob\nsc create Svc";
        let answer = format!(
            r#"<unattend xmlns="urn:schemas-microsoft-com:unattend"><settings pass="specialize">
            <component name="Microsoft-Windows-Shell-Setup"><ComputerName> PC </ComputerName>
            <Themes><ThemeName>T</ThemeName></Themes><UserAccounts><AdministratorPassword><Value/>
            </AdministratorPassword><LocalAccounts><LocalAccount><Name>bob</Name><Group>Users</Group>
            <Password><Value>{}</Value><PlainText>false</PlainText></Password></LocalAccount>
            </LocalAccounts></UserAccounts><AutoLogon><Username>bob</Username><Enabled>true</Enabled>
            <LogonCount>9999</LogonCount><Password><Value>hunter2</Value></Password></AutoLogon>
            <Blob>{}</Blob></component></settings></unattend>"#,
            STANDARD.encode(utf16le("hunter2Password")),
            STANDARD.encode(utf16le(script)),
        );
        write("autounattend.xml", answer.as_bytes());
        write("b/x.INF", &utf16le("\u{feff}[Version]"));
        write("b/Windows/System32/Tasks/MiOS/Job", b"");
        write(
            "build-manifest.json",
            br#"{"windows":{"build":26200},"branch":"br"}"#,
        );
        write(
            "TerminalServer.admx",
            br#"<d><policy name="P" key="K" valueName="V"><enabledValue><decimal value="1"/></enabledValue></policy></d>"#,
        );
        let obs = collect_rendered(&[dir.path()]).unwrap();
        let files: Vec<_> = obs.files.iter().map(|file| file.0.as_str()).collect();
        assert_eq!(
            files,
            [
                "terminalserver.admx",
                "autounattend.xml",
                "build-manifest.json",
                "b/x.inf",
                "b/windows/system32/tasks/mios/job"
            ]
        );
        assert_eq!(obs.infs["x|b/x.INF"], "[Version]");
        assert!(obs.tasks.contains("job") && obs.services.contains("svc"));
        assert_eq!(
            (obs.build.as_deref(), obs.branch.as_deref()),
            (Some("26200"), Some("br"))
        );
        let policy = &obs.admx.unwrap()["P"];
        assert_eq!((policy.enabled, policy.disabled), (Some(1), None));
        assert_eq!(obs.reg[0].source, "autounattend.xml#Blob(base64):1");
        let digest = sha256_bytes(b"hunter2");
        let [admin, bob] = &obs.answer_users[..] else {
            panic!("{:?}", obs.answer_users)
        };
        assert!(admin.empty && admin.name == "<RID-500>");
        assert_eq!((&bob.sha256, bob.group.as_str()), (&digest, "Users"));
        let logon = obs.autologon.unwrap();
        assert!(logon.enabled && logon.persistent && logon.sha256 == digest);
        assert_eq!(obs.themes[0]["pass"].text(), "specialize");
        assert_eq!(obs.computer_names[0].0, "PC");
    }

    #[test]
    fn unusable_inputs_are_refused_or_reported() {
        let refused = |input: &str| {
            let error = collect_rendered(&[input]).unwrap_err();
            error.downcast_ref::<Refused>().unwrap().to_string()
        };
        assert_eq!(refused("/"), "conform: refusing to walk /");
        assert_eq!(refused("/no/such"), "conform: input not found: /no/such");
        let error = parse_admx("<policy").unwrap_err().to_string();
        assert_eq!(
            error,
            "ADMX is not well-formed XML (unclosed token: line 1, column 0)"
        );
        let dir = tempfile::tempdir().unwrap();
        let answer = "<unattend xmlns='urn:schemas-microsoft-com:unattend'><a>";
        std::fs::write(dir.path().join("a.xml"), answer).unwrap();
        std::fs::write(dir.path().join("build-manifest.json"), "{").unwrap();
        let obs = collect_rendered(&[dir.path()]).unwrap();
        assert!(obs.answer_seen);
        assert_eq!(
            found(&obs.findings),
            ["answer.parse a.xml", "manifest.parse build-manifest.json"]
        );
    }

    #[test]
    fn an_obscured_password_is_decoded_leniently() {
        let read = |text: &str| decode_lenient(text).map(|raw| utf16(&raw));
        assert_eq!(read("=").as_deref(), Some(""));
        assert_eq!(read(" YQ=\n=").as_deref(), Some("\u{fffd}"));
        assert_eq!(read("YQBi=AA==").as_deref(), Some("ab"));
        assert_eq!(read("YQ="), None);
        assert_eq!(read("YQBiAA==\u{e4}"), None);
    }
}
