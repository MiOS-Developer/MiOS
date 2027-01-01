// AI-hint: Records files changed since the last commit, and merges those per-boot snapshots into one ledger sorted by risk for operator review.
// AI-related: usr/libexec/mios/deploy/diff_accrual.py, src/mios-rs/mios-runtime/src/port/diff_auditor.rs, usr/share/doc/mios/adr/0018-shutdown-diff-snapshotting-and-boot-cycle-accrual.md
use crate::support::{self, float_repr, Json, Outcome};
use std::{
    collections::HashMap,
    fs,
    io::{ErrorKind, Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("diff_accrual.py", main), ("mios-diff-accrue", main)];

const USAGE: &str = "\
usage: diff_accrual.py [-h] [--snapshots-dir DIR] [--ledger-out FILE] [--path PATH] [--mock] [--dry-run] [--json] [-v]
       diff_accrual.py snapshot [--root DIR] [--output-dir DIR] [--boot-id ID] [--timeout-secs SECS]
       diff_accrual.py accrue [--snapshots-dir DIR] [--ledger-out FILE] [--mock] [--dry-run] [--json] [-v]
       diff_accrual.py classify --path PATH [--json]
       diff_accrual.py status [--ledger FILE] [--json]
";

const HIGH_RISK: &[&str] = &[
    "etc/pam.d/*",
    "etc/shadow*",
    "etc/sudoers*",
    "usr/bin/*",
    "usr/sbin/*",
    "usr/lib/systemd/*",
    "etc/systemd/*",
    "etc/kargs.d/*",
    "etc/kernel/*",
    "etc/nftables/*",
    "usr/share/mios/security/egress.nft",
    "etc/containers/*",
    "etc/crio/*",
];
const SAFE: &[&str] = &[
    ".config/*",
    "config/*",
    "etc/skel/*",
    "var/lib/mios/ai/skills/*",
    "etc/NetworkManager/system-connections/*",
    "usr/share/doc/*",
    "usr/share/mios/themes/*",
    "*.md",
];

const MOCK: &str = r#"[
{"timestamp": "20260826T200000Z", "boot_id": "mockboot01", "changes": [
  {"path": "var/lib/mios/ai/skills/custom-agent.md", "status": "??", "type": "untracked", "size_bytes": 1024, "risk": "safe"},
  {"path": "etc/skel/.bashrc", "status": "M ", "type": "modified", "size_bytes": 350, "risk": "safe"}]},
{"timestamp": "20260826T210000Z", "boot_id": "mockboot02", "changes": [
  {"path": "etc/pam.d/system-auth", "status": "M ", "type": "modified", "size_bytes": 512, "risk": "high-risk"},
  {"path": "etc/mios/profile.toml", "status": "M ", "type": "modified", "size_bytes": 2048, "risk": "high-risk"}]}
]"#;

/// `text` with key=value secrets and PEM private keys replaced. On Err the caller must withhold the text.
pub fn redact_secrets(text: &str) -> Outcome<String> {
    let pair = regex::Regex::new(
        r#"(?i)(api[_-]?key|secret|password|token|bearer|passphrase|access[_-]?key)(\s*[:=]\s*)['"]?([^\s'"]+)['"]?"#,
    )?;
    let key = regex::Regex::new(
        r"(?s)-----BEGIN\s+[A-Z\s]+PRIVATE\s+KEY-----.*?-----END\s+[A-Z\s]+PRIVATE\s+KEY-----|-----BEGIN\s+[A-Z\s]+PRIVATE\s+KEY-----",
    )?;
    let text = pair.replace_all(text, "${1}${2}[REDACTED]");
    Ok(key
        .replace_all(&text, "[REDACTED_PRIVATE_KEY]")
        .into_owned())
}

/// `path` from the root of the tree, with one spelling for each file.
fn from_root(path: &str) -> String {
    let path = path.replace('\\', "/");
    path.trim_start_matches("./")
        .trim_start_matches('/')
        .to_owned()
}

