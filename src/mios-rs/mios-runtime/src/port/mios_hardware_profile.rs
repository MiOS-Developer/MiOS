// AI-hint: Classifies the host into a hardware tier, derives its inference, mesh and desktop profile, and verifies live guest graphics.
// AI-related: usr/libexec/mios/mios-hardware-profile, automation/20-hardware.sh, tests/test-hardware-target-profiling.sh, tests/test-gpu-display-routing.py
use crate::support::{quiet_pipe, run, Json};
use std::{
    fs, io,
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::Path,
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-hardware-profile", main)];

struct Tier {
    name: &'static str,
    /// The part of memory inference may use, then its lower and upper bound in MB.
    memory: (f64, i64, i64),
    backend: &'static str,
    shell: &'static str,
    mesh_role: &'static str,
    power: &'static str,
    keepalive_sec: i64,
}

// A smartphone's pool never exceeds 3 GB, or the system kills it for memory.
#[rustfmt::skip]
static TIERS: [Tier; 5] = [
    Tier { name: "prosumer-server", memory: (0.85, 16384, i64::MAX), backend: "vllm",
        shell: "headless", mesh_role: "wan-gateway", power: "performance", keepalive_sec: 25 },
    Tier { name: "consumer-pc", memory: (0.50, 8192, 32768), backend: "llama-swap",
        shell: "quickshell-wayland", mesh_role: "mesh-member", power: "performance", keepalive_sec: 25 },
    Tier { name: "laptop", memory: (0.40, 4096, 16384), backend: "llama-swap",
        shell: "quickshell-wayland", mesh_role: "mesh-member", power: "battery-saver", keepalive_sec: 60 },
    Tier { name: "nas", memory: (0.25, 2048, 8192), backend: "llama-swap-cpu",
        shell: "headless", mesh_role: "mesh-member", power: "balanced", keepalive_sec: 25 },
    Tier { name: "smartphone", memory: (0.40, 1024, 3072), backend: "mobile-npu",
        shell: "mobile-pwa", mesh_role: "edge-client", power: "battery-saver", keepalive_sec: 120 },
];

/// The tier called `name`, or the valid names joined by `separator`.
fn tier_named(name: &str, separator: &str) -> Result<&'static Tier, String> {
    let found = TIERS.iter().find(|tier| tier.name == name);
    found.ok_or_else(|| TIERS.each_ref().map(|tier| tier.name).join(separator))
}

const USAGE: &str = "\
usage: mios-hardware-profile [-h] [--tier] [--json] [--env]
                             [--emulate {prosumer-server,consumer-pc,laptop,nas,smartphone}]
                             [--apply] [--enroll-test] [--root ROOT]
                             [--graphics] [--require-accelerated]
                             [--require-gfxstream]
";
const HELP: &str = "
MiOS Hardware Target Matrix Classifier & Dynamic Inference Profiler

options:
  -h, --help            show this help message and exit
  --tier                Print only classified tier name
  --json                Output full profile as JSON
  --env                 Output shell environment exports
  --emulate {prosumer-server,consumer-pc,laptop,nas,smartphone}
                        Emulate a specific hardware tier for profiling and
                        test verification
  --apply               Write profile to /etc/mios and /var/run/mios
  --enroll-test         Execute automated mesh enrollment latency benchmark
  --root ROOT           Optional root directory prefix for --apply output
  --graphics            Read DRM capabilities and the local GLX renderer as
                        JSON
  --require-accelerated
                        With --graphics, fail if the active GLX renderer is
                        software or unknown
  --require-gfxstream   With --graphics, require a negotiated AVF gfxstream
                        Vulkan GPU
";
const ICD_DIR: &str = "/usr/share/vulkan/icd.d";

// UAPI drm/virtgpu_drm.h and linux/virtio_gpu.h. A capset ID is a bit index.
const VIRTGPU_PARAMS: [(&str, u64); 5] = [
    ("features_3d", 1),
    ("resource_blob", 3),
    ("host_visible", 4),
    ("context_init", 6),
    ("capset_mask", 7),
];
const VIRTGPU_CAPSETS: [(u32, &str); 6] = [
    (1, "virgl"),
    (2, "virgl2"),
    (3, "gfxstream-vulkan"),
    (4, "venus"),
    (5, "cross-domain"),
    (6, "drm"),
];
// _IOWR('d', DRM_COMMAND_BASE + 3, struct drm_virtgpu_getparam) in the asm-generic ioctl encoding.
const VIRTGPU_GETPARAM: u32 = 0xc010_6443;

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

/// The trimmed text of `path` without its undecodable bytes; empty when it cannot be read.
fn read_file(path: impl AsRef<Path>) -> String {
    let bytes = fs::read(path).unwrap_or_default();
    let text: String = bytes.utf8_chunks().map(|chunk| chunk.valid()).collect();
    text.trim().to_owned()
}

