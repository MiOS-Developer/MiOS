// AI-hint: Lists accrued boot-cycle diffs, shows their redacted patches, and stages the operator's approvals and rejections for the image bake, in a terminal session or as JSON for the desktop reviewer.
// AI-related: usr/libexec/mios/ux/diff_auditor.py, usr/libexec/mios/mios-diff-audit, usr/share/mios/shell/components/DiffReview.qml, src/mios-rs/mios-runtime/src/port/diff_accrual.rs
//! Nothing is approved implicitly: an undecided diff stays pending, a high-risk diff needs a typed
//! confirmation in the session, and a path outside the accrued ledger is refused.
use crate::support::{self, Json, Outcome};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, BufRead, IsTerminal, Read, Write},
    path::Path,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("diff_auditor.py", main)];

const LEDGER: &str = "/var/run/mios/accrued-diffs.json";
const STAGED: &str = "/var/run/mios/staged-bake-diffs.json";
const PATCH_MAX_LINES: usize = 400;
const PATCH_MAX_BYTES: usize = 256 * 1024;
const PATCH_TIMEOUT: Duration = Duration::from_secs(5);
const LEFT: &str = "[diff-auditor] Left without staging; no decision was recorded.";
const WITHDRAWN: &str = "[diff-auditor] Staged decisions withdrawn; every diff is pending.";
const MOCK_ENTRIES: &str = r#"[
{"path":"var/lib/mios/ai/skills/custom-agent.md","status":"??","type":"untracked","size_bytes":1024,"risk":"safe","last_observed":"20260826T210000Z"},
{"path":"etc/pam.d/system-auth","status":"M ","type":"modified","size_bytes":512,"risk":"high-risk","last_observed":"20260826T210000Z"},
{"path":"etc/mios/profile.toml","status":"M ","type":"modified","size_bytes":2048,"risk":"high-risk","last_observed":"20260826T210000Z"}]"#;

const USAGE: &str = "\
usage: mios diff audit [-h] [--list] [--show PATH] [--approve-safe]
                       [--approve APPROVE_PATHS [APPROVE_PATHS ...]]
                       [--reject REJECT_PATHS [REJECT_PATHS ...]]
                       [--approve-all] [--stage] [--keep-prior] [--reset]
                       [--interactive] [--ledger LEDGER_PATH]
                       [--staged-out STAGED_OUT] [--root ROOT] [--mock]
                       [--dry-run] [--json] [--verbose]
";
const HELP: &str = "
MiOS WS-DIFFCYCLE Human-In-The-Loop Interactive Diff Auditor

options:
  -h, --help            show this help message and exit
  --list                List all accrued diffs with risk classification and
                        status
  --show PATH           Print the secret-redacted patch of one accrued diff
  --approve-safe        Batch approve all safe-tier modifications (dotfiles,
                        skills, network connections)
  --approve APPROVE_PATHS [APPROVE_PATHS ...]
                        Approve specific file paths for image bake staging
  --reject REJECT_PATHS [REJECT_PATHS ...]
                        Reject/quarantine specific file paths from image bake
                        staging
  --approve-all         Approve all accrued modifications regardless of risk
                        tier
  --stage               Stage approved diffs into staged bake manifest
  --keep-prior          Keep decisions already staged for unchanged diffs that
                        this call does not decide again
  --reset               Withdraw every staged decision (all accrued diffs
                        become pending again)
  --interactive, -i     Run interactive terminal auditing session
  --ledger, --input LEDGER_PATH
                        Path to accrued diffs ledger (default:
                        /var/run/mios/accrued-diffs.json)
  --staged-out, --out STAGED_OUT
                        Path to output staged bake manifest (default:
                        /var/run/mios/staged-bake-diffs.json)
  --root ROOT           System root the accrued paths are relative to
                        (default: /)
  --mock                Run in deterministic mock mode without requiring live
                        host state
  --dry-run             Process review decisions without writing staged
                        manifest to disk
  --json                Output structured JSON envelope
  --verbose, -v         Enable verbose diagnostic logs

With no action on a terminal, an interactive review session starts.
Desktop review: quickshell ipc --path /usr/share/mios/quickshell/Config.qml call diffreview open
";

const FLAGS: &str = "--help --list --approve-safe --approve-all --stage --keep-prior --reset \
                     --interactive --mock --dry-run --json --verbose";
/// Options that take one value, then those that take one or more.
const ONE: &str = "--show --ledger --input --staged-out --out --root";
const MANY: &str = "--approve --reject";