fn classify_risk(path: &str) -> &'static str {
    let path = &*from_root(path);
    // `*` crosses directory separators, and appears only at one end of a pattern.
    let listed = |patterns: &[&str]| {
        patterns.iter().any(|pattern| {
            if let Some(start) = pattern.strip_suffix('*') {
                path.starts_with(start)
            } else if let Some(end) = pattern.strip_prefix('*') {
                path.ends_with(end)
            } else {
                path == *pattern
            }
        })
    };
    if listed(HIGH_RISK) {
        "high-risk"
    } else if listed(SAFE) {
        "safe"
    } else if path.starts_with("etc/") {
        "high-risk"
    } else {
        "review"
    }
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn atomic_write_json(target: &str, data: &Json) -> Outcome<()> {
    if let Some(parent) = Path::new(target).parent() {
        let _ = fs::create_dir_all(parent);
    }
    let stamp = chrono::Utc::now().timestamp_millis();
    let scratch = format!("{target}.tmp.{}.{stamp}", std::process::id());
    let write = || {
        let mut file = fs::File::create(&scratch)?;
        file.write_all(data.pretty(2, true, true).as_bytes())?;
        file.sync_all()?;
        fs::rename(&scratch, target)
    };
    write().map_err(|error| {
        let _ = fs::remove_file(&scratch);
        format!("cannot write {target}: {error}").into()
    })
}

/// Whether the command succeeded, and its output; None when `limit` seconds passed first.
/// support::run would then wait for the pipe, which a helper the command started can keep open.
fn finish_within(mut command: Command, limit: f64) -> std::io::Result<Option<(bool, Vec<u8>)>> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let (send, output) = mpsc::channel();
    if let Some(mut pipe) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = send.send(pipe.read_to_end(&mut bytes).map(|_| bytes));
        });
    }
    let limit = Duration::try_from_secs_f64(limit.max(0.0)).unwrap_or(Duration::MAX);
    let Ok(bytes) = output.recv_timeout(limit) else {
        let _ = child.kill();
        child.wait()?;
        return Ok(None);
    };
    Ok(Some((child.wait()?.success(), bytes?)))
}

fn git_changes(root: &Path, limit: f64) -> Outcome<Vec<Json>> {
    let git_dir = root.join(".git");
    if !git_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut git = Command::new("git");
    git.arg("--git-dir").arg(git_dir);
    git.arg("--work-tree").arg(root);
    git.args(["status", "--porcelain=v1", "-uall"]);
    let done = finish_within(git, limit).map_err(|error| format!("Git status failed: {error}"))?;
    let Some((passed, bytes)) = done else {
        return Err(format!("Snapshot timed out after {}s", float_repr(limit)).into());
    };
    if !passed {
        return Ok(Vec::new());
    }
    let listing = String::from_utf8_lossy(&bytes);
    let rows = listing
        .lines()
        .filter_map(|line| Some((line.get(..2)?.trim(), line.get(3..)?.trim())));
    Ok(rows
        .map(|(status, path)| {
            let bare = path.strip_prefix('"').and_then(|p| p.strip_suffix('"'));
            let path = bare.unwrap_or(path).replace('\\', "/");
            let found = fs::metadata(root.join(&path)).ok();
            let size = found.filter(|f| f.is_file()).map_or(0, |f| f.len());
            let kind = match status {
                "??" => "untracked",
                s if s.contains('M') => "modified",
                s if s.contains('D') => "deleted",
                _ => "added",
            };
            dict([
                ("path", text(&path)),
                ("status", text(status)),
                ("type", text(kind)),
                ("size_bytes", Json::Int(size as i64)),
                ("risk", text(classify_risk(&path))),
            ])
        })
        .collect())
}

