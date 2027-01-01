// AI-hint: `miosd render-cdi --phase spec|passthrough|refresh|vm-gating|all`: the native body of automation/23, 25, 26 and 27. `spec` renders deterministic CDI YAML per [gpu.cdi.<vendor>] (kind/name from `device`, nodes from [gpu.render_cdi.<vendor>]) by wrapping the vendor tool with record/replay (`--replay DIR` never executes, `--record DIR` saves the tool output) and falling back to an SSOT-synthesised spec, then to nothing (a GPU-less build succeeds). The other phases enable the units, modules and chmods named in [gpu.render_cdi.*].
// AI-related: usr/share/mios/mios.toml [gpu.cdi], [gpu.render_cdi], automation/23-gpu-passthrough.sh, automation/25-gpu-cdi-toolkits.sh, automation/26-nvidia-cdi-refresh.sh, automation/27-vm-gating.sh, src/mios-rs/miosd/tests/render_cdi.rs, src/mios-rs/miosd/tests/fixtures/cdi

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Args;
use toml::Value;

#[derive(Args, Debug, Clone)]
pub struct RenderCdiArgs {
    /// Target root (the image rootfs during a build, `/` on a host)
    #[arg(long, default_value = "/")]
    pub root: PathBuf,
    #[arg(long, default_value = "all", value_parser = ["spec", "passthrough", "refresh", "vm-gating", "all"])]
    pub phase: String,
    /// Restrict `spec` to one [gpu.cdi.<vendor>]
    #[arg(long)]
    pub vendor: Option<String>,
    /// Read recorded tool output from DIR/<tool>.cdi.out instead of running the tool
    #[arg(long)]
    pub replay: Option<PathBuf>,
    /// Save live tool output to DIR/<tool>.cdi.out
    #[arg(long)]
    pub record: Option<PathBuf>,
    /// Print the spec to stdout instead of writing it under the spec directory
    #[arg(long)]
    pub stdout: bool,
    /// Report what the unit/module phases would do without touching the root
    #[arg(long)]
    pub dry_run: bool,
}

trait Pointer {
    fn pointer(&self, path: &str) -> Option<&Value>;
}

impl Pointer for Value {
    /// `/a/b/c` table walk (toml::Value has no JSON-pointer lookup).
    fn pointer(&self, path: &str) -> Option<&Value> {
        path.split('/')
            .filter(|k| !k.is_empty())
            .try_fold(self, |v, k| v.get(k))
    }
}

fn merge(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Table(b), Value::Table(o)) => {
            for (k, v) in o {
                match b.get_mut(&k) {
                    Some(slot) => merge(slot, v),
                    None => {
                        b.insert(k, v);
                    }
                }
            }
        }
        (slot, v) => *slot = v,
    }
}

/// Layered mios.toml under `root`: vendor < host (`/etc/mios`).
pub fn load_ssot(root: &Path) -> Result<Value, String> {
    let mut merged = Value::Table(Default::default());
    for rel in ["usr/share/mios/mios.toml", "etc/mios/mios.toml"] {
        let p = root.join(rel);
        if let Ok(text) = fs::read_to_string(&p) {
            let v: Value = toml::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?;
            merge(&mut merged, v);
        }
    }
    Ok(merged)
}

