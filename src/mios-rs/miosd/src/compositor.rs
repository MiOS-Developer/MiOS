// AI-hint: miosd compositor -- keeps every compositor MiOS runs smooth on a busy machine ([desktop.compositor]; system
//          service mios-compositor.service). It finds the compositors by program file, gives the threads that draw a
//          low real-time priority (round robin, reset on fork: what they start is normal again), pins them to the
//          fewest cores their measured load needs (plan.rs). A thread that never sleeps loses the priority until it
//          does. `memory` lets programs outside the sessions lose their graphics memory first. Stopping undoes it all.
//          Affinity is inherited and has no reset on fork, so a compositor that starts programs is pinned only while its
//          fork guard is loaded (usr/share/mios/hyprland/plugins/mios-pacing/fork_guard.hpp).
// AI-related: src/mios-rs/miosd/src/compositor/plan.rs, usr/share/mios/mios.toml,
// AI-related: usr/lib/systemd/system/mios-compositor.service, usr/share/mios/hyprland/plugins/mios-pacing

mod plan;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use plan::{Config, Core, Pin, Sizer};
use tokio::signal::unix::{signal, SignalKind};

/// How a compositor says that what it starts is not pinned with it (fork_guard.hpp maps a memory file of this name).
const GUARD: &str = "/memfd:mios-fork-guard";
const STATE: &str = "/run/mios/compositor/state.json";
const CGROUP: &str = "/sys/fs/cgroup";
/// Graphics memory that programs outside the sessions must not take as long as they have some themselves.
const SESSIONS: &str = "/sys/fs/cgroup/user.slice/dmem.low";
/// New compositors are looked for this often.
const SCAN: Duration = Duration::from_secs(2);
/// A thread draws when it woke up often in this many measurements in a row.
const STEADY: u32 = 4;
/// A thread that ran away stays at normal priority this long.
const CALM_S: f64 = 10.0;

#[derive(clap::Subcommand, Debug)]
pub enum CompositorCommand {
    /// Run the service (mios-compositor.service): priority and cores of the running compositors
    Serve,
    /// Let AI models and other programs outside the sessions lose their graphics memory first (root, once per start)
    Memory {
        /// Back to normal
        #[arg(long)]
        off: bool,
    },
    /// What the service measured and set for each running compositor
    Status {
        #[arg(long)]
        json: bool,
    },
}

pub async fn run(cmd: &CompositorCommand) -> Result<(), String> {
    match cmd {
        CompositorCommand::Serve => serve().await,
        CompositorCommand::Memory { off } => memory(*off),
        CompositorCommand::Status { json } => status(*json),
    }
}

fn log(msg: &str) {
    eprintln!("[miosd compositor] {msg}");
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

/// The numeric entries of a /proc directory.
fn ids(path: impl AsRef<Path>) -> Vec<i32> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .collect()
}

// ---------------------------------------------------------------- scheduler calls
// The scheduler policy is set by system call: musl, which MiOS programs are built with, has only a stub for it.

fn affinity(tid: i32) -> io::Result<Vec<usize>> {
    // SAFETY: the set is a plain bit array that the kernel fills; its size is passed along.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        if libc::sched_getaffinity(tid, size_of::<libc::cpu_set_t>(), &mut set) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((0..libc::CPU_SETSIZE as usize)
            .filter(|c| libc::CPU_ISSET(*c, &set))
            .collect())
    }
}

fn set_affinity(tid: i32, cpus: &[usize]) -> io::Result<()> {
    // SAFETY: as above; every index is below CPU_SETSIZE because affinity() and cpu_list() produced it.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        for c in cpus.iter().filter(|c| **c < libc::CPU_SETSIZE as usize) {
            libc::CPU_SET(*c, &mut set);
        }
        if libc::sched_setaffinity(tid, size_of::<libc::cpu_set_t>(), &set) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Real-time priority `priority` (0 = normal), reset on fork: programs and threads it starts begin at normal priority.
