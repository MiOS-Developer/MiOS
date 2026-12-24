// AI-hint: GPU memory wipe. On AMD it takes the free video memory (the amdgpu driver clears what it hands out), reads samples back, and counts only memory the driver confirms it took. NVIDIA's driver clears memory when it is freed; that is checked, not claimed as our work. Any other GPU is reported as not covered, never as wiped.
// AI-related: usr/share/mios/mios.toml [security.gpu_wipe], usr/lib/systemd/system/mios-security-report.service

use super::{flag, table};
use serde::Serialize;
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

const AT: &str = "security.gpu_wipe";
const MIB: u64 = 1024 * 1024;
const PAGE: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Free memory was taken, cleared by the driver and read back as zero.
    Wiped,
    /// The driver itself clears freed memory; nothing was done here.
    DriverClears,
    /// Too little free memory above the reserve to take any.
    NothingFree,
    /// A virtual GPU: the machine that hosts this system owns the memory.
    HostOwns,
    /// No method for this GPU.
    NotCovered,
    /// Leftover data, a switched-off driver protection, or an error.
    Failed,
}

#[derive(Debug, Serialize)]
pub struct Gpu {
    pub device: String,
    pub driver: String,
    pub outcome: Outcome,
    pub wiped_mib: u64,
    pub checked_kib: u64,
    pub detail: String,
}

// ---- amdgpu, include/uapi/drm/amdgpu_drm.h and drm.h

const DOMAIN_VRAM: u64 = 0x4;
const CPU_ACCESS_REQUIRED: u64 = 1;
const VRAM_CLEARED: u64 = 1 << 3;
const INFO_MEMORY: u32 = 0x19;

