// AI-hint: GPU topology for the desktop hardware profiles: which DRM cards and render nodes this boot has (sysfs),
// which GPU a profile names ([desktop.hyprland.hardware_profiles.<p>].pci / pci_file), the render node a nested
// session uses ([desktop.nested].render_node + the running profile's nested_render; wl_device_proxy.rs steers the
// nested Hyprland there, because Aquamarine's Wayland backend opens the parent's linux-dmabuf main device and has no
// node selector) and the read-only boot display report (`mios-gen boot-display-report`: fbcon / fb / DRM driver order for this boot).
// AI-related: usr/share/mios/mios.toml [desktop.hyprland.hardware_profiles], [desktop.nested], [units."mios-boot-display-report.service"],
//   tools/native/mios-gen/src/nested_session.rs, tools/native/mios-gen/src/greeter.rs, tools/native/mios-gen/src/render.rs (hyprland-session),
//   usr/share/doc/mios/desktop-gpu-routing.md

use serde_json::{json, Value as Json};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use toml::Value;

/// One DRM device of this boot: its KMS card, its render node (if any), PCI identity and kernel driver.
#[derive(Debug, Clone, PartialEq)]
pub struct Gpu {
    pub card: PathBuf,
    pub render: Option<PathBuf>,
    pub pci: String,
    pub driver: String,
    pub boot_vga: bool,
}

impl Gpu {
    pub fn to_json(&self) -> Json {
        json!({"card": self.card, "render": self.render, "pci": self.pci, "driver": self.driver, "boot_vga": self.boot_vga})
    }
    /// Mesa's DRI_PRIME selector for this device.
    pub fn dri_prime(&self) -> String {
        format!("pci-{}", self.pci.replace([':', '.'], "_"))
    }
}

/// Where the device nodes and their sysfs class live; tests point both at fixtures.
pub struct Host<'a> {
    pub dri: &'a Path,
    pub sys: &'a Path,
}

pub fn host() -> Host<'static> {
    Host {
        dri: Path::new("/dev/dri"),
        sys: Path::new("/sys/class/drm"),
    }
}

fn numbered(name: &str, prefix: &str) -> Option<u32> {
    name.strip_prefix(prefix)
        .filter(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        .and_then(|s| s.parse().ok())
}

fn link_name(p: &Path) -> String {
    fs::canonicalize(p)
        .ok()
        .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

pub fn valid_pci(pci: &str) -> bool {
    pci.len() == 12
        && pci.bytes().enumerate().all(|(i, c)| match i {
            4 | 7 => c == b':',
            10 => c == b'.',
            _ => c.is_ascii_hexdigit(),
        })
}

/// Every DRM card of this boot, in card order, with its render node matched by PCI device.
pub fn inventory(h: &Host) -> Vec<Gpu> {
    let mut cards = Vec::new();
    let mut renders = Vec::new();
    for e in fs::read_dir(h.sys).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let device = h.sys.join(&name).join("device");
        if let Some(n) = numbered(&name, "card") {
            cards.push((n, name, device));
        } else if let Some(n) = numbered(&name, "renderD") {
            renders.push((n, name, link_name(&device)));
        }
    }
    cards.sort();
    renders.sort();
    cards
        .into_iter()
        .map(|(_, name, device)| {
            let pci = link_name(&device);
            let render = renders
                .iter()
                .find(|(_, _, p)| !p.is_empty() && *p == pci)
                .map(|(_, r, _)| h.dri.join(r));
            Gpu {
                card: h.dri.join(&name),
                render,
                driver: link_name(&device.join("driver")),
                boot_vga: fs::read_to_string(device.join("boot_vga"))
                    .is_ok_and(|s| s.trim() == "1"),
                pci,
            }
        })
        .collect()
}

/// A physical display-class PCI device, including one currently owned by VFIO.
/// This is discovery evidence only; a host driver, CDI or free ownership is not implied.
#[derive(Debug, Clone)]
pub struct PciGpu {
    pub pci: String,
    pub driver: String,
    pub boot_vga: bool,
}

fn resource_id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn resource_config<'a>(data: &'a Value, id: &str) -> Result<&'a Value, String> {
    if !resource_id_ok(id) {
        return Err("GPU resource ID must use 1..64 lowercase letters, digits or hyphens".into());
    }
    data.get("gpu")
        .and_then(|g| g.get("resources"))
        .and_then(|r| r.get(id))
        .filter(|r| r.is_table())
        .ok_or_else(|| format!("unknown GPU resource {id}"))
}

fn resource_pci_value(value: &str) -> Result<String, String> {
    let pci = value.trim().to_ascii_lowercase();
    if !valid_pci(&pci)
        || u8::from_str_radix(&pci[8..10], 16).unwrap_or(u8::MAX) > 31
        || !matches!(pci.as_bytes()[11], b'0'..=b'7')
    {
        return Err(
            "GPU resource selector must identify one canonical PCI domain:bus:slot.function".into(),
        );
    }
    Ok(pci)
}

/// Resolve exactly one explicit PCI identity, independently of desktop profiles.
pub fn resource_pci(root: &Path, data: &Value, id: &str) -> Result<String, String> {
    let cfg = resource_config(data, id)?;
    let field = |key| -> Result<&str, String> {
        match cfg.get(key) {
            None => Ok(""),
            Some(v) => v
                .as_str()
                .filter(|s| !s.chars().any(char::is_control))
                .ok_or_else(|| {
                    format!("gpu.resources.{id}.{key} must be a string without control characters")
                }),
        }
    };
    let pci = field("pci")?;
    let file = field("pci_file")?;
    match (pci.is_empty(), file.is_empty()) {
        (false, true) => resource_pci_value(pci),
        (true, false) => {
            let path = Path::new(file);
            if !path.is_absolute()
                || path == Path::new("/")
                || path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return Err(format!(
                    "gpu.resources.{id}.pci_file must be an absolute rooted file"
                ));
            }
            let root = root
                .canonicalize()
                .map_err(|e| format!("cannot resolve GPU resource root: {e}"))?;
            let resolved = root
                .join(path.strip_prefix("/").map_err(|e| e.to_string())?)
                .canonicalize()
                .map_err(|e| format!("cannot resolve gpu.resources.{id}.pci_file: {e}"))?;
            if !resolved.starts_with(&root) {
                return Err("GPU resource PCI selector file escapes its root".into());
            }
            let metadata = fs::metadata(&resolved).map_err(|e| e.to_string())?;
            if !metadata.is_file() || metadata.len() > 64 {
                return Err(
                    "GPU resource PCI selector must be a regular file of at most 64 bytes".into(),
                );
            }
            let mut value = String::new();
            fs::File::open(&resolved)
                .map_err(|e| format!("cannot open GPU resource selector: {e}"))?
                .take(65)
                .read_to_string(&mut value)
                .map_err(|e| format!("cannot read GPU resource selector: {e}"))?;
            resource_pci_value(&value)
        }
        _ => Err(format!(
            "gpu.resources.{id} requires exactly one nonempty pci or pci_file selector"
        )),
    }
}

/// Discover physical GPUs even when no DRM node exists (for example under vfio-pci).
pub fn pci_inventory(root: &Path) -> Result<Vec<PciGpu>, String> {
    let mut result = Vec::new();
    let entries = fs::read_dir(root.join("sys/bus/pci/devices"))
        .map_err(|e| format!("cannot inventory PCI devices: {e}"))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let pci = entry.file_name().to_string_lossy().into_owned();
        if resource_pci_value(&pci).is_err() {
            continue;
        }
        let class = fs::read_to_string(entry.path().join("class"))
            .map_err(|e| format!("cannot read PCI class for {pci}: {e}"))?;
        if !class.trim().starts_with("0x03") {
            continue;
        }
        result.push(PciGpu {
            pci,
            driver: link_name(&entry.path().join("driver")),
            boot_vga: fs::read_to_string(entry.path().join("boot_vga"))
                .is_ok_and(|s| s.trim() == "1"),
        });
    }
    result.sort_by(|a, b| a.pci.cmp(&b.pci));
    Ok(result)
}

/// Read-only resource discovery. No ownership, CDI or activation readiness is asserted.
pub fn gpu_resource_plan(root: &Path, data: &Value, id: &str) -> Result<Json, String> {
    let pci = resource_pci(root, data, id)?;
    let physical = pci_inventory(root)?
        .into_iter()
        .find(|gpu| gpu.pci == pci)
        .ok_or_else(|| format!("GPU resource {id} is not a discovered display-class PCI device"))?;
    let dri = root.join("dev/dri");
    let sys = root.join("sys/class/drm");
    let drm = inventory(&Host {
        dri: &dri,
        sys: &sys,
    })
    .into_iter()
    .find(|gpu| gpu.pci == pci);
    Ok(json!({"resource":id,"pci":pci,"driver":physical.driver,
        "boot_vga":physical.boot_vga,"drm":drm.map(|gpu| gpu.to_json()),
        "requires_host_rebind":physical.driver.is_empty() || physical.driver == "vfio-pci",
        "activation_validated":false}))
}

pub fn report_gpu_resource(root: &Path, id: &str) -> Result<Json, String> {
    let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    gpu_resource_plan(root, &data, id)
}

fn profiles(data: &Value) -> Option<&toml::Table> {
    data.get("desktop")?
        .get("hyprland")?
        .get("hardware_profiles")?
        .as_table()
}

/// The PCI identity a hardware profile names: its `pci`, else the host file `pci_file` under `root`.
pub fn profile_pci(root: &Path, data: &Value, profile: &str) -> Option<String> {
    let cfg = profiles(data)?.get(profile)?;
    let pci = cfg
        .get("pci")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let file = cfg.get("pci_file").and_then(Value::as_str)?;
            if !file.starts_with('/')
                || Path::new(file)
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
            {
                return None;
            }
            fs::read_to_string(root.join(file.trim_start_matches('/')))
                .ok()
                .map(|s| s.trim().to_string())
        })?;
    valid_pci(&pci).then_some(pci)
}

/// The GPU of this boot that a hardware profile names, if it is bound to a DRM driver now.
pub fn profile_gpu(gpus: &[Gpu], root: &Path, data: &Value, profile: &str) -> Option<Gpu> {
    let pci = profile_pci(root, data, profile)?;
    gpus.iter().find(|g| g.pci == pci).cloned()
}

/// GPU hand-off: the boot profile's GPU is not bound to a DRM driver right now (handed to a VM) and the profile names
/// `handoff_fallback`; the desktop then runs that fallback profile in place, without a reboot.
pub fn handoff_profile(data: &Value, root: &Path, booted: &str, gpus: &[Gpu]) -> Option<String> {
    let fallback = profiles(data)?
        .get(booted)?
        .get("handoff_fallback")?
        .as_str()?;
    if fallback == booted
        || !profiles(data)?.contains_key(fallback)
        || profile_pci(root, data, booted).is_none()
    {
        return None;
    }
    (profile_gpu(gpus, root, data, booted).is_none()
        && profile_gpu(gpus, root, data, fallback).is_some())
    .then(|| fallback.to_string())
}

/// The hardware profile the running desktop uses: the parent session's MIOS_DESKTOP_HARDWARE_PROFILE export,
/// then the boot entry's mios.desktop.gpu=, then [desktop.hyprland].hardware_profile.
pub fn running_profile(
    data: &Value,
    exported: Option<&str>,
    cmdline: &str,
) -> Result<String, String> {
    crate::render::render_hyprland::profile_name(data, exported.filter(|s| !s.is_empty()), cmdline)
}

const MESA_EGL_VENDOR: &str = "/usr/share/glvnd/egl_vendor.d/50_mesa.json";

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RenderMode {
    /// No steering: the nested compositor opens whatever main device the parent announces (the old behaviour).
    Inherit,
    /// The nested compositor and its clients render on one chosen render node.
    Device,
    /// Mesa software rasterisation (llvmpipe) for the nested compositor and its clients.
    Software,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RenderChoice {
    /// [desktop.nested].render_node as configured ("auto" or an explicit override).
    pub policy: String,
    /// The running hardware profile the choice was made for.
    pub profile: String,
    /// The rule after "auto" was expanded (inherit | software | <profile id> | /dev/dri/renderD<N>).
    pub rule: String,
    pub mode: RenderMode,
    pub gpu: Option<Gpu>,
    /// Set when "auto" could not be honoured on this boot and the session inherits instead.
    pub degraded: Option<String>,
}

fn rule_ok(data: &Value, rule: &str) -> bool {
    matches!(rule, "inherit" | "software")
        || profiles(data).is_some_and(|p| p.contains_key(rule))
        || rule
            .strip_prefix("/dev/dri/")
            .and_then(|n| numbered(n, "renderD"))
            .is_some()
}

/// The render policy of a nested session: [desktop.nested].render_node ("auto" = the running profile's
/// [desktop.hyprland.hardware_profiles.<p>].nested_render). "auto" degrades to "inherit" (recorded) when the GPU it
/// names is absent this boot; an explicit override that cannot be met is an error.
pub fn nested_render(
    data: &Value,
    root: &Path,
    profile: &str,
    gpus: &[Gpu],
) -> Result<RenderChoice, String> {
    let policy = match data
        .get("desktop")
        .and_then(|d| d.get("nested"))
        .and_then(|n| n.get("render_node"))
    {
        None => "auto".to_string(),
        Some(v) => v
            .as_str()
            .ok_or("desktop.nested.render_node must be a string")?
            .to_string(),
    };
    if policy != "auto" && !rule_ok(data, &policy) {
        return Err(format!("desktop.nested.render_node {policy:?} must be auto, inherit, software, a hardware profile id or /dev/dri/renderD<N>"));
    }
    let auto = policy == "auto";
    let rule = if auto {
        let key = format!("desktop.hyprland.hardware_profiles.{profile}.nested_render");
        match profiles(data)
            .and_then(|p| p.get(profile))
            .and_then(|c| c.get("nested_render"))
        {
            None => "inherit".to_string(),
            Some(v) => {
                let r = v.as_str().ok_or(format!("{key} must be a string"))?;
                if !rule_ok(data, r) {
                    return Err(format!("{key} {r:?} must be inherit, software, a hardware profile id or /dev/dri/renderD<N>"));
                }
                r.to_string()
            }
        }
    } else {
        policy.clone()
    };
    let mut choice = RenderChoice {
        policy,
        profile: profile.into(),
        rule: rule.clone(),
        mode: RenderMode::Inherit,
        gpu: None,
        degraded: None,
    };
    let found = match rule.as_str() {
        "inherit" => return Ok(choice),
        "software" => {
            choice.mode = RenderMode::Software;
            return Ok(choice);
        }
        r if r.starts_with('/') => gpus.iter().find(|g| g.render.as_deref() == Some(Path::new(r))).cloned()
            .ok_or_else(|| format!("render node {r} is not a DRM render node of this boot")),
        id => match profile_gpu(gpus, root, data, id) {
            Some(g) if g.render.is_some() => Ok(g),
            Some(g) => Err(format!("the {id} GPU {} has no render node", g.pci)),
            None => Err(format!("the {id} GPU is not bound to a DRM driver this boot (assigned to a VM, or its PCI identity is unset)")),
        },
    };
    // The parent composites the nested session's buffers with its own GPU's driver. Measured on Hyprland 0.56 with an
    // NVIDIA parent: it lists no LINEAR modifier and shows nothing for iGPU-rendered buffers (tiled ones fail
    // eglCreateImageKHR), so "auto" only steers to a GPU of the parent's driver family unless
    // [desktop.nested].cross_vendor_present = true. An explicit override is honoured as given.
    let cross_ok = match data
        .get("desktop")
        .and_then(|d| d.get("nested"))
        .and_then(|n| n.get("cross_vendor_present"))
    {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or("desktop.nested.cross_vendor_present must be a boolean")?,
    };
    let found = match (found, profile_gpu(gpus, root, data, profile)) {
        (Ok(g), Some(parent)) if auto && !cross_ok && (g.driver == "nvidia") != (parent.driver == "nvidia") => Err(format!(
            "the parent session renders on {} ({}); it cannot show buffers rendered on {} ({}) -- set desktop.nested.cross_vendor_present = true to force it",
            parent.pci, parent.driver, g.pci, g.driver
        )),
        (f, _) => f,
    };
    match found {
        Ok(g) => {
            choice.mode = RenderMode::Device;
            choice.gpu = Some(g);
        }
        Err(e) if auto => choice.degraded = Some(e),
        Err(e) => return Err(e),
    }
    Ok(choice)
}

impl RenderChoice {
    /// st_rdev of the chosen render node (what the linux-dmabuf main device is rewritten to).
    #[cfg(unix)]
    pub fn rdev(&self) -> Option<u64> {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(self.gpu.as_ref()?.render.as_ref()?)
            .ok()
            .map(|m| m.rdev())
    }
    /// Device numbers (st_rdev) exist only on Unix: there is no render node to name, as for an unreadable node.
    #[cfg(not(unix))]
    pub fn rdev(&self) -> Option<u64> {
        None
    }
    /// Environment for the nested compositor and its clients (set, then removed keys).
    pub fn env(&self) -> (Vec<(&'static str, String)>, Vec<&'static str>) {
        const NV: [&str; 3] = [
            "__NV_PRIME_RENDER_OFFLOAD",
            "__GLX_VENDOR_LIBRARY_NAME",
            "__VK_LAYER_NV_optimus",
        ];
        match self.mode {
            RenderMode::Inherit => (vec![], vec![]),
            RenderMode::Device => {
                let g = self.gpu.as_ref().expect("device mode has a GPU");
                let mut set = vec![("DRI_PRIME", g.dri_prime())];
                // glvnd loads every EGL vendor, and NVIDIA's opens the dGPU's render node while it enumerates devices.
                // A Mesa-driven node gets Mesa's vendor only, so the session never opens another GPU's node.
                if g.driver != "nvidia" {
                    set.push(("__EGL_VENDOR_LIBRARY_FILENAMES", MESA_EGL_VENDOR.into()));
                }
                (
                    set,
                    [
                        NV.as_slice(),
                        &[
                            "LIBGL_ALWAYS_SOFTWARE",
                            "GBM_ALWAYS_SOFTWARE",
                            "MESA_LOADER_DRIVER_OVERRIDE",
                        ],
                    ]
                    .concat(),
                )
            }
            RenderMode::Software => (
                vec![
                    ("LIBGL_ALWAYS_SOFTWARE", "1".into()),
                    ("GBM_ALWAYS_SOFTWARE", "1".into()),
                    ("__EGL_VENDOR_LIBRARY_FILENAMES", MESA_EGL_VENDOR.into()),
                ],
                [NV.as_slice(), &["DRI_PRIME", "MESA_LOADER_DRIVER_OVERRIDE"]].concat(),
            ),
        }
    }
    pub fn to_json(&self) -> Json {
        json!({
            "policy": self.policy, "profile": self.profile, "rule": self.rule,
            "mode": match self.mode { RenderMode::Inherit => "inherit", RenderMode::Device => "device", RenderMode::Software => "software" },
            "node": self.gpu.as_ref().and_then(|g| g.render.clone()),
            "pci": self.gpu.as_ref().map(|g| g.pci.clone()),
            "driver": self.gpu.as_ref().map(|g| g.driver.clone()),
            "degraded": self.degraded,
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Boot display report: read-only record of how this boot's consoles met its framebuffers.

/// Kernel log messages from /dev/kmsg (record text only). Reading needs CAP_SYSLOG under dmesg_restrict; a missing or
/// unreadable log yields an empty list, never an error. Reads until the end of the ring buffer, never blocks.
pub fn kmsg(path: &Path) -> Vec<String> {
    let Ok(mut f) = open_kmsg(path) else {
        return vec![];
    };
    let regular = f.metadata().is_ok_and(|m| m.is_file());
    let mut out = Vec::new();
    if regular {
        // A saved log (tests, a copied dmesg): one record per line, with or without the kmsg "pri,seq,ts,flags;" head.
        let mut s = String::new();
        let _ = f.read_to_string(&mut s);
        return s
            .lines()
            .filter(|l| !l.starts_with(' '))
            .map(|l| record_text(l).to_string())
            .collect();
    }
    let mut buf = vec![0u8; 8192];
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let rec = String::from_utf8_lossy(&buf[..n]);
                if let Some(first) = rec.lines().next() {
                    out.push(record_text(first).to_string());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => continue, // overwritten records: keep reading
            Err(_) => break, // WouldBlock = end of the buffer
        }
        if out.len() > 200_000 {
            break;
        }
    }
    out
}

/// The log opens non-blocking (O_NONBLOCK): at the end of the ring buffer a read returns WouldBlock instead of waiting.
#[cfg(unix)]
fn open_kmsg(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    const O_NONBLOCK: i32 = 0o4000;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(path)
}
/// Off Unix there is no kernel ring buffer and no O_NONBLOCK to read one without waiting: a saved log (a regular file)
/// is read as on Unix, and anything else is refused, which kmsg reports as an unreadable (empty) log.
#[cfg(not(unix))]
fn open_kmsg(path: &Path) -> std::io::Result<fs::File> {
    let f = fs::File::open(path)?;
    if f.metadata()?.is_file() {
        Ok(f)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "reading the live kernel log (/dev/kmsg) needs a Unix host",
        ))
    }
}

fn record_text(line: &str) -> &str {
    match line.split_once(';') {
        Some((head, text))
            if head.split(',').count() >= 3
                && head.split(',').all(|p| {
                    !p.is_empty() && p.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                }) =>
        {
            text
        }
        _ => line,
    }
}

/// `[drm] fbN: <name> frame buffer device` registrations, in log order: (fb index, fb name, driver, PCI or "").
pub fn fb_registrations(lines: &[String]) -> Vec<(u32, String, String, String)> {
    let re =
        regex::Regex::new(r"^(?:(\S+) (\S+): )?(?:\[drm\] )?fb(\d+): (\S+) frame buffer device")
            .expect("static regex");
    lines
        .iter()
        .filter_map(|l| {
            let c = re.captures(l)?;
            let pci = c
                .get(2)
                .map(|m| m.as_str())
                .filter(|p| valid_pci(p))
                .unwrap_or("")
                .to_string();
            Some((
                c[3].parse().ok()?,
                c[4].to_string(),
                c.get(1).map(|m| m.as_str().to_string()).unwrap_or_default(),
                pci,
            ))
        })
        .collect()
}

/// The fbcon= console map of a command line: one fb digit per console, repeating (fbcon=map:10 = tty1 on fb1, tty2 on fb0, ...).
pub fn fbcon_map(cmdline: &str) -> Option<String> {
    cmdline
        .split_whitespace()
        .filter_map(|a| a.strip_prefix("fbcon="))
        .flat_map(|v| v.split(','))
        .filter_map(|o| o.strip_prefix("map:"))
        .next_back()
        .map(str::to_string)
}

/// The JSON boot display report. `profile_pci` is the running profile's GPU (None when it is unknown).
pub fn boot_display_report(
    h: &Host,
    vtconsole: &Path,
    cmdline: &str,
    log: &[String],
    profile: Option<&str>,
    profile_pci: Option<&str>,
) -> Json {
    let gpus = inventory(h);
    let connectors: Vec<Json> = {
        let mut v: Vec<(String, Json)> = fs::read_dir(h.sys)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let (card, conn) = name.split_once('-')?;
                numbered(card, "card")?;
                let p = h.sys.join(&name);
                let read = |k: &str| fs::read_to_string(p.join(k)).map(|s| s.trim().to_string()).unwrap_or_default();
                Some((name.clone(), json!({"card": card, "connector": conn, "status": read("status"), "enabled": read("enabled")})))
            })
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v.into_iter().map(|(_, j)| j).collect()
    };
    let mut vt: Vec<Json> = fs::read_dir(vtconsole)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| {
            let read = |k: &str| fs::read_to_string(e.path().join(k)).map(|s| s.trim().to_string()).unwrap_or_default();
            json!({"id": e.file_name().to_string_lossy(), "name": read("name"), "bind": read("bind")})
        })
        .collect();
    vt.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    let regs = fb_registrations(log);
    // The last registration of an index wins (an fb index is reused after its driver handed the aperture over).
    let mut fbs: Vec<(u32, String, String, String)> = Vec::new();
    for r in &regs {
        fbs.retain(|f| f.0 != r.0);
        fbs.push(r.clone());
    }
    fbs.sort();
    let interesting = regex::Regex::new(r"(?i)(fbcon|frame ?buffer|simpledrm|simple-framebuffer|efifb|vgaarb|\[drm\] Initialized|Console: )").expect("static regex");
    let events: Vec<&String> = log
        .iter()
        .filter(|l| interesting.is_match(l))
        .take(200)
        .collect();
    let map = fbcon_map(cmdline);
    let tty1_fb = map
        .as_deref()
        .and_then(|m| m.chars().next())
        .and_then(|c| c.to_digit(10));
    let profile_fb = profile_pci
        .and_then(|p| fbs.iter().find(|f| f.3 == p))
        .map(|f| f.0);
    let primary_fb = gpus
        .iter()
        .find(|g| g.boot_vga)
        .and_then(|g| fbs.iter().find(|f| f.3 == g.pci))
        .map(|f| f.0);
    let profile_is_boot_vga = profile_pci
        .and_then(|p| gpus.iter().find(|g| g.pci == p))
        .map(|g| g.boot_vga);
    let tty1_effective = tty1_fb
        .filter(|n| fbs.iter().any(|f| f.0 == *n))
        .or(if map.is_none() {
            primary_fb
        } else {
            fbs.first().map(|f| f.0)
        });
    let recommended = match (profile_fb, profile_is_boot_vga) {
        (Some(p), Some(false)) => {
            let other = fbs.iter().map(|f| f.0).find(|n| *n != p).unwrap_or(p);
            Some(format!("fbcon=map:{p}{other}"))
        }
        _ => None,
    };
    let video: Vec<&str> = cmdline
        .split_whitespace()
        .filter(|a| a.starts_with("video="))
        .collect();
    json!({
        "report": "mios-boot-display",
        "profile": profile,
        "profile_pci": profile_pci,
        "cmdline": {"fbcon_map": map, "video": video, "nvidia_drm_fbdev": cmdline.split_whitespace().any(|a| a == "nvidia-drm.fbdev=1")},
        "gpus": gpus.iter().map(Gpu::to_json).collect::<Vec<_>>(),
        "connectors": connectors,
        "vtconsoles": vt,
        "kernel_log_lines": log.len(),
        "framebuffers": fbs.iter().map(|f| json!({"fb": f.0, "name": f.1, "driver": f.2, "pci": f.3})).collect::<Vec<_>>(),
        "fb_registration_order": regs.iter().map(|f| json!({"fb": f.0, "name": f.1, "pci": f.3})).collect::<Vec<_>>(),
        "fb_events": events,
        "verdict": {
            "tty1_fb": tty1_effective,
            "profile_fb": profile_fb,
            "tty1_on_profile_gpu": match (tty1_effective, profile_fb) { (Some(t), Some(p)) => json!(t == p), _ => Json::Null },
            "recommended_fbcon": recommended,
            "note": if log.is_empty() { "kernel log unreadable or empty: run as root (CAP_SYSLOG) early in the boot" } else if regs.is_empty() { "no fb registrations in the kernel log (ring buffer wrapped?)" } else { "" },
        },
    })
}

