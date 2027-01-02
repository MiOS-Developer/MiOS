// AI-hint: mios-gen session-scale up|down|reset: scales the whole session (apps, HUD, shell) on the focused output by stepping its Hyprland scale one session_step (1 %) at a time, or to the next scale with a whole logical size when the compositor checks scales; quick presses are added up and applied together, live and saved to the user tier as [desktop.hyprland.monitors.<output>].scale; when the focused window is a nested MiOS session it zooms that session instead.
// AI-related: tools/native/mios-gen/src/display_scale.rs, tools/native/mios-gen/src/nested_session.rs (mios_nested_zoom), usr/share/mios/mios.toml [desktop.scaling], [keybindings.global] session-scale bindings
// AI-functions: run, step_scale, enqueue, take, user_tier_with_scale, nested_target
use serde_json::Value as Json;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use toml::Value;

use mios_resolver::scale;

use crate::display_scale;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Up,
    Down,
    Reset,
}

impl Dir {
    pub fn parse(s: &str) -> Result<Dir, String> {
        match s {
            "up" | "+" => Ok(Dir::Up),
            "down" | "-" => Ok(Dir::Down),
            "reset" | "0" => Ok(Dir::Reset),
            _ => Err(format!("session-scale: {s:?} is not up, down or reset")),
        }
    }
    fn word(self) -> &'static str {
        match self {
            Dir::Up => "up",
            Dir::Down => "down",
            Dir::Reset => "reset",
        }
    }
}

/// [desktop.scaling] session_step / session_min / session_max (the manual range; the automatic policy keeps its own
/// min_scale/max_scale).
pub struct Range {
    pub step: f64,
    pub min: f64,
    pub max: f64,
    /// The compositor takes any 1/120 scale, so a step is exactly `step`.
    pub any: bool,
}

impl Range {
    pub fn from_ssot(data: &Value) -> Result<Range, String> {
        let s = data
            .get("desktop")
            .and_then(|d| d.get("scaling"))
            .ok_or("[desktop.scaling] is missing")?;
        let f = |k: &str| -> Result<f64, String> {
            let v = s
                .get(k)
                .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
                .ok_or(format!("[desktop.scaling].{k} must be a number"))?;
            if v.is_finite() && v > 0.0 && v <= 8.0 {
                Ok(v)
            } else {
                Err(format!("[desktop.scaling].{k} must be in (0, 8]"))
            }
        };
        let r = Range {
            step: f("session_step")?,
            min: f("session_min")?,
            max: f("session_max")?,
            any: scale::any_scale(data),
        };
        if r.min > r.max {
            return Err("[desktop.scaling].session_min exceeds session_max".into());
        }
        Ok(r)
    }
}

/// The scale (in 120ths) `steps` steps up (> 0) or down (< 0) from `cur` for a w x h mode, inside [min, max]. When the
/// compositor checks scales, every step is at least `step` and lands on a whole logical size. None when the range ends
/// there.
pub fn step_scale(w: i64, h: i64, cur: f64, steps: i64, r: &Range) -> Option<i64> {
    if r.any {
        return scale::ladder(cur, steps, r.step, r.min, r.max);
    }
    let from = scale::nearest(cur);
    let step_k = scale::nearest(r.step);
    let (lo, hi) = (scale::nearest(r.min), scale::nearest(r.max));
    let mut k = from;
    for _ in 0..steps.unsigned_abs() {
        let next = if steps > 0 {
            (k + step_k..=hi).find(|k| scale::whole(w, h, *k))
        } else {
            (lo..=k - step_k).rev().find(|k| scale::whole(w, h, *k))
        };
        match next {
            Some(n) => k = n,
            None => break,
        }
    }
    (k != from).then_some(k)
}

/// Presses waiting for the running worker: back to the automatic scale first, then `steps`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Queue {
    pub reset: bool,
    pub steps: i64,
}