fn snapshot(args: &Args) -> Outcome<String> {
    let start = Instant::now();
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let random = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
    let boot_id = match args.get("boot_id", "") {
        "" => random.get(..8).unwrap_or_default(),
        given => given,
    };
    let default_root = std::env::var("MIOS_ROOT").unwrap_or_else(|_| "/".into());
    let root = args.get("root", &default_root);
    let files = git_changes(Path::new(root), args.timeout).unwrap_or_else(|error| {
        eprintln!("[diff-accrual] {error}");
        Vec::new()
    });
    let took = (start.elapsed().as_secs_f64() * 100_000.0).round() / 100.0;
    let total = files.len();
    let record = dict([
        ("schema_version", text("1.0")),
        ("timestamp", text(&stamp)),
        ("boot_id", text(boot_id)),
        ("root", text(root)),
        ("duration_ms", Json::Float(took)),
        ("total_files", Json::Int(total as i64)),
        ("total_changes", Json::Int(total as i64)),
        ("files", Json::List(files.clone())),
        ("changes", Json::List(files)),
        ("status", text("ok")),
    ]);
    let target = Path::new(&args.dir()?).join(format!("{stamp}-{boot_id}.json"));
    atomic_write_json(&target.to_string_lossy(), &record)?;
    Ok(format!(
        "[diff-accrual] Snapshot recorded: {total} changes in {}ms\n",
        float_repr(took)
    ))
}

/// The newest record of each path, in the order the paths were first seen.
#[derive(Default)]
struct Accrued {
    rows: Vec<Json>,
    seen: HashMap<String, usize>,
}

impl Accrued {
    fn add(&mut self, snap: &Json) -> Outcome<()> {
        if !matches!(snap, Json::Dict(_)) {
            return Err("not a JSON object".into());
        }
        let mut items: &[Json] = &[];
        for key in ["changes", "files"] {
            match snap.get(key) {
                Some(Json::List(rows)) if !rows.is_empty() => {
                    items = rows;
                    break;
                }
                None | Some(Json::Null | Json::Bool(false) | Json::Int(0) | Json::List(_)) => {}
                Some(Json::Str(value)) if value.is_empty() => {}
                Some(Json::Dict(rows)) if rows.is_empty() => {}
                Some(_) => return Err(format!("{key} is not a list").into()),
            }
        }
        for item in items {
            let path = item.get("path").and_then(Json::as_str);
            let path = &*from_root(path.ok_or("a change has no path")?);
            if path.is_empty() {
                continue;
            }
            let field = |from: &Json, key, default| from.get(key).cloned().unwrap_or(default);
            let row = dict([
                ("path", text(path)),
                ("status", field(item, "status", text("M"))),
                ("type", field(item, "type", text("modified"))),
                ("size_bytes", field(item, "size_bytes", Json::Int(0))),
                // Never the snapshot's own word for it.
                ("risk", text(classify_risk(path))),
                ("last_observed", field(snap, "timestamp", Json::Null)),
                ("boot_id", field(snap, "boot_id", Json::Null)),
            ]);
            match self.seen.get(path) {
                Some(&index) => self.rows[index] = row,
                None => {
                    self.seen.insert(path.into(), self.rows.len());
                    self.rows.push(row);
                }
            }
        }
        Ok(())
    }
}

fn ingest(args: &Args) -> Outcome<Vec<Json>> {
    let dir = args.dir()?;
    let dir = Path::new(&dir);
    let mut files = Vec::new();
    if dir.is_dir() {
        for found in fs::read_dir(dir)? {
            files.push(found?.path());
        }
    }
    let mut accrued = Accrued::default();
    if args.on("mock") && files.is_empty() {
        if let Json::List(snaps) = Json::parse(MOCK)? {
            snaps.iter().try_for_each(|snap| accrued.add(snap))?;
        }
    }
    files.sort();
    files.retain(|file| file.as_os_str().as_encoded_bytes().ends_with(b".json"));
    for file in files {
        // Unreadable or truncated files are skipped; readable ones of the wrong shape stop the run before it writes a ledger.
        let snap = match fs::read_to_string(&file) {
            Err(error) if error.kind() == ErrorKind::InvalidData => {
                return Err(format!("{}: {error}", file.display()).into())
            }
            read => read.map_err(Into::into).and_then(|body| Json::parse(&body)),
        };
        match snap {
            Ok(snap) => accrued
                .add(&snap)
                .map_err(|error| format!("{}: {error}", file.display()))?,
            Err(error) if args.on("verbose") => {
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                eprintln!("[diff-accrual] Skipped invalid snapshot {name}: {error}");
            }
            Err(_) => {}
        }
    }
    Ok(accrued.rows)
}

