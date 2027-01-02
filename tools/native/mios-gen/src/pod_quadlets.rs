// AI-hint: Generates systemd Quadlet files (.pod, .container, .network, .volume, .image) from mios.toml SSOT (WS-7 pods-as-SSOT).
// AI-doc: usr/share/doc/mios/manual/tools.md

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub struct PodQuadletResult {
    pub active_units: usize,
    pub wrote: usize,
    pub out_dir: PathBuf,
    pub listed_files: Vec<String>,
    pub written_files: Vec<PathBuf>,
    pub removed_files: Vec<PathBuf>,
}

pub fn shlex_split(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;

    for c in s.chars() {
        if escape {
            cur.push(c);
            escape = false;
        } else if c == '\\' && !in_single {
            escape = true;
        } else if c == '\'' && !in_double {
            in_single = !in_single;
        } else if c == '"' && !in_single {
            in_double = !in_double;
        } else if c.is_whitespace() && !in_single && !in_double {
            if !cur.is_empty() {
                words.push(cur);
                cur = String::new();
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

pub fn load_placeholders(doc: &toml::Value) -> BTreeSet<String> {
    let mut phs = BTreeSet::new();
    phs.insert("FEDORA_VERSION".to_string());
    phs.insert("MIOS_VERSION".to_string());
    if let Some(gen_tbl) = doc.get("generator").and_then(|v| v.as_table()) {
        if let Some(toml::Value::Array(arr)) = gen_tbl.get("placeholders") {
            for item in arr {
                if let Some(s) = item.as_str() {
                    phs.insert(s.to_string());
                }
            }
        }
    }
    phs
}

pub fn load_sidecars(doc: &toml::Value) -> BTreeMap<String, String> {
    let mut sidecars = BTreeMap::new();
    if let Some(img_tbl) = doc.get("image").and_then(|v| v.as_table()) {
        if let Some(sc_tbl) = img_tbl.get("sidecars").and_then(|v| v.as_table()) {
            for (k, v) in sc_tbl {
                if let Some(s) = v.as_str() {
                    sidecars.insert(k.clone(), s.to_string());
                }
            }
        }
    }
    sidecars
}

pub fn load_ports(doc: &toml::Value) -> BTreeMap<String, toml::Value> {
    doc.get("ports")
        .and_then(|v| v.as_table())
        .map(|t| t.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

pub fn load_enabled_quadlets(doc: &toml::Value) -> BTreeMap<String, bool> {
    mios_resolver::quadlets::enabled_map(doc)
}

fn apply_selkies_settings(
    containers: &mut toml::map::Map<String, toml::Value>,
    doc: &toml::Value,
) -> Result<(), String> {
    let Some(selkies) = doc
        .get("remote")
        .and_then(|v| v.get("selkies"))
        .and_then(toml::Value::as_table)
    else {
        return Ok(());
    };
    let mode = selkies
        .get("mode")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| "[remote.selkies].mode must be a string".to_string())?;
    let unit_name = selkies
        .get("unit")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| "[remote.selkies].unit must be a string".to_string())?;
    let container_name = unit_name
        .strip_suffix(".service")
        .ok_or_else(|| "[remote.selkies].unit must end in .service".to_string())?;
    if container_name.is_empty() {
        return Err("[remote.selkies].unit must name a Quadlet container".to_string());
    }
    let spec = containers.get_mut(container_name).ok_or_else(|| {
        format!("[remote.selkies].unit {unit_name:?} has no [containers.{container_name}]")
    })?;
    {
        let unit = spec
            .get_mut("Unit")
            .and_then(toml::Value::as_table_mut)
            .ok_or_else(|| format!("[containers.{container_name}.Unit] is missing"))?;
        match mode {
            "auto" => {
                let gpu_device = selkies
                    .get("gpu_device")
                    .and_then(toml::Value::as_str)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        "[remote.selkies].gpu_device is required for mode=auto".to_string()
                    })?;
                unit.insert(
                    "ConditionPathExists".to_string(),
                    toml::Value::String(gpu_device.to_string()),
                );
            }
            "always" => {
                unit.remove("ConditionPathExists");
            }
            "off" => {}
            other => return Err(format!("[remote.selkies].mode is invalid: {other:?}")),
        }
    }

    let container = spec
        .get_mut("Container")
        .and_then(toml::Value::as_table_mut)
        .ok_or_else(|| format!("[containers.{container_name}.Container] is missing"))?;
    let image = selkies
        .get("image")
        .and_then(toml::Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "[remote.selkies].image is required".to_string())?;
    let encoder = selkies
        .get("encoder")
        .and_then(toml::Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "[remote.selkies].encoder is required".to_string())?;
    let port = selkies
        .get("port")
        .and_then(toml::Value::as_integer)
        .and_then(|value| u16::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| "[remote.selkies].port must be in 1..=65535".to_string())?;
    container.insert("Image".to_string(), toml::Value::String(image.to_string()));
    container.insert(
        "PublishPort".to_string(),
        toml::Value::String(format!("127.0.0.1:{port}:8080")),
    );
    let environment = container
        .get_mut("Environment")
        .and_then(toml::Value::as_array_mut)
        .ok_or_else(|| format!("[containers.{container_name}.Container].Environment is missing"))?;
    environment.retain(|value| {
        !value
            .as_str()
            .is_some_and(|entry| entry.starts_with("SELKIES_ENCODER="))
    });
    environment.push(toml::Value::String(format!("SELKIES_ENCODER={encoder}")));
    Ok(())
}

pub fn load_user_scope(doc: &toml::Value) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    if let Some(q_tbl) = doc.get("quadlets").and_then(|v| v.as_table()) {
        if let Some(scope_tbl) = q_tbl.get("scope").and_then(|v| v.as_table()) {
            if let Some(toml::Value::Array(arr)) = scope_tbl.get("user") {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        set.insert(s.to_string());
                    }
                }
            }
        }
    }
    set
}

pub fn load_privileged_root(doc: &toml::Value) -> BTreeSet<String> {
    let mut allowed = BTreeSet::new();
    if let Some(sec_tbl) = doc.get("security").and_then(|v| v.as_table()) {
        if let Some(priv_tbl) = sec_tbl
            .get("privileged_quadlets")
            .and_then(|v| v.as_table())
        {
            if let Some(toml::Value::Array(arr)) = priv_tbl.get("root") {
                for item in arr {
                    let raw = match item {
                        toml::Value::String(s) => s.as_str(),
                        _ => continue,
                    };
                    let cleaned = raw.split('#').next().unwrap_or("").trim();
                    if !cleaned.is_empty() {
                        allowed.insert(cleaned.to_string());
                        if let Some(rest) = cleaned.strip_suffix(".container") {
                            allowed.insert(rest.to_string());
                        }
                    }
                }
            }
        }
    }
    allowed
}

pub fn load_grandfathered_credentials(doc: &toml::Value) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    if let Some(sec_tbl) = doc.get("security").and_then(|v| v.as_table()) {
        if let Some(cred_tbl) = sec_tbl
            .get("credential_literals")
            .and_then(|v| v.as_table())
        {
            if let Some(toml::Value::Array(arr)) = cred_tbl.get("grandfathered") {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            set.insert(trimmed.to_string());
                        }
                    }
                }
            }
        }
    }
    set
}

pub fn load_secret_keys(doc: &toml::Value) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    if let Some(sec_tbl) = doc.get("security").and_then(|v| v.as_table()) {
        if let Some(sk_tbl) = sec_tbl.get("secret_keys").and_then(|v| v.as_table()) {
            if let Some(toml::Value::Array(arr)) = sk_tbl.get("keys") {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            set.insert(trimmed.to_string());
                        }
                    }
                }
            }
        }
    }
    set
}

pub fn sidecar_image<'a>(
    var_name: &str,
    sidecars: &'a BTreeMap<String, String>,
) -> Option<&'a str> {
    if let Some(rest) = var_name.strip_prefix("MIOS_") {
        if let Some(base) = rest.strip_suffix("_IMAGE") {
            let key = base.to_lowercase();
            if let Some(val) = sidecars.get(&key) {
                if !val.is_empty() {
                    return Some(val.as_str());
                }
            }
        }
    }
    None
}

pub fn ssot_expand(text: &str, ssot_exports: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    let mut i = 0;
    while let Some(start) = text[i..].find("${") {
        let abs_start = i + start;
        let mut depth = 0;
        let mut j = abs_start;
        let bytes = text.as_bytes();
        while j < bytes.len() {
            if text[j..].starts_with("${") {
                depth += 1;
                j += 2;
                continue;
            }
            if bytes[j] == b'}' {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            j += 1;
        }
        out.push_str(&text[i..abs_start]);
        if depth != 0 {
            out.push_str("${");
            i = abs_start + 2;
            continue;
        }
        let inner = &text[abs_start + 2..j];
        let (name, default) = match inner.find(":-") {
            Some(idx) => (&inner[..idx], Some(&inner[idx + 2..])),
            None => (inner, None),
        };
        if let Some(val) = ssot_exports.get(name) {
            out.push_str(val);
        } else if let Some(def) = default {
            out.push_str(&ssot_expand(def, ssot_exports));
        } else {
            out.push_str(&format!("${{{inner}}}"));
        }
        i = j + 1;
    }
    out.push_str(&text[i..]);
    out
}

pub fn alias_for_var(name: &str) -> Vec<String> {
    let mut aliases = Vec::new();
    // Family 2: MIOS_SERVICES_<NAME>_UID <-> MIOS_<NAME>_UID
    // and MIOS_SERVICES_<NAME>_GID <-> MIOS_<NAME>_GID
    // and MIOS_SERVICES_<NAME>_USER <-> MIOS_<NAME>_USER
    if let Some(rest) = name.strip_prefix("MIOS_SERVICES_") {
        if rest.ends_with("_UID") || rest.ends_with("_GID") || rest.ends_with("_USER") {
            aliases.push(format!("MIOS_{rest}"));
        }
    } else if let Some(rest) = name.strip_prefix("MIOS_") {
        if rest.ends_with("_UID") || rest.ends_with("_GID") || rest.ends_with("_USER") {
            aliases.push(format!("MIOS_SERVICES_{rest}"));
        }
    }
    // Family 3: MIOS_PGVECTOR_PASS <-> MIOS_PG_PASS
    if name == "MIOS_PGVECTOR_PASS" {
        aliases.push("MIOS_PG_PASS".to_string());
    } else if name == "MIOS_PG_PASS" {
        aliases.push("MIOS_PGVECTOR_PASS".to_string());
    }
    aliases
}

pub fn resolve_one(
    inner: &str,
    placeholders: &BTreeSet<String>,
    ssot_exports: &BTreeMap<String, String>,
    sidecars: &BTreeMap<String, String>,
) -> Result<String, String> {
    let (name, sep, default) = match inner.find(":-") {
        Some(idx) => (&inner[..idx], true, &inner[idx + 2..]),
        None => (inner, false, ""),
    };
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Ok(format!("${{{inner}}}"));
    }
    // Ports keep the placeholder so 34-render-quadlets bakes the layered SSOT
    // value; the fallback is the resolved SSOT value, never a stale template
    // default or an ambient login-shell export. The singular prefix is a
    // legacy alias and is emitted under its canonical name.
    // A port named in [generator].placeholders stays the reference exactly as the
    // template writes it (mios-sunshine.container); 34-render-quadlets.sh bakes it.
    if (name.starts_with("MIOS_PORTS_") || name.starts_with("MIOS_PORT_"))
        && placeholders.contains(name)
    {
        return Ok(format!("${{{inner}}}"));
    }
    if name.starts_with("MIOS_PORTS_") || name.starts_with("MIOS_PORT_") {
        let canonical = name
            .strip_prefix("MIOS_PORT_")
            .map(|key| format!("MIOS_PORTS_{key}"))
            .unwrap_or_else(|| name.to_string());
        let value = ssot_exports
            .get(&canonical)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                format!("Quadlet port {name} is absent from the resolved [ports] SSOT")
            })?;
        let port = value
            .parse::<u16>()
            .ok()
            .filter(|port| *port > 0)
            .ok_or_else(|| format!("Quadlet port {name} is not an integer in 1..=65535"))?;
        return Ok(format!("${{{canonical}:-{port}}}"));
    }
    if placeholders.contains(name) {
        let def_expanded = if sep {
            format!(
                ":-{}",
                expand_str(default, placeholders, ssot_exports, sidecars)?
            )
        } else {
            String::new()
        };
        return Ok(format!("${{{name}{def_expanded}}}"));
    }

    // 1. Environment variable lookup with alias resolution (for planted overrides)
    if let Ok(env_val) = std::env::var(name) {
        if !env_val.is_empty() {
            return Ok(env_val);
        }
    }
    for alias in alias_for_var(name) {
        if let Ok(env_val) = std::env::var(&alias) {
            if !env_val.is_empty() {
                return Ok(env_val);
            }
        }
    }

    let ssot = ssot_exports.get(name).cloned().unwrap_or_default();
    if !ssot.is_empty()
        && sep
        && (default.contains("${MIOS_PORTS_") || default.contains("${MIOS_PORT_"))
    {
        // Both sides fully expanded: an SSOT value may itself reference another
        // key (cdp_url = "http://127.0.0.1:${MIOS_PORTS_CHROME_CDP}").
        let expanded_default = ssot_expand(default, ssot_exports);
        if expanded_default != ssot_expand(&ssot, ssot_exports) {
            return Err(format!(
                "{name}: SSOT {ssot:?} != template {default:?} ({expanded_default:?})"
            ));
        }
        return expand_str(default, placeholders, ssot_exports, sidecars);
    }
    if !ssot.is_empty() {
        return Ok(ssot);
    }
    for alias in alias_for_var(name) {
        if let Some(ssot_val) = ssot_exports.get(&alias) {
            if !ssot_val.is_empty() {
                return Ok(ssot_val.clone());
            }
        }
    }
    if let Some(img) = sidecar_image(name, sidecars) {
        return expand_str(img, placeholders, ssot_exports, sidecars);
    }
    if sep {
        expand_str(default, placeholders, ssot_exports, sidecars)
    } else {
        Ok(format!("${{{name}}}"))
    }
}