fn set_priority(tid: i32, priority: i32) -> io::Result<()> {
    let policy = if priority > 0 {
        libc::SCHED_RR
    } else {
        libc::SCHED_OTHER
    } | libc::SCHED_RESET_ON_FORK;
    // SAFETY: the kernel reads one int, the priority.
    let r = unsafe { libc::syscall(libc::SYS_sched_setscheduler, tid, policy, &priority) };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The real-time priority of a thread; None = it has none.
fn real_time(tid: i32) -> Option<i32> {
    let mut priority: libc::c_int = 0;
    // SAFETY: the kernel writes one int, the priority; it is 0 for every policy that is not real-time.
    let r = unsafe { libc::syscall(libc::SYS_sched_getparam, tid, &mut priority) };
    (r == 0 && priority > 0).then_some(priority)
}

// ---------------------------------------------------------------- the machine

/// The cores `allowed` covers, without the ones the kernel keeps free for virtual machines.
fn cores(allowed: &[usize], own: i32) -> Vec<Core> {
    let sys = Path::new("/sys/devices/system/cpu");
    let isolated = plan::cpu_list(&read(sys.join("isolated")));
    let (irqs, graphics) = plan::interrupts(&read("/proc/interrupts"));
    let mut taken: BTreeSet<usize> = graphics
        .iter()
        .flat_map(|i| plan::cpu_list(&read(format!("/proc/irq/{i}/effective_affinity_list"))))
        .collect();
    taken.extend(bound_real_time(own, allowed.len()));
    let speed = |c: usize| -> u64 {
        let d = sys.join(format!("cpu{c}"));
        [d.join("cpu_capacity"), d.join("cpufreq/cpuinfo_max_freq")]
            .iter()
            .find_map(|p| read(p).trim().parse().ok())
            .unwrap_or(0)
    };
    let top = allowed.iter().map(|c| speed(*c)).max().unwrap_or(0);
    let mut seen = BTreeSet::new();
    allowed
        .iter()
        .filter_map(|c| {
            let d = sys.join(format!("cpu{c}"));
            let mut cpus = plan::cpu_list(&read(d.join("topology/thread_siblings_list")));
            if cpus.is_empty() {
                cpus.push(*c);
            }
            if !seen.insert(cpus[0]) {
                return None;
            }
            cpus.retain(|x| allowed.contains(x) && !isolated.contains(x));
            Some(Core {
                fast: speed(*c) * 10 >= top * 9,
                cache: plan::cpu_list(&read(d.join("cache/index3/shared_cpu_list")))
                    .first()
                    .copied()
                    .unwrap_or(0),
                taken: cpus.iter().any(|x| taken.contains(x)),
                interrupts: cpus.iter().filter_map(|x| irqs.get(x)).sum(),
                cpus,
            })
        })
        .filter(|c| !c.cpus.is_empty())
        .collect()
}

/// Hardware threads that real-time threads of other programs are bound to. Unbound ones move out of the way by
/// themselves, and the kernel's own ones are on every core or counted as interrupts.
fn bound_real_time(own: i32, all: usize) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    for pid in ids("/proc").into_iter().filter(|p| *p != own) {
        for tid in ids(format!("/proc/{pid}/task")) {
            if real_time(tid).is_none() {
                continue;
            }
            let comm = read(format!("/proc/{tid}/comm"));
            if ["migration/", "idle_inject/", "irq/", "watchdog"]
                .iter()
                .any(|k| comm.starts_with(k))
            {
                continue;
            }
            match affinity(tid) {
                Ok(a) if a.len() * 4 <= all => out.extend(a),
                _ => {}
            }
        }
    }
    out
}

/// Whether a process runs exactly this program file. Its path alone proves nothing: anybody can mount another program
/// there for themselves. A compositor that an update replaced while it runs is taken up again at the next login.
fn runs(pid: i32, path: &str) -> bool {
    let file = |p: &str| fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    file(path).is_some_and(|f| file(&format!("/proc/{pid}/exe")) == Some(f))
}

/// When a process started, in kernel ticks: tells a reused process id apart.
fn started(pid: i32) -> Option<u64> {
    read(format!("/proc/{pid}/stat"))
        .rsplit_once(") ")?
        .1
        .split(' ')
        .nth(19)?
        .parse()
        .ok()
}

