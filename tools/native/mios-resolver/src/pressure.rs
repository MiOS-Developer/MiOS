// AI-hint: GPU engine time and host stall samplers (tasks 3892, 3893): DRM fdinfo counters deduplicated by device and
//          client, and /proc/pressure totals, each turned into a share of the time between two samples. What could not
//          be measured is None, never 0. Reads below a given proc root; the caller owns the thread and the interval.
// AI-related: src/mios-rs/miosd/src/framerate.rs, tools/native/mios-resolver/src/framerate.rs,
// AI-related: tools/native/mios-resolver/src/render_view.rs, usr/share/doc/mios/framerate.md
//! A daemon of one account can only read that account's fdinfo, so `GpuLoad` covers the clients it can see.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Walk every process for DRM descriptors on each Nth sample only; the samples between re-read the known ones.
const RESCAN_EVERY: u32 = 10;

/// One DRM client: its device and the kernel's client id. Several descriptors can name the same client.
type Client = (String, u64);

#[derive(Clone, Debug, Default, PartialEq)]
struct Counters {
    /// engine -> busy nanoseconds since the client opened the device
    busy_ns: BTreeMap<String, u64>,
    /// engine -> number of identical engines behind it (absent = 1)
    capacity: BTreeMap<String, u64>,
}

/// None for a descriptor that is not a DRM client or has no engine times (a driver that only reports cycles).
fn parse_fdinfo(text: &str) -> Option<(Client, Counters)> {
    let (mut device, mut driver, mut id) = (None, None, None);
    let mut c = Counters::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key {
            "drm-pdev" => device = Some(value.to_owned()),
            "drm-driver" => driver = Some(value.to_owned()),
            "drm-client-id" => id = value.parse().ok(),
            _ => {
                if let Some(engine) = key.strip_prefix("drm-engine-capacity-") {
                    if let Some(n) = value.parse().ok().filter(|n| *n > 0) {
                        c.capacity.insert(engine.to_owned(), n);
                    }
                } else if let Some(engine) = key.strip_prefix("drm-engine-") {
                    if let Some(ns) = value.strip_suffix(" ns").and_then(|v| v.parse().ok()) {
                        c.busy_ns.insert(engine.to_owned(), ns);
                    }
                }
            }
        }
    }
    (!c.busy_ns.is_empty()).then_some(((device.or(driver)?, id?), c))
}

/// device -> engine -> share of one interval, 0..=1
pub type GpuLoad = BTreeMap<String, BTreeMap<String, f64>>;

/// Engine shares from two samples. A client counts only when it is in both and no counter went back, so a new client or
/// a reset never appears as a burst.
fn gpu_load(
    before: &BTreeMap<Client, Counters>,
    after: &BTreeMap<Client, Counters>,
    elapsed: Duration,
) -> Option<GpuLoad> {
    let mut sums: BTreeMap<(&str, &str), (u64, u64)> = BTreeMap::new();
    for (client, now) in after {
        let Some(old) = before.get(client) else {
            continue;
        };
        if old
            .busy_ns
            .iter()
            .any(|(e, ns)| now.busy_ns.get(e).is_none_or(|n| n < ns))
        {
            continue;
        }
        for (engine, ns) in &now.busy_ns {
            let Some(was) = old.busy_ns.get(engine) else {
                continue;
            };
            let sum = sums.entry((&client.0, engine)).or_default();
            sum.0 = sum.0.saturating_add(ns - was);
            sum.1 = sum.1.max(now.capacity.get(engine).copied().unwrap_or(1));
        }
    }
    let span = elapsed.as_nanos() as f64;
    if sums.is_empty() || span <= 0.0 {
        return None;
    }
    let mut out = GpuLoad::new();
    for ((device, engine), (busy, capacity)) in sums {
        out.entry(device.to_owned()).or_default().insert(
            engine.to_owned(),
            (busy as f64 / (span * capacity as f64)).clamp(0.0, 1.0),
        );
    }
    Some(out)
}

/// The share of an interval in which some task, or every task, waited for the resource.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stall {
    pub some: f64,
    /// None where the kernel has no such line
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full: Option<f64>,
}