/// The visible names in `dir`, sorted; none when it cannot be read.
fn names(dir: impl AsRef<Path>) -> Vec<String> {
    let mut found: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .collect();
    found.sort_unstable();
    found
}

fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

fn machine() -> String {
    // SAFETY: utsname is plain character arrays, and uname leaves them NUL-terminated.
    unsafe {
        let mut info: libc::utsname = std::mem::zeroed();
        libc::uname(&mut info);
        std::ffi::CStr::from_ptr(info.machine.as_ptr())
            .to_string_lossy()
            .into_owned()
    }
}

struct Host {
    arch: String,
    cores: i64,
    memory_mb: i64,
    gpu: &'static str,
    numa_nodes: i64,
    chassis: u32,
    product: String,
    battery: bool,
    disks: usize,
    mobile_os: bool,
}

fn detect() -> Host {
    // SAFETY: sysconf has no memory preconditions.
    let cores = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1) as i64;
    let memory_mb = read_file("/proc/meminfo")
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))
        .and_then(|rest| rest.split_whitespace().next()?.parse::<i64>().ok())
        .filter(|kb| *kb > 0)
        .map_or(4096, |kb| kb / 1024);
    let vendors: Vec<String> = names("/sys/class/drm")
        .iter()
        .filter(|name| name.len() == 5 && numbered(name, "card"))
        .map(|card| read_file(format!("/sys/class/drm/{card}/device/vendor")).to_lowercase())
        .collect();
    let has = |id: &str| vendors.iter().any(|vendor| vendor.contains(id));
    let gpu = if has("0x10de") || exists("/proc/driver/nvidia/version") || exists("/dev/nvidia0") {
        "nvidia-cdi"
    } else if has("0x1002") {
        "rocm"
    } else if has("0x8086") {
        "intel-compute"
    } else if exists("/dev/kgsl-3d0") || exists("/dev/mali0") {
        "mobile-npu"
    } else {
        "none"
    };
    let numa_nodes = names("/sys/devices/system/node")
        .iter()
        .filter(|name| numbered(name, "node"))
        .count()
        .max(1) as i64;
    let product = read_file("/sys/class/dmi/id/product_name").to_lowercase();
    Host {
        arch: machine(),
        cores,
        memory_mb,
        gpu,
        numa_nodes,
        chassis: read_file("/sys/class/dmi/id/chassis_type")
            .parse()
            .unwrap_or(0),
        battery: names("/sys/class/power_supply")
            .iter()
            .any(|name| name.starts_with("BAT")),
        disks: names("/sys/block")
            .iter()
            .filter(|name| !["loop", "ram", "zram"].iter().any(|p| name.starts_with(p)))
            .count(),
        mobile_os: exists("/system/build.prop")
            || product.contains("android")
            || exists("/dev/binder"),
        product,
    }
}

fn classify(host: &Host) -> &'static str {
    let server_names = ["server", "poweredge", "proliant", "blade", "supermicro"];
    let handheld = matches!(host.arch.as_str(), "aarch64" | "armv7l")
        && host.battery
        && host.memory_mb <= 8192;
    if host.mobile_os || handheld {
        "smartphone"
    } else if host.numa_nodes > 1
        || (host.memory_mb >= 65536 && host.cores >= 16)
        || matches!(host.chassis, 17 | 23 | 28 | 29)
        || server_names.iter().any(|name| host.product.contains(name))
    {
        "prosumer-server"
    } else if host.disks >= 4 && host.gpu == "none" && !host.battery {
        "nas"
    } else if host.battery || matches!(host.chassis, 8..=11 | 14 | 30..=32) {
        "laptop"
    } else {
        "consumer-pc"
    }
}

impl Tier {
    fn memory_limit_mb(&self, total: i64) -> i64 {
        let (part, low, high) = self.memory;
        ((total as f64 * part) as i64).clamp(low, high)
    }

    fn frameless(&self) -> bool {
        self.name == "smartphone"
    }

    fn json(&self, host: &Host) -> String {
        let gpu = dict([
            ("present", Json::Bool(host.gpu != "none")),
            ("kind", text(host.gpu)),
            ("numa_nodes", Json::Int(host.numa_nodes)),
        ]);
        let display = dict([
            ("desktop_shell", text(self.shell)),
            ("frameless", Json::Bool(self.frameless())),
        ]);
        dict([
            ("tier", text(self.name)),
            ("arch", text(&host.arch)),
            ("cores", Json::Int(host.cores)),
            ("memory_total_mb", Json::Int(host.memory_mb)),
            (
                "inference_memory_limit_mb",
                Json::Int(self.memory_limit_mb(host.memory_mb)),
            ),
            ("inference_backend", text(self.backend)),
            ("power_profile", text(self.power)),
            ("mesh_role", text(self.mesh_role)),
            ("wireguard_keepalive_sec", Json::Int(self.keepalive_sec)),
            ("gpu", gpu),
            ("display", display),
        ])
        .pretty(2, false, true)
    }