// ---------------------------------------------------------------- one compositor

#[derive(Clone, Copy, Default)]
struct Usage {
    run: u64,
    wait: u64,
    slices: u64,
}

struct Thread {
    last: Usage,
    /// measurements in a row in which it woke up as often as a drawing thread
    steady: u32,
    draws: bool,
    busy_since: Option<(f64, u64)>,
}

struct Compositor {
    pid: i32,
    start: u64,
    path: String,
    pin: Pin,
    /// the hardware threads it had before it was pinned, and everything it starts gets
    home: Vec<usize>,
    threads: BTreeMap<i32, Thread>,
    group: BTreeSet<i32>,
    sizer: Sizer,
    cpus: Option<Vec<usize>>,
    pinnable: bool,
    priority: bool,
    refused: bool,
    normal_until: f64,
    busy: f64,
    peak: f64,
    waited: f64,
}

impl Compositor {
    fn new(pid: i32, path: &str, pin: Pin, priority: i32) -> Option<Compositor> {
        let start = started(pid)?;
        let mut home = affinity(pid).ok()?;
        // It has the priority already: this service crashed and may have left it pinned. Its parent never is.
        if priority > 0 && real_time(pid) == Some(priority) {
            home.extend(affinity(parent(pid)).unwrap_or_default());
            home.sort_unstable();
            home.dedup();
            for tid in ids(format!("/proc/{pid}/task")) {
                let _ = set_affinity(tid, &home);
            }
        }
        Some(Compositor {
            pid,
            start,
            path: path.to_owned(),
            pin,
            home,
            threads: BTreeMap::new(),
            group: BTreeSet::new(),
            sizer: Sizer::default(),
            cpus: None,
            pinnable: false,
            priority: false,
            refused: false,
            normal_until: 0.0,
            busy: 0.0,
            peak: 0.0,
            waited: 0.0,
        })
    }

    fn may_pin(&self) -> bool {
        match self.pin {
            Pin::Never => false,
            Pin::Guard => read(format!("/proc/{}/maps", self.pid)).contains(GUARD),
            Pin::Started => !children(self.pid).is_empty(),
        }
    }

