// AI-hint: Windows/WSL quadlet projection: renders usr/share/mios/windows/quadlets/* from [containers.*]/[networks.*] plus the [windows_quadlets.*] platform overlay.
// AI-related: usr/share/mios/mios.toml, tests/test-task-1997-generate-windows-wsl-quadlet.py
//! The Windows quadlet tree is a projection of the same SSOT as the Linux one.
//! A `[windows_quadlets.<name>]` spec names its source table, the keys it
//! inherits verbatim and the platform overlay (`overlay.<Section>`) that is the
//! only place the two renders may differ. `${PORT_KEY}` becomes a
//! `${PORT_KEY:-literal}` float; the image comes from the declared engine.

use crate::UnitGenError;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use toml::Value;

const SECTIONS: [&str; 5] = ["Unit", "Container", "Network", "Service", "Install"];

fn bad(msg: String) -> UnitGenError {
    UnitGenError::GoldenMaster(format!("windows_quadlets: {msg}"))
}

fn values(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().flat_map(values).collect(),
        Value::String(s) => vec![s.clone()],
        other => vec![other.to_string()],
    }
}

/// Render every `[windows_quadlets.*]` file: published path -> body.
pub fn render_windows_quadlets(ssot: &str) -> Result<BTreeMap<String, String>, UnitGenError> {
    let doc: Value = toml::from_str(ssot)?;
    let specs = doc
        .get("windows_quadlets")
        .and_then(Value::as_table)
        .ok_or_else(|| bad("no [windows_quadlets.*] declared".into()))?;
    let mut out = BTreeMap::new();
    for (name, spec) in specs {
        let get = |k: &str| spec.get(k).and_then(Value::as_str);
        let file = get("file").ok_or_else(|| bad(format!("{name}: file missing")))?;
        let source = get("source").ok_or_else(|| bad(format!("{name}: source missing")))?;
        let (kind, item) = source
            .split_once('.')
            .ok_or_else(|| bad(format!("{name}: source {source:?} is not kind.name")))?;
        let src = doc
            .get(kind)
            .and_then(|k| k.get(item))
            .ok_or_else(|| bad(format!("{name}: [{source}] not in SSOT")))?;
        // Float the port: ${KEY} -> ${KEY:-literal}; an existing float is untouched.
        let float = |s: &str| match (get("port_key"), get("port_fallback")) {
            (Some(k), Some(d)) => s.replace(&format!("${{{k}}}"), &format!("${{{k}:-{d}}}")),
            _ => s.to_string(),
        };
        let mut body = get("header").unwrap_or("").to_string();
        for sec in SECTIONS {
            let mut lines: Vec<(String, String)> = Vec::new();
            let inherit = spec
                .get("inherit")
                .and_then(|i| i.get(sec))
                .map(values)
                .unwrap_or_default();
            for key in inherit {
                let from = if key == "Image" {
                    let eng = get("image_engine").ok_or_else(|| {
                        bad(format!("{name}: inherits Image without image_engine"))
                    })?;
                    src.get("engine")
                        .and_then(|e| e.get(eng))
                        .and_then(|e| e.get(sec))
                } else {
                    src.get(sec)
                }
                .and_then(|t| t.get(&key))
                .ok_or_else(|| bad(format!("{name}: [{source}].{sec}.{key} not in SSOT")))?;
                for v in values(from) {
                    lines.push((key.clone(), float(&v)));
                }
            }
            if let Some(t) = spec
                .get("overlay")
                .and_then(|o| o.get(sec))
                .and_then(Value::as_table)
            {
                for (k, v) in t {
                    for s in values(v) {
                        lines.push((k.clone(), float(&s)));
                    }
                }
            }
            if sec == "Container" {
                if let Some(ld) = get("wsl_ld_library_path") {
                    lines.push(("Environment".into(), format!("LD_LIBRARY_PATH={ld}")));
                }
            }
            if lines.is_empty() {
                continue;
            }
            body.push_str(&format!("[{sec}]\n"));
            for (k, v) in lines {
                body.push_str(&format!("{k}={v}\n"));
            }
            body.push('\n');
        }
        out.insert(file.to_string(), body.trim_end().to_string() + "\n");
    }
    Ok(out)
}

/// Compare (or with `write`, rewrite) the tree. Returns the paths that differ.
pub fn project_windows_quadlets(root: &Path, write: bool) -> Result<Vec<String>, UnitGenError> {
    let ssot = fs::read_to_string(root.join("usr/share/mios/mios.toml"))?;
    let mut changed = Vec::new();
    for (file, body) in render_windows_quadlets(&ssot)? {
        let path = root.join(&file);
        if fs::read_to_string(&path).ok().as_deref() == Some(body.as_str()) {
            continue;
        }
        if write {
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir)?;
            }
            fs::write(&path, &body)?;
        }
        changed.push(file);
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SSOT: &str = r#"
[containers.c.Container]
Exec = "run --listen :${P}"
Image = "x"
[containers.c.engine.cuda.Container]
Image = "${I:-img:cuda}"
[windows_quadlets.c]
source = "containers.c"
file = "w/c.container"
image_engine = "cuda"
port_key = "P"
port_fallback = "9"
wsl_ld_library_path = "/usr/lib/wsl/lib"
inherit = { Container = ["Image", "Exec"] }
[windows_quadlets.c.overlay.Container]
Network = "host"
"#;

    #[test]
    fn renders_float_image_port_and_wsl_overlay() {
        let b = &render_windows_quadlets(SSOT).unwrap()["w/c.container"];
        assert_eq!(
            b,
            "[Container]\nImage=${I:-img:cuda}\nExec=run --listen :${P:-9}\nNetwork=host\nEnvironment=LD_LIBRARY_PATH=/usr/lib/wsl/lib\n"
        );
    }

    #[test]
    fn rejects_missing_source_and_unknown_inherited_key() {
        assert!(
            render_windows_quadlets(&SSOT.replace("containers.c\"", "containers.zz\"")).is_err()
        );
        assert!(render_windows_quadlets(&SSOT.replace("\"Exec\"]", "\"Nope\"]")).is_err());
        assert!(render_windows_quadlets("[x]\na=1\n").is_err());
    }
}
