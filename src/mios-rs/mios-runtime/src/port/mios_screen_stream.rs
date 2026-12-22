// AI-hint: Builds the dispatch sandbox's seccomp filter, writes the MiOS power-profile names for GNOME Settings, turns on image signature enforcement at first boot, and fits a PNG screenshot to a vision model's input grid.
// AI-related: usr/libexec/mios/mios-seccomp-filter, usr/libexec/mios/mios-settings-names, usr/libexec/mios/mios-sigpolicy-firstboot, usr/libexec/mios/mios-smart-resize, usr/libexec/mios/mios-sandbox-exec, usr/share/doc/mios/manual/ch62-sandbox-seccomp.md
use crate::support::{at, float_repr, quiet_pipe, run, standard_flags, Json, Outcome};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-seccomp-filter", seccomp_filter),
    ("mios-settings-names", settings_names),
    ("mios-sigpolicy-firstboot", sigpolicy_firstboot),
    ("mios-smart-resize", smart_resize),
];

/// The merged configuration as `mios_toml.load_merged()` reads it: a layer that cannot be read or parsed is left out.
/// `support::config` refuses them all for one broken layer, which would lose the machine's own denials and policy.
struct Settings {
    merged: toml::Value,
    /// The tiers below a person's or a service's own files and the database.
    trusted: toml::Value,
}

impl Settings {
    fn load() -> Settings {
        use mios_resolver::{db_overlay::maybe_apply_db_overlay, layers};
        let below = layers::resolve_layer_paths_below_user(None);
        let all = layers::resolve_layer_paths(None);
        // `all` is `below` and then the person's own layers.
        let mut settings = Settings::read(&below, all.get(below.len()..).unwrap_or_default());
        maybe_apply_db_overlay(&mut settings.merged, false);
        settings
    }

    fn read(below: &[PathBuf], own: &[PathBuf]) -> Settings {
        let add = |mut merged: toml::Value, path: &PathBuf| {
            let layer = std::fs::read_to_string(path)
                .ok()
                .and_then(|text| text.parse().ok());
            if let Some(layer) = layer {
                mios_resolver::merge::deep_merge(&mut merged, toml::Value::Table(layer));
            }
            merged
        };
        let empty = toml::Value::Table(toml::Table::new());
        let trusted = below.iter().fold(empty, add);
        let merged = own.iter().fold(trusted.clone(), add);
        Settings { merged, trusted }
    }

    /// One setting. Those under a name in [settings_page].fixed come from `trusted`: only root decides them.
    fn get(&self, dotted: &str) -> Option<&toml::Value> {
        let fixed = at(&self.trusted, "settings_page.fixed").and_then(toml::Value::as_array);
        let fixed = fixed.into_iter().flatten().filter_map(toml::Value::as_str);
        let covers = |name: &str| {
            let rest = dotted.strip_prefix(name);
            !name.is_empty() && rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        };
        let from = if fixed.into_iter().any(covers) {
            &self.trusted
        } else {
            &self.merged
        };
        at(from, dotted)
    }
}

/// `--name VALUE` or `--name=VALUE` for `valued`, `--name` for `switches`. Err is the exit status.
fn options(
    program: &str,
    valued: &[&str],
    switches: &[&str],
    args: &[String],
) -> Result<BTreeMap<String, String>, i32> {
    let mut found = BTreeMap::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(name, value)| (name, Some(value)));
        if arg == "-h" || arg == "--help" {
            let valued: String = valued.iter().map(|o| format!(" [{o} VALUE]")).collect();
            let switches: String = switches.iter().map(|o| format!(" [{o}]")).collect();
            println!("usage: {program} [-h]{valued}{switches}");
            return Err(0);
        }
        let value = if switches.contains(&arg.as_str()) {
            Some("")
        } else if valued.contains(&name) {
            inline.or_else(|| args.next().map(String::as_str))
        } else {
            None
        };
        let Some(value) = value else {
            eprintln!("{program}: error: unrecognized argument or missing value: {arg}");
            return Err(2);
        };
        found.insert(name.to_owned(), value.to_owned());
    }
    Ok(found)
}

const AUDIT_ARCH_X86_64: u32 = 0xC000_003E;

/// (name, x86_64 number, denied whatever the configuration says)
const SYSCALLS: &[(&str, u32, bool)] = &[
    ("mount", 165, true),
    ("umount2", 166, true),
    ("pivot_root", 155, true),
    ("chroot", 161, true),
    ("ptrace", 101, true),
    ("process_vm_readv", 310, false),
    ("process_vm_writev", 311, false),
    ("kexec_load", 246, true),
    ("kexec_file_load", 320, true),
    ("init_module", 175, true),
    ("finit_module", 313, true),
    ("delete_module", 176, true),
    ("bpf", 321, true),
    ("perf_event_open", 298, true),
    ("add_key", 248, true),
    ("keyctl", 250, true),
    ("request_key", 249, true),
    ("swapon", 167, false),
    ("swapoff", 168, false),
    ("reboot", 169, false),
    ("settimeofday", 164, false),
    ("clock_settime", 227, false),
    ("setns", 308, true),
    ("userfaultfd", 323, true),
    ("open_by_handle_at", 304, true),
    ("name_to_handle_at", 303, true),
];