    /// One measurement and what follows from it. `now` and `dt` in seconds.
    fn tick(&mut self, c: &Config, now: f64, dt: f64) {
        let tids = ids(format!("/proc/{}/task", self.pid));
        self.threads.retain(|t, _| tids.contains(t));
        let (mut busy, mut wait) = (0u64, 0u64);
        for tid in tids {
            let text = read(format!("/proc/{}/task/{tid}/schedstat", self.pid));
            let mut f = text.split_whitespace().map(|x| x.parse().unwrap_or(0));
            let u = Usage {
                run: f.next().unwrap_or(0),
                wait: f.next().unwrap_or(0),
                slices: f.next().unwrap_or(0),
            };
            let known = self.threads.contains_key(&tid);
            let t = self.threads.entry(tid).or_insert(Thread {
                last: u,
                steady: 0,
                draws: tid == self.pid,
                busy_since: None,
            });
            let (run, waited, slices) = (
                u.run.saturating_sub(t.last.run),
                u.wait.saturating_sub(t.last.wait),
                u.slices.saturating_sub(t.last.slices),
            );
            t.last = u;
            // A thread that works in step with the screen keeps waking up; shader compilers and loaders stop again.
            t.steady = if slices as f64 >= c.wakeups_per_s * dt {
                t.steady + 1
            } else {
                0
            };
            t.draws |= t.steady >= STEADY;
            if !known && !t.draws {
                if let Some(cpus) = &self.cpus {
                    free_thread(tid, cpus, &self.home); // started by a pinned thread
                }
            }
            if t.draws {
                busy += run;
                wait += waited;
            }
            // Runs all the time and never sleeps: nothing else, not even the kernel's work, would get this core.
            // The kernel gives ordinary programs 5% of the core even then.
            if t.draws && self.priority && run as f64 >= 0.9e9 * dt {
                let slept = voluntary(self.pid, tid);
                match t.busy_since {
                    Some((since, n)) if n == slept => {
                        if (now - since) * 1000.0 >= c.runaway_ms {
                            self.normal_until = now + CALM_S;
                        }
                    }
                    _ => t.busy_since = Some((now - dt, slept)),
                }
            } else {
                t.busy_since = None;
            }
        }
        self.busy = busy as f64 / 1e9 / dt;
        self.waited = wait as f64 / 1e9 / dt;
        self.peak = self.peak.max(self.busy);

        // A compositor that draws with the processor (no graphics card) would otherwise take the whole machine.
        if self.priority && self.busy * 100.0 > (self.home.len() * c.max_share_pct) as f64 {
            self.normal_until = now + CALM_S;
        }
        if now < self.normal_until {
            if self.priority {
                log(&format!(
                    "{} ({}) takes too much of the processor ({:.0}% of one thread): normal priority for now",
                    self.path,
                    self.pid,
                    self.busy * 100.0
                ));
                self.release(c.priority);
            }
            return;
        }
        let mut ok = true;
        for (tid, _) in self
            .threads
            .iter()
            .filter(|(_, t)| t.draws && c.priority > 0)
        {
            // Threads that have a real-time priority of their own (a driver's, gnome-shell's) keep it.
            if real_time(*tid).is_none() {
                if let Err(e) = set_priority(*tid, c.priority) {
                    if e.raw_os_error() != Some(libc::ESRCH) {
                        ok = false;
                        if !std::mem::replace(&mut self.refused, true) {
                            log(&format!("{} ({}): no priority: {e}", self.path, self.pid));
                        }
                    }
                }
            }
        }
        self.priority = ok && c.priority > 0;

        // Refused priority: a pinned compositor would wait for whatever else runs on its core.
        let want = if c.pin && ok && self.pinnable {
            let step = 1 + usize::from(smt());
            let before = self.sizer.threads;
            let n = self.sizer.update(c, now, self.busy, self.waited, step);
            if n == before && self.cpus.is_some() {
                self.cpus.clone()
            } else if n == before {
                None // more than its share of this machine: unpinned until the load changes
            } else {
                plan::choose(
                    &cores(&self.home, self.pid),
                    n,
                    c.max_share_pct,
                    self.cpus.as_deref().unwrap_or(&[]),
                )
            }
        } else {
            self.sizer = Sizer::default();
            None
        };
        self.apply(want);
    }

    fn apply(&mut self, mut want: Option<Vec<usize>>) {
        self.free_started(); // by the cores they inherited, so before those change
        let drawing: Vec<i32> = self
            .threads
            .iter()
            .filter(|(_, t)| t.draws)
            .map(|(t, _)| *t)
            .collect();
        let off = |cpus: &[usize]| -> Vec<i32> {
            drawing
                .iter()
                .copied()
                .filter(|t| affinity(*t).is_ok_and(|a| a != cpus))
                .collect()
        };
        if let Some(cpus) = &want {
            let wrong = off(cpus);
            // The guard goes when its plugin is unloaded, which frees the threads: look again before binding any.
            if !wrong.is_empty() && !self.may_pin() {
                self.pinnable = false;
                want = None;
            } else {
                for tid in wrong {
                    let _ = set_affinity(tid, cpus);
                }
            }
        }
        let changed = want != self.cpus;
        if changed && want.is_none() {
            for tid in off(&self.home) {
                let _ = set_affinity(tid, &self.home);
            }
        }
        if changed {
            log(&format!(
                "{} ({}): {} (load {:.0}% of one thread, waited {:.1}%)",
                self.path,
                self.pid,
                match &want {
                    Some(c) => format!("hardware threads {c:?}"),
                    None => "all cores".into(),
                },
                self.busy * 100.0,
                self.waited * 100.0
            ));
            self.cpus = want;
        }
    }

