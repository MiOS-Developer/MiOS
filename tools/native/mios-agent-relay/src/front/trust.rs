// AI-hint: Command-template safety, deploy-folder checks, worktree creation and per-CLI folder trust.
// AI-related: usr/libexec/mios/mios-mcp-server, usr/lib/mios/mios_worker_launch.py
use super::{
    common::*,
    ledger::{descendant, process_identity, worktree_identity, Ledger},
};
use crate::{arr, obj};
use mios_runtime::support::{self, Json};
use regex::{Captures, Regex};
use std::{
    fs::{self, DirBuilder, File, Metadata, OpenOptions, Permissions},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
    time::Duration,
};

const FORBIDDEN_FLAGS: [&str; 5] = [
    "--dangerously-skip-permissions",
    "--dangerously-bypass-approvals-and-sandbox",
    "--allow-all-tools",
    "--yolo",
    "-y",
];
const FORBIDDEN_PAIRS: [(&str, &str); 6] = [
    ("--approval-mode", "yolo"),
    ("--permission-mode", "bypasspermissions"),
    ("--permission-mode", "bypass-permissions"),
    ("--sandbox", "danger-full-access"),
    ("-a", "never"),
    ("--ask-for-approval", "never"),
];
const TRUST_AGENTS: [&str; 6] = ["agy", "claude", "codex", "copilot", "gemini", "opencode"];
/// A client's own settings file is read up to this many characters.
const SETTINGS_LIMIT: usize = 1 << 20;

/// `shlex.split(text)`, or None for an open quote or a trailing backslash.
pub fn sh_split(text: &str) -> Option<Vec<String>> {
    let (mut words, mut word, mut quote) = (Vec::new(), None::<String>, None);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), _) if c == open => quote = None,
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (Some('"'), '\\') => {
                let next = chars.next()?;
                let word = word.get_or_insert_default();
                if !matches!(next, '"' | '\\') {
                    word.push('\\');
                }
                word.push(next);
            }
            (None, '\\') => word.get_or_insert_default().push(chars.next()?),
            (None, ' ' | '\t' | '\r' | '\n') => words.extend(word.take()),
            _ => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    quote.is_none().then_some(words)
}

pub fn assert_safe_command_template(template: &str) -> Res<()> {
    // Python's str.split() and strip() also cut at the four separator controls.
    let space = |c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c);
    let plain = |text: &str| -> Vec<String> {
        text.split(space)
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let refuse = |flag: &str| {
        fail(format!(
            "Unsafe permission bypass flag '{flag}' is forbidden in command template: {template}"
        ))
    };
    let mut tokens = Vec::new();
    for word in sh_split(template).unwrap_or_else(|| plain(template)) {
        match word.trim_matches(space).split_once('=') {
            Some((flag, value)) if flag.starts_with('-') => {
                tokens.push(flag.to_lowercase());
                tokens.push(value.trim_matches(['\'', '"']).to_lowercase());
            }
            _ => tokens.push(word.trim_matches(space).to_lowercase()),
        }
    }
    let bad = |word: &&String| FORBIDDEN_FLAGS.contains(&word.as_str());
    if let Some(flag) = tokens.iter().find(bad) {
        return refuse(flag);
    }
    for pair in tokens.windows(2) {
        if FORBIDDEN_PAIRS.contains(&(&pair[0], &pair[1])) {
            return refuse(&pair.join(" "));
        }
    }
    match plain(&template.to_lowercase()).iter().find(bad) {
        Some(flag) => refuse(flag),
        None => Ok(()),
    }
}

/// Another account owns it, or others may write it.
fn loose(info: &Metadata) -> bool {
    info.uid() != uid() || info.mode() & 0o022 != 0
}

/// The directory at RAW, which must be spelled as its own real path.
fn canonical_directory(raw: &str) -> Res<Metadata> {
    let info = fs::symlink_metadata(raw).ok().filter(Metadata::is_dir);
    match (info, fs::canonicalize(raw)) {
        (Some(info), Ok(real)) if real.as_os_str() == raw => Ok(info),
        _ => blocked("folder_trust_not_canonical"),
    }
}

fn worktree_dirty(worktree: &str, timeout: u64) -> Res<bool> {
    let mut cmd = Command::new("git");
    cmd.args([
        "-C",
        worktree,
        "status",
        "--porcelain",
        "--untracked-files=normal",
    ])
    .env("GIT_OPTIONAL_LOCKS", "0");
    let done = capture(cmd, None, Duration::from_secs(timeout))?;
    if done.code != 0 {
        return blocked("worktree_unverified");
    }
    Ok(!done.stdout.trim_ascii().is_empty())
}

pub fn verify_deploy_folder(raw_path: &str) -> Res<String> {
    if loose(&canonical_directory(raw_path)?) {
        return blocked("folder_trust_unowned");
    }
    let (_, common) = worktree_identity(raw_path)?;
    let Ok(info) = fs::symlink_metadata(common) else {
        return blocked("worktree_unverified");
    };
    if !info.is_dir() || loose(&info) {
        return blocked("folder_trust_unowned");
    }
    if worktree_dirty(raw_path, 5)? {
        return blocked("folder_trust_dirty_worktree");
    }
    Ok(raw_path.into())
}

pub fn verify_deploy_folder_trust(agent: &str, canon_wt: &str) -> Res<()> {
    folder_trusted(agent, canon_wt, None)
}

/// [mcp.tmux.workspace.worktrees] with "~/" under HOME: (root, base_repos, base_fallback).
fn worktree_settings(data: &Json, home: &Path) -> Res<(PathBuf, Vec<PathBuf>, PathBuf)> {
    let Some((root, bases, fallback)) = data.at("mcp.tmux.workspace.worktrees").and_then(|cfg| {
        Some((
            cfg.get("root")?,
            cfg.get("base_repos")?,
            cfg.get("base_fallback")?,
        ))
    }) else {
        return blocked("missing [mcp.tmux.workspace.worktrees]");
    };
    let path = |value: &Json| {
        let text = value.as_str().filter(|text| !text.is_empty())?;
        Some(match text.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => text.into(),
        })
    };
    let bases = match bases {
        Json::List(rows) => rows.iter().map(path).collect::<Option<_>>(),
        _ => None,
    };
    match (path(root), bases, path(fallback)) {
        (Some(root), Some(bases), Some(fallback)) => Ok((root, bases, fallback)),
        _ => blocked("invalid [mcp.tmux.workspace.worktrees]"),
    }
}