/// The `total=` microseconds of the `some` and `full` lines.
fn parse_psi(text: &str) -> Option<(u64, Option<u64>)> {
    let total = |kind: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(kind)?.strip_prefix(' '))?
            .split_whitespace()
            .find_map(|f| f.strip_prefix("total="))?
            .parse()
            .ok()
    };
    Some((total("some")?, total("full")))
}

fn stall(
    before: (u64, Option<u64>),
    after: (u64, Option<u64>),
    elapsed: Duration,
) -> Option<Stall> {
    let span = elapsed.as_micros() as f64;
    let share = |a: u64, b: u64| {
        b.checked_sub(a)
            .filter(|_| span > 0.0)
            .map(|d| (d as f64 / span).clamp(0.0, 1.0))
    };
    Some(Stall {
        some: share(before.0, after.0)?,
        full: before.1.zip(after.1).and_then(|(a, b)| share(a, b)),
    })
}

/// What one interval measured. None = unknown.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    pub gpu: Option<GpuLoad>,
    pub cpu: Option<Stall>,
    pub memory: Option<Stall>,
    pub io: Option<Stall>,
}

#[derive(Default)]
struct Sample {
    clients: BTreeMap<Client, Counters>,
    psi: [Option<(u64, Option<u64>)>; 3],
}

/// Keeps the previous sample and the descriptors found by the last walk.
pub struct Sampler {
    proc_root: PathBuf,
    known: Vec<PathBuf>,
    count: u32,
    last: Option<Sample>,
}

impl Sampler {
    /// `proc_root` is `/proc`.
    pub fn new(proc_root: &Path) -> Sampler {
        Sampler {
            proc_root: proc_root.to_owned(),
            known: Vec::new(),
            count: 0,
            last: None,
        }
    }

