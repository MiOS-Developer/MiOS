// AI-hint: The MiOS-Xbox spec as a flat list of checkable items, the registry and Remote Desktop policy rules both gates compare with, and the legacy-value deny-list; spec_items.py lists a spec's items.
// AI-related: usr/libexec/mios/win/xbox/spec_items.py, usr/libexec/mios/win/xbox/conform.py, usr/libexec/mios/win/xbox/probe.py
use super::{
    base::{sha256_bytes, sha256_file},
    value::Value,
};
use crate::dict;
use mios_runtime::support::{quiet_pipe, Outcome};
use regex::Regex;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt,
    path::Path,
    sync::LazyLock,
};

pub const TOOLS: &[mios_runtime::Tool] = &[("spec_items.py", main)];

/// Every item kind and the keys it must carry.
pub(super) const KINDS: &[(&str, &[&str])] = &[
    ("reg", &["scope", "path", "name", "type", "value"]),
    ("feature", &["name", "state"]),
    ("capability", &["name"]),
    ("driver", &["inf"]),
    ("guest_tool", &["name"]),
    ("component", &["name", "path"]),
    ("file_hash", &["path", "sha256"]),
    ("build_family", &["family"]),
    ("user", &["name", "password_sha256"]),
    ("rid500", &["state"]),
    ("computer_name", &["value"]),
    ("appx", &["name"]),
    ("gpu_step", &["record"]),
    ("looking_glass", &["device", "device_pci", "task"]),
    ("theme", &["name", "window_color", "background"]),
];

/// The spec is unusable: a missing key, a wrong type or an empty credential. The text never holds a credential.
#[derive(Clone, Debug, PartialEq)]
pub struct SpecError(pub String);

impl fmt::Display for SpecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SpecError {}

fn refuse<T>(why: impl Into<String>) -> Result<T, SpecError> {
    Err(SpecError(why.into()))
}

/// One named non-conformance. `id` is stable: reports key on it. Callers keep credentials out of `detail`.
#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub id: String,
    pub detail: String,
    pub source: String,
}

impl Finding {
    pub fn new(
        id: impl Into<String>,
        detail: impl Into<String>,
        source: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            detail: detail.into(),
            source: source.into(),
        }
    }
    pub fn as_dict(&self) -> Value {
        dict! {"id" => &self.id, "detail" => &self.detail, "source" => &self.source}
    }
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.id, self.detail)?;
        if !self.source.is_empty() {
            write!(f, " [{}]", self.source)?;
        }
        Ok(())
    }
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

fn is_control_set(part: &str) -> bool {
    strip_prefix_ci(part, "controlset").is_some_and(|number| {
        number.chars().count() == 3 && number.chars().all(|c| c.is_ascii_digit())
    })
}

/// The lower-case path of `parts`; below SYSTEM a numbered control set is the current one.
fn joined(scope: &str, parts: &[&str]) -> String {
    let path = match parts {
        [set, below @ ..] if scope == "system" && is_control_set(set) => {
            [&["CurrentControlSet"], below].concat().join("\\")
        }
        _ => parts.join("\\"),
    };
    path.to_lowercase()
}

/// Any observed registry path as (scope, canonical path below the hive): reg.exe and PowerShell spellings, any
/// HKU mount or SID, and offline mounts below HKLM such as MiOS_SYS or DefUser. None for an unrecognised path.
pub fn canon_reg_path(path: &str) -> Option<(&'static str, String)> {
    let path = path.trim().trim_matches('"').trim_matches('\'');
    let short = strip_prefix_ci(path, "microsoft.powershell.core\\").unwrap_or(path);
    let path = strip_prefix_ci(short, "registry::")
        .unwrap_or(path)
        .replace('/', "\\");
    let path = match path.split_once(':') {
        Some((drive, below))
            if !drive.is_empty() && drive.bytes().all(|b| b.is_ascii_alphabetic() || b == b'_') =>
        {
            format!("{drive}\\{below}")
        }
        _ => path,
    };
    let parts: Vec<_> = path.split('\\').filter(|part| !part.is_empty()).collect();
    let (hive, rest) = parts.split_first()?;
    let (scope, below) = match hive.to_lowercase().as_str() {
        "hkcu" | "hkey_current_user" => ("user", rest),
        "hkcr" | "hkey_classes_root" => {
            return Some((
                "software",
                joined("software", &[&["classes"], rest].concat()),
            ));
        }
        "hku" | "hkey_users" => ("user", rest.split_first()?.1),
        "hklm" | "hkey_local_machine" => {
            let (top, below) = rest.split_first()?;
            (machine_scope(&top.to_lowercase(), below)?, below)
        }
        _ => return None,
    };
    Some((scope, joined(scope, below)))
}

/// The scope of what is mounted at HKLM\<mount>, from the mount's name and the first key below it.
fn machine_scope(mount: &str, below: &[&str]) -> Option<&'static str> {
    if mount == "software" || mount == "system" {
        return Some(if mount == "system" {
            "system"
        } else {
            "software"
        });
    }
    let named = |names: &[&str]| names.iter().any(|name| mount.contains(name));
    let next = below.first().map(|key| key.to_lowercase());
    let next = next.as_deref().unwrap_or_default();
    let software = named(&["soft", "sw"]);
    let system_key =
        is_control_set(next) || matches!(next, "currentcontrolset" | "select" | "mounteddevices");
    if system_key || named(&["sys"]) && !software {
        return Some("system");
    }
    if named(&["def", "user", "hkcu", "profile"]) {
        return Some("user");
    }
    match next {
        _ if software => Some("software"),
        "microsoft"
        | "policies"
        | "classes"
        | "wow6432node"
        | "clients"
        | "registeredapplications" => Some("software"),
        "software" | "control panel" | "system" | "environment" | "appevents" | "console"
        | "keyboard layout" => Some("user"),
        _ => None,
    }
}

/// The canonical path of a spec item, whose path is already below its hive.
pub fn canon_item_path(scope: &str, path: &str) -> String {
    let parts: Vec<_> = path
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    joined(scope, &parts)
}

pub fn canon_type(kind: &str) -> String {
    let kind = kind.trim().to_lowercase();
    match kind.strip_prefix("reg_").unwrap_or(&kind) {
        "string" if kind == "string" => "sz".into(),
        "expandstring" if kind == "expandstring" => "expand_sz".into(),
        "multistring" if kind == "multistring" => "multi_sz".into(),
        known @ ("dword" | "qword" | "sz" | "expand_sz" | "binary" | "multi_sz") => known.into(),
        _ => kind,
    }
}

/// A registry value for comparison: a number as an integer (as decimal text when it exceeds 64 signed bits, or as
/// written when it is no number), binary as bare lower-case hex, REG_MULTI_SZ as a list, anything else as text.
pub fn canon_value(kind: &str, value: &Value) -> Value {
    match canon_type(kind).as_str() {
        "dword" | "qword" => {
            if let Value::Bool(on) = value {
                return i64::from(*on).into();
            }
            if let Value::Int(_) = value {
                return value.clone();
            }
            let text = value.to_string();
            let text = text.trim();
            let number = match strip_prefix_ci(text, "0x") {
                Some(hex) if hex.starts_with(['+', '-']) => None,
                Some(hex) => i128::from_str_radix(hex, 16).ok(),
                None => text.parse::<i128>().ok(),
            };
            match number {
                Some(number) => {
                    i64::try_from(number).map_or_else(|_| number.to_string().into(), Value::Int)
                }
                None => text.into(),
            }
        }
        "binary" => {
            let text = value.to_string().to_lowercase();
            let hex = text
                .chars()
                .filter(|c| c.is_ascii_hexdigit())
                .collect::<String>();
            hex.into()
        }
        "multi_sz" => match value {
            Value::List(rows) => rows.iter().map(Value::to_string).collect::<Vec<_>>().into(),
            _ => {
                let text = value.to_string().replace("\\0", "\0");
                let rows = text.split('\0').filter(|row| !row.is_empty());
                rows.collect::<Vec<_>>().into()
            }
        },
        _ if *value == Value::Null => "".into(),
        _ => value.to_string().into(),
    }
}