/// x32 calls carry the x86_64 architecture and this bit in their number.
const X32_BIT: u32 = 0x4000_0000;

/// The classic BPF program: a wrong architecture, an x32 call and every denied number jump to the last instruction.
fn seccomp_program(denied: &[u32], kill: bool) -> Vec<u8> {
    let count = denied.len() as u8;
    let mut program = vec![
        (0x20u16, 0, 0, 4),
        (0x15, 0, count + 3, AUDIT_ARCH_X86_64),
        (0x20, 0, 0, 0),
        (0x35, count + 1, 0, X32_BIT),
    ];
    program.extend(
        (0..count)
            .zip(denied)
            .map(|(i, nr)| (0x15, count - i, 0, *nr)),
    );
    program.push((0x06, 0, 0, libc::SECCOMP_RET_ALLOW));
    let refuse = if kill {
        libc::SECCOMP_RET_KILL_PROCESS
    } else {
        libc::SECCOMP_RET_ERRNO | libc::EPERM as u32
    };
    program.push((0x06, 0, 0, refuse));
    let mut bytes = Vec::with_capacity(program.len() * 8);
    for (code, yes, no, k) in program {
        bytes.extend(code.to_le_bytes());
        bytes.extend([yes, no]);
        bytes.extend(k.to_le_bytes());
    }
    bytes
}

fn seccomp_filter(args: &[String]) -> i32 {
    const NAME: &str = "mios-seccomp-filter";
    quiet_pipe();
    let options = match options(NAME, &["--out", "--arch"], &["--describe"], args) {
        Ok(options) => options,
        Err(code) => return code,
    };
    let arch = options.get("--arch").map_or(std::env::consts::ARCH, |a| a);
    let settings = Settings::load();
    let text = |key: &str, default: &str| {
        settings.get(key).map_or(default.to_owned(), |value| {
            value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned)
        })
    };
    let enable = text("sandbox.seccomp_enable", "true").trim().to_lowercase();
    if matches!(enable.as_str(), "false" | "0" | "no" | "off") {
        eprintln!("{NAME}: disabled by [sandbox].seccomp_enable");
        return 3;
    }
    if arch != "x86_64" {
        eprintln!("{NAME}: no verified seccomp table for '{arch}'");
        return 4;
    }
    let extra = match settings.get("sandbox.seccomp_deny") {
        None => &[][..],
        Some(toml::Value::Array(names)) => names,
        Some(_) => {
            eprintln!("{NAME}: [sandbox].seccomp_deny must be a list");
            return 4;
        }
    };
    let extra: Vec<_> = extra
        .iter()
        .filter_map(|n| n.as_str())
        .map(str::trim)
        .collect();
    let mut denied: Vec<_> = SYSCALLS
        .iter()
        .filter(|(name, _, always)| *always || extra.contains(name))
        .map(|(name, number, _)| (*number, *name))
        .collect();
    denied.sort_unstable();
    let numbers: Vec<u32> = denied.iter().map(|row| row.0).collect();
    let action = text("sandbox.seccomp_action", "errno");
    let program = seccomp_program(&numbers, action.trim().eq_ignore_ascii_case("kill"));

    if options.contains_key("--describe") {
        println!(
            "arch={arch} action={action} denied={} bytes={}",
            denied.len(),
            program.len()
        );
        for (number, name) in denied {
            println!("  {number:5}  {name}");
        }
        return 0;
    }
    let written = match options.get("--out").filter(|path| !path.is_empty()) {
        Some(path) => std::fs::write(path, program),
        None => {
            let mut out = std::io::stdout().lock();
            out.write_all(&program).and_then(|()| out.flush())
        }
    };
    if let Err(error) = written {
        eprintln!("{NAME}: {error}");
        return 1;
    }
    0
}

/// A GNU MO catalog: header, (length, offset) of each sorted key, the same for each text, the NUL-terminated strings.
fn catalog(texts: &BTreeMap<String, String>) -> Vec<u8> {
    let count = texts.len();
    let mut head = vec![0x9504_12DE, 0, count, 28, 28 + 8 * count, 0, 0];
    let mut data = Vec::new();
    for text in texts.keys().chain(texts.values()) {
        head.extend([text.len(), 28 + 16 * count + data.len()]);
        data.extend_from_slice(text.as_bytes());
        data.push(0);
    }
    let mut out: Vec<u8> = head
        .iter()
        .flat_map(|n| (*n as u32).to_le_bytes())
        .collect();
    out.append(&mut data);
    out
}