#[derive(Default)]
struct Args(BTreeMap<&'static str, Vec<String>>);

impl Args {
    /// Options as argparse reads them: unique prefixes, `--name=value`, joined short flags.
    fn parse(argv: &[String]) -> Result<Args, String> {
        let mut args = Args::default();
        let mut unknown: Vec<&str> = Vec::new();
        let mut rest = argv.iter().map(String::as_str).peekable();
        while let Some(arg) = rest.next() {
            if arg == "--" {
                unknown.push(arg);
                unknown.extend(rest.by_ref());
            } else if !arg.starts_with("--") {
                match arg.strip_prefix('-').filter(|letters| {
                    !letters.is_empty() && letters.chars().all(|c| "hiv".contains(c))
                }) {
                    Some(letters) => args.0.extend(letters.chars().map(|c| match c {
                        'h' => ("--help", vec![]),
                        'i' => ("--interactive", vec![]),
                        _ => ("--verbose", vec![]),
                    })),
                    None => unknown.push(arg),
                }
            } else if let Some((name, inline)) = resolve(arg)? {
                let (flag, many) = (is_in(FLAGS, name), is_in(MANY, name));
                let mut values: Vec<String> = inline.iter().map(|v| v.to_string()).collect();
                if let (true, Some(value)) = (flag, inline) {
                    return Err(format!(
                        "argument {name}: ignored explicit argument '{value}'"
                    ));
                }
                while !flag && inline.is_none() && (many || values.is_empty()) {
                    let Some(value) = rest.next_if(|next| is_value(next)) else {
                        break;
                    };
                    values.push(value.into());
                }
                if !flag && values.is_empty() {
                    let count = if many { "at least one" } else { "one" };
                    return Err(format!("argument {name}: expected {count} argument"));
                }
                args.0.insert(name, values);
            } else {
                unknown.push(arg);
            }
            if args.has("--help") {
                return Ok(args);
            }
        }
        if unknown.is_empty() {
            Ok(args)
        } else {
            Err(format!("unrecognized arguments: {}", unknown.join(" ")))
        }
    }
    fn has(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }
    fn many(&self, name: &str) -> &[String] {
        self.0.get(name).map_or(&[], Vec::as_slice)
    }
    fn one<'a>(&'a self, name: &str, default: &'a str) -> &'a str {
        self.many(name).first().map_or(default, String::as_str)
    }
    fn staged_out(&self) -> &str {
        self.one("--staged-out", STAGED)
    }
}

fn is_value(arg: &str) -> bool {
    let Some(rest) = arg.strip_prefix('-') else {
        return true;
    };
    // A negative number is a value, and so is text with a space that spells no option.
    rest.is_empty()
        || rest.ends_with(|c: char| c.is_ascii_digit())
            && rest.parse::<f64>().is_ok()
            && rest.bytes().all(|b| b == b'.' || b.is_ascii_digit())
        || arg.contains(' ') && matches!(resolve(arg), Ok(None))
}

fn is_in(names: &str, name: &str) -> bool {
    names.split(' ').any(|n| n == name)
}

/// The option `arg` spells, under its main name, and its `=value`.
fn resolve(arg: &str) -> Result<Option<(&'static str, Option<&str>)>, String> {
    let (typed, value) = arg
        .split_once('=')
        .map_or((arg, None), |(name, value)| (name, Some(value)));
    if !typed.starts_with("--") {
        return Ok(None);
    }
    let names = || [FLAGS, ONE, MANY].into_iter().flat_map(|n| n.split(' '));
    let mut found: Vec<_> = names().filter(|n| n.starts_with(typed)).collect();
    if found.contains(&typed) {
        found.retain(|n| *n == typed);
    }
    match found[..] {
        [] => Ok(None),
        [name] => Ok(Some((
            match name {
                "--input" => "--ledger",
                "--out" => "--staged-out",
                name => name,
            },
            value,
        ))),
        _ => Err(format!(
            "ambiguous option: {arg} could match {}",
            found.join(", ")
        )),
    }
}

/// A decision names paths that are not in the accrued ledger.
#[derive(Debug)]
struct UnknownPaths(Vec<String>);

impl std::fmt::Display for UnknownPaths {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "not in the accrued ledger: {}", self.0.join(", "))
    }
}
impl std::error::Error for UnknownPaths {}

/// An operator-supplied path in the ledger's root-relative form.
fn normalize(path: &str) -> String {
    let path = path.replace('\\', "/");
    path.trim()
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_owned()
}

fn field(entry: &Json, key: &str, default: &str) -> String {
    match entry.get(key) {
        None => default.into(),
        Some(Json::Str(text)) => text.clone(),
        Some(Json::Null) => "None".into(),
        Some(other) => other.dumps(false, false),
    }
}

fn path_of(entry: &Json) -> Outcome<&str> {
    let path = entry.get("path").and_then(Json::as_str);
    Ok(path.ok_or("an entry of the accrued ledger has no path")?)
}

fn has_risk(entry: &Json, risk: &str) -> bool {
    entry.get("risk").and_then(Json::as_str) == Some(risk)
}

fn with_state(entry: &Json, state: &str) -> Json {
    let mut rows = match entry {
        Json::Dict(rows) => rows.clone(),
        _ => vec![],
    };
    rows.retain(|row| row.0 != "audit_state");
    rows.push(("audit_state".into(), Json::Str(state.into())));
    Json::Dict(rows)
}