pub fn expand_str(
    text: &str,
    placeholders: &BTreeSet<String>,
    ssot_exports: &BTreeMap<String, String>,
    sidecars: &BTreeMap<String, String>,
) -> Result<String, String> {
    let mut out = String::new();
    let mut i = 0;
    while let Some(start) = text[i..].find("${") {
        let abs_start = i + start;
        let mut depth = 0;
        let mut j = abs_start;
        let bytes = text.as_bytes();
        while j < bytes.len() {
            if text[j..].starts_with("${") {
                depth += 1;
                j += 2;
                continue;
            }
            if bytes[j] == b'}' {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            j += 1;
        }
        out.push_str(&text[i..abs_start]);
        if depth != 0 {
            out.push_str("${");
            i = abs_start + 2;
            continue;
        }
        let inner = &text[abs_start + 2..j];
        out.push_str(&resolve_one(inner, placeholders, ssot_exports, sidecars)?);
        i = j + 1;
    }
    out.push_str(&text[i..]);
    Ok(out)
}

pub fn wrap_doc(doc: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for para in doc.split('\n') {
        let words: Vec<&str> = para.split_whitespace().collect();
        if words.is_empty() {
            out.push("#".to_string());
            continue;
        }
        let mut line = "#".to_string();
        for w in words {
            if line.len() + 1 + w.len() > width && line != "#" {
                out.push(line);
                line = format!("# {w}");
            } else if line != "#" {
                line.push(' ');
                line.push_str(w);
            } else {
                line = format!("# {w}");
            }
        }
        out.push(line);
    }
    out
}

pub fn resolve_port(port_str: &str, ports: &BTreeMap<String, toml::Value>) -> String {
    let parts: Vec<&str> = port_str.split(':').collect();
    let mut resolved_parts = Vec::new();
    for p in parts {
        let p_clean = p.trim();
        let target = if p_clean.starts_with("${") && p_clean.ends_with('}') {
            let inner = &p_clean[2..p_clean.len() - 1];
            if let Some(rest) = inner.strip_prefix("ports.") {
                rest
            } else {
                inner
            }
        } else {
            p_clean
        };
        if let Some(val) = ports.get(target) {
            resolved_parts.push(match val {
                toml::Value::Integer(i) => i.to_string(),
                toml::Value::String(s) => s.clone(),
                other => other.to_string(),
            });
        } else {
            resolved_parts.push(p.to_string());
        }
    }
    resolved_parts.join(":")
}

pub fn is_credential_key(key: &str, explicit_secrets: Option<&BTreeSet<String>>) -> bool {
    if let Some(explicit) = explicit_secrets {
        if explicit.contains(key) {
            return true;
        }
    }
    let k_upper = key.to_uppercase();
    let looks = k_upper.contains("PASSWORD")
        || k_upper.contains("SECRET")
        || k_upper.contains("APIKEY")
        || k_upper.contains("API_KEY")
        || k_upper.contains("TOKEN");
    if !looks {
        return false;
    }
    let not_cred = k_upper.contains("MAX_TOKENS")
        || k_upper.ends_with("_TOKENS")
        || k_upper.starts_with("ENABLE_")
        || k_upper.ends_with("_ENABLED")
        || k_upper.contains("NUM_")
        || k_upper.ends_with("_LIMIT");
    !not_cred
}

pub fn is_literal_value(val: &str) -> bool {
    if val.is_empty() {
        return false;
    }
    let clean = val.trim_matches(|c| c == '\'' || c == '"');
    if clean.is_empty() || clean.starts_with("${") || clean.starts_with('%') {
        return false;
    }
    let lower = clean.to_lowercase();
    if lower == "true" || lower == "false" {
        return false;
    }
    if clean.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    true
}

pub fn is_root_id(val: &str) -> bool {
    let s = val.trim().to_lowercase();
    s == "0" || s == "root" || s.starts_with("0:") || s.starts_with("root:")
}

/// The light lane inherits this budget for generation and prompt processing.
/// Reject upstream's zero/negative automatic-thread semantics before emitting a unit.
fn validate_light_threads(doc: &toml::Value) -> Result<(), String> {
    let Some(value) = doc
        .get("llamacpp")
        .and_then(|table| table.get("light_threads"))
    else {
        return Ok(());
    };
    match value.as_integer() {
        Some(value) if value > 0 && i32::try_from(value).is_ok() => Ok(()),
        _ => Err("[llamacpp].light_threads must be a positive 32-bit integer".into()),
    }
}

pub fn validate_environment_entry(
    name: &str,
    unit_type: &str,
    env_str: &str,
    grandfathered: Option<&BTreeSet<String>>,
    explicit_secrets: Option<&BTreeSet<String>>,
) -> Result<(), String> {
    if !env_str.contains('=') {
        return Ok(());
    }
    let (k, v) = match env_str.split_once('=') {
        Some((k, v)) => (k.trim(), v.trim()),
        None => return Ok(()),
    };
    if is_credential_key(k, explicit_secrets) && is_literal_value(v) {
        let unit_target = format!("usr/share/containers/systemd/{name}.{unit_type}:{k}={v}");
        let alt_target = format!("{name}.{unit_type}:{k}={v}");
        let clean_v = v.trim_matches(|c| c == '\'' || c == '"');
        let unit_target_clean =
            format!("usr/share/containers/systemd/{name}.{unit_type}:{k}={clean_v}");
        let alt_target_clean = format!("{name}.{unit_type}:{k}={clean_v}");

        if let Some(gf) = grandfathered {
            if gf.contains(&unit_target)
                || gf.contains(&alt_target)
                || gf.contains(&unit_target_clean)
                || gf.contains(&alt_target_clean)
            {
                return Ok(());
            }
        }
        return Err(format!(
            "Quadlet '{name}.{unit_type}' attempts to emit non-placeholder password literal '{k}={v}' into /usr/share/containers/systemd/ (Law 11). Quadlets must emit secret references (e.g. EnvironmentFile=/etc/mios/secrets.env or systemd-creds) or placeholder tokens rather than plaintext in /usr."
        ));
    }
    Ok(())
}

pub fn render_pod_quadlet(
    name: &str,
    spec: &toml::Value,
    ports: Option<&BTreeMap<String, toml::Value>>,
    placeholders: &BTreeSet<String>,
    ssot_exports: &BTreeMap<String, String>,
    sidecars: &BTreeMap<String, String>,
) -> Result<String, String> {
    let desc = match spec.get("description").and_then(|v| v.as_str()) {
        Some(s) => expand_str(s, placeholders, ssot_exports, sidecars)?,
        None => format!("MiOS {name} pod"),
    };
    let network = match spec.get("network").and_then(|v| v.as_str()) {
        Some(s) => expand_str(s, placeholders, ssot_exports, sidecars)?,
        None => "host".to_string(),
    };

    let mut after = Vec::new();
    if let Some(toml::Value::Array(arr)) = spec.get("after") {
        for item in arr {
            if let Some(s) = item.as_str() {
                after.push(expand_str(s, placeholders, ssot_exports, sidecars)?);
            }
        }
    }

    let mut wants = Vec::new();
    if let Some(toml::Value::Array(arr)) = spec.get("wants") {
        for item in arr {
            if let Some(s) = item.as_str() {
                wants.push(expand_str(s, placeholders, ssot_exports, sidecars)?);
            }
        }
    }

    let mut wanted_by = Vec::new();
    if let Some(toml::Value::Array(arr)) = spec.get("wanted_by") {
        for item in arr {
            if let Some(s) = item.as_str() {
                wanted_by.push(expand_str(s, placeholders, ssot_exports, sidecars)?);
            }
        }
    } else {
        wanted_by.push("multi-user.target".to_string());
    }

    let mut publish_ports = Vec::new();
    if let Some(toml::Value::Array(arr)) = spec.get("publish_ports") {
        for item in arr {
            if let Some(s) = item.as_str() {
                let expanded = expand_str(s, placeholders, ssot_exports, sidecars)?;
                let resolved = if let Some(p) = ports {
                    resolve_port(&expanded, p)
                } else {
                    expanded
                };
                publish_ports.push(resolved);
            }
        }
    }

    let mut members = Vec::new();
    if let Some(toml::Value::Array(arr)) = spec.get("members") {
        for item in arr {
            let raw = match item {
                toml::Value::String(s) => s.as_str(),
                _ => continue,
            };
            let cleaned = raw.split('#').next().unwrap_or("").trim();
            if !cleaned.is_empty() {
                members.push(cleaned.to_string());
            }
        }
    }

    let mut lines = Vec::new();
    lines.push(format!(
        "# AI-hint: GENERATED Quadlet pod for the co-resident group '{name}' \
        (WS-7 pods-as-SSOT). DO NOT EDIT -- regenerate via \
        tools/generate-pod-quadlets.py from [pods.{name}] in mios.toml. \
        Members ({}): {}.",
        members.len(),
        members.join(", ")
    ));
    let related: Vec<String> = members.iter().map(|m| format!("{m}.container")).collect();
    lines.push(format!(
        "# AI-related: usr/share/mios/mios.toml, tools/generate-pod-quadlets.py, {}",
        related.join(", ")
    ));
    lines.push(format!("# /usr/share/containers/systemd/{name}.pod"));
    if let Some(doc) = spec.get("doc").and_then(|v| v.as_str()) {
        lines.extend(wrap_doc(doc, 76));
    }
    if !members.is_empty() {
        lines.push(format!(
            "# Members (each member .container declares Pod={name}.pod):"
        ));
        for m in &members {
            lines.push(format!("#   {m}"));
        }
    }
    lines.push("[Unit]".to_string());
    lines.push(format!("Description={desc}"));
    if !after.is_empty() {
        lines.push(format!("After={}", after.join(" ")));
    }
    if !wants.is_empty() {
        lines.push(format!("Wants={}", wants.join(" ")));
    }
    lines.push(String::new());
    lines.push("[Pod]".to_string());
    lines.push(format!("PodName={name}"));
    lines.push(format!("Network={network}"));
    for p in &publish_ports {
        lines.push(format!("PublishPort={p}"));
    }
    lines.push(String::new());
    lines.push("[Install]".to_string());
    lines.push(format!("WantedBy={}", wanted_by.join(" ")));
    Ok(lines.join("\n") + "\n")
}

// Nine context parameters is the projection's real shape (SSOT-derived sets
// plus the render sidecars); grouping them would obscure the call sites.
#[allow(clippy::too_many_arguments)]
pub fn render_nested_quadlet(
    name: &str,
    spec: &toml::Value,
    unit_type: &str,
    allowed_root: &BTreeSet<String>,
    grandfathered_creds: &BTreeSet<String>,
    secret_keys: &BTreeSet<String>,
    placeholders: &BTreeSet<String>,
    ssot_exports: &BTreeMap<String, String>,
    sidecars: &BTreeMap<String, String>,
) -> Result<String, String> {
    let is_auth_root = allowed_root.contains(name)
        || allowed_root.contains(&format!("{name}.{unit_type}"))
        || allowed_root.contains(&format!("{name}.container"))
        || (name.contains('@') && {
            let base = name.split('@').next().unwrap_or(name);
            allowed_root.contains(&format!("{base}@"))
                || allowed_root.contains(&format!("{base}@.container"))
        });

    let mut lines = Vec::new();
    let mut declares_user = false;
    let desc = spec
        .get("description")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("MiOS {name} {unit_type}"));
    lines.push(format!("# AI-hint: {desc}. (WS-7 pods-as-SSOT)."));
    lines.push(format!(
        "# DO NOT EDIT -- regenerate via \
        tools/generate-pod-quadlets.py from [{unit_type}s.{name}] in mios.toml."
    ));
    lines.push(format!(
        "# /usr/share/containers/systemd/{name}.{unit_type}"
    ));
    if let Some(engine) = spec.get(ENGINE_KEY).and_then(|v| v.as_str()) {
        lines.push(format!("# Engine: {engine}."));
    }

    let main_section = match unit_type {
        "container" => "Container",
        "network" => "Network",
        "volume" => "Volume",
        "image" => "Image",
        other => other,
    };

    let mut sections: Vec<(&String, &toml::Value)> = match spec.as_table() {
        Some(t) => t.iter().collect(),
        None => Vec::new(),
    };
    sections.sort_by(|(a, _), (b, _)| {
        let key_a = match a.to_lowercase().as_str() {
            "unit" => (0, a.as_str()),
            s if s == main_section.to_lowercase() => (1, a.as_str()),
            "install" => (2, a.as_str()),
            _ => (3, a.as_str()),
        };
        let key_b = match b.to_lowercase().as_str() {
            "unit" => (0, b.as_str()),
            s if s == main_section.to_lowercase() => (1, b.as_str()),
            "install" => (2, b.as_str()),
            _ => (3, b.as_str()),
        };
        key_a.cmp(&key_b)
    });

    for (sec, sec_data_val) in sections {
        let sec_data = match sec_data_val.as_table() {
            Some(t) => t,
            None => continue,
        };
        lines.push(String::new());
        lines.push(format!("[{sec}]"));
        let mut keys: Vec<(&String, &toml::Value)> = sec_data.iter().collect();
        keys.sort_by_key(|(k, _)| *k);
        for (k, val) in keys {
            match val {
                toml::Value::Array(arr) => {
                    for item in arr {
                        let item_str = match item {
                            toml::Value::String(s) => s.clone(),
                            toml::Value::Boolean(b) => {
                                if *b {
                                    "true".to_string()
                                } else {
                                    "false".to_string()
                                }
                            }
                            toml::Value::Integer(i) => i.to_string(),
                            other => other.to_string(),
                        };
                        let resolved_item =
                            expand_str(&item_str, placeholders, ssot_exports, sidecars)?;
                        if (k == "User" || k == "Group")
                            && is_root_id(&resolved_item)
                            && unit_type == "container"
                            && !is_auth_root
                        {
                            return Err(format!(
                                "Container '{name}' attempts {k}={resolved_item} but is not listed in [security.privileged_quadlets].root in mios.toml (Law 6)"
                            ));
                        }
                        if k == "Environment" && unit_type == "container" {
                            validate_environment_entry(
                                name,
                                unit_type,
                                &resolved_item,
                                Some(grandfathered_creds),
                                Some(secret_keys),
                            )?;
                        }
                        if k == "User" && sec == "Container" && !resolved_item.trim().is_empty() {
                            declares_user = true;
                        }
                        lines.push(format!("{k}={resolved_item}"));
                    }
                }
                toml::Value::Boolean(b) => {
                    lines.push(format!("{k}={}", if *b { "true" } else { "false" }));
                }
                other => {
                    let val_str = match other {
                        toml::Value::String(s) => s.clone(),
                        toml::Value::Integer(i) => i.to_string(),
                        toml::Value::Float(f) => f.to_string(),
                        _ => other.to_string(),
                    };
                    let resolved_val = expand_str(&val_str, placeholders, ssot_exports, sidecars)?;
                    if k == "Image" && resolved_val.is_empty() {
                        continue;
                    }
                    if (k == "User" || k == "Group") && resolved_val.is_empty() {
                        continue;
                    }
                    if (k == "User" || k == "Group")
                        && is_root_id(&resolved_val)
                        && unit_type == "container"
                        && !is_auth_root
                    {
                        return Err(format!(
                            "Container '{name}' attempts {k}={resolved_val} but is not listed in [security.privileged_quadlets].root in mios.toml (Law 6)"
                        ));
                    }
                    if k == "Environment" && unit_type == "container" {
                        validate_environment_entry(
                            name,
                            unit_type,
                            &resolved_val,
                            Some(grandfathered_creds),
                            Some(secret_keys),
                        )?;
                    }
                    if k == "User" && sec == "Container" {
                        declares_user = true;
                    }
                    lines.push(format!("{k}={resolved_val}"));
                }
            }
        }
    }

    if unit_type == "container" && !declares_user && !is_auth_root {
        return Err(format!(
            "Container '{name}' declares no User=/Group= and is not listed in [security.privileged_quadlets].root (Law 6)"
        ));
    }

    Ok(lines.join("\n").trim().to_string() + "\n")
}

