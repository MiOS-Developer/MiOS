// AI-hint: Typed port/string/endpoint lookups for services; the layered SSOT is read through mios-resolver, never a private loader.
// AI-related: tools/native/mios-resolver/src/tolerant.rs, usr/share/mios/mios.toml
//! Environment first, then the resolver's merged SSOT. Law 5: no vendor cloud endpoint.

use std::path::PathBuf;

pub const FORBIDDEN_CLOUD_URLS: &[&str] = &[
    "api.openai.com",
    "generativelanguage.googleapis.com",
    "api.anthropic.com",
];

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("SSOT file not found: {0}")]
    NotFound(String),
    #[error("Failed to parse SSOT TOML: {0}")]
    ParseError(String),
    #[error("Missing required SSOT key: {0}")]
    MissingKey(String),
    #[error("Invalid port value for key '{key}': {value}")]
    InvalidPort { key: String, value: String },
    #[error("Forbidden vendor cloud endpoint detected in violation of Law 5: {0}")]
    ForbiddenCloudEndpoint(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

/// Asserts that a URL does not reference prohibited vendor cloud APIs (Law 5).
pub fn validate_no_cloud_endpoints(url: &str) -> Result<(), ConfigError> {
    for forbidden in FORBIDDEN_CLOUD_URLS {
        if url.contains(forbidden) {
            return Err(ConfigError::ForbiddenCloudEndpoint(forbidden.to_string()));
        }
    }
    Ok(())
}

/// The merged layered SSOT, through the resolver.
fn merged() -> Result<toml::Value, ConfigError> {
    // The resolver merges no layers into an empty table; a caller must not take that for a missing key.
    if mios_resolver::layers::resolve_layer_paths(None).is_empty() {
        find_ssot_path()?;
    }
    mios_resolver::resolve_merged(None, false).map_err(|e| match e {
        mios_resolver::error::ResolverError::Located(_) => ConfigError::ParseError(e.to_string()),
        other => ConfigError::NotFound(other.to_string()),
    })
}

/// The vendor tier path the resolver would read, for callers that report it.
pub fn find_ssot_path() -> Result<PathBuf, ConfigError> {
    let (vendor, ..) = mios_resolver::layers::resolve_tier_dirs(None);
    if vendor.is_file() {
        Ok(vendor)
    } else {
        Err(ConfigError::NotFound(
            "usr/share/mios/mios.toml not found".into(),
        ))
    }
}

/// Resolves a typed port (1..=65535) from the environment or the `[ports]` table.
pub fn require_port(key: &str) -> Result<u16, ConfigError> {
    let lookup_key = key
        .strip_prefix("MIOS_PORTS_")
        .or_else(|| key.strip_prefix("MIOS_PORT_"))
        .unwrap_or(key)
        .trim_start_matches("ports.")
        .replace(['.', '-'], "_");
    let suffix = lookup_key.to_uppercase();
    let input = std::env::var(format!("MIOS_PORTS_{suffix}"))
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var(format!("MIOS_PORT_{suffix}")).ok());
    let invalid = |value: String| ConfigError::InvalidPort {
        key: key.to_string(),
        value,
    };
    if let Some(val) = input.filter(|v| !v.trim().is_empty()) {
        let parsed: i64 = val.trim().parse().map_err(|_| invalid(val.clone()))?;
        return if (1..=65535).contains(&parsed) {
            Ok(parsed as u16)
        } else {
            Err(invalid(val))
        };
    }
    let doc = merged()?;
    let ports = doc
        .get("ports")
        .and_then(|v| v.as_table())
        .ok_or_else(|| ConfigError::MissingKey("ports".into()))?;
    let raw = match ports
        .get(&lookup_key.to_lowercase())
        .or_else(|| ports.get(key))
    {
        Some(toml::Value::Integer(i)) => *i,
        Some(toml::Value::String(s)) => s.parse::<i64>().map_err(|_| invalid(s.clone()))?,
        Some(other) => return Err(invalid(other.to_string())),
        None => return Err(ConfigError::MissingKey(key.to_string())),
    };
    let effective = raw + mios_resolver::stack_offset_of(&doc);
    if !(1..=65535).contains(&effective) {
        return Err(invalid(effective.to_string()));
    }
    Ok(effective as u16)
}

/// Resolves a string value from the environment or a dotted path in the SSOT.
pub fn require_str(key: &str) -> Result<String, ConfigError> {
    let env_var = format!("MIOS_{}", key.to_uppercase().replace(['.', '-'], "_"));
    for name in [env_var.as_str(), key] {
        if let Ok(v) = std::env::var(name) {
            if !v.is_empty() {
                return Ok(v);
            }
        }
    }
    let doc = merged()?;
    let mut current = &doc;
    for part in key.split('.') {
        current = current
            .as_table()
            .and_then(|t| t.get(part))
            .ok_or_else(|| ConfigError::MissingKey(key.to_string()))?;
    }
    Ok(match current {
        toml::Value::String(s) => s.clone(),
        other => other.to_string(),
    })
}

/// Resolves the unified local AI endpoint, strictly enforcing Law 5.
pub fn resolve_ai_endpoint() -> Result<String, ConfigError> {
    if let Ok(ep) = std::env::var("MIOS_AI_ENDPOINT") {
        if !ep.trim().is_empty() {
            validate_no_cloud_endpoints(&ep)?;
            return Ok(ep.trim().to_string());
        }
    }
    let port = require_port("llm_light").unwrap_or(8500);
    let endpoint = format!("http://127.0.0.1:{port}/v1");
    validate_no_cloud_endpoints(&endpoint)?;
    Ok(endpoint)
}

/// Resolves a general endpoint, ensuring zero cloud URLs.
pub fn resolve_endpoint(key: &str) -> Result<String, ConfigError> {
    if key == "ai" || key == "MIOS_AI_ENDPOINT" {
        return resolve_ai_endpoint();
    }
    let endpoint = require_str(key)?;
    validate_no_cloud_endpoints(&endpoint)?;
    Ok(endpoint)
}