fn settings_names(args: &[String]) -> i32 {
    const NAME: &str = "mios-settings-names";
    if let Some(code) = standard_flags(NAME, "mios-settings-names -- MiOS tool", args) {
        return code;
    }
    let out = args.first().map_or(
        "/usr/share/locale/en_US/LC_MESSAGES/gnome-control-center-2.0.mo",
        String::as_str,
    );
    let write = || -> Outcome<()> {
        let settings = Settings::load();
        let profiles = settings
            .get("desktop.topbar.power_profiles")
            .and_then(toml::Value::as_array)
            .ok_or("[desktop.topbar].power_profiles is not a list")?;
        let header = "Content-Type: text/plain; charset=UTF-8\n";
        let mut texts = BTreeMap::from([(String::new(), header.to_owned())]);
        for profile in profiles {
            let field = |key: &str| profile.get(key).and_then(toml::Value::as_str);
            // The underscore marks the shortcut key, so the label keeps it.
            if let Some(name) = field("settings").filter(|name| !name.is_empty()) {
                let label = field("label").ok_or("a power profile has no label")?;
                texts.insert(
                    format!("Power profile\u{4}{name}"),
                    label.replace(&name.replace('_', ""), name),
                );
            }
        }
        if let Some(folder) = Path::new(out).parent() {
            std::fs::create_dir_all(folder)?;
        }
        Ok(std::fs::write(out, catalog(&texts))?)
    };
    match write() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{NAME}: {out}: {error}");
            1
        }
    }
}

/// A lost log must not stop the run between the switch and its sentinel.
fn say(line: &str) {
    let _ = writeln!(std::io::stdout(), "{line}");
}

fn enforcement_requested(settings: &Settings) -> Outcome<bool> {
    let section = settings.get("security.sigstore");
    if section.is_some_and(|section| !section.is_table()) {
        return Err("[security.sigstore] must be a table".into());
    }
    let flag = match settings.get("security.sigstore.enforce_on_disk") {
        None => false,
        Some(flag) => flag
            .as_bool()
            .ok_or("[security.sigstore].enforce_on_disk must be a boolean")?,
    };
    let mode = settings.get("security.sigstore.policy_mode");
    Ok(flag || mode.and_then(toml::Value::as_str) == Some("sigstoreSigned"))
}

/// (transport, reference) of the booted image.
fn booted_image(bootc: &str) -> Outcome<(String, String)> {
    let status = run(
        &[bootc, "status", "--json"],
        None,
        Some(Duration::from_secs(120)),
    )?;
    if status.timed_out {
        return Err("bootc status timed out".into());
    }
    if status.code != 0 {
        return Err(format!("bootc status failed (exit {})", status.code).into());
    }
    let status = Json::parse(std::str::from_utf8(&status.stdout)?)?;
    let image = ["status", "booted", "image", "image"]
        .iter()
        .try_fold(&status, |node, key| node.get(key))
        .ok_or("bootc status names no booted image")?;
    let transport = match image.get("transport") {
        None => "registry",
        Some(transport) => transport
            .as_str()
            .ok_or("booted image transport is invalid")?,
    };
    let reference = image
        .get("image")
        .and_then(Json::as_str)
        .filter(|r| !r.is_empty() && !r.starts_with('-'))
        .ok_or("booted image reference is invalid")?;
    Ok((transport.into(), reference.into()))
}

/// The exit code of `command`, which keeps this program's stdio; it is killed at `limit`.
fn run_attached(command: &mut Command, limit: Duration) -> Outcome<i32> {
    use std::os::unix::process::ExitStatusExt;
    let mut child = command.spawn()?;
    let pid = child.id() as i32;
    let (done, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(child.wait()));
    let Ok(status) = ended.recv_timeout(limit) else {
        // SAFETY: plain kill(2) on our own child, which the waiting thread has not reaped yet.
        unsafe { libc::kill(pid, libc::SIGKILL) };
        let _ = ended.recv();
        return Err(format!("command timed out after {} seconds", limit.as_secs()).into());
    };
    let status = status?;
    Ok(status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(0)))
}

fn enforce_signature_policy(
    settings: impl FnOnce() -> Settings,
    bootc: &str,
    state: &Path,
) -> Outcome<()> {
    let sentinel = state.join(".sigpolicy-enforce-firstboot-done");
    if sentinel.try_exists()? {
        say(&format!(
            "Sentinel {} exists; signature policy already bootstrapped.",
            sentinel.display()
        ));
        return Ok(());
    }
    if !enforcement_requested(&settings())? {
        say("[security.sigstore] does not request on-disk enforcement: nothing to do");
        return Ok(());
    }
    let (transport, reference) = booted_image(bootc)?;
    say(&format!(
        "Bootstrapping signature-policy enforcement on {transport}:{reference}"
    ));
    let mut switch = Command::new(bootc);
    switch.args(["switch", "--enforce-container-sigpolicy", "--transport"]);
    switch.args([transport, reference]);
    let code = run_attached(&mut switch, Duration::from_secs(3600))?;
    if code != 0 {
        say(&format!(
            "WARN: bootc switch exited {code}; sentinel NOT written, host unchanged."
        ));
        return Ok(());
    }
    std::fs::create_dir_all(state)?;
    std::fs::File::create(&sentinel)?;
    say("Signature-policy enforcement bootstrapped (sentinel written).");
    Ok(())
}

/// Always 0: a host that cannot switch still boots.
fn bootstrap_signature_policy(
    settings: impl FnOnce() -> Settings,
    bootc: &str,
    state: &Path,
) -> i32 {
    if let Err(error) = enforce_signature_policy(settings, bootc, state) {
        say(&format!(
            "WARN: signature-policy bootstrap incomplete: {error}; sentinel NOT written."
        ));
    }
    0
}