/// An absent ledger means nothing is accrued yet; an unreadable one is an error, never an empty review.
fn load_entries(args: &Args) -> Outcome<Vec<Json>> {
    let ledger = args.one("--ledger", LEDGER);
    let read = || -> Outcome<Vec<Json>> {
        match Json::parse(&fs::read_to_string(ledger)?)? {
            Json::Dict(mut rows) => match rows.iter().position(|row| row.0 == "entries") {
                None => Ok(vec![]),
                Some(at) => match rows.swap_remove(at).1 {
                    Json::List(entries) if entries.iter().all(|e| matches!(e, Json::Dict(_))) => {
                        Ok(entries)
                    }
                    _ => Err("entries is not a list of objects".into()),
                },
            },
            _ => Err("not a JSON object".into()),
        }
    };
    let mock = args.has("--mock");
    if Path::new(ledger).is_file() {
        match read() {
            Ok(entries) => return Ok(entries),
            Err(e) if !mock => {
                return Err(format!("accrued ledger {ledger} is unreadable: {e}").into())
            }
            Err(e) if args.has("--verbose") => {
                eprintln!("[diff-auditor] Failed to parse ledger: {e}")
            }
            Err(_) => {}
        }
    }
    Ok(if mock {
        serde_json::from_str(MOCK_ENTRIES)?
    } else {
        vec![]
    })
}

/// Decisions already staged. One is carried over only while the entry's last observation is the one
/// the operator looked at; a diff observed again after that is pending again.
fn prior_decisions(args: &Args, entries: &[Json]) -> BTreeMap<String, &'static str> {
    let staged = fs::read_to_string(args.staged_out())
        .ok()
        .and_then(|text| Json::parse(&text).ok())
        .unwrap_or(Json::Null);
    let seen = |entry: &Json| entry.get("last_observed").cloned().unwrap_or(Json::Null);
    let observed: BTreeMap<_, _> = entries
        .iter()
        .filter_map(|e| Some((e.get("path")?.as_str()?, seen(e))))
        .collect();
    let mut prior = BTreeMap::new();
    for (key, state) in [
        ("approved_diffs", "approved"),
        ("rejected_diffs", "rejected"),
    ] {
        let Some(Json::List(items)) = staged.get(key) else {
            continue;
        };
        for item in items {
            let Some(path) = item.get("path").and_then(Json::as_str) else {
                continue;
            };
            if observed.get(path) == Some(&seen(item)) {
                prior.insert(path.to_owned(), state);
            }
        }
    }
    prior
}

/// Entries in review order, high-risk first, with their current state.
fn review(args: &Args, entries: &[Json]) -> Vec<Json> {
    let prior = prior_decisions(args, entries);
    let mut rows: Vec<Json> = entries
        .iter()
        .map(|e| {
            let state = prior.get(&field(e, "path", ""));
            with_state(e, state.copied().unwrap_or("pending"))
        })
        .collect();
    rows.sort_by_cached_key(|e| {
        let rank = match e.get("risk").and_then(Json::as_str) {
            Some("high-risk") => 0,
            Some("safe") => 2,
            _ => 1,
        };
        (rank, field(e, "path", ""))
    });
    rows
}

/// Lines as Python's splitlines() cuts them.
fn split_lines(text: &str) -> Vec<String> {
    let text = text.replace("\r\n", "\n");
    let breaks = |c: char| "\n\r\u{b}\u{c}\u{1c}\u{1d}\u{1e}\u{85}\u{2028}\u{2029}".contains(c);
    text.split_terminator(breaks).map(str::to_owned).collect()
}

/// The accrual analyzer's redaction, plus keyfile secrets (Wi-Fi profiles are a safe-tier path).
fn redact(text: &str) -> Outcome<String> {
    const RULES: [(&str, &str); 3] = [
        (
            r#"(?i)(api[_-]?key|secret|password|token|bearer|passphrase|access[_-]?key)(\s*[:=]\s*)['"]?([^\s'"]+)['"]?"#,
            "${1}${2}[REDACTED]",
        ),
        (
            r"-----BEGIN\s+[A-Z\s]+PRIVATE\s+KEY-----[\s\S]*?-----END\s+[A-Z\s]+PRIVATE\s+KEY-----|-----BEGIN\s+[A-Z\s]+PRIVATE\s+KEY-----",
            "[REDACTED_PRIVATE_KEY]",
        ),
        (
            r"(?im)^([+\- ]?\s*(?:psk|wep-key\d?|private-key-password|pin)\s*=\s*)\S.*$",
            "${1}[REDACTED]",
        ),
    ];
    let mut text = text.to_owned();
    for (pattern, with) in RULES {
        // Python counts the separators 0x1c-0x1f as white space too.
        let pattern = pattern
            .replace(r"\s", r"[\s\x1c-\x1f]")
            .replace(r"\S", r"[^\s\x1c-\x1f]");
        text = regex::Regex::new(&pattern)?
            .replace_all(&text, with)
            .into_owned();
    }
    Ok(text)
}

