// AI-hint: Fast native static CLI for querying the layered mios.toml SSOT.
// AI-related: usr/libexec/mios/mios-toml-get, usr/lib/mios/mios_toml.py
// AI-functions: main, get_section, format_scalar, merged_for_caller, run

use std::env;
use std::fs;
use std::path::Path;
use std::process::ExitCode;
use toml::Value;

const USAGE: &str = "usage: mios-toml-get [--vendor] <section[.sub]> <key> [default]   # scalar\n       mios-toml-get [--vendor] --section <a.b>                    # sub-table as JSON\n       mios-toml-get [--vendor] --dump <a.b> <key> [<key> ...]     # k=v lines\n       mios-toml-get [--vendor] hermes-config --src <in> --dst <out> [--endpoint <url>] [--model <name>]\n";

fn get_section<'a>(data: &'a Value, path: &str) -> Option<&'a toml::Table> {
    let mut current = data;
    for part in path.split('.') {
        match current {
            Value::Table(t) => {
                current = t.get(part)?;
            }
            _ => return None,
        }
    }
    current.as_table()
}

fn format_scalar(v: Option<&Value>) -> String {
    match v {
        None => String::new(),
        Some(Value::Boolean(b)) => {
            if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        Some(Value::String(s)) => s.clone(),
        Some(Value::Integer(i)) => i.to_string(),
        Some(Value::Float(f)) => f.to_string(),
        Some(Value::Datetime(dt)) => dt.to_string(),
        Some(Value::Array(_) | Value::Table(_)) => {
            serde_json::to_string(v.unwrap()).unwrap_or_default()
        }
    }
}

fn load_vendor_data(root: Option<&Path>) -> Result<Value, String> {
    let (vendor_path, _, _, _, _, _) = mios_resolver::layers::resolve_tier_dirs(root);
    if vendor_path.is_file() {
        let text = fs::read_to_string(&vendor_path)
            .map_err(|e| format!("cannot read {}: {}", vendor_path.display(), e))?;
        text.parse::<Value>()
            .map_err(|e| format!("cannot parse {}: {}", vendor_path.display(), e))
    } else {
        Ok(Value::Table(toml::Table::new()))
    }
}

/// Every tier this caller may read. An account that is refused a host-tier fragment (secrets, root:mios-ai 0640) still
/// gets every other value, and stderr names what it skipped: the strict merge alone failed on that one file and left
/// the caller with nothing, so a person's terminal read every key as "" and never started.
fn merged_for_caller(root: Option<&Path>) -> Value {
    match mios_resolver::resolve_merged(root, false) {
        Ok(merged) => merged,
        Err(strict) => match mios_resolver::resolve_merged_readable(root, false) {
            Ok((merged, refused)) => {
                for path in refused {
                    eprintln!("mios-toml-get: skipped {} (not readable by this account)", path.display());
                }
                merged
            }
            Err(_) => {
                eprintln!("mios-toml-get: {strict}");
                Value::Table(toml::Table::new())
            }
        },
    }
}

pub fn run(args: &[String]) -> Result<String, (String, u8)> {
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        return Err((USAGE.to_string(), 2));
    }

    let mut use_vendor = false;
    let mut rest = args;

    if rest[0] == "--vendor" {
        use_vendor = true;
        rest = &rest[1..];
    }

    if rest.is_empty() {
        return Err((
            "mios-toml-get: missing arguments after --vendor\n".to_string(),
            2,
        ));
    }

    let root_env = env::var("MIOS_TOML_ROOT").ok();
    let root_path = root_env.as_ref().map(Path::new);

    let data = if use_vendor {
        load_vendor_data(root_path).unwrap_or_else(|_| Value::Table(toml::Table::new()))
    } else {
        merged_for_caller(root_path)
    };

    if rest[0] == "--section" {
        if rest.len() < 2 {
            return Err(("mios-toml-get --section needs a section\n".to_string(), 2));
        }
        let sect = get_section(&data, &rest[1]);
        let json_str = match sect {
            Some(table) => serde_json::to_string(table).unwrap_or_else(|_| "{}".to_string()),
            None => "{}".to_string(),
        };
        return Ok(json_str);
    }

    if rest[0] == "hermes-config" {
        return run_hermes_config(&data, &rest[1..]);
    }

    if rest[0] == "--dump" {
        if rest.len() < 3 {
            return Err((
                "mios-toml-get --dump needs a section + at least one key\n".to_string(),
                2,
            ));
        }
        let sect = get_section(&data, &rest[1]);
        let mut lines = Vec::new();
        for key in &rest[2..] {
            let val = sect.and_then(|t| t.get(key));
            lines.push(format!("{}={}", key, format_scalar(val)));
        }
        return Ok(lines.join("\n"));
    }

    if rest.len() < 2 {
        return Err(("mios-toml-get needs <section> <key>\n".to_string(), 2));
    }

    let section_name = &rest[0];
    let key_name = &rest[1];
    let default_val = if rest.len() > 2 { rest[2].as_str() } else { "" };

    let sect = get_section(&data, section_name);
    let val = sect.and_then(|t| t.get(key_name));

    match val {
        Some(v) => Ok(format_scalar(Some(v))),
        None => Ok(default_val.to_string()),
    }
}