    fn env(&self, memory_mb: i64) -> String {
        format!(
            "export MIOS_HARDWARE_TIER='{}'\n\
             export MIOS_INFERENCE_MEM_LIMIT_MB='{}'\n\
             export MIOS_INFERENCE_BACKEND='{}'\n\
             export MIOS_POWER_PROFILE='{}'\n\
             export MIOS_MESH_ROLE='{}'\n\
             export MIOS_DESKTOP_SHELL='{}'\n\
             export MIOS_FRAMELESS_UI='{}'\n\
             export MIOS_WG_KEEPALIVE_SEC='{}'\n",
            self.name,
            self.memory_limit_mb(memory_mb),
            self.backend,
            self.power,
            self.mesh_role,
            self.shell,
            self.frameless(),
            self.keepalive_sec
        )
    }

    /// Write both files under `root` and return the line that reports them.
    fn apply(&self, host: &Host, root: &Path) -> io::Result<String> {
        let (etc, state) = (root.join("etc/mios"), root.join("var/run/mios"));
        fs::create_dir_all(&etc)?;
        fs::create_dir_all(&state)?;
        let (env, json) = (
            etc.join("hardware-profile.env"),
            state.join("hardware-profile.json"),
        );
        fs::write(&env, self.env(host.memory_mb))?;
        fs::write(&json, self.json(host))?;
        Ok(format!(
            "[hardware-profile] Applied profile for tier '{}' to {} and {}",
            self.name,
            env.display(),
            json.display()
        ))
    }
}

fn capsets(mask: u64) -> Json {
    Json::List(
        VIRTGPU_CAPSETS
            .iter()
            .filter(|(bit, _)| mask & (1 << bit) != 0)
            .map(|(_, name)| text(*name))
            .collect(),
    )
}

/// Query only VIRTGPU_GETPARAM on an already verified VirtIO render node.
fn virtgpu_params(node: &fs::File) -> io::Result<Json> {
    if !matches!(machine().as_str(), "aarch64" | "x86_64") {
        return Err(io::Error::other("unsupported DRM ioctl ABI"));
    }
    let (mut rows, mut errors, mut names) = (Vec::new(), Vec::new(), Json::Null);
    let mut first_error = 0;
    for (key, number) in VIRTGPU_PARAMS {
        let mut value = 0u64;
        // struct drm_virtgpu_getparam: the parameter number, then a pointer to its result.
        let mut request = [number, &mut value as *mut u64 as u64];
        // SAFETY: the descriptor is open, and the kernel writes one u64 at most through the live pointer.
        let status = unsafe {
            libc::ioctl(
                node.as_raw_fd(),
                VIRTGPU_GETPARAM as _,
                request.as_mut_ptr(),
            )
        };
        // Older kernels may not know some parameters. Unknown must stay distinct from zero.
        let found = if status < 0 {
            if errors.is_empty() {
                first_error = rows.len() + 1;
            }
            errors.push((key.to_owned(), text(io::Error::last_os_error().to_string())));
            Json::Null
        } else {
            // SAFETY: `value` is live; the kernel may have changed it behind the compiler's back.
            let value = unsafe { std::ptr::read_volatile(&value) };
            if key == "capset_mask" {
                names = capsets(value);
            }
            Json::Int(value as i64)
        };
        rows.push((key.to_owned(), found));
    }
    if !errors.is_empty() {
        rows.insert(first_error, ("errors".into(), Json::Dict(errors)));
    }
    rows.push(("capsets".into(), names));
    Ok(Json::Dict(rows))
}

/// The name of the driver a sysfs `driver` link points at, even when the target is gone.
fn driver_name(link: &Path) -> Option<String> {
    let target = fs::read_link(link).ok()?;
    let target = fs::canonicalize(link).unwrap_or(target);
    Some(target.file_name()?.to_string_lossy().into_owned())
}

fn query_node(node: &str, sysfs: &Path) -> io::Result<Json> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(node)?;
    let info = file.metadata()?;
    let id = format!("{}:{}", libc::major(info.rdev()), libc::minor(info.rdev()));
    if !info.file_type().is_char_device() || id != read_file(sysfs.join("dev")) {
        return Err(io::Error::other("DRM node does not match sysfs"));
    }
    virtgpu_params(&file)
}