/// The checkouts the SSOT names, in order: [workspace].root/primary, then the worktrees base_repos under `home`.
/// Empty when [mcp.tmux.workspace.worktrees] is missing or invalid.
pub fn configured_checkouts(data: &Json, home: &str) -> Vec<PathBuf> {
    let Ok((_, bases, _)) = worktree_settings(data, Path::new(home)) else {
        return Vec::new();
    };
    let read = || config().ok()?.get("workspace").cloned();
    let workspace = data.get("workspace").cloned().or_else(read);
    let primary = workspace.and_then(|ws| {
        let part = |key| ws.get(key).and_then(Json::as_str);
        Some(Path::new(part("root")?).join(part("primary")?))
    });
    primary.into_iter().chain(bases).collect()
}

/// `path.mkdir(parents=True, mode=0o700, exist_ok=True)`: only the last part is private.
fn private_directory(path: &Path) -> Res<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    parent
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| DirBuilder::new().mode(0o700).create(path))
        .or_else(|error| match error.kind() {
            ErrorKind::AlreadyExists if path.is_dir() => Ok(()),
            _ => fail(format!("{error}: '{}'", path.display())),
        })
}

/// Git must succeed; what it prints on failure reaches the reader of stderr.
fn git(directory: &Path, args: &[&str], timeout: u64) -> Res<()> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(directory).args(args);
    // Nobody is there to answer a login question.
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    let done = capture(cmd, None, Duration::from_secs(timeout))?;
    if done.code != 0 {
        eprint!("{}", text(&done.stderr));
        return fail(format!(
            "git -C {} {} returned non-zero exit status {}.",
            directory.display(),
            args.join(" "),
            done.code
        ));
    }
    Ok(())
}

fn real(path: &Path) -> Res<String> {
    let path = fs::canonicalize(path)?;
    Ok(path.to_str().ok_or("path is not UTF-8")?.into())
}

/// The repository new worktrees branch from: the first owned checkout, or the one MiOS makes for itself.
fn base_repo(data: &Json, home: &str) -> Res<String> {
    let (_, _, base) = worktree_settings(data, Path::new(home))?;
    let owned = |path: PathBuf| {
        real(&path)
            .ok()
            .filter(|dir| worktree_identity(dir).is_ok())
    };
    if let Some(found) = configured_checkouts(data, home).into_iter().find_map(owned) {
        return Ok(found);
    }
    private_directory(&base)?;
    if worktree_identity(&real(&base)?).is_err() {
        git(&base, &["init", "-q", "-b", "main"], 10)?;
        let name = [
            "-c",
            "user.name=MiOS Workspace",
            "-c",
            "user.email=workspace@mios.local",
        ];
        let commit = [
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "Initialize MiOS workspace base",
        ];
        git(&base, &[&name[..], &commit].concat(), 10)?;
    }
    real(&base)
}

/// NAME in `a-z0-9-`, or FALLBACK when nothing of it is left.
fn slug(name: &str, fallback: &str) -> String {
    let lower = name.to_lowercase();
    let words = lower.split(|c: char| !matches!(c, 'a'..='z' | '0'..='9' | '-'));
    let joined = words
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    match joined.trim_matches('-') {
        "" => fallback.into(),
        slug => slug.into(),
    }
}

/// A new detached worktree of BASE at REVISION in the configured root.
fn add_worktree(base: &str, name: &str, revision: &str, data: &Json, home: &str) -> Res<String> {
    let (root, _, _) = worktree_settings(data, Path::new(home))?;
    private_directory(&root)?;
    let target = root.join(format!("{name}-{}", token_hex(3)?));
    let path = target.to_str().ok_or("path is not UTF-8")?;
    git(
        Path::new(base),
        &["worktree", "add", "-q", "--detach", path, revision],
        30,
    )?;
    let made = real(&target)?;
    if worktree_identity(&made)? != (revision.to_owned(), worktree_identity(base)?.1) {
        return blocked("worktree_revision_or_ownership_mismatch");
    }
    Ok(made)
}

/// (worktree, revision, created): the current directory when it is an owned repository root, else a new worktree of what
/// main is now at origin.
pub fn ensure_head_worktree(agent: &str, data: &Json) -> Res<(String, String, bool)> {
    let current = real(&std::env::current_dir()?)?;
    head_worktree_from(
        current,
        agent,
        data,
        &account_home().to_string_lossy(),
        true,
    )
}

fn head_worktree_from(
    current: String,
    agent: &str,
    data: &Json,
    home: &str,
    latest: bool,
) -> Res<(String, String, bool)> {
    match worktree_identity(&current) {
        Ok((revision, _)) => Ok((current, revision, false)),
        Err(_) => new_head_worktree(agent, data, home, latest),
    }
}

fn new_head_worktree(
    agent: &str,
    data: &Json,
    home: &str,
    latest: bool,
) -> Res<(String, String, bool)> {
    const MAIN: &str = "refs/remotes/origin/main";
    let base = base_repo(data, home)?;
    if latest {
        let to = format!("refs/heads/main:{MAIN}");
        let quiet = ["fetch", "--no-tags", "--no-recurse-submodules"];
        git(
            Path::new(&base),
            &[&quiet[..], &["origin", &to]].concat(),
            45,
        )?;
    }
    let named = format!("{}^{{commit}}", if latest { MAIN } else { "HEAD" });
    let ask = ["git", "-C", &base, "rev-parse", "--verify", &named];
    let revision = output(&ask, Duration::from_secs(5))?.trim().to_owned();
    let mut stamp = mios_service_core::headless::utc_stamp(now() as u64);
    stamp.retain(|c| c.is_ascii_digit());
    stamp.insert(8, '-');
    let name = format!("head-{}-{stamp}", slug(agent, "head"));
    let made = add_worktree(&base, &name, &revision, data, home)?;
    Ok((made, revision, true))
}

/// A new sibling worktree for one worker, at the head's own revision.
pub fn ensure_worker_worktree(
    head_worktree: &str,
    worker_id: &str,
    revision: &str,
    data: &Json,
    home: &str,
) -> Res<String> {
    if worktree_identity(head_worktree)?.0 != revision {
        return blocked("worktree_revision_or_ownership_mismatch");
    }
    let name = format!("worker-{}", slug(worker_id, "worker"));
    add_worktree(head_worktree, &name, revision, data, home)
}

/// Every existing directory from PATH up to STOP is this account's, not a link, and closed to other writers.
fn check_owned_chain(path: &Path, stop: &Path) -> Res<()> {
    for dir in path.ancestors() {
        match fs::symlink_metadata(dir) {
            Ok(info) if info.is_dir() && !loose(&info) => {}
            Err(error) if error.kind() == ErrorKind::NotFound && dir != stop => continue,
            _ => return blocked("folder_trust_unowned"),
        }
        if dir == stop {
            break;
        }
    }
    Ok(())
}