    /// Programs the compositor started without its guard noticing (posix_spawn) get every core back. They are in its
    /// control group, and their parent is the compositor or, once they lost theirs, a service manager outside the group.
    fn free_started(&mut self) {
        let Some(cpus) = self.cpus.clone() else {
            self.group.clear();
            return;
        };
        let now: BTreeSet<i32> = read(format!("{CGROUP}{}/cgroup.procs", cgroup(self.pid)))
            .lines()
            .filter_map(|p| p.parse().ok())
            .filter(|p| *p > 0 && *p != self.pid)
            .collect();
        for pid in now.difference(&self.group) {
            if affinity(*pid).is_ok_and(|a| a == cpus) && !now.contains(&parent(*pid)) {
                free_tree(*pid, &cpus, &self.home, 0);
            }
        }
        self.group = now;
    }

    /// Everything as it was before: every core, normal priority.
    fn release(&mut self, priority: i32) {
        self.apply(None);
        for tid in self
            .threads
            .iter()
            .filter(|(_, t)| t.draws)
            .map(|(t, _)| *t)
        {
            if real_time(tid) == Some(priority) {
                let _ = set_priority(tid, 0);
            }
        }
        self.priority = false;
        self.sizer = Sizer::default();
    }
}

fn smt() -> bool {
    read("/sys/devices/system/cpu/smt/active").trim() == "1"
}

fn status_field(path: String, key: &str) -> Option<u64> {
    read(path)
        .lines()
        .find_map(|l| l.strip_prefix(key)?.trim().parse().ok())
}

fn voluntary(pid: i32, tid: i32) -> u64 {
    status_field(
        format!("/proc/{pid}/task/{tid}/status"),
        "voluntary_ctxt_switches:",
    )
    .unwrap_or(0)
}

fn parent(pid: i32) -> i32 {
    status_field(format!("/proc/{pid}/status"), "PPid:").map_or(0, |p| p as i32)
}

/// The control group of a process, "/user.slice/..."; "" for the root group.
fn cgroup(pid: i32) -> String {
    read(format!("/proc/{pid}/cgroup"))
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .unwrap_or("")
        .trim_end_matches('/')
        .to_owned()
}

fn children(pid: i32) -> Vec<i32> {
    ids(format!("/proc/{pid}/task"))
        .iter()
        .flat_map(|t| {
            read(format!("/proc/{pid}/task/{t}/children"))
                .split_whitespace()
                .filter_map(|c| c.parse().ok())
                .collect::<Vec<i32>>()
        })
        .collect()
}

fn free_thread(tid: i32, pinned: &[usize], home: &[usize]) {
    if affinity(tid).is_ok_and(|a| a == pinned) {
        let _ = set_affinity(tid, home);
    }
}

fn free_tree(pid: i32, pinned: &[usize], home: &[usize], depth: u32) {
    for tid in ids(format!("/proc/{pid}/task")) {
        free_thread(tid, pinned, home);
    }
    if depth < 16 {
        for c in children(pid) {
            free_tree(c, pinned, home, depth + 1);
        }
    }
}

// ---------------------------------------------------------------- graphics memory

