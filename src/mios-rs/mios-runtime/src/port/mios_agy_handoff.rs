// AI-hint: Samples the monitored image build from its journal and the peers' relay files; only structured milestones leave this module.
// AI-related: usr/lib/mios/mios_build_activity.py, usr/libexec/mios/mios-workspace-peer, usr/libexec/mios/mios-mon.py
use crate::support;
use chrono::TimeZone;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[];

/// Journal lines that may be reported, and the only text taken from each.
const EVENTS: [(&str, &str); 13] = [
    (r"^\[(RUN|PASS|FAIL)\] +(\d{1,4}/\d{1,4}) ", "{}  {} stages"),
    (
        r"^\[57-mios-sys-build\] Attempt (\d+/\d+): Building localhost/([\w.-]+)",
        "Attempt {}  {}",
    ),
    (
        r"^npm warn deprecated",
        "npm  dependency deprecation warning",
    ),
    (r"^Successfully installed uv-([0-9.]+)", "Installed uv {}"),
    (
        r"^Progress: resolved (\d+), reused (\d+), downloaded (\d+), added (\d+)",
        "Packages {} resolved {} reused {} downloaded {} added",
    ),
    (
        r"^\[(\d+/\d+)\] STEP (\d+/\d+): ([A-Z]+)(?: |$)",
        "Image {}  step {}  {}",
    ),
    (
        r"^STEP (\d+/\d+): (RUN|COPY|FROM|ADD|ENV) ",
        "Container {}  {}",
    ),
    (
        r"^\[zcode\] pnpm --filter @zcode/(cli|server|web)",
        "ZCode  {} build",
    ),
    (r"^\[zcode\] sha256: ([a-f0-9]{12})", "ZCode  archive {}"),
    (
        r"^RuntimeError: Agent installer did not produce executable .*/([\w.-]+)$",
        "ERROR  missing executable {}",
    ),
    (
        r"^\[57-mios-sys-build\] WARNING: Build .* failed on attempt (\d+/\d+)",
        "FAILED  image attempt {}",
    ),
    (
        r"^\[57-mios-sys-build\] ERROR: Persistent build failure",
        "FAILED  image retries exhausted",
    ),
    (r"^VERIFIED-LOCAL-IMAGE$", "Image verified"),
];
/// Compiles with Python's `\w`; the regex crate's also takes combining marks and zero-width joiners.
/// Every `\w` here is inside a character class.
fn compile(pattern: &str) -> Option<Regex> {
    Regex::new(&pattern.replace(r"\w", r"\p{L}\p{N}_")).ok()
}

static MILESTONES: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    let row = |&(pattern, template): &(&str, _)| Some((compile(pattern)?, template));
    EVENTS.iter().filter_map(row).collect()
});

/// One build unit and its latest milestones as (Unix time, text), oldest first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Build {
    pub unit: String,
    pub status: String,
    pub events: Vec<(i64, String)>,
    pub node: String,
    #[serde(default)]
    pub sampled: u64,
}

/// The revision and start stamp in `mios-ps5-REVISION-STAMP.service`.
fn unit_parts(unit: &str) -> Option<(&str, u64)> {
    let (revision, stamp) = unit
        .strip_prefix("mios-ps5-")?
        .strip_suffix(".service")?
        .split_once('-')?;
    let hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
    ((7..=40).contains(&revision.len())
        && revision.bytes().all(hex)
        && (9..=12).contains(&stamp.len())
        && stamp.bytes().all(|b| b.is_ascii_digit()))
    .then_some((revision, stamp.parse().ok()?))
}

fn event(line: &str) -> Option<String> {
    let (found, template) = MILESTONES
        .iter()
        .find_map(|(pattern, template)| Some((pattern.captures(line)?, template)))?;
    let mut text = template.to_string();
    for group in found.iter().skip(1).flatten() {
        text = text.replacen("{}", group.as_str(), 1);
    }
    Some(text.chars().take(90).collect())
}

/// Exit code and stdout, or None when the command could not run or finish in time.
type Runner<'a> = &'a dyn Fn(&[&str]) -> Option<(i32, String)>;