/// Whether an observed value is the one `item` asks for. An item with `kv_field` owns one field of a `k=v;k2=v2;` text.
pub fn value_equal(item: &Value, value: &Value) -> bool {
    let field = &item["kv_field"];
    if field.truthy() {
        let (field, text) = (field.to_string().to_lowercase(), value.to_string());
        let got = text
            .split(';')
            .filter_map(|part| part.split_once('='))
            .find(|(key, _)| key.trim().to_lowercase() == field);
        return got.is_some_and(|(_, got)| canon_value("sz", &item["value"]).text() == got.trim());
    }
    let kind = canon_type(&item["type"].to_string());
    let (got, want) = (
        canon_value(&kind, value),
        canon_value(&kind, &item["value"]),
    );
    match &got {
        Value::Str(got) if kind == "sz" || kind == "expand_sz" => {
            got.trim_end_matches('\0') == want.text()
        }
        _ => got == want,
    }
}

/// xbox-spec.json, or a TOML file holding the same.
pub fn load_spec(path: &str) -> Outcome<Value> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    if path.ends_with(".toml") {
        // The parser's own text quotes the line it stopped at, which may hold a password.
        let parsed = text.parse::<toml::Value>().map_err(|e| {
            let read = e.span().and_then(|span| text.get(..span.start));
            let line = read.unwrap_or_default().matches('\n').count() + 1;
            format!("{path}: line {line}: {}", e.message().replace('\n', ", "))
        });
        return Ok(parsed?.into());
    }
    Value::parse_json(&text)
}

/// The validated item list, from a document that carries `items` or from the rendered spec. `root` is the MiOS tree
/// whose component sources give the expected file hashes.
pub fn items_from_spec(spec: &Value, root: Option<&Path>) -> Result<Vec<Value>, SpecError> {
    let items = if let Some(Value::List(items)) = spec.get("items") {
        items.clone()
    } else if spec.get("registry").is_some() && spec.get("spec").is_some() {
        items_from_rendered(spec, root)?
    } else {
        return refuse(
            "not an xbox-spec.json (need items[] or render_spec.py output); render the SSOT first",
        );
    };
    validate_items(&items)?;
    Ok(items)
}

pub fn validate_items(items: &[Value]) -> Result<(), SpecError> {
    let mut seen = HashSet::new();
    for item in items {
        let (id, kind) = (&item["id"], &item["kind"]);
        let known = KINDS.iter().find(|known| Some(known.0) == kind.as_str());
        let Some((kind, needs)) = known.filter(|_| id.truthy()) else {
            return refuse(format!("bad item (id={}, kind={})", id.repr(), kind.repr()));
        };
        if !seen.insert(id.repr()) {
            return refuse(format!("duplicate item id {id}"));
        }
        for key in *needs {
            let missing = match &item[key] {
                Value::Null => true,
                // An empty value is a real one; so is a registry item's empty name, the key's default value.
                Value::Str(text) => {
                    text.is_empty() && *key != "value" && !(*kind == "reg" && *key == "name")
                }
                _ => false,
            };
            if missing {
                return refuse(format!("{id}: missing {key}"));
            }
        }
        match *kind {
            "reg" if !["user", "software", "system"].contains(&item["scope"].text()) => {
                return refuse(format!(
                    "{id}: scope must be one of ('user', 'software', 'system')"
                ));
            }
            "user" => {
                let hash = item["password_sha256"].to_string().to_lowercase();
                let hex = hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
                if !hex || hash == sha256_bytes(b"") {
                    return refuse(format!("{id}: empty or malformed credential hash"));
                }
            }
            "guest_tool"
                if !["installer", "service", "file"]
                    .iter()
                    .any(|key| item[key].truthy()) =>
            {
                return refuse(format!("{id}: guest_tool needs installer, service or file"));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Where Windows keeps the Default profile's Start layout.
pub const START2_TARGET: &str = "Users/Default/AppData/Local/Packages/Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy/LocalState/start2.bin";

/// `C:\Program Files\MiOS\x` as the image-relative `Program Files/MiOS/x`.
fn win_rel(path: &str) -> String {
    let below = match path.as_bytes() {
        [drive, b':', ..] if drive.is_ascii_alphabetic() => &path[2..],
        _ => path,
    };
    below.replace('\\', "/").trim_start_matches('/').to_owned()
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or_default()
}

/// The hash of a file of the tree; None when there is no tree or no such file.
fn file_sha(root: Option<&Path>, rel: &str) -> Result<Option<String>, SpecError> {
    let Some(root) = root.filter(|root| !root.as_os_str().is_empty() && !rel.is_empty()) else {
        return Ok(None);
    };
    let path = root.join(rel);
    if !path.is_file() {
        return Ok(None);
    }
    let sha = sha256_file(&path).map_err(|e| SpecError(format!("{}: {e}", path.display())))?;
    Ok(Some(sha))
}

fn need<'a>(of: &'a Value, key: &str) -> Result<&'a Value, SpecError> {
    of.get(key)
        .ok_or_else(|| SpecError(format!("xbox-spec.json: an entry lacks {key}")))
}

/// An optional table: absent and empty are the same, anything else is refused.
fn table<'a>(of: &'a Value, key: &str) -> Result<&'a Value, SpecError> {
    match &of[key] {
        value if value.truthy() && value.as_dict().is_none() => {
            refuse(format!("xbox-spec.json: {key} is not a table"))
        }
        value => Ok(value),
    }
}

/// An optional list, on the same terms.
fn list<'a>(of: &'a Value, key: &str) -> Result<&'a [Value], SpecError> {
    match &of[key] {
        value if value.truthy() && value.as_list().is_none() => {
            refuse(format!("xbox-spec.json: {key} is not a list"))
        }
        value => Ok(value.rows()),
    }
}

/// The text of `of[key]`, "" when absent.
fn text(of: &Value, key: &str) -> String {
    of.get(key).map(Value::to_string).unwrap_or_default()
}

fn set(item: &mut Value, key: &str, value: impl Into<Value>) {
    if let Some(item) = item.as_dict_mut() {
        item.insert(key, value);
    }
}

/// The hash a password is compared by; the plain text stays in the rendered spec.
fn password_sha(account: &Value, role: &str) -> Result<String, SpecError> {
    match account["password"].as_str() {
        Some(password) if !password.trim().is_empty() => Ok(sha256_bytes(password.as_bytes())),
        _ => refuse(format!("users.{role}.password: empty credential")),
    }
}