/// Distinguish a VirtIO GPU from other devices using the virtio-pci transport.
fn render_nodes(sysfs: &Path) -> Json {
    let found = names(sysfs).into_iter().filter(|n| numbered(n, "renderD"));
    let rows = found.map(|name| {
        let path = sysfs.join(&name);
        let device = path.join("device");
        let driver = driver_name(&device.join("driver"));
        // On AVF the DRM node's parent is the PCI function. The GPU driver binds its virtioN child.
        let virtio = driver.as_deref() == Some("virtio_gpu")
            || names(&device).iter().any(|child| {
                child
                    .strip_prefix("virtio")
                    .is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()))
                    && driver_name(&device.join(child).join("driver")).as_deref()
                        == Some("virtio_gpu")
            });
        let driver = if virtio {
            Some("virtio_gpu".into())
        } else {
            driver
        };
        let node = format!("/dev/dri/{name}");
        let mut row = vec![
            ("node".to_owned(), text(&node)),
            ("driver".to_owned(), driver.map_or(Json::Null, Json::Str)),
        ];
        if virtio {
            row.push(match query_node(&node, &path) {
                Ok(params) => ("virtio".into(), params),
                Err(error) => ("error".into(), text(format!("{node}: {error}"))),
            });
        }
        Json::Dict(row)
    });
    Json::List(rows.collect())
}

fn software_renderer(name: &str) -> bool {
    let name = name.to_lowercase();
    [
        "llvmpipe",
        "lavapipe",
        "softpipe",
        "swrast",
        "swiftshader",
        "software rasterizer",
    ]
    .iter()
    .any(|known| name.contains(known))
}

fn fields(output: &str, separator: char) -> impl Iterator<Item = (&str, &str)> {
    output
        .lines()
        .filter_map(move |line| line.split_once(separator))
        .map(|(key, value)| (key.trim(), value.trim()))
}

/// The renderer and whether it is accelerated: a direct GLX client can still use Mesa's software renderer.
fn glx_renderer(output: &str) -> (Json, Json) {
    let name = fields(output, ':')
        .find(|field| field.0 == "OpenGL renderer string")
        .map_or("", |field| field.1);
    let flag = fields(output, ':')
        .filter(|field| field.0.eq_ignore_ascii_case("Accelerated"))
        .find_map(|field| match field.1.to_ascii_lowercase().as_str() {
            "yes" => Some(true),
            "no" => Some(false),
            _ => None,
        });
    let accelerated = match flag {
        _ if software_renderer(name) => Json::Bool(false),
        Some(false) => Json::Bool(false),
        Some(true) if !name.is_empty() => Json::Bool(true),
        _ => Json::Null,
    };
    let name = if name.is_empty() {
        Json::Null
    } else {
        text(name)
    };
    (name, accelerated)
}

/// The output of `program` run through env(1) with `settings`; every failure, a non-zero exit included, is an error.
fn probe(settings: &[&str], program: &str, option: &str, seconds: u64) -> io::Result<String> {
    // env(1) reports a missing program only as status 127, which a broken one can return too.
    fs::metadata(program)?;
    let argv = [&["/usr/bin/env"], settings, &[program, option]].concat();
    let done = run(&argv, Some(b""), Some(Duration::from_secs(seconds)))?;
    if done.timed_out {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("timed out after {seconds} seconds"),
        ));
    }
    if done.code != 0 {
        return Err(io::Error::other(format!("exit status {}", done.code)));
    }
    Ok(String::from_utf8_lossy(&done.stdout).into_owned())
}

/// `[unix]:DISPLAY[.SCREEN]`: anything else could name another host.
fn local_display(display: &str) -> bool {
    let rest = display.strip_prefix("unix").unwrap_or(display);
    match rest.split_once('.') {
        Some((head, screen)) => numbered(head, ":") && numbered(screen, ""),
        None => numbered(rest, ":"),
    }
}

/// Separate driver files, negotiated GPU features and the local display's GLX renderer.
fn graphics_report() -> Json {
    let output = if local_display(&std::env::var("DISPLAY").unwrap_or_default()) {
        let program = "/usr/bin/glxinfo";
        let settings = ["LC_ALL=C", "MESA_SHADER_CACHE_DISABLE=true"];
        probe(&settings, program, "-B", 5).map_err(|error| format!("{program}: {error}"))
    } else {
        Err("no local X11 or Xwayland display selected".into())
    };
    let (renderer, accelerated) = glx_renderer(output.as_deref().unwrap_or_default());
    let mut glx = vec![
        ("renderer".to_owned(), renderer),
        ("accelerated".to_owned(), accelerated),
    ];
    if let Err(error) = output {
        glx.push(("error".into(), Json::Str(error)));
    }
    let manifests = |wanted: fn(&str) -> bool| {
        let found = names(ICD_DIR).into_iter();
        let found = found.filter(|name| name.ends_with(".json") && wanted(name));
        Json::List(found.map(|n| text(format!("{ICD_DIR}/{n}"))).collect())
    };
    let marked = read_file("/proc/cmdline")
        .split_whitespace()
        .any(|word| word == "gfxstream_enabled");
    dict([
        ("render_nodes", render_nodes(Path::new("/sys/class/drm"))),
        ("gfxstream_enabled", Json::Bool(marked)),
        ("gfxstream_icd", manifests(|n| n.contains("gfxstream"))),
        ("virtio_icd", manifests(|n| n.starts_with("virtio"))),
        ("glx", Json::Dict(glx)),
    ])
}