fn render_hermes_thin_client(src_yaml: &str, endpoint: &str, model: &str) -> String {
    let ep = endpoint.trim_end_matches('/');
    let mut out: Vec<String> = Vec::new();
    let mut section = "";
    let mut in_fallback = false;
    let mut saw_model = false;
    let mut saw_toolsets = false;
    let mut saw_custom_providers = false;
    let mut has_orchestrator_provider = false;

    for raw in src_yaml.lines() {
        let trimmed = raw.trim();
        let is_top = !raw.is_empty() && !raw.starts_with(' ') && !raw.starts_with('#');
        if is_top {
            if section == "custom_providers" && !has_orchestrator_provider {
                out.push("  - name: mios-orchestrator".to_string());
                out.push(format!("    base_url: {ep}"));
                out.push("    api_key: \"\"".to_string());
                has_orchestrator_provider = true;
            }
            in_fallback = false;
            if trimmed.starts_with("model:") {
                section = "model";
                saw_model = true;
                out.push("model:".to_string());
                out.push("  provider: custom:mios-orchestrator".to_string());
                out.push(format!("  default: {model}"));
                out.push(format!("  base_url: {ep}"));
                out.push("  api_key: \"\"".to_string());
                continue;
            } else if trimmed.starts_with("toolsets:") {
                section = "toolsets";
                saw_toolsets = true;
                out.push("toolsets: []".to_string());
                continue;
            } else if trimmed.starts_with("custom_providers:") {
                section = "custom_providers";
                saw_custom_providers = true;
                out.push("custom_providers:".to_string());
                continue;
            } else if trimmed.starts_with("mcp_servers:") {
                section = "mcp_servers";
            } else {
                section = "";
            }
        } else {
            if section == "model" {
                if trimmed.starts_with("fallback_model:") {
                    in_fallback = true;
                    continue;
                }
                if in_fallback {
                    continue;
                }
                if trimmed.starts_with("provider:")
                    || trimmed.starts_with("default:")
                    || trimmed.starts_with("base_url:")
                    || trimmed.starts_with("api_key:")
                {
                    continue;
                }
            } else if section == "toolsets" {
                continue;
            } else if section == "custom_providers" {
                if trimmed.contains("mios-orchestrator") {
                    has_orchestrator_provider = true;
                }
            } else if section == "mcp_servers" && trimmed.starts_with("enabled:") {
                continue;
            }
        }
        out.push(raw.to_string());
    }

    if section == "custom_providers" && !has_orchestrator_provider {
        out.push("  - name: mios-orchestrator".to_string());
        out.push(format!("    base_url: {ep}"));
        out.push("    api_key: \"\"".to_string());
        has_orchestrator_provider = true;
    }
    if !saw_model {
        out.push("model:".to_string());
        out.push("  provider: custom:mios-orchestrator".to_string());
        out.push(format!("  default: {model}"));
        out.push(format!("  base_url: {ep}"));
        out.push("  api_key: \"\"".to_string());
    }
    if !saw_custom_providers {
        out.push("custom_providers:".to_string());
        out.push("  - name: mios-orchestrator".to_string());
        out.push(format!("    base_url: {ep}"));
        out.push("    api_key: \"\"".to_string());
    } else if !has_orchestrator_provider {
        out.push("  - name: mios-orchestrator".to_string());
        out.push(format!("    base_url: {ep}"));
        out.push("    api_key: \"\"".to_string());
    }
    if !saw_toolsets {
        out.push("toolsets: []".to_string());
    }
    let mut rendered = out.join("\n");
    rendered.push('\n');
    rendered
}