/// Explicit serving policy; discovery cannot change the selected backend.
#[derive(Debug)]
struct LightSettings {
    backend: String,
    image: String,
    device: String,
    layers: String,
    threads: i32,
    batch_size: i32,
    ubatch_size: i32,
    cache_ram: i32,
    resource: Option<String>,
    profile: String,
    drivers: Vec<String>,
    dropin: PathBuf,
    cuda_information: PathBuf,
    lock: PathBuf,
    cache: PathBuf,
    /// The model map this backend's lane mounts at /app/config.yaml.
    config: String,
    /// MemoryHigh, MemoryMax and MemorySwapMax for the lane, when bounded.
    memory: Option<[String; 3]>,
}

/// A systemd memory value: a percentage of RAM, a byte size or infinity.
fn memory_value(v: &str) -> bool {
    if v == "infinity" {
        return true;
    }
    if let Some(p) = v.strip_suffix('%') {
        return p.parse::<u8>().is_ok_and(|n| (1..=100).contains(&n));
    }
    let digits = v.trim_end_matches(['K', 'M', 'G', 'T']);
    v.len() - digits.len() <= 1 && !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit())
}

fn light_memory(settings: &Value, backend: &str) -> Result<Option<[String; 3]>, String> {
    let keys = ["memory_high", "memory_max", "memory_swap_max"];
    let present: Vec<_> = keys
        .iter()
        .filter(|k| settings.get(**k).is_some())
        .collect();
    if present.is_empty() {
        return Ok(None);
    }
    if present.len() != keys.len() {
        return Err(format!(
            "llamacpp.light_backends.{backend} must set memory_high, memory_max and memory_swap_max together"
        ));
    }
    let mut out: [String; 3] = Default::default();
    for (i, k) in keys.iter().enumerate() {
        let v = light_string(settings, k)?;
        if !memory_value(v) {
            return Err(format!(
                "llamacpp.light_backends.{backend}.{k} must be a percentage, a size or infinity"
            ));
        }
        out[i] = v.to_owned();
    }
    Ok(Some(out))
}

fn light_string<'a>(table: &'a Value, key: &str) -> Result<&'a str, String> {
    table
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .ok_or_else(|| {
            format!("light backend {key} must be a nonempty string without control characters")
        })
}

// The server parses both positive uint32 batch counts through its native int
// argument handler, so reject values above i32::MAX instead of wrapping them.
fn light_batch_size(llama: &Value, key: &str) -> Result<i32, String> {
    llama
        .get(key)
        .and_then(Value::as_integer)
        .and_then(|n| i32::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("llamacpp.{key} must be a positive 32-bit integer"))
}

fn light_cache_ram(llama: &Value) -> Result<i32, String> {
    llama
        .get("light_cache_ram")
        .and_then(Value::as_integer)
        .and_then(|n| i32::try_from(n).ok())
        .filter(|n| *n >= 0)
        .ok_or_else(|| "llamacpp.light_cache_ram must be a non-negative 32-bit integer".into())
}

fn light_settings(data: &Value) -> Result<LightSettings, String> {
    let llama = data.get("llamacpp").ok_or("missing [llamacpp]")?;
    let threads = llama
        .get("light_threads")
        .and_then(Value::as_integer)
        .and_then(|n| i32::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or("llamacpp.light_threads must be a positive 32-bit integer")?;
    let batch_size = light_batch_size(llama, "light_batch_size")?;
    let ubatch_size = light_batch_size(llama, "light_ubatch_size")?;
    if ubatch_size > batch_size {
        return Err("llamacpp.light_ubatch_size must not exceed light_batch_size".into());
    }
    let cache_ram = light_cache_ram(llama)?;
    let slot = light_string(llama, "slot_dir")?;
    let slot = Path::new(slot);
    if !slot.is_absolute()
        || slot == Path::new("/")
        || slot
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        || !slot
            .to_string_lossy()
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))
    {
        return Err("llamacpp.slot_dir must be a single absolute mounted directory".into());
    }
    let cache = slot.join("cache");
    let backend = light_string(llama, "light_backend")?;
    if !matches!(backend, "cpu" | "cuda" | "vulkan") {
        return Err(format!(
            "unknown light backend {backend:?}; expected cpu, cuda or vulkan"
        ));
    }
    let settings = llama
        .get("light_backends")
        .and_then(|b| b.get(backend))
        .ok_or_else(|| format!("missing [llamacpp.light_backends.{backend}]"))?;
    let key = light_string(settings, "image_key")?;
    if data
        .get("image")
        .is_some_and(|image| image.get(key).is_some())
    {
        return Err(format!("misplaced image.{key}; move the explicit value to canonical image.sidecars.{key} before applying"));
    }
    let image = data
        .get("image")
        .and_then(|image| image.get("sidecars"))
        .and_then(|images| images.get(key))
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing image.sidecars.{key} for light backend {backend}"))?;
    if image.is_empty()
        || image.starts_with('-')
        || !image
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/._:@-".contains(&c))
    {
        return Err(format!(
            "image.sidecars.{key} is not a single OCI image reference"
        ));
    }
    let device = light_string(settings, "device")?;
    if !device
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return Err("light backend device must be a single device identifier".into());
    }
    let prefix = match backend {
        "cuda" => Some("CUDA"),
        "vulkan" => Some("Vulkan"),
        _ => None,
    };
    if prefix.is_some_and(|prefix| {
        !device
            .strip_prefix(prefix)
            .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|c| c.is_ascii_digit()))
    }) {
        return Err(
            "GPU backend device must name its actual CUDA/Vulkan device, not none/software".into(),
        );
    }
    let layers = light_string(settings, "gpu_layers")?;
    if (backend == "cpu" && (layers != "0" || device != "none"))
        || (backend != "cpu" && layers != "all" && !layers.parse::<u32>().is_ok_and(|n| n > 0))
    {
        return Err(
            "CPU requires device=none/gpu_layers=0; GPU layers must be all or a positive integer"
                .into(),
        );
    }
    let drivers = settings
        .get("drivers")
        .and_then(Value::as_array)
        .ok_or("light backend drivers must be a string array")?
        .iter()
        .map(|value| {
            value
                .as_str()
                .filter(|s| {
                    !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                })
                .map(str::to_owned)
                .ok_or_else(|| "invalid light backend driver name".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    if backend != "cpu" && drivers.is_empty() {
        return Err("GPU light backend must declare eligible bound drivers".into());
    }
    let config = light_string(settings, "config")?;
    let config_path = Path::new(config);
    if !config_path.starts_with("/usr/share/mios/llamacpp")
        || config_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        || config_path.extension().and_then(|e| e.to_str()) != Some("yaml")
        || !config
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))
    {
        return Err(format!(
            "llamacpp.light_backends.{backend}.config must be a .yaml model map under /usr/share/mios/llamacpp"
        ));
    }
    let memory = light_memory(settings, backend)?;
    let runtime = llama
        .get("light_runtime")
        .ok_or("missing [llamacpp.light_runtime]")?;
    let dropin = PathBuf::from(light_string(runtime, "dropin")?);
    if dropin.parent()
        != Some(Path::new(
            "/etc/containers/systemd/mios-llm-light.container.d",
        ))
        || !dropin.file_name().is_some_and(|name| {
            let name = name.to_string_lossy();
            name.starts_with("30-")
                && name.ends_with(".conf")
                && !name.chars().any(char::is_whitespace)
        })
    {
        return Err(
            "light dropin must be a 30-*.conf in the light container's /etc dropin directory"
                .into(),
        );
    }
    let cuda_information = PathBuf::from(light_string(runtime, "cuda_information_dir")?);
    if !cuda_information.is_absolute()
        || cuda_information
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("CUDA information directory must be an absolute rooted path".into());
    }
    let lock = PathBuf::from(light_string(runtime, "lock")?);
    if lock.parent() != Some(Path::new("/run/mios/light-backend"))
        || lock.file_name() != Some(std::ffi::OsStr::new("lock"))
    {
        return Err("light backend lock must be /run/mios/light-backend/lock".into());
    }
    let resource = match llama.get("light_gpu_resource") {
        None => None, // Existing layered profiles remain compatible.
        Some(Value::String(id)) if id.is_empty() => None,
        Some(Value::String(id)) => {
            resource_config(data, id)?;
            Some(id.clone())
        }
        _ => return Err("llamacpp.light_gpu_resource must be a resource ID string".into()),
    };
    let profile = if resource.is_some() {
        "" // Compute resource selection never consults the desktop profile.
    } else {
        let profile = light_string(llama, "light_gpu_profile")?;
        if profile != "auto" && !profiles(data).is_some_and(|p| p.contains_key(profile)) {
            return Err(format!("unknown light GPU hardware profile {profile:?}"));
        }
        profile
    };
    Ok(LightSettings {
        backend: backend.into(),
        image: image.into(),
        device: device.into(),
        layers: layers.into(),
        threads,
        batch_size,
        ubatch_size,
        cache_ram,
        resource,
        profile: profile.into(),
        drivers,
        dropin,
        cuda_information,
        lock,
        cache,
        config: config.into(),
        memory,
    })
}

/// Activation selection requires a fresh DRM discovery for the exact resource PCI.
/// A VFIO-only planning result never substitutes a different available GPU.
fn resource_gpu(root: &Path, data: &Value, id: &str, gpus: &[Gpu]) -> Result<Gpu, String> {
    let pci = resource_pci(root, data, id)?;
    gpus.iter().find(|gpu| gpu.pci == pci).cloned().ok_or_else(|| {
        format!("GPU resource {id} ({pci}) has no discovered DRM device; verify host rebind before activation")
    })
}

fn selected_light_gpu(
    root: &Path,
    data: &Value,
    cfg: &LightSettings,
    cmdline: &str,
    gpus: &[Gpu],
) -> Result<(Option<String>, Gpu), String> {
    if let Some(id) = cfg.resource.as_deref() {
        resource_gpu(root, data, id, gpus).map(|gpu| (None, gpu))
    } else {
        light_gpu(data, root, &cfg.profile, cmdline, gpus)
            .map(|(profile, gpu)| (Some(profile), gpu))
    }
}

fn light_gpu(
    data: &Value,
    root: &Path,
    setting: &str,
    cmdline: &str,
    gpus: &[Gpu],
) -> Result<(String, Gpu), String> {
    let profile = if setting == "auto" {
        let booted = running_profile(data, None, cmdline)?;
        handoff_profile(data, root, &booted, gpus).unwrap_or(booted)
    } else {
        setting.to_owned()
    };
    if let Some(gpu) = profile_gpu(gpus, root, data, &profile) {
        return Ok((profile, gpu));
    }
    let cfg = profiles(data)
        .and_then(|p| p.get(&profile))
        .ok_or_else(|| format!("unknown hardware profile {profile:?}"))?;
    let explicit_pci = cfg
        .get("pci")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let existing_pci_file = cfg
        .get("pci_file")
        .and_then(Value::as_str)
        .is_some_and(|path| {
            path.starts_with('/') && root.join(path.trim_start_matches('/')).exists()
        });
    if explicit_pci || existing_pci_file {
        return Err(format!(
            "selected light GPU profile {profile} is absent or has an invalid PCI identity"
        ));
    }
    let alias = light_string(cfg, "device")?;
    if !alias.starts_with("/dev/dri/")
        || Path::new(alias)
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("hardware profile device must be a rooted DRM alias".into());
    }
    let card = fs::canonicalize(root.join(alias.trim_start_matches('/')))
        .map_err(|e| format!("selected GPU alias {alias} is unavailable: {e}"))?;
    let gpu = gpus
        .iter()
        .find(|g| fs::canonicalize(&g.card).ok().as_ref() == Some(&card))
        .cloned()
        .ok_or_else(|| format!("{alias} does not identify a discovered DRM card"))?;
    Ok((profile, gpu))
}

#[derive(Debug)]
struct LightDevice {
    path: PathBuf,
    gid: u32,
}

/// Metadata collected from stat(2) and sysfs; no external facts/bypass mode is exposed. Only the Unix
/// light_render_device collects it, so it and its validator are compiled where that stat is.
#[cfg(unix)]
#[derive(Clone)]
struct LightRenderIdentity {
    path: PathBuf,
    dri: PathBuf,
    character: bool,
    device_number: String,
    kernel_number: String,
    pci: String,
    driver: String,
    gid: u32,
}

#[cfg(unix)]
fn validate_light_render(
    gpu: &Gpu,
    drivers: &[String],
    facts: LightRenderIdentity,
) -> Result<LightDevice, String> {
    if !valid_pci(&gpu.pci) || gpu.driver == "vfio-pci" || !drivers.contains(&gpu.driver) {
        return Err(format!(
            "selected GPU {} is not bound to an eligible driver ({})",
            gpu.pci, gpu.driver
        ));
    }
    let name = facts
        .path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid DRM render name")?;
    if facts.path.parent() != Some(facts.dri.as_path()) || numbered(name, "renderD").is_none() {
        return Err("render node does not resolve inside the configured DRM directory".into());
    }
    if !facts.character {
        return Err("selected render path is not a character device".into());
    }
    if facts.kernel_number.trim() != facts.device_number
        || facts.pci != gpu.pci
        || facts.driver != gpu.driver
    {
        return Err(
            "DRM node metadata does not match the selected kernel PCI device/driver".into(),
        );
    }
    Ok(LightDevice {
        path: facts.path,
        gid: facts.gid,
    })
}

/// Stat the resolved node and compare it to the selected kernel PCI/driver.
#[cfg(unix)]
fn light_render_device(gpu: &Gpu, host: &Host, drivers: &[String]) -> Result<LightDevice, String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let render = gpu
        .render
        .as_ref()
        .ok_or("selected GPU has no render node")?;
    let path = fs::canonicalize(render).map_err(|e| format!("render node is unavailable: {e}"))?;
    let dri =
        fs::canonicalize(host.dri).map_err(|e| format!("DRM directory is unavailable: {e}"))?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid DRM render name")?;
    let metadata =
        fs::metadata(&path).map_err(|e| format!("render metadata is unreadable: {e}"))?;
    let device = host.sys.join(name).join("device");
    let facts = LightRenderIdentity {
        path: path.clone(),
        dri,
        character: metadata.file_type().is_char_device(),
        device_number: format!(
            "{}:{}",
            rustix::fs::major(metadata.rdev()),
            rustix::fs::minor(metadata.rdev())
        ),
        kernel_number: fs::read_to_string(host.sys.join(name).join("dev"))
            .map_err(|e| format!("DRM kernel device identity is unreadable: {e}"))?,
        pci: link_name(&device),
        driver: link_name(&device.join("driver")),
        gid: metadata.gid(),
    };
    validate_light_render(gpu, drivers, facts)
}

#[cfg(not(unix))]
fn light_render_device(
    _gpu: &Gpu,
    _host: &Host,
    _drivers: &[String],
) -> Result<LightDevice, String> {
    Err("light GPU projection requires Linux device metadata".into())
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
struct CudaKernelIdentity {
    pci_path: PathBuf,
    vendor: String,
    product: String,
    class: String,
    uuid: String,
    minor: u32,
    major: u32,
    gid: u32,
    node_device: u64,
    node_inode: u64,
    node_rdev: u64,
}

#[cfg(unix)]
fn nvidia_core_major(devices: &str) -> Result<u32, String> {
    let mut character = false;
    let mut major = None;
    for line in devices.lines().map(str::trim) {
        match line {
            "Character devices:" => {
                character = true;
                continue;
            }
            "Block devices:" => {
                character = false;
                continue;
            }
            _ => {}
        }
        if !character {
            continue;
        }
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields
            .get(1)
            .is_some_and(|name| matches!(*name, "nvidia" | "nvidia-frontend"))
        {
            let number = fields[0]
                .parse::<u32>()
                .ok()
                .filter(|n| *n > 0)
                .filter(|_| fields.len() == 2)
                .ok_or("invalid NVIDIA core character major registration")?;
            if major.is_some_and(|known| known != number) {
                return Err("NVIDIA core character major registrations disagree".into());
            }
            major = Some(number);
        }
    }
    major.ok_or_else(|| "NVIDIA core character major is not registered".into())
}

#[cfg(unix)]
fn cuda_information_field<'a>(information: &'a str, key: &str) -> Result<&'a str, String> {
    let mut values = information.lines().filter_map(|line| {
        line.split_once(':')
            .filter(|(name, _)| name.trim() == key)
            .map(|(_, value)| value.trim())
    });
    let value = values
        .next()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("selected NVIDIA {key} is missing"))?;
    if values.next().is_some() {
        return Err(format!("selected NVIDIA {key} is ambiguous"));
    }
    Ok(value)
}