#[repr(C)]
struct Info {
    pointer: u64,
    size: u32,
    query: u32,
    rest: [u32; 4],
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Heap {
    total: u64,
    usable: u64,
    used: u64,
    max_allocation: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Memory {
    vram: Heap,
    visible: Heap,
    gtt: Heap,
}

/// _IOC(dir, 'd', 0x40 + nr, size): dir 1 writes, 3 reads and writes.
const fn request(dir: u64, nr: u64, size: usize) -> u64 {
    dir << 30 | (size as u64) << 16 | (b'd' as u64) << 8 | (0x40 + nr)
}

fn ioctl<T>(card: &File, request: u64, arg: &mut T) -> std::io::Result<()> {
    // SAFETY: each caller passes the struct whose size is encoded in `request`,
    // and the kernel reads and writes no more than that size.
    let rc = unsafe { libc::ioctl(card.as_raw_fd(), request as _, std::ptr::from_mut(arg)) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn memory(card: &File) -> std::io::Result<Memory> {
    let mut m = Memory::default();
    let mut info = Info {
        pointer: std::ptr::from_mut(&mut m) as u64,
        size: std::mem::size_of::<Memory>() as u32,
        query: INFO_MEMORY,
        rest: [0; 4],
    };
    ioctl(card, request(1, 5, std::mem::size_of::<Info>()), &mut info)?;
    Ok(m)
}

/// Take one buffer of video memory; its handle lives until the card is closed.
fn take(card: &File, bytes: u64) -> std::io::Result<u32> {
    let mut args = [
        bytes,
        PAGE as u64,
        DOMAIN_VRAM,
        CPU_ACCESS_REQUIRED | VRAM_CLEARED,
    ];
    ioctl(card, request(3, 0, 32), &mut args)?;
    Ok(args[0] as u32)
}

/// Read one page in every MiB of a buffer: pages read, and whether all were zero.
fn sample(card: &File, handle: u32, bytes: u64) -> std::io::Result<(u64, bool)> {
    let mut arg = u64::from(handle);
    ioctl(card, request(3, 1, 8), &mut arg)?;
    let len = bytes as usize;
    // SAFETY: a fresh shared read mapping of the buffer at the offset the driver gave.
    let map = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_SHARED,
            card.as_raw_fd(),
            arg as _,
        )
    };
    if map == libc::MAP_FAILED {
        return Err(std::io::Error::last_os_error());
    }
    let (mut pages, mut zero) = (0, true);
    for start in (0..len).step_by(MIB as usize) {
        for at in (start..start + PAGE).step_by(8) {
            // SAFETY: `at + 8 <= len`: buffers are whole MiB, and the map is page aligned.
            zero &= unsafe { map.cast::<u8>().add(at).cast::<u64>().read_volatile() } == 0;
        }
        pages += 1;
    }
    // SAFETY: exactly the mapping made above.
    unsafe { libc::munmap(map, len) };
    Ok((pages, zero))
}

fn amd(node: &Path, reserve: u64, chunk: u64) -> std::io::Result<(Outcome, u64, u64, String)> {
    let card = OpenOptions::new().read(true).write(true).open(node)?;
    let before = memory(&card)?;
    // CPU-visible memory only: the rest cannot be read back.
    let free = |m: &Memory| {
        m.visible
            .usable
            .saturating_sub(m.visible.used)
            .min(m.vram.usable.saturating_sub(m.vram.used))
    };
    let hidden = before.vram.total.saturating_sub(before.visible.total) / MIB;
    let (mut now, mut checked, mut clean) = (before, 0, true);
    let mut buffers = Vec::new();
    while free(&now) >= reserve + chunk {
        let Ok(handle) = take(&card, chunk) else {
            break;
        };
        let after = memory(&card)?;
        // The driver falls back to system memory when it finds no room.
        if after.vram.used < now.vram.used + chunk / 2 {
            break;
        }
        now = after;
        buffers.push(handle);
    }
    for handle in &buffers {
        let (pages, zero) = sample(&card, *handle, chunk)?;
        checked += pages * PAGE as u64 / 1024;
        clean &= zero;
    }
    let taken = buffers.len() as u64 * chunk / MIB;
    let mut detail = format!(
        "{} MiB was free, {} MiB kept in reserve",
        free(&before) / MIB,
        reserve / MIB
    );
    if hidden > 0 {
        detail += &format!("; {hidden} MiB the processor cannot read was not wiped");
    }
    let outcome = match (clean, taken) {
        (false, _) => Outcome::Failed,
        (true, 0) => Outcome::NothingFree,
        _ => Outcome::Wiped,
    };
    if !clean {
        detail += "; memory handed out by the driver still held data";
    }
    Ok((outcome, taken, checked, detail))
}

/// Whether /proc/driver/nvidia/params leaves the driver's scrub-on-free on (its default).
fn nvidia_clears(params: &str) -> bool {
    !params.to_lowercase().contains("rmdisablescrubonfree=1")
        && !params.to_lowercase().contains("rmdisablescrubonfree=0x1")
}

fn cards(sys: &Path) -> Vec<(PathBuf, String)> {
    let mut out: Vec<_> = std::fs::read_dir(sys)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("renderD"))
        .filter_map(|e| {
            let driver = std::fs::canonicalize(e.path().join("device/driver")).ok()?;
            let name = driver.file_name()?.to_string_lossy().into_owned();
            Some((Path::new("/dev/dri").join(e.file_name()), name))
        })
        .collect();
    out.sort();
    out
}

/// Which driver each GPU uses and whether we can wipe it, without touching it.
pub fn gpus() -> Vec<(String, String)> {
    cards(Path::new("/sys/class/drm"))
        .into_iter()
        .map(|(node, driver)| (node.display().to_string(), driver))
        .collect()
}

pub fn driver_note(driver: &str) -> (Outcome, String) {
    match driver {
        "nvidia" => match std::fs::read_to_string("/proc/driver/nvidia/params") {
            Ok(p) if nvidia_clears(&p) => (
                Outcome::DriverClears,
                "the NVIDIA driver clears memory when it is freed".into(),
            ),
            Ok(_) => (
                Outcome::Failed,
                "the NVIDIA driver's clearing of freed memory is switched off".into(),
            ),
            Err(e) => (
                Outcome::Failed,
                format!("the NVIDIA driver's settings could not be read: {e}"),
            ),
        },
        // WSL's virtual GPU hangs off the kernel's bus for devices with no hardware behind them.
        "faux_driver" => (
            Outcome::HostOwns,
            "a virtual GPU: its memory belongs to the machine that hosts this system".into(),
        ),
        other => (
            Outcome::NotCovered,
            format!("no wipe method for the {other} driver"),
        ),
    }
}

fn exit_code(gpus: &[Gpu]) -> i32 {
    let any = |o| gpus.iter().any(|g| g.outcome == o);
    if any(Outcome::Failed) {
        1
    } else if gpus.is_empty() || any(Outcome::NotCovered) || any(Outcome::HostOwns) {
        3
    } else {
        0
    }
}

pub fn run(doc: &toml::Value, force: bool, json: bool) -> Result<i32, String> {
    let t = table(doc, AT)?;
    if !flag(t, AT, "enable")? && !force {
        println!("[gpu-wipe] off ([security.gpu_wipe].enable): nothing was wiped");
        return Ok(0);
    }
    let size = |key: &str| {
        t.get(key)
            .and_then(toml::Value::as_integer)
            .and_then(|n| u64::try_from(n).ok())
            .filter(|n| *n > 0)
            .map(|n| n * MIB)
            .ok_or_else(|| format!("[{AT}].{key} is not a number of MiB above 0"))
    };
    let (reserve, chunk) = (size("reserve_mib")?, size("chunk_mib")?);
    let report: Vec<Gpu> = cards(Path::new("/sys/class/drm"))
        .into_iter()
        .map(|(node, driver)| {
            let (outcome, wiped_mib, checked_kib, detail) = if driver == "amdgpu" {
                amd(&node, reserve, chunk)
                    .unwrap_or_else(|e| (Outcome::Failed, 0, 0, format!("the wipe failed: {e}")))
            } else {
                let (outcome, detail) = driver_note(&driver);
                (outcome, 0, 0, detail)
            };
            Gpu {
                device: node.display().to_string(),
                driver,
                outcome,
                wiped_mib,
                checked_kib,
                detail,
            }
        })
        .collect();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else if report.is_empty() {
        println!("[gpu-wipe] no GPU found: nothing was wiped");
    }
    for g in report.iter().filter(|_| !json) {
        println!(
            "[gpu-wipe] {} ({}) {:?}: {} MiB wiped, {} KiB read back; {}",
            g.device, g.driver, g.outcome, g.wiped_mib, g.checked_kib, g.detail
        );
    }
    Ok(exit_code(&report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_match_the_kernel_header() {
        // DRM_IOCTL_AMDGPU_GEM_CREATE, _GEM_MMAP and _INFO as the C header expands them.
        assert_eq!(request(3, 0, 32), 0xc020_6440);
        assert_eq!(request(3, 1, 8), 0xc008_6441);
        assert_eq!(request(1, 5, std::mem::size_of::<Info>()), 0x4020_6445);
        assert_eq!(std::mem::size_of::<Memory>(), 96);
    }

    #[test]
    fn nothing_wiped_is_never_a_success_story() {
        let gpu = |outcome| Gpu {
            device: String::new(),
            driver: String::new(),
            outcome,
            wiped_mib: 0,
            checked_kib: 0,
            detail: String::new(),
        };
        assert_eq!(exit_code(&[]), 3);
        assert_eq!(
            exit_code(&[gpu(Outcome::Wiped), gpu(Outcome::NotCovered)]),
            3
        );
        assert_eq!(
            exit_code(&[gpu(Outcome::NotCovered), gpu(Outcome::Failed)]),
            1
        );
        assert_eq!(
            exit_code(&[gpu(Outcome::Wiped), gpu(Outcome::DriverClears)]),
            0
        );
        assert_eq!(driver_note("i915").0, Outcome::NotCovered);
        assert_eq!(driver_note("faux_driver").0, Outcome::HostOwns);
        assert_eq!(exit_code(&[gpu(Outcome::HostOwns)]), 3);
    }

    #[test]
    fn a_switched_off_nvidia_scrub_is_seen() {
        assert!(nvidia_clears("RegistryDwords: \"\"\n"));
        assert!(!nvidia_clears(
            "RegistryDwords: \"RMDisableScrubOnFree=1\"\n"
        ));
    }
}