/// The items of the rendered xbox-spec.json.
pub fn items_from_rendered(doc: &Value, root: Option<&Path>) -> Result<Vec<Value>, SpecError> {
    let (x, users) = (&doc["spec"], &doc["users"]);
    let (Some(_), Some(registry), Some(_)) =
        (x.as_dict(), doc["registry"].as_list(), users.as_dict())
    else {
        return refuse("xbox-spec.json lacks spec/registry/users (render it with render_spec.py)");
    };
    let mut items = Vec::new();
    let drivers = table(x, "drivers")?;
    registry_items(doc, registry, &mut items)?;

    let features = table(x, "features")?;
    for (key, state) in [
        ("enable", "enabled"),
        ("disable", "disabled"),
        ("enable_if_nested_virt", "conditional"),
    ] {
        for name in list(features, key)? {
            items.push(dict! {"id" => format!("features.{name}"), "kind" => "feature", "name" => name, "state" => state});
        }
    }
    let baked = table(features, "capability_fod")?;
    for name in list(features, "capabilities_add")? {
        let mut item =
            dict! {"id" => format!("capabilities.{name}"), "kind" => "capability", "name" => name};
        let proof = &baked[name.text()]["proof"];
        if proof.truthy() {
            set(&mut item, "proof", win_rel(&proof.to_string()));
        }
        items.push(item);
    }
    for (name, driver) in drivers.as_dict().into_iter().flat_map(|d| d.items()) {
        if driver.as_dict().is_none() {
            continue;
        }
        for inf in list(driver, "inf")? {
            let inf = inf.to_string();
            let base = strip_inf(&inf);
            items.push(
                dict! {"id" => format!("drivers.{name}.{base}"), "kind" => "driver", "inf" => base},
            );
        }
    }
    guest_tool_items(doc, x, drivers, &mut items)?;
    identity_items(table(doc, "identity")?, &mut items)?;
    shell_items(table(doc, "shell")?, &mut items)?;

    let components = table(x, "components")?;
    let dest = win_rel(&text(components, "dest_dir"));
    for part in list(components, "ship")? {
        let (source, name) = (text(part, "source"), need(part, "name")?);
        let native = part["kind"].text() == "native";
        let file = if native {
            format!("{name}.exe")
        } else {
            basename(&source).to_owned()
        };
        let path = if dest.is_empty() {
            file
        } else {
            format!("{dest}/{file}")
        };
        let mut item = dict! {"id" => format!("components.{name}"), "kind" => "component", "name" => name, "path" => path};
        if !native {
            set_sha(&mut item, root, &source)?;
        }
        items.push(item);
    }
    gpu_items(table(x, "gpu")?, drivers, root, &mut items)?;

    let start = table(x, "start")?;
    let assets = table(start, "layout_assets")?.as_dict();
    let mut families = Vec::new();
    for (family, asset) in assets.into_iter().flat_map(|dict| dict.items()) {
        if asset.as_dict().is_some() {
            let start2 = asset.get("start2").cloned().unwrap_or("".into());
            let sha = file_sha(root, start2.text())?;
            let places = asset.get("visible_places").cloned();
            families.push((family, dict! {"start2" => start2, "start2_sha256" => sha, "visible_places" => places.unwrap_or("".into())}));
        }
    }
    if !families.is_empty() {
        let mut names: Vec<_> = families.iter().map(|row| row.0.as_str()).collect();
        names.sort_unstable();
        let source = start.get("layout_family_source").cloned();
        items.push(dict! {
            "id" => "start.layout_family", "kind" => "build_family", "family" => names,
            "families" => families.into_iter().collect::<Value>(),
            "family_source" => source.unwrap_or("BuildBranch".into()), "start2_target" => START2_TARGET,
        });
    }
    for package in list(table(x, "store_hydrate")?, "packages")? {
        let name = need(package, "name")?;
        items.push(dict! {"id" => format!("store_hydrate.{name}"), "kind" => "appx", "name" => name, "present" => true});
    }
    for family in list(table(x, "source")?, "apps")? {
        let full = family.to_string();
        let name = full.rsplit_once('_').map_or(full.as_str(), |cut| cut.0);
        items.push(dict! {"id" => format!("source.apps.{full}"), "kind" => "appx", "name" => name, "pfn" => family, "present" => true, "inbox" => true});
    }
    let portal = table(doc, "portal_home")?;
    if portal["enable"].truthy() {
        let home = win_rel(&need(portal, "home_dir")?.to_string());
        for (key, dir) in [
            ("register_script", format!("{dest}/windows")),
            ("launcher_source", home),
        ] {
            let source = need(portal, key)?.to_string();
            let name = basename(&source);
            let mut item = dict! {"id" => format!("portal_home.{key}"), "kind" => "component", "name" => name, "path" => format!("{dir}/{name}")};
            set_sha(&mut item, root, &source)?;
            items.push(item);
        }
        items.push(dict! {"id" => "portal_home.package", "kind" => "appx", "name" => need(portal, "name")?, "pfn" => need(portal, "family")?, "present" => true});
    }
    user_items(users, &mut items)?;
    Ok(items)
}

fn set_sha(item: &mut Value, root: Option<&Path>, source: &str) -> Result<(), SpecError> {
    if let Some(sha) = file_sha(root, source)? {
        set(item, "sha256", sha);
    }
    Ok(())
}

fn registry_items(doc: &Value, rows: &[Value], items: &mut Vec<Value>) -> Result<(), SpecError> {
    let mut owners: HashMap<String, usize> = HashMap::new();
    for row in rows {
        *owners.entry(need(row, "owner")?.to_string()).or_default() += 1;
    }
    for row in rows {
        let (owner, hive) = (need(row, "owner")?, &row["hive"]);
        let scope = match hive.text() {
            "DEFAULT_USER" => "user",
            "SOFTWARE" => "software",
            "SYSTEM" => "system",
            _ => {
                let hive = hive.repr();
                return refuse(format!("registry item {owner}: unknown hive {hive}"));
            }
        };
        let name = need(row, "name")?;
        let mut id = format!("reg.{owner}");
        if owners.get(&owner.to_string()).is_some_and(|n| *n > 1) {
            id = format!("{id}:{name}");
        }
        let mut item = dict! {"id" => id, "kind" => "reg", "scope" => scope, "path" => need(row, "key")?, "name" => name, "owner" => owner};
        if row["delete"].truthy() {
            set(&mut item, "type", "sz");
            set(&mut item, "value", "");
            set(&mut item, "absent", true);
        } else {
            let kind = canon_type(&need(row, "type")?.to_string());
            set(&mut item, "type", kind);
            set(&mut item, "value", need(row, "data")?);
        }
        for key in ["kv_field", "policy"] {
            if row[key].truthy() {
                set(&mut item, key, &row[key]);
            }
        }
        items.push(item);
    }
    for service in list(doc, "debloat_services")? {
        let (name, start) = (need(service, "name")?, need(service, "start")?);
        let number = start.as_int().or_else(|| start.text().trim().parse().ok());
        let Some(number) = number else {
            return refuse(format!("debloat.services.{name}: start is not a number"));
        };
        items.push(dict! {
            "id" => format!("debloat.services.{name}"), "kind" => "reg", "scope" => "system",
            "path" => format!("CurrentControlSet\\Services\\{name}"), "name" => "Start", "type" => "dword", "value" => number,
        });
    }
    Ok(())
}

/// Guest tools and the one Looking Glass server. Each guest-only piece names the PCI device it needs.
fn guest_tool_items(
    doc: &Value,
    x: &Value,
    drivers: &Value,
    items: &mut Vec<Value>,
) -> Result<(), SpecError> {
    let devices = table(x, "devices")?.as_dict();
    let devices: Vec<_> = devices.into_iter().flat_map(|dict| dict.items()).collect();
    let pci = |name: &Value| -> Result<Value, SpecError> {
        let device = devices
            .iter()
            .find(|row| Some(row.0.as_str()) == name.as_str());
        let ids = device.map_or(Ok(&[][..]), |row| match row.1.as_dict() {
            Some(_) => list(&row.1, "pci"),
            None => Ok(&[]),
        });
        Ok(ids?.to_vec().into())
    };
    let tools = table(x, "guest_tools")?;
    for (name, tool) in tools.as_dict().into_iter().flat_map(|dict| dict.items()) {
        if tool.as_dict().is_none() {
            continue;
        }
        let mut item =
            dict! {"id" => format!("guest_tools.{name}"), "kind" => "guest_tool", "name" => name};
        let installer = ["file", "package", "asset"]
            .into_iter()
            .map(|key| &tool[key])
            .find(|value| value.truthy());
        if let Some(installer) = installer {
            set(&mut item, "installer", installer);
        }
        let service = &tool["service"];
        if service.truthy() {
            set(&mut item, "service", service);
        }
        let device = &tool["required_device"];
        if device.truthy() {
            set(&mut item, "device", device);
            set(&mut item, "device_pci", pci(device)?);
        }
        if tool["install"] == Value::Bool(false) {
            set(&mut item, "install", false);
        }
        if installer.is_some() || service.truthy() {
            items.push(item);
        }
    }
    let device = &table(drivers, "looking_glass_idd")?["required_device"];
    let provision = table(x, "provision")?;
    if device.truthy() {
        let or_empty = |value: &Value| {
            if value.truthy() {
                value.to_string()
            } else {
                String::new()
            }
        };
        let display = table(table(doc, "resolved")?, "vm.display_ref")?;
        let host = table(tools, "looking_glass_host")?;
        items.push(dict! {
            "id" => "looking_glass.idd", "kind" => "looking_glass", "name" => "looking_glass_idd",
            "device" => device, "device_pci" => pci(device)?, "task" => or_empty(&provision["mirror_task"]),
            "legacy_tasks" => list(provision, "legacy_mirror_tasks")?.to_vec(),
            "mirror_required" => display.get("mirror_displays").is_none_or(Value::truthy),
            "host_service" => or_empty(&host["service"]),
        });
    }
    Ok(())
}