#[cfg(unix)]
fn valid_gpu_uuid(uuid: &str) -> bool {
    uuid.strip_prefix("GPU-").is_some_and(|value| {
        value.len() == 36
            && value.bytes().enumerate().all(|(i, c)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    c == b'-'
                } else {
                    c.is_ascii_hexdigit()
                }
            })
    })
}

#[cfg(unix)]
fn read_cuda_identity(
    root: &Path,
    cfg: &LightSettings,
    gpu: &PciGpu,
) -> Result<CudaKernelIdentity, String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    if resource_pci_value(&gpu.pci)? != gpu.pci
        || gpu.driver != "nvidia"
        || !cfg.drivers.iter().any(|driver| driver == "nvidia")
    {
        return Err("CUDA requires the selected PCI GPU to use an eligible NVIDIA driver".into());
    }
    let pci = root.join("sys/bus/pci/devices").join(&gpu.pci);
    let pci_path = fs::canonicalize(&pci)
        .map_err(|e| format!("selected CUDA PCI device is unavailable: {e}"))?;
    if pci_path.file_name().and_then(|name| name.to_str()) != Some(gpu.pci.as_str())
        || link_name(&pci.join("driver")) != "nvidia"
    {
        return Err("selected CUDA PCI identity or current driver changed".into());
    }
    let read = |name: &str| {
        fs::read_to_string(pci.join(name))
            .map(|value| value.trim().to_ascii_lowercase())
            .map_err(|e| format!("CUDA PCI {name} is unavailable: {e}"))
    };
    let vendor = read("vendor")?;
    let product = read("device")?;
    let class = read("class")?;
    if vendor != "0x10de"
        || product.len() != 6
        || !product.starts_with("0x")
        || !product[2..].bytes().all(|c| c.is_ascii_hexdigit())
        || class.len() != 8
        || !class.starts_with("0x03")
        || !class[2..].bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err("selected CUDA PCI vendor/device/class is invalid".into());
    }
    let info = root
        .join(
            cfg.cuda_information
                .strip_prefix("/")
                .map_err(|e| e.to_string())?,
        )
        .join(&gpu.pci)
        .join("information");
    let information = fs::read_to_string(info)
        .map_err(|e| format!("selected NVIDIA information is unavailable: {e}"))?;
    if resource_pci_value(cuda_information_field(&information, "Bus Location")?)? != gpu.pci {
        return Err("NVIDIA driver information does not match the selected PCI device".into());
    }
    let uuid = cuda_information_field(&information, "GPU UUID")?;
    if !valid_gpu_uuid(uuid) {
        return Err("selected NVIDIA GPU UUID is invalid".into());
    }
    let minor = cuda_information_field(&information, "Device Minor")?
        .parse::<u32>()
        .map_err(|_| "selected NVIDIA Device Minor is invalid")?;
    let devices = fs::read_to_string(root.join("proc/devices"))
        .map_err(|e| format!("kernel character registrations are unavailable: {e}"))?;
    let major = nvidia_core_major(&devices)?;
    let metadata = fs::metadata(root.join(format!("dev/nvidia{minor}")))
        .map_err(|e| format!("selected NVIDIA device node is unavailable: {e}"))?;
    if !metadata.file_type().is_char_device()
        || rustix::fs::major(metadata.rdev()) != major
        || rustix::fs::minor(metadata.rdev()) != minor
    {
        return Err(
            "NVIDIA core node does not match the registered kernel major and PCI Device Minor"
                .into(),
        );
    }
    Ok(CudaKernelIdentity {
        pci_path,
        vendor,
        product,
        class,
        uuid: uuid.into(),
        minor,
        major,
        gid: metadata.gid(),
        node_device: metadata.dev(),
        node_inode: metadata.ino(),
        node_rdev: metadata.rdev(),
    })
}

#[cfg(unix)]
fn validate_cuda_readback(
    root: &Path,
    cfg: &LightSettings,
    gpu: &PciGpu,
    expected: &CudaKernelIdentity,
) -> Result<(), String> {
    if read_cuda_identity(root, cfg, gpu)? != *expected {
        return Err("selected CUDA kernel identity changed during validation".into());
    }
    Ok(())
}

#[cfg(unix)]
fn light_cuda_device(
    root: &Path,
    data: &Value,
    cfg: &LightSettings,
    gpu: &PciGpu,
) -> Result<(String, u32), String> {
    let identity = read_cuda_identity(root, cfg, gpu)?;
    let selection = data
        .get("gpu")
        .and_then(|g| g.get("cdi"))
        .and_then(|c| c.get("nvidia"))
        .and_then(|c| c.get("device"))
        .and_then(Value::as_str)
        .ok_or("gpu.cdi.nvidia.device is missing")?;
    let (kind, requested) = selection
        .split_once('=')
        .ok_or("invalid configured NVIDIA CDI selection")?;
    if kind.is_empty()
        || !kind
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._/-".contains(&c))
        || !(requested == "all"
            || requested == identity.minor.to_string()
            || requested == identity.uuid)
    {
        return Err("configured NVIDIA CDI device does not match the selected GPU".into());
    }
    validate_cuda_readback(root, cfg, gpu, &identity)?;
    if let Some(id) = cfg.resource.as_deref() {
        if resource_pci(root, data, id)? != gpu.pci {
            return Err("selected CUDA resource changed during validation".into());
        }
    }
    // Device Minor is a kernel node number, not necessarily the NVML/CDI index.
    // Select the verified physical UUID; Podman resolves official CDI availability.
    Ok((format!("{kind}={}", identity.uuid), identity.gid))
}

#[cfg(not(unix))]
fn light_cuda_device(
    _root: &Path,
    _data: &Value,
    cfg: &LightSettings,
    _gpu: &PciGpu,
) -> Result<(String, u32), String> {
    Err(format!(
        "CUDA projection reads Linux device metadata (the NVIDIA driver's GPU information under {} and the device node's identity), which needs a Unix host",
        cfg.cuda_information.display()
    ))
}

#[derive(Debug, Clone)]
pub struct LightBackendPlan {
    pub backend: String,
    pub image: String,
    pub profile: Option<String>,
    pub resource: Option<String>,
    pub pci: Option<String>,
    pub output: PathBuf,
    pub contents: String,
}

impl LightBackendPlan {
    pub fn to_json(&self, changed: bool) -> Json {
        json!({"backend":self.backend,"image":self.image,"profile":self.profile,"resource":self.resource,"pci":self.pci,
            "output":self.output,"contents":self.contents,"changed":changed})
    }
}

pub fn light_backend_plan(
    root: &Path,
    data: &Value,
    host: &Host,
    cmdline: &str,
) -> Result<LightBackendPlan, String> {
    let cfg = light_settings(data)?;
    let mut devices = Vec::new();
    let mut groups = Vec::new();
    let mut profile = None;
    let mut pci = None;
    if cfg.backend == "cuda" {
        let (selected, gpu) = if let Some(id) = cfg.resource.as_deref() {
            let selected_pci = resource_pci(root, data, id)?;
            let gpu = pci_inventory(root)?
                .into_iter()
                .find(|gpu| gpu.pci == selected_pci)
                .ok_or_else(|| {
                    format!("CUDA resource {id} is not a discovered display-class PCI device")
                })?;
            (None, gpu)
        } else {
            let (profile, gpu) = selected_light_gpu(root, data, &cfg, cmdline, &inventory(host))?;
            (
                profile,
                PciGpu {
                    pci: gpu.pci,
                    driver: gpu.driver,
                    boot_vga: gpu.boot_vga,
                },
            )
        };
        let (device, gid) = light_cuda_device(root, data, &cfg, &gpu)?;
        devices.push(device);
        groups.push(gid);
        profile = selected;
        pci = Some(gpu.pci);
    } else if cfg.backend == "vulkan" {
        let (selected, gpu) = selected_light_gpu(root, data, &cfg, cmdline, &inventory(host))?;
        let render = light_render_device(&gpu, host, &cfg.drivers)?;
        let path = render
            .path
            .strip_prefix(root)
            .map_err(|_| "render node escapes the selected root")?;
        devices.push(format!("/{}", path.display()));
        groups.push(render.gid);
        profile = selected;
        pci = Some(gpu.pci);
    }
    groups.sort();
    groups.dedup();
    let mut contents = format!("# AI-hint: Native light backend projection from layered mios.toml and verified kernel device metadata.\n[Container]\nImage={}\nAddDevice=\nGroupAdd=\nVolume={}:/app/config.yaml:ro\n",cfg.image,cfg.config);
    for device in devices {
        contents.push_str(&format!("AddDevice={device}\n"));
    }
    for group in groups {
        contents.push_str(&format!("GroupAdd={group}\n"));
    }
    contents.push_str(&format!(
        "Environment=LLAMA_ARG_DEVICE={}\nEnvironment=LLAMA_ARG_N_GPU_LAYERS={}\nEnvironment=LLAMA_ARG_THREADS={}\nEnvironment=LLAMA_ARG_BATCH={}\nEnvironment=LLAMA_ARG_UBATCH={}\nEnvironment=LLAMA_ARG_CACHE_RAM={}\n",
        cfg.device, cfg.layers, cfg.threads, cfg.batch_size, cfg.ubatch_size, cfg.cache_ram
    ));
    contents.push_str(&format!(
        "Environment=XDG_CACHE_HOME={}\n",
        cfg.cache.display()
    ));
    if let Some([high, max, swap]) = &cfg.memory {
        contents.push_str(&format!(
            "[Service]\nMemoryHigh={high}\nMemoryMax={max}\nMemorySwapMax={swap}\n"
        ));
    }
    Ok(LightBackendPlan {
        backend: cfg.backend,
        image: cfg.image,
        profile,
        resource: cfg.resource,
        pci,
        output: root.join(cfg.dropin.strip_prefix("/").map_err(|e| e.to_string())?),
        contents,
    })
}

/// Output parents and targets cannot be redirected by host symlinks.
fn light_output_parents(root: &Path, output: &Path) -> Result<(), String> {
    let relative = output
        .strip_prefix(root)
        .map_err(|_| "light output escapes the selected root")?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err("light output contains an invalid path component".into());
        }
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!(
                    "light output symlink is forbidden: {}",
                    current.display()
                ))
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("light output is unreadable: {error}")),
        }
    }
    Ok(())
}

pub fn apply_light_backend(root: &Path, plan: &LightBackendPlan) -> Result<bool, String> {
    use std::io::Write;
    light_output_parents(root, &plan.output)?;
    let existing = read_light_output(&plan.output)?;
    if let Some(contents) = existing.as_ref() {
        if contents.lines().next() != plan.contents.lines().next() {
            return Err("existing light dropin lacks the native ownership header; preserve it and reconcile explicitly".into());
        }
    }
    if existing.as_deref() == Some(&plan.contents) {
        return Ok(false);
    }
    let parent = plan.output.parent().ok_or("light output has no parent")?;
    fs::create_dir_all(parent).map_err(|e| format!("cannot create light dropin directory: {e}"))?;
    light_output_parents(root, &plan.output)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    temporary
        .write_all(plan.contents.as_bytes())
        .map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))
            .map_err(|e| e.to_string())?;
    }
    temporary.as_file().sync_all().map_err(|e| e.to_string())?;
    temporary.persist(&plan.output).map_err(|e| e.to_string())?;
    Ok(true)
}

fn read_light_output(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("existing light output is unreadable: {error}")),
    }
}

fn lock_light_backend(root: &Path, path: &Path) -> Result<fs::File, String> {
    let path = root.join(path.strip_prefix("/").map_err(|e| e.to_string())?);
    light_output_parents(root, &path)?;
    fs::create_dir_all(path.parent().ok_or("lock has no parent")?).map_err(|e| e.to_string())?;
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let file = options
        .open(&path)
        .map_err(|e| format!("cannot open light backend lock: {e}"))?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("light backend lock is not a regular file".into());
    }
    file.try_lock()
        .map_err(|e| format!("light backend reconciliation lock unavailable: {e}"))?;
    Ok(file)
}

/// Roll back a failed reload so the next attempt must retry it; no false applied state.
fn apply_light_with_reload(
    root: &Path,
    plan: &LightBackendPlan,
    reload: &mut dyn FnMut() -> Result<(), String>,
) -> Result<bool, String> {
    light_output_parents(root, &plan.output)?;
    let previous = read_light_output(&plan.output)?;
    let changed = apply_light_backend(root, plan)?;
    if changed {
        if let Err(error) = reload() {
            if read_light_output(&plan.output)?.as_deref() == Some(&plan.contents) {
                if let Some(contents) = previous {
                    let mut prior = plan.clone();
                    prior.contents = contents;
                    apply_light_backend(root, &prior)?;
                } else {
                    fs::remove_file(&plan.output)
                        .map_err(|e| format!("cannot roll back failed light reload: {e}"))?;
                }
            }
            return Err(error);
        }
    }
    Ok(changed)
}

pub fn reconcile_light_backend(root: &Path, apply: bool, reload: bool) -> Result<Json, String> {
    if reload && (!apply || root != Path::new("/")) {
        return Err("--reload requires --apply on the live root".into());
    }
    let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let settings = light_settings(&data)?;
    let _lock = if apply {
        Some(lock_light_backend(root, &settings.lock)?)
    } else {
        None
    };
    let dri = root.join("dev/dri");
    let sys = root.join("sys/class/drm");
    let cmdline = fs::read_to_string(root.join("proc/cmdline")).unwrap_or_default();
    let plan = light_backend_plan(
        root,
        &data,
        &Host {
            dri: &dri,
            sys: &sys,
        },
        &cmdline,
    )?;
    let changed = if reload {
        apply_light_with_reload(root, &plan, &mut || {
            let status = std::process::Command::new("systemctl")
                .arg("daemon-reload")
                .status()
                .map_err(|e| format!("cannot reload systemd: {e}"))?;
            if status.success() {
                Ok(())
            } else {
                Err(format!("systemd daemon-reload failed: {status}"))
            }
        })?
    } else {
        apply && apply_light_backend(root, &plan)?
    };
    Ok(plan.to_json(changed))
}

/// The AMD device the heavy lane's Vulkan engine serves on: [llamacpp.heavy_vulkan].resource's
/// PCI when set, else the first DRM device bound to one of its drivers that has a render node.
pub fn heavy_vulkan_gpu(root: &Path, data: &Value, host: &Host) -> Result<Option<Gpu>, String> {
    let vk = data
        .get("llamacpp")
        .and_then(|l| l.get("heavy_vulkan"))
        .ok_or("missing [llamacpp.heavy_vulkan]")?;
    let drivers = heavy_vulkan_drivers(vk)?;
    let resource = vk.get("resource").and_then(Value::as_str).unwrap_or("");
    let wanted = if resource.is_empty() {
        None
    } else {
        Some(resource_pci(root, data, resource)?)
    };
    Ok(inventory(host).into_iter().find(|g| {
        g.render.is_some()
            && drivers.contains(&g.driver)
            && wanted.as_ref().is_none_or(|pci| *pci == g.pci)
    }))
}

fn heavy_vulkan_drivers(vk: &Value) -> Result<Vec<String>, String> {
    vk.get("drivers")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or("llamacpp.heavy_vulkan.drivers must be a nonempty string array")?
        .iter()
        .map(|v| {
            v.as_str().map(str::to_owned).ok_or_else(|| {
                "llamacpp.heavy_vulkan.drivers must be a nonempty string array".to_string()
            })
        })
        .collect()
}

/// The CUDA heavy engine's WSL transport ([llamacpp.heavy_wsl]): the paravirtual GPU
/// node and the Windows driver store stand in for a PCI identity. Ported from the
/// light lane's verified dxg checks (mios-wsl-light-cuda).
#[derive(Debug, Clone, PartialEq)]
pub struct HeavyWsl {
    pub node: PathBuf,
    pub lib_dir: PathBuf,
    /// Relative to lib_dir.
    pub libcuda: PathBuf,
    pub cdi_dir: PathBuf,
    /// The one CDI device name a WSL spec serves.
    pub selector: String,
    /// --n-gpu-layers on this transport (the GPU also drives the Windows desktop).
    pub gpu_layers: String,
}

/// --n-gpu-layers: all, a positive count, or auto for llama.cpp's --fit sizing (b12602
/// common/arg.cpp: -ngl/--gpu-layers/--n-gpu-layers take an exact number, auto or all).
fn gpu_layers_value(table: &Value, key: &str, owner: &str) -> Result<String, String> {
    let layers = table.get(key).and_then(Value::as_str).unwrap_or("");
    let count = !layers.is_empty()
        && layers.bytes().all(|c| c.is_ascii_digit())
        && layers.parse::<u32>().is_ok_and(|n| n > 0);
    if !matches!(layers, "auto" | "all") && !count {
        return Err(format!(
            "{owner}.{key} must be auto, all or a positive integer"
        ));
    }
    Ok(layers.into())
}

fn wsl_rooted_path(table: &Value, key: &str) -> Result<PathBuf, String> {
    let value = light_string(table, key)?;
    let path = Path::new(value);
    if !path.is_absolute()
        || path == Path::new("/")
        || !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!(
            "llamacpp.heavy_wsl.{key} must be one absolute rooted path"
        ));
    }
    Ok(path.to_path_buf())
}

/// [llamacpp.heavy_wsl], validated: a node directly under /dev, rooted directories and a
/// libcuda path that cannot leave lib_dir.
pub fn heavy_wsl(data: &Value) -> Result<HeavyWsl, String> {
    let wsl = data
        .get("llamacpp")
        .and_then(|l| l.get("heavy_wsl"))
        .ok_or("missing [llamacpp.heavy_wsl]")?;
    let node = wsl_rooted_path(wsl, "device_node")?;
    if node.parent() != Some(Path::new("/dev")) {
        return Err("llamacpp.heavy_wsl.device_node must be a node directly under /dev".into());
    }
    let lib_dir = wsl_rooted_path(wsl, "lib_dir")?;
    let libcuda = PathBuf::from(light_string(wsl, "libcuda")?);
    if !libcuda
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)))
        || !libcuda
            .to_string_lossy()
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))
    {
        return Err("llamacpp.heavy_wsl.libcuda must be a relative path inside lib_dir".into());
    }
    let cdi_dir = wsl_rooted_path(wsl, "cdi_dir")?;
    let selector = light_string(wsl, "selector")?;
    if !selector
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return Err("llamacpp.heavy_wsl.selector must be one CDI device name".into());
    }
    Ok(HeavyWsl {
        node,
        lib_dir,
        libcuda,
        cdi_dir,
        selector: selector.into(),
        gpu_layers: gpu_layers_value(wsl, "gpu_layers", "llamacpp.heavy_wsl")?,
    })
}

/// Whether this root is a WSL guest by the transport's own node (present in any form:
/// a forged one is then refused by the proof, never silently sent down the PCI path).
pub fn heavy_wsl_present(root: &Path, wsl: &HeavyWsl) -> bool {
    wsl.node
        .strip_prefix("/")
        .is_ok_and(|node| fs::symlink_metadata(root.join(node)).is_ok())
}

#[cfg(unix)]
fn misc_major(devices: &str) -> Result<u32, String> {
    let mut character = false;
    for line in devices.lines().map(str::trim) {
        match line {
            "Character devices:" => character = true,
            "Block devices:" => character = false,
            _ if character => {
                let fields: Vec<_> = line.split_whitespace().collect();
                if fields.len() == 2 && fields[1] == "misc" {
                    return fields[0]
                        .parse::<u32>()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or_else(|| "invalid misc character major registration".into());
                }
            }
            _ => {}
        }
    }
    Err("misc character major is not registered".into())
}

/// A world read/write node needs no group; otherwise grant its group, never root's.
#[cfg(unix)]
fn dxg_access(node: &Path, mode: u32, gid: u32) -> Result<(String, Option<u32>), String> {
    let path = node.display().to_string();
    if mode & 0o006 == 0o006 {
        Ok((path, None))
    } else if mode & 0o060 == 0o060 && gid != 0 {
        Ok((path, Some(gid)))
    } else {
        Err(format!(
            "WSL GPU node {path} grants read/write to neither everyone nor a non-root group"
        ))
    }
}

/// Bind the node to the kernel's misc registration and libcuda to the driver store: a
/// forged node, a stray library or a redirected store fails here.
#[cfg(unix)]
fn wsl_dxg_device(root: &Path, wsl: &HeavyWsl) -> Result<(String, Option<u32>), String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let rooted = |path: &Path| root.join(path.strip_prefix("/").unwrap_or(path));
    let name = wsl
        .node
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("invalid WSL GPU node name")?;
    let metadata = fs::metadata(rooted(&wsl.node))
        .map_err(|e| format!("WSL GPU node {} is unavailable: {e}", wsl.node.display()))?;
    if !metadata.file_type().is_char_device() {
        return Err("WSL GPU node is not a character device".into());
    }
    let devices = fs::read_to_string(root.join("proc/devices"))
        .map_err(|e| format!("kernel character registrations are unavailable: {e}"))?;
    let kernel = fs::read_to_string(root.join("sys/class/misc").join(name).join("dev"))
        .map_err(|e| format!("WSL GPU misc registration is unreadable: {e}"))?;
    let (major, minor) = (
        rustix::fs::major(metadata.rdev()),
        rustix::fs::minor(metadata.rdev()),
    );
    if major != misc_major(&devices)? || kernel.trim() != format!("{major}:{minor}") {
        return Err("WSL GPU node does not match its kernel misc registration".into());
    }
    let lib_dir = fs::canonicalize(rooted(&wsl.lib_dir))
        .map_err(|e| format!("WSL driver library directory is unavailable: {e}"))?;
    let libcuda = fs::canonicalize(lib_dir.join(&wsl.libcuda))
        .map_err(|e| format!("WSL libcuda is unavailable: {e}"))?;
    if !libcuda.starts_with(&lib_dir) {
        return Err("WSL libcuda resolves outside the driver library directory".into());
    }
    let mut stream =
        fs::File::open(&libcuda).map_err(|e| format!("WSL libcuda is unreadable: {e}"))?;
    let mut magic = [0u8; 4];
    if !stream.metadata().map_err(|e| e.to_string())?.is_file()
        || stream.read_exact(&mut magic).is_err()
        || &magic != b"\x7fELF"
    {
        return Err("WSL libcuda is not an ELF shared object".into());
    }
    dxg_access(&wsl.node, metadata.mode(), metadata.gid())
}