fn accrue(args: &Args) -> Outcome<String> {
    let mut entries = ingest(args)?;
    let total = entries.len() as i64;
    fn key<'a>(row: &'a Json, name: &str) -> Option<&'a str> {
        row.get(name).and_then(Json::as_str)
    }
    let tier = |risk| -> Vec<Json> {
        let rows = entries.iter();
        rows.filter(|row| key(row, "risk") == Some(risk))
            .cloned()
            .collect()
    };
    let (safe, high, review) = (tier("safe"), tier("high-risk"), tier("review"));
    let counts = [safe.len(), high.len(), review.len()];
    entries.sort_by(|a, b| {
        let order = |row| (key(row, "risk"), key(row, "path"));
        order(a).cmp(&order(b))
    });
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.6f+00:00");
    let mut ledger = dict([
        ("schema_version", text("1.0")),
        ("generated_at", text(&now.to_string())),
        ("total_diffs", Json::Int(total)),
        ("total_accrued", Json::Int(total)),
        ("safe_count", Json::Int(counts[0] as i64)),
        ("high_risk_count", Json::Int(counts[1] as i64)),
        ("review_count", Json::Int(counts[2] as i64)),
        ("safe_diffs", Json::List(safe)),
        ("high_risk_diffs", Json::List(high)),
        ("review_diffs", Json::List(review)),
        ("entries", Json::List(entries)),
        ("status", text("ready_for_review")),
    ]);
    if !args.on("dry_run") {
        let path = args.ledger()?;
        atomic_write_json(&path, &ledger)?;
        if let Json::Dict(rows) = &mut ledger {
            rows.push(("ledger_path".into(), Json::Str(path)));
        }
    }
    if args.on("json") {
        return Ok(envelope([("status", text("ok")), ("ledger", ledger)]));
    }
    let done = if args.on("dry_run") {
        "Dry run, no ledger written"
    } else {
        "Accrued ledger written"
    };
    Ok(format!(
        "[diff-accrual] {done}: {total} changes (Safe: {}, High-Risk: {}, Review: {})\n",
        counts[0], counts[1], counts[2]
    ))
}

fn envelope<const N: usize>(rows: [(&str, Json); N]) -> String {
    dict(rows).pretty(2, false, true) + "\n"
}

fn status(args: &Args) -> Outcome<(String, i32)> {
    let path = &*args.ledger()?;
    if !Path::new(path).is_file() {
        let missing = format!("Ledger not found: {path}");
        let out = if args.on("json") {
            envelope([("status", text("error")), ("message", text(&missing))])
        } else {
            format!("[diff-accrual] {missing}\n")
        };
        return Ok((out, 1));
    }
    let ledger = fs::read_to_string(path)
        .map_err(Into::into)
        .and_then(|body| Json::parse(&body))
        .map_err(|error| format!("{path}: {error}"))?;
    if args.on("json") {
        return Ok((envelope([("status", text("ok")), ("ledger", ledger)]), 0));
    }
    if !matches!(ledger, Json::Dict(_)) {
        return Err(format!("{path}: not a JSON object").into());
    }
    let mut out = format!("[diff-accrual] Ledger: {path}\n");
    for (label, key, default) in [
        ("Total diffs", "total_diffs", "0"),
        ("Safe diffs", "safe_count", "0"),
        ("High-risk diffs", "high_risk_count", "0"),
        ("Review diffs", "review_count", "0"),
        ("Status", "status", "unknown"),
    ] {
        let shown = match ledger.get(key) {
            None => default.into(),
            Some(Json::Str(value)) => value.clone(),
            Some(value) => value.dumps(false, false),
        };
        out.push_str(&format!("  {label}: {shown}\n"));
    }
    Ok((out, 0))
}