fn items(value: Option<&Json>) -> &[Json] {
    match value {
        Some(Json::List(rows)) => rows,
        _ => &[],
    }
}

/// The name and type of the first device after a `GPU<n>:` line that is neither a CPU nor a software renderer.
fn vulkan_device(summary: &str) -> Option<(&str, &str)> {
    summary.split("\nGPU").skip(1).find_map(|block| {
        let (header, block) = block.split_once('\n')?;
        numbered(header.trim_end().strip_suffix(':')?, "").then_some(())?;
        let field = |key| {
            fields(block, '=')
                .filter(|field| field.0 == key)
                .last()
                .map_or("", |field| field.1)
        };
        let (kind, name) = (field("deviceType"), field("deviceName"));
        let hardware = matches!(
            kind,
            "PHYSICAL_DEVICE_TYPE_DISCRETE_GPU"
                | "PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU"
                | "PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU"
        );
        let software = software_renderer(name) || software_renderer(field("driverName"));
        (hardware && !name.is_empty() && !software).then_some((name, kind))
    })
}

/// Verify the AVF Vulkan path independently of GLX, without changing a running session.
fn verify_gfxstream(report: &Json, elevated: bool) -> Result<Json, &'static str> {
    if report.get("gfxstream_enabled") != Some(&Json::Bool(true)) {
        return Err("guest_boot_marker_absent");
    }
    let negotiated = items(report.get("render_nodes")).iter().any(|node| {
        let names = node.get("virtio").and_then(|params| params.get("capsets"));
        items(names).contains(&text("gfxstream-vulkan"))
    });
    if !negotiated {
        return Err("gfxstream_capset_unconfirmed");
    }
    let root = format!("{ICD_DIR}/gfxstream_vk_icd");
    let icd = [format!("{root}.{}.json", machine()), format!("{root}.json")]
        .into_iter()
        .find(|path| items(report.get("gfxstream_icd")).contains(&text(path)))
        .ok_or("guest_icd_missing")?;
    // The Vulkan loader ignores driver selection in elevated processes. Never let an unrelated ICD qualify.
    if elevated {
        return Err("run_as_session_user");
    }
    let driver = format!("VK_DRIVER_FILES={icd}");
    let runtime = std::env::var("XDG_RUNTIME_DIR").map(|dir| format!("XDG_RUNTIME_DIR={dir}"));
    let mut settings = vec!["-i", &driver, "LC_ALL=C", "MESA_SHADER_CACHE_DISABLE=true"];
    settings.extend(runtime.as_deref());
    let summary =
        probe(&settings, "/usr/bin/vulkaninfo", "--summary", 10).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => "vulkaninfo_missing",
            io::ErrorKind::TimedOut => "vulkan_probe_timed_out",
            _ => "vulkan_enumeration_failed",
        })?;
    let summary = format!("\n{summary}");
    let (name, kind) = vulkan_device(&summary).ok_or("no_non_cpu_vulkan_device")?;
    Ok(dict([
        ("verified", Json::Bool(true)),
        ("icd", text(&icd)),
        ("device", text(name)),
        ("device_type", text(kind)),
    ]))
}

#[derive(Default)]
struct Options {
    flags: Vec<&'static str>,
    emulate: Option<&'static Tier>,
    root: String,
}

impl Options {
    fn has(&self, flag: &str) -> bool {
        self.flags.contains(&flag)
    }
}

#[rustfmt::skip]
const OPTIONS: [&str; 11] = [
    "--help", "--tier", "--json", "--env", "--emulate", "--apply", "--enroll-test", "--root",
    "--graphics", "--require-accelerated", "--require-gfxstream",
];