fn run_hermes_config(data: &Value, args: &[String]) -> Result<String, (String, u8)> {
    let mut src: Option<String> = None;
    let mut dst: Option<String> = None;
    let mut endpoint: Option<String> = None;
    let mut model: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--src" if i + 1 < args.len() => {
                src = Some(args[i + 1].clone());
                i += 2;
            }
            "--dst" if i + 1 < args.len() => {
                dst = Some(args[i + 1].clone());
                i += 2;
            }
            "--endpoint" if i + 1 < args.len() => {
                endpoint = Some(args[i + 1].clone());
                i += 2;
            }
            "--model" if i + 1 < args.len() => {
                model = Some(args[i + 1].clone());
                i += 2;
            }
            other => {
                return Err((
                    format!("mios-toml-get hermes-config: unknown argument {other}\n"),
                    2,
                ));
            }
        }
    }
    let src_path = src.ok_or_else(|| {
        (
            "mios-toml-get hermes-config: --src <path> is required\n".to_string(),
            2,
        )
    })?;
    let dst_path = dst.ok_or_else(|| {
        (
            "mios-toml-get hermes-config: --dst <path> is required\n".to_string(),
            2,
        )
    })?;
    let ai_sect = get_section(data, "ai");
    let ep = endpoint
        .or_else(|| {
            ai_sect
                .and_then(|t| t.get("endpoint"))
                .map(|v| format_scalar(Some(v)))
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "http://127.0.0.1:8780/v1".to_string());
    let mdl = model
        .or_else(|| {
            ai_sect
                .and_then(|t| t.get("model"))
                .map(|v| format_scalar(Some(v)))
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "mios-auto".to_string());
    let src_text = fs::read_to_string(&src_path).map_err(|e| {
        (
            format!("mios-toml-get hermes-config: cannot read {src_path}: {e}\n"),
            1,
        )
    })?;
    let rendered = render_hermes_thin_client(&src_text, &ep, &mdl);
    let tmp = format!("{dst_path}.tmp.{}", std::process::id());
    fs::write(&tmp, rendered.as_bytes()).map_err(|e| {
        (
            format!("mios-toml-get hermes-config: cannot write {tmp}: {e}\n"),
            1,
        )
    })?;
    fs::rename(&tmp, &dst_path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        (
            format!("mios-toml-get hermes-config: cannot rename to {dst_path}: {e}\n"),
            1,
        )
    })?;
    Ok("ok".to_string())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(output) => {
            println!("{}", output);
            ExitCode::from(0)
        }
        Err((err_msg, code)) => {
            eprint!("{}", err_msg);
            ExitCode::from(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_scalar() {
        assert_eq!(format_scalar(None), "");
        assert_eq!(format_scalar(Some(&Value::Boolean(true))), "true");
        assert_eq!(format_scalar(Some(&Value::Boolean(false))), "false");
        assert_eq!(format_scalar(Some(&Value::Integer(42))), "42");
        assert_eq!(
            format_scalar(Some(&Value::String("hello".to_string()))),
            "hello"
        );
    }

    #[test]
    fn test_get_section_and_values() {
        let toml_str = r#"
            [meta]
            mios_version = "0.3.0"
            debug = false

            [ports]
            llm_light = 8500
            services = ["a", "b"]

            [nested.sub]
            target = "seat"
        "#;
        let data: Value = toml_str.parse().unwrap();

        let sec = get_section(&data, "meta").unwrap();
        assert_eq!(sec.get("mios_version").unwrap().as_str().unwrap(), "0.3.0");

        let nested_sec = get_section(&data, "nested.sub").unwrap();
        assert_eq!(nested_sec.get("target").unwrap().as_str().unwrap(), "seat");

        assert!(get_section(&data, "absent").is_none());
    }

    #[test]
    fn test_run_help() {
        let (msg, code) = run(&["--help".to_string()]).unwrap_err();
        assert_eq!(code, 2);
        assert!(msg.starts_with("usage: mios-toml-get"));
    }

    #[test]
    fn test_run_missing_args() {
        let (msg, code) = run(&["meta".to_string()]).unwrap_err();
        assert_eq!(code, 2);
        assert!(msg.contains("needs <section> <key>"));
    }

    #[test]
    fn test_run_dump_missing_args() {
        let (msg, code) = run(&["--dump".to_string(), "meta".to_string()]).unwrap_err();
        assert_eq!(code, 2);
        assert!(msg.contains("--dump needs a section + at least one key"));
    }
}
