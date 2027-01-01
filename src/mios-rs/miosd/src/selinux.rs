// AI-hint: `miosd render-selinux`: renders the build-time SELinux policy from mios.toml [selinux] (task_1643). `--emit stream` is the semanage-import stream (booleans, fcontexts, ports; one entry per line), `--emit modules --out DIR` writes mios_<name>.te per module plus required.txt, `--emit roots` lists the restorecon roots. `--apply` feeds the stream to `semanage import`, one entry per transaction; a missing semanage degrades open (exit 0).
// AI-related: usr/share/mios/mios.toml [selinux], automation/38-selinux.sh, src/mios-rs/mios-tests/src/security_accounts/program_trust.rs

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use clap::{Args, ValueEnum};
use toml::Value;

#[derive(Copy, Clone, Debug, ValueEnum)]
pub enum Emit {
    Stream,
    Modules,
    Roots,
}

#[derive(Args, Debug, Clone)]
pub struct RenderSelinuxArgs {
    /// mios.toml to read (default: the layered SSOT)
    #[arg(long)]
    pub toml: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "stream")]
    pub emit: Emit,
    /// Directory for `--emit modules`
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Apply the stream with `semanage import`, one entry per transaction
    #[arg(long)]
    pub apply: bool,
}

fn is_name(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}
fn is_type(s: &str) -> bool {
    s.ends_with("_t") && is_name(s)
}

fn strs(sel: &Value, key: &str) -> Result<Vec<String>, String> {
    let Some(v) = sel.get(key) else {
        return Ok(vec![]);
    };
    v.as_array()
        .ok_or(format!("[selinux].{key} must be an array"))?
        .iter()
        .map(|x| {
            x.as_str()
                .map(str::to_string)
                .ok_or(format!("[selinux].{key} entries must be strings"))
        })
        .collect()
}

fn tables<'a>(sel: &'a Value, key: &str) -> Result<Vec<&'a toml::Table>, String> {
    let Some(v) = sel.get(key) else {
        return Ok(vec![]);
    };
    v.as_array()
        .ok_or(format!("[selinux].{key} must be an array of tables"))?
        .iter()
        .map(|x| {
            x.as_table()
                .ok_or(format!("[selinux].{key} entries must be tables"))
        })
        .collect()
}

fn field<'a>(t: &'a toml::Table, k: &str) -> Result<&'a str, String> {
    t.get(k)
        .and_then(Value::as_str)
        .ok_or(format!("missing string field `{k}`"))
}

pub fn render_stream(sel: &Value) -> Result<String, String> {
    let mut out = String::new();
    for b in strs(sel, "booleans")? {
        if !is_name(&b) {
            return Err(format!("bad boolean {b:?}"));
        }
        out.push_str(&format!("boolean -m --on {b}\n"));
    }
    for f in tables(sel, "fcontexts")? {
        let (ty, path) = (field(f, "type")?, field(f, "path")?);
        if !is_type(ty) || !path.starts_with('/') || path.contains(['\'', '\n']) {
            return Err(format!("bad fcontext {ty} {path:?}"));
        }
        out.push_str(&format!("fcontext -a -t {ty} '{path}'\n"));
    }
    for p in tables(sel, "ports")? {
        let (ty, proto) = (field(p, "type")?, field(p, "proto")?);
        let port = p.get("port").and_then(Value::as_integer).unwrap_or(0);
        if !is_type(ty) || !matches!(proto, "tcp" | "udp") || !(1..=65535).contains(&port) {
            return Err(format!("bad port {ty} {proto} {port}"));
        }
        out.push_str(&format!("port -a -t {ty} -p {proto} {port}\n"));
    }
    Ok(out)
}

/// (name, te, required), sorted by name.
pub fn modules(sel: &Value) -> Result<Vec<(String, String, bool)>, String> {
    let Some(m) = sel.get("modules").and_then(Value::as_table) else {
        return Ok(vec![]);
    };
    let mut v = Vec::new();
    for (name, e) in m {
        if !is_name(name) {
            return Err(format!("bad module name {name:?}"));
        }
        let te = e
            .get("te")
            .and_then(Value::as_str)
            .ok_or(format!("module {name}: missing te"))?;
        if !te.contains(&format!("module mios_{name} ")) {
            return Err(format!(
                "module {name}: te does not declare `module mios_{name}`"
            ));
        }
        let req = e.get("required").and_then(Value::as_bool).unwrap_or(false);
        v.push((name.clone(), te.trim_matches('\n').to_string() + "\n", req));
    }
    Ok(v)
}