/// The redacted patch lines of one ledger entry, or why there is none.
/// Only ledger paths are read, so the viewer cannot be pointed at an arbitrary file.
fn entry_patch(root: &str, entries: &[Json], path: &str) -> Outcome<Result<Vec<String>, String>> {
    let known = entries
        .iter()
        .any(|e| e.get("path").and_then(Json::as_str) == Some(path));
    if !known || path.split('/').any(|part| part == "..") {
        return Err(UnknownPaths(vec![path.into()]).into());
    }
    let argv = [
        "git",
        "-C",
        root,
        "diff",
        "--no-color",
        "--no-ext-diff",
        "HEAD",
        "--",
        path,
    ];
    let mut reason = String::new();
    // Kept whole until it is redacted: a form feed inside a secret must not end the match.
    let mut text = String::new();
    match support::run(&argv, None, Some(PATCH_TIMEOUT)) {
        Ok(done) if done.timed_out => {
            reason = format!(
                "git diff timed out after {} seconds",
                PATCH_TIMEOUT.as_secs()
            )
        }
        Ok(done) if done.code == 0 => {
            text = String::from_utf8_lossy(&done.stdout)
                .replace("\r\n", "\n")
                .replace('\r', "\n")
        }
        Ok(done) => {
            let said = String::from_utf8_lossy(&done.stderr);
            let last = said.trim().lines().last();
            reason = last.unwrap_or("git diff failed").into();
        }
        Err(e) => reason = format!("git: {e}"),
    }
    if text.is_empty() {
        // Untracked (or no git root): the whole file is the change.
        let target = Path::new(root).join(path);
        if target.is_file() && !target.is_symlink() {
            let mut raw = Vec::new();
            let read = fs::File::open(&target)
                .and_then(|f| f.take(PATCH_MAX_BYTES as u64 + 1).read_to_end(&mut raw));
            if let Err(e) = read {
                return Ok(Err(e.to_string()));
            }
            if raw.contains(&0) {
                return Ok(Err("binary file".into()));
            }
            raw.truncate(PATCH_MAX_BYTES);
            text = format!("--- /dev/null\n+++ b/{path}\n");
            for line in split_lines(&String::from_utf8_lossy(&raw)) {
                text.push_str(&format!("+{line}\n"));
            }
        } else if reason.is_empty() {
            reason = "no patch: the file is absent or unchanged against HEAD".into();
        }
    }
    if text.is_empty() {
        return Ok(Err(reason));
    }
    Ok(Ok(split_lines(&redact(&text)?)))
}

fn write_atomic(target: &str, text: &str) -> io::Result<()> {
    if let Some(parent) = Path::new(target).parent() {
        let _ = fs::create_dir_all(parent);
    }
    let stamp = chrono::Utc::now().timestamp_millis();
    let part = format!("{target}.tmp.{}.{stamp}", std::process::id());
    let mut file = fs::File::create_new(&part)?;
    let done = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&part, target));
    if done.is_err() {
        let _ = fs::remove_file(&part);
    }
    done
}

struct Staging {
    manifest: Vec<(&'static str, Json)>,
    /// Approved, rejected, pending.
    counts: [usize; 3],
    written: bool,
}

/// Build the bake manifest and write it once anything is decided. Rejection wins over approval.
/// `batch` lets --approve-all, --approve-safe and --keep-prior apply; a session decides path by path.
fn stage(
    args: &Args,
    entries: &[Json],
    approve: &[String],
    reject: &[String],
    batch: bool,
) -> Outcome<Staging> {
    let known = entries
        .iter()
        .map(path_of)
        .collect::<Outcome<BTreeSet<_>>>()?;
    let approve: BTreeSet<String> = approve.iter().map(|p| normalize(p)).collect();
    let reject: BTreeSet<String> = reject.iter().map(|p| normalize(p)).collect();
    let unknown: Vec<String> = approve
        .union(&reject)
        .filter(|p| !known.contains(p.as_str()))
        .cloned()
        .collect();
    if !unknown.is_empty() {
        return Err(UnknownPaths(unknown).into());
    }
    let on = |flag| batch && args.has(flag);
    let (all, safe) = (on("--approve-all"), on("--approve-safe"));
    let prior = if on("--keep-prior") {
        prior_decisions(args, entries)
    } else {
        BTreeMap::new()
    };
    let mut groups: [Vec<Json>; 3] = Default::default();
    for entry in entries {
        let path = path_of(entry)?;
        let named = approve.contains(path);
        let before = prior.get(path).copied();
        let (group, state) = if reject.contains(path) || (before == Some("rejected") && !named) {
            (1, "rejected")
        } else if all || named || before.is_some() || (safe && has_risk(entry, "safe")) {
            (0, "approved")
        } else {
            (2, "pending")
        };
        groups[group].push(with_state(entry, state));
    }
    let counts = [groups[0].len(), groups[1].len(), groups[2].len()];
    let text = |value: &str| Json::Str(value.into());
    let count = |value: usize| Json::Int(value as i64);
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.6f+00:00");
    let [approved, rejected, pending] = groups;
    let status = if counts[0] > 0 {
        "staged"
    } else {
        "no_changes_staged"
    };
    let mut manifest = vec![
        ("schema_version", text("1.0")),
        ("staged_at", text(&now.to_string())),
        ("staged_by", text("operator")),
        ("source_ledger", text(args.one("--ledger", LEDGER))),
        ("total_accrued", count(entries.len())),
        ("total_approved", count(counts[0])),
        ("total_rejected", count(counts[1])),
        ("total_pending", count(counts[2])),
        ("bake_ready", Json::Bool(counts[0] > 0)),
        ("approved_diffs", Json::List(approved)),
        ("rejected_diffs", Json::List(rejected)),
        ("pending_diffs", Json::List(pending)),
        ("status", text(status)),
    ];
    // A rejection is a decision too: it is recorded so a later session does not ask again.
    let written = !args.has("--dry-run") && counts[0] + counts[1] > 0;
    if written {
        let body = dict(manifest.clone()).pretty(2, true, true);
        write_atomic(args.staged_out(), &body)
            .map_err(|e| format!("{}: {e}", args.staged_out()))?;
        manifest.push(("staged_manifest_file", text(args.staged_out())));
    }
    Ok(Staging {
        manifest,
        counts,
        written,
    })
}

fn reset(args: &Args) -> io::Result<bool> {
    let remove = !args.has("--dry-run") && Path::new(args.staged_out()).is_file();
    if remove {
        fs::remove_file(args.staged_out())?;
    }
    Ok(remove)
}

fn describe(entry: &Json) -> String {
    let tag = format!("[{}]", field(entry, "risk", "review").to_uppercase());
    let state = match field(entry, "audit_state", "pending").as_str() {
        "pending" => String::new(),
        state => format!("  <{state}>"),
    };
    format!(
        "{tag:<12} {}  {} ({} bytes){state}",
        field(entry, "status", " "),
        field(entry, "path", "None"),
        field(entry, "size_bytes", "0"),
    )
}

/// One trimmed line from the terminal; None when it closed or the operator pressed Ctrl-C.
fn ask_terminal(prompt: &str) -> Option<String> {
    extern "C" fn wake(_: libc::c_int) {}
    print!("{prompt}");
    io::stdout().flush().ok()?;
    // SAFETY: both structs are zero-initialised C data, and the handler does nothing. Without
    // SA_RESTART the pending read returns EINTR, which fill_buf reports instead of retrying.
    let old = unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        let mut new: libc::sigaction = std::mem::zeroed();
        new.sa_sigaction = wake as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::sigaction(libc::SIGINT, &new, &mut old);
        old
    };
    let mut line = Vec::new();
    let mut input = io::stdin().lock();
    let whole = loop {
        let Ok(bytes) = input.fill_buf() else {
            break false;
        };
        let end = bytes.iter().position(|b| *b == b'\n');
        let used = end.map_or(bytes.len(), |at| at + 1);
        line.extend_from_slice(&bytes[..used]);
        input.consume(used);
        if end.is_some() || used == 0 {
            break !line.is_empty();
        }
    };
    // SAFETY: `old` is the disposition the first call returned.
    unsafe { libc::sigaction(libc::SIGINT, &old, std::ptr::null_mut()) };
    whole.then(|| String::from_utf8_lossy(&line).trim().to_owned())
}