fn sigpolicy_firstboot(_: &[String]) -> i32 {
    let state = std::env::var_os("MIOS_SIGPOLICY_STATE_DIR");
    let state = state.map_or_else(|| PathBuf::from("/var/lib/mios"), PathBuf::from);
    let bootc = std::env::var("MIOS_SIGPOLICY_BOOTC").unwrap_or_else(|_| "bootc".into());
    bootstrap_signature_policy(Settings::load, &bootc, &state)
}

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
/// The size at which an image counts as a decompression bomb.
const MAX_PIXELS: usize = 2 * 89_478_485;

struct Image {
    width: usize,
    height: usize,
    channels: usize,
    samples: Vec<u8>,
    /// The body of the colour profile chunk.
    profile: Option<Vec<u8>>,
}

/// gzip carries the same deflate stream as PNG; its own exit status is returned with at most `limit` bytes.
fn gzip(flags: &str, input: &[&[u8]], limit: usize) -> Outcome<(bool, Vec<u8>)> {
    let mut child = Command::new("gzip")
        .arg(flags)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("gzip: {error}"))?;
    let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
    let mut out = Vec::new();
    let read = std::thread::scope(|scope| {
        scope.spawn(move || {
            stdin.map(|mut pipe| input.iter().try_for_each(|part| pipe.write_all(part)))
        });
        stdout.map(|pipe| pipe.take(limit as u64).read_to_end(&mut out))
    });
    let status = child.wait()?;
    read.transpose()?;
    Ok((status.success(), out))
}

fn adler32(bytes: &[u8]) -> [u8; 4] {
    let (a, b) = bytes.iter().fold((1u32, 0u32), |(a, b), byte| {
        let a = (a + u32::from(*byte)) % 65521;
        (a, (b + a) % 65521)
    });
    (b << 16 | a).to_be_bytes()
}

fn crc32(bytes: &[u8]) -> [u8; 4] {
    let table: [u32; 256] =
        std::array::from_fn(|n| (0..8).fold(n as u32, |c, _| (c >> 1) ^ (0xEDB8_8320 * (c & 1))));
    let crc = bytes.iter().fold(!0u32, |c, byte| {
        table[usize::from(c as u8 ^ byte)] ^ (c >> 8)
    });
    (!crc).to_be_bytes()
}