/// Python's argparse rules: `--name value`, `--name=value` and unique prefixes.
fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut unknown = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            unknown.push(arg.as_str());
            unknown.extend(args.map(String::as_str));
            break;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        let name = if name == "-h" { "--help" } else { name };
        let near: Vec<&str> = match OPTIONS.into_iter().find(|option| *option == name) {
            Some(option) => vec![option],
            None => OPTIONS
                .into_iter()
                .filter(|option| option.starts_with(name))
                .collect(),
        };
        if !name.starts_with("--") || near.is_empty() {
            unknown.push(arg.as_str());
            continue;
        }
        let [option] = near[..] else {
            let near = near.join(", ");
            return Err(format!("ambiguous option: {arg} could match {near}"));
        };
        if matches!(option, "--emulate" | "--root") {
            let value = inline
                .or_else(|| {
                    args.next()
                        .map(String::as_str)
                        .filter(|v| !v.starts_with('-'))
                })
                .ok_or_else(|| format!("argument {option}: expected one argument"))?;
            if option == "--root" {
                o.root = value.to_owned();
            } else {
                o.emulate = Some(tier_named(value, "', '").map_err(|tiers| {
                    format!("argument --emulate: invalid choice: '{value}' (choose from '{tiers}')")
                })?);
            }
            continue;
        }
        if let Some(value) = inline {
            return Err(format!(
                "argument {option}: ignored explicit argument '{value}'"
            ));
        }
        o.flags.push(option);
        if option == "--help" {
            return Ok(o);
        }
    }
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    let graphics = o.has("--graphics");
    if (o.has("--require-accelerated") || o.has("--require-gfxstream")) && !graphics {
        return Err("graphics verification needs --graphics".into());
    }
    let profile = ["--apply", "--enroll-test", "--env", "--tier"]
        .iter()
        .any(|flag| o.has(flag));
    if graphics && (profile || o.emulate.is_some() || !o.root.is_empty()) {
        return Err(
            "--graphics only checks the live guest and cannot apply or emulate profiles".into(),
        );
    }
    Ok(o)
}

fn graphics(o: &Options) -> i32 {
    let mut report = graphics_report();
    let accelerated = report.get("glx").and_then(|glx| glx.get("accelerated"));
    let mut passed = !o.has("--require-accelerated") || accelerated == Some(&Json::Bool(true));
    if o.has("--require-gfxstream") {
        // SAFETY: these calls only read the process credentials.
        let elevated = unsafe {
            libc::geteuid() == 0
                || libc::getuid() != libc::geteuid()
                || libc::getgid() != libc::getegid()
        };
        let verdict = verify_gfxstream(&report, elevated);
        passed &= verdict.is_ok();
        let verdict = verdict.unwrap_or_else(|reason| {
            dict([("verified", Json::Bool(false)), ("reason", text(reason))])
        });
        if let Json::Dict(rows) = &mut report {
            rows.push(("gfxstream".into(), verdict));
        }
    }
    println!("{}", report.pretty(2, false, true));
    i32::from(!passed)
}