fn strs(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn text(v: Option<&Value>, default: &str) -> String {
    v.and_then(Value::as_str).unwrap_or(default).to_string()
}

fn quote(s: &str) -> String {
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-:=".contains(c))
        && !s.is_empty()
    {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// `nvidia.com/gpu=all` -> ("nvidia.com/gpu", "all")
pub fn split_device(device: &str) -> Result<(String, String), String> {
    match device.split_once('=') {
        Some((k, n)) if k.contains('/') && !n.is_empty() => Ok((k.to_string(), n.to_string())),
        _ => Err(format!(
            "CDI device `{device}` is not vendor.tld/class=name"
        )),
    }
}

/// Deterministic spec: sorted, de-duplicated nodes and mounts, fixed key order.
pub fn synth_spec(
    version: &str,
    device: &str,
    nodes: &[String],
    mounts: &[String],
) -> Result<String, String> {
    let (kind, name) = split_device(device)?;
    let mut nodes = nodes.to_vec();
    nodes.sort();
    nodes.dedup();
    let mut mounts = mounts.to_vec();
    mounts.sort();
    mounts.dedup();
    let mut y = format!(
        "---\ncdiVersion: {}\nkind: {}\ndevices:\n  - name: {}\n    containerEdits:\n",
        quote(version),
        quote(&kind),
        quote(&name)
    );
    y.push_str("      deviceNodes:\n");
    for n in &nodes {
        y.push_str(&format!("        - path: {}\n", quote(n)));
    }
    if !mounts.is_empty() {
        y.push_str("      mounts:\n");
        for m in &mounts {
            y.push_str(&format!(
                "        - hostPath: {p}\n          containerPath: {p}\n          options: [ro, nosuid, nodev, bind]\n",
                p = quote(m)
            ));
        }
    }
    Ok(y)
}

/// Normalise recorded/live tool output so replay and live runs are byte-comparable.
pub fn canonical(raw: &str) -> String {
    let body: Vec<&str> = raw.lines().map(str::trim_end).collect();
    let mut s = body.join("\n").trim_matches('\n').to_string();
    if !s.starts_with("---") {
        s = format!("---\n{s}");
    }
    s.push('\n');
    s
}

fn ctk_args(tool: &str, device_kind_vendor: &str) -> Vec<String> {
    let _ = device_kind_vendor;
    if tool.ends_with("nvidia-ctk") {
        ["cdi", "generate", "--format=yaml", "--output=-"]
            .map(String::from)
            .to_vec()
    } else {
        Vec::new()
    }
}

fn find_tool(tool: &str) -> Option<PathBuf> {
    if tool.is_empty() {
        return None;
    }
    if tool.contains('/') {
        let p = PathBuf::from(tool);
        return p.is_file().then_some(p);
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| d.join(tool))
            .find(|p| p.is_file())
    })
}

pub struct Spec {
    pub vendor: String,
    pub file: String,
    pub yaml: String,
    pub source: &'static str,
}

/// Replay, then live tool, then SSOT synthesis, then None (no GPU: not an error).
pub fn render_vendor(
    root: &Path,
    ssot: &Value,
    vendor: &str,
    a: &RenderCdiArgs,
) -> Result<Option<Spec>, String> {
    let cdi = ssot
        .pointer(&format!("/gpu/cdi/{vendor}"))
        .ok_or_else(|| format!("no [gpu.cdi.{vendor}]"))?;
    let rc = ssot.pointer(&format!("/gpu/render_cdi/{vendor}"));
    let device = text(cdi.get("device"), "");
    split_device(&device)?;
    let version = text(ssot.pointer("/gpu/render_cdi/cdi_version"), "0.5.0");
    let file = text(rc.and_then(|r| r.get("file")), &format!("{vendor}.yaml"));
    let tool = text(rc.and_then(|r| r.get("tool")), "");
    let recorded = a.replay.as_ref().map(|d| {
        d.join(format!(
            "{}.cdi.out",
            tool.rsplit('/').next().unwrap_or(&tool)
        ))
    });
    let done = |yaml: String, source| {
        Ok(Some(Spec {
            vendor: vendor.into(),
            file: file.clone(),
            yaml,
            source,
        }))
    };
    if let Some(p) = &recorded {
        if let Ok(raw) = fs::read_to_string(p) {
            return done(canonical(&raw), "replay");
        }
    } else if root == Path::new("/") {
        if let Some(bin) = find_tool(&tool) {
            let out = Command::new(&bin).args(ctk_args(&tool, vendor)).output();
            if let Ok(o) = out {
                let raw = String::from_utf8_lossy(&o.stdout).to_string();
                if o.status.success() && !raw.trim().is_empty() {
                    if let Some(dir) = &a.record {
                        let _ = fs::create_dir_all(dir);
                        let name = tool.rsplit('/').next().unwrap_or(&tool);
                        let _ = fs::write(dir.join(format!("{name}.cdi.out")), &raw);
                    }
                    return done(canonical(&raw), "tool");
                }
            }
        }
    }
    let mut nodes = Vec::new();
    for n in strs(rc.and_then(|r| r.get("device_nodes"))) {
        if root.join(n.trim_start_matches('/')).exists() {
            nodes.push(n);
        }
    }
    if nodes.is_empty() {
        return Ok(None);
    }
    let mounts: Vec<String> = strs(rc.and_then(|r| r.get("mounts")))
        .into_iter()
        .filter(|m| root.join(m.trim_start_matches('/')).exists())
        .collect();
    done(synth_spec(&version, &device, &nodes, &mounts)?, "ssot")
}

fn enable_units(
    root: &Path,
    ssot: &Value,
    group: &str,
    a: &RenderCdiArgs,
    log: &mut Vec<String>,
) -> Result<(), String> {
    let g = ssot.pointer(&format!("/gpu/render_cdi/{group}"));
    let unit_dir = text(
        ssot.pointer("/gpu/render_cdi/unit_dir"),
        "usr/lib/systemd/system",
    );
    let wants = root.join(&unit_dir).join(text(
        ssot.pointer("/gpu/render_cdi/wants"),
        "multi-user.target.wants",
    ));
    let required = g
        .and_then(|x| x.get("required"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let required_units = strs(g.and_then(|x| x.get("required_units")));
    for u in &required_units {
        if required && !root.join(&unit_dir).join(u).is_file() {
            return Err(format!("required unit missing: {u}"));
        }
    }
    for hook in strs(g.and_then(|x| x.get("remove"))) {
        let p = root.join(hook.trim_start_matches('/'));
        if p.is_file() {
            log.push(format!("remove {hook}"));
            if !a.dry_run {
                fs::remove_file(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            }
        }
    }
    for u in strs(g.and_then(|x| x.get("units"))) {
        if root.join(&unit_dir).join(&u).is_file() {
            log.push(format!("enable {u}"));
            if !a.dry_run {
                fs::create_dir_all(&wants).map_err(|e| e.to_string())?;
                let link = wants.join(&u);
                let _ = fs::remove_file(&link);
                std::os::unix::fs::symlink(format!("../{u}"), &link)
                    .map_err(|e| format!("{}: {e}", link.display()))?;
            }
        } else {
            log.push(format!("skip {u} (not installed)"));
        }
    }
    Ok(())
}

fn vm_gating(
    root: &Path,
    ssot: &Value,
    a: &RenderCdiArgs,
    log: &mut Vec<String>,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let g = ssot.pointer("/gpu/render_cdi/vm_gating");
    for (path, mode) in [("chmod_644", 0o644u32), ("chmod_755", 0o755)] {
        for rel in strs(g.and_then(|x| x.get(path))) {
            let p = root.join(rel.trim_start_matches('/'));
            if p.is_file() {
                log.push(format!("chmod {mode:o} {rel}"));
                if !a.dry_run {
                    fs::set_permissions(&p, fs::Permissions::from_mode(mode))
                        .map_err(|e| e.to_string())?;
                }
            }
        }
    }
    let conf = text(
        g.and_then(|x| x.get("modules_file")),
        "usr/lib/modules-load.d/mios.conf",
    );
    let conf_path = root.join(conf.trim_start_matches('/'));
    let mut have = fs::read_to_string(&conf_path).unwrap_or_default();
    for m in strs(g.and_then(|x| x.get("modules"))) {
        if !have.lines().any(|l| l.trim() == m) {
            log.push(format!("module {m}"));
            if !have.is_empty() && !have.ends_with('\n') {
                have.push('\n');
            }
            have.push_str(&format!("{m}\n"));
            if !a.dry_run {
                if let Some(d) = conf_path.parent() {
                    fs::create_dir_all(d).map_err(|e| e.to_string())?;
                }
                fs::write(&conf_path, &have).map_err(|e| e.to_string())?;
            }
        }
    }
    enable_units(root, ssot, "vm_gating", a, log)
}

pub fn run(a: RenderCdiArgs) -> Result<(), String> {
    let ssot = load_ssot(&a.root)?;
    let all = a.phase == "all";
    let mut log = Vec::new();
    if all || a.phase == "spec" {
        let vendors: Vec<String> = match &a.vendor {
            Some(v) => vec![v.clone()],
            None => ssot
                .pointer("/gpu/cdi")
                .and_then(Value::as_table)
                // [gpu.cdi.scope] beside the vendors limits mios-cdi-gen and names no device.
                .map(|t| {
                    t.iter()
                        .filter(|(_, v)| v.get("device").is_some())
                        .map(|(k, _)| k.clone())
                        .collect()
                })
                .unwrap_or_default(),
        };
        let spec_dir = text(ssot.pointer("/gpu/render_cdi/spec_dir"), "etc/cdi");
        for v in vendors {
            match render_vendor(&a.root, &ssot, &v, &a)? {
                None => eprintln!(
                    "[render-cdi] {v}: no GPU nodes under {}, no spec (ok)",
                    a.root.display()
                ),
                Some(s) if a.stdout => {
                    std::io::stdout()
                        .write_all(s.yaml.as_bytes())
                        .map_err(|e| e.to_string())?;
                }
                Some(s) => {
                    let dir = a.root.join(spec_dir.trim_start_matches('/'));
                    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                    fs::write(dir.join(&s.file), &s.yaml).map_err(|e| e.to_string())?;
                    eprintln!(
                        "[render-cdi] {}: wrote {} ({})",
                        s.vendor,
                        dir.join(&s.file).display(),
                        s.source
                    );
                }
            }
        }
    }
    if all || a.phase == "passthrough" {
        enable_units(&a.root, &ssot, "passthrough", &a, &mut log)?;
    }
    if all || a.phase == "refresh" {
        enable_units(&a.root, &ssot, "refresh", &a, &mut log)?;
    }
    if all || a.phase == "vm-gating" {
        vm_gating(&a.root, &ssot, &a, &mut log)?;
    }
    for l in log {
        eprintln!("[render-cdi] {l}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_split_rejects_bad() {
        assert!(split_device("nvidia.com/gpu=all").is_ok());
        assert!(split_device("all").is_err());
        assert!(split_device("a/b=").is_err());
    }

    #[test]
    fn synth_is_sorted_and_deterministic() {
        let a = synth_spec(
            "0.5.0",
            "x.com/gpu=all",
            &["/dev/b".into(), "/dev/a".into(), "/dev/a".into()],
            &[],
        )
        .unwrap();
        assert!(a.find("/dev/a").unwrap() < a.find("/dev/b").unwrap());
        assert_eq!(a.matches("/dev/a").count(), 1);
    }

    #[test]
    fn canonical_adds_header_and_newline() {
        assert_eq!(canonical("cdiVersion: 1  \n\n"), "---\ncdiVersion: 1\n");
    }
}