/// Reserved spec key: `[<kind>s.<name>.engine]` holds `select` -- a dotted SSOT path
/// whose string value names the engine -- and one overlay per engine,
/// `[<kind>s.<name>.engine.<engine>.<Section>]`. One lane spec therefore renders
/// whichever engine the SSOT selects (the heavy lane: vLLM or SGLang). After
/// selection the table is replaced by a scalar describing the choice, which the
/// renderer prints as a header comment and never as a section.
pub const ENGINE_KEY: &str = "engine";

/// The value at a dotted SSOT path (`ai.heavy_engine`), if every segment exists.
pub fn ssot_lookup<'a>(doc: &'a toml::Value, dotted: &str) -> Option<&'a toml::Value> {
    dotted
        .split('.')
        .try_fold(doc, |node, segment| node.as_table()?.get(segment))
}

/// Merge one engine overlay onto a unit spec: a list ADDS to the section's key
/// (base entries first, exact duplicates dropped), a scalar SETS it, and a
/// section the base lacks is created.
pub fn merge_engine_overlay(
    base: &mut toml::map::Map<String, toml::Value>,
    overlay: &toml::map::Map<String, toml::Value>,
    at: &str,
) -> Result<(), String> {
    for (section, values) in overlay {
        let values = values
            .as_table()
            .ok_or_else(|| format!("[{at}.{section}] must be a Quadlet [Section] table"))?;
        let target = base
            .entry(section.clone())
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
            .as_table_mut()
            .ok_or_else(|| {
                format!("[{at}] overlays {section}, which the spec declares as a scalar")
            })?;
        for (key, value) in values {
            match (target.get_mut(key), value) {
                (Some(existing), toml::Value::Array(more)) => {
                    let mut list = match &*existing {
                        toml::Value::Array(items) => items.clone(),
                        other => vec![other.clone()],
                    };
                    for item in more {
                        if !list.contains(item) {
                            list.push(item.clone());
                        }
                    }
                    *existing = toml::Value::Array(list);
                }
                _ => {
                    target.insert(key.clone(), value.clone());
                }
            }
        }
    }
    Ok(())
}

/// Resolve every spec's engine overlay against the merged SSOT `doc`. A spec
/// without an `engine` table is untouched; a selector that is missing, not a
/// string, or names no declared overlay fails the projection.
pub fn apply_engine_overlays(
    specs: &mut toml::map::Map<String, toml::Value>,
    doc: &toml::Value,
    kind: &str,
) -> Result<(), String> {
    for (name, spec_val) in specs.iter_mut() {
        let Some(spec) = spec_val.as_table_mut() else {
            continue;
        };
        let Some(engines) = spec.remove(ENGINE_KEY) else {
            continue;
        };
        let at = format!("{kind}.{name}.{ENGINE_KEY}");
        let mut engines = match engines {
            toml::Value::Table(t) => t,
            _ => return Err(format!("[{at}] must be a table of engine overlays")),
        };
        let select = match engines.remove("select") {
            Some(toml::Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
            _ => {
                return Err(format!(
                    "[{at}].select must name the SSOT key that selects the engine"
                ));
            }
        };
        // Sorted: the table's key order depends on toml's preserve_order feature.
        let mut declared: Vec<String> = engines.keys().cloned().collect();
        declared.sort();
        if declared.is_empty() {
            return Err(format!("[{at}] declares no engine overlay"));
        }
        let chosen = match ssot_lookup(doc, &select) {
            Some(toml::Value::String(s)) => s.trim().to_string(),
            Some(other) => {
                return Err(format!(
                    "[{at}].select = {select:?}: the SSOT value {other} is not an engine name"
                ));
            }
            None => {
                return Err(format!(
                    "[{at}].select = {select:?}: that SSOT key is not declared"
                ));
            }
        };
        if name == "mios-llm-heavy" && select == "ai.heavy_engine" {
            crate::distributed_inference::primary_engine(doc)?;
        }
        let overlay = engines.get(&chosen).and_then(toml::Value::as_table).ok_or_else(|| {
            format!(
                "[{at}].select = {select:?} chose {chosen:?}, which is not a declared overlay table ({})",
                declared.join(", ")
            )
        })?;
        for engine in &declared {
            if !engines[engine].is_table() {
                return Err(format!(
                    "[{at}.{engine}] must be a table of Quadlet sections"
                ));
            }
        }
        merge_engine_overlay(spec, overlay, &format!("{at}.{chosen}"))?;
        let selector = match select.rsplit_once('.') {
            Some((table, key)) => format!("[{table}].{key}"),
            None => select.clone(),
        };
        spec.insert(
            ENGINE_KEY.to_string(),
            toml::Value::String(format!(
                "{chosen} (selected by {selector}; declared engines: {})",
                declared.join(", ")
            )),
        );
    }
    Ok(())
}

/// K3s's NodeIPFlag has no K3S_NODE_IP environment binding. Project the
/// optional layered SSOT setting into the actual server command instead.
fn apply_k3s_node_ip(
    containers: &mut toml::map::Map<String, toml::Value>,
    doc: &toml::Value,
) -> Result<(), String> {
    let Some(value) = doc.get("k3s").and_then(|v| v.get("node_ip")) else {
        return Ok(());
    };
    let value = value
        .as_str()
        .ok_or_else(|| "[k3s].node_ip must be a string".to_string())?
        .trim();
    if value.is_empty() {
        return Ok(());
    }
    let addresses = value
        .split(',')
        .map(|v| v.trim().parse::<std::net::IpAddr>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "[k3s].node_ip must contain IP address literals".to_string())?;
    if addresses.len() > 2
        || addresses.iter().any(|ip| {
            ip.is_unspecified()
                || ip.is_loopback()
                || ip.is_multicast()
                || matches!(ip, std::net::IpAddr::V4(ip) if ip.is_broadcast())
        })
        || (addresses.len() == 2 && addresses[0].is_ipv4() == addresses[1].is_ipv4())
    {
        return Err("[k3s].node_ip requires one unicast address, or one per IP family".to_string());
    }
    let node_ip = addresses
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let Some(container) = containers.get_mut("mios-k3s") else {
        return Ok(());
    };
    let section = container
        .get_mut("Container")
        .and_then(toml::Value::as_table_mut)
        .ok_or_else(|| "[containers.mios-k3s.Container] must be a table".to_string())?;
    let exec = section
        .get("Exec")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| "[containers.mios-k3s.Container].Exec must be a string".to_string())?;
    let words = shlex_split(exec);
    // The image starts k3s itself: Exec begins with its subcommand.
    if !matches!(words.first().map(String::as_str), Some("server" | "agent")) {
        return Err("[k3s].node_ip requires a k3s server or agent Exec".to_string());
    }
    let mut explicit = Vec::new();
    for (i, word) in words.iter().enumerate().skip(1) {
        if matches!(word.as_str(), "--node-ip" | "-i") {
            explicit.push(words.get(i + 1).map(String::as_str).unwrap_or(""));
        } else if let Some(value) = word
            .strip_prefix("--node-ip=")
            .or_else(|| word.strip_prefix("-i="))
            .or_else(|| word.strip_prefix("-i").filter(|v| !v.is_empty()))
        {
            explicit.push(value);
        }
    }
    if !explicit.is_empty() {
        if explicit != [node_ip.as_str()] {
            return Err("[k3s].node_ip conflicts with the existing Exec node-ip flag".to_string());
        }
        return Ok(());
    }
    section.insert(
        "Exec".to_string(),
        toml::Value::String(format!("{exec} --node-ip={node_ip}")),
    );
    Ok(())
}

