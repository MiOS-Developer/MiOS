// AI-hint: miosd compositor, pure part: the [desktop.compositor] settings, how many hardware threads a compositor needs
//          from its measured load, and which cores it gets. No system calls; the tests below run anywhere.
// AI-related: src/mios-rs/miosd/src/compositor.rs, usr/share/mios/mios.toml

use std::collections::{BTreeMap, BTreeSet};

use toml::Value;

/// When a compositor may be pinned. Affinity is inherited, so a pinned compositor must not start programs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Pin {
    /// Only while its fork guard is loaded: everything it starts gets all cores (Hyprland with mios-pacing).
    Guard,
    /// Once its one client runs (a kiosk compositor, which starts nothing afterwards).
    Started,
    /// Never: it starts programs itself and nothing would free them.
    Never,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub path: String,
    pub pin: Pin,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub priority: i32,
    pub pin: bool,
    pub interval_ms: u64,
    pub min_threads: usize,
    pub busy_pct: f64,
    pub wait_pct: f64,
    pub shrink_after_s: f64,
    pub max_share_pct: usize,
    pub runaway_ms: f64,
    pub wakeups_per_s: f64,
    pub gpu_memory_pct: u64,
    pub programs: Vec<Program>,
}

impl Config {
    /// Ok(None): [desktop.compositor] absent or disabled.
    pub fn from_ssot(doc: &Value) -> Result<Option<Config>, String> {
        let Some(t) = doc.get("desktop").and_then(|d| d.get("compositor")) else {
            return Ok(None);
        };
        let flag = |k: &str| {
            t.get(k)
                .and_then(Value::as_bool)
                .ok_or(format!("[desktop.compositor] {k} must be true or false"))
        };
        let num = |k: &str, lo: i64, hi: i64| {
            t.get(k)
                .and_then(Value::as_integer)
                .filter(|n| (lo..=hi).contains(n))
                .ok_or(format!(
                    "[desktop.compositor] {k} must be a whole number from {lo} to {hi}"
                ))
        };
        if !flag("enabled")? {
            return Ok(None);
        }
        let mut programs = Vec::new();
        for p in t
            .get("programs")
            .and_then(Value::as_array)
            .ok_or("[[desktop.compositor.programs]] is missing")?
        {
            let path = p
                .get("path")
                .and_then(Value::as_str)
                .filter(|s| s.starts_with('/'))
                .ok_or("[[desktop.compositor.programs]] needs an absolute path")?;
            let pin = match p.get("pin").and_then(Value::as_str) {
                Some("guard") => Pin::Guard,
                Some("started") => Pin::Started,
                Some("never") => Pin::Never,
                other => {
                    return Err(format!(
                        "{path}: pin must be guard, started or never, not {other:?}"
                    ))
                }
            };
            programs.push(Program {
                path: path.to_owned(),
                pin,
            });
        }
        Ok(Some(Config {
            // 1..9 stays below sound (real-time priority 10 and 20) and far below the kernel's own threads.
            priority: num("priority", 0, 9)? as i32,
            pin: flag("pin")?,
            interval_ms: num("interval_ms", 100, 5000)? as u64,
            min_threads: num("min_threads", 1, 64)? as usize,
            busy_pct: num("busy_pct", 10, 100)? as f64,
            wait_pct: num("wait_pct", 1, 100)? as f64,
            shrink_after_s: num("shrink_after_s", 1, 86400)? as f64,
            max_share_pct: num("max_share_pct", 1, 100)? as usize,
            runaway_ms: num("runaway_ms", 500, 60000)? as f64,
            wakeups_per_s: num("wakeups_per_s", 1, 1000)? as f64,
            gpu_memory_pct: num("gpu_memory_pct", 0, 100)? as u64,
            programs,
        }))
    }
}

/// How many hardware threads the compositor needs. It grows at once and shrinks after shrink_after_s of lower load.
/// A core that made it wait although it had priority was one too few: that size is kept for a while, longer each time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sizer {
    pub threads: usize,
    lower: Option<(f64, usize)>,
    waited: u32,
    floor: usize,
    floor_until: f64,
    hold: f64,
}

impl Sizer {
    /// `busy` and `wait`: hardware threads the drawing threads used and waited for since the last call (0.4 = 40% of
    /// one); `step`: hardware threads per core; `now` in seconds.
    pub fn update(&mut self, c: &Config, now: f64, busy: f64, wait: f64, step: usize) -> usize {
        let mut want = c
            .min_threads
            .max((busy * 100.0 / c.busy_pct).ceil() as usize);
        self.waited = if wait * 100.0 > c.wait_pct {
            self.waited + 1
        } else {
            0
        };
        // Two intervals in a row: one long interrupt is not a reason to take another core.
        if self.waited >= 2 && self.threads > 0 {
            self.waited = 0;
            self.hold = (self.hold * 2.0).clamp(c.shrink_after_s, 3600.0);
            self.floor = self.threads + step.max(1);
            self.floor_until = now + self.hold;
        }
        if now < self.floor_until {
            want = want.max(self.floor);
        }
        if want >= self.threads {
            self.threads = want;
            self.lower = None;
            return want;
        }
        let (since, peak) = self.lower.unwrap_or((now, 0));
        let peak = peak.max(want);
        self.lower = Some((since, peak));
        if now - since >= c.shrink_after_s {
            self.threads = peak;
            self.lower = None;
        }
        self.threads
    }
}