#[cfg(not(unix))]
fn wsl_dxg_device(_root: &Path, wsl: &HeavyWsl) -> Result<(String, Option<u32>), String> {
    Err(format!(
        "WSL CUDA admission reads the {} node's Linux metadata, which needs a Unix host",
        wsl.node.display()
    ))
}

/// The host paths a CDI edit list names: deviceNodes (hostPath, else path) or mounts.
fn cdi_host_paths<'a>(edits: &[Option<&'a Json>], list: &str) -> Vec<&'a str> {
    edits
        .iter()
        .flatten()
        .filter_map(|edit| edit.get(list).and_then(Json::as_array))
        .flatten()
        .filter_map(|entry| {
            entry
                .get("hostPath")
                .or_else(|| entry.get("path"))
                .and_then(Json::as_str)
        })
        .collect()
}

/// The one spec in cdi_dir, named in [gpu.cdi.nvidia].specs, that serves `selection`
/// with the verified node and mounts the driver store. Podman resolves the same spec
/// when it injects the unit's AddDevice.
fn wsl_cdi_spec(
    root: &Path,
    data: &Value,
    wsl: &HeavyWsl,
    selection: &str,
) -> Result<PathBuf, String> {
    let (kind, name) = selection
        .split_once('=')
        .ok_or("invalid configured NVIDIA CDI selection")?;
    if kind.is_empty()
        || !kind
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._/-".contains(&c))
        || name.is_empty()
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
    {
        return Err("invalid configured NVIDIA CDI selection".into());
    }
    let specs = data
        .get("gpu")
        .and_then(|g| g.get("cdi"))
        .and_then(|c| c.get("nvidia"))
        .and_then(|c| c.get("specs"))
        .and_then(Value::as_array)
        .ok_or("gpu.cdi.nvidia.specs must be a list of spec file names")?;
    let dir = root.join(wsl.cdi_dir.strip_prefix("/").map_err(|e| e.to_string())?);
    let mut served = Vec::new();
    for spec in specs {
        let file = spec
            .as_str()
            .filter(|f| {
                !f.is_empty()
                    && !f.starts_with('.')
                    && f.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            })
            .ok_or("gpu.cdi.nvidia.specs must name plain spec files")?;
        let path = dir.join(file);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_file() => {}
            Ok(_) => return Err(format!("refusing non-regular CDI spec {}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "CDI spec {} is unreadable: {error}",
                    path.display()
                ))
            }
        }
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("CDI spec {} is unreadable: {e}", path.display()))?;
        let document: Json = serde_yaml::from_str(&text)
            .map_err(|e| format!("CDI spec {} does not parse: {e}", path.display()))?;
        if document.get("kind").and_then(Json::as_str) != Some(kind) {
            continue;
        }
        let devices: Vec<Json> = document
            .get("devices")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter(|device| device.get("name").and_then(Json::as_str) == Some(name))
            .cloned()
            .collect();
        match devices.len() {
            0 => {}
            1 => served.push((path, document, devices[0].clone())),
            _ => {
                return Err(format!(
                    "CDI spec {} declares {selection} more than once",
                    path.display()
                ))
            }
        }
    }
    let (path, document, device) = match served.len() {
        1 => served.remove(0),
        0 => {
            return Err(format!(
                "no CDI spec in {} serves {selection}; mios-cdi-detect writes the WSL spec there (systemctl restart mios-cdi-detect)",
                wsl.cdi_dir.display()
            ))
        }
        _ => {
            return Err(format!(
                "several CDI specs in {} declare {selection}; podman refuses conflicting definitions",
                wsl.cdi_dir.display()
            ))
        }
    };
    if document
        .get("cdiVersion")
        .and_then(Json::as_str)
        .is_none_or(str::is_empty)
    {
        return Err(format!("CDI spec {} has no cdiVersion", path.display()));
    }
    let edits = [device.get("containerEdits"), document.get("containerEdits")];
    let node = wsl.node.to_string_lossy().into_owned();
    if !cdi_host_paths(&edits, "deviceNodes").contains(&node.as_str()) {
        return Err(format!(
            "CDI spec {} serves {selection} without {node}; it is not a WSL GPU spec",
            path.display()
        ));
    }
    let store = cdi_host_paths(&edits, "mounts").into_iter().any(|mount| {
        let mount = Path::new(mount);
        mount.starts_with(&wsl.lib_dir)
            && !mount
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
    });
    if !store {
        return Err(format!(
            "CDI spec {} does not mount the WSL driver store {}",
            path.display(),
            wsl.lib_dir.display()
        ));
    }
    Ok(path)
}

/// Read-only admission for the canonical heavy llama.cpp engines. CUDA reuses the
/// kernel-bound CUDA validator; Vulkan reuses the light lane's render-node validator.
/// On a WSL guest ([llamacpp.heavy_wsl].device_node exists) the PCI/UUID proof is
/// replaced, never supplemented, by the dxg node, driver store and CDI spec proof.
/// "auto" is admitted as the engine of the GPU kind it detects ([llamacpp.heavy_auto]).
/// Neither writes or activates the light lane.
pub fn heavy_backend_plan(root: &Path, data: &Value) -> Result<Json, String> {
    let configured = data
        .get("ai")
        .and_then(|v| v.get("heavy_engine"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let (resolved, kind) = crate::light_tiers::resolve_heavy_engine(root, data)?.ok_or_else(|| {
        format!("heavy-backend requires a llama.cpp heavy engine and a GPU it serves on (ai.heavy_engine is {configured:?})")
    })?;
    let engine = resolved.as_str();
    let llama = data.get("llamacpp").ok_or("missing [llamacpp]")?;
    for key in [
        "heavy_threads",
        "heavy_context",
        "heavy_batch_size",
        "heavy_ubatch_size",
        "heavy_parallel",
    ] {
        light_batch_size(llama, key)?;
    }
    if light_batch_size(llama, "heavy_ubatch_size")? > light_batch_size(llama, "heavy_batch_size")?
    {
        return Err("heavy_ubatch_size must not exceed heavy_batch_size".into());
    }
    if light_batch_size(llama, "heavy_parallel")? > light_batch_size(llama, "heavy_context")? {
        return Err("heavy_parallel must not exceed heavy_context".into());
    }
    let resource = light_string(llama, "heavy_gpu_resource")?;
    let model = light_string(llama, "heavy_model_file")?;
    if !model.ends_with(".gguf")
        || !model
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        || model == ".gguf"
        || model.starts_with('.')
    {
        return Err(
            "heavy_model_file must name one GGUF file without traversal or arguments".into(),
        );
    }
    let cache = light_string(llama, "heavy_cache_type")?;
    let floor = crate::light_tiers::Floor::from_ssot(data)?;
    if !floor.chat_kv.iter().any(|kv| kv == cache) {
        return Err(format!(
            "heavy_cache_type {cache:?} is below the tool-safe KV floor {:?} ([llamacpp.tool_safe].chat_kv)",
            floor.chat_kv
        ));
    }
    let alias = data
        .get("nodes")
        .and_then(|n| n.get("local-heavy"))
        .and_then(|n| n.get("model"))
        .and_then(Value::as_str)
        .ok_or("nodes.local-heavy.model is missing")?;
    if alias.is_empty()
        || !alias
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._:/-".contains(&c))
    {
        return Err("nodes.local-heavy.model must be a single served alias".into());
    }
    let absolute = |key| -> Result<PathBuf, String> {
        let value = light_string(llama, key)?;
        let path = Path::new(value);
        if !path.is_absolute()
            || path == Path::new("/")
            || !value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))
            || path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(format!("llamacpp.{key} must be one absolute rooted path"));
        }
        Ok(root.join(path.strip_prefix("/").map_err(|e| e.to_string())?))
    };
    let models = absolute("models_dir")?;
    let slots = absolute("heavy_slot_dir")?;
    let weights = models.join(model);
    let mut stream =
        fs::File::open(&weights).map_err(|e| format!("heavy GGUF unavailable: {e}"))?;
    let mut magic = [0u8; 4];
    stream
        .read_exact(&mut magic)
        .map_err(|e| format!("heavy GGUF header unavailable: {e}"))?;
    if &magic != b"GGUF" || !stream.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("heavy model is not a GGUF regular file".into());
    }
    for directory in [&slots, &slots.join("cache"), &slots.join("slots")] {
        if !directory.is_dir() {
            return Err(format!("heavy cache/slot directory {} is missing; apply the declared tmpfiles configuration", directory.display()));
        }
    }
    // --n-gpu-layers and the --fit margin (MiB, a positive 32-bit integer like the
    // server's own int arguments); the WSL transport takes its own layer setting below.
    let layers = gpu_layers_value(llama, "heavy_gpu_layers", "llamacpp")?;
    let fit_target = light_batch_size(llama, "heavy_fit_target_mib")?;
    if kind == crate::light_tiers::GpuKind::Vulkan {
        // Fail closed: no eligible render node means no heavy lane; the CPU lanes keep serving.
        let vk = llama
            .get("heavy_vulkan")
            .ok_or("missing [llamacpp.heavy_vulkan]")?;
        let drivers = heavy_vulkan_drivers(vk)?;
        let dri = root.join("dev/dri");
        let sys = root.join("sys/class/drm");
        let host = Host {
            dri: &dri,
            sys: &sys,
        };
        let gpu = heavy_vulkan_gpu(root, data, &host)?.ok_or(
            "no render node on an eligible Vulkan driver ([llamacpp.heavy_vulkan].drivers): the heavy lane does not start",
        )?;
        let device = light_render_device(&gpu, &host, &drivers)?;
        let node = device
            .path
            .strip_prefix(root)
            .map_err(|_| "render node escapes the selected root")?;
        let image_key = light_string(vk, "image_key")?;
        let image = data
            .get("image")
            .and_then(|i| i.get("sidecars"))
            .and_then(|s| s.get(image_key))
            .and_then(Value::as_str)
            .ok_or_else(|| format!("image.sidecars.{image_key} is missing"))?;
        return Ok(
            json!({"engine":engine,"unit":"mios-llm-heavy.service","backend":"vulkan",
            "device":"Vulkan0","gpu_layers":layers,"fit_target_mib":fit_target,"image":image,"pci":gpu.pci,"driver":gpu.driver,
            "render_node":format!("/{}", node.display()),"device_gid":device.gid,"model":alias,
            "weights":weights,"slots":slots,"context":llama["heavy_context"],
            "threads":llama["heavy_threads"],"changed":false}),
        );
    }
    // CUDA on a WSL guest: no PCI GPU and no /proc/driver/nvidia, so the dxg node, the
    // driver store and the WSL CDI spec are the proof. The node's presence picks this
    // path; a forged node fails the proof instead of falling back to PCI.
    let wsl = heavy_wsl(data)?;
    if heavy_wsl_present(root, &wsl) {
        let selection = data
            .get("gpu")
            .and_then(|g| g.get("cdi"))
            .and_then(|c| c.get("nvidia"))
            .and_then(|c| c.get("device"))
            .and_then(Value::as_str)
            .ok_or("gpu.cdi.nvidia.device is missing")?;
        if selection.split_once('=').map(|(_, name)| name) != Some(wsl.selector.as_str()) {
            return Err(format!(
                "on WSL gpu.cdi.nvidia.device must select {:?}, the one device a WSL CDI spec serves (it is {selection:?})",
                wsl.selector
            ));
        }
        let (node, gid) = wsl_dxg_device(root, &wsl)?;
        let spec = wsl_cdi_spec(root, data, &wsl, selection)?;
        let image = data
            .get("image")
            .and_then(|i| i.get("sidecars"))
            .and_then(|s| s.get("llm_heavy_llamacpp"))
            .and_then(Value::as_str)
            .ok_or("image.sidecars.llm_heavy_llamacpp is missing")?;
        return Ok(
            json!({"engine":engine,"unit":"mios-llm-heavy.service","backend":"cuda","transport":"dxg",
            "device":"CUDA0","gpu_layers":wsl.gpu_layers,"fit_target_mib":fit_target,"image":image,"resource":Json::Null,"pci":Json::Null,
            "cdi_device":selection,"cdi_spec":spec,"device_node":node,"device_gid":gid,"model":alias,
            "weights":weights,"slots":slots,"context":llama["heavy_context"],
            "threads":llama["heavy_threads"],"changed":false}),
        );
    }
    let mut projected = data.clone();
    for (target, source) in [
        ("light_threads", "heavy_threads"),
        ("light_batch_size", "heavy_batch_size"),
        ("light_ubatch_size", "heavy_ubatch_size"),
        ("slot_dir", "heavy_slot_dir"),
        ("light_gpu_resource", "heavy_gpu_resource"),
    ] {
        projected["llamacpp"][target] = llama[source].clone();
    }
    projected["llamacpp"]["light_backend"] = Value::String("cuda".into());
    projected["llamacpp"]["light_backends"]["cuda"]["image_key"] =
        Value::String("llm_heavy_llamacpp".into());
    projected["llamacpp"]["light_backends"]["cuda"]["device"] = Value::String("CUDA0".into());
    projected["llamacpp"]["light_backends"]["cuda"]["gpu_layers"] = Value::String("all".into());
    let cfg = light_settings(&projected)?;
    let pci = resource_pci(root, data, resource)?;
    let gpu = pci_inventory(root)?
        .into_iter()
        .find(|gpu| gpu.pci == pci)
        .ok_or("heavy CUDA resource is not a discovered PCI GPU")?;
    let (cdi, gid) = light_cuda_device(root, data, &cfg, &gpu)?;
    let selection = data["gpu"]["cdi"]["nvidia"]["device"]
        .as_str()
        .ok_or("NVIDIA CDI device missing")?;
    if selection != cdi {
        return Err("heavy CUDA requires the exact selected GPU UUID CDI device; all/index selectors are not accepted".into());
    }
    Ok(
        json!({"engine":"llamacpp","unit":"mios-llm-heavy.service","backend":"cuda",
        "device":"CUDA0","gpu_layers":layers,"fit_target_mib":fit_target,"image":cfg.image,"resource":resource,"pci":pci,
        "cdi_device":cdi,"device_gid":gid,"model":alias,"weights":weights,"slots":slots,
        "context":llama["heavy_context"],"threads":llama["heavy_threads"],"changed":false}),
    )
}

/// `mios-gen model-tier --lane heavy --ensure-cdi`, before every start of the CUDA heavy
/// engine: when no [gpu.cdi.nvidia].specs file is in [llamacpp.heavy_wsl].cdi_dir (a
/// spec lost after boot), run their producer ([gpu.cdi.nvidia].producer) once. A present
/// spec costs one lookup per name and no re-run; a host whose heavy engine is not CUDA is
/// left alone. It proves nothing: the admission after it still fails closed on a bad spec.
pub fn ensure_heavy_cdi(
    root: &Path,
    data: &Value,
    run: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> Result<Json, String> {
    match crate::light_tiers::resolve_heavy_engine(root, data)? {
        Some((_, crate::light_tiers::GpuKind::Cuda)) => {}
        _ => {
            return Ok(
                json!({"action":"none","reason":"the heavy engine is not CUDA on this host"}),
            )
        }
    }
    let wsl = heavy_wsl(data)?;
    let nvidia = data
        .get("gpu")
        .and_then(|g| g.get("cdi"))
        .and_then(|c| c.get("nvidia"))
        .ok_or("missing [gpu.cdi.nvidia]")?;
    let dir = root.join(wsl.cdi_dir.strip_prefix("/").map_err(|e| e.to_string())?);
    let present = || -> Result<Option<PathBuf>, String> {
        for spec in nvidia
            .get("specs")
            .and_then(Value::as_array)
            .ok_or("gpu.cdi.nvidia.specs must be a list of spec file names")?
        {
            let file = spec
                .as_str()
                .filter(|f| {
                    !f.is_empty()
                        && !f.starts_with('.')
                        && f.bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                })
                .ok_or("gpu.cdi.nvidia.specs must name plain spec files")?;
            if fs::symlink_metadata(dir.join(file)).is_ok() {
                return Ok(Some(dir.join(file)));
            }
        }
        Ok(None)
    };
    if let Some(spec) = present()? {
        return Ok(json!({"action":"none","spec":spec}));
    }
    let producer = light_string(nvidia, "producer")?;
    let path = Path::new(producer);
    if !path.is_absolute()
        || !producer
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("gpu.cdi.nvidia.producer must be one absolute program path".into());
    }
    let rooted = root.join(path.strip_prefix("/").map_err(|e| e.to_string())?);
    if !rooted.is_file() {
        return Err(format!("CDI producer {producer} is missing"));
    }
    run(&rooted)?;
    Ok(json!({"action":"regenerated","producer":producer,"spec":present()?}))
}

/// The first line of the heavy image drop-in: who owns it (an existing drop-in without it is
/// never overwritten).
const HEAVY_DROPIN_HEADER: &str = "# AI-hint: Native heavy engine image projection: the llama.cpp image of the GPU this host's heavy engine resolves to (mios-gen model-tier --image-dropin); never edit.";

/// The heavy engine's Quadlet drop-in for this host: Image= of the GPU kind the engine resolves
/// to (CUDA: image.sidecars.llm_heavy_llamacpp, Vulkan: [llamacpp.heavy_vulkan].image_key). The
/// unit is bootc-bound, so its own Image= stays the concrete CUDA reference and a Vulkan host
/// gets its image here. None: no llama.cpp heavy engine with a GPU on this host.
pub fn heavy_image_dropin(root: &Path, data: &Value) -> Result<Option<LightBackendPlan>, String> {
    let Some((engine, kind)) = crate::light_tiers::resolve_heavy_engine(root, data)? else {
        return Ok(None);
    };
    let llama = data.get("llamacpp").ok_or("missing [llamacpp]")?;
    let key = match kind {
        crate::light_tiers::GpuKind::Cuda => "llm_heavy_llamacpp".to_string(),
        crate::light_tiers::GpuKind::Vulkan => light_string(
            llama
                .get("heavy_vulkan")
                .ok_or("missing [llamacpp.heavy_vulkan]")?,
            "image_key",
        )?
        .to_string(),
    };
    let image = data
        .get("image")
        .and_then(|i| i.get("sidecars"))
        .and_then(|s| s.get(&key))
        .and_then(Value::as_str)
        .filter(|i| {
            !i.is_empty()
                && i.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"/._-:@".contains(&c))
        })
        .ok_or_else(|| format!("image.sidecars.{key} is not a single OCI image reference"))?;
    let policy = llama
        .get("tier_policy")
        .ok_or("missing [llamacpp.tier_policy]")?;
    let dropin = PathBuf::from(light_string(policy, "heavy_dropin")?);
    if dropin.parent()
        != Some(Path::new(
            "/etc/containers/systemd/mios-llm-heavy.container.d",
        ))
        || !dropin.file_name().is_some_and(|name| {
            let name = name.to_string_lossy();
            name.starts_with("30-")
                && name.ends_with(".conf")
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        })
    {
        return Err(
            "llamacpp.tier_policy.heavy_dropin must be a 30-*.conf in the heavy container's /etc dropin directory"
                .into(),
        );
    }
    Ok(Some(LightBackendPlan {
        backend: engine,
        image: image.to_string(),
        profile: None,
        resource: None,
        pci: None,
        output: root.join(dropin.strip_prefix("/").map_err(|e| e.to_string())?),
        contents: format!("{HEAVY_DROPIN_HEADER}\n[Container]\nImage={image}\n"),
    }))
}

/// `mios-gen model-tier --lane heavy --image-dropin [--apply [--reload]]`, mios-heavy-engine.service:
/// write the heavy image drop-in and reload systemd only when it changed, so the heavy start
/// that follows runs the right image. A host without a GPU for the engine is left alone.
pub fn run_heavy_image_dropin(root: &Path, apply: bool, reload: bool) -> Result<Json, String> {
    if reload && (!apply || root != Path::new("/")) {
        return Err("--reload requires --apply on the live root".into());
    }
    let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let Some(plan) = heavy_image_dropin(root, &data)? else {
        return Ok(
            json!({"action":"none","reason":"no llama.cpp heavy engine with a GPU on this host"}),
        );
    };
    let changed = if reload {
        apply_light_with_reload(root, &plan, &mut || {
            let status = std::process::Command::new("systemctl")
                .arg("daemon-reload")
                .status()
                .map_err(|e| format!("cannot reload systemd: {e}"))?;
            if status.success() {
                Ok(())
            } else {
                Err(format!("systemd daemon-reload failed: {status}"))
            }
        })?
    } else {
        apply && apply_light_backend(root, &plan)?
    };
    Ok(plan.to_json(changed))
}

/// [`ensure_heavy_cdi`] on the live root, running the producer as this (root) unit step.
pub fn run_ensure_heavy_cdi(root: &Path) -> Result<Json, String> {
    let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let live = root == Path::new("/");
    ensure_heavy_cdi(root, &data, &mut |producer| {
        if !live {
            return Err(format!("{} runs only on the live root", producer.display()));
        }
        let status = std::process::Command::new(producer)
            .status()
            .map_err(|e| format!("cannot run {}: {e}", producer.display()))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{} failed: {status}", producer.display()))
        }
    })
}