fn command(argv: &[&str]) -> Option<(i32, String)> {
    let done = support::run(argv, None, Some(Duration::from_secs(4))).ok()?;
    (!done.timed_out).then(|| (done.code, String::from_utf8_lossy(&done.stdout).into()))
}

fn journal(run: Runner, unit: &str, pattern: &str, count: &str) -> Option<Vec<(i64, String)>> {
    let (code, data) = run(&[
        "journalctl",
        "-b",
        "-u",
        unit,
        "-n",
        count,
        "-o",
        "short-unix",
        "--no-pager",
        "--grep",
        pattern,
    ])?;
    let row = |line: &str| {
        let (head, message) = line.split_once(": ")?;
        let time: f64 = head.split_whitespace().next()?.parse().ok()?;
        time.is_finite().then_some((time as i64, event(message)?))
    };
    match code {
        // With --grep and -n, journalctl prints newest first.
        0 => Some(data.split(['\n', '\r']).rev().filter_map(row).collect()),
        // No match.
        1 => Some(Vec::new()),
        _ => None,
    }
}

fn sample(run: Runner) -> Option<Build> {
    let checked = |argv: &[&str]| run(argv).filter(|done| done.0 == 0).map(|done| done.1);
    let units = checked(&[
        "systemctl",
        "list-units",
        "--all",
        "--type=service",
        "--plain",
        "--no-legend",
        "--no-pager",
        "mios-ps5-*",
    ])?;
    let (_, unit) = units
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter_map(|unit| Some((unit_parts(unit)?.1, unit)))
        .rev()
        .max_by_key(|found| found.0)?;
    let status = checked(&["systemctl", "show", unit, "-p", "ActiveState", "--value"])?;
    // Stage and retry context is fetched apart so noisy package logs cannot push it out.
    let mut events = journal(run, unit, r"^\[(RUN|PASS|FAIL)\] +\d+/\d+ ", "1")?;
    events.extend(journal(run, unit, r"^(\[57-mios-sys-build\] (Attempt |WARNING: Build |ERROR: Persistent)|RuntimeError: Agent installer)", "6")?);
    events.extend(journal(run, unit, r"^(\[zcode\]|\[\d+/\d+\] STEP |STEP |npm warn deprecated|Successfully installed uv-|Progress: resolved )", "24")?);
    events.sort_by_key(|event| event.0);
    Some(Build {
        unit: unit.into(),
        status: status.trim().into(),
        events: events.split_off(events.len().saturating_sub(32)),
        node: std::fs::read_to_string("/proc/sys/kernel/hostname")
            .ok()?
            .trim()
            .into(),
        sampled: now() as u64,
    })
}

fn now() -> f64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0.0, |time| time.as_secs_f64())
}

/// This machine's newest build unit; None when there is none or it cannot be read.
pub fn local() -> Option<Build> {
    sample(&command)
}

/// The agent relay's state directory.
pub fn relay_root() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME").filter(|dir| !dir.is_empty());
    let state = state
        .map(PathBuf::from)
        .or_else(|| Some(std::env::home_dir()?.join(".local/state")))?;
    Some(state.join("mios/agent-relay"))
}

/// The local build, then each fresh and well-formed build a peer reported into `root`.
pub fn samples(root: &Path) -> impl Iterator<Item = Build> {
    let entries = std::fs::read_dir(root).into_iter().flatten().flatten();
    let peers = entries.filter_map(|entry| {
        let name = entry.file_name();
        let tail = name.to_str()?.strip_prefix("peer-")?;
        tail.ends_with("-members.json")
            .then(|| peer_build(&entry.path()))?
    });
    local().into_iter().chain(peers)
}