fn read_png(data: &[u8]) -> Outcome<Image> {
    let mut rest = data.strip_prefix(PNG_SIGNATURE).ok_or("not a PNG image")?;
    let (mut header, mut profile, mut packed) = (None, None, Vec::new());
    while let Some((length, _)) = rest.split_first_chunk::<4>() {
        let end = 8 + u32::from_be_bytes(*length) as usize;
        let chunk = rest.get(4..end).ok_or("truncated PNG")?;
        if rest.get(end..end + 4) != Some(&crc32(chunk)[..]) {
            return Err("broken PNG chunk".into());
        }
        let (kind, body) = chunk.split_at(4);
        match kind {
            b"IHDR" => header = <&[u8; 13]>::try_from(body).ok(),
            b"iCCP" => profile = Some(body.to_vec()),
            b"IDAT" => packed.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        rest = &rest[end + 4..];
    }
    let [w0, w1, w2, w3, h0, h1, h2, h3, depth, colour, _, _, interlace] =
        *header.ok_or("PNG has no header")?;
    let width = u32::from_be_bytes([w0, w1, w2, w3]) as usize;
    let height = u32::from_be_bytes([h0, h1, h2, h3]) as usize;
    let channels = match (colour, depth, interlace) {
        (0, 8 | 16, 0) => 1,
        (2, 8 | 16, 0) => 3,
        (4, 8 | 16, 0) => 2,
        (6, 8 | 16, 0) => 4,
        _ => return Err("palette, low-depth and interlaced PNG are not supported".into()),
    };
    if width == 0 || height == 0 || width.saturating_mul(height) > MAX_PIXELS {
        return Err(format!("image size {width}x{height} is out of range").into());
    }
    let step = channels * usize::from(depth / 8);
    let stride = width * step;
    let size = height * (stride + 1);
    let deflated = packed
        .len()
        .checked_sub(4)
        .and_then(|end| packed.get(2..end));
    let deflated = deflated.ok_or("PNG has no image data")?;
    // The gzip trailer is left empty, so gzip always reports a bad checksum; the PNG's own one decides.
    let head = b"\x1f\x8b\x08\0\0\0\0\0\0\x03";
    let (_, mut rows) = gzip("-dc", &[head, deflated, &[0; 8]], size + 1)?;
    if rows.len() != size || !packed.ends_with(&adler32(&rows)) {
        return Err("image data is truncated or damaged".into());
    }
    let mut above = vec![0; stride];
    let mut samples = Vec::with_capacity(width * height * channels);
    for row in rows.chunks_exact_mut(stride + 1) {
        let (filter, row) = (row[0], &mut row[1..]);
        for i in 0..stride {
            let left = if i < step { 0 } else { row[i - step] };
            let corner = if i < step { 0 } else { above[i - step] };
            let up = above[i];
            row[i] = row[i].wrapping_add(match filter {
                0 => 0,
                1 => left,
                2 => up,
                3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                4 => {
                    let guess = i16::from(left) + i16::from(up) - i16::from(corner);
                    // The first of equal distances wins, in this order.
                    [left, up, corner]
                        .into_iter()
                        .min_by_key(|v| (guess - i16::from(*v)).abs())
                        .unwrap_or(0)
                }
                _ => return Err("unknown PNG row filter".into()),
            });
        }
        above.copy_from_slice(row);
        samples.extend(row.iter().step_by(usize::from(depth / 8)));
    }
    Ok(Image {
        width,
        height,
        channels,
        samples,
        profile,
    })
}

fn write_png(image: &Image, notes: &[(&str, usize)]) -> Outcome<Vec<u8>> {
    let stride = image.width * image.channels;
    let mut rows = Vec::with_capacity(image.height * (stride + 1));
    let mut above = &vec![0; stride][..];
    for row in image.samples.chunks_exact(stride) {
        rows.push(2);
        rows.extend(row.iter().zip(above).map(|(v, up)| v.wrapping_sub(*up)));
        above = row;
    }
    let (packed, file) = gzip("-nc", &[&rows], usize::MAX)?;
    let deflated = file.len().checked_sub(8).and_then(|end| file.get(10..end));
    let deflated = deflated.filter(|_| packed).ok_or("gzip failed")?;
    let mut out = PNG_SIGNATURE.to_vec();
    let mut chunk = |kind: &[u8], body: &[&[u8]]| {
        let start = out.len() + 4;
        let length: usize = body.iter().map(|part| part.len()).sum();
        out.extend((length as u32).to_be_bytes());
        out.extend(kind);
        body.iter().for_each(|part| out.extend(*part));
        let crc = crc32(&out[start..]);
        out.extend(crc);
    };
    let colour = [0, 0, 4, 2, 6][image.channels];
    let (width, height) = (image.width as u32, image.height as u32);
    chunk(
        b"IHDR",
        &[
            &width.to_be_bytes(),
            &height.to_be_bytes(),
            &[8, colour, 0, 0, 0],
        ],
    );
    if let Some(profile) = &image.profile {
        chunk(b"iCCP", &[profile]);
    }
    for (name, value) in notes {
        chunk(
            b"tEXt",
            &[name.as_bytes(), b"\0", value.to_string().as_bytes()],
        );
    }
    chunk(b"IDAT", &[b"\x78\x9c", deflated, &adler32(&rows)]);
    chunk(b"IEND", &[]);
    Ok(out)
}

/// Lanczos-resample each row to `out_width` in 22-bit fixed point. The result is transposed, so two calls resize both axes.
fn resample(source: &[u8], width: usize, channels: usize, out_width: usize) -> Vec<u8> {
    let sinc = |x: f64| {
        if x == 0.0 {
            1.0
        } else {
            (x * std::f64::consts::PI).sin() / (x * std::f64::consts::PI)
        }
    };
    let scale = width as f64 / out_width as f64;
    let filter_scale = scale.max(1.0);
    let reach = 3.0 * filter_scale;
    let mut out = Vec::with_capacity(source.len() / width * out_width);
    for x in 0..out_width {
        let centre = (x as f64 + 0.5) * scale;
        let first = (centre - reach + 0.5).max(0.0) as usize;
        let last = ((centre + reach + 0.5) as usize).min(width);
        let weights: Vec<f64> = (first..last)
            .map(|i| (i as f64 - centre + 0.5) / filter_scale)
            .map(|d| {
                if (-3.0..3.0).contains(&d) {
                    sinc(d) * sinc(d / 3.0)
                } else {
                    0.0
                }
            })
            .collect();
        let total: f64 = weights.iter().sum();
        let weights: Vec<i64> = weights
            .iter()
            .map(|w| (w / total * f64::from(1 << 22)).round() as i64)
            .collect();
        for row in source.chunks_exact(width * channels) {
            let window = &row[first * channels..last * channels];
            for channel in 0..channels {
                let samples = window[channel..].iter().step_by(channels);
                let sum: i64 = samples.zip(&weights).map(|(s, w)| i64::from(*s) * w).sum();
                out.push(((sum + (1 << 21)) >> 22).clamp(0, 255) as u8);
            }
        }
    }
    out
}

fn resize(image: &mut Image, width: usize, height: usize) {
    if (width, height) == (image.width, image.height) {
        return;
    }
    let channels = image.channels;
    let has_alpha = channels.is_multiple_of(2);
    // Colour is weighted by alpha while it is mixed, so transparent pixels do not bleed into opaque ones.
    if has_alpha {
        for pixel in image.samples.chunks_exact_mut(channels) {
            let alpha = u32::from(pixel[channels - 1]);
            for value in &mut pixel[..channels - 1] {
                let product = u32::from(*value) * alpha + 128;
                *value = (((product >> 8) + product) >> 8) as u8;
            }
        }
    }
    let turned = resample(&image.samples, image.width, channels, width);
    image.samples = resample(&turned, image.height, channels, height);
    (image.width, image.height) = (width, height);
    if has_alpha {
        for pixel in image.samples.chunks_exact_mut(channels) {
            let alpha = u32::from(pixel[channels - 1]);
            for value in &mut pixel[..channels - 1] {
                if let Some(colour) = (255 * u32::from(*value)).checked_div(alpha) {
                    *value = colour.min(255) as u8;
                }
            }
        }
    }
}

struct Limits {
    width: i64,
    height: i64,
    factor: i64,
    min_pixels: i64,
    max_pixels: i64,
    max_ratio: i64,
}

/// The grid size nearest to the wanted one that keeps the pixel count and aspect ratio within `limits`.
fn grid_size(width: usize, height: usize, limits: &Limits) -> Outcome<(usize, usize)> {
    let factor = limits.factor;
    if factor < 1 {
        return Err("Error: --image-factor must be positive".into());
    }
    let (w0, h0) = (width as f64, height as f64);
    let check = |w: f64, h: f64, when: &str| {
        let ratio = (h / w).max(w / h);
        if ratio > limits.max_ratio as f64 {
            let (ratio, limit) = (float_repr(ratio), limits.max_ratio);
            return Err(format!(
                "Constraint Violation: Aspect ratio {ratio} exceeds limit {limit}{when}"
            ));
        }
        Ok(())
    };
    let (scale_w, scale_h) = (limits.width as f64 / w0, limits.height as f64 / h0);
    let scale = match (limits.width, limits.height) {
        (0, 0) => 1.0,
        (_, 0) => scale_w,
        (0, _) => scale_h,
        _ => scale_w.min(scale_h),
    };
    let (mut w, mut h) = (w0 * scale, h0 * scale);
    check(w, h, "")?;
    let (low, high) = (limits.min_pixels as f64, limits.max_pixels as f64);
    let pixels = w * h;
    let bound = if pixels < low { low } else { pixels.min(high) };
    if bound != pixels {
        let adjust = (bound / pixels).sqrt();
        w *= adjust;
        h *= adjust;
    }
    let snap = |side: f64| factor.max((side / factor as f64).round_ties_even() as i64 * factor);
    let (mut w, mut h) = (snap(w), snap(h));
    if w * h < limits.min_pixels {
        while w * h < limits.min_pixels {
            let side = if w as f64 / w0 < h as f64 / h0 {
                &mut w
            } else {
                &mut h
            };
            *side += factor;
        }
    } else {
        while w * h > limits.max_pixels {
            let side = if w as f64 / w0 > h as f64 / h0 {
                &mut w
            } else {
                &mut h
            };
            if *side <= factor {
                return Err("Constraint Violation: no grid size fits --max-pixels".into());
            }
            *side -= factor;
        }
    }
    check(w as f64, h as f64, " after rounding")?;
    Ok((w as usize, h as usize))
}

fn smart_resize(args: &[String]) -> i32 {
    const NAME: &str = "mios-smart-resize";
    const FLAGS: [&str; 6] = [
        "--width",
        "--height",
        "--image-factor",
        "--min-pixels",
        "--max-pixels",
        "--max-ratio",
    ];
    let options = match options(NAME, &FLAGS, &[], args) {
        Ok(options) => options,
        Err(code) => return code,
    };
    let mut values = [0i64, 0, 28, 3136, 1_000_000, 200];
    for (flag, value) in FLAGS.iter().zip(&mut values) {
        if let Some(text) = options.get(*flag) {
            let Ok(number) = text.trim().parse() else {
                eprintln!("{NAME}: error: argument {flag}: invalid int value: '{text}'");
                return 2;
            };
            *value = number;
        }
    }
    let [width, height, factor, min_pixels, max_pixels, max_ratio] = values;
    let limits = Limits {
        width,
        height,
        factor,
        min_pixels,
        max_pixels,
        max_ratio,
    };
    match fit(&limits) {
        // The caller parses stderr as one JSON line on success.
        Ok(sizes) => eprintln!("{sizes}"),
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    }
    0
}

fn fit(limits: &Limits) -> Outcome<String> {
    let mut data = Vec::new();
    std::io::stdin().lock().read_to_end(&mut data)?;
    if data.is_empty() {
        return Err("Error: no input image data received on stdin".into());
    }
    let mut image = read_png(&data).map_err(|e| format!("Error opening image: {e}"))?;
    let (w0, h0) = (image.width, image.height);
    let (w, h) = grid_size(w0, h0, limits)?;
    resize(&mut image, w, h);
    let notes = [
        ("W_tensor", w),
        ("H_tensor", h),
        ("W_orig", w0),
        ("H_orig", h0),
    ];
    let failed = |e: &dyn std::fmt::Display| format!("Error resizing/saving image: {e}");
    let png = write_png(&image, &notes).map_err(|e| failed(&e))?;
    let mut out = std::io::stdout().lock();
    out.write_all(&png)
        .and_then(|()| out.flush())
        .map_err(|e| failed(&e))?;
    let sizes = notes.map(|(name, value)| (name.to_owned(), Json::Int(value as i64)));
    Ok(Json::Dict(sizes.into()).dumps(false, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_decide_the_sandbox_names_and_signature_policy() {
        // A broken or absent layer leaves the others in force.
        let folder = tempfile::tempdir().unwrap();
        let layer = |name: &str, text: &str| {
            let path = folder.path().join(name);
            std::fs::write(&path, text).unwrap();
            path
        };
        let machine = "[sandbox]\nseccomp_action = 'kill'\n[colors]\nbg = 'zzz'";
        let below = [layer("host", machine), folder.path().join("absent")];
        let own = [layer("bad", "x = = 1"), layer("own", "[sandbox]\na = 1")];
        let read = Settings::read(&below, &own);
        let action = read.get("sandbox.seccomp_action");
        assert_eq!(action.and_then(toml::Value::as_str), Some("kill"));
        assert!(read.get("sandbox.a").is_some());
        assert!(at(&read.trusted, "sandbox.a").is_none());

        // A fixed setting comes from the machine alone.
        let settings = |trusted: &str, merged: &str| {
            let table = |text: &str| toml::Value::Table(text.parse().unwrap());
            Settings {
                merged: table(merged),
                trusted: table(trusted),
            }
        };
        let machine = "[sandbox]\nseccomp_enable = true\nother = 1\n[settings_page]";
        let own = "[sandbox]\nseccomp_enable = false\nother = 2";
        for (fixed, key, want) in [
            ("", "sandbox.seccomp_enable", "false"),
            ("'sandbox'", "sandbox.seccomp_enable", "true"),
            ("'sandbox.seccomp_enable'", "sandbox.other", "2"),
            ("'sand'", "sandbox.seccomp_enable", "false"),
        ] {
            let settings = settings(&format!("{machine}\nfixed = [{fixed}]"), own);
            let got = settings.get(key).map(ToString::to_string);
            assert_eq!(got.as_deref(), Some(want), "fixed = [{fixed}], {key}");
        }

        for (sigstore, want) in [
            ("", Ok(false)),
            ("enforce_on_disk = true", Ok(true)),
            ("policy_mode = 'sigstoreSigned'", Ok(true)),
            (
                "enforce_on_disk = 'yes'",
                Err("[security.sigstore].enforce_on_disk must be a boolean".to_owned()),
            ),
        ] {
            let section = match sigstore {
                "" => String::new(),
                line => format!("[security.sigstore]\n{line}"),
            };
            let asked = enforcement_requested(&settings("", &section));
            assert_eq!(asked.map_err(|why| why.to_string()), want, "{sigstore}");
        }

        // Captured from the Python generator for mount and ptrace.
        let program = [
            [0x20, 0, 0, 0, 4, 0, 0, 0],
            [0x15, 0, 0, 5, 0x3e, 0, 0, 0xc0],
            [0x20, 0, 0, 0, 0, 0, 0, 0],
            [0x35, 0, 3, 0, 0, 0, 0, 0x40],
            [0x15, 0, 2, 0, 101, 0, 0, 0],
            [0x15, 0, 1, 0, 165, 0, 0, 0],
            [6, 0, 0, 0, 0, 0, 0xff, 0x7f],
            [6, 0, 0, 0, 1, 0, 5, 0],
        ];
        assert_eq!(seccomp_program(&[101, 165], false), program.concat());
        assert!(seccomp_program(&[101], true).ends_with(&[0, 0, 0, 0x80]));
        let foreign = ["--arch", "riscv64"].map(str::to_owned);
        assert_eq!(seccomp_filter(&foreign), 4);

        let texts = BTreeMap::from([("".into(), "h\n".into()), ("a".into(), "bé".into())]);
        let gnu_mo = b"\xde\x12\x04\x95\0\0\0\0\x02\0\0\0\x1c\0\0\0\x2c\0\0\0\0\0\0\0\0\0\0\0\
            \0\0\0\0\x3c\0\0\0\x01\0\0\0\x3d\0\0\0\x02\0\0\0\x3f\0\0\0\x03\0\0\0\x42\0\0\0\
            \0a\0h\n\0b\xc3\xa9\0";
        assert_eq!(catalog(&texts), gnu_mo);

        for (script, ms, want) in [("exit 7", 60_000, Some(7)), ("exec sleep 60", 50, None)] {
            let limit = Duration::from_millis(ms);
            let code = run_attached(Command::new("sh").args(["-c", script]), limit).ok();
            assert_eq!(code, want, "{script}");
        }
    }

    /// An 8x6 grey-alpha image written by Pillow.
    const PILLOW_PNG: &str = "89504e470d0a1a0a0000000d4948445200000008000000060804000000540c17700000003e49444154789c4dc8a10d004108454148b69557c5efbf0cdc3a4ee1509cb85c42c68ddb609b6be8edc868eaa3a2fe48254992fe0c773b3235457209827801b4dd2bbc8e54577a0000000049454e44ae426082";

    #[test]
    fn screenshots_are_resized_to_the_grid_as_pillow_does() {
        let byte = |i| u8::from_str_radix(&PILLOW_PNG[i..i + 2], 16).unwrap();
        let good: Vec<u8> = (0..PILLOW_PNG.len()).step_by(2).map(byte).collect();
        let mut image = read_png(&good).unwrap();
        let pixel = |x: usize, y: usize| [(x * 37 + y * 59) as u8, (255 - x * y * 7) as u8];
        let source: Vec<_> = (0..6)
            .flat_map(|y| (0..8).flat_map(move |x| pixel(x, y)))
            .collect();
        assert_eq!(image.samples, source);
        resize(&mut image, 5, 4);
        let expected = [
            24, 254, 78, 252, 156, 249, 209, 246, 67, 243, 114, 252, 195, 233, 150, 213, 83, 193,
            77, 174, 188, 249, 153, 212, 55, 175, 107, 137, 199, 101, 81, 245, 59, 192, 163, 139,
            192, 85, 139, 33,
        ];
        assert_eq!(image.samples, expected);
        let written = write_png(&image, &[("W_tensor", 5)]).unwrap();
        assert!(written.windows(10).any(|w| w == b"W_tensor\x005"));
        let again = read_png(&written).unwrap();
        assert_eq!(
            (again.width, again.height, again.samples),
            (5, 4, image.samples)
        );

        let mut flipped = good.clone();
        flipped[50] ^= 1;
        for (label, bad) in [
            ("cut short", &good[..70]),
            ("one bit flipped", &flipped[..]),
            ("a JPEG", &b"\xff\xd8\xff\xe0"[..]),
        ] {
            assert!(read_png(bad).is_err(), "{label}");
        }

        let grid = |(w, h), width, factor, max_pixels| {
            let limits = Limits {
                width,
                height: 0,
                factor,
                min_pixels: 3136,
                max_pixels,
                max_ratio: 200,
            };
            grid_size(w, h, &limits).map_err(|why| why.to_string())
        };
        let narrow = "Constraint Violation: Aspect ratio 210.0 exceeds limit 200";
        for (size, width, want) in [
            ((1920, 1080), 0, Ok((1344, 728))),
            ((400, 300), 0, Ok((392, 308))),
            ((400, 300), 200, Ok((196, 140))),
            ((2100, 10), 0, Err(narrow.to_owned())),
        ] {
            let got = grid(size, width, 28, 1_000_000);
            assert_eq!(got, want, "{size:?} to width {width}");
        }
        assert!(grid((400, 300), 0, 100, 3200).is_err());
    }

    #[test]
    fn from_test_task_2140_bootstrap_disk_signature_policy_py() {
        const BOOTED: &str = r#"{"status":{"booted":{"image":{"image":{"image":"registry.test/mios:latest","transport":"registry"}}}}}"#;
        const SWITCH: &str =
            "switch --enforce-container-sigpolicy --transport registry registry.test/mios:latest\n";
        let run_once = |folder: &Path, policy: &str, status: &str, code: i32| {
            let bootc = folder.join("bootc").display().to_string();
            let calls = folder.join("calls");
            let stub = format!(
                "#!/bin/sh\necho \"$@\" >>'{}'\n[ \"$1\" = status ] && {{ echo '{status}'; exit 0; }}\nexit {code}\n",
                calls.display()
            );
            // Another process writes it: a descriptor open here could leak into a parallel test's child and make it busy.
            let write = ["sh", "-c", "cat >\"$0\" && chmod 755 \"$0\"", &bootc];
            let written = run(&write, Some(stub.as_bytes()), None).unwrap();
            assert_eq!(written.code, 0);
            let state = folder.join("state");
            let policy = format!("[security.sigstore]\n{policy}");
            let done = bootstrap_signature_policy(|| settings("", &policy), &bootc, &state);
            (
                done,
                std::fs::read_to_string(calls).unwrap_or_default(),
                state.join(".sigpolicy-enforce-firstboot-done").exists(),
            )
        };
        let switched = format!("status --json\n{SWITCH}");
        for (policy, status, code, calls, sentinel) in [
            (
                "policy_mode = 'insecureAcceptAnything'",
                BOOTED,
                0,
                "",
                false,
            ),
            ("policy_mode = 'sigstoreSigned'", BOOTED, 0, &switched, true),
            ("enforce_on_disk = true", BOOTED, 0, &switched, true),
            ("enforce_on_disk = true", BOOTED, 1, &switched, false),
            ("enforce_on_disk = true", "{}", 0, "status --json\n", false),
            ("enforce_on_disk = 'yes'", BOOTED, 0, "", false),
        ] {
            let folder = tempfile::tempdir().unwrap();
            let expected = (0, calls.to_owned(), sentinel);
            let found = run_once(folder.path(), policy, status, code);
            assert_eq!(found, expected, "{policy} {status} {code}");
            if sentinel {
                let again = run_once(folder.path(), policy, status, code);
                assert_eq!(again, expected, "a second boot switches nothing");
            }
        }
    }

    fn settings(trusted: &str, merged: &str) -> Settings {
        let table = |text: &str| toml::Value::Table(text.parse().unwrap());
        Settings {
            merged: table(merged),
            trusted: table(trusted),
        }
    }
}