/// One core: its hardware threads and what speaks for or against it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Core {
    pub cpus: Vec<usize>,
    /// belongs to the fast cores of the processor
    pub fast: bool,
    /// cores with the same value share the last-level cache
    pub cache: usize,
    /// serves the graphics card's interrupt, or another real-time thread is bound to it
    pub taken: bool,
    /// interrupts served so far
    pub interrupts: u64,
}

/// The hardware threads for `threads`, as whole cores; None when that is more than max_share_pct of the cores (then
/// every core is better than a large fixed set). The cores in `now` are kept, so a compositor does not wander.
pub fn choose(
    cores: &[Core],
    threads: usize,
    max_share_pct: usize,
    now: &[usize],
) -> Option<Vec<usize>> {
    let mut left: Vec<&Core> = cores.iter().filter(|c| !c.cpus.is_empty()).collect();
    let mut cpus: Vec<usize> = Vec::new();
    let (mut used, mut cache) = (0usize, None);
    while cpus.len() < threads {
        let (i, best) = left.iter().enumerate().min_by_key(|(_, c)| {
            (
                !c.cpus.iter().all(|x| now.contains(x)),
                !c.fast,
                c.taken,
                cache.is_some_and(|k| k != c.cache),
                c.interrupts,
                std::cmp::Reverse(c.cpus[0]),
            )
        })?;
        cpus.extend(&best.cpus);
        cache.get_or_insert(best.cache);
        left.remove(i);
        used += 1;
    }
    (used * 100 <= max_share_pct * cores.len()).then(|| {
        cpus.sort_unstable();
        cpus
    })
}

/// "0-3,8" -> [0,1,2,3,8]
pub fn cpu_list(s: &str) -> Vec<usize> {
    let mut out = BTreeSet::new();
    for part in s.trim().split(',').filter(|p| !p.is_empty()) {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        if let (Ok(a), Ok(b)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
            out.extend(a..=b.min(a + 4096));
        }
    }
    out.into_iter().collect()
}