fn peer_build(path: &Path) -> Option<Build> {
    static NODE: LazyLock<Option<Regex>> = LazyLock::new(|| compile(r"^[\w.-]{1,64}$"));
    static TEXT: LazyLock<Option<Regex>> = LazyLock::new(|| compile(r"^[\w ./-]{1,90}$"));
    let info = std::fs::symlink_metadata(path).ok()?;
    // SAFETY: getuid has no preconditions.
    let owner = unsafe { libc::getuid() };
    if !info.is_file() || info.uid() != owner || info.mode() & 0o077 != 0 || info.len() > 1 << 20 {
        return None;
    }
    let peer: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let build = peer.get("build").filter(|build| build.is_object())?;
    let build = Build::deserialize(build).ok()?;
    let (node, text) = (NODE.as_ref()?, TEXT.as_ref()?);
    (unit_parts(&build.unit).is_some()
        && (0.0..25.0).contains(&(now() - peer["sampled"].as_f64()?))
        && peer["members"][peer["peer"].as_str()?] == "head"
        && peer["node"] == build.node.as_str()
        && node.is_match(&build.node)
        && matches!(
            build.status.as_str(),
            "active" | "failed" | "inactive" | "deactivating" | "activating"
        )
        && build.events.len() <= 32
        && build
            .events
            .iter()
            .all(|(time, what)| (1..4_102_444_800).contains(time) && text.is_match(what)))
    .then_some(build)
}

/// Each milestone behind its local clock time.
pub fn rows(build: &Build) -> Vec<String> {
    let row = |(time, text): &(i64, String)| {
        let clock = chrono::Local.timestamp_opt(*time, 0).earliest()?;
        Some(format!("{}  {text}", clock.format("%H:%M:%S")))
    };
    build.events.iter().filter_map(row).collect()
}

/// What a log view shows for a build that has no log file of its own.
#[derive(Debug, PartialEq)]
pub struct Tab {
    pub path: String,
    /// Unit, node and status.
    pub identity: [String; 3],
    pub cursor: Vec<String>,
    pub modified: i64,
    pub lines: Vec<String>,
}