    fn walk(&self) -> Vec<PathBuf> {
        let entries = |p: &Path| std::fs::read_dir(p).into_iter().flatten().flatten();
        entries(&self.proc_root)
            .filter(|p| p.file_name().to_string_lossy().parse::<u32>().is_ok())
            .flat_map(|p| {
                let info = p.path().join("fdinfo");
                entries(&p.path().join("fd"))
                    .filter(|fd| {
                        std::fs::read_link(fd.path()).is_ok_and(|t| t.starts_with("/dev/dri"))
                    })
                    .map(|fd| info.join(fd.file_name()))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// Take a sample `elapsed` after the previous one. The first sample measures nothing.
    pub fn sample(&mut self, elapsed: Duration) -> Reading {
        if self.count.is_multiple_of(RESCAN_EVERY) {
            self.known = self.walk();
        }
        self.count = self.count.wrapping_add(1);
        let now = Sample {
            clients: self
                .known
                .iter()
                .filter_map(|p| parse_fdinfo(&std::fs::read_to_string(p).ok()?))
                .collect(),
            psi: ["cpu", "memory", "io"].map(|r| {
                parse_psi(&std::fs::read_to_string(self.proc_root.join("pressure").join(r)).ok()?)
            }),
        };
        let reading = match &self.last {
            None => Reading::default(),
            Some(old) => {
                let psi = |i: usize| stall(old.psi[i]?, now.psi[i]?, elapsed);
                Reading {
                    gpu: gpu_load(&old.clients, &now.clients, elapsed),
                    cpu: psi(0),
                    memory: psi(1),
                    io: psi(2),
                }
            }
        };
        self.last = Some(now);
        reading
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    fn info(id: u64, gfx: u64) -> String {
        format!("pos:\t0\ndrm-driver:\tamdgpu\ndrm-pdev:\t0000:0b:00.0\ndrm-client-id:\t{id}\ndrm-engine-gfx:\t{gfx} ns\ndrm-engine-capacity-gfx:\t1\ndrm-memory-vram:\t10 KiB\n")
    }

    fn clients(rows: &[(u64, u64)]) -> BTreeMap<Client, Counters> {
        rows.iter()
            .filter_map(|(id, ns)| parse_fdinfo(&info(*id, *ns)))
            .collect()
    }

    fn gfx(before: &[(u64, u64)], after: &[(u64, u64)]) -> Option<f64> {
        gpu_load(&clients(before), &clients(after), SECOND).map(|l| l["0000:0b:00.0"]["gfx"])
    }

    #[test]
    fn shared_clients_count_once_and_resets_and_newcomers_not_at_all() {
        // client 1 is seen through two descriptors
        assert_eq!(
            gfx(&[(1, 0), (1, 0)], &[(1, 250_000_000), (1, 250_000_000)]),
            Some(0.25)
        );
        assert_eq!(
            gfx(&[(1, 0), (2, 0)], &[(1, 250_000_000), (2, 250_000_000)]),
            Some(0.5)
        );
        assert_eq!(
            gfx(&[(1, 0), (2, 900)], &[(1, 250_000_000), (2, 100)]),
            Some(0.25)
        );
        assert_eq!(gfx(&[(1, 0)], &[(1, 0), (9, 900_000_000)]), Some(0.0));
        assert_eq!(
            gfx(&[(1, 900)], &[(1, 100)]),
            None,
            "only a reset: unknown, not idle"
        );
        assert_eq!(gfx(&[], &[]), None);
        assert!(gpu_load(&clients(&[(1, 0)]), &clients(&[(1, 5)]), Duration::ZERO).is_none());
    }

    #[test]
    fn capacity_divides_and_foreign_descriptors_are_ignored() {
        let two = |ns| {
            [parse_fdinfo(&info(1, ns).replace("capacity-gfx:\t1", "capacity-gfx:\t2")).unwrap()]
                .into_iter()
                .collect()
        };
        let load = gpu_load(&two(0), &two(1_000_000_000), SECOND).unwrap();
        assert_eq!(load["0000:0b:00.0"]["gfx"], 0.5);
        assert!(parse_fdinfo("pos:\t0\nflags:\t02\n").is_none());
        assert!(parse_fdinfo("drm-driver:\txe\ndrm-client-id:\t3\ndrm-cycles-rcs:\t5\n").is_none());
    }

    #[test]
    fn stalls_are_deltas_and_unreadable_is_unknown() {
        let a = parse_psi("some avg10=0.00 avg60=0.00 avg300=0.00 total=100\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=40\n").unwrap();
        assert_eq!(a, (100, Some(40)));
        let s = stall(a, (200_100, Some(100_040)), SECOND).unwrap();
        assert_eq!((s.some, s.full), (0.2, Some(0.1)));
        assert_eq!(
            stall((5, None), (4, None), SECOND),
            None,
            "a counter that went back"
        );
        assert_eq!(stall((5, None), (5, None), SECOND).unwrap().full, None);
        assert!(parse_psi("garbage").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_sampler_reads_a_proc_tree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for d in ["7/fd", "7/fdinfo", "pressure"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::os::unix::fs::symlink("/dev/dri/renderD128", root.join("7/fd/3")).unwrap();
        std::os::unix::fs::symlink("/dev/null", root.join("7/fd/4")).unwrap();
        std::fs::write(root.join("7/fdinfo/4"), info(2, 0)).unwrap();
        let write = |ns: u64, us: u64| {
            std::fs::write(root.join("7/fdinfo/3"), info(1, ns)).unwrap();
            std::fs::write(
                root.join("pressure/io"),
                format!("some avg10=0 total={us}\n"),
            )
            .unwrap();
        };
        let mut s = Sampler::new(root);
        write(0, 0);
        assert_eq!(s.sample(Duration::ZERO), Reading::default());
        assert_eq!(s.known.len(), 1, "only the DRM descriptor is read");
        write(500_000_000, 250_000);
        let r = s.sample(SECOND);
        assert_eq!(r.gpu.unwrap()["0000:0b:00.0"]["gfx"], 0.5);
        assert_eq!(r.io.unwrap().some, 0.25);
        assert_eq!(
            (r.cpu, r.memory),
            (None, None),
            "no file: unknown, not zero pressure"
        );
    }
}