fn canonical_host_group_gid(root: &Path, group: &str) -> Result<String, String> {
    if group.is_empty()
        || !group
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(format!("invalid host group reference: {group:?}"));
    }
    // Numeric identities come from the target image's canonical sysusers files,
    // never the build host's NSS database or a second numeric constant in TOML.
    let dir = root.join("usr/lib/sysusers.d");
    let mut files = fs::read_dir(&dir)
        .map_err(|e| {
            format!(
                "cannot resolve host group {group} from {}: {e}",
                dir.display()
            )
        })?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("cannot enumerate {}: {e}", dir.display()))?;
    files.sort();
    let mut found = None;
    for path in files {
        if path.extension().and_then(|x| x.to_str()) != Some("conf") || !path.is_file() {
            continue;
        }
        let content = fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        for line in content.lines() {
            let fields: Vec<_> = line.split_whitespace().collect();
            if fields.first() != Some(&"g") || fields.get(1) != Some(&group) {
                continue;
            }
            let gid = fields
                .get(2)
                .and_then(|v| v.parse::<u32>().ok())
                .ok_or_else(|| {
                    format!(
                        "host group {group} requires an explicit numeric sysusers GID in {}",
                        path.display()
                    )
                })?;
            if found.is_some_and(|previous| previous != gid) {
                return Err(format!(
                    "conflicting canonical sysusers GIDs for host group {group}"
                ));
            }
            found = Some(gid);
        }
    }
    found
        .map(|gid| gid.to_string())
        .ok_or_else(|| format!("host group {group} is absent from {}", dir.display()))
}

/// `GroupAdd = "host:NAME"` is a source-only reference to a host broker group.
/// Ordinary container group names, numeric IDs and `keep-groups` retain their
/// Quadlet meaning. Resolve every host reference before writing any unit file.
fn apply_host_group_add(
    containers: &mut toml::map::Map<String, toml::Value>,
    root: &Path,
) -> Result<(), String> {
    for (name, spec) in containers.iter_mut() {
        let Some(value) = spec
            .get_mut("Container")
            .and_then(|v| v.get_mut("GroupAdd"))
        else {
            continue;
        };
        let resolve = |item: &mut toml::Value| -> Result<(), String> {
            if let Some(group) = item.as_str().and_then(|s| s.strip_prefix("host:")) {
                let gid = canonical_host_group_gid(root, group)
                    .map_err(|e| format!("[containers.{name}.Container].GroupAdd: {e}"))?;
                *item = toml::Value::String(gid);
            }
            Ok(())
        };
        if let toml::Value::Array(items) = value {
            let has_host = items
                .iter()
                .any(|v| v.as_str().is_some_and(|s| s.starts_with("host:")));
            if has_host && items.iter().any(|v| v.as_str() == Some("keep-groups")) {
                return Err(format!(
                    "[containers.{name}.Container].GroupAdd cannot combine host groups with keep-groups"
                ));
            }
            for item in items {
                resolve(item)?;
            }
        } else {
            resolve(value)?;
        }
    }
    Ok(())
}

pub fn apply_bound_image_store(
    containers: &mut toml::map::Map<String, toml::Value>,
    bake: &toml::Value,
    user_scope: &BTreeSet<String>,
    placeholders: &BTreeSet<String>,
    ssot_exports: &BTreeMap<String, String>,
    sidecars: &BTreeMap<String, String>,
) -> Result<(), String> {
    // Absent or "" disables the projection. Any other non-string (`false`) is a
    // malformed setting, not a disabled one: silently treating it as missing
    // dropped the store from every bound unit.
    let store = match bake.get("additional_image_store") {
        None => "",
        Some(toml::Value::String(s)) => s.as_str(),
        Some(_) => {
            return Err("[build.bake].additional_image_store must be an absolute path".to_string());
        }
    };
    if store.is_empty() {
        return Ok(());
    }
    if !store.starts_with('/') || store.chars().any(|c| c.is_whitespace()) {
        return Err("[build.bake].additional_image_store must be an absolute path".to_string());
    }
    let tokens: Vec<String> = match bake.get("firstboot_tokens") {
        Some(toml::Value::Array(arr)) => {
            let mut list = Vec::new();
            for item in arr {
                match item.as_str() {
                    Some(s) => list.push(s.to_string()),
                    None => {
                        return Err(
                            "[build.bake].firstboot_tokens must be a string array".to_string()
                        );
                    }
                }
            }
            list
        }
        Some(_) => return Err("[build.bake].firstboot_tokens must be a string array".to_string()),
        None => Vec::new(),
    };
    let wanted = format!("--storage-opt=additionalimagestore={store}");

    for (name, spec_val) in containers.iter_mut() {
        let spec = match spec_val.as_table_mut() {
            Some(t) => t,
            None => continue,
        };
        let section = match spec.get_mut("Container").and_then(|v| v.as_table_mut()) {
            Some(t) => t,
            None => continue,
        };
        let image_raw = match section.get("Image").and_then(|v| v.as_str()) {
            Some(s) => s,
            None => continue,
        };
        let image = expand_str(image_raw, placeholders, ssot_exports, sidecars)?;

        let mut args: Vec<String> = Vec::new();
        if let Some(current) = section.get("GlobalArgs") {
            match current {
                toml::Value::String(s) => args.push(s.clone()),
                toml::Value::Array(arr) => {
                    for item in arr {
                        match item.as_str() {
                            Some(s) => args.push(s.to_string()),
                            None => {
                                return Err(format!(
                                    "{name}: GlobalArgs must be a string or string array"
                                ));
                            }
                        }
                    }
                }
                _ => {
                    return Err(format!(
                        "{name}: GlobalArgs must be a string or string array"
                    ));
                }
            }
        }

        let words: Vec<String> = args.iter().flat_map(|arg| shlex_split(arg)).collect();
        let mut existing: Vec<String> = Vec::new();
        let mut idx = 0;
        while idx < words.len() {
            let word = &words[idx];
            if let Some(rest) = word.strip_prefix("--storage-opt=additionalimagestore=") {
                existing.push(rest.to_string());
            } else if word == "--storage-opt" && idx + 1 < words.len() {
                let opt = &words[idx + 1];
                if let Some(rest) = opt.strip_prefix("additionalimagestore=") {
                    existing.push(rest.to_string());
                }
            }
            idx += 1;
        }

        if tokens
            .iter()
            .any(|tok| !tok.is_empty() && image.contains(tok))
        {
            if !existing.is_empty() {
                return Err(format!(
                    "{name}: firstboot image cannot use bootc additional image store"
                ));
            }
            continue;
        }
        if user_scope.contains(name) {
            if !existing.is_empty() {
                return Err(format!(
                    "{name}: user-scope unit cannot use bootc additional image store"
                ));
            }
            continue;
        }
        if !existing.is_empty() && existing != vec![store.to_string()] {
            return Err(format!(
                "{name}: conflicting bootc additional image store {:?}",
                existing
            ));
        }
        if existing.is_empty() {
            args.push(wanted.clone());
            section.insert(
                "GlobalArgs".to_string(),
                toml::Value::Array(args.into_iter().map(toml::Value::String).collect()),
            );
        }
    }
    Ok(())
}