/// The whole tab, or None when `previous` already shows it.
pub fn tab_snapshot(build: &Build, previous: Option<&Tab>) -> Option<Tab> {
    const CLOCK: usize = "00:00:00  ".len();
    let mut cursor = rows(build);
    let stage = build
        .events
        .iter()
        .map(|event| event.1.as_str())
        .find(|text| {
            ["RUN ", "PASS ", "FAIL "]
                .iter()
                .any(|word| text.starts_with(word))
        });
    if let Some((last, stage)) = cursor.last_mut().zip(stage) {
        if !last.ends_with(stage) {
            last.insert_str(CLOCK, &format!("{stage} / "));
        }
    }
    let identity = [&build.unit, &build.node, &build.status].map(String::clone);
    if previous.is_some_and(|old| old.identity == identity && old.cursor == cursor) {
        return None;
    }
    let mut lines: Vec<_> = cursor
        .iter()
        .map(|row| format!("{}step: {}", &row[..CLOCK], &row[CLOCK..]))
        .collect();
    if build.status != "active" {
        lines.push(format!("step: unit {}", build.status));
    }
    Some(Tab {
        path: format!("PS5-{}-{}.journal", build.node, unit_parts(&build.unit)?.0),
        identity,
        cursor,
        modified: build.events.last().map_or(0, |event| event.0),
        lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const UNIT: &str = "mios-ps5-abcdef1234-1797456833.service";

    /// Answers the calls of one sample in order: unit list, status, three journal reads.
    fn sampled(answers: [(i32, &str); 5]) -> Option<Build> {
        let next = std::cell::Cell::new(0);
        sample(&|_| {
            let (code, text) = answers[next.replace(next.get() + 1)];
            Some((code, text.to_owned()))
        })
    }

    #[test]
    fn milestones_carry_no_other_text() {
        assert_eq!(MILESTONES.len(), EVENTS.len());
        for (line, expected) in [
            ("[PASS] 12/84  9%", Some("PASS  12/84 stages")),
            (
                "[2/3] STEP 8/21: ARG PRIVATE=hidden",
                Some("Image 2/3  step 8/21  ARG"),
            ),
            ("STEP 1/8: RUN echo password", Some("Container 1/8  RUN")),
            (
                "Progress: resolved 4, reused 3, downloaded 2, added 1, done",
                Some("Packages 4 resolved 3 reused 2 downloaded 1 added"),
            ),
            (
                "RuntimeError: Agent installer did not produce executable /opt/x/tool",
                Some("ERROR  missing executable tool"),
            ),
            ("[2/3] stage unrelated", None),
            ("VERIFIED-LOCAL-IMAGE no", None),
        ] {
            assert_eq!(event(line).as_deref(), expected, "{line}");
        }
    }

    #[test]
    fn history_keeps_stage_and_attempt_and_the_newest_unit() {
        let units = format!(
            "mios-ps5-abcdef1234-999999999.service loaded\n{UNIT} loaded active\nmios-ps5-bad.service x\n"
        );
        let noisy: String = (327..=350)
            .rev()
            .map(|i| format!("{i}.5 host bash[1]: STEP {i}/500: RUN private\n"))
            .collect();
        let build = sampled([
            (0, &units),
            (0, "active\n"),
            (0, "100 host bash[1]: [RUN] 44/84  52%\n"),
            (0, "200 host bash[1]: [57-mios-sys-build] Attempt 3/3: Building localhost/mios-base:latest\n"),
            (0, &noisy),
        ])
        .unwrap();
        assert_eq!(build.unit, UNIT);
        assert_eq!(build.events.len(), 26);
        assert_eq!(build.events[1], (200, "Attempt 3/3  mios-base".into()));
        assert_eq!(build.events[25], (350, "Container 350/500  RUN".into()));
        let tab = tab_snapshot(&build, None).unwrap();
        assert_eq!(tab.path, format!("PS5-{}-abcdef1234.journal", build.node));
        assert_eq!(
            &tab.lines[25][10..],
            "step: RUN  44/84 stages / Container 350/500  RUN"
        );
        assert_eq!(tab_snapshot(&build, Some(&tab)), None);
        let ended = Build {
            status: "failed".into(),
            ..build
        };
        let tab = tab_snapshot(&ended, Some(&tab)).unwrap();
        assert_eq!(tab.lines[26], "step: unit failed");
    }

    #[test]
    fn no_match_is_empty_but_a_broken_journal_drops_the_sample() {
        let unit = format!("{UNIT} loaded");
        let build = |code| sampled([(0, &unit), (0, "active"), (1, ""), (code, ""), (1, "")]);
        assert_eq!(build(1).unwrap().events, []);
        assert_eq!(build(2), None);
        assert_eq!(sample(&|_| Some((0, String::new()))), None);
        assert_eq!(sample(&|_| None), None);
    }

    #[test]
    fn only_a_private_fresh_wellformed_peer_file_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("peer-1-members.json");
        let good = serde_json::json!({"peer": "head-b", "members": {"head-b": "head"}, "node": "n1", "sampled": now() as i64,
            "build": {"unit": UNIT, "status": "active", "events": [[100, "Container 1/8  RUN"]], "node": "n1", "sampled": 5}});
        let read = |value: &Value, mode| {
            std::fs::write(&path, value.to_string()).unwrap();
            std::fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
            peer_build(&path)
        };
        assert_eq!(read(&good, 0o600).unwrap().events.len(), 1);
        assert_eq!(read(&good, 0o640), None);
        for (pointer, bad) in [
            ("/sampled", serde_json::json!(now() as i64 - 60)),
            ("/members/head-b", "task".into()),
            ("/node", "n2".into()),
            ("/build/unit", "mios-ps5-x.service".into()),
            ("/build/status", "odd".into()),
            ("/build/events/0/0", 1.5.into()),
            ("/build/events/0/1", "a\u{1b}[0m".into()),
            ("/build/events/0/1", "line\n".into()),
            ("/build/events/0/1", "a\u{301}".into()),
            ("/build/events/0/1", "a\u{200d}b".into()),
        ] {
            let mut value = good.clone();
            *value.pointer_mut(pointer).unwrap() = bad;
            assert_eq!(read(&value, 0o600), None, "{pointer}");
        }
        read(&good, 0o600);
        std::fs::copy(&path, dir.path().join("peer-members.json")).unwrap();
        let listed = samples(dir.path()).filter(|build| build.node == "n1");
        assert_eq!(listed.count(), 1);
        let link = dir.path().join("peer-2-members.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert_eq!(peer_build(&link), None);
    }
}