impl Queue {
    fn parse(s: &str) -> Queue {
        let mut w = s.split_whitespace();
        Queue {
            reset: w.next() == Some("reset"),
            steps: w.next().and_then(|n| n.parse().ok()).unwrap_or(0),
        }
    }
    fn render(self) -> String {
        format!(
            "{} {}",
            if self.reset { "reset" } else { "step" },
            self.steps
        )
    }
    fn add(self, dir: Dir) -> Queue {
        match dir {
            Dir::Up => Queue {
                steps: self.steps.saturating_add(1),
                ..self
            },
            Dir::Down => Queue {
                steps: self.steps.saturating_sub(1),
                ..self
            },
            Dir::Reset => Queue {
                reset: true,
                steps: 0,
            },
        }
    }
    fn is_empty(self) -> bool {
        self == Queue::default()
    }
}

/// A wheel or a held key starts one process per step. The first one is the worker; the others add their step to the queue
/// file and end, and the worker applies what has gathered. Both files live in the runtime directory. The worker lock is only
/// taken and dropped while the queue is locked, so a press is never left behind by a worker that is about to end.
pub struct Presses {
    queue: PathBuf,
    worker: File,
}

fn lock_file(path: &Path) -> Result<File, String> {
    let mut o = OpenOptions::new();
    o.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    o.mode(0o600);
    o.open(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Run `f` on the queue under its lock and write back what it returns.
fn with_queue<T>(path: &Path, f: impl FnOnce(Queue) -> (Queue, T)) -> Result<T, String> {
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut file = lock_file(path)?;
    file.lock().map_err(fail)?;
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(fail)?;
    let before = Queue::parse(&text);
    let (after, out) = f(before);
    if after != before {
        file.set_len(0).map_err(fail)?;
        file.rewind().map_err(fail)?;
        file.write_all(after.render().as_bytes()).map_err(fail)?;
    }
    Ok(out)
}

/// Add one press. Some = this process is the worker and has to drain the queue; None = the running worker will.
pub fn enqueue(runtime: &Path, dir: Dir) -> Result<Option<Presses>, String> {
    let queue = runtime.join("mios-session-scale.queue");
    let worker = lock_file(&runtime.join("mios-session-scale.lock"))?;
    let mine = with_queue(&queue, |q| (q.add(dir), worker.try_lock().is_ok()))?;
    Ok(mine.then_some(Presses { queue, worker }))
}

impl Presses {
    /// What gathered since the last call. None ends this worker, unless `keep` (it still has something to save).
    pub fn take(&self, keep: bool) -> Result<Option<Queue>, String> {
        with_queue(&self.queue, |q| {
            if q.is_empty() && !keep {
                let _ = self.worker.unlock();
            }
            (Queue::default(), (!q.is_empty()).then_some(q))
        })
    }
}

fn hyprctl(args: &[&str], env: &[(&str, &str)]) -> Result<String, String> {
    let out = Command::new("hyprctl")
        .args(args)
        .envs(env.iter().copied())
        .output()
        .map_err(|e| format!("hyprctl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "hyprctl {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn eval(lua: &str, env: &[(&str, &str)]) -> Result<(), String> {
    let out = hyprctl(&["eval", lua], env)?;
    if out.trim() != "ok" && !out.trim().is_empty() {
        return Err(format!("compositor refused the change: {}", out.trim()));
    }
    Ok(())
}

/// The nested MiOS session whose parent PiP/window is `address`: (runtime dir, instance signature).
pub fn nested_target(runtime: &Path, address: &str) -> Option<(PathBuf, String)> {
    let want = address.trim_start_matches("0x");
    for e in std::fs::read_dir(runtime).ok()?.flatten() {
        let name = e.file_name();
        if !name.to_string_lossy().starts_with("mios-nested-desktop-") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(e.path().join("session.json")) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Json>(&text) else {
            continue;
        };
        if v["parent_window"]
            .as_str()
            .map(|a| a.trim_start_matches("0x"))
            == Some(want)
        {
            let inst = v["instance"]["instance"]
                .as_str()
                .or_else(|| v["instance"].as_str())?
                .to_owned();
            return Some((PathBuf::from(v["runtime"].as_str()?), inst));
        }
    }
    None
}

/// True when `runtime` is a nested MiOS session's own runtime directory (mios-gen nested-session creates it with a
/// session.json descriptor).
pub fn is_nested_runtime(runtime: &Path) -> bool {
    runtime
        .file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with("mios-nested-desktop-"))
        && runtime.join("session.json").is_file()
}

/// The user tier with [desktop.hyprland.monitors.<output>].scale set (Some) or removed (None); every other byte kept.
pub fn user_tier_with_scale(
    text: &str,
    output: &str,
    scale: Option<f64>,
) -> Result<String, String> {
    let mut doc: toml_edit::Document = text.parse().map_err(|e| format!("user tier: {e}"))?;
    let root = doc.as_table_mut();
    let path = ["desktop", "hyprland", "monitors", output];
    if let Some(s) = scale {
        let mut t = &mut *root;
        for key in path {
            if !t.contains_key(key) {
                let mut child = toml_edit::Table::new();
                child.set_implicit(key != output);
                t.insert(key, toml_edit::Item::Table(child));
            }
            t = t
                .get_mut(key)
                .and_then(toml_edit::Item::as_table_mut)
                .ok_or(format!("user tier: {key} is not a table"))?;
        }
        t.insert("scale", toml_edit::value(s));
    } else {
        fn prune(t: &mut toml_edit::Table, path: &[&str]) {
            if path.len() == 1 {
                if let Some(o) = t.get_mut(path[0]).and_then(toml_edit::Item::as_table_mut) {
                    o.remove("scale");
                    if o.is_empty() {
                        t.remove(path[0]);
                    }
                }
                return;
            }
            if let Some(c) = t.get_mut(path[0]).and_then(toml_edit::Item::as_table_mut) {
                prune(c, &path[1..]);
                if c.is_empty() {
                    t.remove(path[0]);
                }
            }
        }
        prune(root, &path);
    }
    Ok(doc.to_string())
}

/// Atomic private write of the user tier under its lock; refuses when it changed since `before` was read.
#[cfg(unix)]
fn save_user_tier(path: &Path, before: &str, after: &str) -> Result<(), String> {
    if before == after {
        return Ok(());
    }
    let dir = path.parent().ok_or("user tier has no directory")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let lock_path = dir.join(format!(
        ".{}.lock",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("mios.toml")
    ));
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|e| format!("{}: {e}", lock_path.display()))?;
    lock.lock()
        .map_err(|e| format!("lock {}: {e}", lock_path.display()))?;
    let now = std::fs::read_to_string(path).unwrap_or_default();
    if now != before {
        return Err(format!(
            "{} changed while scaling; nothing saved",
            path.display()
        ));
    }
    let tmp = dir.join(format!(".mios-session-scale-{}.tmp", std::process::id()));
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
        f.write_all(after.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })?;
    File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(|e| e.to_string())
}

/// Off Unix the user tier cannot be written owner-only (0600) under its lock, so nothing is saved.
#[cfg(not(unix))]
fn save_user_tier(path: &Path, before: &str, after: &str) -> Result<(), String> {
    if before == after {
        return Ok(());
    }
    Err(format!(
        "{}: saving the user tier owner-only (0600) under its lock needs a Unix host; nothing saved",
        path.display()
    ))
}

pub fn run(root: &Path, dir: Dir) -> Result<String, String> {
    let runtime =
        PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?);
    std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
        .map_err(|_| "no compositor (HYPRLAND_INSTANCE_SIGNATURE) to scale")?;
    // A focused nested MiOS session is scaled from inside: its own desktop zooms, the parent output stays.
    // No focused window is a normal state (hyprctl then fails or prints nothing): it just means "not a nested session".
    let active: Json = hyprctl(&["-j", "activewindow"], &[])
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Json::Null);
    if let Some(addr) = active["address"].as_str() {
        if let Some((rt, sig)) = nested_target(&runtime, addr) {
            let rt_s = rt.display().to_string();
            eval(
                &format!("mios_nested_zoom('{}')", dir.word()),
                &[
                    ("XDG_RUNTIME_DIR", &rt_s),
                    ("HYPRLAND_INSTANCE_SIGNATURE", &sig),
                ],
            )?;
            return Ok(format!("nested session zoom {}", dir.word()));
        }
    }
    // Inside a nested session (its runtime directory is the session's own): zoom this session; never persist a
    // nested output's scale into the operator's user tier, which nested sessions share.
    if is_nested_runtime(&runtime) {
        eval(&format!("mios_nested_zoom('{}')", dir.word()), &[])?;
        return Ok(format!("this nested session zoom {}", dir.word()));
    }
    let Some(presses) = enqueue(&runtime, dir)? else {
        return Ok(format!("{} added to the running change", dir.word()));
    };
    let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let range = Range::from_ssot(&data)?;
    let out = Output::focused()?;
    let mut shown = Shown {
        scale: out.scale,
        explicit: true,
        own: true,
    };
    let (mut unsaved, mut failed) = (false, None);
    loop {
        match presses.take(unsaved)? {
            Some(q) => match out.apply(root, &data, &range, shown.scale, q) {
                Ok(Some(now)) => {
                    shown = now;
                    unsaved = true;
                }
                Ok(None) => {}
                Err(e) => failed = Some(e),
            },
            None if unsaved => {
                let user = mios_resolver::user_toml_path(Some(root));
                let before = std::fs::read_to_string(&user).unwrap_or_default();
                let keep = shown.own.then_some(shown.scale);
                let after = user_tier_with_scale(&before, &out.name, keep)?;
                save_user_tier(&user, &before, &after)?;
                unsaved = false;
            }
            None => break,
        }
    }
    match failed {
        Some(e) => Err(e),
        None if scale::nearest(out.scale) == scale::nearest(shown.scale) => Ok(format!(
            "{}: scale stays {} (range {} to {})",
            out.name, out.scale, range.min, range.max
        )),
        None => Ok(format!(
            "{}: scale {} -> {} ({:.0} %)",
            out.name,
            out.scale,
            shown.scale,
            shown.scale * 100.0
        )),
    }
}

/// The scale in force.
#[derive(Clone, Copy)]
struct Shown {
    scale: f64,
    /// a saved scale of some tier: the live session's automatic policy leaves this output alone
    explicit: bool,
    /// chosen here, so it is saved in the user tier; otherwise the user tier's own entry goes away
    own: bool,
}

/// The focused output as the compositor reports it.
struct Output {
    name: String,
    width: i64,
    height: i64,
    scale: f64,
    json: Json,
}

impl Output {
    fn focused() -> Result<Output, String> {
        let monitors: Json =
            serde_json::from_str(&hyprctl(&["-j", "monitors"], &[])?).map_err(|e| e.to_string())?;
        let m = monitors
            .as_array()
            .and_then(|a| a.iter().find(|m| m["focused"].as_bool() == Some(true)))
            .ok_or("no focused output")?;
        let name = m["name"]
            .as_str()
            .filter(|n| {
                !n.is_empty()
                    && n.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            })
            .ok_or("focused output has no usable name")?;
        Ok(Output {
            name: name.to_owned(),
            width: m["width"].as_i64().unwrap_or(0),
            height: m["height"].as_i64().unwrap_or(0),
            scale: m["scale"].as_f64().unwrap_or(1.0),
            json: m.clone(),
        })
    }

    /// The scale the tiers below the user chose: a host-saved one, else the automatic policy's.
    fn automatic(&self, root: &Path, data: &Value) -> Result<Shown, String> {
        let m = &self.json;
        let below = mios_resolver::resolve_below_user(Some(root)).map_err(|e| e.to_string())?;
        let saved = crate::render::render_hyprland::explicit_scales(&below)?
            .get(&self.name)
            .and_then(|v| v.as_float());
        let p = display_scale::Policy::from_ssot(data)?;
        let mm = |k: &str| m[k].as_f64().unwrap_or(0.0);
        let d = display_scale::compute(
            &p,
            &display_scale::Input {
                width: self.width,
                height: self.height,
                phys_mm: Some((mm("physicalWidth"), mm("physicalHeight"))),
                dpi: None,
                transform: m["transform"].as_i64().unwrap_or(0),
                remote: false,
                explicit_scale: saved,
            },
        );
        Ok(Shown {
            scale: d.scale,
            explicit: saved.is_some(),
            own: false,
        })
    }

    /// Apply the gathered presses to the live output. None = the scale is already there.
    fn apply(
        &self,
        root: &Path,
        data: &Value,
        range: &Range,
        from: f64,
        q: Queue,
    ) -> Result<Option<Shown>, String> {
        let base = if q.reset {
            Some(self.automatic(root, data)?)
        } else {
            None
        };
        let at = base.map_or(from, |b| b.scale);
        let next = step_scale(self.width, self.height, at, q.steps, range)
            .map(|k| Shown {
                scale: scale::of(k),
                explicit: true,
                own: true,
            })
            .or(base);
        let Some(next) = next else {
            return Ok(None);
        };
        let m = &self.json;
        let (w, h, name) = (self.width, self.height, &self.name);
        let mode = format!("{w}x{h}@{:.3}", m["refreshRate"].as_f64().unwrap_or(60.0));
        let pos = format!(
            "{}x{}",
            m["x"].as_i64().unwrap_or(0),
            m["y"].as_i64().unwrap_or(0)
        );
        let mark = if next.explicit {
            format!("{}", next.scale)
        } else {
            "nil".into()
        };
        eval(
            &format!(
                "MIOS_APPLY_MONITOR_GEOMETRY({{output='{name}', mode='{mode}', position='{pos}', scale={}, transform={}}}); MIOS_SCALE_EXPLICIT = MIOS_SCALE_EXPLICIT or {{}}; MIOS_SCALE_EXPLICIT['{name}'] = {mark}",
                next.scale,
                m["transform"].as_i64().unwrap_or(0)
            ),
            &[],
        )?;
        Ok(Some(next))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A compositor that checks scales.
    const R: Range = Range {
        step: 0.125,
        min: 0.5,
        max: 3.0,
        any: false,
    };

    #[test]
    fn steps_are_whole_steps_on_valid_scales_inside_the_range() {
        // 3440x1440: 1.0 -> next valid >= 1.125
        let up = step_scale(3440, 1440, 1.0, 1, &R).unwrap();
        assert!(up >= 135 && scale::whole(3440, 1440, up), "{up}");
        let down = step_scale(3440, 1440, 1.0, -1, &R).unwrap();
        assert!(down <= 105 && scale::whole(3440, 1440, down), "{down}");
        assert_eq!(
            step_scale(1920, 1080, 1.0, 1, &R),
            Some(144),
            "1920x1080 1.0 -> 1.2, the first whole-logical scale >= 1.125"
        );
        assert_eq!(step_scale(1920, 1080, 3.0, 1, &R), None, "upper end");
        assert_eq!(step_scale(1920, 1080, 0.5, -1, &R), None, "lower end");
        assert_eq!(step_scale(1920, 1080, 1.0, 0, &R), None);
        assert_eq!(
            step_scale(1920, 1080, 1.0, 2, &R),
            step_scale(1920, 1080, 1.2, 1, &R),
            "two presses at once are two steps"
        );
    }

    #[test]
    fn the_vendor_settings_step_by_one_percent_from_a_third_to_four() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../usr/share/mios/mios.toml");
        let data: Value = std::fs::read_to_string(path).unwrap().parse().unwrap();
        let r = Range::from_ssot(&data).unwrap();
        assert!(r.any, "the compositor is told to take every 1/120 scale");
        let percent = |cur: f64, steps: i64| {
            step_scale(2560, 1440, cur, steps, &r).map(|k| (scale::of(k) * 100.0).round() as i64)
        };
        assert_eq!(percent(1.0, 1), Some(101));
        assert_eq!(percent(1.01, 1), Some(102));
        assert_eq!(percent(1.02, -1), Some(101));
        assert_eq!(percent(1.0, 12), Some(112));
        assert_eq!(step_scale(2560, 1440, 1.0, -99, &r), Some(40), "33.3 %");
        assert_eq!(step_scale(2560, 1440, 1.0, 999, &r), Some(480), "400 %");
        assert_eq!(percent(4.0, 1), None);
    }

    #[test]
    fn presses_gather_while_a_worker_runs_and_none_is_lost() {
        let d = tempfile::tempdir().unwrap();
        let worker = enqueue(d.path(), Dir::Up)
            .unwrap()
            .expect("first press works");
        for dir in [Dir::Up, Dir::Up, Dir::Down] {
            assert!(enqueue(d.path(), dir).unwrap().is_none(), "the worker runs");
        }
        let q = worker.take(false).unwrap();
        assert_eq!(
            q,
            Some(Queue {
                reset: false,
                steps: 2
            })
        );
        // Nothing waits, but the worker still has to save: it stays the worker.
        assert_eq!(worker.take(true).unwrap(), None);
        assert!(enqueue(d.path(), Dir::Down).unwrap().is_none());
        assert_eq!(worker.take(false).unwrap().map(|q| q.steps), Some(-1));
        // Up and down cancel out: an empty queue, and this worker ends.
        assert!(enqueue(d.path(), Dir::Up).unwrap().is_none());
        assert!(enqueue(d.path(), Dir::Down).unwrap().is_none());
        assert_eq!(worker.take(false).unwrap(), None);
        let next = enqueue(d.path(), Dir::Reset).unwrap().expect("free again");
        assert!(enqueue(d.path(), Dir::Up).unwrap().is_none());
        assert_eq!(
            next.take(false).unwrap(),
            Some(Queue {
                reset: true,
                steps: 1
            }),
            "a reset drops what came before it and keeps what comes after"
        );
    }

    #[test]
    fn user_tier_scale_round_trip_keeps_every_other_byte() {
        let base = "# notes\n[identity]\nsecret = \"s\"\n";
        let with = user_tier_with_scale(base, "DP-3", Some(1.25)).unwrap();
        assert!(with.starts_with(base), "{with}");
        let v: Value = with.parse().unwrap();
        assert_eq!(
            v["desktop"]["hyprland"]["monitors"]["DP-3"]["scale"].as_float(),
            Some(1.25)
        );
        let again = user_tier_with_scale(&with, "DP-3", Some(1.5)).unwrap();
        assert_eq!(
            again.parse::<Value>().unwrap()["desktop"]["hyprland"]["monitors"]["DP-3"]["scale"]
                .as_float(),
            Some(1.5)
        );
        assert_eq!(
            user_tier_with_scale(&again, "DP-3", None)
                .unwrap()
                .trim_end(),
            base.trim_end(),
            "reset removes the key and stub tables"
        );
        let other = "[desktop.hyprland.monitors.DP-3]\nposition = \"0x0\"\nscale = 2.0\n";
        let kept = user_tier_with_scale(other, "DP-3", None).unwrap();
        assert!(
            kept.contains("position") && !kept.contains("scale"),
            "{kept}"
        );
    }

    #[test]
    fn nested_target_matches_only_its_parent_window() {
        let d = tempfile::tempdir().unwrap();
        let s = d.path().join("mios-nested-desktop-42");
        std::fs::create_dir(&s).unwrap();
        std::fs::write(
            s.join("session.json"),
            r#"{"runtime":"/run/x","instance":{"instance":"sig-1"},"parent_window":"0xabc"}"#,
        )
        .unwrap();
        assert_eq!(
            nested_target(d.path(), "0xabc"),
            Some((PathBuf::from("/run/x"), "sig-1".into()))
        );
        assert_eq!(
            nested_target(d.path(), "abc").map(|t| t.1),
            Some("sig-1".into())
        );
        assert_eq!(nested_target(d.path(), "0xdef"), None);
    }

    #[test]
    fn nested_runtime_is_recognised_only_with_its_descriptor() {
        let d = tempfile::tempdir().unwrap();
        let n = d.path().join("mios-nested-desktop-7");
        std::fs::create_dir(&n).unwrap();
        assert!(!is_nested_runtime(&n), "no descriptor yet");
        std::fs::write(n.join("session.json"), "{}").unwrap();
        assert!(is_nested_runtime(&n));
        let other = d.path().join("run-user");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("session.json"), "{}").unwrap();
        assert!(!is_nested_runtime(&other));
    }

    #[test]
    fn direction_words_and_range_validation() {
        assert_eq!(Dir::parse("+").unwrap(), Dir::Up);
        assert!(Dir::parse("sideways").is_err());
        let ok: Value = "[desktop.scaling]\nsession_step=0.125\nsession_min=0.5\nsession_max=3.0"
            .parse()
            .unwrap();
        assert!(Range::from_ssot(&ok).is_ok());
        for bad in [
            "session_step=0\nsession_min=0.5\nsession_max=3",
            "session_step=0.1\nsession_min=4\nsession_max=3",
            "session_step=0.1\nsession_min=0.5",
        ] {
            let v: Value = format!("[desktop.scaling]\n{bad}").parse().unwrap();
            assert!(Range::from_ssot(&v).is_err(), "{bad}");
        }
    }
}