/// The MiOS identity files; the identity's registry values are among the registry items.
fn identity_items(identity: &Value, items: &mut Vec<Value>) -> Result<(), SpecError> {
    let font = table(identity, "font")?;
    for row in list(font, "files")? {
        let (file, dir) = (need(row, "file")?, need(font, "dest_dir")?);
        items.push(dict! {"id" => format!("identity.font.{file}"), "kind" => "file_hash", "path" => format!("{dir}/{file}"), "sha256" => need(row, "sha256")?});
    }
    let cursor = table(identity, "cursor")?;
    for file in list(cursor, "scheme_files")? {
        let dir = need(cursor, "dest_dir")?;
        items.push(dict! {"id" => format!("identity.cursor.{file}"), "kind" => "component", "name" => format!("cursor:{file}"), "path" => format!("{dir}/{file}")});
    }
    let theme = table(identity, "theme")?;
    if theme.truthy() {
        let background = table(theme, "background")?;
        items.push(dict! {
            "id" => "identity.theme", "kind" => "theme", "name" => &theme["name"], "window_color" => &theme["window_color"],
            "uwp_apps_use_light_theme" => theme["uwp_apps_use_light_theme"].truthy(), "background" => &background["unattend"],
        });
        items.push(dict! {"id" => "identity.theme.background", "kind" => "file_hash", "path" => &background["path"], "sha256" => &background["sha256"]});
    }
    let logo = table(identity, "oem_logo")?;
    if logo.truthy() {
        items.push(dict! {"id" => "identity.oem_logo", "kind" => "file_hash", "path" => &logo["path"], "sha256" => &logo["sha256"]});
    }
    Ok(())
}

/// The Windows shell: rendered files by hash, staged tools by presence, PowerShell by its installer and program.
fn shell_items(shell: &Value, items: &mut Vec<Value>) -> Result<(), SpecError> {
    for file in list(shell, "files")? {
        let name = need(file, "name")?;
        items.push(dict! {"id" => format!("shell.{name}"), "kind" => "file_hash", "path" => need(file, "path")?, "sha256" => need(file, "sha256")?});
    }
    let tools = table(shell, "tools")?;
    for (tool, label) in [("oh_my_posh", "oh-my-posh"), ("fastfetch", "fastfetch")] {
        if let Some(found) = tools.get(tool) {
            items.push(dict! {"id" => format!("shell.{tool}"), "kind" => "component", "name" => label, "path" => need(found, "path")?});
        }
    }
    if let Some(pwsh) = tools.get("pwsh") {
        items.push(dict! {"id" => "shell.pwsh", "kind" => "component", "name" => "pwsh", "path" => need(pwsh, "exe")?, "installed_by" => need(pwsh, "asset")?});
    }
    Ok(())
}

fn gpu_items(
    gpu: &Value,
    drivers: &Value,
    root: Option<&Path>,
    items: &mut Vec<Value>,
) -> Result<(), SpecError> {
    if gpu["script_path"].truthy() {
        let path = win_rel(&gpu["script_path"].to_string());
        let mut item = dict! {"id" => "gpu.script", "kind" => "component", "name" => "mios-gpu-driver", "path" => path};
        set_sha(&mut item, root, drivers["gpu_step"].text())?;
        if gpu["task_name"].truthy() {
            set(&mut item, "task", &gpu["task_name"]);
        }
        items.push(item);
    }
    if gpu["record_path"].truthy() {
        let vendors = table(gpu, "vendors")?.as_dict();
        let vendors: BTreeSet<_> = vendors
            .into_iter()
            .flat_map(|dict| dict.items())
            .map(|row| &row.1["vendor_id"])
            .filter(|id| id.truthy())
            .map(|id| id.to_string().to_uppercase())
            .collect();
        let mut item = dict! {
            "id" => "gpu.post_setup", "kind" => "gpu_step", "record" => &gpu["record_path"],
            "skip_vendor_ids" => list(gpu, "skip_vendor_ids")?.to_vec(),
            "vendor_ids" => vendors.into_iter().collect::<Vec<_>>(),
        };
        // The offline gate runs the tree's GPU step on the guest spec the image ships and expects these back.
        if gpu["spec_path"].truthy() && drivers["gpu_step"].truthy() {
            set(
                &mut item,
                "spec_path",
                win_rel(&gpu["spec_path"].to_string()),
            );
            set(&mut item, "script", drivers["gpu_step"].to_string());
            set(&mut item, "mode", text(drivers, "gpu"));
            set(&mut item, "task", text(gpu, "task_name"));
        }
        items.push(item);
    }
    Ok(())
}

fn user_items(users: &Value, items: &mut Vec<Value>) -> Result<(), SpecError> {
    let name = |of: &Value| of.get("name").cloned().unwrap_or("".into());
    let desktop = table(users, "desktop")?;
    let mut item = dict! {
        "id" => "users.desktop", "kind" => "user", "name" => name(desktop), "role" => "desktop",
        "autologon" => desktop["autologon"].truthy(), "persistent" => desktop["autologon_persistent"].truthy(),
        "groups" => list(desktop, "groups")?.to_vec(), "password_sha256" => password_sha(desktop, "desktop")?,
        "one_off" => desktop["one_off"].truthy(),
    };
    let service = &table(users, "service_account")?["name"];
    if service.truthy() {
        set(&mut item, "service_account", service);
    }
    items.push(item);
    if let Some(admin) = users.get("admin") {
        items.push(dict! {
            "id" => "users.admin", "kind" => "user", "name" => name(admin), "role" => "admin", "autologon" => false,
            "groups" => list(admin, "groups")?.to_vec(), "password_sha256" => password_sha(admin, "admin")?,
        });
    }
    let builtin = table(users, "builtin_administrator")?;
    items.push(dict! {
        "id" => "users.builtin_administrator", "kind" => "user", "name" => "<RID-500>", "role" => "builtin",
        "autologon" => false, "password_sha256" => password_sha(builtin, "builtin_administrator")?,
    });
    if builtin["disable_at"].truthy() {
        items.push(dict! {"id" => "users.rid500", "kind" => "rid500", "state" => "disabled", "at" => &builtin["disable_at"]});
    }
    if users["computer_name"].truthy() {
        items.push(dict! {"id" => "users.computer_name", "kind" => "computer_name", "value" => &users["computer_name"]});
    }
    Ok(())
}

/// The display-driver providers the image must not carry: the spec's own list, else `GPU_PROVIDER_RE`.
pub fn spec_policy(doc: &Value) -> Result<Regex, SpecError> {
    let drivers = table(table(doc, "spec")?, "drivers")?;
    let providers = list(drivers, "deny_display_providers")?;
    if providers.is_empty() {
        return Ok(GPU_PROVIDER_RE.clone());
    }
    let names: Vec<_> = providers
        .iter()
        .map(|name| regex::escape(&name.to_string()))
        .collect();
    Regex::new(&format!("(?i){}", names.join("|")))
        .map_err(|e| SpecError(format!("drivers.deny_display_providers: {e}")))
}