/// Each option: where its value goes, whether it takes one, and the commands that know it ("" is none given).
type Known = (&'static str, &'static str, bool, &'static [&'static str]);
const OPTIONS: &[Known] = &[
    ("--snapshots-dir", "dir", true, &["", "accrue"]),
    ("--snapshot-dir", "dir", true, &["", "accrue", "snapshot"]),
    ("--output-dir", "dir", true, &["snapshot"]),
    ("--ledger-out", "ledger", true, &["", "accrue"]),
    ("--out", "ledger", true, &["", "accrue"]),
    ("--ledger", "ledger", true, &["", "accrue", "status"]),
    ("--path", "path", true, &["", "classify"]),
    ("--root", "root", true, &["snapshot"]),
    ("--boot-id", "boot_id", true, &["snapshot"]),
    ("--timeout-secs", "timeout", true, &["snapshot"]),
    ("--mock", "mock", false, &["", "accrue"]),
    ("--dry-run", "dry_run", false, &["", "accrue"]),
    ("--verbose", "verbose", false, &["", "accrue"]),
    ("-v", "verbose", false, &["", "accrue"]),
    ("-vv", "verbose", false, &["", "accrue"]),
    (
        "--json",
        "json",
        false,
        &["", "accrue", "classify", "status"],
    ),
];

#[derive(Default)]
struct Args {
    command: String,
    timeout: f64,
    given: HashMap<&'static str, String>,
}

impl Args {
    fn get<'a>(&'a self, name: &str, default: &'a str) -> &'a str {
        self.given.get(name).map_or(default, String::as_str)
    }
    fn on(&self, name: &str) -> bool {
        self.given.contains_key(name)
    }
    fn dir(&self) -> Outcome<String> {
        self.place("dir", "snapshot_dir")
    }
    fn ledger(&self) -> Outcome<String> {
        self.place("ledger", "ledger_path")
    }
    /// The option, or else the setting [diff_accrual].`key`.
    fn place(&self, option: &str, key: &str) -> Outcome<String> {
        if let Some(given) = self.given.get(option) {
            return Ok(given.clone());
        }
        let config = support::config()?;
        let set = support::at(&config, "diff_accrual").and_then(|table| table.get(key));
        let set = set
            .and_then(toml::Value::as_str)
            .filter(|path| !path.trim().is_empty());
        Ok(set
            .ok_or_else(|| format!("mios.toml [diff_accrual].{key} must name a path"))?
            .to_owned())
    }

    /// None when help was asked for.
    fn parse(args: &[String]) -> Result<Option<Args>, String> {
        let mut parsed = Args::default();
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            if parsed.command.is_empty() && !arg.starts_with('-') {
                if !["snapshot", "accrue", "classify", "status"].contains(&arg.as_str()) {
                    return Err(format!("argument command: invalid choice: '{arg}'"));
                }
                // Options given before the command do not reach it.
                parsed = Args::default();
                parsed.command.clone_from(arg);
                continue;
            }
            if arg == "-h" || arg == "--help" {
                return Ok(None);
            }
            let (name, inline) = match arg.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (arg.as_str(), None),
            };
            let known = OPTIONS
                .iter()
                .find(|known| known.0 == name && known.3.contains(&parsed.command.as_str()));
            let Some(&(_, dest, takes_value, _)) = known else {
                return Err(format!("unrecognized arguments: {arg}"));
            };
            let value = match inline {
                Some(_) if !takes_value => return Err(format!("argument {name}: takes no value")),
                None if takes_value => rest
                    .next()
                    .filter(|next| !next.starts_with('-') || next.parse::<f64>().is_ok())
                    .ok_or_else(|| format!("argument {name}: expected one argument"))?,
                _ => inline.unwrap_or_default(),
            };
            parsed.given.insert(dest, value.into());
        }
        if parsed.command == "classify" && !parsed.on("path") {
            return Err("the following arguments are required: --path".into());
        }
        let limit = parsed.get("timeout", "3.0").trim().parse();
        parsed.timeout = limit.map_err(|_| "argument --timeout-secs: invalid float value")?;
        Ok(Some(parsed))
    }
}