/// A client's own settings file; None when there is none. A file that cannot be opened is not `Blocked`.
fn read_owned(path: &Path, stop: &Path) -> Res<Option<String>> {
    if !path.is_absolute() {
        return blocked("folder_trust_unowned");
    }
    check_owned_chain(path.parent().unwrap_or(path), stop)?;
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path);
    let file: File = match opened {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let info = file.metadata()?;
    if info.is_dir() {
        return blocked("folder_trust_unverified");
    }
    if !info.is_file() || loose(&info) {
        return blocked("folder_trust_unowned");
    }
    let mut raw = String::new();
    let read = file
        .take(4 * SETTINGS_LIMIT as u64 + 1)
        .read_to_string(&mut raw);
    if read.is_err() || raw.chars().count() > SETTINGS_LIMIT {
        return blocked("folder_trust_unverified");
    }
    Ok(Some(raw))
}

/// Strings and numbers of a JSON text; a `"` inside a string never starts one.
static TOKEN: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?s)"(?:[^"\\]|\\.)*"|NaN|-?Infinity|-?[0-9][-+.0-9eE]*"#).ok());
static NUMBER: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"\A(?:NaN|-?Infinity|-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][-+]?[0-9]+)?)\z").ok()
});
/// An escaped surrogate pair, half of one, or any other escape.
static ESCAPE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    let half = "[0-9a-fA-F]{2}";
    let pair = format!(r"u[dD][89abAB]{half}\\u[dD][c-fC-F]{half}");
    Regex::new(&format!(r"(?s)\\(?:{pair}|u([dD][89a-fA-F]{half})|.)")).ok()
});
/// What `keep_exact` left in a dumped text: a number, a half pair, or any other escape.
static KEPT_EXACT: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r#"(?s)\[\s*"\\udbf4\\udc00([^"]*)"\s*\]|\\udbf([67])\\u(d[c-f][0-9a-f]{2})|\\."#)
        .ok()
});

fn replace(
    pattern: &LazyLock<Option<Regex>>,
    text: &str,
    each: impl Fn(&Captures) -> String,
) -> String {
    pattern.as_ref().map_or_else(
        || text.into(),
        |re| {
            re.replace_all(text, |found: &Captures| each(found))
                .into_owned()
        },
    )
}

/// `Json` holds neither half a surrogate pair (a client that cut a string inside an emoji writes one)
/// nor every number exactly, and these files are written back. Each half stands as U+10D800 to U+10DFFF,
/// and each number that is not an i64 as [U+10D000 + its Python spelling]; `written` undoes both.
fn keep_exact(raw: &str) -> String {
    replace(&TOKEN, raw, |found| {
        let token = &found[0];
        if token.starts_with('"') {
            return replace(&ESCAPE, token, |escape| {
                let code = escape
                    .get(1)
                    .and_then(|half| u32::from_str_radix(half.as_str(), 16).ok());
                code.map_or_else(
                    || escape[0].to_owned(),
                    |code| {
                        let (high, low) = (0xdbf6 + (code >> 10 & 1), 0xdc00 | code & 0x3ff);
                        format!("\\u{high:04x}\\u{low:04x}")
                    },
                )
            });
        }
        if !NUMBER.as_ref().is_some_and(|re| re.is_match(token)) {
            return token.into();
        }
        if let Ok(whole) = token.parse::<i64>() {
            return whole.to_string();
        }
        let digits = token.trim_start_matches('-');
        let number = match token.parse() {
            Ok(value) if !digits.bytes().all(|c| c.is_ascii_digit()) => support::float_repr(value),
            _ => token.into(),
        };
        format!("[\"\u{10d000}{number}\"]")
    })
}

/// The text of a dumped settings Json, as Python would write it.
fn written(dumped: &str) -> String {
    replace(&KEPT_EXACT, dumped, |found| {
        match (found.get(1), found.get(2), found.get(3)) {
            (Some(number), _, _) => number.as_str().into(),
            (_, Some(high), Some(low)) => {
                let low = u32::from_str_radix(low.as_str(), 16).unwrap_or_default() & 0x3ff;
                let high = u32::from(high.as_str() == "7") << 10;
                format!("\\u{:04x}", 0xd800 | high | low)
            }
            _ => found[0].to_owned(),
        }
    })
}

/// A client's settings, to be written back only through `written`.
fn read_settings(path: &Path, stop: &Path) -> Res<Json> {
    let raw = read_owned(path, stop).or_else(|error| match error {
        Fail::Blocked(_) => Err(error),
        _ => blocked("folder_trust_unowned"),
    })?;
    match raw.map(|raw| strict_json(&keep_exact(&raw))) {
        None => Ok(obj! {}),
        Some(Ok(data @ Json::Dict(_))) => Ok(data),
        Some(_) => blocked("folder_trust_unverified"),
    }
}

fn write_settings(path: &Path, data: &Json, stop: &Path) -> Res<()> {
    let parent = path.parent().unwrap_or(path);
    check_owned_chain(parent, stop)?;
    private_directory(parent)?;
    check_owned_chain(parent, stop)?;
    let mut file = tempfile::Builder::new()
        .prefix(".trust-")
        .tempfile_in(parent)?;
    file.as_file()
        .set_permissions(Permissions::from_mode(0o600))?;
    file.write_all((written(&data.pretty(2, false, true)) + "\n").as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|failed| failed.error)?;
    Ok(())
}

/// Where AGENT keeps its folder trust, and the directory the ownership check stops at.
/// A given `home` ignores the client's own directory variable.
fn trust_file(agent: &str, home: Option<&Path>) -> Option<(PathBuf, PathBuf)> {
    let (variable, moved, usual) = match agent {
        "agy" => ("", "", ".gemini/antigravity-cli/settings.json"),
        "gemini" => ("", "", ".gemini/trustedFolders.json"),
        "claude" => ("CLAUDE_CONFIG_DIR", ".claude.json", ".claude.json"),
        "copilot" => ("COPILOT_HOME", "config.json", ".copilot/config.json"),
        "codex" => ("CODEX_HOME", "config.toml", ".codex/config.toml"),
        _ => return None,
    };
    let own = if home.is_none() && !variable.is_empty() {
        env(variable)
    } else {
        None
    };
    Some(match own.map(PathBuf::from) {
        Some(dir) => (dir.join(moved), dir),
        None => {
            let home = home.map_or_else(self::home, Path::to_path_buf);
            (home.join(usual), home)
        }
    })
}