/// When a card is full, programs outside user.slice (AI models) lose their memory there before the sessions do. The
/// kernel protects a control group only while all of it uses no more than the protected amount, so this covers the
/// sessions as a whole. It is a preference (dmem.low): nothing is refused memory because of it. Memory counts for the
/// group it was allocated in, so this runs before the first login. systemd does not manage this controller.
fn memory(off: bool) -> Result<(), String> {
    let pct = match settings() {
        Ok(Some(c)) if !off => c.gpu_memory_pct,
        _ => 0,
    };
    if pct > 0 {
        let _ = fs::write(format!("{CGROUP}/cgroup.subtree_control"), "+dmem");
    }
    for line in read(format!("{CGROUP}/dmem.capacity")).lines() {
        if let Some((region, Ok(total))) = line.rsplit_once(' ').map(|(r, n)| (r, n.parse::<u64>()))
        {
            // An older kernel or driver: nothing to protect with.
            let _ = fs::write(SESSIONS, format!("{region} {}", total / 100 * pct));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- the service

fn scan(c: &Config, list: &mut BTreeMap<i32, Compositor>) {
    list.retain(|pid, comp| started(*pid) == Some(comp.start));
    for pid in ids("/proc") {
        if list.contains_key(&pid) {
            continue;
        }
        let comm = read(format!("/proc/{pid}/comm"));
        let comm = comm.trim_end();
        // The kernel keeps 15 characters of the name, and a program can add to it.
        let named = |p: &plan::Program| {
            let base = p.path.rsplit('/').next().unwrap_or("");
            comm.starts_with(&base[..base.len().min(15)])
        };
        if let Some(p) = c.programs.iter().find(|p| named(p) && runs(pid, &p.path)) {
            if let Some(comp) = Compositor::new(pid, &p.path, p.pin, c.priority) {
                list.insert(pid, comp);
            }
        }
    }
}

fn report(list: &BTreeMap<i32, Compositor>) {
    let rows: Vec<_> = list
        .values()
        .map(|c| {
            serde_json::json!({
                "pid": c.pid, "program": c.path, "pin": c.pin, "priority": c.priority,
                "threads_that_draw": c.threads.values().filter(|t| t.draws).count(),
                "cpus": c.cpus, "busy_pct": (c.busy * 100.0).round(), "peak_pct": (c.peak * 100.0).round(),
                "waited_pct": (c.waited * 1000.0).round() / 10.0,
            })
        })
        .collect();
    let text = serde_json::json!({"compositors": rows}).to_string();
    let tmp = format!("{STATE}.new");
    if fs::write(&tmp, text + "\n").is_ok() {
        let _ = fs::rename(&tmp, STATE);
    }
}

fn settings() -> Result<Option<Config>, String> {
    let root = std::env::var_os("MIOS_ROOT").map_or_else(|| PathBuf::from("/"), PathBuf::from);
    Config::from_ssot(
        &mios_resolver::resolve_merged(Some(&root), false).map_err(|e| e.to_string())?,
    )
}

async fn serve() -> Result<(), String> {
    let Some(c) = settings()? else {
        log("[desktop.compositor] is off");
        return Ok(());
    };
    let mut stop = signal(SignalKind::terminate()).map_err(|e| e.to_string())?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(|e| e.to_string())?;
    let mut tick = tokio::time::interval(Duration::from_millis(c.interval_ms));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let (begin, mut last) = (Instant::now(), Instant::now());
    let mut scanned: Option<Instant> = None;
    let mut list = BTreeMap::new();
    log("serving");
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = stop.recv() => break,
            _ = interrupt.recv() => break,
        }
        if scanned.is_none_or(|t| t.elapsed() >= SCAN) {
            scan(&c, &mut list);
            for comp in list.values_mut() {
                comp.pinnable = comp.may_pin();
            }
            report(&list);
            scanned = Some(Instant::now());
        }
        let dt = last.elapsed().as_secs_f64();
        last = Instant::now();
        let now = begin.elapsed().as_secs_f64();
        for comp in list.values_mut() {
            comp.tick(&c, now, dt.max(0.001));
        }
    }
    for comp in list.values_mut() {
        comp.release(c.priority);
    }
    let _ = fs::remove_file(STATE);
    Ok(())
}

fn status(json: bool) -> Result<(), String> {
    let text = fs::read_to_string(STATE)
        .map_err(|e| format!("mios-compositor.service is not running ({STATE}: {e})"))?;
    if json {
        print!("{text}");
        return Ok(());
    }
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    for c in v["compositors"].as_array().into_iter().flatten() {
        println!(
            "{} ({}): {} priority, hardware threads {}, load {}% of one thread (peak {}%), waited {}%",
            c["program"].as_str().unwrap_or("?"),
            c["pid"],
            if c["priority"] == true { "high" } else { "normal" },
            if c["cpus"].is_null() { "all".into() } else { c["cpus"].to_string() },
            c["busy_pct"],
            c["peak_pct"],
            c["waited_pct"]
        );
    }
    print!(
        "graphics memory protected for the sessions:\n{}",
        read(SESSIONS)
    );
    Ok(())
}