fn run(args: &Args) -> Outcome<(String, i32)> {
    let path = args.get("path", "");
    match args.command.as_str() {
        "snapshot" => Ok((snapshot(args)?, 0)),
        "status" => status(args),
        "" | "classify" if !path.is_empty() || args.command == "classify" => {
            let risk = classify_risk(path);
            if !args.on("json") {
                return Ok((format!("{risk}\n"), 0));
            }
            let rows = [
                ("status", text("ok")),
                ("path", text(path)),
                ("risk", text(risk)),
            ];
            Ok((envelope(rows), 0))
        }
        _ => Ok((accrue(args)?, 0)),
    }
}

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    let done = match Args::parse(args) {
        Ok(Some(args)) => run(&args),
        Ok(None) => Ok((USAGE.into(), 0)),
        Err(problem) => {
            eprintln!("{USAGE}diff_accrual.py: error: {problem}");
            return 2;
        }
    };
    let shown = done.and_then(|(out, code)| {
        std::io::stdout().write_all(out.as_bytes())?;
        Ok(code)
    });
    shown.unwrap_or_else(|error| {
        eprintln!("[diff-accrual] {error}");
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(args: &[&str]) -> Outcome<(String, i32)> {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        run(&Args::parse(&args)?.ok_or("help")?)
    }

    #[test]
    fn paths_secrets_and_arguments_are_judged() {
        for (path, risk) in [
            ("var/lib/mios/ai/skills/a/b.md", "safe"),
            (".//etc/skel/.bashrc", "safe"),
            ("/notes.md", "safe"),
            (".config/mios/theme.toml", "safe"),
            (
                "etc/NetworkManager/system-connections/home.nmconnection",
                "safe",
            ),
            ("usr/share/mios/themes/default.toml", "safe"),
            ("usr/share/doc/mios/manual.html", "safe"),
            ("etc/pam.d/system-auth", "high-risk"),
            ("etc/sudoers.d/custom", "high-risk"),
            ("etc/kargs.d/01-iommu.conf", "high-risk"),
            ("usr/lib/systemd/system/custom.service", "high-risk"),
            ("etc/containers/registries.conf", "high-risk"),
            ("usr\\bin\\x.md", "high-risk"),
            ("etc/shadow-", "high-risk"),
            ("usr/share/mios/security/egress.nft", "high-risk"),
            ("etc/hostname", "high-risk"),
            ("usr/share/mios/mios.toml", "review"),
            ("", "review"),
        ] {
            assert_eq!(classify_risk(path), risk, "{path}");
        }

        let sample = "api_key = 'k1'\nPassword: p2\nmy-token=\"t3\" x\nnormal: v\n\
            -----BEGIN RSA PRIVATE KEY-----\nAAA\n-----END RSA PRIVATE KEY-----\n-----BEGIN EC PRIVATE KEY-----\n";
        assert_eq!(
            redact_secrets(sample).unwrap(),
            "api_key = [REDACTED]\nPassword: [REDACTED]\nmy-token=[REDACTED] x\nnormal: v\n\
            [REDACTED_PRIVATE_KEY]\n[REDACTED_PRIVATE_KEY]\n"
        );

        for bad in [
            "bake",
            "classify",
            "status --mock",
            "accrue --out --json",
            "snapshot --timeout-secs x",
        ] {
            let args: Vec<String> = bad.split(' ').map(str::to_owned).collect();
            assert!(Args::parse(&args).is_err(), "{bad}");
        }
    }

    #[test]
    fn changes_are_listed_accrued_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        for folder in ["repo/etc/pam.d", "s"] {
            fs::create_dir_all(at(folder)).unwrap();
        }
        let put = |name: &str, body: &str| fs::write(at(name), body).unwrap();

        put("repo/etc/pam.d/login", "abc");
        put("repo/a b.md", "ab");
        put("repo/gone", "");
        let repo = at("repo");
        for args in [&["init", "-q"][..], &["add", "a b.md", "gone"]] {
            let done = Command::new("git").arg("-C").arg(&repo).args(args).output();
            assert!(done.unwrap().status.success(), "{args:?}");
        }
        fs::remove_file(at("repo/gone")).unwrap();
        assert_eq!(
            Json::List(git_changes(Path::new(&repo), 30.0).unwrap()).dumps(false, true),
            concat!(
                r#"[{"path": "a b.md", "status": "A", "type": "added", "size_bytes": 2, "risk": "safe"}, "#,
                r#"{"path": "gone", "status": "AD", "type": "deleted", "size_bytes": 0, "risk": "review"}, "#,
                r#"{"path": "etc/pam.d/login", "status": "??", "type": "untracked", "size_bytes": 3, "risk": "high-risk"}]"#
            )
        );

        let snaps = at("snaps");
        let snapshot = "snapshot --boot-id boot1 --root".split(' ');
        let args: Vec<&str> = snapshot.chain([&*repo, "--output-dir", &snaps]).collect();
        assert_eq!(call(&args).unwrap().1, 0);
        let files: Vec<_> = fs::read_dir(&snaps).unwrap().collect();
        assert_eq!(files.len(), 1);
        let saved = fs::read_to_string(files[0].as_ref().unwrap().path()).unwrap();
        let saved = Json::parse(&saved).unwrap();
        assert_eq!(saved.get("boot_id").and_then(Json::as_str), Some("boot1"));
        let out = at("boot1.json");
        let (said, _) = call(&["accrue", "--snapshots-dir", &snaps, "--ledger-out", &out]).unwrap();
        assert!(
            said.ends_with(" 3 changes (Safe: 1, High-Risk: 1, Review: 1)\n"),
            "{said}"
        );

        // The time limit holds although the shell's child keeps the pipe open.
        let start = Instant::now();
        let mut slow = Command::new("sh");
        slow.args(["-c", "sleep 5; :"]);
        assert_eq!(finish_within(slow, 0.2).unwrap(), None);
        assert!(start.elapsed() < Duration::from_secs(3));

        // The later snapshot wins and the broken one is skipped.
        put(
            "s/1.json",
            r#"{"timestamp":"t1","boot_id":"b1","changes":[{"path":"etc/x","size_bytes":1},{"path":"a.md"}]}"#,
        );
        put("s/2.json", "{");
        put(
            "s/3.json",
            r#"{"timestamp":"t3","changes":[],"files":[{"path":"./etc/x","size_bytes":3,"status":"D","risk":"safe"},{"path":"/"}]}"#,
        );
        let (dirs, ledger) = (at("s"), at("new/ledger.json"));
        let accrue = ["accrue", "--snapshots-dir", &dirs, "--out", &ledger];
        let status = ["status", "--ledger", &ledger];
        let dry = [&accrue[..], &["--dry-run"]].concat();
        assert_eq!(
            call(&dry).unwrap().0,
            "[diff-accrual] Dry run, no ledger written: 2 changes (Safe: 1, High-Risk: 1, Review: 0)\n"
        );
        assert_eq!(call(&status).unwrap().1, 1, "no ledger yet");
        assert_eq!(
            call(&accrue).unwrap().0,
            "[diff-accrual] Accrued ledger written: 2 changes (Safe: 1, High-Risk: 1, Review: 0)\n"
        );
        let saved = fs::read_to_string(&ledger).unwrap();
        assert_eq!(
            Json::parse(&saved)
                .unwrap()
                .get("high_risk_diffs")
                .unwrap()
                .dumps(false, true),
            r#"[{"boot_id": null, "last_observed": "t3", "path": "etc/x", "risk": "high-risk", "size_bytes": 3, "status": "D", "type": "modified"}]"#
        );
        assert_eq!(
            call(&status).unwrap(),
            (format!("[diff-accrual] Ledger: {ledger}\n  Total diffs: 2\n  Safe diffs: 1\n  High-risk diffs: 1\n  Review diffs: 0\n  Status: ready_for_review\n"), 0)
        );

        // A well-formed file with a malformed change must not replace the ledger.
        put("s/4.json", r#"{"changes":[{"status":"M"}]}"#);
        assert!(call(&accrue).is_err());
        assert_eq!(fs::read_to_string(&ledger).unwrap(), saved);
        assert_eq!(fs::read_dir(at("new")).unwrap().count(), 1);
    }
}