/// AGENT's own record already trusts exactly this folder.
fn folder_trusted(agent: &str, canon_wt: &str, home: Option<&Path>) -> Res<()> {
    if !fs::canonicalize(canon_wt).is_ok_and(|real| real.as_os_str() == canon_wt) {
        return blocked("folder_trust_not_canonical");
    }
    if agent == "opencode" {
        return Ok(());
    }
    let Some((path, stop)) = trust_file(agent, home) else {
        return blocked("folder_trust_unsupported_mechanism");
    };
    let data = if agent == "codex" {
        // The parser skips a byte order mark, which Python refuses.
        let raw = read_owned(&path, &stop)
            .or_else(|error| match error {
                Fail::Blocked(_) => Err(error),
                _ => blocked("folder_trust_unverified"),
            })?
            .filter(|raw| !raw.starts_with('\u{feff}'))
            .unwrap_or_default();
        toml::from_str(&raw).map_or(Json::Null, |table: toml::Value| from_toml(&table))
    } else {
        read_settings(&path, &stop)?
    };
    let project = || data.get("projects").and_then(|rows| rows.get(canon_wt));
    let listed = |key| {
        data.list(key)
            .iter()
            .any(|row| row.as_str() == Some(canon_wt))
    };
    let trusted = match agent {
        "agy" => listed("trustedWorkspaces"),
        "copilot" => listed("trustedFolders"),
        "gemini" => data.s(canon_wt) == "TRUST_FOLDER",
        "claude" => project().is_some_and(|row| row.is_true("hasTrustDialogAccepted")),
        _ => project().is_some_and(|row| row.s("trust_level") == "trusted"),
    };
    if trusted {
        Ok(())
    } else {
        blocked("folder_trust_unverified")
    }
}

/// {"worktree", "revision"} once the receipt, this process, the lease and the folder all agree.
pub fn verify_trusted_worktree(
    ledger: &Ledger,
    row: &Json,
    cfg: &Json,
    require_clean: bool,
) -> Res<Json> {
    trusted_worktree(
        ledger,
        row,
        cfg,
        require_clean,
        &std::env::current_dir().unwrap_or_default(),
    )
}

fn trusted_worktree(
    ledger: &Ledger,
    row: &Json,
    cfg: &Json,
    require_clean: bool,
    cwd: &Path,
) -> Res<Json> {
    let unverified = || blocked("folder_trust_unverified");
    let unowned = || blocked("folder_trust_unowned");
    let socket = row.s("socket");
    if row.s("state") != "bootstrap_registered"
        || !is_hex(row.s("launch_id"))
        || !is_id(row.s("head_id"))
        || !is_id(row.s("worker_id"))
        || !is_pane(row.s("head_pane"))
        || !is_pane(row.s("pane"))
        || !socket.starts_with('/')
        || ["window", "session", "revision"]
            .iter()
            .any(|key| row.s(key).is_empty())
    {
        return unverified();
    }
    let current = i64::from(std::process::id());
    let pid = row.int("bootstrap_pid").unwrap_or(0);
    if pid <= 0 || (pid != current && !descendant(current, pid)) {
        return unverified();
    }
    if let Some(start) = row
        .get("bootstrap_start")
        .filter(|start| **start != Json::Null)
    {
        if !process_identity(pid).is_ok_and(|(_, held)| held.to_json() == *start) {
            return unverified();
        }
    }
    if !ledger
        .read_lease(row.s("launch_id"))
        .is_ok_and(|lease| lease.is_ascii() && (32..=256).contains(&lease.len()))
    {
        return blocked("folder_trust_lease_unverified");
    }
    let agent = row.s("agent");
    match row
        .get("execution")
        .map_or(Some("interactive"), Json::as_str)
    {
        Some("headless") if agent == "codex" => {}
        Some("interactive") if TRUST_AGENTS.contains(&agent) => {}
        Some("interactive") => return blocked("folder_trust_unsupported_mechanism"),
        _ => return blocked("unsupported_worker_execution"),
    }

    let worktree = row.s("worktree");
    let info = canonical_directory(worktree)?;
    if !fs::canonicalize(cwd).is_ok_and(|real| real.as_os_str() == worktree) {
        return blocked("folder_trust_not_canonical");
    }
    if loose(&info) {
        return unowned();
    }
    if !Path::new(worktree).join(".git").exists() {
        return unverified();
    }
    let (revision, common) = match worktree_identity(worktree) {
        Err(Fail::Blocked(code)) if code == "invalid_worktree_owner" => return unowned(),
        Err(_) => return unverified(),
        Ok(found) => found,
    };
    match fs::symlink_metadata(&common) {
        Err(_) => return unverified(),
        Ok(info) if !info.is_dir() || loose(&info) => return unowned(),
        Ok(_) => {}
    }
    let checkpoint = row
        .get("checkpoint_revision")
        .filter(|value| value.truthy());
    if checkpoint.or(row.get("revision")).and_then(Json::as_str) != Some(&revision) {
        return blocked("folder_trust_revision_mismatch");
    }
    if require_clean {
        match worktree_dirty(worktree, 10) {
            Err(_) => return unverified(),
            Ok(true) => return blocked("folder_trust_dirty_worktree"),
            Ok(false) => {}
        }
    }

    let is_worker =
        |path: &str| fs::canonicalize(path).is_ok_and(|real| real.as_os_str() == worktree);
    let named = row.get("head_worktree").filter(|value| value.truthy());
    let mut head = named.map(|value| value.as_str().unwrap_or_default().to_owned());
    if head.is_none() && Path::new(socket).exists() {
        let place = [
            "display-message",
            "-p",
            "-t",
            row.s("head_pane"),
            "#{pane_current_path}",
        ];
        let found = tmux(socket, &place).unwrap_or_default();
        if is_worker(&found) {
            return unowned();
        }
        head = Some(found).filter(|path| worktree_identity(path).is_ok());
    }
    if let Some(head) = head {
        // The head and the worker are different worktrees of one repository.
        if is_worker(&head) || !worktree_identity(&head).is_ok_and(|(_, held)| held == common) {
            return unowned();
        }
    } else if let Ok((root, _, _)) = worktree_settings(cfg, &home()) {
        if root.exists()
            && !fs::canonicalize(root).is_ok_and(|root| Path::new(worktree).starts_with(root))
        {
            return unowned();
        }
    }
    Ok(obj! { "worktree" => worktree, "revision" => revision })
}

/// {"argv", "folder_trust"}: how this worker's CLI trusts exactly its own folder.
pub fn worker_folder_trust(
    agent: &str,
    execution: &str,
    canon_wt: &str,
    argv: &[String],
) -> Res<Json> {
    scoped_trust(agent, execution, canon_wt, argv, None)
}