/// Time the profile's enrollment key; no network is touched.
fn enroll(tier: &Tier) -> i32 {
    let start = Instant::now();
    std::hint::black_box(format!(
        "{}-{}-{}",
        tier.name, tier.mesh_role, tier.keepalive_sec
    ));
    let latency = start.elapsed().as_secs_f64() * 1000.0;
    let passed = latency < 200.0;
    let result = dict([
        ("tier", text(tier.name)),
        (
            "enrollment_latency_ms",
            Json::Float((latency * 1000.0).round() / 1000.0),
        ),
        ("latency_floor_ms", Json::Float(200.0)),
        ("passed", Json::Bool(passed)),
    ]);
    println!("{}", result.pretty(2, false, true));
    if passed {
        0
    } else {
        2
    }
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let o = match parse(args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{USAGE}mios-hardware-profile: error: {error}");
            return 2;
        }
    };
    if o.has("--help") {
        print!("{USAGE}{HELP}");
        return 0;
    }
    if o.has("--graphics") {
        return graphics(&o);
    }
    let host = detect();
    let forced = std::env::var_os("MIOS_HARDWARE_TIER_OVERRIDE").unwrap_or_default();
    let forced = forced.to_string_lossy();
    let named = if forced.is_empty() {
        classify(&host)
    } else {
        forced.as_ref()
    };
    let tier = match o.emulate.map_or_else(|| tier_named(named, ", "), Ok) {
        Ok(tier) => tier,
        Err(tiers) => {
            eprintln!("Error: Invalid emulation tier '{named}'. Must be one of: {tiers}");
            return 1;
        }
    };
    if o.has("--enroll-test") {
        return enroll(tier);
    }
    if o.has("--apply") {
        // Kept as bytes: a root that is not UTF-8 must never fall back to the live system.
        let root = [
            o.root.into(),
            std::env::var_os("MIOS_ROOT").unwrap_or_default(),
        ]
        .into_iter()
        .find(|root| !root.is_empty())
        .unwrap_or_else(|| "/".into());
        let root = Path::new(&root);
        return match tier.apply(&host, root) {
            Ok(line) => {
                println!("{line}");
                0
            }
            Err(error) => {
                eprintln!(
                    "mios-hardware-profile: cannot write the profile under {}: {error}",
                    root.display()
                );
                1
            }
        };
    }
    if o.has("--tier") {
        println!("{}", tier.name);
    } else if o.has("--env") {
        print!("{}", tier.env(host.memory_mb));
    } else {
        println!("{}", tier.json(&host));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn host() -> Host {
        Host {
            arch: "x86_64".into(),
            cores: 4,
            memory_mb: 16087,
            gpu: "none",
            numa_nodes: 1,
            chassis: 0,
            product: String::new(),
            battery: false,
            disks: 1,
            mobile_os: false,
        }
    }

    #[test]
    fn applied_files_match_the_captured_profile() {
        let root = tempfile::tempdir().unwrap();
        let profile = tier_named("nas", "").ok().unwrap();
        let line = profile.apply(&host(), root.path()).unwrap();
        assert!(line.starts_with("[hardware-profile] Applied profile for tier 'nas' to "));
        assert_eq!(
            fs::read_to_string(root.path().join("etc/mios/hardware-profile.env")).unwrap(),
            "export MIOS_HARDWARE_TIER='nas'\nexport MIOS_INFERENCE_MEM_LIMIT_MB='4021'\n\
             export MIOS_INFERENCE_BACKEND='llama-swap-cpu'\nexport MIOS_POWER_PROFILE='balanced'\n\
             export MIOS_MESH_ROLE='mesh-member'\nexport MIOS_DESKTOP_SHELL='headless'\n\
             export MIOS_FRAMELESS_UI='false'\nexport MIOS_WG_KEEPALIVE_SEC='25'\n"
        );
        assert_eq!(
            fs::read_to_string(root.path().join("var/run/mios/hardware-profile.json")).unwrap(),
            r#"{
  "tier": "nas",
  "arch": "x86_64",
  "cores": 4,
  "memory_total_mb": 16087,
  "inference_memory_limit_mb": 4021,
  "inference_backend": "llama-swap-cpu",
  "power_profile": "balanced",
  "mesh_role": "mesh-member",
  "wireguard_keepalive_sec": 25,
  "gpu": {
    "present": false,
    "kind": "none",
    "numa_nodes": 1
  },
  "display": {
    "desktop_shell": "headless",
    "frameless": false
  }
}"#
        );
        let blocked = root.path().join("file");
        fs::write(&blocked, b" and\xffroid\n").unwrap();
        assert_eq!(read_file(&blocked), "android");
        assert!(profile.apply(&host(), &blocked).is_err());
    }

    #[test]
    fn hosts_fall_into_their_tiers() {
        assert_eq!(classify(&host()), "consumer-pc");
        assert_eq!(classify(&Host { disks: 4, ..host() }), "nas");
        let gpu = "rocm";
        assert_eq!(
            classify(&Host {
                disks: 4,
                gpu,
                ..host()
            }),
            "consumer-pc"
        );
        assert_eq!(
            classify(&Host {
                chassis: 10,
                ..host()
            }),
            "laptop"
        );
        assert_eq!(
            classify(&Host {
                chassis: 23,
                battery: true,
                ..host()
            }),
            "prosumer-server"
        );
        let phone = |memory_mb| Host {
            arch: "aarch64".into(),
            battery: true,
            memory_mb,
            ..host()
        };
        assert_eq!(classify(&phone(8192)), "smartphone");
        assert_eq!(classify(&phone(8193)), "laptop");
        assert_eq!(TIERS[4].memory_limit_mb(1 << 20), 3072);
    }

    #[test]
    fn a_virtio_child_marks_the_node_and_an_unopenable_one_reports_why() {
        let root = tempfile::tempdir().unwrap();
        let sysfs = root.path();
        let child = sysfs.join("renderD987654/device/virtio0");
        fs::create_dir_all(&child).unwrap();
        fs::create_dir_all(sysfs.join("renderD987654-connector")).unwrap();
        fs::create_dir_all(sysfs.join("renderD987655/device")).unwrap();
        symlink(
            "/x/drivers/virtio-pci",
            sysfs.join("renderD987654/device/driver"),
        )
        .unwrap();
        symlink("/x/drivers/virtio_gpu", child.join("driver")).unwrap();
        symlink(
            "/x/drivers/amdgpu",
            sysfs.join("renderD987655/device/driver"),
        )
        .unwrap();
        let report = render_nodes(sysfs);
        let [first, second] = items(Some(&report)) else {
            panic!("{report:?}")
        };
        assert_eq!(first.get("driver"), Some(&text("virtio_gpu")));
        assert!(first.get("error").is_some() && first.get("virtio").is_none());
        assert_eq!(second.get("driver"), Some(&text("amdgpu")));
        assert!(second.get("error").is_none());
    }

    #[test]
    fn unknown_parameters_are_not_zero() {
        let report = virtgpu_params(&fs::File::open("/dev/null").unwrap()).unwrap();
        assert_eq!(report.get("capset_mask"), Some(&Json::Null));
        assert_eq!(report.get("capsets"), Some(&Json::Null));
        assert!(report.get("errors").unwrap().get("features_3d").is_some());
        assert_eq!(capsets(0), Json::List(vec![]));
        assert_eq!(
            capsets(0b11000),
            Json::List(vec![text("gfxstream-vulkan"), text("venus")])
        );
    }

    #[test]
    fn only_a_named_hardware_renderer_is_accelerated() {
        let check = |flag: &str, name: &str| {
            glx_renderer(&format!("    Accelerated: {flag}\nOpenGL renderer string: {name}\nOpenGL version string: 4.6")).1
        };
        assert_eq!(check("yes", "AMD Radeon"), Json::Bool(true));
        assert_eq!(check("yes", "virgl (LLVMpipe)"), Json::Bool(false));
        assert_eq!(check("no", "Mesa"), Json::Bool(false));
        assert_eq!(check("yes", ""), Json::Null);
        assert_eq!(check("unknown", "Mesa"), Json::Null);
        assert!(local_display(":0") && local_display("unix:1.0"));
        assert!(!local_display("other-host:0") && !local_display("") && !local_display(":0."));
    }

    #[test]
    fn vulkan_devices_must_be_hardware() {
        let block = |kind: &str, name: &str| {
            format!("\nGPU0:\n\tdeviceType = PHYSICAL_DEVICE_TYPE_{kind}\n\tdeviceName = {name}\n")
        };
        assert_eq!(vulkan_device(&block("CPU", "CPU")), None);
        assert_eq!(vulkan_device(&block("VIRTUAL_GPU", "llvmpipe")), None);
        let both = format!(
            "Devices:\n{}{}",
            block("CPU", "CPU"),
            block("VIRTUAL_GPU", "Example")
        );
        assert_eq!(
            vulkan_device(&both),
            Some(("Example", "PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU"))
        );
        let outside = block("VIRTUAL_GPU", "Example").replace("GPU0:", "Layers:");
        assert_eq!(vulkan_device(&outside), None);
    }

    #[test]
    fn gfxstream_is_refused_before_any_command_runs() {
        let report = |enabled, names, icd: &str| {
            let node = dict([("virtio", dict([("capsets", names)]))]);
            dict([
                ("gfxstream_enabled", Json::Bool(enabled)),
                ("render_nodes", Json::List(vec![node])),
                ("gfxstream_icd", Json::List(vec![text(icd)])),
            ])
        };
        let icd = format!("{ICD_DIR}/gfxstream_vk_icd.json");
        let reason = |r: Json| verify_gfxstream(&r, true).unwrap_err();
        assert_eq!(
            reason(report(false, capsets(8), &icd)),
            "guest_boot_marker_absent"
        );
        assert_eq!(
            reason(report(true, Json::Null, &icd)),
            "gfxstream_capset_unconfirmed"
        );
        assert_eq!(
            reason(report(true, capsets(16), &icd)),
            "gfxstream_capset_unconfirmed"
        );
        assert_eq!(
            reason(report(true, capsets(8), "/other.json")),
            "guest_icd_missing"
        );
        assert_eq!(
            reason(report(true, capsets(8), &icd)),
            "run_as_session_user"
        );
    }

    #[test]
    fn probes_tell_missing_failed_and_slow_apart() {
        let missing = probe(&[], "/nonexistent/vulkaninfo", "-B", 5).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        let failed = probe(&[], "/usr/bin/false", "-B", 5).unwrap_err();
        assert_eq!(failed.to_string(), "exit status 1");
        let slow = probe(&[], "/usr/bin/sleep", "9", 0).unwrap_err();
        assert_eq!(slow.kind(), io::ErrorKind::TimedOut);
        // `env -i` leaves only what is named.
        let clean = probe(&["-i", "A=b"], "/usr/bin/env", "-0", 5).unwrap();
        assert_eq!(clean, "A=b\0");
    }

    #[test]
    fn arguments_follow_the_python_parser() {
        let parse = |line: &str| parse(&line.split(' ').map(str::to_owned).collect::<Vec<_>>());
        assert_eq!(
            parse("--em nas --env").ok().unwrap().emulate.unwrap().name,
            "nas"
        );
        assert_eq!(parse("--root=/x --apply").ok().unwrap().root, "/x");
        assert!(parse("foo --help").ok().unwrap().has("--help"));
        for (line, error) in [
            (
                "--en",
                "ambiguous option: --en could match --env, --enroll-test",
            ),
            ("--root", "argument --root: expected one argument"),
            ("--root --apply", "argument --root: expected one argument"),
            ("--tier=1", "argument --tier: ignored explicit argument '1'"),
            ("foo -x", "unrecognized arguments: foo -x"),
            ("-- --help", "unrecognized arguments: -- --help"),
            (
                "--require-gfxstream",
                "graphics verification needs --graphics",
            ),
            (
                "--graphics --tier",
                "--graphics only checks the live guest and cannot apply or emulate profiles",
            ),
        ] {
            assert_eq!(parse(line).err().unwrap(), error);
        }
    }
}