pub fn report_heavy_backend(root: &Path) -> Result<Json, String> {
    let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    heavy_backend_plan(root, &data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A fake /sys/class/drm + /dev/dri: card0 = nvidia 0000:01:00.0 (renderD129), card1 = amdgpu 0000:7a:00.0
    /// (renderD128, boot VGA) -- this machine's layout.
    pub(crate) fn fixture() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        for (pci, drv, vga) in [
            ("0000:01:00.0", "nvidia", "0"),
            ("0000:7a:00.0", "amdgpu", "1"),
        ] {
            let dev = r.join("devices").join(pci);
            fs::create_dir_all(&dev).unwrap();
            fs::create_dir_all(r.join("drivers").join(drv)).unwrap();
            symlink(r.join("drivers").join(drv), dev.join("driver")).unwrap();
            fs::write(dev.join("boot_vga"), format!("{vga}\n")).unwrap();
        }
        fs::create_dir_all(r.join("sys")).unwrap();
        fs::create_dir_all(r.join("dri")).unwrap();
        for (node, pci) in [
            ("card0", "0000:01:00.0"),
            ("renderD129", "0000:01:00.0"),
            ("card1", "0000:7a:00.0"),
            ("renderD128", "0000:7a:00.0"),
        ] {
            fs::create_dir_all(r.join("sys").join(node)).unwrap();
            symlink(
                r.join("devices").join(pci),
                r.join("sys").join(node).join("device"),
            )
            .unwrap();
        }
        for (c, st, en) in [
            ("card0-DP-3", "connected", "enabled"),
            ("card1-HDMI-A-1", "connected", "enabled"),
        ] {
            fs::create_dir_all(r.join("sys").join(c)).unwrap();
            fs::write(r.join("sys").join(c).join("status"), st).unwrap();
            fs::write(r.join("sys").join(c).join("enabled"), en).unwrap();
        }
        fs::create_dir_all(r.join("etc/mios/hyprland")).unwrap();
        fs::write(r.join("etc/mios/hyprland/igpu-pci"), "0000:7a:00.0\n").unwrap();
        fs::write(r.join("etc/mios/hyprland/dgpu-pci"), "0000:01:00.0\n").unwrap();
        d
    }

    pub(crate) fn fixture_host(d: &Path) -> (PathBuf, PathBuf) {
        (d.join("dri"), d.join("sys"))
    }

    fn ssot() -> Value {
        toml::from_str(
            &fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../usr/share/mios/mios.toml"),
            )
            .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn light_cpu_tier_mounts_its_own_map_and_bounds_the_lane() {
        let root = tempfile::tempdir().unwrap();
        let data = ssot();
        let dri = root.path().join("absent-dri");
        let sys = root.path().join("absent-sys");
        let plan = light_backend_plan(
            root.path(),
            &data,
            &Host {
                dri: &dri,
                sys: &sys,
            },
            "",
        )
        .unwrap();
        assert!(plan.contents.contains(
            "Volume=/usr/share/mios/llamacpp/mios-llm-light-cpu.yaml:/app/config.yaml:ro\n"
        ));
        let cpu = &data["llamacpp"]["light_backends"]["cpu"];
        assert!(plan.contents.ends_with(&format!(
            "[Service]\nMemoryHigh={}\nMemoryMax={}\nMemorySwapMax={}\n",
            cpu["memory_high"].as_str().unwrap(),
            cpu["memory_max"].as_str().unwrap(),
            cpu["memory_swap_max"].as_str().unwrap()
        )));
    }

    #[test]
    fn gpu_backends_mount_the_full_map_unbounded() {
        for backend in ["cuda", "vulkan"] {
            let mut data = ssot();
            data["llamacpp"]["light_backend"] = Value::String(backend.into());
            let cfg = light_settings(&data).unwrap();
            assert_eq!(cfg.config, "/usr/share/mios/llamacpp/mios-llm-light.yaml");
            assert_eq!(cfg.memory, None, "{backend} lane bounded");
        }
    }

    #[test]
    fn light_memory_and_config_are_validated() {
        let set = |k: &str, v: &str| {
            let mut data = ssot();
            data["llamacpp"]["light_backends"]["cpu"][k] = Value::String(v.into());
            light_settings(&data)
        };
        for (k, v) in [
            ("memory_high", "120%"),
            ("memory_max", "lots"),
            ("memory_swap_max", "1MG"),
            ("config", "/etc/x.yaml"),
            ("config", "/usr/share/mios/llamacpp/../x.yaml"),
            ("config", "/usr/share/mios/llamacpp/x.conf"),
        ] {
            assert!(set(k, v).is_err(), "{k}={v} accepted");
        }
        for (k, v) in [
            ("memory_high", "infinity"),
            ("memory_max", "4G"),
            ("memory_swap_max", "0"),
        ] {
            assert!(set(k, v).is_ok(), "{k}={v} rejected");
        }
        let mut data = ssot();
        data["llamacpp"]["light_backends"]["cpu"]
            .as_table_mut()
            .unwrap()
            .remove("memory_max");
        assert!(light_settings(&data).unwrap_err().contains("together"));
    }

    #[test]
    fn light_cpu_plan_is_device_free_and_apply_is_idempotent() {
        let root = tempfile::tempdir().unwrap();
        let data = ssot();
        let dri = root.path().join("absent-dri");
        let sys = root.path().join("absent-sys");
        let plan = light_backend_plan(
            root.path(),
            &data,
            &Host {
                dri: &dri,
                sys: &sys,
            },
            "",
        )
        .unwrap();
        assert_eq!(plan.backend, "cpu");
        assert!(plan.image.ends_with(":cpu"));
        assert!(plan.contents.contains("AddDevice=\nGroupAdd=\n"));
        assert!(!plan.contents.contains("AddDevice=/dev/"));
        assert!(plan.contents.contains("LLAMA_ARG_DEVICE=none"));
        assert!(!root.path().join("etc").exists(), "planning wrote files");
        assert!(apply_light_backend(root.path(), &plan).unwrap());
        let before = fs::metadata(&plan.output).unwrap().modified().unwrap();
        assert!(!apply_light_backend(root.path(), &plan).unwrap());
        assert_eq!(
            before,
            fs::metadata(&plan.output).unwrap().modified().unwrap()
        );
    }

    #[test]
    fn light_thread_budget_changes_the_runtime_projection_and_reload() {
        let root = tempfile::tempdir().unwrap();
        let mut data = ssot();
        data["llamacpp"]["light_backend"] = Value::String("cpu".into());
        data["llamacpp"]["light_threads"] = Value::Integer(1);
        let absent = root.path().join("absent");
        let host = Host {
            dri: &absent,
            sys: &absent,
        };
        let first = light_backend_plan(root.path(), &data, &host, "").unwrap();
        assert!(first.contents.contains("Environment=LLAMA_ARG_THREADS=1\n"));
        assert_eq!(
            first
                .contents
                .lines()
                .filter(|line| line.starts_with("Environment=LLAMA_ARG_THREADS="))
                .count(),
            1
        );
        assert!(!first.contents.contains("LLAMA_ARG_THREADS_BATCH"));
        let mut reloads = 0;
        assert!(apply_light_with_reload(root.path(), &first, &mut || {
            reloads += 1;
            Ok(())
        })
        .unwrap());
        assert!(!apply_light_with_reload(root.path(), &first, &mut || {
            reloads += 1;
            Ok(())
        })
        .unwrap());
        assert_eq!(reloads, 1);

        // Change only the existing operator knob, leaving the backend, image,
        // device, cache and other policy untouched.
        data["llamacpp"]["light_threads"] = Value::Integer(4);
        let changed = light_backend_plan(root.path(), &data, &host, "").unwrap();
        assert_eq!(changed.output, first.output);
        assert_eq!(
            changed.contents,
            first
                .contents
                .replace("LLAMA_ARG_THREADS=1\n", "LLAMA_ARG_THREADS=4\n")
        );
        assert!(apply_light_with_reload(root.path(), &changed, &mut || {
            reloads += 1;
            Ok(())
        })
        .unwrap());
        assert_eq!(reloads, 2);
        assert_eq!(
            fs::read_to_string(&changed.output).unwrap(),
            changed.contents
        );
        assert!(!apply_light_with_reload(root.path(), &changed, &mut || {
            reloads += 1;
            Ok(())
        })
        .unwrap());
        assert_eq!(reloads, 2, "unchanged thread budget must not reload");
    }

    #[test]
    fn light_thread_budget_rejects_invalid_values_before_touching_managed_output() {
        let root = tempfile::tempdir().unwrap();
        let mut data = ssot();
        data["llamacpp"]["light_backend"] = Value::String("cpu".into());
        let absent = root.path().join("absent");
        let host = Host {
            dri: &absent,
            sys: &absent,
        };
        let first = light_backend_plan(root.path(), &data, &host, "").unwrap();
        apply_light_backend(root.path(), &first).unwrap();
        let before = fs::read_to_string(&first.output).unwrap();
        for value in [
            Value::Integer(0),
            Value::Integer(-1),
            Value::Integer(i64::from(i32::MAX) + 1),
            Value::Float(1.5),
            Value::String("4".into()),
            Value::Boolean(true),
        ] {
            let mut invalid = data.clone();
            invalid["llamacpp"]["light_threads"] = value;
            assert!(light_backend_plan(root.path(), &invalid, &host, "")
                .unwrap_err()
                .contains("llamacpp.light_threads"));
            assert_eq!(fs::read_to_string(&first.output).unwrap(), before);
        }
        data["llamacpp"]
            .as_table_mut()
            .unwrap()
            .remove("light_threads");
        assert!(light_backend_plan(root.path(), &data, &host, "")
            .unwrap_err()
            .contains("llamacpp.light_threads"));
        assert_eq!(fs::read_to_string(&first.output).unwrap(), before);
    }

    #[test]
    fn light_batch_budget_changes_only_its_environment_and_reloads_once() {
        let root = tempfile::tempdir().unwrap();
        let mut data = ssot();
        data["llamacpp"]["light_backend"] = Value::String("cpu".into());
        let absent = root.path().join("absent");
        let host = Host {
            dri: &absent,
            sys: &absent,
        };
        let first = light_backend_plan(root.path(), &data, &host, "").unwrap();
        assert!(first
            .contents
            .contains("Environment=LLAMA_ARG_BATCH=2048\n"));
        assert!(first
            .contents
            .contains("Environment=LLAMA_ARG_UBATCH=512\n"));
        apply_light_backend(root.path(), &first).unwrap();

        data["llamacpp"]["light_batch_size"] = Value::Integer(128);
        data["llamacpp"]["light_ubatch_size"] = Value::Integer(64);
        let changed = light_backend_plan(root.path(), &data, &host, "").unwrap();
        assert_eq!(changed.output, first.output);
        assert_eq!(
            changed.contents,
            first
                .contents
                .replace("LLAMA_ARG_BATCH=2048\n", "LLAMA_ARG_BATCH=128\n")
                .replace("LLAMA_ARG_UBATCH=512\n", "LLAMA_ARG_UBATCH=64\n")
        );
        let mut reloads = 0;
        assert!(apply_light_with_reload(root.path(), &changed, &mut || {
            reloads += 1;
            Ok(())
        })
        .unwrap());
        let modified = fs::metadata(&changed.output).unwrap().modified().unwrap();
        assert!(!apply_light_with_reload(root.path(), &changed, &mut || {
            reloads += 1;
            Ok(())
        })
        .unwrap());
        assert_eq!(reloads, 1);
        assert_eq!(
            fs::metadata(&changed.output).unwrap().modified().unwrap(),
            modified
        );
        assert_eq!(
            fs::read_to_string(&changed.output).unwrap(),
            changed.contents
        );

        // Equal physical/logical budgets and the server parser's bounds are valid.
        for bound in [1, i64::from(i32::MAX)] {
            data["llamacpp"]["light_batch_size"] = Value::Integer(bound);
            data["llamacpp"]["light_ubatch_size"] = Value::Integer(bound);
            assert!(light_backend_plan(root.path(), &data, &host, "").is_ok());
        }
    }

    #[test]
    fn invalid_light_batch_budgets_preserve_existing_managed_output() {
        let root = tempfile::tempdir().unwrap();
        let mut data = ssot();
        data["llamacpp"]["light_backend"] = Value::String("cpu".into());
        let absent = root.path().join("absent");
        let host = Host {
            dri: &absent,
            sys: &absent,
        };
        let first = light_backend_plan(root.path(), &data, &host, "").unwrap();
        apply_light_backend(root.path(), &first).unwrap();
        let before = fs::read(&first.output).unwrap();
        let modified = fs::metadata(&first.output).unwrap().modified().unwrap();
        for key in ["light_batch_size", "light_ubatch_size"] {
            for value in [
                Value::Integer(0),
                Value::Integer(-1),
                Value::Integer(i64::from(i32::MAX) + 1),
                Value::Integer(i64::from(u32::MAX) + 1),
                Value::Float(64.5),
                Value::String("64".into()),
                Value::Boolean(true),
            ] {
                let mut invalid = data.clone();
                invalid["llamacpp"][key] = value;
                assert!(light_backend_plan(root.path(), &invalid, &host, "")
                    .unwrap_err()
                    .contains(key));
                assert_eq!(fs::read(&first.output).unwrap(), before);
                assert_eq!(
                    fs::metadata(&first.output).unwrap().modified().unwrap(),
                    modified
                );
            }
            let mut missing = data.clone();
            missing["llamacpp"].as_table_mut().unwrap().remove(key);
            assert!(light_backend_plan(root.path(), &missing, &host, "")
                .unwrap_err()
                .contains(key));
        }
        data["llamacpp"]["light_ubatch_size"] = Value::Integer(2049);
        assert!(light_backend_plan(root.path(), &data, &host, "")
            .unwrap_err()
            .contains("must not exceed"));
        assert_eq!(fs::read(&first.output).unwrap(), before);
        assert_eq!(
            fs::metadata(&first.output).unwrap().modified().unwrap(),
            modified
        );
    }

    #[test]
    fn light_cache_ram_reaches_environment_and_rejects_invalid_values() {
        let root = tempfile::tempdir().unwrap();
        let mut data = ssot();
        data["llamacpp"]["light_backend"] = Value::String("cpu".into());
        let absent = root.path().join("absent");
        let host = Host {
            dri: &absent,
            sys: &absent,
        };
        let first = light_backend_plan(root.path(), &data, &host, "").unwrap();
        assert!(first
            .contents
            .contains("Environment=LLAMA_ARG_CACHE_RAM=0\n"));
        apply_light_backend(root.path(), &first).unwrap();
        let before = fs::read(&first.output).unwrap();

        for valid in [0, 512, i64::from(i32::MAX)] {
            let mut updated = data.clone();
            updated["llamacpp"]["light_cache_ram"] = Value::Integer(valid);
            let plan = light_backend_plan(root.path(), &updated, &host, "").unwrap();
            assert!(plan
                .contents
                .contains(&format!("Environment=LLAMA_ARG_CACHE_RAM={valid}\n")));
        }

        for invalid_val in [
            Value::Integer(-1),
            Value::Integer(i64::from(i32::MAX) + 1),
            Value::Float(0.5),
            Value::String("0".into()),
            Value::Boolean(false),
        ] {
            let mut invalid = data.clone();
            invalid["llamacpp"]["light_cache_ram"] = invalid_val;
            assert!(light_backend_plan(root.path(), &invalid, &host, "")
                .unwrap_err()
                .contains("llamacpp.light_cache_ram"));
            assert_eq!(fs::read(&first.output).unwrap(), before);
        }

        let mut missing = data.clone();
        missing["llamacpp"]
            .as_table_mut()
            .unwrap()
            .remove("light_cache_ram");
        assert!(light_backend_plan(root.path(), &missing, &host, "")
            .unwrap_err()
            .contains("llamacpp.light_cache_ram"));
        assert_eq!(fs::read(&first.output).unwrap(), before);
    }

    #[test]
    fn light_render_identity_binds_one_real_node_and_derives_its_group() {
        let gpu = Gpu {
            card: "/dev/dri/card9".into(),
            render: Some("/dev/dri/renderD211".into()),
            pci: "0000:09:00.0".into(),
            driver: "amdgpu".into(),
            boot_vga: false,
        };
        let facts = LightRenderIdentity {
            path: "/dev/dri/renderD211".into(),
            dri: "/dev/dri".into(),
            character: true,
            device_number: "226:211".into(),
            kernel_number: "226:211\n".into(),
            pci: gpu.pci.clone(),
            driver: gpu.driver.clone(),
            gid: 581,
        };
        let drivers = vec!["amdgpu".into()];
        let validated = validate_light_render(&gpu, &drivers, facts.clone()).unwrap();
        assert_eq!(validated.path, Path::new("/dev/dri/renderD211"));
        assert_eq!(validated.gid, 581, "do not hardcode a host render gid");
        for fault in 0..6 {
            let mut bad = facts.clone();
            match fault {
                0 => bad.character = false,
                1 => bad.kernel_number = "226:128".into(),
                2 => bad.pci = "0000:01:00.0".into(),
                3 => bad.driver = "nvidia".into(),
                4 => bad.path = "/tmp/renderD211".into(),
                _ => bad.path = "/dev/dri/card9".into(),
            }
            assert!(
                validate_light_render(&gpu, &drivers, bad).is_err(),
                "accepted fault{fault}"
            );
        }
        let mut vfio = gpu.clone();
        vfio.driver = "vfio-pci".into();
        assert!(validate_light_render(&vfio, &["vfio-pci".into()], facts.clone()).is_err());
        assert!(validate_light_render(&gpu, &["nvidia".into()], facts).is_err());
    }

    #[test]
    fn light_backend_rejects_unknown_policies_and_output_injection() {
        let source = ssot();
        for fault in 0..7 {
            let mut data = source.clone();
            match fault {
                0 => data["llamacpp"]["light_backend"] = Value::String("typo".into()),
                1 => {
                    data["llamacpp"]["light_gpu_profile"] = Value::String("missing-profile".into())
                }
                2 => {
                    data["llamacpp"]["light_backends"]["cpu"]["device"] =
                        Value::String("none\nAddDevice=/dev/kfd".into())
                }
                3 => {
                    data["image"]["sidecars"]["llm_light_cpu"] =
                        Value::String("image\n[Service]\nExecStart=unsafe".into())
                }
                4 => {
                    data["llamacpp"]["light_runtime"]["dropin"] =
                        Value::String("/etc/other.conf".into())
                }
                5 => {
                    data["llamacpp"]["light_runtime"]["lock"] =
                        Value::String("/tmp/arbitrary".into())
                }
                _ => {
                    data["llamacpp"]["light_backends"]["cpu"]["gpu_layers"] =
                        Value::String("all".into())
                }
            }
            assert!(light_settings(&data).is_err(), "accepted fault{fault}");
        }
    }

    #[test]
    fn light_rejects_a_misplaced_image_pin_instead_of_replacing_it_with_a_default() {
        let mut data = ssot();
        data["image"].as_table_mut().unwrap().insert(
            "llm_light_cpu".into(),
            Value::String("registry.test/explicit@sha256:deadbeef".into()),
        );
        let error = light_settings(&data).unwrap_err();
        assert!(
            error.contains("canonical image.sidecars.llm_light_cpu"),
            "{error}"
        );
    }

    fn with_resource(mut data: Value, id: &str, selector: &str) -> Value {
        data["llamacpp"]["light_gpu_resource"] = Value::String(id.into());
        let resources = data["gpu"]
            .as_table_mut()
            .unwrap()
            .entry("resources")
            .or_insert_with(|| Value::Table(Default::default()));
        resources
            .as_table_mut()
            .unwrap()
            .insert(id.into(), toml::from_str(selector).unwrap());
        data
    }

    fn cuda_headless_fixture() -> (tempfile::TempDir, Value) {
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        let pci = root.path().join("sys/bus/pci/devices/0000:09:00.0");
        let driver = root.path().join("sys/bus/pci/drivers/nvidia");
        fs::create_dir_all(&pci).unwrap();
        fs::create_dir_all(&driver).unwrap();
        symlink(&driver, pci.join("driver")).unwrap();
        for (key, value) in [
            ("vendor", "0x10de"),
            ("device", "0x2684"),
            ("class", "0x030000"),
            ("boot_vga", "0"),
        ] {
            fs::write(pci.join(key), value).unwrap();
        }
        let mut data = with_resource(ssot(), "accelerator", "pci='0000:09:00.0'");
        data["llamacpp"]["light_backend"] = Value::String("cuda".into());
        data.as_table_mut().unwrap().remove("desktop");
        let cfg = light_settings(&data).unwrap();
        let information = root
            .path()
            .join(cfg.cuda_information.strip_prefix("/").unwrap())
            .join("0000:09:00.0/information");
        fs::create_dir_all(information.parent().unwrap()).unwrap();
        // A real harmless character inode supplies stat metadata without any GPU access.
        let node = fs::metadata("/dev/null").unwrap();
        let major = rustix::fs::major(node.rdev());
        let minor = rustix::fs::minor(node.rdev());
        fs::write(&information, format!("Model: Fixture CUDA device\nGPU UUID: GPU-11111111-2222-3333-4444-555555555555\nBus Location: 0000:09:00.0\nDevice Minor: {minor}\n")).unwrap();
        fs::create_dir_all(root.path().join("dev")).unwrap();
        symlink("/dev/null", root.path().join(format!("dev/nvidia{minor}"))).unwrap();
        fs::write(root.path().join("proc/devices"), format!("Character devices:\n{major} nvidia\n{major} nvidiactl\n{major} nvidia-modeset\n\nBlock devices:\n")).unwrap();
        (root, data)
    }

    fn heavy_cuda_fixture() -> (tempfile::TempDir, Value) {
        let (root, mut data) = cuda_headless_fixture();
        data["ai"]["heavy_engine"] = Value::String("llamacpp".into());
        data["llamacpp"]["heavy_gpu_resource"] = Value::String("accelerator".into());
        data["gpu"]["cdi"]["nvidia"]["device"] =
            Value::String("nvidia.com/gpu=GPU-11111111-2222-3333-4444-555555555555".into());
        seed_heavy_payload(root.path(), &data);
        (root, data)
    }

    /// The heavy GGUF and its declared cache/slot directories under a fixture root.
    fn seed_heavy_payload(root: &Path, data: &Value) {
        let llama = &data["llamacpp"];
        let models = root.join(
            llama["models_dir"]
                .as_str()
                .unwrap()
                .trim_start_matches('/'),
        );
        fs::create_dir_all(&models).unwrap();
        fs::write(
            models.join(llama["heavy_model_file"].as_str().unwrap()),
            b"GGUF\x03\0\0\0fixture",
        )
        .unwrap();
        let slots = root.join(
            llama["heavy_slot_dir"]
                .as_str()
                .unwrap()
                .trim_start_matches('/'),
        );
        fs::create_dir_all(slots.join("cache")).unwrap();
        fs::create_dir_all(slots.join("slots")).unwrap();
    }

    /// The spec mios-cdi-detect writes on a WSL host without nvidia-ctk (MiOS-DEV's
    /// /run/cdi/wsl2-nvidia.yaml), read from the producer so the two cannot drift apart.
    fn detect_wsl_spec() -> String {
        let detect = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../usr/libexec/mios/mios-cdi-detect"),
        )
        .unwrap();
        let body = detect.split("<<'WSLCDI'\n").nth(1).unwrap();
        format!("{}\n", body.split("\nWSLCDI\n").next().unwrap())
    }

    /// A WSL guest as MiOS-DEV has it: /dev/dxg (a harmless /dev/null inode standing in for
    /// the 10:258 misc node), its misc registration, an ELF libcuda in the driver store and
    /// the WSL CDI spec in /run/cdi -- and no PCI, DRM or /proc/driver/nvidia.
    fn heavy_wsl_fixture() -> (tempfile::TempDir, Value) {
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        let r = root.path();
        let rdev = fs::metadata("/dev/null").unwrap().rdev();
        let (major, minor) = (rustix::fs::major(rdev), rustix::fs::minor(rdev));
        fs::create_dir_all(r.join("dev")).unwrap();
        symlink("/dev/null", r.join("dev/dxg")).unwrap();
        fs::create_dir_all(r.join("proc")).unwrap();
        fs::write(
            r.join("proc/devices"),
            format!("Character devices:\n{major} misc\n\nBlock devices:\n8 sd\n"),
        )
        .unwrap();
        fs::create_dir_all(r.join("sys/class/misc/dxg")).unwrap();
        fs::write(
            r.join("sys/class/misc/dxg/dev"),
            format!("{major}:{minor}\n"),
        )
        .unwrap();
        fs::create_dir_all(r.join("usr/lib/wsl/lib")).unwrap();
        fs::write(
            r.join("usr/lib/wsl/lib/libcuda.so.1"),
            b"\x7fELF\x02\x01\x01fixture",
        )
        .unwrap();
        fs::create_dir_all(r.join("run/cdi")).unwrap();
        fs::write(r.join("run/cdi/wsl2-nvidia.yaml"), detect_wsl_spec()).unwrap();
        let mut data = ssot();
        data["ai"]["heavy_engine"] = Value::String("auto".into());
        seed_heavy_payload(r, &data);
        (root, data)
    }

    #[test]
    fn canonical_heavy_cuda_reuses_kernel_proof_without_mutating_light() {
        let (root, data) = heavy_cuda_fixture();
        let prior = data.clone();
        let result = heavy_backend_plan(root.path(), &data).unwrap();
        assert_eq!(result["unit"], "mios-llm-heavy.service");
        assert_eq!(result["engine"], "llamacpp");
        assert_eq!(result["device"], "CUDA0");
        assert_eq!(
            result["model"],
            data["nodes"]["local-heavy"]["model"].as_str().unwrap()
        );
        assert_eq!(result["changed"], false);
        assert_eq!(data, prior);
        assert!(!root.path().join("etc/containers").exists());
    }

    #[test]
    fn canonical_heavy_rejects_cpu_vfio_wrong_cdi_missing_weights_and_bad_budgets() {
        let (root, data) = heavy_cuda_fixture();
        for selection in [
            "nvidia.com/gpu=all",
            "nvidia.com/gpu=0",
            "nvidia.com/gpu=GPU-22222222-2222-3333-4444-555555555555",
        ] {
            let mut invalid = data.clone();
            invalid["gpu"]["cdi"]["nvidia"]["device"] = Value::String(selection.into());
            assert!(
                heavy_backend_plan(root.path(), &invalid).is_err(),
                "{selection}"
            );
        }
        for (key, value) in [
            ("heavy_threads", 0),
            ("heavy_context", -1),
            ("heavy_batch_size", 1),
            ("heavy_parallel", i64::MAX),
        ] {
            let mut invalid = data.clone();
            invalid["llamacpp"][key] = Value::Integer(value);
            assert!(heavy_backend_plan(root.path(), &invalid).is_err(), "{key}");
        }
        for model in ["../model.gguf", "model.gguf --device none", "missing.gguf"] {
            let mut invalid = data.clone();
            invalid["llamacpp"]["heavy_model_file"] = Value::String(model.into());
            assert!(
                heavy_backend_plan(root.path(), &invalid).is_err(),
                "{model}"
            );
        }
        let mut invalid = data.clone();
        invalid["ai"]["heavy_engine"] = Value::String("vllm".into());
        assert!(heavy_backend_plan(root.path(), &invalid).is_err());
        let pci = root.path().join("sys/bus/pci/devices/0000:09:00.0/driver");
        fs::remove_file(&pci).unwrap();
        let vfio = root.path().join("sys/bus/pci/drivers/vfio-pci");
        fs::create_dir_all(&vfio).unwrap();
        symlink(vfio, pci).unwrap();
        assert!(heavy_backend_plan(root.path(), &data)
            .unwrap_err()
            .contains("driver"));
    }

    #[test]
    fn heavy_vulkan_picks_the_amd_render_node_and_never_the_nvidia_one() {
        let d = fixture();
        let (dri, sys) = fixture_host(d.path());
        let host = Host {
            dri: &dri,
            sys: &sys,
        };
        let data = ssot();
        let gpu = heavy_vulkan_gpu(d.path(), &data, &host).unwrap().unwrap();
        assert_eq!(gpu.pci, "0000:7a:00.0");
        assert_eq!(gpu.driver, "amdgpu");
        assert!(gpu.render.as_ref().unwrap().ends_with("renderD128"));
        let mut other = data.clone();
        other["llamacpp"]["heavy_vulkan"]["drivers"] =
            Value::Array(vec![Value::String("i915".into())]);
        assert!(heavy_vulkan_gpu(d.path(), &other, &host).unwrap().is_none());
    }

    #[test]
    fn heavy_vulkan_fails_closed_without_an_eligible_render_node() {
        let (root, mut data) = heavy_cuda_fixture();
        data["ai"]["heavy_engine"] = Value::String("llamacpp-vulkan".into());
        let err = heavy_backend_plan(root.path(), &data).unwrap_err();
        assert!(err.contains("does not start"), "{err}");
    }

    #[test]
    fn heavy_admission_refuses_a_kv_cache_below_the_tool_safe_floor() {
        let (root, mut data) = heavy_cuda_fixture();
        data["llamacpp"]["heavy_cache_type"] = Value::String("q4_0".into());
        let err = heavy_backend_plan(root.path(), &data).unwrap_err();
        assert!(err.contains("tool-safe"), "{err}");
    }

    /// [ai].heavy_engine = "auto" on each host shape: no GPU, WSL dxg without and with the
    /// Windows NVIDIA CUDA library, an AMD render node, a bare-metal NVIDIA driver too, a pin.
    #[test]
    fn auto_detects_cuda_vulkan_or_no_heavy_lane_and_a_pin_still_wins() {
        use crate::light_tiers::GpuKind;
        fn auto_on(root: &Path, data: &Value, dri: &Path, sys: &Path) -> Option<(String, GpuKind)> {
            crate::light_tiers::resolve_heavy_engine_on(root, data, &Host { dri, sys }).unwrap()
        }
        fn want(engine: &str, kind: GpuKind) -> Option<(String, GpuKind)> {
            Some((engine.to_string(), kind))
        }
        let mut data = ssot();
        data["ai"]["heavy_engine"] = Value::String("auto".into());

        // No GPU at all: no heavy lane (the unit's ExecCondition skips it).
        let bare = tempfile::tempdir().unwrap();
        let (dri, sys) = (
            bare.path().join("dev/dri"),
            bare.path().join("sys/class/drm"),
        );
        assert_eq!(auto_on(bare.path(), &data, &dri, &sys), None);
        // WSL's dxg alone is any vendor's GPU (an AMD or Intel Windows host): still no CUDA.
        fs::create_dir_all(bare.path().join("dev")).unwrap();
        fs::write(bare.path().join("dev/dxg"), "").unwrap();
        assert_eq!(auto_on(bare.path(), &data, &dri, &sys), None);
        // WSL with the Windows NVIDIA driver's CUDA library: CUDA (the X570's MiOS-DEV).
        fs::create_dir_all(bare.path().join("usr/lib/wsl/lib")).unwrap();
        fs::write(bare.path().join("usr/lib/wsl/lib/libcuda.so.1"), "").unwrap();
        assert_eq!(
            auto_on(bare.path(), &data, &dri, &sys),
            want("llamacpp", GpuKind::Cuda)
        );

        // An amdgpu render node and no NVIDIA driver (the PS5, the B550): Vulkan.
        let d = fixture();
        let (dri, sys) = fixture_host(d.path());
        assert_eq!(
            auto_on(d.path(), &data, &dri, &sys),
            want("llamacpp-vulkan", GpuKind::Vulkan)
        );
        // The bare-metal NVIDIA driver loaded as well: CUDA, first in [llamacpp.heavy_auto].prefer.
        fs::create_dir_all(d.path().join("dev")).unwrap();
        fs::write(d.path().join("dev/nvidiactl"), "").unwrap();
        assert_eq!(
            auto_on(d.path(), &data, &dri, &sys),
            want("llamacpp", GpuKind::Cuda)
        );
        let mut vulkan_first = data.clone();
        vulkan_first["llamacpp"]["heavy_auto"]["prefer"] = Value::Array(vec![
            Value::String("vulkan".into()),
            Value::String("cuda".into()),
        ]);
        assert_eq!(
            auto_on(d.path(), &vulkan_first, &dri, &sys),
            want("llamacpp-vulkan", GpuKind::Vulkan)
        );
        // A native host pin wins; retired primary profiles now require explicit migration.
        let mut pinned = data.clone();
        pinned["ai"]["heavy_engine"] = Value::String("llamacpp-vulkan".into());
        assert_eq!(
            auto_on(d.path(), &pinned, &dri, &sys),
            want("llamacpp-vulkan", GpuKind::Vulkan)
        );
        pinned["ai"]["heavy_engine"] = Value::String("vllm".into());
        assert!(crate::light_tiers::resolve_heavy_engine_on(
            d.path(),
            &pinned,
            &Host {
                dri: &dri,
                sys: &sys
            }
        )
        .unwrap_err()
        .contains("migrate"));
        // A prefer entry that is not a GPU kind is an SSOT error, not a silent skip.
        let mut bad = data.clone();
        bad["llamacpp"]["heavy_auto"]["prefer"] = Value::Array(vec![Value::String("rocm".into())]);
        assert!(crate::light_tiers::resolve_heavy_engine_on(
            d.path(),
            &bad,
            &Host {
                dri: &dri,
                sys: &sys
            }
        )
        .is_err());
    }

    #[test]
    fn heavy_wsl_admits_a_verified_dxg_host_without_pci() {
        let (root, data) = heavy_wsl_fixture();
        let r = root.path();
        assert!(!r.join("sys/bus/pci").exists() && !r.join("proc/driver/nvidia").exists());
        assert_eq!(
            data["gpu"]["cdi"]["nvidia"]["device"].as_str(),
            Some("nvidia.com/gpu=all")
        );
        let prior = data.clone();
        for engine in ["auto", "llamacpp"] {
            let mut d = data.clone();
            d["ai"]["heavy_engine"] = Value::String(engine.into());
            let result = heavy_backend_plan(r, &d).unwrap();
            assert_eq!(result["engine"], "llamacpp", "{engine}");
            assert_eq!(result["backend"], "cuda");
            assert_eq!(result["transport"], "dxg");
            assert_eq!(result["device"], "CUDA0");
            assert_eq!(result["device_node"], "/dev/dxg");
            // The WSL GPU also drives the Windows desktop: auto layers, --fit's margin free.
            assert_eq!(result["gpu_layers"], "auto");
            assert_eq!(result["fit_target_mib"], 1024);
            assert_eq!(result["cdi_device"], "nvidia.com/gpu=all");
            assert!(result["cdi_spec"]
                .as_str()
                .unwrap()
                .ends_with("run/cdi/wsl2-nvidia.yaml"));
            // /dev/null, like MiOS-DEV's dxg, is world read/write: no group to add.
            assert!(result["device_gid"].is_null());
            assert!(result["pci"].is_null() && result["resource"].is_null());
            assert_eq!(
                result["image"],
                data["image"]["sidecars"]["llm_heavy_llamacpp"]
                    .as_str()
                    .unwrap()
            );
        }
        assert_eq!(data, prior);
        assert!(!r.join("etc").exists());
        // The spec nvidia-ctk writes in WSL mode (node on the device, driver-store files
        // mounted globally, JSON) serves the same device.
        let ctk = json!({"cdiVersion":"0.5.0","kind":"nvidia.com/gpu",
            "devices":[{"name":"all","containerEdits":{"deviceNodes":[{"path":"/dev/dxg"}]}}],
            "containerEdits":{"mounts":[
                {"hostPath":"/usr/lib/wsl/drivers/nv_dispi.inf_amd64_fixture/libcuda.so.1.1",
                 "containerPath":"/usr/lib/wsl/drivers/nv_dispi.inf_amd64_fixture/libcuda.so.1.1",
                 "options":["ro","nosuid","nodev","bind"]}]}});
        fs::remove_file(r.join("run/cdi/wsl2-nvidia.yaml")).unwrap();
        fs::write(r.join("run/cdi/nvidia-wsl.yaml"), ctk.to_string()).unwrap();
        let result = heavy_backend_plan(r, &data).unwrap();
        assert!(result["cdi_spec"]
            .as_str()
            .unwrap()
            .ends_with("run/cdi/nvidia-wsl.yaml"));
    }

    #[test]
    fn heavy_wsl_rejects_forged_node_driver_store_and_cdi_proofs() {
        for fault in 0..17 {
            let (root, data) = heavy_wsl_fixture();
            heavy_backend_plan(root.path(), &data).unwrap();
            let r = root.path();
            let lib = r.join("usr/lib/wsl/lib/libcuda.so.1");
            let spec = r.join("run/cdi/wsl2-nvidia.yaml");
            let edit = |from: &str, to: &str| {
                let text = fs::read_to_string(&spec).unwrap();
                assert!(text.contains(from), "{from}");
                fs::write(&spec, text.replace(from, to)).unwrap();
            };
            match fault {
                // A forged node: a regular file, or one that is not the kernel's misc dxg.
                0 => {
                    fs::remove_file(r.join("dev/dxg")).unwrap();
                    fs::write(r.join("dev/dxg"), "not a character node").unwrap();
                }
                1 => fs::write(r.join("proc/devices"), "Character devices:\n999 misc\n").unwrap(),
                2 => fs::write(r.join("proc/devices"), "Character devices:\n1 mem\n").unwrap(),
                3 => fs::write(r.join("sys/class/misc/dxg/dev"), "10:999\n").unwrap(),
                4 => fs::remove_dir_all(r.join("sys/class/misc/dxg")).unwrap(),
                // A missing or non-ELF libcuda, or one outside the driver store.
                5 => fs::remove_file(&lib).unwrap(),
                6 => fs::write(&lib, "#!/bin/sh\n").unwrap(),
                7 => {
                    fs::write(r.join("libcuda.so.1"), b"\x7fELF\x02\x01\x01outside").unwrap();
                    fs::remove_file(&lib).unwrap();
                    symlink(r.join("libcuda.so.1"), &lib).unwrap();
                }
                // A missing CDI spec (the post-boot loss seen on MiOS-DEV).
                8 => fs::remove_file(&spec).unwrap(),
                // A non-WSL spec: bare-metal nodes and libraries, no dxg.
                9 => fs::write(
                    &spec,
                    "cdiVersion: \"0.6.0\"\nkind: nvidia.com/gpu\ndevices:\n  - name: all\n    containerEdits:\n      deviceNodes:\n        - path: /dev/nvidia0\n        - path: /dev/nvidiactl\n      mounts:\n        - hostPath: /usr/lib64/libcuda.so.1\n          containerPath: /usr/lib64/libcuda.so.1\n",
                )
                .unwrap(),
                // dxg but no driver store mount, or a store mount that escapes it.
                10 => edit("hostPath: /usr/lib/wsl", "hostPath: /opt/wsl"),
                11 => edit("hostPath: /usr/lib/wsl", "hostPath: /usr/lib/wsl/../../etc"),
                // A symlinked, duplicated, unparseable or other-vendor spec.
                12 => {
                    fs::rename(&spec, r.join("wsl2-nvidia.yaml")).unwrap();
                    symlink(r.join("wsl2-nvidia.yaml"), &spec).unwrap();
                }
                13 => fs::copy(&spec, r.join("run/cdi/nvidia-wsl.yaml")).map(drop).unwrap(),
                14 => fs::write(&spec, "cdiVersion: [unterminated\n").unwrap(),
                15 => edit("kind: nvidia.com/gpu", "kind: amd.com/gpu"),
                // The spec serves another device name, not the configured selector.
                _ => edit("name: all", "name: \"0\""),
            }
            assert!(
                heavy_backend_plan(root.path(), &data).is_err(),
                "accepted WSL heavy proof fault {fault}"
            );
        }
    }

    #[test]
    fn heavy_wsl_accepts_only_its_selector_and_only_listed_specs() {
        let (root, data) = heavy_wsl_fixture();
        for selection in [
            "nvidia.com/gpu=0",
            "nvidia.com/gpu=GPU-11111111-2222-3333-4444-555555555555",
            "amd.com/gpu=all",
            "nvidia.com/gpu",
            "nvidia.com/gpu=all --privileged",
            "=all",
            "",
        ] {
            let mut invalid = data.clone();
            invalid["gpu"]["cdi"]["nvidia"]["device"] = Value::String(selection.into());
            assert!(
                heavy_backend_plan(root.path(), &invalid).is_err(),
                "accepted {selection:?}"
            );
        }
        let mut unlisted = data.clone();
        unlisted["gpu"]["cdi"]["nvidia"]["specs"] =
            Value::Array(vec![Value::String("nvidia.yaml".into())]);
        assert!(heavy_backend_plan(root.path(), &unlisted).is_err());
        let mut escaping = data.clone();
        escaping["gpu"]["cdi"]["nvidia"]["specs"] =
            Value::Array(vec![Value::String("../cdi/wsl2-nvidia.yaml".into())]);
        assert!(heavy_backend_plan(root.path(), &escaping).is_err());
        for (key, value) in [
            ("device_node", "/tmp/dxg"),
            ("device_node", "/dev/../etc/dxg"),
            ("lib_dir", "/"),
            ("lib_dir", "usr/lib/wsl"),
            ("libcuda", "../lib/libcuda.so.1"),
            ("libcuda", "/usr/lib/wsl/lib/libcuda.so.1"),
            ("cdi_dir", "run/cdi"),
            ("selector", "all --privileged"),
        ] {
            let mut invalid = data.clone();
            invalid["llamacpp"]["heavy_wsl"][key] = Value::String(value.into());
            assert!(
                heavy_backend_plan(root.path(), &invalid).is_err(),
                "accepted heavy_wsl.{key}={value:?}"
            );
        }
    }

    #[test]
    fn bare_metal_heavy_cuda_admission_is_unchanged_by_the_wsl_transport() {
        // No dxg node: the exact-UUID PCI proof, which still refuses the WSL selector.
        let (root, data) = heavy_cuda_fixture();
        let result = heavy_backend_plan(root.path(), &data).unwrap();
        assert_eq!(result["pci"], "0000:09:00.0");
        assert!(result.get("transport").is_none());
        assert_eq!(result["gpu_layers"], "all");
        assert_eq!(result["fit_target_mib"], 1024);
        assert_eq!(
            result["cdi_device"],
            "nvidia.com/gpu=GPU-11111111-2222-3333-4444-555555555555"
        );
        let mut all = data.clone();
        all["gpu"]["cdi"]["nvidia"]["device"] = Value::String("nvidia.com/gpu=all".into());
        assert!(heavy_backend_plan(root.path(), &all).is_err());
        // A forged dxg on bare metal takes the WSL proof and fails it; it never falls back.
        fs::write(root.path().join("dev/dxg"), "forged").unwrap();
        assert!(heavy_backend_plan(root.path(), &data).is_err());
    }

    #[test]
    fn heavy_gpu_layers_and_fit_target_are_validated_on_every_transport() {
        let (pci_root, pci) = heavy_cuda_fixture();
        let (wsl_root, wsl) = heavy_wsl_fixture();
        for layers in [
            "0",
            "-1",
            "+4",
            "",
            "auto --device none",
            "all\nAddDevice=/dev/kfd",
        ] {
            let mut invalid = pci.clone();
            invalid["llamacpp"]["heavy_gpu_layers"] = Value::String(layers.into());
            assert!(
                heavy_backend_plan(pci_root.path(), &invalid).is_err(),
                "accepted heavy_gpu_layers={layers:?}"
            );
            let mut invalid = wsl.clone();
            invalid["llamacpp"]["heavy_wsl"]["gpu_layers"] = Value::String(layers.into());
            assert!(
                heavy_backend_plan(wsl_root.path(), &invalid).is_err(),
                "accepted heavy_wsl.gpu_layers={layers:?}"
            );
        }
        let mut integer = pci.clone();
        integer["llamacpp"]["heavy_gpu_layers"] = Value::Integer(33);
        assert!(heavy_backend_plan(pci_root.path(), &integer).is_err());
        for layers in ["auto", "all", "33"] {
            let mut valid = pci.clone();
            valid["llamacpp"]["heavy_gpu_layers"] = Value::String(layers.into());
            assert_eq!(
                heavy_backend_plan(pci_root.path(), &valid).unwrap()["gpu_layers"],
                layers
            );
            let mut valid = wsl.clone();
            valid["llamacpp"]["heavy_wsl"]["gpu_layers"] = Value::String(layers.into());
            assert_eq!(
                heavy_backend_plan(wsl_root.path(), &valid).unwrap()["gpu_layers"],
                layers
            );
        }
        for target in [
            Value::Integer(0),
            Value::Integer(-1),
            Value::Integer(i64::from(i32::MAX) + 1),
            Value::String("1024".into()),
        ] {
            let mut invalid = wsl.clone();
            invalid["llamacpp"]["heavy_fit_target_mib"] = target.clone();
            assert!(
                heavy_backend_plan(wsl_root.path(), &invalid).is_err(),
                "accepted heavy_fit_target_mib={target:?}"
            );
        }
        let mut margin = wsl.clone();
        margin["llamacpp"]["heavy_fit_target_mib"] = Value::Integer(1536);
        assert_eq!(
            heavy_backend_plan(wsl_root.path(), &margin).unwrap()["fit_target_mib"],
            1536
        );
    }

    /// The verified WSL host plus the CDI producer program the unit's first step may run.
    fn heavy_wsl_producer_fixture() -> (tempfile::TempDir, Value, PathBuf) {
        let (root, data) = heavy_wsl_fixture();
        let producer = root.path().join(
            data["gpu"]["cdi"]["nvidia"]["producer"]
                .as_str()
                .unwrap()
                .trim_start_matches('/'),
        );
        fs::create_dir_all(producer.parent().unwrap()).unwrap();
        fs::write(&producer, "#!/bin/sh\n").unwrap();
        (root, data, producer)
    }

    #[test]
    fn ensure_cdi_reruns_the_producer_only_when_no_listed_spec_is_present() {
        let (root, data, producer) = heavy_wsl_producer_fixture();
        let r = root.path();
        let spec = r.join("run/cdi/wsl2-nvidia.yaml");
        let mut runs: Vec<PathBuf> = Vec::new();
        // A present spec costs no re-run.
        let report = ensure_heavy_cdi(r, &data, &mut |p| {
            runs.push(p.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(report["action"], "none");
        assert!(runs.is_empty());
        // A spec lost after boot: the producer runs once and writes it back, and the
        // admission that follows passes again.
        let text = fs::read_to_string(&spec).unwrap();
        fs::remove_file(&spec).unwrap();
        assert!(heavy_backend_plan(r, &data).is_err());
        let report = ensure_heavy_cdi(r, &data, &mut |p| {
            runs.push(p.to_path_buf());
            fs::write(&spec, &text).map_err(|e| e.to_string())
        })
        .unwrap();
        assert_eq!(report["action"], "regenerated");
        assert_eq!(runs, vec![producer.clone()]);
        assert!(report["spec"]
            .as_str()
            .unwrap()
            .ends_with("run/cdi/wsl2-nvidia.yaml"));
        heavy_backend_plan(r, &data).unwrap();
        // The producer writes nothing usable: reported, and the admission still fails closed.
        fs::remove_file(&spec).unwrap();
        let report = ensure_heavy_cdi(r, &data, &mut |_| Ok(())).unwrap();
        assert_eq!(report["action"], "regenerated");
        assert!(report["spec"].is_null());
        assert!(heavy_backend_plan(r, &data).is_err());
        // A failing producer is an error (the unit's step ignores it; the admission decides).
        assert!(ensure_heavy_cdi(r, &data, &mut |_| Err("exit 1".into())).is_err());
        // A present but non-WSL spec is not re-run, and the admission refuses it.
        fs::write(
            &spec,
            "cdiVersion: \"0.6.0\"\nkind: nvidia.com/gpu\ndevices:\n  - name: all\n    containerEdits:\n      deviceNodes:\n        - path: /dev/nvidia0\n",
        )
        .unwrap();
        let mut reran = false;
        let report = ensure_heavy_cdi(r, &data, &mut |_| {
            reran = true;
            Ok(())
        })
        .unwrap();
        assert_eq!(report["action"], "none");
        assert!(!reran);
        assert!(heavy_backend_plan(r, &data).is_err());
    }

    #[test]
    fn ensure_cdi_leaves_non_cuda_hosts_alone_and_refuses_a_bad_producer() {
        // No GPU, or only an AMD render node: the heavy engine is not CUDA, nothing runs.
        let bare = tempfile::tempdir().unwrap();
        let mut auto = ssot();
        auto["ai"]["heavy_engine"] = Value::String("auto".into());
        let d = rooted_fixture();
        assert_eq!(
            crate::light_tiers::resolve_heavy_engine(d.path(), &auto)
                .unwrap()
                .map(|(engine, _)| engine),
            Some("llamacpp-vulkan".to_string())
        );
        for root in [bare.path(), d.path()] {
            let report = ensure_heavy_cdi(root, &auto, &mut |_| {
                panic!("ran the CDI producer on a host whose heavy engine is not CUDA")
            })
            .unwrap();
            assert_eq!(report["action"], "none");
        }
        // A missing or malformed producer is refused before anything runs.
        let (root, data, producer) = heavy_wsl_producer_fixture();
        fs::remove_file(root.path().join("run/cdi/wsl2-nvidia.yaml")).unwrap();
        let mut ran = false;
        for value in [
            "usr/libexec/mios/mios-cdi-detect",
            "/usr/libexec/../bin/sh",
            "/tmp/x; id",
        ] {
            let mut bad = data.clone();
            bad["gpu"]["cdi"]["nvidia"]["producer"] = Value::String(value.into());
            assert!(
                ensure_heavy_cdi(root.path(), &bad, &mut |_| {
                    ran = true;
                    Ok(())
                })
                .is_err(),
                "accepted producer {value:?}"
            );
        }
        fs::remove_file(&producer).unwrap();
        assert!(ensure_heavy_cdi(root.path(), &data, &mut |_| {
            ran = true;
            Ok(())
        })
        .is_err());
        assert!(!ran);
    }

    /// [`fixture`] laid out at the root's own /dev/dri and /sys/class/drm, where the heavy
    /// engine's detection looks on a live host.
    fn rooted_fixture() -> tempfile::TempDir {
        let d = fixture();
        fs::create_dir_all(d.path().join("dev")).unwrap();
        symlink(d.path().join("dri"), d.path().join("dev/dri")).unwrap();
        fs::create_dir_all(d.path().join("sys/class")).unwrap();
        symlink(d.path().join("sys"), d.path().join("sys/class/drm")).unwrap();
        d
    }

    #[test]
    fn the_heavy_image_dropin_carries_the_detected_gpus_image() {
        let mut data = ssot();
        data["ai"]["heavy_engine"] = Value::String("auto".into());
        let sidecar = |key: &str| data["image"]["sidecars"][key].as_str().unwrap().to_string();
        // An amdgpu render node: the Vulkan image.
        let d = rooted_fixture();
        let plan = heavy_image_dropin(d.path(), &data).unwrap().unwrap();
        let vulkan = sidecar(
            data["llamacpp"]["heavy_vulkan"]["image_key"]
                .as_str()
                .unwrap(),
        );
        assert_eq!(plan.image, vulkan);
        assert_eq!(plan.backend, "llamacpp-vulkan");
        assert!(plan.contents.starts_with(HEAVY_DROPIN_HEADER));
        assert!(plan
            .contents
            .ends_with(&format!("\n[Container]\nImage={vulkan}\n")));
        assert!(plan.output.ends_with(
            "etc/containers/systemd/mios-llm-heavy.container.d/30-mios-heavy-engine.conf"
        ));
        // Written once, then a no-op; a foreign drop-in at the path is never overwritten.
        assert!(apply_light_backend(d.path(), &plan).unwrap());
        assert!(!apply_light_backend(d.path(), &plan).unwrap());
        fs::write(&plan.output, "[Container]\nImage=evil\n").unwrap();
        assert!(apply_light_backend(d.path(), &plan).is_err());
        // The bare-metal NVIDIA driver as well: the CUDA image, which the bound unit also names.
        fs::create_dir_all(d.path().join("dev")).unwrap();
        fs::write(d.path().join("dev/nvidiactl"), "").unwrap();
        let plan = heavy_image_dropin(d.path(), &data).unwrap().unwrap();
        assert_eq!(plan.image, sidecar("llm_heavy_llamacpp"));
        // No GPU: nothing to project. A retired primary engine fails closed.
        let bare = tempfile::tempdir().unwrap();
        assert!(heavy_image_dropin(bare.path(), &data).unwrap().is_none());
        let mut vllm = data.clone();
        vllm["ai"]["heavy_engine"] = Value::String("vllm".into());
        assert!(heavy_image_dropin(d.path(), &vllm)
            .unwrap_err()
            .contains("migrate"));
        // The drop-in path is the heavy container's own 30-*.conf, nothing else.
        for path in [
            "/etc/containers/systemd/mios-llm-light.container.d/30-x.conf",
            "/etc/containers/systemd/mios-llm-heavy.container.d/10-x.conf",
            "/etc/containers/systemd/mios-llm-heavy.container.d/30-x y.conf",
        ] {
            let mut bad = data.clone();
            bad["llamacpp"]["tier_policy"]["heavy_dropin"] = Value::String(path.into());
            assert!(heavy_image_dropin(d.path(), &bad).is_err(), "{path}");
        }
        assert!(run_heavy_image_dropin(d.path(), false, true).is_err());
    }

    #[test]
    fn wsl_dxg_access_grants_a_group_only_when_needed_and_never_root() {
        let node = Path::new("/dev/dxg");
        assert_eq!(dxg_access(node, 0o20666, 0).unwrap().1, None);
        assert_eq!(dxg_access(node, 0o20660, 44).unwrap().1, Some(44));
        assert!(dxg_access(node, 0o20660, 0).is_err());
        assert!(dxg_access(node, 0o20600, 44).is_err());
    }

    #[test]
    fn auto_admits_the_detected_cuda_gpu_and_refuses_a_host_without_one() {
        let (root, mut data) = heavy_cuda_fixture();
        data["ai"]["heavy_engine"] = Value::String("auto".into());
        let err = heavy_backend_plan(root.path(), &data).unwrap_err();
        assert!(err.contains("a GPU it serves on"), "{err}");
        fs::write(root.path().join("dev/nvidiactl"), "").unwrap();
        let result = heavy_backend_plan(root.path(), &data).unwrap();
        assert_eq!(result["engine"], "llamacpp");
        assert_eq!(result["backend"], "cuda");
        assert_eq!(result["device"], "CUDA0");
        assert_eq!(
            result["cdi_device"],
            "nvidia.com/gpu=GPU-11111111-2222-3333-4444-555555555555"
        );
    }

    fn cuda_fixture_plan(root: &Path, data: &Value) -> Result<LightBackendPlan, String> {
        light_backend_plan(
            root,
            data,
            &Host {
                dri: &root.join("dev/dri"),
                sys: &root.join("sys/class/drm"),
            },
            "",
        )
    }

    #[test]
    fn cuda_headless_resource_uses_fresh_kernel_identity_without_drm_or_sys_dev_char() {
        use std::os::unix::fs::MetadataExt;
        let (root, data) = cuda_headless_fixture();
        assert!(!root.path().join("sys/class/drm").exists());
        assert!(!root.path().join("sys/dev/char").exists());
        let plan = cuda_fixture_plan(root.path(), &data).unwrap();
        assert_eq!(plan.resource.as_deref(), Some("accelerator"));
        assert_eq!(plan.profile, None);
        assert_eq!(plan.pci.as_deref(), Some("0000:09:00.0"));
        assert!(plan
            .contents
            .contains("AddDevice=nvidia.com/gpu=GPU-11111111-2222-3333-4444-555555555555\n"));
        assert!(!plan.contents.contains("/dev/dri"));
        assert!(plan.contents.contains(&format!(
            "GroupAdd={}\n",
            fs::metadata("/dev/null").unwrap().gid()
        )));
        let mut vulkan = data.clone();
        vulkan["llamacpp"]["light_backend"] = Value::String("vulkan".into());
        assert!(cuda_fixture_plan(root.path(), &vulkan)
            .unwrap_err()
            .contains("DRM"));
        let mut unknown = data.clone();
        unknown["gpu"]["resources"]["accelerator"]["pci"] = Value::String("0000:0a:00.0".into());
        assert!(
            cuda_fixture_plan(root.path(), &unknown).is_err(),
            "must not use the other available GPU"
        );
    }

    #[test]
    fn cuda_major_registration_accepts_kernel_core_names_and_rejects_ambiguity() {
        for names in ["nvidia", "nvidia-frontend", "nvidia\n195 nvidia-frontend"] {
            assert_eq!(
                nvidia_core_major(&format!(
                    "Character devices:\n195 {names}\nBlock devices:\n8 sd\n"
                ))
                .unwrap(),
                195
            );
        }
        for input in [
            "",
            "Block devices:\n195 nvidia\n",
            "Character devices:\n195 nvidiactl\n",
            "Character devices:\n0 nvidia\n",
            "Character devices:\ninvalid nvidia\n",
            "Character devices:\n195 nvidia\n196 nvidia-frontend\n",
        ] {
            assert!(nvidia_core_major(input).is_err(), "accepted {input:?}");
        }
    }

    #[test]
    fn cuda_headless_rejects_missing_or_wrong_kernel_device_proofs() {
        use std::os::unix::fs::MetadataExt;
        for fault in 0..13 {
            let (root, data) = cuda_headless_fixture();
            let cfg = light_settings(&data).unwrap();
            let info = root
                .path()
                .join(cfg.cuda_information.strip_prefix("/").unwrap())
                .join("0000:09:00.0/information");
            let before = fs::read_to_string(&info).unwrap();
            let pci = root.path().join("sys/bus/pci/devices/0000:09:00.0");
            let minor = rustix::fs::minor(fs::metadata("/dev/null").unwrap().rdev());
            match fault {
                0 => fs::remove_file(&info).unwrap(),
                1 => fs::write(
                    root.path().join("proc/devices"),
                    "Character devices:\n999 nvidia\n",
                )
                .unwrap(),
                2 => fs::write(
                    root.path().join("proc/devices"),
                    "Character devices:\n195 nvidiactl\n",
                )
                .unwrap(),
                3 => {
                    fs::remove_file(root.path().join(format!("dev/nvidia{minor}"))).unwrap();
                }
                4 => {
                    let node = root.path().join(format!("dev/nvidia{minor}"));
                    fs::remove_file(&node).unwrap();
                    fs::write(&node, "not a character node").unwrap();
                }
                5 => {
                    fs::write(
                        &info,
                        before.replace(
                            &format!("Device Minor: {minor}"),
                            &format!("Device Minor: {}", minor + 1),
                        ),
                    )
                    .unwrap();
                    symlink(
                        "/dev/null",
                        root.path().join(format!("dev/nvidia{}", minor + 1)),
                    )
                    .unwrap();
                }
                6 => fs::write(&info, before.replace("0000:09:00.0", "0000:0a:00.0")).unwrap(),
                7 => fs::write(
                    &info,
                    before.replace("GPU-11111111-2222-3333-4444-555555555555", "invalid-uuid"),
                )
                .unwrap(),
                8 => fs::write(&info, before.replace("GPU UUID:", "Other UUID:")).unwrap(),
                9 => {
                    fs::remove_file(pci.join("driver")).unwrap();
                    fs::create_dir_all(root.path().join("sys/bus/pci/drivers/vfio-pci")).unwrap();
                    symlink(
                        root.path().join("sys/bus/pci/drivers/vfio-pci"),
                        pci.join("driver"),
                    )
                    .unwrap();
                }
                10 => fs::write(pci.join("vendor"), "0x1002").unwrap(),
                11 => fs::write(pci.join("class"), "0x040300").unwrap(),
                _ => fs::write(
                    &info,
                    format!("{before}GPU UUID: GPU-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee\n"),
                )
                .unwrap(),
            }
            assert!(
                cuda_fixture_plan(root.path(), &data).is_err(),
                "accepted CUDA proof fault {fault}"
            );
        }
    }

    #[test]
    fn cuda_uuid_selection_and_readback_reject_stale_identity() {
        let (root, mut data) = cuda_headless_fixture();
        let cfg = light_settings(&data).unwrap();
        let gpu = pci_inventory(root.path()).unwrap().pop().unwrap();
        let identity = read_cuda_identity(root.path(), &cfg, &gpu).unwrap();
        data["gpu"]["cdi"]["nvidia"]["device"] =
            Value::String("nvidia.com/gpu=GPU-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into());
        assert!(cuda_fixture_plan(root.path(), &data)
            .unwrap_err()
            .contains("does not match"));
        let info = root
            .path()
            .join(cfg.cuda_information.strip_prefix("/").unwrap())
            .join("0000:09:00.0/information");
        fs::write(
            &info,
            fs::read_to_string(&info).unwrap().replace(
                "GPU-11111111-2222-3333-4444-555555555555",
                "GPU-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            ),
        )
        .unwrap();
        assert!(validate_cuda_readback(root.path(), &cfg, &gpu, &identity).is_err());
        assert_ne!(
            read_cuda_identity(root.path(), &cfg, &gpu).unwrap(),
            identity
        );
    }

    #[test]
    fn compute_resource_is_independent_of_the_desktop_and_never_substitutes_another_gpu() {
        let root = tempfile::tempdir().unwrap();
        let mut data = with_resource(ssot(), "accelerator", "pci='0012:05:03.0'");
        data.as_table_mut().unwrap().remove("desktop");
        data["llamacpp"]
            .as_table_mut()
            .unwrap()
            .remove("light_gpu_profile");
        let cfg = light_settings(&data).unwrap();
        let selected = Gpu {
            card: "/unused/card7".into(),
            render: None,
            pci: "0012:05:03.0".into(),
            driver: "amdgpu".into(),
            boot_vga: false,
        };
        let other = Gpu {
            pci: "0000:7a:00.0".into(),
            boot_vga: true,
            ..selected.clone()
        };
        let (profile, gpu) = selected_light_gpu(
            root.path(),
            &data,
            &cfg,
            "mios.desktop.gpu=missing",
            &[other.clone(), selected.clone()],
        )
        .unwrap();
        assert_eq!(profile, None);
        assert_eq!(gpu, selected);
        assert!(selected_light_gpu(root.path(), &data, &cfg, "", &[other]).is_err());
        // A selected GPU still cannot activate without fresh validated render metadata.
        assert!(validate_light_render(
            &gpu,
            &["amdgpu".into()],
            LightRenderIdentity {
                path: "/dev/dri/renderD211".into(),
                dri: "/dev/dri".into(),
                character: false,
                device_number: "226:211".into(),
                kernel_number: "226:211".into(),
                pci: gpu.pci.clone(),
                driver: gpu.driver.clone(),
                gid: 0,
            }
        )
        .is_err());
    }

    #[test]
    fn compute_pci_selectors_are_explicit_bounded_and_rooted() {
        let root = tempfile::tempdir().unwrap();
        let mut data = with_resource(ssot(), "compute", "pci='0012:0A:03.2'");
        assert_eq!(
            resource_pci(root.path(), &data, "compute").unwrap(),
            "0012:0a:03.2"
        );
        for selector in [
            "",
            "pci=''",
            "pci=true",
            "pci=[]",
            "pci='01:00.0'",
            "pci='0000:01:ff.0'",
            "pci='0000:01:00.8'",
            "pci='not-a-pci'",
            "pci='0000:01:00.0'\npci_file='/etc/selector'",
            "pci_file='../selector'",
            "pci_file='/etc/../selector'",
        ] {
            data = with_resource(ssot(), "compute", selector);
            assert!(
                resource_pci(root.path(), &data, "compute").is_err(),
                "{selector}"
            );
        }
        for id in ["", "../compute", "COMPUTE", "compute/other"] {
            assert!(resource_pci(root.path(), &data, id).is_err());
        }
        let file = root.path().join("etc/selector");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "0012:05:03.0\n").unwrap();
        data = with_resource(ssot(), "compute", "pci_file='/etc/selector'");
        assert_eq!(
            resource_pci(root.path(), &data, "compute").unwrap(),
            "0012:05:03.0"
        );
        fs::write(&file, "not-a-pci").unwrap();
        assert!(resource_pci(root.path(), &data, "compute").is_err());
        fs::write(&file, "x".repeat(65)).unwrap();
        assert!(resource_pci(root.path(), &data, "compute").is_err());
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("selector"), "0012:05:03.0").unwrap();
        symlink(
            outside.path().join("selector"),
            root.path().join("etc/escaped"),
        )
        .unwrap();
        data = with_resource(ssot(), "compute", "pci_file='/etc/escaped'");
        assert!(resource_pci(root.path(), &data, "compute")
            .unwrap_err()
            .contains("escapes"));
    }

    #[test]
    fn resource_plan_discovers_vfio_without_claiming_activation_and_refreshes_binding() {
        let root = tempfile::tempdir().unwrap();
        let pci = "0012:05:03.0";
        let device = root.path().join("sys/bus/pci/devices").join(pci);
        fs::create_dir_all(&device).unwrap();
        fs::write(device.join("class"), "0x030200\n").unwrap();
        fs::write(device.join("boot_vga"), "0\n").unwrap();
        let vfio = root.path().join("sys/bus/pci/drivers/vfio-pci");
        let host = root.path().join("sys/bus/pci/drivers/amdgpu");
        fs::create_dir_all(&vfio).unwrap();
        fs::create_dir_all(&host).unwrap();
        symlink(&vfio, device.join("driver")).unwrap();
        let data = with_resource(ssot(), "accelerator", &format!("pci='{pci}'"));
        let first = gpu_resource_plan(root.path(), &data, "accelerator").unwrap();
        assert_eq!(first["pci"], pci);
        assert_eq!(first["driver"], "vfio-pci");
        assert_eq!(first["requires_host_rebind"], true);
        assert_eq!(first["activation_validated"], false);
        assert_eq!(first["drm"], Json::Null);
        assert!(resource_gpu(root.path(), &data, "accelerator", &[]).is_err());
        fs::remove_file(device.join("driver")).unwrap();
        symlink(&host, device.join("driver")).unwrap();
        let changed = gpu_resource_plan(root.path(), &data, "accelerator").unwrap();
        assert_eq!(changed["driver"], "amdgpu");
        assert_eq!(changed["requires_host_rebind"], false);
        assert_eq!(changed["activation_validated"], false);
        assert!(resource_gpu(root.path(), &data, "accelerator", &[]).is_err());
        fs::write(device.join("class"), "0x040300\n").unwrap();
        assert!(gpu_resource_plan(root.path(), &data, "accelerator").is_err());
        assert!(gpu_resource_plan(root.path(), &data, "unknown").is_err());
    }

    #[test]
    fn invalid_compute_selection_preserves_the_previous_managed_projection() {
        let root = tempfile::tempdir().unwrap();
        let data = ssot();
        let absent = root.path().join("absent");
        let host = Host {
            dri: &absent,
            sys: &absent,
        };
        let prior = light_backend_plan(root.path(), &data, &host, "").unwrap();
        apply_light_backend(root.path(), &prior).unwrap();
        let before = fs::read(&prior.output).unwrap();
        let mut invalid = with_resource(data, "compute", "pci='0012:05:03.0'");
        invalid["llamacpp"]["light_backend"] = Value::String("vulkan".into());
        assert!(light_backend_plan(root.path(), &invalid, &host, "").is_err());
        assert_eq!(fs::read(&prior.output).unwrap(), before);
        invalid["llamacpp"]["light_gpu_resource"] = Value::Boolean(true);
        assert!(light_settings(&invalid).is_err());
        invalid["llamacpp"]["light_gpu_resource"] = Value::String("unknown".into());
        assert!(light_settings(&invalid).is_err());
        assert_eq!(fs::read(&prior.output).unwrap(), before);
    }

    #[test]
    fn light_profile_never_substitutes_an_available_other_gpu() {
        let fixture = fixture();
        let (dri, sys) = fixture_host(fixture.path());
        let gpus = inventory(&Host {
            dri: &dri,
            sys: &sys,
        });
        let data = ssot();
        let (profile, gpu) = light_gpu(
            &data,
            fixture.path(),
            "auto",
            "mios.desktop.gpu=igpu",
            &gpus,
        )
        .unwrap();
        assert_eq!(profile, "igpu");
        assert_eq!(gpu.driver, "amdgpu");
        let other: Vec<_> = gpus.into_iter().filter(|g| g.driver == "nvidia").collect();
        assert!(light_gpu(&data, fixture.path(), "igpu", "", &other).is_err());
    }

    #[test]
    fn light_reload_failure_restores_prior_output_and_retries() {
        let root = tempfile::tempdir().unwrap();
        let data = ssot();
        let absent = root.path().join("absent");
        let plan = light_backend_plan(
            root.path(),
            &data,
            &Host {
                dri: &absent,
                sys: &absent,
            },
            "",
        )
        .unwrap();
        let result = apply_light_with_reload(root.path(), &plan, &mut || {
            Err("planted reload denial".into())
        });
        assert!(result.is_err());
        assert!(
            !plan.output.exists(),
            "failed reload left an applied-looking file"
        );
        let mut calls = 0;
        assert!(apply_light_with_reload(root.path(), &plan, &mut || {
            calls += 1;
            Ok(())
        })
        .unwrap());
        assert_eq!(calls, 1);
        assert!(!apply_light_with_reload(root.path(), &plan, &mut || {
            calls += 1;
            Ok(())
        })
        .unwrap());
        assert_eq!(calls, 1, "unchanged projection reloaded systemd");
        let before = fs::read_to_string(&plan.output).unwrap();
        let mut changed = plan.clone();
        changed.contents.push_str("# changed\n");
        assert!(apply_light_with_reload(root.path(), &changed, &mut || Err(
            "planted failure".into()
        ))
        .is_err());
        assert_eq!(fs::read_to_string(&plan.output).unwrap(), before);
    }

    #[test]
    fn light_shader_cache_stays_below_the_configured_private_slot_mount() {
        let root = tempfile::tempdir().unwrap();
        let mut data = ssot();
        data["llamacpp"]["slot_dir"] = Value::String("/srv/mios-private/slots".into());
        let absent = root.path().join("absent");
        let plan = light_backend_plan(
            root.path(),
            &data,
            &Host {
                dri: &absent,
                sys: &absent,
            },
            "",
        )
        .unwrap();
        // The [Service] memory bounds follow the [Container] environment.
        assert!(plan
            .contents
            .contains("Environment=XDG_CACHE_HOME=/srv/mios-private/slots/cache\n"));
        assert!(!plan.contents.contains("/var/lib/mios/llamacpp/.cache"));
        data["llamacpp"]["slot_dir"] = Value::String("/".into());
        assert!(light_settings(&data).is_err());
    }

    #[test]
    fn light_refuses_unmanaged_or_unreadable_existing_output() {
        let root = tempfile::tempdir().unwrap();
        let data = ssot();
        let absent = root.path().join("absent");
        let plan = light_backend_plan(
            root.path(),
            &data,
            &Host {
                dri: &absent,
                sys: &absent,
            },
            "",
        )
        .unwrap();
        fs::create_dir_all(plan.output.parent().unwrap()).unwrap();
        fs::write(&plan.output, "# operator-owned\n[Container]\n").unwrap();
        assert!(apply_light_backend(root.path(), &plan).is_err());
        assert_eq!(
            fs::read_to_string(&plan.output).unwrap(),
            "# operator-owned\n[Container]\n"
        );
        fs::write(&plan.output, [0xff]).unwrap();
        assert!(apply_light_backend(root.path(), &plan).is_err());
        assert_eq!(fs::read(&plan.output).unwrap(), [0xff]);
    }

    #[test]
    fn light_output_and_lock_refuse_redirects_and_conflicting_writers() {
        let root = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let data = ssot();
        let absent = root.path().join("absent");
        let plan = light_backend_plan(
            root.path(),
            &data,
            &Host {
                dri: &absent,
                sys: &absent,
            },
            "",
        )
        .unwrap();
        fs::create_dir_all(root.path().join("etc/containers")).unwrap();
        symlink(target.path(), root.path().join("etc/containers/systemd")).unwrap();
        assert!(apply_light_backend(root.path(), &plan).is_err());
        assert!(fs::read_dir(target.path()).unwrap().next().is_none());
        let cfg = light_settings(&data).unwrap();
        let lock = lock_light_backend(root.path(), &cfg.lock).unwrap();
        assert!(lock_light_backend(root.path(), &cfg.lock).is_err());
        drop(lock);
        assert!(lock_light_backend(root.path(), &cfg.lock).is_ok());
    }

    #[test]
    fn light_native_service_is_required_before_start_and_revalidates() {
        let data = ssot();
        let unit = &data["units"]["mios-light-backend.service"];
        assert_eq!(unit["Service"]["Type"].as_str(), Some("oneshot"));
        assert_eq!(unit["Service"]["RemainAfterExit"].as_str(), Some("no"));
        assert!(unit["Service"]["ExecStart"]
            .as_str()
            .unwrap()
            .ends_with("light-backend --apply --reload"));
        let light = &data["containers"]["mios-llm-light"]["Unit"];
        assert_eq!(
            light["Requires"].as_str(),
            Some("mios-light-backend.service")
        );
        assert!(light["After"]
            .as_str()
            .unwrap()
            .contains("mios-light-backend.service"));
    }

    #[test]
    fn inventory_matches_render_nodes_by_pci_and_reads_the_boot_vga() {
        let f = fixture();
        let (dri, sys) = fixture_host(f.path());
        let g = inventory(&Host {
            dri: &dri,
            sys: &sys,
        });
        assert_eq!(g.len(), 2);
        assert_eq!(
            (
                g[0].card.file_name().unwrap(),
                g[0].pci.as_str(),
                g[0].driver.as_str(),
                g[0].boot_vga
            ),
            ("card0".as_ref(), "0000:01:00.0", "nvidia", false)
        );
        assert_eq!(g[0].render, Some(dri.join("renderD129")));
        assert_eq!(
            (g[1].pci.as_str(), g[1].driver.as_str(), g[1].boot_vga),
            ("0000:7a:00.0", "amdgpu", true)
        );
        assert_eq!(g[1].render, Some(dri.join("renderD128")));
        assert_eq!(g[1].dri_prime(), "pci-0000_7a_00_0");
    }

    #[test]
    fn nested_sessions_render_on_the_headless_igpu_in_dgpu_boots_and_software_in_igpu_boots() {
        let f = fixture();
        let (dri, sys) = fixture_host(f.path());
        let gpus = inventory(&Host {
            dri: &dri,
            sys: &sys,
        });
        let mut d = ssot();
        // dGPU boot, vendor default: the NVIDIA parent cannot show iGPU buffers (measured), so "auto" degrades and
        // says why -- the session stays visible on the parent's GPU.
        let c = nested_render(&d, f.path(), "dgpu", &gpus).unwrap();
        assert_eq!((c.rule.as_str(), c.mode), ("igpu", RenderMode::Inherit));
        assert!(
            c.degraded
                .as_deref()
                .unwrap()
                .contains("cross_vendor_present"),
            "{:?}",
            c.degraded
        );
        // With cross-vendor presentation allowed: the iGPU's render node (renderD128), never the dGPU's (renderD129).
        d["desktop"]["nested"]["cross_vendor_present"] = Value::Boolean(true);
        let c = nested_render(&d, f.path(), "dgpu", &gpus).unwrap();
        assert_eq!(
            (c.policy.as_str(), c.rule.as_str(), c.mode),
            ("auto", "igpu", RenderMode::Device)
        );
        assert_eq!(c.gpu.as_ref().unwrap().render, Some(dri.join("renderD128")));
        assert_ne!(c.gpu.as_ref().unwrap().render, Some(dri.join("renderD129")));
        assert_eq!(
            c.env().0,
            vec![
                ("DRI_PRIME", "pci-0000_7a_00_0".to_string()),
                (
                    "__EGL_VENDOR_LIBRARY_FILENAMES",
                    MESA_EGL_VENDOR.to_string()
                )
            ]
        );
        let j = c.to_json();
        assert_eq!(j["node"], json!(dri.join("renderD128")));
        assert_eq!(j["pci"], "0000:7a:00.0");
        assert_eq!(j["mode"], "device");
        // iGPU boot: the vendor rule (see nested_render in the igpu profile).
        let i = nested_render(&d, f.path(), "igpu", &gpus).unwrap();
        let want = d["desktop"]["hyprland"]["hardware_profiles"]["igpu"]["nested_render"]
            .as_str()
            .unwrap();
        assert_eq!(i.rule, want);
        match want {
            "software" => {
                assert_eq!(i.mode, RenderMode::Software);
                assert!(i.gpu.is_none());
                assert!(i
                    .env()
                    .0
                    .iter()
                    .any(|(k, v)| *k == "LIBGL_ALWAYS_SOFTWARE" && v == "1"));
            }
            _ => {
                assert_eq!(i.mode, RenderMode::Device);
                assert_eq!(i.gpu.as_ref().unwrap().pci, "0000:7a:00.0");
            }
        }
    }

    #[test]
    fn negative_inherit_and_missing_gpus() {
        let f = fixture();
        let (dri, sys) = fixture_host(f.path());
        let gpus = inventory(&Host {
            dri: &dri,
            sys: &sys,
        });
        let mut d = ssot();
        // The old behaviour, as an explicit override: no binds, the parent's main device (renderD129 here).
        d["desktop"]["nested"]["render_node"] = Value::String("inherit".into());
        let c = nested_render(&d, f.path(), "dgpu", &gpus).unwrap();
        assert_eq!(c.mode, RenderMode::Inherit);
        assert!(c.gpu.is_none() && c.env().0.is_empty() && c.rdev().is_none());
        // Explicit node and explicit profile.
        d["desktop"]["nested"]["render_node"] =
            Value::String(dri.join("renderD129").to_string_lossy().into());
        assert!(
            nested_render(&d, f.path(), "dgpu", &gpus).is_err(),
            "only /dev/dri/renderD<N> is a valid explicit node"
        );
        d["desktop"]["nested"]["render_node"] = Value::String("dgpu".into());
        let c = nested_render(&d, f.path(), "dgpu", &gpus).unwrap();
        assert!(
            !c.env()
                .0
                .iter()
                .any(|(k, _)| *k == "__EGL_VENDOR_LIBRARY_FILENAMES"),
            "NVIDIA keeps its own EGL vendor"
        );
        assert_eq!(c.gpu.unwrap().render, Some(dri.join("renderD129")));
        for bad in ["/dev/dri/card0", "../renderD128", "gpu0", ""] {
            d["desktop"]["nested"]["render_node"] = Value::String(bad.into());
            assert!(nested_render(&d, f.path(), "dgpu", &gpus).is_err(), "{bad}");
        }
        d["desktop"]["nested"]["render_node"] = Value::Integer(1);
        assert!(nested_render(&d, f.path(), "dgpu", &gpus).is_err());
        // An explicit iGPU override is honoured even across vendors.
        let mut x = ssot();
        x["desktop"]["nested"]["render_node"] = Value::String("igpu".into());
        assert_eq!(
            nested_render(&x, f.path(), "dgpu", &gpus)
                .unwrap()
                .gpu
                .unwrap()
                .pci,
            "0000:7a:00.0"
        );
        x["desktop"]["nested"]["cross_vendor_present"] = Value::String("yes".into());
        assert!(nested_render(&x, f.path(), "dgpu", &gpus).is_err());
        // auto with the iGPU gone (VM-bound): degraded to inherit, recorded; an explicit igpu override is an error.
        let only_dgpu: Vec<Gpu> = gpus
            .iter()
            .filter(|g| g.pci == "0000:01:00.0")
            .cloned()
            .collect();
        let d = ssot();
        let c = nested_render(&d, f.path(), "dgpu", &only_dgpu).unwrap();
        assert_eq!(c.mode, RenderMode::Inherit);
        assert!(c.degraded.as_deref().unwrap().contains("igpu"));
        let mut e = ssot();
        e["desktop"]["nested"]["render_node"] = Value::String("igpu".into());
        assert!(nested_render(&e, f.path(), "dgpu", &only_dgpu).is_err());
        // An invalid profile rule is rejected.
        let mut b = ssot();
        b["desktop"]["hyprland"]["hardware_profiles"]["dgpu"]["nested_render"] =
            Value::String("auto".into());
        assert!(nested_render(&b, f.path(), "dgpu", &gpus).is_err());
    }

    #[test]
    fn handoff_runs_the_fallback_profile_only_while_the_dgpu_is_away() {
        let f = fixture();
        let (dri, sys) = fixture_host(f.path());
        let gpus = inventory(&Host {
            dri: &dri,
            sys: &sys,
        });
        let d = ssot();
        assert_eq!(
            handoff_profile(&d, f.path(), "dgpu", &gpus),
            None,
            "dGPU bound to nvidia: no hand-off"
        );
        let away: Vec<Gpu> = gpus
            .iter()
            .filter(|g| g.driver != "nvidia")
            .cloned()
            .collect();
        assert_eq!(
            handoff_profile(&d, f.path(), "dgpu", &away).as_deref(),
            Some("igpu")
        );
        assert_eq!(
            handoff_profile(&d, f.path(), "igpu", &away),
            None,
            "the iGPU profile has no fallback"
        );
        // Nested sessions during the hand-off: the running profile is igpu, same driver family -> the iGPU node.
        let c = nested_render(&d, f.path(), "igpu", &away).unwrap();
        assert_eq!(
            (c.mode, c.gpu.unwrap().pci.as_str()),
            (RenderMode::Device, "0000:7a:00.0")
        );
        // Negative: an unknown fallback or a missing identity never triggers a hand-off.
        let mut b = ssot();
        b["desktop"]["hyprland"]["hardware_profiles"]["dgpu"]["handoff_fallback"] =
            Value::String("nope".into());
        assert_eq!(handoff_profile(&b, f.path(), "dgpu", &away), None);
        assert_eq!(
            handoff_profile(&d, Path::new("/nonexistent"), "dgpu", &away),
            None
        );
    }

    #[test]
    fn boot_report_reads_fb_order_and_recommends_the_dgpu_console_map() {
        let f = fixture();
        let (dri, sys) = fixture_host(f.path());
        let vt = f.path().join("vt");
        fs::create_dir_all(vt.join("vtcon1")).unwrap();
        fs::write(vt.join("vtcon1/name"), "(M) frame buffer device\n").unwrap();
        fs::write(vt.join("vtcon1/bind"), "1\n").unwrap();
        let log: Vec<String> = [
            "6,500,1000,-;simple-framebuffer simple-framebuffer.0: [drm] fb0: simpledrmdrmfb frame buffer device",
            "6,700,2000,-;fbcon: Deferring console take-over",
            "6,900,3000,-;amdgpu 0000:7a:00.0: [drm] fb0: amdgpudrmfb frame buffer device",
            "6,950,9000,-;nvidia 0000:01:00.0: [drm] fb1: nvidia-drmdrmfb frame buffer device",
            "6,960,9100,-;Console: switching to colour frame buffer device 240x67",
        ]
        .iter()
        .map(|l| record_text(l).to_string())
        .collect();
        assert_eq!(fbcon_map("quiet fbcon=map:10"), Some("10".into()));
        assert_eq!(fbcon_map("fbcon=nodefer,map:01 x"), Some("01".into()));
        let r = boot_display_report(
            &Host {
                dri: &dri,
                sys: &sys,
            },
            &vt,
            "quiet mios.desktop.gpu=dgpu fbcon=map:10",
            &log,
            Some("dgpu"),
            Some("0000:01:00.0"),
        );
        assert_eq!(
            r["framebuffers"],
            json!([{"fb":0,"name":"amdgpudrmfb","driver":"amdgpu","pci":"0000:7a:00.0"},{"fb":1,"name":"nvidia-drmdrmfb","driver":"nvidia","pci":"0000:01:00.0"}])
        );
        assert_eq!(r["verdict"]["tty1_fb"], 1);
        assert_eq!(r["verdict"]["profile_fb"], 1);
        assert_eq!(r["verdict"]["tty1_on_profile_gpu"], true);
        assert_eq!(r["verdict"]["recommended_fbcon"], "fbcon=map:10");
        assert_eq!(r["vtconsoles"][0]["name"], "(M) frame buffer device");
        assert_eq!(r["connectors"].as_array().unwrap().len(), 2);
        // Negative control: today's command line (no fbcon=) leaves tty1 on the boot-VGA iGPU.
        let r = boot_display_report(
            &Host {
                dri: &dri,
                sys: &sys,
            },
            &vt,
            "quiet mios.desktop.gpu=dgpu",
            &log,
            Some("dgpu"),
            Some("0000:01:00.0"),
        );
        assert_eq!(r["verdict"]["tty1_fb"], 0);
        assert_eq!(r["verdict"]["tty1_on_profile_gpu"], false);
        // The map names an fb that never registered (nvidia fbdev off): consoles stay on the first fb.
        let only_amd: Vec<String> = log
            .iter()
            .filter(|l| !l.contains("nvidia"))
            .cloned()
            .collect();
        let r = boot_display_report(
            &Host {
                dri: &dri,
                sys: &sys,
            },
            &vt,
            "fbcon=map:10",
            &only_amd,
            Some("dgpu"),
            Some("0000:01:00.0"),
        );
        assert_eq!(r["verdict"]["tty1_fb"], 0);
        assert_eq!(r["verdict"]["tty1_on_profile_gpu"], Json::Null);
        // Empty log: a note, no verdict.
        let r = boot_display_report(
            &Host {
                dri: &dri,
                sys: &sys,
            },
            &vt,
            "",
            &[],
            None,
            None,
        );
        assert!(r["verdict"]["note"]
            .as_str()
            .unwrap()
            .contains("unreadable"));
    }

    #[test]
    fn kmsg_reader_accepts_saved_logs_and_missing_files() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("kmsg");
        fs::write(&p, "6,1,2,-;amdgpu 0000:7a:00.0: [drm] fb0: amdgpudrmfb frame buffer device\n SUBSYSTEM=drm\nplain dmesg line\n").unwrap();
        assert_eq!(
            kmsg(&p),
            vec![
                "amdgpu 0000:7a:00.0: [drm] fb0: amdgpudrmfb frame buffer device".to_string(),
                "plain dmesg line".to_string()
            ]
        );
        assert!(kmsg(&d.path().join("missing")).is_empty());
    }
}