fn scoped_trust(
    agent: &str,
    execution: &str,
    canon_wt: &str,
    argv: &[String],
    home: Option<&Path>,
) -> Res<Json> {
    let mut argv = argv.to_vec();
    let result = |argv: Vec<String>, how: &str| Ok(obj! { "argv" => argv, "folder_trust" => how });
    match execution {
        "headless" if agent == "codex" => return result(argv, "headless_native_sandbox"),
        "interactive" if TRUST_AGENTS.contains(&agent) => {}
        "interactive" => return blocked("folder_trust_unsupported_mechanism"),
        _ => return blocked("unsupported_worker_execution"),
    }
    // New options go after the program name, when argv has one.
    let at = usize::from(
        argv.first()
            .is_some_and(|word| !word.starts_with('-') && (word.contains('/') || word == agent)),
    );
    let mut options = argv.iter().take_while(|word| *word != "--");
    match agent {
        "codex" => {
            let key = Json::Str(canon_wt.into()).dumps(false, true);
            argv.splice(
                at..at,
                [
                    "-c".into(),
                    format!("projects.{key}.trust_level=\"trusted\""),
                ],
            );
            return result(argv, "scoped_cli_config");
        }
        "gemini" => {
            if !options.any(|word| word == "--skip-trust") {
                argv.insert(at, "--skip-trust".into());
            }
            return result(argv, "scoped_session_flag");
        }
        "agy" if options.any(|word| word == "--settings" || word.starts_with("--settings=")) => {
            return blocked("folder_trust_conflicting_settings");
        }
        _ => {}
    }
    let Some((path, stop)) = trust_file(agent, home) else {
        return result(argv, "not_required");
    };
    let mut data = read_settings(&path, &stop)?;
    match agent {
        "agy" => {
            data.put("trustedWorkspaces", arr![canon_wt]);
            data.put("useG1Credits", false);
            argv.splice(
                at..at,
                ["--settings".into(), written(&data.compact(false, true))],
            );
            return result(argv, "scoped_session_settings");
        }
        "claude" => {
            let mut projects = data.get("projects").cloned().unwrap_or(obj! {});
            let mut entry = projects.get(canon_wt).cloned().unwrap_or(obj! {});
            if !matches!((&projects, &entry), (Json::Dict(_), Json::Dict(_))) {
                return blocked("folder_trust_unverified");
            }
            entry.put("hasTrustDialogAccepted", true);
            projects.put(canon_wt, entry);
            data.put("projects", projects);
        }
        _ => {
            let mut folders = match data.get("trustedFolders") {
                None => Vec::new(),
                Some(Json::List(rows)) => rows.clone(),
                Some(_) => return blocked("folder_trust_unverified"),
            };
            if !folders.contains(&canon_wt.to_json()) {
                folders.push(canon_wt.to_json());
            }
            data.put("trustedFolders", folders);
        }
    }
    write_settings(&path, &data, &stop)?;
    result(argv, "scoped_project_record")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path, bits: u32) {
        fs::set_permissions(path, Permissions::from_mode(bits)).unwrap();
    }
    fn settings(root: &str) -> Json {
        let trees =
            obj! { "root" => root, "base_repos" => ["~/no"], "base_fallback" => "~/s/base" };
        obj! {
            "workspace" => obj! { "root" => "/nowhere", "primary" => "x" },
            "mcp" => obj! { "tmux" => obj! { "workspace" => obj! { "worktrees" => trees } } },
        }
    }
    /// The cells of a table with one row a line and ` | ` between cells.
    fn table<const N: usize>(text: &str) -> Vec<[&str; N]> {
        let rows = text.lines().filter(|line| !line.trim().is_empty());
        rows.map(|row| {
            let cells: Vec<_> = row.split(" | ").map(str::trim).collect();
            cells.try_into().expect(row)
        })
        .collect()
    }

    #[test]
    fn templates_and_settings_are_read_exactly() {
        let yolo = "--approval-mode yolo";
        let skip = "--dangerously-skip-permissions";
        let danger = "--sandbox danger-full-access";
        let bypass = "--permission-mode bypasspermissions";
        for (template, flag) in [
            ("claude -p {task} --dangerously-skip-permissions", skip),
            (
                "codex exec {task} --dangerously-bypass-approvals-and-sandbox",
                "--dangerously-bypass-approvals-and-sandbox",
            ),
            (
                "copilot --exec {task} --allow-all-tools",
                "--allow-all-tools",
            ),
            ("gemini -p {task} --yolo", "--yolo"),
            ("gemini -p {task} -y", "-y"),
            ("gemini -p {task} --approval-mode yolo", yolo),
            ("gemini -p {task} --approval-mode  yolo", yolo),
            ("gemini -p {task} --approval-mode\tyolo", yolo),
            ("gemini -p {task} --approval-mode \"yolo\"", yolo),
            ("gemini -p {task} --approval-mode=YOLO", yolo),
            ("gemini --approval-mode='yolo'", yolo),
            ("x \"--approval-mode=yolo\"", yolo),
            ("codex -a  never", "-a never"),
            (
                "codex exec {task} --ask-for-approval never",
                "--ask-for-approval never",
            ),
            ("codex exec {task} --sandbox=danger-full-access", danger),
            (
                "codex exec {task} --sandbox danger-full-access -a never",
                danger,
            ),
            ("claude --permission-mode bypassPermissions", bypass),
            (
                "claude -p {task} --permission-mode=bypassPermissions",
                bypass,
            ),
            ("x --yo\\lo", "--yolo"),
            ("x --yolo=1", "--yolo"),
            ("x \x1c--yolo", "--yolo"),
            ("x 'open --yolo", "--yolo"),
            ("x 'a b' -c ' --yolo '", "--yolo"),
            ("codex exec -s workspace-write {task}", ""),
            ("x -- '-y z'", ""),
            ("x '' -a \"ne\\ver\"", ""),
            ("", ""),
        ] {
            let text = format!("Unsafe permission bypass flag '{flag}' is forbidden in command template: {template}");
            let expected = if flag.is_empty() {
                Ok(())
            } else {
                Err(Fail::Other(text))
            };
            assert_eq!(
                assert_safe_command_template(template),
                expected,
                "{template}"
            );
        }
        let split = sh_split(r#"a\ b"c\"d\e"'' ''"#).unwrap();
        assert_eq!(split, [r#"a bc"d\e"#, ""]);

        // Expected text from Python's json.dumps(json.loads(text), indent=2).
        let raw = r#"{"cut \uD83D 1.50":"\udc00\\ud83d \ud83d\ude00","n":[18446744073709551615,0.0001234567890123456789,-0,1E5,NaN,7]}"#;
        let expected = "{\n  \"cut \\ud83d 1.50\": \"\\udc00\\\\ud83d \\ud83d\\ude00\",\n  \"n\": [\n    18446744073709551615,\n    0.00012345678901234567,\n    0,\n    100000.0,\n    NaN,\n    7\n  ]\n}\n";
        let temp = tempfile::tempdir().unwrap();
        let (home, path) = (temp.path(), temp.path().join("settings.json"));
        fs::write(&path, raw).unwrap();
        mode(&path, 0o600);
        write_settings(&path, &read_settings(&path, home).unwrap(), home).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        for bad in ["{1.5:2}", r#"{"a":01.5}"#, r#"{"a":1.}"#, r#"{"a":"1.5}"#] {
            fs::write(&path, bad).unwrap();
            assert_eq!(
                read_settings(&path, home),
                blocked("folder_trust_unverified"),
                "{bad}"
            );
        }
    }

    #[test]
    fn worktrees_receipts_and_cli_records() {
        deploy_folders_and_receipts();
        heads_and_workers_get_their_own_worktrees();
        each_cli_is_told_to_trust_one_folder();
    }

    /// A deploy folder is an owned, clean worktree root; a receipt is trusted only for its own
    /// process, lease and worktree.
    fn deploy_folders_and_receipts() {
        // A repository at `head` and a worktree of it at `worker`, both closed to other writers.
        let temp = tempfile::tempdir().unwrap();
        let root = real(temp.path()).unwrap();
        let (head, worker) = (format!("{root}/head"), format!("{root}/worker"));
        fs::create_dir(&head).unwrap();
        for args in [
            "init -q -b main",
            "-c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q --allow-empty -m x",
            &format!("worktree add -q --detach {worker}"),
        ] {
            git(Path::new(&head), &args.split(' ').collect::<Vec<_>>(), 10).unwrap();
        }
        let shared = format!("{head}/.git");
        for dir in [&head, &shared, &worker] {
            mode(Path::new(dir), 0o755);
        }

        assert_eq!(verify_deploy_folder(&worker), Ok(worker.clone()));
        let link = format!("{root}/link");
        std::os::unix::fs::symlink(&worker, &link).unwrap();
        for (raw, refusal) in [
            ("", "folder_trust_not_canonical"),
            ("worker", "folder_trust_not_canonical"),
            ("/a\0", "folder_trust_not_canonical"),
            (&link, "folder_trust_not_canonical"),
            (&format!("{worker}/"), "folder_trust_not_canonical"),
            (&format!("{worker}/../worker"), "folder_trust_not_canonical"),
            ("/no/such", "folder_trust_not_canonical"),
            (&root, "worktree_unverified"),
        ] {
            assert_eq!(verify_deploy_folder(raw), blocked(refusal), "{raw:?}");
        }
        for dir in [&worker, &shared] {
            mode(Path::new(dir), 0o775);
            assert_eq!(
                verify_deploy_folder(&worker),
                blocked("folder_trust_unowned"),
                "{dir}"
            );
            mode(Path::new(dir), 0o755);
        }

        let ledger = Ledger::new(&Path::new(&root).join("receipts"), 10).unwrap();
        let launch = "a".repeat(64);
        let pid = i64::from(std::process::id());
        let revision = worktree_identity(&worker).unwrap().0;
        let row = obj! {
            "launch_id" => launch, "state" => "bootstrap_registered", "head_id" => "h", "worker_id" => "w",
            "head_pane" => "%0", "pane" => "%2", "socket" => format!("{root}/tmux"), "window" => "@1",
            "session" => "s", "revision" => revision, "worktree" => worker, "head_worktree" => head,
            "bootstrap_pid" => pid, "bootstrap_start" => process_identity(pid).unwrap().1,
            "agent" => "agy", "execution" => "interactive",
        };
        let check = |row: &Json, trees: &str, clean: bool, cwd: &str| {
            trusted_worktree(&ledger, row, &settings(trees), clean, Path::new(cwd))
        };
        let unleased = blocked("folder_trust_lease_unverified");
        assert_eq!(check(&row, &root, true, &worker), unleased, "no lease");
        for (lease, bits) in [("é".repeat(40), 0o600), ("s".repeat(64), 0o640)] {
            let path = format!("{root}/receipts/{launch}.lease");
            fs::write(&path, &lease).unwrap(); // write_lease refuses the first of them itself
            mode(Path::new(&path), bits);
            assert_eq!(
                check(&row, &root, true, &worker),
                unleased,
                "{lease} {bits:o}"
            );
            ledger.remove_lease(&launch).unwrap();
        }
        ledger.write_lease(&launch, &"s".repeat(64)).unwrap();
        let trusted = Ok(obj! { "worktree" => worker, "revision" => revision });
        let expect = |code: &str| {
            if code == "trusted" {
                trusted.clone()
            } else {
                blocked(code)
            }
        };
        let place = |text: &str| {
            text.replace("ROOT", &root)
                .replace("LINK", &link)
                .replace("HEAD", &head)
                .replace("WORKER", &worker)
        };
        // Without a recorded head, the head pane's directory or else the configured root decides.
        for [change, trees, cwd, expected] in table(
            r#"
            {} | ROOT | WORKER | trusted
            {} | ROOT | HEAD | folder_trust_not_canonical
            {"state":"running"} | ROOT | WORKER | folder_trust_unverified
            {"bootstrap_pid":1} | ROOT | WORKER | folder_trust_unverified
            {"bootstrap_start":1} | ROOT | WORKER | folder_trust_unverified
            {"agent":"vibe"} | ROOT | WORKER | folder_trust_unsupported_mechanism
            {"agent":"zcode"} | ROOT | WORKER | folder_trust_unsupported_mechanism
            {"agent":"codex"} | ROOT | WORKER | trusted
            {"agent":"codex","execution":"headless"} | ROOT | WORKER | trusted
            {"agent":"gemini"} | ROOT | WORKER | trusted
            {"agent":"claude"} | ROOT | WORKER | trusted
            {"agent":"copilot"} | ROOT | WORKER | trusted
            {"agent":"opencode"} | ROOT | WORKER | trusted
            {"worktree":"LINK"} | ROOT | WORKER | folder_trust_not_canonical
            {"revision":"0000000000000000000000000000000000000000"} | ROOT | WORKER | folder_trust_revision_mismatch
            {"revision":null} | ROOT | WORKER | folder_trust_unverified
            {"revision":""} | ROOT | WORKER | folder_trust_unverified
            {"execution":"headless"} | ROOT | WORKER | unsupported_worker_execution
            {"execution":null} | ROOT | WORKER | unsupported_worker_execution
            {"checkpoint_revision":"0"} | ROOT | WORKER | folder_trust_revision_mismatch
            {"head_worktree":"WORKER"} | ROOT | WORKER | folder_trust_unowned
            {"head_worktree":"ROOT"} | ROOT | WORKER | folder_trust_unowned
            {"head_worktree":""} | ROOT | WORKER | trusted
            {"head_worktree":""} | HEAD | WORKER | folder_trust_unowned
            "#,
        ) {
            let changed = row.clone().with(&strict_json(&place(change)).unwrap());
            let found = check(&changed, &place(trees), true, &place(cwd));
            assert_eq!(found, expect(expected), "{change} {trees} {cwd}");
        }
        let mine = fs::metadata(&worker).unwrap().uid();
        let given = |to| std::os::unix::fs::chown(&worker, Some(to), None);
        mode(Path::new(&worker), 0o775);
        let unowned = blocked("folder_trust_unowned");
        assert_eq!(check(&row, &root, true, &worker), unowned, "group");
        mode(Path::new(&worker), 0o755);
        // Only root can give the folder away.
        if given(mine + 1).is_ok() {
            assert_eq!(check(&row, &root, true, &worker), unowned, "owner");
            given(mine).unwrap();
        }
        if which("tmux").is_some() {
            for (place, expected) in [(&head, "trusted"), (&worker, "folder_trust_unowned")] {
                // A socket each: a server that is still ending refuses a new session.
                let socket = format!("{root}/{expected}");
                let unnamed = obj! { "head_worktree" => "", "socket" => &socket };
                let unnamed = row.clone().with(&unnamed);
                let run = |args: &str| {
                    let args = format!("-f /dev/null {args}");
                    tmux_try(&socket, &args.split(' ').collect::<Vec<_>>()).unwrap()
                };
                assert_eq!(run(&format!("new-session -d -c {place} sleep 60")).code, 0);
                let found = check(&unnamed, &head, true, &worker);
                run("kill-server");
                assert_eq!(found, expect(expected), "head pane in {place}");
            }
        }

        fs::write(format!("{worker}/new"), "x").unwrap();
        let dirty = "folder_trust_dirty_worktree";
        assert_eq!(verify_deploy_folder(&worker), blocked(dirty));
        assert_eq!(check(&row, &root, true, &worker), blocked(dirty));
        assert!(check(&row, &root, false, &worker).is_ok());
        // Without a checkpoint the worker must still be at the revision it was given.
        fs::remove_file(format!("{worker}/new")).unwrap();
        let ahead =
            "-c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q --allow-empty -m y";
        git(
            Path::new(&worker),
            &ahead.split(' ').collect::<Vec<_>>(),
            10,
        )
        .unwrap();
        let unsaved = row.with(&obj! { "checkpoint_revision" => Json::Null });
        let moved = blocked("folder_trust_revision_mismatch");
        assert_eq!(check(&unsaved, &root, true, &worker), moved);
    }

    fn heads_and_workers_get_their_own_worktrees() {
        let temp = tempfile::tempdir().unwrap();
        let home = real(temp.path()).unwrap();
        let data = settings("~/ws/x");
        let (head, revision, created) =
            new_head_worktree("AGY  CLI!", &data, &home, false).unwrap();
        assert!(created);
        assert_eq!(worktree_identity(&base).unwrap().0, revision);
        let worker = ensure_worker_worktree(&head, "--W.1_", &revision, &data, &home).unwrap();
        for (path, name) in [
            (&head, "head-agy-cli-[0-9]{8}-[0-9]{6}-[0-9a-f]{6}"),
            (&worker, "worker-w-1-[0-9a-f]{6}"),
        ] {
            let found = path.strip_prefix(&format!("{home}/ws/x/")).expect(path);
            assert!(matches(name, found), "{path}");
        }
        for private in ["s/base", "ws/x"] {
            let bits = fs::metadata(format!("{home}/{private}")).unwrap().mode();
            assert_eq!(bits & 0o777, 0o700, "{private}");
        }
        let (held, shared) = worktree_identity(&worker).unwrap();
        assert_eq!(
            (&held, &shared),
            (&revision, &format!("{home}/s/base/.git"))
        );
        for (revision, data, refusal) in [
            ("0", &data, "worktree_revision_or_ownership_mismatch"),
            (
                &revision,
                &obj! {},
                "missing [mcp.tmux.workspace.worktrees]",
            ),
            (
                &revision,
                &settings(""),
                "invalid [mcp.tmux.workspace.worktrees]",
            ),
        ] {
            let found = ensure_worker_worktree(&head, "w", revision, data, &home);
            assert_eq!(found, blocked(refusal));
        }
        // A configured checkout comes before the fallback, and another root only moves new worktrees.
        let mut data = settings("~/moved");
        data.put(
            "workspace",
            obj! { "root" => format!("{home}/ws/x"), "primary" => head.rsplit('/').next() },
        );
        let (second, held, created) =
            head_worktree_from(home.clone(), "agy", &data, &home, false).unwrap();
        assert!(
            created && second.starts_with(&format!("{home}/moved/")),
            "{second}"
        );
        assert_eq!(worktree_identity(&second).unwrap(), (held, shared));
        let next = ensure_worker_worktree(&head, "w-2", &revision, &data, &home).unwrap();
        assert!(next.starts_with(&format!("{home}/moved/")), "{next}");
        let kept = head_worktree_from(second.clone(), "agy", &data, &home, true).unwrap();
        assert_eq!(kept, (second.clone(), revision.clone(), false));
        // A head that must start at main takes what origin has now, and starts nowhere without it.
        let ask = || new_head_worktree("agy", &data, &home, true);
        assert!(ask().is_err());
        let (base, up) = (Path::new(&head), format!("{home}/up"));
        for args in [
            "init -q -b main {up}",
            "-C {up} -c user.name=t -c user.email=t@t commit -q --allow-empty -m up",
            "remote add origin {up}",
        ] {
            let args = args.replace("{up}", &up);
            git(base, &args.split(' ').collect::<Vec<_>>(), 10).unwrap();
        }
        let up = worktree_identity(&up).unwrap().0;
        let (third, held, _) = ask().unwrap();
        assert!(up != revision && held == up);
        assert_eq!(worktree_identity(&third).unwrap().0, up);
        let data = settings("~/ws/x");
        let named = configured_checkouts(&data, &home);
        assert_eq!(
            named,
            [PathBuf::from("/nowhere/x"), Path::new(&home).join("no")]
        );
    }

    fn each_cli_is_told_to_trust_one_folder() {
        let temp = tempfile::tempdir().unwrap();
        let root = real(temp.path()).unwrap();
        let (home, wt) = (Path::new(&root).join("home"), format!("{root}/wt"));
        fs::create_dir(&wt).unwrap();
        let put = |path: &str, text: &str| {
            fs::create_dir_all(home.join(path).parent().unwrap()).unwrap();
            fs::write(home.join(path), text).unwrap();
            mode(&home.join(path), 0o600);
        };
        for [path, text] in table(
            r#"
            .claude.json | {"n":1.5,"projects":{"/o":{"\u00e9":false}},"z":null}
            .copilot/config.json | {"model":"gpt","trustedFolders":["/o"]}
            .gemini/antigravity-cli/settings.json | {"trustedWorkspaces":["/o"],"theme":"d\u00e9"}
            "#,
        ) {
            put(path, text);
        }
        for dir in ["", ".copilot", ".gemini", ".gemini/antigravity-cli"] {
            mode(&home.join(dir), 0o700);
        }
        let words = |text: &str| -> Vec<String> { text.split(' ').map(str::to_owned).collect() };
        let trust = |agent: &str, argv: &str| {
            scoped_trust(agent, "interactive", &wt, &words(argv), Some(&home))
        };
        let known = |agent: &str| folder_trusted(agent, &wt, Some(&home));
        let (unverified, unsupported) = (
            "folder_trust_unverified",
            "folder_trust_unsupported_mechanism",
        );
        for agent in ["agy", "claude", "codex", "copilot", "gemini"] {
            assert_eq!(known(agent), blocked(unverified), "{agent}");
        }
        assert_eq!(known("vibe"), blocked(unsupported));
        assert_eq!(known("opencode"), Ok(()));

        let agy =
            format!(r#"{{"trustedWorkspaces":["{wt}"],"theme":"d\u00e9","useG1Credits":false}}"#);
        let codex = format!(r#"projects."{wt}".trust_level="trusted""#);
        for [agent, argv, expected, how] in table(
            "
            codex | codex t | codex -c CODEX t | scoped_cli_config
            codex | /u/zz t | /u/zz -c CODEX t | scoped_cli_config
            codex | zz t | -c CODEX zz t | scoped_cli_config
            agy | agy -i t -- --settings | agy --settings AGY -i t -- --settings | scoped_session_settings
            gemini | gemini -- --skip-trust | gemini --skip-trust -- --skip-trust | scoped_session_flag
            gemini | gemini --skip-trust | gemini --skip-trust | scoped_session_flag
            claude | claude | claude | scoped_project_record
            copilot | copilot -i t | copilot -i t | scoped_project_record
            copilot | copilot | copilot | scoped_project_record
            claude | claude t | claude t | scoped_project_record
            gemini | gemini -i t | gemini --skip-trust -i t | scoped_session_flag
            agy | agy -i t | agy --settings AGY -i t | scoped_session_settings
            opencode | opencode --prompt t | opencode --prompt t | not_required
            opencode | opencode t | opencode t | not_required
            ",
        ) {
            let expected = words(&expected.replace("CODEX", &codex).replace("AGY", &agy));
            let told = obj! { "argv" => expected, "folder_trust" => how };
            assert_eq!(trust(agent, argv), Ok(told), "{argv}");
        }
        let headless = scoped_trust("agy", "headless", &wt, &[], Some(&home));
        let server = words("codex app-server --listen stdio://");
        let own = scoped_trust("codex", "headless", &wt, &server, Some(&home));
        let told = obj! { "argv" => server, "folder_trust" => "headless_native_sandbox" };
        assert_eq!(own, Ok(told));
        for (found, refusal) in [
            (
                trust("agy", "agy --settings=x"),
                "folder_trust_conflicting_settings",
            ),
            (
                trust("agy", "agy --settings {} -i t"),
                "folder_trust_conflicting_settings",
            ),
            (trust("vibe", "vibe"), unsupported),
            (trust("zcode", "zcode"), unsupported),
            (headless, "unsupported_worker_execution"),
        ] {
            assert_eq!(found, blocked(refusal));
        }

        let claude = home.join(".claude.json");
        let written = "{\n  \"n\": 1.5,\n  \"projects\": {\n    \"/o\": {\n      \"\\u00e9\": false\n    },\n    \"WT\": {\n      \"hasTrustDialogAccepted\": true\n    }\n  },\n  \"z\": null\n}\n";
        let read = |path: &str| fs::read_to_string(home.join(path)).unwrap();
        assert_eq!(read(".claude.json"), written.replace("WT", &wt));
        assert_eq!(fs::metadata(&claude).unwrap().mode() & 0o777, 0o600);
        let folders = strict_json(&read(".copilot/config.json")).unwrap();
        assert_eq!(
            folders,
            obj! { "model" => "gpt", "trustedFolders" => arr!["/o", wt] }
        );
        let codex = format!("[projects.'{wt}']\ntrust_level = 'trusted'\n");
        // The agy settings file only lends its other keys to the session.
        let agy_file = ".gemini/antigravity-cli/settings.json";
        assert_eq!(
            read(agy_file),
            r#"{"trustedWorkspaces":["/o"],"theme":"d\u00e9"}"#
        );
        let listed = format!(r#"{{"trustedWorkspaces":["{wt}"]}}"#);
        put(agy_file, &listed);
        put(".codex/config.toml", &codex);
        put(
            ".gemini/trustedFolders.json",
            &format!(r#"{{"{wt}":"TRUST_FOLDER"}}"#),
        );
        mode(&home.join(".codex"), 0o700);
        for agent in ["agy", "claude", "codex", "copilot", "gemini", "opencode"] {
            assert_eq!(known(agent), Ok(()), "{agent}");
        }
        put(".codex/config.toml", &format!("\u{feff}{codex}"));
        assert_eq!(known("codex"), blocked(unverified), "byte order mark");
        let relative = folder_trusted("claude", "wt", Some(&home));
        assert_eq!(relative, blocked("folder_trust_not_canonical"));

        let number = format!(r#"{{"projects":{{"{wt}":3}}}}"#);
        for text in ["[]", "{", r#"{"projects":null}"#, &number] {
            put(".claude.json", text);
            assert_eq!(trust("claude", "claude"), blocked(unverified), "{text}");
            assert_eq!(read(".claude.json"), text);
        }
        let unowned = |why: &str| {
            assert_eq!(
                trust("claude", "claude"),
                blocked("folder_trust_unowned"),
                "{why}"
            );
            let unowned = blocked("folder_trust_unowned");
            assert_eq!(folder_trusted("claude", &wt, Some(&home)), unowned, "{why}");
        };
        put(".claude.json", "{}");
        mode(&claude, 0o620);
        unowned("group-writable record");
        fs::rename(&claude, home.join("moved")).unwrap();
        mode(&home.join("moved"), 0o600);
        std::os::unix::fs::symlink(home.join("moved"), &claude).unwrap();
        unowned("linked record");
        fs::remove_file(&claude).unwrap();
        for (agent, file) in [("agy", agy_file), ("copilot", ".copilot/config.json")] {
            let file = home.join(file);
            mode(&file, 0o620);
            let unowned = blocked("folder_trust_unowned");
            assert_eq!(trust(agent, agent), unowned, "{agent} group-writable");
            assert_eq!(known(agent), blocked("folder_trust_unowned"), "{agent}");
            fs::remove_file(&file).unwrap();
            std::os::unix::fs::symlink(home.join("moved"), &file).unwrap();
            assert_eq!(trust(agent, agent), unowned, "{agent} linked");
            assert_eq!(known(agent), blocked("folder_trust_unowned"), "{agent}");
        }
        mode(&home, 0o770);
        unowned("group-writable home");
        mode(&home, 0o700);
        trust("claude", "claude").unwrap();
        assert_eq!(known("claude"), Ok(()));
    }
}