/// The key every TerminalServer.admx machine policy writes, below SOFTWARE.
pub const TS_POLICY_KEY: &str = r"Policies\Microsoft\Windows NT\Terminal Services";
/// Policy name, registry value name, enabledValue, disabledValue: Microsoft's schema (Policy CSP ADMX_TerminalServer
/// and RemoteDesktopServices, checked against the image's own ADMX), not MiOS data.
pub const TS_POLICIES: &[(&str, &str, i64, i64)] = &[
    ("TS_CLIENT_AUDIO", "fDisableCam", 0, 1),
    ("TS_CLIENT_AUDIO_CAPTURE", "fDisableAudioCapture", 0, 1),
    ("TS_CAMERA_REDIRECTION", "fDisableCameraRedir", 1, 0),
    ("TS_CLIENT_DRIVE_M", "fDisableCdm", 1, 0),
    ("TS_CLIENT_COM", "fDisableCcm", 1, 0),
    ("TS_CLIENT_CLIPBOARD", "fDisableClip", 1, 0),
    ("TS_CLIENT_LPT", "fDisableLPT", 1, 0),
    ("TS_CLIENT_PNP", "fDisablePNPRedir", 1, 0),
    ("TS_CLIENT_PRINTER", "fDisableCpm", 1, 0),
    ("TS_LOCATION_REDIRECTION", "fDisableLocationRedir", 1, 0),
    ("TS_SMART_CARD", "fEnableSmartCard", 0, 1),
    ("TS_TIME_ZONE", "fEnableTimeZoneRedirection", 1, 0),
    ("TS_UIA", "EnableUiaRedirection", 1, 0),
    ("TS_WEBAUTHN", "fDisableWebAuthn", 1, 0),
    (
        "TS_DISABLE_REMOTE_DESKTOP_WALLPAPER",
        "fNoRemoteDesktopWallpaper",
        1,
        0,
    ),
];

/// Takes a scope or a hive name.
pub fn is_ts_policy_key(scope: &str, path: &str) -> bool {
    scope.to_lowercase() == "software"
        && canon_item_path("software", path) == TS_POLICY_KEY.to_lowercase()
}

/// Why a Terminal Services policy write does not match Microsoft's table; None when it does. No policy is "".
pub fn ts_policy_problem(policy: &str, name: &str, value: &Value) -> Option<String> {
    if policy.is_empty() {
        return Some(format!(
            "{name} is written under {TS_POLICY_KEY} without naming its TerminalServer.admx policy"
        ));
    }
    let Some((_, want, on, off)) = TS_POLICIES.iter().find(|known| known.0 == policy) else {
        return Some(format!("{policy} is not a TerminalServer.admx policy MiOS knows (Microsoft's ADMX_TerminalServer table)"));
    };
    if want.to_lowercase() != name.to_lowercase() {
        return Some(format!("{policy} writes {want}, not {name}"));
    }
    let got = canon_value("dword", value);
    let known = got.as_int().is_some_and(|got| got == *on || got == *off);
    (!known).then(|| {
        let got = got.repr();
        format!(
            "{policy} {want}={got}: the policy's values are {on} (Enabled) and {off} (Disabled)"
        )
    })
}

/// Finding id, scope, lower-case value name and the denied number; None denies any scope or any value.
const DENY_REG: &[(&str, Option<&str>, &str, Option<i64>)] = &[
    ("deny.TaskbarAl=0", Some("user"), "taskbaral", Some(0)),
    (
        "deny.SearchboxTaskbarMode=1",
        Some("user"),
        "searchboxtaskbarmode",
        Some(1),
    ),
    (
        "deny.Start_ShowDownloads=1",
        Some("user"),
        "start_showdownloads",
        Some(1),
    ),
    (
        "deny.Start_ShowDocuments=1",
        Some("user"),
        "start_showdocuments",
        Some(1),
    ),
    ("deny.LockedStartLayout", None, "lockedstartlayout", None),
    ("deny.LockedStartLayout", None, "startlayoutfile", None),
];

/// A constant pattern. One that does not compile stops the gate: skipping it would pass what it denies.
fn pattern(text: &str) -> Regex {
    Regex::new(&format!("(?i){text}")).unwrap_or_else(|e| panic!("{text}: {e}"))
}

const PNPUTIL_NV: &str = "deny.pnputil-nvidia-inf";
const GPU_SCRIPT: &str = "deny.gpu-driver-script";
const GPU_INF: &str = r"nv[a-z0-9_]*|iigd[a-z0-9_]*|igdlh[a-z0-9_]*|igdumd[a-z0-9_]*|cui_dch|amdkmdag|atiilhag|atiumd[a-z0-9_]*|u0\d{6}|c0\d{6}";
/// Legacy literals in any pipeline input. The last one is any driver-install command that names a GPU vendor's
/// display INF or driver directory: only the post-setup step installs one, from the vendor's own installer. Where a
/// switch or INF name must not continue a word, the character before it is matched too; one always precedes it.
static DENY_TEXT: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
    let script = [
        r"(?:\bpnputil(?:\.exe)?\b[^\r\n;|&]*?(?:/add-driver\b|/install\b|[^\w\r\n;|&-]-[ai]\b)",
        r"|\bdism(?:\.exe)?\b[^\r\n;|&]*?/add-driver\b|\bAdd-WindowsDriver\b",
        r"|\bdevcon(?:\.exe)?\b[^\r\n;|&]*?\b(?:install|update|dp_add)\b)",
        r"[^\r\n;|&]*?(?:[^\w.\r\n;|&-](?:",
        GPU_INF,
        r#")\.inf\b|[\\/](?:nvidia|geforce|amd|radeon|ati|intel)(?:[\\/'"\s_-]|$))"#,
    ];
    vec![
        (
            "deny.LockedStartLayout",
            pattern(
                r"LockedStartLayout|<LayoutModificationTemplate\b|StartLayoutFile|LayoutModification\.xml",
            ),
        ),
        ("deny.stable-virtio", pattern("stable-virtio")), // pin-gate:allow (deny-list pattern)
        (
            "deny.ForceUnsigned",
            pattern(r"-ForceUnsigned\b|/ForceUnsigned\b"),
        ),
        ("deny.static-wallpaper", pattern(r"mios-wallpaper\.jpg")),
        (
            PNPUTIL_NV,
            pattern(
                r"\bpnputil(?:\.exe)?\b[^\r\n;|&]*(?:/add-driver|-a\b)[^\r\n;|&]*\bnv[a-z0-9_]*\.inf\b",
            ),
        ),
        (GPU_SCRIPT, pattern(&script.concat())),
    ]
});
pub static GPU_PROVIDER_RE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"nvidia|advanced micro devices|\bamd\b|\bati\b|ati technologies|intel")
});
static GPU_INF_NAME_RE: LazyLock<Regex> = LazyLock::new(|| pattern(&format!("^(?:{GPU_INF})$")));

/// Known legacy or factory-default passwords, as sha256. One the SSOT selected is a warning; the same one hardcoded
/// in pipeline code, or rendered without being the SSOT's value, is a finding.
pub const WEAK_CREDENTIALS: &[&str] = &[
    "3d955d52d88ac9d439602476901fee36190493f1800917a10ce246f20a0b7dd0",
    "04f8996da763b7a969b1028ee3007569eaf3a635486ddab211d512c85b9df8fb",
    "5e884898da28047151d0e56f8dc6292773603d0d6aabbdd62a11ef721d1542d8",
    "8c6976e5b5410415bde908bd4dee15dfb167a9c873fc4bb8a81f6f2ab448a918",
    "4194d1706ed1f408d5e02d672777019f4d5385c766a8c6ca8acba3167d36a7b9",
    "057ba03d6c44104863dc7361fe4578965d1887360f90a0895882e58a6248fc86",
    "b03ddf3ca2e714a6548e7495e2a03f5e824eaac9837cd7f159c67b90fb4b7342",
];