/// Terminal review: one decision per diff, then one confirmation. Nothing is written before it.
/// Returns 1 when the operator left without staging.
fn session(
    args: &Args,
    ask: &mut dyn FnMut(&str) -> Option<String>,
    out: &mut dyn Write,
) -> Outcome<i32> {
    let ledger = load_entries(args)?;
    let entries = review(args, &ledger);
    if entries.is_empty() {
        writeln!(out, "[diff-auditor] No accrued diffs to review.")?;
        return Ok(0);
    }
    let mut decisions: BTreeMap<String, String> = BTreeMap::new();
    for entry in &entries {
        let state = field(entry, "audit_state", "");
        let path = path_of(entry)?;
        if state != "pending" {
            decisions.insert(path.into(), state);
        }
    }
    let had_prior = !decisions.is_empty();
    let count = |risk| entries.iter().filter(|e| has_risk(e, risk)).count();
    writeln!(
        out,
        "[diff-auditor] {} accrued diffs: {} high-risk, {} review, {} safe",
        entries.len(),
        count("high-risk"),
        count("review"),
        count("safe")
    )?;
    if had_prior {
        writeln!(
            out,
            "[diff-auditor] {} carry a decision from an earlier session (shown in <>).",
            decisions.len()
        )?;
    }
    writeln!(out, "  a = approve   r = reject   s = skip (keeps its state)   u = undecide (pending again)\n  d = show diff   q = quit without staging\n")?;

    for (index, entry) in entries.iter().enumerate() {
        let path = path_of(entry)?;
        writeln!(out, "({}/{}) {}", index + 1, entries.len(), describe(entry))?;
        loop {
            let answer = ask("  [a/r/s/u/d/q] > ").map(|a| a.to_lowercase());
            match answer.as_deref() {
                None | Some("q" | "quit") => {
                    writeln!(out, "{LEFT}")?;
                    return Ok(1);
                }
                Some("d" | "diff") => {
                    match entry_patch(args.one("--root", "/"), &ledger, &normalize(path))? {
                        Ok(lines) => {
                            write_patch(out, &lines, "  ")?;
                        }
                        Err(reason) => writeln!(out, "  (no patch to show: {reason})")?,
                    }
                }
                Some("a" | "approve") => {
                    if has_risk(entry, "high-risk") {
                        let typed = ask(&format!(
                            "  HIGH-RISK change to {path}. Type 'yes' to approve it > "
                        ));
                        let Some(typed) = typed else {
                            writeln!(out, "{LEFT}")?;
                            return Ok(1);
                        };
                        if typed.to_lowercase() != "yes" {
                            writeln!(out, "  not approved")?;
                            continue;
                        }
                    }
                    decisions.insert(path.into(), "approved".into());
                    break;
                }
                Some("r" | "reject") => {
                    decisions.insert(path.into(), "rejected".into());
                    break;
                }
                // A skip keeps whatever an earlier session decided; a new diff stays pending.
                Some("s" | "skip" | "") => break,
                Some("u" | "undecide") => {
                    decisions.remove(path);
                    break;
                }
                Some(_) => writeln!(out, "  a, r, s, u, d or q")?,
            }
        }
    }

    let (approved, rejected): (Vec<_>, Vec<_>) = decisions
        .into_iter()
        .partition(|(_, state)| state == "approved");
    let paths = |rows: Vec<(String, String)>| rows.into_iter().map(|r| r.0).collect::<Vec<_>>();
    let (approved, rejected) = (paths(approved), paths(rejected));
    writeln!(
        out,
        "\n[diff-auditor] {} approved, {} rejected, {} pending",
        approved.len(),
        rejected.len(),
        entries
            .len()
            .saturating_sub(approved.len() + rejected.len())
    )?;
    for (sign, group) in [('+', &approved), ('-', &rejected)] {
        for path in group {
            writeln!(out, "  {sign} {path}")?;
        }
    }
    let decided = !approved.is_empty() || !rejected.is_empty();
    if !decided && !had_prior {
        writeln!(out, "[diff-auditor] No decision made; nothing staged.")?;
        return Ok(0);
    }
    let confirm = ask(if decided {
        "Stage these decisions for the next image bake? [y/N] > "
    } else {
        "Withdraw every staged decision? [y/N] > "
    });
    if !confirm.is_some_and(|c| ["y", "yes"].contains(&c.to_lowercase().as_str())) {
        writeln!(out, "[diff-auditor] Not staged; no decision was recorded.")?;
        return Ok(1);
    }
    if !decided {
        reset(args)?;
        writeln!(out, "{WITHDRAWN}")?;
    } else if stage(args, &ledger, &approved, &rejected, false)?.written {
        let staged = args.staged_out();
        writeln!(out, "[diff-auditor] Manifest written to: {staged}")?;
    } else {
        writeln!(out, "[diff-auditor] Dry run: manifest not written.")?;
    }
    Ok(0)
}