pub fn run_pod_quadlets(
    root: &Path,
    check: bool,
    list_mode: bool,
) -> Result<PodQuadletResult, String> {
    let out_dir = match std::env::var("MIOS_POD_OUT") {
        Ok(p) => PathBuf::from(p),
        Err(_) => root.join("usr/share/containers/systemd"),
    };

    let vendor = mios_resolver::layers::resolve_tier_dirs(Some(root)).0;
    if !vendor.is_file() {
        return Err(format!(
            "cannot read {}: vendor SSOT is missing",
            vendor.display()
        ));
    }
    let doc = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    validate_light_threads(&doc)?;

    let placeholders = load_placeholders(&doc);
    let sidecars = load_sidecars(&doc);
    let ports = load_ports(&doc);
    let enabled_map = load_enabled_quadlets(&doc);
    let user_scope = load_user_scope(&doc);
    let privileged_root = load_privileged_root(&doc);
    let grandfathered_creds = load_grandfathered_credentials(&doc);
    let secret_keys = load_secret_keys(&doc);

    let stack_offset = mios_resolver::stack_offset_of(&doc);
    let mut ssot_exports = mios_resolver::emit::build_exports_map(&doc, stack_offset);
    mios_resolver::emit::resolve_cross_references(&mut ssot_exports);

    let mut pods = doc
        .get("pods")
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_default();
    let mut containers = doc
        .get("containers")
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_default();
    apply_selkies_settings(&mut containers, &doc)?;
    let mut networks = doc
        .get("networks")
        .or_else(|| doc.get("network"))
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_default();
    let mut volumes = doc
        .get("volumes")
        .or_else(|| doc.get("volume"))
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_default();
    let mut images = doc
        .get("images")
        .or_else(|| doc.get("image"))
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_default();
    // Engine choice is SSOT data: each spec renders the overlay its selector names.
    for (specs, kind) in [
        (&mut containers, "containers"),
        (&mut networks, "networks"),
        (&mut volumes, "volumes"),
        (&mut images, "images"),
    ] {
        apply_engine_overlays(specs, &doc, kind)?;
    }
    apply_k3s_node_ip(&mut containers, &doc)?;
    apply_host_group_add(&mut containers, root)?;

    for name in enabled_map.keys() {
        if !containers.contains_key(name) {
            return Err(format!(
                "[pod-gen] ERROR: key '{name}' in [quadlets.enable] does not map to any container in [containers]"
            ));
        }
    }

    if pods.is_empty()
        && containers.is_empty()
        && networks.is_empty()
        && volumes.is_empty()
        && images.is_empty()
    {
        println!("[pod-gen] no Quadlets in SSOT -- nothing to do");
        return Ok(PodQuadletResult {
            active_units: 0,
            wrote: 0,
            out_dir,
            listed_files: Vec::new(),
            written_files: Vec::new(),
            removed_files: Vec::new(),
        });
    }

    for (_, pod_spec) in pods.iter_mut() {
        if let Some(toml::Value::Array(members_arr)) = pod_spec.get_mut("members") {
            let mut filtered = Vec::new();
            for m in members_arr.iter() {
                let m_name = match m.as_str() {
                    Some(s) => s.split('#').next().unwrap_or("").trim(),
                    None => continue,
                };
                if enabled_map.get(m_name) != Some(&false) {
                    filtered.push(m.clone());
                }
            }
            members_arr.clear();
            members_arr.extend(filtered);
        }
    }

    if let Some(bake) = doc.get("build").and_then(|v| v.get("bake")) {
        apply_bound_image_store(
            &mut containers,
            bake,
            &user_scope,
            &placeholders,
            &ssot_exports,
            &sidecars,
        )?;
    }

    if !check && !list_mode {
        fs::create_dir_all(&out_dir)
            .map_err(|e| format!("cannot create {}: {e}", out_dir.display()))?;
    }

    let mut drift = 0;
    let mut wrote = 0;
    let mut member_miss = 0;
    let mut active_units = 0;
    let mut generated_files = BTreeSet::new();
    let mut written_files = Vec::new();
    let mut removed_files = Vec::new();

    let sorted_pods: Vec<(&String, &toml::Value)> = {
        let mut p: Vec<_> = pods.iter().collect();
        p.sort_by_key(|(k, _)| *k);
        p
    };

    for (name, spec) in sorted_pods {
        let text = render_pod_quadlet(
            name,
            spec,
            Some(&ports),
            &placeholders,
            &ssot_exports,
            &sidecars,
        )?;
        let out = out_dir.join(format!("{name}.pod"));
        generated_files.insert(format!("{name}.pod"));

        if let Some(toml::Value::Array(members)) = spec.get("members") {
            for item in members {
                let m = match item.as_str() {
                    Some(s) => s.split('#').next().unwrap_or("").trim(),
                    None => continue,
                };
                if !m.is_empty() && !out_dir.join(format!("{m}.container")).exists() {
                    if !list_mode {
                        eprintln!("[pod-gen] WARN {name}: member {m}.container missing");
                    }
                    member_miss += 1;
                }
            }
        }
        active_units += 1;

        if check {
            let cur = if out.exists() {
                fs::read_to_string(&out).unwrap_or_default()
            } else {
                String::new()
            };
            if cur != text {
                eprintln!(
                    "[pod-gen] DRIFT {} (regenerate via tools/generate-pod-quadlets.py)",
                    out.display()
                );
                drift += 1;
            }
            continue;
        }

        if !list_mode {
            fs::write(&out, &text)
                .map_err(|e| format!("failed to write {}: {e}", out.display()))?;
            wrote += 1;
            written_files.push(out);
        }
    }

    let categories: [(&toml::map::Map<String, toml::Value>, &str); 4] = [
        (&containers, "container"),
        (&networks, "network"),
        (&volumes, "volume"),
        (&images, "image"),
    ];

    for (specs, unit_type) in categories {
        let sorted_specs: Vec<(&String, &toml::Value)> = {
            let mut s: Vec<_> = specs.iter().collect();
            s.sort_by_key(|(k, _)| *k);
            s
        };

        for (name, spec) in sorted_specs {
            if unit_type == "container" && enabled_map.get(name) == Some(&false) {
                let out = out_dir.join(format!("{name}.{unit_type}"));
                if check {
                    if out.exists() {
                        eprintln!(
                            "[pod-gen] DRIFT {} should not exist (disabled in SSOT)",
                            out.display()
                        );
                        drift += 1;
                    }
                } else if out.exists() && !list_mode {
                    let _ = fs::remove_file(&out);
                    removed_files.push(out);
                }
                continue;
            }

            let text = render_nested_quadlet(
                name,
                spec,
                unit_type,
                &privileged_root,
                &grandfathered_creds,
                &secret_keys,
                &placeholders,
                &ssot_exports,
                &sidecars,
            )?;
            let mut out = out_dir.join(format!("{name}.{unit_type}"));
            if name.as_str() == "mios-sunshine" || user_scope.contains(name) {
                if !check && !list_mode && out.exists() {
                    let _ = fs::remove_file(&out);
                    removed_files.push(out);
                }
                out = out_dir.join("users").join(format!("{name}.{unit_type}"));
                if !check && !list_mode {
                    let _ = fs::create_dir_all(out.parent().unwrap());
                }
            } else {
                generated_files.insert(format!("{name}.{unit_type}"));
            }
            active_units += 1;

            if check {
                let cur = if out.exists() {
                    fs::read_to_string(&out).unwrap_or_default()
                } else {
                    String::new()
                };
                if cur != text {
                    eprintln!(
                        "[pod-gen] DRIFT {} (regenerate via tools/generate-pod-quadlets.py)",
                        out.display()
                    );
                    drift += 1;
                }
                continue;
            }

            if !list_mode {
                fs::write(&out, &text)
                    .map_err(|e| format!("failed to write {}: {e}", out.display()))?;
                wrote += 1;
                written_files.push(out);
            }
        }
    }

    let listed_files: Vec<String> = generated_files.iter().cloned().collect();

    if list_mode {
        return Ok(PodQuadletResult {
            active_units,
            wrote,
            out_dir,
            listed_files,
            written_files,
            removed_files,
        });
    }

    if check {
        let shipped: BTreeSet<String> = if out_dir.is_dir() {
            fs::read_dir(&out_dir)
                .map_err(|e| format!("cannot read {}: {e}", out_dir.display()))?
                .filter_map(|e| e.ok())
                .filter(|e| e.path().is_file())
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.ends_with(".container")
                        || name.ends_with(".pod")
                        || name.ends_with(".network")
                        || name.ends_with(".volume")
                        || name.ends_with(".image")
                    {
                        Some(name)
                    } else {
                        None
                    }
                })
                .collect()
        } else {
            BTreeSet::new()
        };

        let orphans: BTreeSet<_> = shipped.difference(&generated_files).cloned().collect();
        if !orphans.is_empty() {
            for orphan in &orphans {
                eprintln!(
                    "[pod-gen] DRIFT: un-generated orphan Quadlet unit in SSOT dir: {orphan}"
                );
            }
            drift += orphans.len();
        }

        if drift > 0 {
            eprintln!("[pod-gen] {drift} Quadlet unit(s) DRIFTED from SSOT");
            return Err(format!(
                "[pod-gen] {drift} Quadlet unit(s) DRIFTED from SSOT"
            ));
        }
        if member_miss > 0 {
            return Err(format!("[pod-gen] {member_miss} member unit(s) missing"));
        }
    }

    Ok(PodQuadletResult {
        active_units,
        wrote,
        out_dir,
        listed_files,
        written_files,
        removed_files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const K3S_EXEC: &str = "server --disable=traefik --kubelet-arg=cgroup-driver=cgroupfs";

    fn k3s_node_ip_doc(value: toml::Value, exec: &str) -> toml::Value {
        let mut doc: toml::Value = "[k3s]\nnode_ip = ''\n[security.privileged_quadlets]\nroot = ['mios-k3s']\n[containers.mios-k3s.Container]\nExec = ''\nUser = 'root'\nGroup = 'root'\nEnvironment = ['K3S_NODE_IP=198.51.100.7']\n".parse().unwrap();
        doc["k3s"]["node_ip"] = value;
        doc["containers"]["mios-k3s"]["Container"]["Exec"] = toml::Value::String(exec.to_string());
        doc
    }

    #[test]
    fn k3s_node_ip_projects_the_layered_host_value_into_the_actual_cli() {
        let root = tempfile::tempdir().unwrap();
        let vendor = root.path().join("vendor.toml");
        let host = root.path().join("host.toml");
        fs::write(
            &vendor,
            toml::to_string(&k3s_node_ip_doc(
                toml::Value::String(String::new()),
                K3S_EXEC,
            ))
            .unwrap(),
        )
        .unwrap();
        fs::write(&host, "[k3s]\nnode_ip = ' 198.51.100.8 , 2001:db8::8 '\n").unwrap();
        let doc = mios_resolver::layers::merge_layer_files(&[vendor, host]).unwrap();
        let mut containers = doc["containers"].as_table().unwrap().clone();
        apply_k3s_node_ip(&mut containers, &doc).unwrap();
        let rendered = render_nested_quadlet(
            "mios-k3s",
            &containers["mios-k3s"],
            "container",
            &load_privileged_root(&doc),
            &BTreeSet::new(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert!(rendered.contains(&format!(
            "Exec={K3S_EXEC} --node-ip=198.51.100.8,2001:db8::8\n"
        )));
        // Reapplying never adds a duplicate and keeps unrelated options intact.
        let first = containers.clone();
        apply_k3s_node_ip(&mut containers, &doc).unwrap();
        assert_eq!(containers, first);
    }

    #[test]
    fn k3s_node_ip_does_not_rely_on_the_unsupported_oci_environment() {
        let fixture = include_str!("../../../../tests/fixtures/k3s/node-ip-flag.go");
        let declaration = fixture.split("NodeIPFlag =").nth(1).unwrap();
        assert!(declaration.contains("Name:        \"node-ip\""));
        assert!(declaration.contains("Destination: &AgentConfig.NodeIP"));
        assert!(!declaration.contains("EnvVars:"));
        for configured in [false, true] {
            let mut doc = k3s_node_ip_doc(toml::Value::String("".to_string()), K3S_EXEC);
            if !configured {
                doc.as_table_mut().unwrap().remove("k3s");
            }
            let mut containers = doc["containers"].as_table().unwrap().clone();
            let before = containers.clone();
            apply_k3s_node_ip(&mut containers, &doc).unwrap();
            assert_eq!(containers, before);
        }
    }

    #[test]
    fn k3s_node_ip_rejects_invalid_addresses_and_conflicting_flags() {
        for bad in [
            "hostname.example",
            "${K3S_NODE_IP}",
            "0.0.0.0",
            "::",
            "127.0.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "198.51.100.1,198.51.100.2",
            "198.51.100.1,",
            "198.51.100.1;touch /tmp/unwanted",
        ] {
            let doc = k3s_node_ip_doc(toml::Value::String(bad.to_string()), K3S_EXEC);
            let mut containers = doc["containers"].as_table().unwrap().clone();
            assert!(
                apply_k3s_node_ip(&mut containers, &doc).is_err(),
                "accepted {bad:?}"
            );
        }
        let doc = k3s_node_ip_doc(toml::Value::Integer(42), K3S_EXEC);
        let mut containers = doc["containers"].as_table().unwrap().clone();
        assert!(apply_k3s_node_ip(&mut containers, &doc).is_err());
        for flag in [
            "--node-ip=198.51.100.9",
            "--node-ip 198.51.100.9",
            "-i 198.51.100.9",
            "-i=198.51.100.9",
            "-i198.51.100.9",
            "--node-ip",
            "--node-ip=198.51.100.8 --node-ip=198.51.100.8",
        ] {
            let doc = k3s_node_ip_doc(
                toml::Value::String("198.51.100.8".to_string()),
                &format!("{K3S_EXEC} {flag}"),
            );
            let mut containers = doc["containers"].as_table().unwrap().clone();
            assert!(
                apply_k3s_node_ip(&mut containers, &doc).is_err(),
                "accepted conflict {flag:?}"
            );
        }
        for flag in [
            "--node-ip=198.51.100.8",
            "--node-ip 198.51.100.8",
            "-i 198.51.100.8",
            "-i=198.51.100.8",
            "-i198.51.100.8",
        ] {
            let doc = k3s_node_ip_doc(
                toml::Value::String("198.51.100.8".to_string()),
                &format!("{K3S_EXEC} {flag}"),
            );
            let mut containers = doc["containers"].as_table().unwrap().clone();
            let before = containers.clone();
            apply_k3s_node_ip(&mut containers, &doc).unwrap();
            assert_eq!(containers, before);
        }
    }

    #[test]
    fn a_port_named_in_generator_placeholders_stays_a_reference() {
        let exports = BTreeMap::from([
            ("MIOS_PORTS_TEST".to_string(), "19001".to_string()),
            ("MIOS_PORTS_KEEP".to_string(), "19002".to_string()),
        ]);
        let keep = BTreeSet::from(["MIOS_PORTS_KEEP".to_string()]);
        let sidecars = BTreeMap::new();
        assert_eq!(
            resolve_one("MIOS_PORTS_KEEP", &keep, &exports, &sidecars).unwrap(),
            "${MIOS_PORTS_KEEP}"
        );
        // Every other port takes the canonical placeholder whose fallback is the
        // layered SSOT value.
        assert_eq!(
            resolve_one("MIOS_PORTS_TEST", &keep, &exports, &sidecars).unwrap(),
            "${MIOS_PORTS_TEST:-19001}"
        );
    }

    #[test]
    fn host_group_add_projects_the_canonical_gid_and_preserves_other_groups() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("usr/lib/sysusers.d");
        fs::create_dir_all(&dir).unwrap();
        let source =
            "[containers.web.Container]\nUser = '817'\nGroupAdd = ['44', 'host:mios-ai']\n";
        for gid in [912, 913] {
            fs::write(dir.join("50-service.conf"), format!("g mios-ai {gid}\n")).unwrap();
            let mut doc: toml::Value = source.parse().unwrap();
            apply_host_group_add(doc["containers"].as_table_mut().unwrap(), root.path()).unwrap();
            let rendered = render_nested_quadlet(
                "web",
                &doc["containers"]["web"],
                "container",
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeMap::new(),
                &BTreeMap::new(),
            )
            .unwrap();
            assert!(rendered.contains("GroupAdd=44\n"));
            assert!(rendered.contains(&format!("GroupAdd={gid}\n")));
            assert!(!rendered.contains("host:mios-ai"));
        }
    }

    #[test]
    fn host_group_add_fails_closed_on_missing_dynamic_or_conflicting_identity() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("usr/lib/sysusers.d");
        fs::create_dir_all(&dir).unwrap();
        for content in [
            "g another 912\n",
            "g mios-ai -\n",
            "g mios-ai 912\ng mios-ai 913\n",
        ] {
            fs::write(dir.join("50-service.conf"), content).unwrap();
            let mut doc: toml::Value = "[containers.web.Container]\nGroupAdd = 'host:mios-ai'\n"
                .parse()
                .unwrap();
            assert!(
                apply_host_group_add(doc["containers"].as_table_mut().unwrap(), root.path())
                    .is_err()
            );
        }
        assert!(canonical_host_group_gid(root.path(), "../mios-ai").is_err());
    }

    #[test]
    fn host_group_add_keeps_container_groups_and_refuses_keep_groups_mix() {
        let root = tempfile::tempdir().unwrap();
        let mut doc: toml::Value = "[containers.web.Container]\nGroupAdd = ['44', 'video']\n[containers.desktop.Container]\nGroupAdd = 'keep-groups'\n".parse().unwrap();
        let original = doc.clone();
        // No canonical directory is necessary when there is no host reference.
        apply_host_group_add(doc["containers"].as_table_mut().unwrap(), root.path()).unwrap();
        assert_eq!(doc, original);
        doc["containers"]["web"]["Container"]["GroupAdd"] = toml::Value::Array(vec![
            toml::Value::String("keep-groups".into()),
            toml::Value::String("host:mios-ai".into()),
        ]);
        assert!(
            apply_host_group_add(doc["containers"].as_table_mut().unwrap(), root.path()).is_err()
        );
    }

    #[test]
    fn light_thread_budget_rejects_automatic_and_invalid_values() {
        for value in ["0", "-1", "1.5", "\"2\"", "true", "2147483648"] {
            let doc: toml::Value = format!("[llamacpp]\nlight_threads = {value}\n")
                .parse()
                .unwrap();
            assert!(validate_light_threads(&doc).is_err(), "accepted {value}");
        }
        for value in [1, 3, 14, 2_147_483_647] {
            let doc: toml::Value = format!("[llamacpp]\nlight_threads = {value}\n")
                .parse()
                .unwrap();
            assert!(validate_light_threads(&doc).is_ok(), "rejected {value}");
        }
        let doc: toml::Value = "[llamacpp]\ncpu_node_threads = 14\n".parse().unwrap();
        assert!(validate_light_threads(&doc).is_ok());
    }

    #[test]
    fn light_thread_budget_reaches_only_the_light_environment() {
        let source = include_str!("../../../../usr/share/mios/mios.toml");
        for threads in [1, 3] {
            let mut doc: toml::Value = source.parse().unwrap();
            doc["llamacpp"]["light_threads"] = toml::Value::Integer(threads);
            validate_light_threads(&doc).unwrap();
            let exports = mios_resolver::emit::build_exports_map(&doc, 0);
            let rendered = render_nested_quadlet(
                "mios-llm-light",
                &doc["containers"]["mios-llm-light"],
                "container",
                &load_privileged_root(&doc),
                &load_grandfathered_credentials(&doc),
                &load_secret_keys(&doc),
                &load_placeholders(&doc),
                &exports,
                &load_sidecars(&doc),
            )
            .unwrap();
            assert!(
                rendered.contains(&format!("Environment=LLAMA_ARG_THREADS={threads}\n")),
                "{rendered}"
            );
            assert!(!rendered.contains("LLAMA_ARG_THREADS_BATCH"));
            assert_eq!(doc["llamacpp"]["cpu_node_threads"].as_integer(), Some(14));
            for name in ["mios-cpu-node", "mios-llm-worker@"] {
                if let Some(environment) = doc["containers"][name]["Container"].get("Environment") {
                    assert!(!environment.to_string().contains("LLAMA_ARG_THREADS"));
                }
            }
        }
    }

    #[test]
    fn k3s_boot_waits_for_cluster_config_not_webtools_images() {
        let doc: toml::Value = include_str!("../../../../usr/share/mios/mios.toml")
            .parse()
            .unwrap();
        let mut exports = mios_resolver::emit::build_exports_map(&doc, 0);
        mios_resolver::emit::resolve_cross_references(&mut exports);
        let render = |name| {
            render_nested_quadlet(
                name,
                &doc["containers"][name],
                "container",
                &load_privileged_root(&doc),
                &load_grandfathered_credentials(&doc),
                &load_secret_keys(&doc),
                &load_placeholders(&doc),
                &exports,
                &load_sidecars(&doc),
            )
            .unwrap()
        };
        let k3s = render("mios-k3s");
        assert!(!k3s.contains("mios-webtools-firstboot.service"));
        assert!(k3s.contains("After=network-online.target mios-k3s-cluster-config.service\n"));
        assert!(k3s.contains("Wants=network-online.target mios-k3s-cluster-config.service\n"));
        assert!(k3s.contains("ExecStartPre=/usr/libexec/mios/mios-k3s-cluster-config\n"));
        assert!(
            render("mios-webtools-crawl4ai").contains("After=mios-webtools-firstboot.service\n")
        );
    }

    #[test]
    fn ports_reach_exec_environment_health_and_publish_from_layered_ssot() {
        let source = include_str!("../../../../usr/share/mios/mios.toml");
        let mut doc: toml::Value = source.parse().unwrap();
        doc["ports"]["categories"]["inference"]["base"] = toml::Value::Integer(18500);
        doc["ports"]["categories"]["node"]["base"] = toml::Value::Integer(18642);
        mios_resolver::ports::derive_ports(&mut doc);
        let exports = mios_resolver::emit::build_exports_map(&doc, 0);
        for name in ["mios-cpu-node", "mios-node-container"] {
            let rendered = render_nested_quadlet(
                name,
                &doc["containers"][name],
                "container",
                &load_privileged_root(&doc),
                &load_grandfathered_credentials(&doc),
                &load_secret_keys(&doc),
                &load_placeholders(&doc),
                &exports,
                &load_sidecars(&doc),
            )
            .unwrap();
            // Every port is the canonical placeholder whose fallback is the
            // layered SSOT value; no literal and no stale template default.
            // Built with format! because the sync port-default stage rewrites
            // a literal placeholder's fallback in source to the vendor value.
            let ph = |key: &str, port: u16| format!("${{MIOS_PORTS_{key}:-{port}}}");
            assert!(!rendered.contains("${MIOS_PORT_"), "{rendered}");
            for stale in [":-8510}", ":-8650}"] {
                assert!(!rendered.contains(stale), "{stale} in {rendered}");
            }
            assert!(!rendered.contains("18510:"), "{rendered}");
            if name == "mios-cpu-node" {
                assert!(
                    rendered.contains(&format!("--port {} ", ph("CPU_NODE", 18510))),
                    "{rendered}"
                );
                let model = doc["nodes"]["local-cpu"]["model"].as_str().unwrap();
                assert!(
                    rendered.contains(&format!("--alias {model} ")),
                    "{rendered}"
                );
                assert!(
                    rendered.contains(&format!(
                        "http://localhost:{}/health",
                        ph("CPU_NODE", 18510)
                    )),
                    "{rendered}"
                );
            } else {
                assert!(
                    rendered.contains(&format!(
                        "Environment=MIOS_PORTS_NODE={}\n",
                        ph("NODE", 18650)
                    )),
                    "{rendered}"
                );
                for protocol in ["tcp", "udp"] {
                    assert!(
                        rendered.contains(&format!(
                            "PublishPort={0}:{0}/{protocol}\n",
                            ph("NODE", 18650)
                        )),
                        "{rendered}"
                    );
                }
            }
        }
    }

    #[test]
    fn quadlet_ports_reject_missing_invalid_values_and_stale_defaults() {
        let mut exports = BTreeMap::from([("MIOS_PORTS_TEST".into(), "19001".into())]);
        let placeholders = BTreeSet::new();
        let sidecars = BTreeMap::new();
        for template in [
            "${MIOS_PORTS_TEST}",
            "${MIOS_PORTS_TEST:-1}",
            "${MIOS_PORT_TEST:-2}",
        ] {
            assert_eq!(
                expand_str(template, &placeholders, &exports, &sidecars).unwrap(),
                "${MIOS_PORTS_TEST:-19001}"
            );
        }
        for invalid in ["", "0", "65536", "-1", "8510:8510", "not-a-port"] {
            exports.insert("MIOS_PORTS_TEST".into(), invalid.into());
            assert!(
                expand_str(
                    "${MIOS_PORTS_TEST:-8510}",
                    &placeholders,
                    &exports,
                    &sidecars
                )
                .is_err(),
                "accepted {invalid:?}"
            );
        }
        exports.insert("MIOS_PORTS_TEST".into(), "65535".into());
        assert_eq!(
            expand_str("${MIOS_PORTS_TEST}", &placeholders, &exports, &sidecars).unwrap(),
            "${MIOS_PORTS_TEST:-65535}"
        );
        exports.insert("MIOS_PORTS_TEST".into(), "+19001".into());
        assert_eq!(
            expand_str("${MIOS_PORTS_TEST}", &placeholders, &exports, &sidecars).unwrap(),
            "${MIOS_PORTS_TEST:-19001}"
        );
        exports.clear();
        assert!(expand_str(
            "${MIOS_PORTS_MISSING:-8510}",
            &placeholders,
            &exports,
            &sidecars
        )
        .is_err());
        let placeholders = BTreeSet::from(["FEDORA_VERSION".into()]);
        assert_eq!(
            expand_str("${FEDORA_VERSION:-44}", &placeholders, &exports, &sidecars).unwrap(),
            "${FEDORA_VERSION:-44}"
        );
    }

    #[test]
    fn test_shlex_split() {
        let words = shlex_split("--storage-opt=additionalimagestore=/usr/lib/bootc/storage");
        assert_eq!(
            words,
            vec!["--storage-opt=additionalimagestore=/usr/lib/bootc/storage"]
        );

        let words = shlex_split("--foo 'bar baz' \"qux quux\"");
        assert_eq!(words, vec!["--foo", "bar baz", "qux quux"]);
    }

    #[test]
    fn test_wrap_doc() {
        let doc = "Line one rationale that is reasonably long so wrapping engages across the width boundary deterministically.";
        let wrapped = wrap_doc(doc, 76);
        assert!(!wrapped.is_empty());
        assert!(wrapped[0].starts_with("# Line one rationale"));
    }

    #[test]
    fn test_is_root_id() {
        assert!(is_root_id("0"));
        assert!(is_root_id("root"));
        assert!(is_root_id("0:0"));
        assert!(is_root_id("root:root"));
        assert!(!is_root_id("1000"));
        assert!(!is_root_id("826"));
    }

    #[test]
    fn test_credential_checks() {
        assert!(is_credential_key("POSTGRES_PASSWORD", None));
        assert!(is_credential_key("API_KEY", None));
        assert!(!is_credential_key("MAX_TOKENS", None));
        assert!(is_literal_value("my-secret-value"));
        assert!(!is_literal_value("${MIOS_SECRET}"));
        assert!(!is_literal_value("true"));
        assert!(!is_literal_value("123"));
    }

    #[test]
    fn test_law_6_privilege_enforcement() {
        let mut allowed_root = BTreeSet::new();
        allowed_root.insert("mios-ceph".to_string());
        allowed_root.insert("mios-ceph.container".to_string());

        let grandfathered_creds = BTreeSet::new();
        let secret_keys = BTreeSet::new();
        let placeholders = BTreeSet::new();
        let sidecars = BTreeMap::new();
        let ssot_exports = BTreeMap::new();

        // Positive Control: authorized container in privileged_quadlets.root allows User=0 and Group=0
        let auth_spec: toml::Value = toml::from_str(
            r#"
            [Container]
            Image = "ceph"
            User = "0"
            Group = "0"
        "#,
        )
        .unwrap();
        let auth_out = render_nested_quadlet(
            "mios-ceph",
            &auth_spec,
            "container",
            &allowed_root,
            &grandfathered_creds,
            &secret_keys,
            &placeholders,
            &ssot_exports,
            &sidecars,
        );
        assert!(
            auth_out.is_ok(),
            "Authorized container mios-ceph should succeed"
        );
        let text_out = auth_out.unwrap();
        assert!(text_out.contains("User=0") && text_out.contains("Group=0"));

        // Positive Control: unprivileged container with standard non-zero UID passes
        let unpriv_spec: toml::Value = toml::from_str(
            r#"
            [Container]
            Image = "adguard"
            User = "825"
            Group = "825"
        "#,
        )
        .unwrap();
        let unpriv_out = render_nested_quadlet(
            "mios-adguard",
            &unpriv_spec,
            "container",
            &allowed_root,
            &grandfathered_creds,
            &secret_keys,
            &placeholders,
            &ssot_exports,
            &sidecars,
        );
        assert!(
            unpriv_out.is_ok(),
            "Unprivileged container with User=825 should succeed"
        );

        // Positive Control: allowlisted container omitting User= (implicit root) passes
        let implicit_spec: toml::Value = toml::from_str(
            r#"
            [Container]
            Image = "ceph"
        "#,
        )
        .unwrap();
        let implicit_out = render_nested_quadlet(
            "mios-ceph",
            &implicit_spec,
            "container",
            &allowed_root,
            &grandfathered_creds,
            &secret_keys,
            &placeholders,
            &ssot_exports,
            &sidecars,
        );
        assert!(
            implicit_out.is_ok(),
            "Allowlisted container without User= should pass"
        );

        // Negative Control 1: Unauthorized container declaring User=0 is rejected
        let unauth_u0: toml::Value = toml::from_str(
            r#"
            [Container]
            Image = "alpine"
            User = "0"
        "#,
        )
        .unwrap();
        let err = render_nested_quadlet(
            "test-unauth-root",
            &unauth_u0,
            "container",
            &allowed_root,
            &grandfathered_creds,
            &secret_keys,
            &placeholders,
            &ssot_exports,
            &sidecars,
        );
        assert!(err.is_err(), "Unauthorized User=0 must fail");
        assert!(err.unwrap_err().contains("Law 6"));

        // Negative Control 2: Unauthorized container declaring User=root is rejected
        let unauth_uroot: toml::Value = toml::from_str(
            r#"
            [Container]
            Image = "alpine"
            User = "root"
        "#,
        )
        .unwrap();
        let err = render_nested_quadlet(
            "test-unauth-root",
            &unauth_uroot,
            "container",
            &allowed_root,
            &grandfathered_creds,
            &secret_keys,
            &placeholders,
            &ssot_exports,
            &sidecars,
        );
        assert!(err.is_err(), "Unauthorized User=root must fail");
        assert!(err.unwrap_err().contains("Law 6"));

        // Negative Control 3: Unauthorized container declaring Group=0 is rejected
        let unauth_g0: toml::Value = toml::from_str(
            r#"
            [Container]
            Image = "alpine"
            Group = "0"
            User = "1000"
        "#,
        )
        .unwrap();
        let err = render_nested_quadlet(
            "test-unauth-root",
            &unauth_g0,
            "container",
            &allowed_root,
            &grandfathered_creds,
            &secret_keys,
            &placeholders,
            &ssot_exports,
            &sidecars,
        );
        assert!(err.is_err(), "Unauthorized Group=0 must fail");
        assert!(err.unwrap_err().contains("Law 6"));

        // Negative Control 4: Un-allowlisted container declaring no User= is rejected
        let unauth_nouser: toml::Value = toml::from_str(
            r#"
            [Container]
            Image = "alpine"
        "#,
        )
        .unwrap();
        let err = render_nested_quadlet(
            "zz-planted",
            &unauth_nouser,
            "container",
            &allowed_root,
            &grandfathered_creds,
            &secret_keys,
            &placeholders,
            &ssot_exports,
            &sidecars,
        );
        assert!(
            err.is_err(),
            "Un-allowlisted container without User= must fail"
        );
        let msg = err.unwrap_err();
        assert!(msg.contains("declares no User=") && msg.contains("Law 6"));

        // Negative Control 5: Planted MIOS_ADGUARD_UID=0 alias override rejected for off-roster container
        std::env::set_var("MIOS_ADGUARD_UID", "0");
        let planted_adguard_spec: toml::Value = toml::from_str(
            r#"
            [Container]
            Image = "adguard"
            User = "${MIOS_SERVICES_ADGUARD_UID:-825}"
        "#,
        )
        .unwrap();
        let err_planted = render_nested_quadlet(
            "mios-adguard",
            &planted_adguard_spec,
            "container",
            &allowed_root,
            &grandfathered_creds,
            &secret_keys,
            &placeholders,
            &ssot_exports,
            &sidecars,
        );
        std::env::remove_var("MIOS_ADGUARD_UID");
        assert!(err_planted.is_err(), "Planted MIOS_ADGUARD_UID=0 must fail");
        assert!(err_planted.unwrap_err().contains("Law 6"));

        // Positive Control: Planted MIOS_CEPH_UID=0 alias override accepted for authorized container
        std::env::set_var("MIOS_CEPH_UID", "0");
        let planted_ceph_spec: toml::Value = toml::from_str(
            r#"
            [Container]
            Image = "ceph"
            User = "${MIOS_SERVICES_CEPH_UID:-800}"
        "#,
        )
        .unwrap();
        let ok_ceph = render_nested_quadlet(
            "mios-ceph",
            &planted_ceph_spec,
            "container",
            &allowed_root,
            &grandfathered_creds,
            &secret_keys,
            &placeholders,
            &ssot_exports,
            &sidecars,
        );
        std::env::remove_var("MIOS_CEPH_UID");
        assert!(
            ok_ceph.is_ok(),
            "Planted MIOS_CEPH_UID=0 must succeed for authorized root container"
        );
    }

    #[test]
    fn test_alias_for_var() {
        let a1 = alias_for_var("MIOS_SERVICES_ADGUARD_UID");
        assert_eq!(a1, vec!["MIOS_ADGUARD_UID".to_string()]);

        let a2 = alias_for_var("MIOS_ADGUARD_UID");
        assert_eq!(a2, vec!["MIOS_SERVICES_ADGUARD_UID".to_string()]);

        let a3 = alias_for_var("MIOS_SERVICES_ADGUARD_GID");
        assert_eq!(a3, vec!["MIOS_ADGUARD_GID".to_string()]);

        let a4 = alias_for_var("MIOS_PGVECTOR_PASS");
        assert_eq!(a4, vec!["MIOS_PG_PASS".to_string()]);

        let a5 = alias_for_var("MIOS_PG_PASS");
        assert_eq!(a5, vec!["MIOS_PGVECTOR_PASS".to_string()]);
    }

    #[test]
    fn test_law_11_secrets_enforcement() {
        let allowed_root = BTreeSet::new();
        let mut grandfathered_creds = BTreeSet::new();
        grandfathered_creds.insert(
            "usr/share/containers/systemd/mios-pgvector.container:POSTGRES_PASSWORD=mios"
                .to_string(),
        );

        let secret_keys = BTreeSet::new();
        let placeholders = BTreeSet::new();
        let sidecars = BTreeMap::new();
        let ssot_exports = BTreeMap::new();

        // Positive Control: grandfathered placeholder password literal passes
        let gf_spec: toml::Value = toml::from_str(
            r#"
            [Container]
            Image = "pgvector"
            User = "826"
            Group = "826"
            Environment = ["POSTGRES_PASSWORD=mios"]
        "#,
        )
        .unwrap();
        let gf_out = render_nested_quadlet(
            "mios-pgvector",
            &gf_spec,
            "container",
            &allowed_root,
            &grandfathered_creds,
            &secret_keys,
            &placeholders,
            &ssot_exports,
            &sidecars,
        );
        assert!(gf_out.is_ok(), "Grandfathered credential must pass");
        assert!(gf_out
            .unwrap()
            .contains("Environment=POSTGRES_PASSWORD=mios"));

        // Positive Control: secret reference via EnvironmentFile passes
        let ref_spec: toml::Value = toml::from_str(
            r#"
            [Container]
            Image = "pgvector"
            User = "826"
            Group = "826"
            EnvironmentFile = "/etc/mios/secrets.env"
        "#,
        )
        .unwrap();
        let ref_out = render_nested_quadlet(
            "mios-pgvector",
            &ref_spec,
            "container",
            &allowed_root,
            &grandfathered_creds,
            &secret_keys,
            &placeholders,
            &ssot_exports,
            &sidecars,
        );
        assert!(
            ref_out.is_ok(),
            "Secret reference via EnvironmentFile must pass"
        );
        assert!(ref_out
            .unwrap()
            .contains("EnvironmentFile=/etc/mios/secrets.env"));

        // Negative Control: Non-placeholder password literal in Environment is rejected
        let secret_spec: toml::Value = toml::from_str(
            r#"
            [Container]
            Image = "postgres"
            User = "826"
            Group = "826"
            Environment = ["POSTGRES_PASSWORD=my-super-secret-pw"]
        "#,
        )
        .unwrap();
        let err = render_nested_quadlet(
            "test-db",
            &secret_spec,
            "container",
            &allowed_root,
            &grandfathered_creds,
            &secret_keys,
            &placeholders,
            &ssot_exports,
            &sidecars,
        );
        assert!(err.is_err(), "Non-placeholder password literal must fail");
        assert!(err.unwrap_err().contains("Law 11"));

        // Negative Control: Planted MIOS_PG_PASS via alias causes non-placeholder password literal failure
        std::env::set_var("MIOS_PG_PASS", "planted-secret-123");
        let planted_pass_spec: toml::Value = toml::from_str(
            r#"
            [Container]
            Image = "pgvector"
            User = "826"
            Group = "826"
            Environment = ["POSTGRES_PASSWORD=${MIOS_PGVECTOR_PASS:-mios}"]
        "#,
        )
        .unwrap();
        let err_planted_pass = render_nested_quadlet(
            "mios-pgvector",
            &planted_pass_spec,
            "container",
            &allowed_root,
            &grandfathered_creds,
            &secret_keys,
            &placeholders,
            &ssot_exports,
            &sidecars,
        );
        std::env::remove_var("MIOS_PG_PASS");
        assert!(
            err_planted_pass.is_err(),
            "Planted MIOS_PG_PASS must fail with Law 11 error"
        );
        assert!(err_planted_pass.unwrap_err().contains("Law 11"));
    }

    /// One lane spec with two engine overlays, the shape [containers.mios-llm-heavy] uses.
    fn engine_lane() -> toml::map::Map<String, toml::Value> {
        let mut specs = toml::map::Map::new();
        specs.insert(
            "lane".to_string(),
            toml::from_str(
                r#"
            [Container]
            ContainerName = "lane"
            Environment = ["HOME=/tmp"]
            User = "826"
            [Service]
            EnvironmentFile = "/etc/mios/install.env"
            [engine]
            select = "ai.heavy_engine"
            [engine.vllm.Container]
            Environment = ["VLLM_NO_USAGE_STATS=1", "HOME=/tmp"]
            Exec = "--model /models"
            Image = "docker.io/vllm/vllm-openai:latest"
            [engine.vllm.Service]
            EnvironmentFile = ["-/run/mios/gpu-numa.env"]
            [engine.sglang.Container]
            Exec = "python3 -m sglang.launch_server --model /models"
            Image = "docker.io/lmsysorg/sglang:latest"
            [engine.sglang.Unit]
            Description = "sglang lane"
        "#,
            )
            .unwrap(),
        );
        specs
    }

    fn render_lane(specs: &toml::map::Map<String, toml::Value>) -> String {
        render_nested_quadlet(
            "lane",
            &specs["lane"],
            "container",
            &BTreeSet::new(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap()
    }

    #[test]
    fn engine_overlay_renders_the_selected_engine_only() {
        let doc: toml::Value = toml::from_str("[ai]\nheavy_engine = \"vllm\"\n").unwrap();
        let mut specs = engine_lane();
        apply_engine_overlays(&mut specs, &doc, "containers").unwrap();
        let text = render_lane(&specs);
        assert!(text.contains(
            "# Engine: vllm (selected by [ai].heavy_engine; declared engines: sglang, vllm)."
        ));
        // A list adds after the base entries, without repeating one the base has.
        assert!(text.contains("Environment=HOME=/tmp\nEnvironment=VLLM_NO_USAGE_STATS=1\nExec="));
        assert_eq!(text.matches("Environment=HOME=/tmp").count(), 1);
        // A list overlay onto a scalar base key keeps the base value first.
        assert!(text.contains(
            "EnvironmentFile=/etc/mios/install.env\nEnvironmentFile=-/run/mios/gpu-numa.env"
        ));
        assert!(text.contains("Image=docker.io/vllm/vllm-openai:latest"));
        assert!(!text.contains("sglang.launch_server"));
        assert!(
            !text.contains("[engine"),
            "the overlay table never renders: {text}"
        );

        let doc: toml::Value = toml::from_str("[ai]\nheavy_engine = \"sglang\"\n").unwrap();
        let mut specs = engine_lane();
        apply_engine_overlays(&mut specs, &doc, "containers").unwrap();
        let text = render_lane(&specs);
        assert!(text.contains("Exec=python3 -m sglang.launch_server --model /models"));
        assert!(text.contains("Image=docker.io/lmsysorg/sglang:latest"));
        // A section only the overlay declares is created.
        assert!(text.starts_with("# AI-hint") && text.contains("[Unit]\nDescription=sglang lane"));
        assert!(!text.contains("VLLM_NO_USAGE_STATS") && !text.contains("gpu-numa"));
    }

    #[test]
    fn engine_overlay_fails_on_an_unresolvable_selection() {
        let cases = [
            (
                "[ai]\nheavy_engine = \"tgi\"\n",
                "\"tgi\", which is not a declared overlay table (sglang, vllm)",
            ),
            ("[ai]\n", "that SSOT key is not declared"),
            ("[ai]\nheavy_engine = 3\n", "is not an engine name"),
        ];
        for (ssot, want) in cases {
            let doc: toml::Value = toml::from_str(ssot).unwrap();
            let mut specs = engine_lane();
            let err = apply_engine_overlays(&mut specs, &doc, "containers").unwrap_err();
            assert!(
                err.contains("[containers.lane.engine]") && err.contains(want),
                "{err}"
            );
        }
        let doc: toml::Value = toml::from_str("[ai]\nheavy_engine = \"vllm\"\n").unwrap();
        let mut specs = engine_lane();
        specs["lane"]["engine"]
            .as_table_mut()
            .unwrap()
            .remove("select");
        let err = apply_engine_overlays(&mut specs, &doc, "containers").unwrap_err();
        assert!(err.contains(".select must name the SSOT key"), "{err}");
    }

    #[test]
    fn a_spec_without_an_engine_table_is_untouched() {
        let doc: toml::Value = toml::from_str("[ai]\nheavy_engine = \"vllm\"\n").unwrap();
        let mut specs = toml::map::Map::new();
        specs.insert(
            "plain".to_string(),
            toml::from_str("[Container]\nImage = \"x/y:1\"\nUser = \"826\"\n").unwrap(),
        );
        let before = specs.clone();
        apply_engine_overlays(&mut specs, &doc, "containers").unwrap();
        assert_eq!(specs, before);
        assert_eq!(
            ssot_lookup(&doc, "ai.heavy_engine").and_then(|v| v.as_str()),
            Some("vllm")
        );
        assert!(ssot_lookup(&doc, "ai.missing").is_none());
    }

    #[test]
    fn test_user_scope_and_bootc_store() {
        let bake: toml::Value = toml::from_str(
            r#"
            additional_image_store = "/usr/lib/bootc/storage"
            firstboot_tokens = []
        "#,
        )
        .unwrap();

        let mut containers = toml::map::Map::new();
        containers.insert(
            "sys".to_string(),
            toml::from_str(
                r#"
            [Container]
            Image = "example/sys:1"
        "#,
            )
            .unwrap(),
        );
        containers.insert(
            "usr".to_string(),
            toml::from_str(
                r#"
            [Container]
            Image = "example/usr:1"
        "#,
            )
            .unwrap(),
        );

        let mut user_scope = BTreeSet::new();
        user_scope.insert("usr".to_string());

        let placeholders = BTreeSet::new();
        let ssot_exports = BTreeMap::new();
        let sidecars = BTreeMap::new();

        let res = apply_bound_image_store(
            &mut containers,
            &bake,
            &user_scope,
            &placeholders,
            &ssot_exports,
            &sidecars,
        );
        assert!(res.is_ok());

        let sys_c = containers.get("sys").unwrap().get("Container").unwrap();
        assert!(
            sys_c.get("GlobalArgs").is_some(),
            "System unit must get GlobalArgs"
        );

        let usr_c = containers.get("usr").unwrap().get("Container").unwrap();
        assert!(
            usr_c.get("GlobalArgs").is_none(),
            "User-scope unit must NOT get GlobalArgs"
        );

        // Negative Control: user-scope unit declaring the bootc store is rejected
        let mut bad_containers = toml::map::Map::new();
        bad_containers.insert(
            "usr".to_string(),
            toml::from_str(
                r#"
            [Container]
            Image = "example/usr:1"
            GlobalArgs = "--storage-opt=additionalimagestore=/usr/lib/bootc/storage"
        "#,
            )
            .unwrap(),
        );

        let bad_res = apply_bound_image_store(
            &mut bad_containers,
            &bake,
            &user_scope,
            &placeholders,
            &ssot_exports,
            &sidecars,
        );
        assert!(
            bad_res.is_err(),
            "User-scope unit declaring bootc store must fail"
        );
    }

    // The bound-store contract, kept from the retired generate-pod-quadlets.py.
    const STORE: &str = "/usr/lib/bootc/storage";
    const BAKE: &str =
        "additional_image_store = \"/usr/lib/bootc/storage\"\nfirstboot_tokens = [\"floating\"]\n";

    /// One system unit `core` running `image`, with `args` as its GlobalArgs.
    fn project(
        bake: &str,
        args: Option<toml::Value>,
        image: &str,
    ) -> (Result<(), String>, toml::map::Map<String, toml::Value>) {
        let bake: toml::Value = toml::from_str(bake).unwrap();
        let mut section = toml::map::Map::new();
        section.insert("Image".into(), toml::Value::String(image.into()));
        if let Some(args) = args {
            section.insert("GlobalArgs".into(), args);
        }
        let mut unit = toml::map::Map::new();
        unit.insert("Container".into(), toml::Value::Table(section));
        let mut containers = toml::map::Map::new();
        containers.insert("core".into(), toml::Value::Table(unit));
        let res = apply_bound_image_store(
            &mut containers,
            &bake,
            &BTreeSet::new(),
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        (res, containers)
    }

    fn global_args(containers: &toml::map::Map<String, toml::Value>) -> Option<toml::Value> {
        containers["core"]["Container"].get("GlobalArgs").cloned()
    }

    fn strings(items: &[&str]) -> toml::Value {
        toml::Value::Array(
            items
                .iter()
                .map(|s| toml::Value::String((*s).into()))
                .collect(),
        )
    }

    #[test]
    fn bound_store_preserves_other_args_and_is_idempotent() {
        let wanted = format!("--storage-opt=additionalimagestore={STORE}");
        let (res, mut containers) =
            project(BAKE, Some(strings(&["--log-level=debug"])), "example/core");
        res.unwrap();
        let expected = strings(&["--log-level=debug", &wanted]);
        assert_eq!(global_args(&containers), Some(expected.clone()));
        let bake: toml::Value = toml::from_str(BAKE).unwrap();
        let again = apply_bound_image_store(
            &mut containers,
            &bake,
            &BTreeSet::new(),
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        again.unwrap();
        assert_eq!(global_args(&containers), Some(expected));
    }

    #[test]
    fn bound_store_keeps_a_split_option_verbatim() {
        let split = toml::Value::String(format!("--storage-opt additionalimagestore={STORE}"));
        let (res, containers) = project(BAKE, Some(split.clone()), "example/core");
        res.unwrap();
        assert_eq!(global_args(&containers), Some(split));
    }

    #[test]
    fn bound_store_conflicting_or_duplicate_store_fails() {
        let dup = format!("--storage-opt=additionalimagestore={STORE}");
        for args in [
            strings(&["--storage-opt=additionalimagestore=/other"]),
            strings(&[&dup, &dup]),
        ] {
            let (res, _) = project(BAKE, Some(args), "example/core");
            assert!(res.unwrap_err().contains("conflicting"));
        }
    }

    #[test]
    fn bound_store_malformed_args_fail() {
        for args in [
            toml::Value::Integer(0),
            toml::Value::Boolean(false),
            toml::Value::Array(vec![toml::Value::Integer(0)]),
        ] {
            let (res, _) = project(BAKE, Some(args), "example/core");
            assert!(res.unwrap_err().contains("GlobalArgs must"));
        }
    }

    #[test]
    fn bound_store_never_reaches_a_floating_image() {
        let (res, containers) = project(
            BAKE,
            Some(strings(&["--log-level=debug"])),
            "example/floating",
        );
        res.unwrap();
        assert_eq!(
            global_args(&containers),
            Some(strings(&["--log-level=debug"]))
        );
        let store = toml::Value::String(format!("--storage-opt=additionalimagestore={STORE}"));
        let (res, _) = project(BAKE, Some(store), "example/floating");
        assert!(res.unwrap_err().contains("firstboot image"));
    }

    #[test]
    fn bound_store_false_settings_are_not_treated_as_missing() {
        let (res, _) = project("additional_image_store = false\n", None, "example/core");
        assert!(res.unwrap_err().contains("absolute path"));
        let bake = format!("additional_image_store = \"{STORE}\"\nfirstboot_tokens = false\n");
        let (res, _) = project(&bake, None, "example/core");
        assert!(res.unwrap_err().contains("string array"));
        // Absent and "" remain the documented way to disable the projection.
        for bake in ["", "additional_image_store = \"\"\n"] {
            let (res, containers) = project(bake, None, "example/core");
            res.unwrap();
            assert_eq!(global_args(&containers), None);
        }
    }
}