pub fn reg_deny_hits(scope: &str, name: &str, kind: &str, value: &Value) -> Vec<&'static str> {
    let (name, value) = (name.to_lowercase(), canon_value(kind, value));
    DENY_REG
        .iter()
        .filter(|(_, only, denied, number)| {
            *denied == name
                && only.is_none_or(|only| only == scope)
                && number.is_none_or(|number| value == Value::Int(number))
        })
        .map(|rule| rule.0)
        .collect()
}

/// Every denied literal in `text` with its line. A line the pnputil rule names is not reported again as a GPU script.
pub fn text_deny_hits(text: &str) -> Vec<(&'static str, usize)> {
    let mut hits = Vec::new();
    for (id, denied) in DENY_TEXT.iter() {
        for found in denied.find_iter(text) {
            hits.push((*id, text[..found.start()].matches('\n').count() + 1));
        }
    }
    let named: Vec<_> = hits
        .iter()
        .filter(|hit| hit.0 == PNPUTIL_NV)
        .map(|hit| hit.1)
        .collect();
    hits.retain(|(id, line)| *id != GPU_SCRIPT || !named.contains(line));
    hits
}

fn strip_inf(name: &str) -> &str {
    let cut = name.len().saturating_sub(4);
    match name.get(cut..) {
        Some(end) if end.eq_ignore_ascii_case(".inf") => &name[..cut],
        _ => name,
    }
}

/// Whether an INF is a GPU vendor's display driver, by its class and provider or by its name. Its text, when given,
/// decides alone if it names another class.
pub fn gpu_inf_is_vendor_display(name: &str, inf: Option<&str>, providers: &Regex) -> bool {
    let base = strip_inf(basename(name));
    let staged = base.to_ascii_lowercase().find(".inf_");
    let base = staged.map_or(base, |at| &base[..at]);
    if let Some(inf) = inf {
        let (version, strings) = (inf_section(inf, "version"), inf_section(inf, "strings"));
        let resolved = |key: &str| {
            let raw = version.get(key).map_or("", String::as_str);
            // A quoted value keeps the blanks inside its quotes, and they do not stop its token from resolving.
            let token = raw.trim().strip_prefix('%');
            let token = token.and_then(|t| t.strip_suffix('%'));
            let named = token
                .filter(|token| !token.is_empty())
                .and_then(|token| strings.get(&token.to_lowercase()));
            named.map_or(raw, String::as_str).to_owned()
        };
        let class = resolved("class").to_lowercase();
        if class == "display" && providers.is_match(&resolved("provider")) {
            return true;
        }
        if !class.is_empty() && class != "display" {
            return false;
        }
    }
    GPU_INF_NAME_RE.is_match(base)
}

/// The `key = value` lines of an INF section, keys in lower case; a later line wins.
fn inf_section(text: &str, section: &str) -> HashMap<String, String> {
    let mut rows = HashMap::new();
    let mut inside = false;
    for line in text.split([
        '\n', '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}',
        '\u{2029}',
    ]) {
        let line = line.split(';').next().unwrap_or_default().trim();
        let header = line.strip_prefix('[').and_then(|l| l.strip_suffix(']'));
        if let Some(name) = header.filter(|name| !name.is_empty()) {
            inside = name.trim().to_lowercase() == section;
        } else if let Some((key, value)) = line.split_once('=').filter(|_| inside) {
            let value = value.trim().trim_matches('"');
            rows.insert(key.trim().to_lowercase(), value.to_owned());
        }
    }
    rows
}

fn has_weak_password(item: &Value) -> bool {
    let hash = item["password_sha256"].to_string().to_lowercase();
    item["kind"].text() == "user" && WEAK_CREDENTIALS.contains(&hash.as_str())
}

/// The spec itself must not carry a legacy value, a GPU vendor driver or a known default password.
pub fn spec_deny_findings(items: &[Value]) -> Vec<Finding> {
    let mut found = Vec::new();
    for item in items {
        let id = &item["id"];
        let mut add = |rule: &str, what: String| {
            found.push(Finding::new(
                rule,
                format!("spec item {id}{what}"),
                "xbox-spec",
            ));
        };
        match item["kind"].text() {
            "reg" => {
                let kind = item["type"].to_string();
                let (scope, name) = (item["scope"].text(), item["name"].to_string());
                for rule in reg_deny_hits(scope, &name, &kind, &item["value"]) {
                    add(&format!("spec-{rule}"), " sets the legacy value".into());
                }
            }
            "driver" => {
                let inf = item["inf"].to_string();
                if gpu_inf_is_vendor_display(&inf, None, &GPU_PROVIDER_RE) {
                    let what = " bakes a GPU vendor display driver";
                    add("spec.gpu-driver", what.into());
                }
            }
            _ if has_weak_password(item) => {
                let what = ": password equals known default";
                add("deny.known-default-password", what.into());
            }
            _ => {}
        }
    }
    found
}

/// Warnings, never findings: the operator owns the SSOT's password, but is told it is a known default.
pub fn spec_credential_warnings(items: &[Value]) -> Vec<Finding> {
    let weak = items.iter().filter(|item| has_weak_password(item));
    weak.map(|item| {
        let detail = format!("spec item {}: the SSOT-selected password is a known default; set a stronger one in the SSOT", item["id"]);
        Finding::new("warn.weak-credential", detail, "xbox-spec")
    })
    .collect()
}