fn write_patch(out: &mut dyn Write, lines: &[String], indent: &str) -> io::Result<()> {
    let shown = &lines[..lines.len().min(PATCH_MAX_LINES)];
    writeln!(out, "{}", shown.join("\n"))?;
    if lines.len() > shown.len() {
        let more = lines.len() - shown.len();
        writeln!(out, "{indent}... {more} more lines not shown")?;
    }
    Ok(())
}

fn dict(rows: Vec<(&str, Json)>) -> Json {
    Json::Dict(
        rows.into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

/// Print one JSON reply: its status first, then `rows`.
fn reply(status: &str, rows: Vec<(&str, Json)>) {
    let mut all = vec![("status", Json::Str(status.into()))];
    all.extend(rows);
    println!("{}", dict(all).pretty(2, false, true));
}

fn show(args: &Args, path: &str) -> Outcome<()> {
    let path = normalize(path);
    let patch = entry_patch(args.one("--root", "/"), &load_entries(args)?, &path)?;
    if args.has("--json") {
        let (available, reason) = match &patch {
            Ok(_) => (true, String::new()),
            Err(reason) => (false, reason.clone()),
        };
        let lines = patch.unwrap_or_default();
        let shown = &lines[..lines.len().min(PATCH_MAX_LINES)];
        let mut rows = vec![
            ("path", Json::Str(path)),
            ("available", Json::Bool(available)),
            ("patch", Json::Str(shown.join("\n"))),
            ("truncated", Json::Bool(lines.len() > shown.len())),
        ];
        if available {
            rows.push(("total_lines", Json::Int(lines.len() as i64)));
        }
        rows.push(("reason", Json::Str(reason)));
        reply("ok", rows);
    } else {
        match patch {
            Ok(lines) => write_patch(&mut io::stdout().lock(), &lines, "")?,
            Err(reason) => println!("[diff-auditor] No patch to show for {path}: {reason}"),
        }
    }
    Ok(())
}

fn act(args: &Args) -> Outcome<i32> {
    let json = args.has("--json");
    let decides = ["--approve-safe", "--approve", "--reject", "--approve-all"]
        .iter()
        .any(|flag| args.has(flag));
    let processes = decides || args.has("--stage") || args.has("--mock");
    let list = args.has("--list");
    let path = args.one("--show", "");
    if !list && !path.is_empty() {
        show(args, path)?;
    } else if !list && args.has("--reset") {
        if decides {
            return Err("--reset cannot be combined with an approval or a rejection".into());
        }
        let removed = reset(args)?;
        if json {
            let result = dict(vec![
                ("status", Json::Str("reset".into())),
                ("staged_manifest_file", Json::Str(args.staged_out().into())),
                ("removed", Json::Bool(removed)),
            ]);
            reply("ok", vec![("reset", result)]);
        } else {
            println!("{WITHDRAWN}");
        }
    } else if !list && args.has("--interactive")
        || !list && !processes && !json && io::stdin().is_terminal() && io::stdout().is_terminal()
    {
        if json {
            return Err("--interactive cannot be combined with --json".into());
        }
        return session(args, &mut ask_terminal, &mut io::stdout());
    } else if !list && processes {
        let done = stage(
            args,
            &load_entries(args)?,
            args.many("--approve"),
            args.many("--reject"),
            true,
        )?;
        if json {
            reply("ok", vec![("staged_manifest", dict(done.manifest))]);
        } else {
            let [approved, rejected, pending] = done.counts;
            println!("[diff-auditor] Staged {approved} approved diffs ({rejected} rejected, {pending} pending)");
            if done.written {
                println!("[diff-auditor] Manifest written to: {}", args.staged_out());
            }
        }
    } else {
        let entries = review(args, &load_entries(args)?);
        if json {
            let total = Json::Int(entries.len() as i64);
            reply(
                "ok",
                vec![("total", total), ("entries", Json::List(entries))],
            );
        } else {
            println!(
                "[diff-auditor] Accrued Modifications ({} items):",
                entries.len()
            );
            for entry in &entries {
                println!("  {}", describe(entry));
            }
        }
    }
    Ok(0)
}

pub fn main(argv: &[String]) -> i32 {
    support::quiet_pipe();
    let args = match Args::parse(argv) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("{USAGE}mios diff audit: error: {e}");
            return 2;
        }
    };
    if args.has("--help") {
        print!("{USAGE}{HELP}");
        return 0;
    }
    let error = match act(&args) {
        Ok(code) => return code,
        Err(error) => error,
    };
    let unknown = error.downcast_ref::<UnknownPaths>();
    let text = Json::Str(error.to_string());
    match unknown {
        _ if !args.has("--json") => eprintln!("[diff-auditor] Error: {error}"),
        Some(UnknownPaths(paths)) => {
            let paths = paths.iter().cloned().map(Json::Str).collect();
            let rows = vec![("error", text), ("unknown_paths", Json::List(paths))];
            reply("error", rows);
        }
        None => reply("error", vec![("error", text)]),
    }
    if unknown.is_some() {
        2
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RC: &str = "etc/skel/.bashrc";

    fn parse(line: &str) -> Result<Args, String> {
        let argv: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        Args::parse(&argv)
    }

    #[test]
    fn arguments_read_as_argparse_does() {
        let args = parse("--approve a b --dry --inp=x -iv").unwrap();
        assert_eq!(args.many("--approve"), ["a", "b"]);
        assert_eq!(args.one("--ledger", ""), "x");
        assert_eq!(parse("--approve -1 -v").unwrap().many("--approve"), ["-1"]);
        assert!(args.has("--dry-run") && args.has("--interactive") && args.has("--verbose"));
        for (line, error) in [
            (
                "--st",
                "ambiguous option: --st could match --stage, --staged-out",
            ),
            (
                "--approve --json",
                "argument --approve: expected at least one argument",
            ),
            (
                "--ledger --list",
                "argument --ledger: expected one argument",
            ),
            ("--list=x", "argument --list: ignored explicit argument 'x'"),
            ("bake --nope", "unrecognized arguments: bake --nope"),
            ("--approve a -- b", "unrecognized arguments: -- b"),
        ] {
            assert_eq!(parse(line).err().as_deref(), Some(error), "{line}");
        }
    }

    #[test]
    fn accrued_diffs_are_shown_redacted_and_staged_as_decided() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("ledger.json");
        let entries = r#"{"entries": [
            {"path": "etc/skel/.bashrc", "status": "M ", "size_bytes": 40, "risk": "safe", "last_observed": "t1"},
            {"path": ".config/mios/theme.toml", "status": "??", "size_bytes": 9, "risk": "safe", "last_observed": "t1"},
            {"path": "etc/pam.d/system-auth", "status": "M ", "size_bytes": 28, "risk": "high-risk", "last_observed": "t1"},
            {"path": "srv/x.conf", "status": "??", "size_bytes": 4, "risk": "review", "last_observed": "t1"}]}"#;
        fs::write(&ledger, entries).unwrap();
        fs::create_dir_all(dir.path().join("etc/skel")).unwrap();
        let root = dir.path().to_str().unwrap();
        let with = |extra: &str| {
            let paths = format!("--ledger {root}/ledger.json --staged-out={root}/run/staged.json");
            parse(&format!("{paths} --root {root} {extra}")).unwrap()
        };
        let decide = |extra: &str| -> Outcome<Staging> {
            let args = with(extra);
            let (approve, reject) = (args.many("--approve"), args.many("--reject"));
            stage(&args, &load_entries(&args)?, approve, reject, true)
        };
        let args = with("");
        let staged = || Path::new(args.staged_out()).exists();

        // Without a git tree the whole file is the change.
        let entries = load_entries(&args).unwrap();
        let patch = |text: &str| {
            fs::write(dir.path().join(RC), text).unwrap();
            entry_patch(root, &entries, RC).unwrap()
        };
        assert_eq!(patch("\0\x01").unwrap_err(), "binary file");
        assert_eq!(
            patch("alias ll=\"ls -l\"\npassword = hunter2\nkey-mgmt=wpa-psk\npsk=correct horse\n")
                .unwrap(),
            [
                "--- /dev/null",
                "+++ b/etc/skel/.bashrc",
                "+alias ll=\"ls -l\"",
                "+password = [REDACTED]",
                "+key-mgmt=wpa-psk",
                "+psk=[REDACTED]"
            ]
        );
        for tail in ["init -q", "add etc", "-c commit.gpgsign=false commit -qm t"] {
            let mut argv = vec!["git", "-C", root, "-c", "user.name=t", "-c", "user.email=t"];
            argv.extend(tail.split(' '));
            assert_eq!(support::run(&argv, None, None).unwrap().code, 0, "{tail}");
        }
        // A line separator inside a secret does not expose its tail.
        let text =
            patch("alias ll=\"ls -l\"\npsk=abc\u{c}tail\npin=1\u{2028}tail\npassword\u{1f}=tail\n");
        let text = text.unwrap().join("\n");
        assert!(text.starts_with("diff --git ") && text.contains("+psk=[REDACTED]"));
        assert!(
            text.contains("\n alias ll="),
            "an unchanged line is context"
        );
        assert!(!text.contains("tail"), "{text}");
        assert_eq!(
            redact("+-----BEGIN RSA PRIVATE KEY-----\n+x\n-----END RSA PRIVATE KEY-----\n")
                .unwrap(),
            "+[REDACTED_PRIVATE_KEY]\n"
        );
        assert!(entry_patch("/", &entries, "../../etc/shadow").is_err());

        let error = decide("--approve etc/skel/.bashrc usr/bin/no --reject=/a");
        let error = error.err().unwrap();
        let unknown = error.downcast_ref::<UnknownPaths>().unwrap();
        assert_eq!(unknown.0, ["a", "usr/bin/no"]);
        assert!(!staged());

        let play = |answers: &str| {
            let mut answers = answers.split(' ').map(str::to_owned);
            let mut out = Vec::new();
            let code = session(&args, &mut |_| answers.next(), &mut out).unwrap();
            (code, String::from_utf8(out).unwrap())
        };
        for left in ["a yes r q", "a yes r", "r r a a n"] {
            assert_eq!(play(left).0, 1, "{left}");
            assert!(!staged(), "{left}");
        }
        // "y" is not "yes" for the high-risk diff: asked again, then skipped.
        let (code, text) = play("a y s r s a y");
        assert_eq!(code, 0);
        for part in [
            "(1/4) [HIGH-RISK]  M   etc/pam.d/system-auth (28 bytes)\n  not approved\n",
            "\n[diff-auditor] 1 approved, 1 rejected, 2 pending\n  + etc/skel/.bashrc\n  - srv/x.conf\n[diff-auditor] Manifest written to: ",
        ] {
            assert!(text.contains(part), "{text}");
        }
        // A typed yes approves it, an undecided diff is pending again and a skipped one stays approved.
        let (code, text) = play("a yes u s s y");
        assert_eq!(code, 0);
        assert!(
            text.contains(" 2 approved, 0 rejected, 2 pending\n  + etc/pam.d/system-auth\n  + etc/skel/.bashrc\n[diff-auditor] Manifest written"),
            "{text}"
        );
        let (code, text) = play("u u s u y");
        assert_eq!(code, 0);
        assert!(text.ends_with(&format!("{WITHDRAWN}\n")), "{text}");
        assert!(!staged());

        let (code, text) = play("s s s d s");
        assert!(code == 0 && text.contains("+psk=[REDACTED]") && !text.contains("tail"));
        assert_eq!(decide("--approve-all --dry-run").unwrap().counts, [4, 0, 0]);
        // The leading dot is part of the name.
        assert!(decide("--approve config/mios/theme.toml").is_err());
        assert!(!staged());

        for (extra, counts) in [
            ("--approve srv/x.conf --reject etc/skel/.bashrc", [1, 1, 2]),
            ("--approve-safe", [2, 0, 2]),
            ("--approve-all --reject etc/pam.d/system-auth", [3, 1, 0]),
            // Without --keep-prior the earlier decisions are gone.
            ("--reject etc/pam.d/system-auth", [0, 1, 3]),
            (
                "--approve ./.config/mios/theme.toml --approve-safe --reject srv/x.conf etc/skel/.bashrc",
                [1, 2, 1],
            ),
            ("--approve srv/x.conf --keep-prior", [2, 1, 1]),
        ] {
            let done = decide(extra).unwrap();
            assert_eq!(done.counts, counts, "{extra}");
            let ready = ("bake_ready", Json::Bool(counts[0] > 0));
            assert!(done.written && done.manifest.contains(&ready), "{extra}");
        }
        // Only the diff observed again is pending again.
        let text = fs::read_to_string(&ledger).unwrap().replacen("t1", "t2", 1);
        fs::write(&ledger, text).unwrap();
        let prior = prior_decisions(&args, &load_entries(&args).unwrap());
        assert!(prior
            .into_keys()
            .eq([".config/mios/theme.toml", "srv/x.conf"]));
        assert!(reset(&args).unwrap());
        assert!(!reset(&args).unwrap());

        fs::write(&ledger, "{ not json").unwrap();
        assert!(load_entries(&args).is_err());
        assert!(!staged());
        fs::remove_file(&ledger).unwrap();
        let (code, text) = play("");
        assert!(code == 0 && text.contains("No accrued diffs"), "{text}");
    }
}