/// /proc/interrupts: interrupts per processor, and the interrupt numbers of graphics cards.
pub fn interrupts(text: &str) -> (BTreeMap<usize, u64>, Vec<u32>) {
    let mut lines = text.lines();
    let cpus: Vec<usize> = lines
        .next()
        .unwrap_or("")
        .split_whitespace()
        .filter_map(|c| c.strip_prefix("CPU")?.parse().ok())
        .collect();
    let (mut sum, mut graphics) = (BTreeMap::new(), Vec::new());
    for line in lines {
        let Some((id, rest)) = line.split_once(':') else {
            continue;
        };
        let Ok(irq) = id.trim().parse::<u32>() else {
            continue;
        };
        for (cpu, n) in cpus.iter().zip(rest.split_whitespace()) {
            *sum.entry(*cpu).or_insert(0) += n.parse::<u64>().unwrap_or(0);
        }
        if rest
            .split(|c: char| c.is_whitespace() || c == ',')
            .any(|w| {
                matches!(
                    w,
                    "amdgpu" | "radeon" | "i915" | "xe" | "nouveau" | "nvidia"
                )
            })
        {
            graphics.push(irq);
        }
    }
    (sum, graphics)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn shipped() -> Config {
        let doc: Value = toml::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        )))
        .unwrap();
        Config::from_ssot(&doc).unwrap().unwrap()
    }

    /// 8 cores with 2 threads each, numbered like the kernel does: core n = threads n and n+8.
    fn eight() -> Vec<Core> {
        (0..8)
            .map(|n| Core {
                cpus: vec![n, n + 8],
                fast: true,
                interrupts: 100,
                ..Core::default()
            })
            .collect()
    }

    #[test]
    fn shipped_settings_cover_every_compositor() {
        let c = shipped();
        let pin = |p: &str| c.programs.iter().find(|x| x.path == p).map(|x| x.pin);
        assert_eq!(pin("/usr/bin/Hyprland"), Some(Pin::Guard));
        assert_eq!(pin("/usr/bin/cage"), Some(Pin::Started));
        assert_eq!(pin("/usr/bin/gnome-shell"), Some(Pin::Never));
        assert!((1..10).contains(&c.priority));
    }

    #[test]
    fn a_measured_desktop_gets_one_core() {
        // 1920x1080 at 60 Hz: 24% of one thread on average, 43% at the busiest quarter second.
        let (c, mut s) = (shipped(), Sizer::default());
        for t in 0..100 {
            let busy = if t % 7 == 0 { 0.43 } else { 0.24 };
            assert_eq!(s.update(&c, t as f64 / 2.0, busy, 0.0, 2), 2);
        }
        assert_eq!(
            choose(&eight(), s.threads, c.max_share_pct, &[])
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn more_load_grows_at_once_and_shrinks_late() {
        let (c, mut s) = (shipped(), Sizer::default());
        s.update(&c, 0.0, 0.3, 0.0, 2);
        assert!(s.update(&c, 0.5, 1.6, 0.0, 2) >= 3, "4K, high refresh rate");
        let high = s.threads;
        assert_eq!(s.update(&c, 1.0, 0.3, 0.0, 2), high);
        assert_eq!(
            s.update(&c, 1.0 + c.shrink_after_s / 2.0, 0.3, 0.0, 2),
            high
        );
        assert_eq!(s.update(&c, 1.5 + c.shrink_after_s, 0.3, 0.0, 2), 2);
    }

    #[test]
    fn waiting_takes_another_core_and_keeps_it_longer_each_time() {
        let (c, mut s) = (shipped(), Sizer::default());
        s.update(&c, 0.0, 0.3, 0.0, 2);
        assert_eq!(
            s.update(&c, 0.5, 0.3, 0.5, 2),
            2,
            "one interval is not enough"
        );
        assert_eq!(s.update(&c, 1.0, 0.3, 0.5, 2), 4);
        let (mut t, mut held) = (1.0, Vec::new());
        for _ in 0..2 {
            let from = t;
            while s.threads > 2 {
                t += 0.5;
                s.update(&c, t, 0.3, 0.0, 2);
            }
            held.push(t - from);
            for _ in 0..2 {
                t += 0.5;
                s.update(&c, t, 0.3, 0.5, 2);
            }
        }
        assert!(held[1] > held[0], "{held:?}");
    }

    #[test]
    fn the_core_is_quiet_and_stays_the_same() {
        let mut cores = eight();
        cores[7].taken = true; // the graphics interrupt
        cores[6].interrupts = 9000;
        assert_eq!(choose(&cores, 2, 50, &[]), Some(vec![5, 13]));
        cores[5].interrupts = 1_000_000;
        assert_eq!(choose(&cores, 2, 50, &[5, 13]), Some(vec![5, 13]));
        assert_eq!(choose(&cores, 3, 50, &[5, 13]), Some(vec![4, 5, 12, 13]));
        assert_eq!(choose(&cores, 2, 50, &[4, 5, 12, 13]), Some(vec![4, 12]));
    }

    #[test]
    fn slow_cores_and_other_caches_come_last() {
        let core = |id: usize, n: usize, fast, cache| Core {
            cpus: (id..id + n).collect(),
            fast,
            cache,
            ..Core::default()
        };
        // two fast cores with two threads, then slow ones with one
        let hybrid: Vec<Core> = vec![
            core(0, 2, true, 0),
            core(2, 2, true, 0),
            core(4, 1, false, 0),
            core(5, 1, false, 0),
        ];
        assert_eq!(choose(&hybrid, 2, 50, &[]), Some(vec![2, 3]));
        // a busy fast core is better than a quiet slow one: the kernel would put the drawing thread on either
        let mut busy = hybrid.clone();
        busy[0].taken = true;
        assert_eq!(choose(&busy, 4, 50, &[]), Some(vec![0, 1, 2, 3]));
        let two_caches: Vec<Core> = (0..8).map(|i| core(i, 1, true, i / 4)).collect();
        assert_eq!(choose(&two_caches, 2, 50, &[]), Some(vec![6, 7]));
    }

    #[test]
    fn small_machines_stay_unpinned() {
        assert_eq!(choose(&eight()[..1], 2, 50, &[]), None);
        assert_eq!(choose(&eight(), 12, 50, &[]), None);
        assert_eq!(choose(&eight(), 99, 100, &[]), None);
    }

    #[test]
    fn interrupts_of_the_graphics_card() {
        let text = "           CPU0       CPU1\n  9:  5  7  IR-IO-APIC 9-fasteoi acpi\n 97:  0 900  IR-PCI-MSIX-0000:52:00.0 0-edge amdgpu\nNMI:  1 2 Non-maskable interrupts\n";
        let (sum, gfx) = interrupts(text);
        assert_eq!((sum[&0], sum[&1], gfx), (5, 907, vec![97]));
    }

    #[test]
    fn bad_settings_are_named() {
        let mut doc: Value =
            toml::from_str("[desktop.compositor]\nenabled = true\nprogrammes = []\n").unwrap();
        assert!(Config::from_ssot(&doc).unwrap_err().contains("programs"));
        doc["desktop"]["compositor"]["enabled"] = Value::Boolean(false);
        assert_eq!(Config::from_ssot(&doc).unwrap(), None);
        assert_eq!(cpu_list("0-2,8,x"), vec![0, 1, 2, 8]);
    }
}