/// `spec_items.py SPEC` lists the kind and id of every item.
fn main(args: &[String]) -> i32 {
    let Some(path) = args.first() else {
        eprintln!("usage: spec_items.py xbox-spec.json");
        return 2;
    };
    quiet_pipe();
    match load_spec(path).and_then(|spec| Ok(items_from_spec(&spec, None)?)) {
        Ok(items) => {
            for item in items {
                println!("{:12} {}", item["kind"].text(), item["id"]);
            }
            0
        }
        Err(e) => {
            eprintln!("spec_items.py: {e}");
            1
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::xbox::{
        observe::parse_admx,
        testing::{self, at_mut, fixture_spec as fixture},
    };
    use std::collections::BTreeSet;

    /// What the operator's Windows App redirections need: settings.rdp key, policy, value name, value.
    pub(in crate::xbox) const RDP: &[(&str, &str, &str, i64)] = &[
        ("allow_audio_playback", "TS_CLIENT_AUDIO", "fDisableCam", 0),
        (
            "allow_microphone",
            "TS_CLIENT_AUDIO_CAPTURE",
            "fDisableAudioCapture",
            0,
        ),
        (
            "allow_camera",
            "TS_CAMERA_REDIRECTION",
            "fDisableCameraRedir",
            0,
        ),
        ("allow_drives", "TS_CLIENT_DRIVE_M", "fDisableCdm", 0),
        ("allow_com_ports", "TS_CLIENT_COM", "fDisableCcm", 0),
        ("allow_clipboard", "TS_CLIENT_CLIPBOARD", "fDisableClip", 0),
        (
            "allow_location",
            "TS_LOCATION_REDIRECTION",
            "fDisableLocationRedir",
            0,
        ),
        (
            "allow_time_zone",
            "TS_TIME_ZONE",
            "fEnableTimeZoneRedirection",
            1,
        ),
    ];
    /// Commands that install a GPU vendor's display driver, and the rule that names each.
    pub(in crate::xbox) const GPU_INSTALLS: &[(&str, &str)] = &[
        (
            r"dism /online /add-driver /driver:C:\drv\nvidia\nv_dispi.inf",
            GPU_SCRIPT,
        ),
        (
            r"Add-WindowsDriver -Online -Driver 'C:\drv\nv_dispi.inf'",
            GPU_SCRIPT,
        ),
        (r#"pnputil /add-driver "C:\amd\u0401095.inf""#, GPU_SCRIPT),
        (r"pnputil /add-driver C:\intel\iigd_dch.inf", GPU_SCRIPT),
        (
            r"dism /image:C:\mnt /add-driver /driver:C:\Drivers\NVIDIA /recurse",
            GPU_SCRIPT,
        ),
        (r"devcon install C:\x\amdkmdag.inf PCI\VEN_1002", GPU_SCRIPT),
        (
            r#"pnputil.exe /add-driver "C:\nvidia\nv_dispi.inf" /install"#,
            PNPUTIL_NV,
        ),
    ];
    /// Commands that install the virtio drivers, or whatever a variable names.
    pub(in crate::xbox) const DRIVER_INSTALLS: &[&str] = &[
        r"pnputil.exe /add-driver C:\drivers\viostor.inf /install",
        "Add-WindowsDriver -Path $mount -Driver $DriversDir -Recurse | Out-Null",
        r"$o = & (Join-Path $env:SystemRoot 'System32\pnputil.exe') /add-driver (Join-Path $Drv '*.inf') /subdirs /install",
    ];

    #[test]
    fn a_rendered_spec_becomes_items_without_its_passwords() {
        let doc = fixture();
        let items = items_from_spec(&doc, None).unwrap();
        let find = |id: &str| items.iter().find(|item| item["id"].text() == id).unwrap();
        assert_eq!(
            find("debloat.services.DiagTrack").repr(),
            r"{'id': 'debloat.services.DiagTrack', 'kind': 'reg', 'scope': 'system', 'path': 'CurrentControlSet\\Services\\DiagTrack', 'name': 'Start', 'type': 'dword', 'value': 4}"
        );
        let password = doc.at("users.desktop.password").unwrap().text();
        let listed = Value::List(items.clone()).repr();
        assert!(!listed.contains(password));
        assert_eq!(
            find("users.desktop")["password_sha256"].text(),
            sha256_bytes(password.as_bytes())
        );
        assert_eq!(spec_deny_findings(&items), []);
        let kinds: BTreeSet<_> = items.iter().map(|item| item["kind"].text()).collect();
        for kind in [
            "reg",
            "feature",
            "capability",
            "driver",
            "guest_tool",
            "component",
            "build_family",
            "user",
            "rid500",
            "computer_name",
            "appx",
            "gpu_step",
        ] {
            assert!(kinds.contains(kind), "{kind}");
        }
        find("reg.preferences.taskbar_align");
        find("reg.preferences.search_box_mode");
        let fse = "reg.xbox.feature_overrides.xbox_fse_";
        assert!(items.iter().any(|item| item["id"].text().starts_with(fse)));

        // What a setting of the user can turn on is refused in the items too.
        let judge = |change: &dyn Fn(&mut Value)| {
            let mut doc = doc.clone();
            change(&mut doc);
            let items = items_from_spec(&doc, None).unwrap();
            let found = [spec_deny_findings(&items), spec_credential_warnings(&items)].concat();
            found
                .into_iter()
                .map(|finding| finding.id)
                .collect::<Vec<_>>()
        };
        let left = |doc: &mut Value| {
            let Value::List(rows) = at_mut(doc, "registry") else {
                panic!()
            };
            let row = rows
                .iter_mut()
                .find(|row| row["owner"].text() == "preferences.taskbar_align");
            set(row.unwrap(), "data", 0);
        };
        assert_eq!(judge(&left), ["spec-deny.TaskbarAl=0"]);
        let nvidia = |doc: &mut Value| {
            let Value::List(infs) = at_mut(doc, "spec.drivers.virtio_win.inf") else {
                panic!()
            };
            infs.push("nvlddmkm".into());
        };
        assert_eq!(judge(&nvidia), ["spec.gpu-driver"]);
        let known = |doc: &mut Value| testing::set(doc, "users.desktop.password", "mios");
        assert_eq!(
            judge(&known),
            ["deny.known-default-password", "warn.weak-credential"]
        );
    }

    #[test]
    fn an_unusable_spec_is_refused() {
        let why = |spec: Value| items_from_spec(&spec, None).unwrap_err().0;
        let mut doc = fixture();
        set(
            doc.as_dict_mut().unwrap().get_mut("users").unwrap(),
            "admin",
            dict! {"password" => " "},
        );
        assert_eq!(why(doc), "users.admin.password: empty credential");
        let one = |item: Value| dict! {"items" => vec![item.clone(), item]};
        assert_eq!(
            why(one(dict! {"id" => "a", "kind" => "nope"})),
            "bad item (id='a', kind='nope')"
        );
        assert_eq!(
            why(one(dict! {"id" => "a", "kind" => "driver"})),
            "a: missing inf"
        );
        assert_eq!(
            why(one(dict! {"id" => "a", "kind" => "driver", "inf" => "x"})),
            "duplicate item id a"
        );
        let empty = dict! {"id" => "u", "kind" => "user", "name" => "n", "password_sha256" => sha256_bytes(b"")};
        assert_eq!(why(one(empty)), "u: empty or malformed credential hash");
        assert!(why(Value::dict()).starts_with("not an xbox-spec.json"));
        let file = std::env::temp_dir().join(format!("mios-items-{}.toml", std::process::id()));
        std::fs::write(&file, "a = 1\npassword = \"hunter2\n").unwrap();
        let why = load_spec(file.to_str().unwrap()).unwrap_err().to_string();
        std::fs::remove_file(&file).unwrap();
        assert!(why.contains("line 2") && !why.contains("hunter2"), "{why}");
    }

    #[test]
    fn registry_paths_and_values_compare_across_spellings() {
        for (path, want) in [
            (r"HKCU:\Software\X", Some(("user", r"software\x"))),
            (
                r"registry::HKEY_USERS\S-1-5\Software",
                Some(("user", "software")),
            ),
            (
                r"HKLM\SYSTEM\ControlSet001\Services",
                Some(("system", r"currentcontrolset\services")),
            ),
            (r"HKLM\MiOS_SW\Policies", Some(("software", "policies"))),
            (r"HKLM\DefUser/Software", Some(("user", "software"))),
            (r"HKLM\other\thing", None),
        ] {
            let want = want.map(|(scope, below)| (scope, below.to_owned()));
            assert_eq!(canon_reg_path(path), want, "{path}");
        }
        assert_eq!(canon_value("REG_DWORD", &"0x10".into()), Value::Int(16));
        assert_eq!(
            canon_value("qword", &"0xFFFFFFFFFFFFFFFF".into()),
            canon_value("qword", &"18446744073709551615".into())
        );
        let item = dict! {"type" => "sz", "value" => "1", "kv_field" => "Vrr"};
        assert!(value_equal(&item, &"a=0;VRR= 1;".into()));
        assert!(!value_equal(&item, &"a=1;".into()));
        assert_eq!(
            ts_policy_problem("TS_CLIENT_CLIPBOARD", "fdisableclip", &1.into()),
            None
        );
        assert_eq!(
            ts_policy_problem("TS_CLIENT_CLIPBOARD", "fDisableCam", &1.into()).unwrap(),
            "TS_CLIENT_CLIPBOARD writes fDisableClip, not fDisableCam"
        );
    }

    #[test]
    fn legacy_literals_and_vendor_drivers_are_denied() {
        let hits = |text: &str| text_deny_hits(text);
        assert_eq!(
            hits("x\npnputil /add-driver nv_dispi.inf"),
            [(PNPUTIL_NV, 2)]
        );
        assert_eq!(
            hits("pnputil -i D:\\amd\\u0123456.inf\n"),
            [(GPU_SCRIPT, 1)]
        );
        assert_eq!(
            hits("Add-WindowsDriver -Driver C:\\intel"),
            [(GPU_SCRIPT, 1)]
        );
        assert_eq!(
            hits("pnputil -install my-nv.inf; dism /add-driver viostor.inf | nv.inf"),
            []
        );
        for (line, rule) in GPU_INSTALLS {
            assert_eq!(hits(line), [(*rule, 1)], "{line}");
        }
        for line in DRIVER_INSTALLS {
            assert_eq!(hits(line), [], "{line}");
        }
        for (text, rule) in [
            ("<layoutmodificationtemplate x>", "deny.LockedStartLayout"),
            ("STABLE-virtio", "deny.stable-virtio"),
            ("a /forceunsigned", "deny.ForceUnsigned"),
            ("Mios-Wallpaper.jpg", "deny.static-wallpaper"),
            ("devcon update x cui_dch.inf", GPU_SCRIPT),
        ] {
            assert_eq!(hits(text), [(rule, 1)], "{text}");
        }
        for (name, bad) in [
            ("TaskbarAl", 0),
            ("SearchboxTaskbarMode", 1),
            ("Start_ShowDownloads", 1),
            ("Start_ShowDocuments", 1),
        ] {
            let denied = |scope, value: i64| reg_deny_hits(scope, name, "dword", &value.into());
            assert_eq!(denied("user", bad), [format!("deny.{name}={bad}")]);
            assert!(denied("user", 1 - bad).is_empty() && denied("software", bad).is_empty());
        }
        assert_eq!(
            reg_deny_hits("software", "StartLayoutFile", "sz", &"".into()),
            ["deny.LockedStartLayout"]
        );
        let inf = "[Version]\r\nClass=Display ; c\r\nProvider=%P%\r\n[Strings]\r\nP=\"NVIDIA\"";
        let vendor = |name: &str, inf| gpu_inf_is_vendor_display(name, inf, &GPU_PROVIDER_RE);
        assert!(vendor("other.inf", Some(inf)) && vendor("a/NVlddmkm.INF", None));
        assert!(!vendor("nvraid.inf", Some("[version]\nclass=SCSIAdapter")));
        let quoted = inf.replace("%P%", "\" %p% \"");
        assert!(vendor("other.inf", Some(&quoted)));
        let odd = "[Version]\nClass=%%\n[Strings]\n=Display";
        assert!(!vendor("nv.inf", Some(odd)));
        let ours = dict! {"spec" => dict! {"drivers" => dict! {"deny_display_providers" => vec!["Foo (R)"]}}};
        let ours = spec_policy(&ours).unwrap();
        assert!(ours.is_match("foo (r) gmbh") && !ours.is_match("nvidia"));
        let items = [
            dict! {"id" => "a", "kind" => "reg", "scope" => "user", "name" => "TaskbarAl", "type" => "dword", "value" => 0},
            dict! {"id" => "u", "kind" => "user", "password_sha256" => WEAK_CREDENTIALS[0]},
        ];
        let found = spec_deny_findings(&items);
        assert_eq!(
            found[0].to_string(),
            "spec-deny.TaskbarAl=0: spec item a sets the legacy value [xbox-spec]"
        );
        assert_eq!(found[1].id, "deny.known-default-password");
        assert_eq!(spec_credential_warnings(&items).len(), 1);
    }

    #[test]
    fn no_shipped_script_installs_a_gpu_driver() {
        let mut dirs = vec![testing::repo().join("usr/share/mios/windows")];
        let mut seen = 0;
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "ps1" || e == "cmd") {
                    let hits = text_deny_hits(&std::fs::read_to_string(&path).unwrap());
                    let gpu = |hit: &&(&str, usize)| [GPU_SCRIPT, PNPUTIL_NV].contains(&hit.0);
                    assert_eq!(hits.iter().find(gpu), None, "{}", path.display());
                    seen += 1;
                }
            }
        }
        assert!(seen > 5);
    }

    /// MIOS_XBOX_TS_ADMX names a real TerminalServer.admx to compare the table with.
    #[test]
    fn the_settings_write_the_policies_of_microsofts_template() {
        let mut table: Vec<_> = TS_POLICIES
            .iter()
            .map(|(policy, name, on, off)| format!("{policy} {name} {on} {off}\n"))
            .collect();
        table.sort();
        // The TerminalServer.admx of build 29683, written the same way.
        assert_eq!(
            sha256_bytes(table.concat().as_bytes()),
            "0410ba9f97c351eed863bc67686e461433d83b480d491affbf99747eb9f0466a"
        );
        if let Some(path) = std::env::var_os("MIOS_XBOX_TS_ADMX") {
            let real = parse_admx(&std::fs::read_to_string(path).unwrap()).unwrap();
            for (policy, name, on, off) in TS_POLICIES {
                let got = &real[*policy];
                let values = (got.enabled, got.disabled);
                assert_eq!((&*got.value, values), (*name, (Some(*on), Some(*off))));
                let key = format!(r"software\{TS_POLICY_KEY}");
                assert!(got.key.eq_ignore_ascii_case(&key), "{policy}");
            }
        }

        let (_, doc) = testing::live();
        let rows = doc["registry"].rows();
        for (key, policy, name, value) in RDP {
            let owner = format!("settings.rdp.{key}");
            let row = rows.iter().find(|row| row["owner"].text() == owner);
            assert_eq!(
                *row.unwrap(),
                dict! {"owner" => owner, "hive" => "SOFTWARE", "key" => TS_POLICY_KEY, "name" => *name,
                "type" => "REG_DWORD", "data" => *value, "policy" => *policy}
            );
        }
        for row in rows {
            if is_ts_policy_key(row["hive"].text(), row["key"].text()) {
                assert!(row["policy"].truthy(), "{}", row.repr());
                assert_ne!(row["name"].text(), "fDisableLocation");
            }
        }
        let items = items_from_spec(&doc, None).unwrap();
        let location = items
            .iter()
            .find(|item| item["id"].text() == "reg.settings.rdp.allow_location");
        assert_eq!(
            location.unwrap()["policy"].text(),
            "TS_LOCATION_REDIRECTION"
        );
    }

    #[test]
    fn every_app_the_settings_name_is_an_item() {
        let (_, doc) = testing::live();
        let items = items_from_spec(&doc, Some(&testing::repo())).unwrap();
        let find = |id: &str| items.iter().find(|item| item["id"].text() == id);
        let inbox = items.iter().filter(|item| item["inbox"].truthy());
        let inbox: Vec<_> = inbox.map(|item| item["pfn"].clone()).collect();
        assert_eq!(inbox, doc["spec"]["source"]["apps"].rows());
        let ph = &doc["portal_home"];
        assert_eq!(
            find("source.apps.Microsoft.Xbox.TCUI_8wekyb3d8bbwe").unwrap().repr(),
            "{'id': 'source.apps.Microsoft.Xbox.TCUI_8wekyb3d8bbwe', 'kind': 'appx', 'name': 'Microsoft.Xbox.TCUI', 'pfn': 'Microsoft.Xbox.TCUI_8wekyb3d8bbwe', 'present': True, 'inbox': True}"
        );
        assert!(find("store_hydrate.Microsoft.GamingServices").is_some());
        assert_eq!(
            find("portal_home.package").unwrap().repr(),
            format!("{{'id': 'portal_home.package', 'kind': 'appx', 'name': 'MiOS.PortalHome', 'pfn': '{}', 'present': True}}", ph["family"])
        );
        let launcher = find("portal_home.launcher_source").unwrap();
        let source = testing::repo().join(ph["launcher_source"].text());
        assert_eq!(
            launcher["path"].text(),
            "Program Files/MiOS/PortalHome/mios-portal-home.cs"
        );
        assert_eq!(
            launcher["sha256"].text(),
            sha256_bytes(&std::fs::read(source).unwrap())
        );
        // The script the GPU step reads its settings with, and the spec it reads them from.
        let gpu = find("gpu.post_setup").unwrap();
        assert_eq!(gpu["spec_path"].text(), "ProgramData/MiOS/xbox-spec.json");
        assert_eq!(gpu["mode"].text(), "detect");
        assert_eq!(gpu["script"], doc["spec"]["drivers"]["gpu_step"]);
        let desktop = find("users.desktop").unwrap();
        assert!(desktop["autologon"].truthy());
        let mut groups = desktop["groups"].rows().iter();
        assert!(!groups.any(|group| group.text().eq_ignore_ascii_case("administrators")));
    }
}