fn load(toml_path: Option<&Path>) -> Result<Value, String> {
    let read = |path: &Path| -> Result<Option<Value>, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let doc: Value = text
            .parse()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(doc.get("selinux").cloned())
    };
    if let Some(p) = toml_path {
        return read(p)?.ok_or_else(|| format!("{}: [selinux] is missing", p.display()));
    }
    // Layered overlay: the first layer that defines [selinux] wins.
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    for p in [
        home.join(".config/mios/mios.toml"),
        "/etc/mios/mios.toml".into(),
        "/usr/share/mios/mios.toml".into(),
    ] {
        if p.is_file() {
            if let Some(v) = read(&p)? {
                return Ok(v);
            }
        }
    }
    Err("no mios.toml layer defines [selinux]".into())
}

fn on_path(tool: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(tool).is_file()))
        .unwrap_or(false)
}

/// Returns the number of entries the loaded policy did not take. Missing semanage degrades open.
fn apply(stream: &str) -> Result<usize, String> {
    if !on_path("semanage") {
        eprintln!("[miosd] render-selinux: semanage not installed; skipping policy import");
        return Ok(0);
    }
    let mut failed = 0;
    for line in stream.lines().filter(|l| !l.is_empty()) {
        let mut child = Command::new("semanage")
            .arg("import")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("semanage: {e}"))?;
        writeln!(child.stdin.take().ok_or("semanage stdin")?, "{line}")
            .map_err(|e| e.to_string())?;
        let o = child.wait_with_output().map_err(|e| e.to_string())?;
        if !o.status.success() {
            let err = String::from_utf8_lossy(&o.stderr);
            eprintln!(
                "[miosd] semanage: '{line}' not applied: {}",
                err.lines().last().unwrap_or("")
            );
            failed += 1;
        }
    }
    Ok(failed)
}

pub fn run(a: RenderSelinuxArgs) -> Result<(), String> {
    let sel = load(a.toml.as_deref())?;
    if a.apply {
        let failed = apply(&render_stream(&sel)?)?;
        println!("{failed}");
        return Ok(());
    }
    match a.emit {
        Emit::Stream => print!("{}", render_stream(&sel)?),
        Emit::Roots => {
            for r in strs(&sel, "restorecon_roots")? {
                println!("{r}");
            }
        }
        Emit::Modules => {
            let dir = a.out.ok_or("--emit modules needs --out DIR")?;
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let mut required = String::new();
            for (name, te, req) in modules(&sel)? {
                std::fs::write(dir.join(format!("mios_{name}.te")), te)
                    .map_err(|e| e.to_string())?;
                if req {
                    required.push_str(&format!("{name}\n"));
                }
            }
            std::fs::write(dir.join("required.txt"), required).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_bad_entries() {
        for (entry, want) in [
            ("booleans = ['a_1']", Ok("boolean -m --on a_1\n")),
            ("booleans = ['x; rm -rf /']", Err("bad boolean")),
            (
                "fcontexts = [{ type = 'a_t', path = '/a' }]",
                Ok("fcontext -a -t a_t '/a'\n"),
            ),
            (
                "fcontexts = [{ type = 'x', path = '/a' }]",
                Err("bad fcontext"),
            ),
            (
                "fcontexts = [{ type = 'a_t', path = 'a' }]",
                Err("bad fcontext"),
            ),
            (
                "fcontexts = [{ type = 'a_t', path = \"/a'b\" }]",
                Err("bad fcontext"),
            ),
            (
                "ports = [{ type = 'a_t', proto = 'udp', port = 65535 }]",
                Ok("port -a -t a_t -p udp 65535\n"),
            ),
            (
                "ports = [{ type = 'a_t', proto = 'sctp', port = 1 }]",
                Err("bad port"),
            ),
            (
                "ports = [{ type = 'a_t', proto = 'tcp', port = 70000 }]",
                Err("bad port"),
            ),
        ] {
            let got = render_stream(&entry.parse().unwrap());
            match want {
                Ok(line) => assert_eq!(got.as_deref(), Ok(line)),
                Err(why) => assert!(got.unwrap_err().starts_with(why), "{entry}"),
            }
        }
    }
}
