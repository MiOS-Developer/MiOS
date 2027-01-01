// AI-hint: `miosd workspace`: the IDE container's multi-repo workspace from SSOT [workspace]. sync clones or fast-forwards every [workspace].repos checkout under [workspace].root on its remote's default branch (never a dirty or diverged one), writes each checkout's git identity and signing config from [identity] and [workspace.git], and writes the multi-root code-workspace; overlay mounts the [workspace.overlay].repo tree over /usr and /etc inside a container only (overlayfs: tmpfs scratch upper > repo tree > the container's own tree), so repo edits are live at their FHS paths while the repo and the host stay untouched.
// AI-related: usr/share/mios/mios.toml, src/mios-rs/miosd/src/main.rs, .devcontainer/boot-mios-systems.sh, .devcontainer/setup-devcontainer.sh, .devcontainer/install-root-overlay.sh, .devcontainer/README.md, src/mios-rs/mios-tests/src/ide_devcontainer/cloud.rs, tools/native/mios-resolver/src/lib.rs
// AI-functions: plan_from, load_plan, reference_name, render_code_workspace, write_code_workspace, git_config_ops, sync_repo, sync, dispatch, overlay::apply, overlay::reset, overlay::status, overlay::watch, overlay::parse_mountinfo, overlay::overlay_options

use clap::Subcommand;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use toml::Value;

/// The only trees the overlay may cover (Law 1 USR-OVER-ETC): /usr carries the
/// vendor tier and /etc the shipped admin defaults. /var, /srv and the homes hold
/// state, so they are never overlaid.
pub const OVERLAY_TREES: [&str; 2] = ["usr", "etc"];

/// A repo url is one reference into the registries that own remote addresses.
const URL_REGISTRIES: [&str; 2] = ["MIOS_URLS_", "MIOS_BOOTSTRAP_"];

/// git's gpg.format values.
const SIGNING_FORMATS: [&str; 3] = ["openpgp", "x509", "ssh"];

#[derive(Subcommand, Debug)]
pub enum WorkspaceCommand {
    /// Print the resolved repo table, code-workspace path and overlay plan; changes nothing
    Plan {
        #[arg(long)]
        json: bool,
    },
    /// Clone missing repos, fast-forward clean default-branch checkouts, write git identity, signing and the code-workspace
    Sync {
        /// Only what is on disk: no clone, fetch or remote default-branch lookup
        #[arg(long)]
        offline: bool,
        #[arg(long)]
        json: bool,
    },
    /// Send local changes upstream on a branch of their own, with a draft pull request (`mios sync`)
    Push {
        /// What changed: the commit message, the pull request's title and the branch's name
        message: Vec<String>,
        /// Only this checkout ([workspace].repos name)
        #[arg(long)]
        repo: Option<String>,
        /// First bring the running system's own edits into the primary checkout
        #[arg(long, conflicts_with = "repo")]
        from_system: bool,
        /// List what would be sent; change nothing
        #[arg(long)]
        dry_run: bool,
        /// Open the pull request ready for review instead of as a draft
        #[arg(long)]
        ready: bool,
    },
    /// Write the multi-root code-workspace at [workspace].root/<code_workspace>
    CodeWorkspace {
        /// Print it instead of writing it
        #[arg(long)]
        stdout: bool,
        /// Exit 1 when the file on disk differs from the resolved table; write nothing
        #[arg(long)]
        check: bool,
    },
    /// The repo overlay over /usr and /etc (root, inside a container only)
    Overlay {
        #[command(subcommand)]
        action: OverlayCommand,
    },
}

#[derive(Subcommand, Debug)]
pub enum OverlayCommand {
    /// Mount the overlay, or remount an applied one keeping its scratch writes
    Apply,
    /// Remount an applied overlay so renamed and newly named repo files show; keeps scratch
    Refresh,
    /// Apply, then refresh after every create, delete or rename under the repo trees
    Watch,
    /// Report the layers, scratch writes and the paths the overlay hides or keeps
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Unmount everything and discard scratch: the container sees its own trees again
    Reset,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Repo {
    pub name: String,
    pub label: String,
    /// The `${MIOS_*}` reference the table carries.
    pub url_ref: String,
    /// That reference, resolved.
    pub url: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GitPolicy {
    pub user_name: String,
    pub user_email: String,
    pub sign_commits: bool,
    pub signing_format: String,
    pub signing_key: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OverlayPlan {
    pub repo: String,
    pub repo_path: PathBuf,
    pub trees: Vec<String>,
    pub state: PathBuf,
    pub scratch_size: String,
    pub watch_debounce_ms: u64,
    pub exclude: Vec<String>,
    pub opaque: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Plan {
    pub root: PathBuf,
    pub primary: String,
    pub code_workspace: PathBuf,
    pub repos: Vec<Repo>,
    pub git: GitPolicy,
    pub overlay: OverlayPlan,
    pub push: PushPolicy,
}

/// [workspace.push]: what `mios sync` sends, and to which branch.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PushPolicy {
    pub branch_prefix: String,
    pub system_trees: Vec<String>,
    pub system_exclude: Vec<String>,
    pub exclude: Vec<String>,
    /// Where the deployed root is: [ide].system_root in the IDE, else /.
    pub system_roots: Vec<PathBuf>,
}

fn section<'a>(doc: &'a Value, path: &str) -> Result<&'a toml::Table, String> {
    let mut cur = doc;
    for part in path.split('.') {
        cur = cur
            .get(part)
            .ok_or_else(|| format!("mios.toml [{path}] is missing"))?;
    }
    cur.as_table()
        .ok_or_else(|| format!("mios.toml [{path}] is not a table"))
}

fn text(t: &toml::Table, at: &str, key: &str) -> Result<String, String> {
    match t.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.clone()),
        _ => Err(format!("mios.toml [{at}].{key} must be a non-empty string")),
    }
}

fn text_or_empty(t: &toml::Table, at: &str, key: &str) -> Result<String, String> {
    match t.get(key) {
        None => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.trim().to_string()),
        Some(_) => Err(format!("mios.toml [{at}].{key} must be a string")),
    }
}

fn texts(t: &toml::Table, at: &str, key: &str) -> Result<Vec<String>, String> {
    let Some(Value::Array(items)) = t.get(key) else {
        return Err(format!(
            "mios.toml [{at}].{key} must be an array of strings"
        ));
    };
    items
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| format!("mios.toml [{at}].{key} must hold only non-empty strings"))
        })
        .collect()
}

/// overlayfs splits its options on ',' and its lower layers on ':', so a path
/// carrying either (or a backslash or whitespace) cannot be a layer.
fn layer_path(path: &Path, what: &str) -> Result<(), String> {
    let s = path.to_string_lossy();
    if !path.is_absolute() || s.contains([':', ',', '\\']) || s.chars().any(char::is_whitespace) {
        return Err(format!(
            "{what} {s:?} must be an absolute path without ':', ',', '\\' or whitespace"
        ));
    }
    Ok(())
}

fn valid_repo_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `${MIOS_X}` -> `MIOS_X`. A literal, text around a reference, or two
/// references are not a reference.
pub fn reference_name(url: &str) -> Option<&str> {
    let inner = url.strip_prefix("${")?.strip_suffix('}')?;
    let ok = inner.len() > "MIOS_".len()
        && inner.starts_with("MIOS_")
        && inner
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    ok.then_some(inner)
}

fn git_remote(url: &str) -> bool {
    ["https://", "http://", "ssh://", "file://", "git@"]
        .iter()
        .any(|p| url.starts_with(p))
        || url.starts_with('/')
}

/// An exclude/opaque entry is `<tree>/<path>` under one of the overlaid trees.
fn tree_entry(entry: &str, trees: &[String]) -> bool {
    let mut parts = entry.split('/');
    let tree = parts.next().unwrap_or_default();
    let rest: Vec<&str> = parts.collect();
    trees.iter().any(|t| t == tree)
        && !rest.is_empty()
        && rest
            .iter()
            .all(|p| !p.is_empty() && *p != "." && *p != "..")
}

fn tmpfs_size(s: &str) -> bool {
    let digits = s.trim_end_matches(['k', 'K', 'm', 'M', 'g', 'G']);
    s.len() - digits.len() <= 1
        && !digits.is_empty()
        && !digits.starts_with('0')
        && digits.chars().all(|c| c.is_ascii_digit())
}

/// The workspace plan from a merged SSOT document. `lookup` resolves a
/// `${MIOS_*}` name (the process environment, then the resolved tiers).
pub fn plan_from(doc: &Value, lookup: impl Fn(&str) -> Option<String>) -> Result<Plan, String> {
    let ws = section(doc, "workspace")?;
    let root = PathBuf::from(text(ws, "workspace", "root")?);
    layer_path(&root, "mios.toml [workspace].root")?;
    let primary = text(ws, "workspace", "primary")?;
    let code_workspace = text(ws, "workspace", "code_workspace")?;
    if code_workspace.contains('/')
        || code_workspace.starts_with('.')
        || !code_workspace.ends_with(".code-workspace")
    {
        return Err(format!(
            "mios.toml [workspace].code_workspace {code_workspace:?} must be a file name ending in .code-workspace"
        ));
    }
    let rows = ws
        .get("repos")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or("mios.toml [workspace].repos must be a non-empty array of { name, url, label }")?;
    let mut repos: Vec<Repo> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let at = format!("workspace.repos[{i}]");
        let t = row
            .as_table()
            .ok_or_else(|| format!("mios.toml [{at}] is not a table"))?;
        let name = text(t, &at, "name")?;
        if !valid_repo_name(&name) {
            return Err(format!(
                "mios.toml [{at}].name {name:?} must be one directory name of [A-Za-z0-9._-]"
            ));
        }
        if repos.iter().any(|r| r.name == name) {
            return Err(format!("mios.toml [workspace].repos names {name:?} twice"));
        }
        let url_ref = text(t, &at, "url")?;
        let var = reference_name(&url_ref)
            .filter(|v| URL_REGISTRIES.iter().any(|p| v.starts_with(p)))
            .ok_or_else(|| {
                format!(
                    "mios.toml [workspace].repos {name}: url {url_ref:?} must be one ${{MIOS_URLS_*}} or ${{MIOS_BOOTSTRAP_*}} reference to the key that owns the remote, never a literal"
                )
            })?;
        let url = lookup(var)
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| format!("mios.toml [workspace].repos {name}: {var} does not resolve"))?;
        if url.contains("${") || url.chars().any(char::is_whitespace) || !git_remote(&url) {
            return Err(format!(
                "mios.toml [workspace].repos {name}: {var} resolves to {url:?}, which is not a git remote"
            ));
        }
        let label = text_or_empty(t, &at, "label")?;
        repos.push(Repo {
            path: root.join(&name),
            label: if label.is_empty() {
                name.clone()
            } else {
                label
            },
            name,
            url_ref,
            url,
        });
    }
    if !repos.iter().any(|r| r.name == primary) {
        return Err(format!(
            "mios.toml [workspace].primary {primary:?} is not in [workspace].repos"
        ));
    }

    let id = section(doc, "identity")?;
    let user_name = text(id, "identity", "fullname")?;
    let user_email = text(id, "identity", "email")?;
    if user_name.contains(['\n', '\r']) || user_email.contains(['\n', '\r']) {
        return Err("mios.toml [identity].fullname and .email must be single lines".into());
    }
    let g = section(doc, "workspace.git")?;
    let sign_commits = g
        .get("sign_commits")
        .and_then(Value::as_bool)
        .ok_or("mios.toml [workspace.git].sign_commits must be a boolean")?;
    let signing_format = text(g, "workspace.git", "signing_format")?;
    if !SIGNING_FORMATS.contains(&signing_format.as_str()) {
        return Err(format!(
            "mios.toml [workspace.git].signing_format {signing_format:?} must be one of {}",
            SIGNING_FORMATS.join(", ")
        ));
    }
    let signing_key = text_or_empty(g, "workspace.git", "signing_key")?;
    if sign_commits && signing_key.is_empty() {
        return Err(
            "mios.toml [workspace.git].sign_commits = true needs a signing_key; git cannot sign without one"
                .into(),
        );
    }

    let o = section(doc, "workspace.overlay")?;
    let at = "workspace.overlay";
    let repo = text(o, at, "repo")?;
    let repo_path = repos
        .iter()
        .find(|r| r.name == repo)
        .map(|r| r.path.clone())
        .ok_or_else(|| {
            format!("mios.toml [workspace.overlay].repo {repo:?} is not in [workspace].repos")
        })?;
    layer_path(&repo_path, "the overlay repo checkout")?;
    let trees = texts(o, at, "trees")?;
    let mut seen: Vec<&String> = Vec::new();
    for t in &trees {
        if !OVERLAY_TREES.contains(&t.as_str()) || seen.contains(&t) {
            return Err(format!(
                "mios.toml [workspace.overlay].trees may name only {} (Law 1 USR-OVER-ETC), each once; {t:?} is not allowed",
                OVERLAY_TREES.join(" and ")
            ));
        }
        seen.push(t);
    }
    if trees.is_empty() {
        return Err("mios.toml [workspace.overlay].trees is empty".into());
    }
    let state = PathBuf::from(text(o, at, "state")?);
    layer_path(&state, "mios.toml [workspace.overlay].state")?;
    if state.starts_with(&root)
        || trees
            .iter()
            .any(|t| state.starts_with(Path::new("/").join(t)))
    {
        return Err(format!(
            "mios.toml [workspace.overlay].state {} must lie outside [workspace].root and the overlaid trees",
            state.display()
        ));
    }
    let scratch_size = text(o, at, "scratch_size")?;
    if !tmpfs_size(&scratch_size) {
        return Err(format!(
            "mios.toml [workspace.overlay].scratch_size {scratch_size:?} must be a tmpfs size such as 4g"
        ));
    }
    let watch_debounce_ms = o
        .get("watch_debounce_ms")
        .and_then(Value::as_integer)
        .filter(|v| (1..=60_000).contains(v))
        .ok_or(
            "mios.toml [workspace.overlay].watch_debounce_ms must be an integer from 1 to 60000",
        )? as u64;
    let exclude = texts(o, at, "exclude")?;
    let opaque = texts(o, at, "opaque")?;
    for (key, list) in [("exclude", &exclude), ("opaque", &opaque)] {
        if let Some(bad) = list.iter().find(|e| !tree_entry(e, &trees)) {
            return Err(format!(
                "mios.toml [workspace.overlay].{key} entry {bad:?} must be a relative <tree>/<path> under {}",
                trees.join(" or ")
            ));
        }
    }
    let at = "workspace.push";
    let p = section(doc, at)?;
    let branch_prefix = text(p, at, "branch_prefix")?;
    if !valid_repo_name(&branch_prefix) || branch_prefix.starts_with(['-', '.']) {
        return Err(format!(
            "mios.toml [workspace.push].branch_prefix {branch_prefix:?} cannot start a branch name"
        ));
    }
    let system_trees = texts(p, at, "system_trees")?;
    // /etc is the host's own (Law 1): its values never travel upstream from a running system.
    if let Some(bad) = system_trees.iter().find(|t| *t != "usr") {
        return Err(format!(
            "mios.toml [workspace.push].system_trees may name only usr, not {bad:?}"
        ));
    }
    let push = PushPolicy {
        branch_prefix,
        system_trees,
        system_exclude: texts(p, at, "system_exclude")?,
        exclude: texts(p, at, "exclude")?,
        system_roots: doc
            .get("ide")
            .and_then(|i| i.get("system_root"))
            .and_then(Value::as_str)
            .into_iter()
            .chain(["/"])
            .map(PathBuf::from)
            .collect(),
    };
    Ok(Plan {
        push,
        code_workspace: root.join(&code_workspace),
        root,
        primary,
        repos,
        git: GitPolicy {
            user_name,
            user_email,
            sign_commits,
            signing_format,
            signing_key,
        },
        overlay: OverlayPlan {
            repo,
            repo_path,
            trees,
            state,
            scratch_size,
            watch_debounce_ms,
            exclude,
            opaque,
        },
    })
}

/// The plan from the layered SSOT: `root` selects a checkout's vendor and host
/// tiers (its usr/share/mios/mios.toml), None the live system tiers; the user
/// tier and the process environment apply either way.
pub fn load_plan(root: Option<&Path>) -> Result<Plan, String> {
    let merged = mios_resolver::resolve_merged(root, false).map_err(|e| e.to_string())?;
    let resolved = mios_resolver::resolve_env(root).map_err(|e| e.to_string())?;
    plan_from(&merged, |name| {
        mios_resolver::runtime::lookup_in(name, |n| std::env::var(n).ok(), &resolved)
    })
}

/// The multi-root code-workspace: one folder per repo, relative to the
/// workspace root that holds the file, in table order.
pub fn render_code_workspace(plan: &Plan) -> String {
    render_code_workspace_rows(
        plan.repos
            .iter()
            .map(|r| (r.label.as_str(), r.name.as_str())),
    )
}

/// Shared projection for the development image and the separate IDE checkout mount.
pub fn render_code_workspace_rows<'a>(
    rows: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> String {
    let folders: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|(label, name)| serde_json::json!({ "name": label, "path": name }))
        .collect();
    let mut out = serde_json::to_string_pretty(&serde_json::json!({ "folders": folders }))
        .unwrap_or_default();
    out.push('\n');
    out
}

/// Write the code-workspace; Ok(true) when the file changed.
pub fn write_code_workspace(plan: &Plan) -> Result<bool, String> {
    let want = render_code_workspace(plan);
    if fs::read_to_string(&plan.code_workspace).ok().as_deref() == Some(want.as_str()) {
        return Ok(false);
    }
    let dir = plan
        .code_workspace
        .parent()
        .ok_or("the code-workspace path has no directory")?;
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = plan.code_workspace.with_extension("code-workspace.tmp");
    fs::write(&tmp, want).map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, &plan.code_workspace)
        .map_err(|e| format!("{}: {e}", plan.code_workspace.display()))?;
    Ok(true)
}

/// The repo-local git config `sync` writes: identity from [identity], signing
/// from [workspace.git]. None unsets the key.
pub fn git_config_ops(g: &GitPolicy) -> Vec<(&'static str, Option<String>)> {
    vec![
        ("user.name", Some(g.user_name.clone())),
        ("user.email", Some(g.user_email.clone())),
        ("commit.gpgsign", Some(g.sign_commits.to_string())),
        ("gpg.format", Some(g.signing_format.clone())),
        (
            "user.signingkey",
            (!g.signing_key.is_empty()).then(|| g.signing_key.clone()),
        ),
    ]
}

struct GitOut {
    ok: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn git(dir: Option<&Path>, args: &[&str]) -> GitOut {
    let mut cmd = Command::new("git");
    if let Some(d) = dir {
        cmd.arg("-C").arg(d);
    }
    // A private remote fails instead of waiting on a credential prompt.
    cmd.args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    match cmd.output() {
        Ok(o) => GitOut {
            ok: o.status.success(),
            code: o.status.code(),
            stdout: String::from_utf8_lossy(&o.stdout).trim().to_string(),
            stderr: String::from_utf8_lossy(&o.stderr).trim().to_string(),
        },
        Err(e) => GitOut {
            ok: false,
            code: None,
            stdout: String::new(),
            stderr: format!("git: {e}"),
        },
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RepoReport {
    pub name: String,
    pub path: PathBuf,
    /// cloned | fast-forwarded | up-to-date | kept | diverged | fetched | missing | failed
    pub state: String,
    pub branch: Option<String>,
    pub default_branch: Option<String>,
    /// Whether origin is the SSOT url; a mismatch is reported, never rewritten.
    pub origin_matches: Option<bool>,
    pub detail: String,
}

fn apply_git_config(path: &Path, policy: &GitPolicy) -> Result<(), String> {
    for (key, value) in git_config_ops(policy) {
        let out = match &value {
            Some(v) => git(Some(path), &["config", "--local", key, v]),
            None => git(Some(path), &["config", "--local", "--unset-all", key]),
        };
        // --unset-all of a key that is not set exits 5: already the wanted state.
        if !out.ok && !(value.is_none() && out.code == Some(5)) {
            return Err(format!("git config {key}: {}", out.stderr));
        }
    }
    Ok(())
}

/// Clone or update one checkout. Never destructive: a dirty, diverged or
/// non-default-branch checkout is fetched and left as it is.
pub fn sync_repo(repo: &Repo, policy: &GitPolicy, offline: bool) -> RepoReport {
    let mut r = RepoReport {
        name: repo.name.clone(),
        path: repo.path.clone(),
        state: String::new(),
        branch: None,
        default_branch: None,
        origin_matches: None,
        detail: String::new(),
    };
    let p = repo.path.as_path();
    let path_arg = repo.path.to_string_lossy().into_owned();
    if !p.join(".git").exists() {
        if offline {
            r.state = "missing".into();
            r.detail = "offline: not cloned".into();
            return r;
        }
        let occupied = fs::read_dir(p)
            .map(|mut d| d.next().is_some())
            .unwrap_or(false);
        if occupied {
            r.state = "failed".into();
            r.detail = "the directory exists and is not a git checkout; left as is".into();
            return r;
        }
        if let Some(parent) = p.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                r.state = "failed".into();
                r.detail = format!("{}: {e}", parent.display());
                return r;
            }
        }
        let out = git(
            None,
            &["clone", "--origin", "origin", "--", &repo.url, &path_arg],
        );
        if !out.ok {
            r.state = "failed".into();
            r.detail = out.stderr;
            return r;
        }
        r.state = "cloned".into();
    } else if !offline {
        let out = git(Some(p), &["fetch", "--prune", "--quiet", "origin"]);
        if out.ok {
            // Follow a remote whose default branch changed.
            git(Some(p), &["remote", "set-head", "origin", "--auto"]);
        } else {
            r.detail = format!("fetch failed: {}", out.stderr);
        }
    }
    let default = Some(git(
        Some(p),
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    ))
    .filter(|o| o.ok)
    .and_then(|o| o.stdout.strip_prefix("origin/").map(str::to_string));
    let branch = Some(git(
        Some(p),
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    ))
    .filter(|o| o.ok)
    .map(|o| o.stdout);
    let origin = git(Some(p), &["remote", "get-url", "origin"]);
    r.origin_matches = origin.ok.then(|| origin.stdout == repo.url);
    if r.state.is_empty() {
        let note = |r: &mut RepoReport, d: String| {
            r.detail = if r.detail.is_empty() {
                d
            } else {
                format!("{}; {d}", r.detail)
            };
        };
        match (&default, &branch) {
            (None, _) => {
                r.state = "fetched".into();
                note(
                    &mut r,
                    "origin has no default branch (origin/HEAD); left as is".into(),
                );
            }
            (Some(d), Some(b)) if b == d => {
                let status = git(Some(p), &["status", "--porcelain", "--untracked-files=no"]);
                if !status.ok || !status.stdout.is_empty() {
                    r.state = "kept".into();
                    note(&mut r, format!("local changes; origin/{d} fetched only"));
                } else {
                    let before = git(Some(p), &["rev-parse", "HEAD"]).stdout;
                    let upstream = format!("origin/{d}");
                    if git(Some(p), &["merge", "--ff-only", "--quiet", &upstream]).ok {
                        let after = git(Some(p), &["rev-parse", "HEAD"]).stdout;
                        let moved = if after == before {
                            "up-to-date"
                        } else {
                            "fast-forwarded"
                        };
                        r.state = moved.into();
                    } else {
                        r.state = "diverged".into();
                        note(
                            &mut r,
                            format!("local commits are not on origin/{d}; left as is"),
                        );
                    }
                }
            }
            (Some(d), b) => {
                r.state = "kept".into();
                let on = b.clone().unwrap_or_else(|| "a detached HEAD".into());
                note(&mut r, format!("on {on}; origin/{d} fetched"));
            }
        }
    }
    if let Some(d) = &default {
        let local = format!("refs/heads/{d}");
        if git(Some(p), &["rev-parse", "--verify", "--quiet", &local]).ok {
            let upstream = format!("origin/{d}");
            git(
                Some(p),
                &["branch", "--quiet", "--set-upstream-to", &upstream, d],
            );
        }
    }
    if let Err(e) = apply_git_config(p, policy) {
        r.state = "failed".into();
        r.detail = e;
    }
    r.default_branch = default;
    r.branch = branch;
    r
}

pub fn sync(plan: &Plan, offline: bool) -> Vec<RepoReport> {
    plan.repos
        .iter()
        .map(|r| sync_repo(r, &plan.git, offline))
        .collect()
}

fn print_plan(plan: &Plan) {
    println!(
        "workspace: {} (primary {})",
        plan.root.display(),
        plan.primary
    );
    println!("code-workspace: {}", plan.code_workspace.display());
    for r in &plan.repos {
        println!(
            "repo {}: {} <- {} = {}",
            r.name,
            r.path.display(),
            r.url_ref,
            r.url
        );
    }
    println!(
        "git: user.name and user.email from [identity]; commit.gpgsign={} gpg.format={} user.signingkey={}",
        plan.git.sign_commits,
        plan.git.signing_format,
        if plan.git.signing_key.is_empty() { "(unset)" } else { "(set)" }
    );
    let o = &plan.overlay;
    println!(
        "overlay: {} trees {} over /{} (scratch tmpfs {} on {}, watch debounce {} ms)",
        o.repo,
        o.trees.join(","),
        o.trees.join(", /"),
        o.scratch_size,
        o.state.display(),
        o.watch_debounce_ms
    );
    println!(
        "  exclude (the container's own copy wins): {}",
        o.exclude.join(" ")
    );
    println!("  opaque (the repo's listing wins): {}", o.opaque.join(" "));
}

pub fn dispatch(action: &WorkspaceCommand, root: Option<&Path>) -> i32 {
    let plan = match load_plan(root) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[workspace] {e}");
            return 2;
        }
    };
    match action {
        WorkspaceCommand::Plan { json } => {
            if *json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&plan).unwrap_or_default()
                );
            } else {
                print_plan(&plan);
            }
            0
        }
        WorkspaceCommand::Sync { offline, json } => {
            if let Err(e) = fs::create_dir_all(&plan.root) {
                eprintln!("[workspace] {}: {e}", plan.root.display());
                return 1;
            }
            let reports = sync(&plan, *offline);
            let written = write_code_workspace(&plan);
            if *json {
                let doc = serde_json::json!({
                    "repos": reports,
                    "code_workspace": plan.code_workspace,
                    "code_workspace_written": written.as_ref().ok(),
                });
                println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
            } else {
                for r in &reports {
                    let on = r.branch.as_deref().unwrap_or("-");
                    let tail = if r.detail.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", r.detail)
                    };
                    println!(
                        "[workspace] {} {} ({on}) {}{tail}",
                        r.name,
                        r.state,
                        r.path.display()
                    );
                    if r.origin_matches == Some(false) {
                        println!(
                            "[workspace] {} origin is not the SSOT url; left as is",
                            r.name
                        );
                    }
                }
            }
            match written {
                Ok(changed) => {
                    if !*json {
                        let what = if changed { "wrote" } else { "unchanged" };
                        println!("[workspace] {what} {}", plan.code_workspace.display());
                    }
                }
                Err(e) => {
                    eprintln!("[workspace] code-workspace: {e}");
                    return 1;
                }
            }
            i32::from(reports.iter().any(|r| r.state == "failed"))
        }
        WorkspaceCommand::Push {
            message,
            repo,
            from_system,
            dry_run,
            ready,
        } => {
            let message = message.join(" ");
            let req = crate::workspace_push::Request {
                message: message.trim(),
                repo: repo.as_deref(),
                from_system: *from_system,
                dry_run: *dry_run,
                ready: *ready,
            };
            match crate::workspace_push::push(&plan, &req, &mut |m| println!("[sync] {m}")) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("[sync] {e}");
                    1
                }
            }
        }
        WorkspaceCommand::CodeWorkspace { stdout, check } => {
            if *stdout {
                print!("{}", render_code_workspace(&plan));
                return 0;
            }
            if *check {
                let same = fs::read_to_string(&plan.code_workspace).ok()
                    == Some(render_code_workspace(&plan));
                if !same {
                    eprintln!(
                        "[workspace] {} differs from the resolved [workspace].repos; run `miosd workspace code-workspace`",
                        plan.code_workspace.display()
                    );
                }
                return i32::from(!same);
            }
            match write_code_workspace(&plan) {
                Ok(_) => {
                    println!("[workspace] {}", plan.code_workspace.display());
                    0
                }
                Err(e) => {
                    eprintln!("[workspace] {e}");
                    1
                }
            }
        }
        WorkspaceCommand::Overlay { action } => overlay_dispatch(action, &plan, root),
    }
}

#[cfg(target_os = "linux")]
fn overlay_dispatch(action: &OverlayCommand, plan: &Plan, root: Option<&Path>) -> i32 {
    let print = |lines: Vec<String>| {
        for l in lines {
            println!("[workspace:overlay] {l}");
        }
    };
    let result = match action {
        OverlayCommand::Apply => overlay::apply(plan, false).map(print),
        OverlayCommand::Refresh => overlay::apply(plan, true).map(print),
        OverlayCommand::Watch => overlay::watch(root),
        OverlayCommand::Reset => overlay::reset(plan).map(print),
        OverlayCommand::Status { json } => overlay::status(plan).map(|v| {
            if *json {
                println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            } else {
                print(overlay::status_lines(&v));
            }
        }),
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("[workspace:overlay] {e}");
            1
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn overlay_dispatch(_: &OverlayCommand, _: &Plan, _: Option<&Path>) -> i32 {
    eprintln!("[workspace:overlay] the repo overlay is overlayfs, so it runs only on Linux");
    2
}

/// The overlay: per tree T, `/T` becomes overlayfs with
///   upper  = <state>/T/upper     (tmpfs scratch: every container write lands here)
///   lower1 = <repo>/T            (the checkout's tree, read through, never written)
///   lower2 = <state>/base/T      (a recursive bind of the container's own /T taken
///                                 before the first mount: image plus its writable layer)
/// then `exclude` paths are bound back from base (the container's own copy wins),
/// `opaque` directories drop entries the repo lacks, and the runtime's own mounts
/// under T (resolv.conf, hosts, hostname) are bound back on top from base.
#[cfg(target_os = "linux")]
pub mod overlay {
    use super::{Plan, OVERLAY_TREES};
    use serde::{Deserialize, Serialize};
    use std::collections::BTreeMap;
    use std::ffi::{CString, OsStr, OsString};
    use std::fs;
    use std::io;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::path::{Path, PathBuf};

    /// The source of every mount this tool makes, so mountinfo tells them apart.
    pub const SOURCE: &str = "mios-workspace";
    const STATE_FILE: &str = "state.json";
    const WATCH_MASK: u32 = libc::IN_CREATE
        | libc::IN_DELETE
        | libc::IN_MOVED_FROM
        | libc::IN_MOVED_TO
        | libc::IN_DELETE_SELF
        | libc::IN_MOVE_SELF;

    #[derive(Debug, Clone, PartialEq)]
    pub struct MountEntry {
        pub mount_point: PathBuf,
        pub fstype: String,
        pub source: String,
    }

    fn unescape(field: &str) -> Vec<u8> {
        let b = field.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'\\'
                && i + 3 < b.len()
                && b[i + 1..=i + 3].iter().all(|c| (b'0'..=b'7').contains(c))
            {
                let v = u32::from(b[i + 1] - b'0') * 64
                    + u32::from(b[i + 2] - b'0') * 8
                    + u32::from(b[i + 3] - b'0');
                out.push(v as u8);
                i += 4;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        out
    }

    /// /proc/self/mountinfo, in mount order (a later entry covers an earlier one at the same point).
    pub fn parse_mountinfo(text: &str) -> Vec<MountEntry> {
        text.lines()
            .filter_map(|line| {
                let (head, tail) = line.split_once(" - ")?;
                let mount_point = head.split(' ').nth(4)?;
                let mut tail = tail.split(' ');
                let fstype = tail.next()?.to_string();
                let source = String::from_utf8_lossy(&unescape(tail.next()?)).into_owned();
                Some(MountEntry {
                    mount_point: PathBuf::from(OsString::from_vec(unescape(mount_point))),
                    fstype,
                    source,
                })
            })
            .collect()
    }

    fn read_mounts() -> Result<Vec<MountEntry>, String> {
        fs::read_to_string("/proc/self/mountinfo")
            .map(|t| parse_mountinfo(&t))
            .map_err(|e| format!("/proc/self/mountinfo: {e}"))
    }

    /// The mount a lookup of `path` sees: the last one listed there.
    pub fn top_at<'a>(mounts: &'a [MountEntry], path: &Path) -> Option<&'a MountEntry> {
        mounts.iter().rev().find(|m| m.mount_point == path)
    }

    pub fn ours(m: Option<&MountEntry>, fstype: &str) -> bool {
        m.is_some_and(|m| m.source == SOURCE && m.fstype == fstype)
    }

    /// The container runtime's own mount points strictly below `tree`
    /// (resolv.conf, hosts, hostname), outside this tool's state.
    pub fn runtime_submounts(mounts: &[MountEntry], tree: &Path, state: &Path) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        for m in mounts {
            if m.mount_point != tree
                && m.mount_point.starts_with(tree)
                && !m.mount_point.starts_with(state)
                && m.source != SOURCE
                && !out.contains(&m.mount_point)
            {
                out.push(m.mount_point.clone());
            }
        }
        out
    }

    pub fn overlay_options(
        repo_tree: &Path,
        base: &Path,
        upper: &Path,
        work: &Path,
        userxattr: bool,
    ) -> String {
        let mut s = format!(
            "lowerdir={}:{},upperdir={},workdir={}",
            repo_tree.display(),
            base.display(),
            upper.display(),
            work.display()
        );
        if userxattr {
            s.push_str(",userxattr");
        }
        s
    }

    /// `<tree>/<rel>` entries of `list` for `tree`, as `<rel>`.
    pub fn entries_under(list: &[String], tree: &str) -> Vec<String> {
        list.iter()
            .filter_map(|e| e.strip_prefix(tree).and_then(|r| r.strip_prefix('/')))
            .map(str::to_string)
            .collect()
    }

    #[derive(Debug, Default, Serialize, Deserialize)]
    pub struct TreeState {
        /// Runtime mount points below the tree, bound back from base after every mount.
        pub runtime: Vec<PathBuf>,
        /// Paths (relative to the tree) this tool hid or replaced in scratch; removed
        /// from scratch before every remount and recomputed against the repo.
        pub made: Vec<String>,
        pub generation: u64,
        pub userxattr: bool,
    }

    #[derive(Debug, Default, Serialize, Deserialize)]
    pub struct State {
        pub trees: BTreeMap<String, TreeState>,
    }

    fn load_state(dir: &Path) -> State {
        fs::read(dir.join(STATE_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save_state(dir: &Path, state: &State) -> Result<(), String> {
        let tmp = dir.join(format!("{STATE_FILE}.tmp"));
        let body = serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?;
        fs::write(&tmp, body).map_err(|e| format!("{}: {e}", tmp.display()))?;
        fs::rename(&tmp, dir.join(STATE_FILE)).map_err(|e| format!("{}: {e}", dir.display()))
    }

    fn invalid() -> io::Error {
        io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in a mount argument")
    }

    fn c(path: &Path) -> io::Result<CString> {
        CString::new(path.as_os_str().as_bytes()).map_err(|_| invalid())
    }

    fn mount(
        source: &Path,
        target: &Path,
        fstype: Option<&str>,
        flags: libc::c_ulong,
        data: Option<&str>,
    ) -> io::Result<()> {
        let source = c(source)?;
        let target = c(target)?;
        let fstype = fstype
            .map(CString::new)
            .transpose()
            .map_err(|_| invalid())?;
        let data = data.map(CString::new).transpose().map_err(|_| invalid())?;
        // SAFETY: every pointer is a NUL-terminated string that outlives the call, or null.
        let rc = unsafe {
            libc::mount(
                source.as_ptr(),
                target.as_ptr(),
                fstype.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
                flags,
                data.as_ref()
                    .map_or(std::ptr::null(), |s| s.as_ptr().cast()),
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Lazy unmount: the mount and everything below it leave the namespace now;
    /// a process still holding a file there keeps it until it lets go.
    fn detach(target: &Path) -> io::Result<()> {
        let t = c(target)?;
        // SAFETY: t is NUL-terminated and outlives the call.
        if unsafe { libc::umount2(t.as_ptr(), libc::MNT_DETACH) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn hint(e: &io::Error) -> &'static str {
        if e.raw_os_error() == Some(libc::EPERM) || e.raw_os_error() == Some(libc::EACCES) {
            " (the container needs CAP_SYS_ADMIN: devcontainer.json capAdd or podman run --cap-add SYS_ADMIN; an AppArmor or SELinux policy that forbids mount blocks it too)"
        } else {
            ""
        }
    }

    fn in_container() -> bool {
        Path::new("/run/.containerenv").exists()
            || Path::new("/.dockerenv").exists()
            || std::env::var_os("container").is_some()
    }

    fn guard() -> Result<(), String> {
        if !in_container() {
            return Err("the repo overlay mounts over /usr and /etc, so it runs only inside a container (no /run/.containerenv, /.dockerenv or $container here); a host is never overlaid".into());
        }
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            return Err("the repo overlay needs root inside the container (sudo)".into());
        }
        Ok(())
    }

    /// Held while mounts change: a refresh of `watch` that is under way must not mount again after a reset.
    fn turn(state: &Path) -> Result<fs::File, String> {
        let dir = state.parent().unwrap_or(state);
        mkdirs(dir)?;
        fs::File::open(dir)
            .and_then(|held| held.lock().map(|()| held))
            .map_err(|e| format!("lock {}: {e}", dir.display()))
    }

    fn mkdirs(p: &Path) -> Result<(), String> {
        fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))
    }

    fn is_whiteout(meta: &fs::Metadata) -> bool {
        meta.file_type().is_char_device() && meta.rdev() == 0
    }

    /// True when scratch holds a real entry at `rel`: the container wrote it.
    fn container_wrote(upper: &Path, rel: &str) -> bool {
        fs::symlink_metadata(upper.join(rel)).is_ok_and(|m| !is_whiteout(&m))
    }

    /// Remove through the overlay, which records a whiteout in scratch.
    fn remove_path(p: &Path) -> io::Result<()> {
        match fs::symlink_metadata(p) {
            Ok(m) if m.is_dir() => fs::remove_dir_all(p),
            Ok(_) => fs::remove_file(p),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn at(p: &Path, e: io::Error) -> String {
        format!("{}: {e}", p.display())
    }

    pub fn is_applied(plan: &Plan) -> bool {
        read_mounts().is_ok_and(|m| ours(top_at(&m, &plan.overlay.state), "tmpfs"))
    }

    /// Mount (or remount, keeping scratch) every tree of the plan.
    pub fn apply(plan: &Plan, require_applied: bool) -> Result<Vec<String>, String> {
        guard()?;
        let o = &plan.overlay;
        let _turn = turn(&o.state)?;
        let mut log = Vec::new();
        mkdirs(&o.state)?;
        let mounts = read_mounts()?;
        if !ours(top_at(&mounts, &o.state), "tmpfs") {
            if require_applied {
                return Err(
                    "the repo overlay is not applied; run `miosd workspace overlay apply`".into(),
                );
            }
            let opts = format!("mode=0700,size={}", o.scratch_size);
            mount(
                Path::new(SOURCE),
                &o.state,
                Some("tmpfs"),
                libc::MS_NOSUID | libc::MS_NODEV,
                Some(opts.as_str()),
            )
            .map_err(|e| {
                format!(
                    "mount the scratch tmpfs on {}: {e}{}",
                    o.state.display(),
                    hint(&e)
                )
            })?;
            log.push(format!(
                "scratch: tmpfs (size {}) on {}",
                o.scratch_size,
                o.state.display()
            ));
        }
        let mut state = load_state(&o.state);
        for tree in &o.trees {
            let ts = state.trees.entry(tree.clone()).or_default();
            let result = apply_tree(plan, tree, ts);
            match result {
                Ok(lines) => log.extend(lines),
                Err(e) => {
                    save_state(&o.state, &state)?;
                    return Err(e);
                }
            }
        }
        save_state(&o.state, &state)?;
        Ok(log)
    }

    fn apply_tree(plan: &Plan, tree: &str, ts: &mut TreeState) -> Result<Vec<String>, String> {
        let o = &plan.overlay;
        let target = Path::new("/").join(tree);
        let repo_tree = o.repo_path.join(tree);
        if !repo_tree.is_dir() {
            return Ok(vec![format!(
                "/{tree}: {} is not a directory; /{tree} stays the container's own",
                repo_tree.display()
            )]);
        }
        let base = o.state.join("base").join(tree);
        let upper = o.state.join(tree).join("upper");
        let mounts = read_mounts()?;
        let applied = ours(top_at(&mounts, &target), "overlay");
        if !applied {
            ts.runtime = runtime_submounts(&mounts, &target, &o.state);
            if top_at(&mounts, &base).is_none() {
                mkdirs(&base)?;
                mount(&target, &base, None, libc::MS_BIND | libc::MS_REC, None)
                    .map_err(|e| format!("bind /{tree} to {}: {e}{}", base.display(), hint(&e)))?;
            }
        } else if top_at(&mounts, &base).is_none() {
            return Err(format!(
                "/{tree} carries the repo overlay but its base view {} is gone; run `miosd workspace overlay reset`",
                base.display()
            ));
        }
        // A fresh workdir per mount: a detached mount still in use keeps its own.
        let work = o
            .state
            .join(tree)
            .join(format!("work-{}", ts.generation + 1));
        mkdirs(&upper)?;
        mkdirs(&work)?;
        if applied {
            detach(&target).map_err(|e| format!("unmount /{tree}: {e}"))?;
        }
        for rel in std::mem::take(&mut ts.made) {
            let p = upper.join(&rel);
            if fs::symlink_metadata(&p).is_ok_and(|m| is_whiteout(&m) || m.file_type().is_symlink())
            {
                fs::remove_file(&p).map_err(|e| at(&p, e))?;
            }
        }
        let opts = |x: bool| overlay_options(&repo_tree, &base, &upper, &work, x);
        let mut userxattr = ts.userxattr;
        if let Err(first) = mount(
            Path::new(SOURCE),
            &target,
            Some("overlay"),
            0,
            Some(opts(userxattr).as_str()),
        ) {
            userxattr = !userxattr;
            mount(
                Path::new(SOURCE),
                &target,
                Some("overlay"),
                0,
                Some(opts(userxattr).as_str()),
            )
            .map_err(|e| {
                format!(
                    "mount the overlay on /{tree}: {first}; {} userxattr: {e}{}",
                    if userxattr { "with" } else { "without" },
                    hint(&first)
                )
            })?;
        }
        ts.userxattr = userxattr;
        ts.generation += 1;
        let mut log = vec![format!(
            "/{tree}: scratch {} > repo {} > container's own /{tree} (mount {})",
            upper.display(),
            repo_tree.display(),
            ts.generation
        )];
        match finish_tree(plan, tree, &target, &base, &upper, &repo_tree, ts) {
            Ok(lines) => log.extend(lines),
            Err(e) => {
                // Never leave a half-built overlay: /T falls back to the container's own tree.
                let _ = detach(&target);
                return Err(format!(
                    "/{tree}: {e}; the overlay was removed from /{tree}"
                ));
            }
        }
        if let Ok(rd) = fs::read_dir(o.state.join(tree)) {
            for e in rd.flatten() {
                let path = e.path();
                if path != work && e.file_name().to_string_lossy().starts_with("work-") {
                    let _ = fs::remove_dir_all(&path);
                }
            }
        }
        Ok(log)
    }

    fn finish_tree(
        plan: &Plan,
        tree: &str,
        target: &Path,
        base: &Path,
        upper: &Path,
        repo_tree: &Path,
        ts: &mut TreeState,
    ) -> Result<Vec<String>, String> {
        let o = &plan.overlay;
        let mut log = Vec::new();
        let (mut kept, mut hidden) = (0usize, 0usize);
        for rel in entries_under(&o.exclude, tree) {
            let own = base.join(&rel);
            let merged = target.join(&rel);
            match fs::symlink_metadata(&own) {
                Ok(m) if m.file_type().is_symlink() => {
                    let link = fs::read_link(&own).map_err(|e| at(&own, e))?;
                    if fs::read_link(&merged).ok().as_ref() != Some(&link) {
                        remove_path(&merged).map_err(|e| at(&merged, e))?;
                        std::os::unix::fs::symlink(&link, &merged).map_err(|e| at(&merged, e))?;
                        ts.made.push(rel.clone());
                    }
                    kept += 1;
                }
                Ok(_) => {
                    mount(&own, &merged, None, libc::MS_BIND | libc::MS_REC, None).map_err(
                        |e| format!("bind {} over {}: {e}", own.display(), merged.display()),
                    )?;
                    kept += 1;
                }
                Err(_) => {
                    if fs::symlink_metadata(repo_tree.join(&rel)).is_ok()
                        && !container_wrote(upper, &rel)
                    {
                        remove_path(&merged).map_err(|e| at(&merged, e))?;
                        ts.made.push(rel.clone());
                        hidden += 1;
                    }
                }
            }
        }
        log.push(format!(
            "/{tree}: exclude kept the container's own copy of {kept} path(s) and hid {hidden} repo-only path(s)"
        ));
        let mut pruned = 0usize;
        for rel in entries_under(&o.opaque, tree) {
            let repo_dir = repo_tree.join(&rel);
            let own_dir = base.join(&rel);
            if !repo_dir.is_dir() || !own_dir.is_dir() {
                continue;
            }
            for entry in fs::read_dir(&own_dir)
                .map_err(|e| at(&own_dir, e))?
                .flatten()
            {
                let name = entry.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
                let child = format!("{rel}/{name_str}");
                if fs::symlink_metadata(repo_dir.join(&name)).is_err()
                    && !container_wrote(upper, &child)
                {
                    let merged = target.join(&child);
                    remove_path(&merged).map_err(|e| at(&merged, e))?;
                    ts.made.push(child);
                    pruned += 1;
                }
            }
        }
        if !entries_under(&o.opaque, tree).is_empty() {
            log.push(format!(
                "/{tree}: opaque hid {pruned} entry(ies) the repo does not carry"
            ));
        }
        let mut rebound = 0usize;
        for m in &ts.runtime {
            let Ok(rel) = m.strip_prefix(target) else {
                continue;
            };
            let own = base.join(rel);
            let Ok(meta) = fs::metadata(&own) else {
                continue;
            };
            if fs::symlink_metadata(m).is_err() {
                if meta.is_dir() {
                    mkdirs(m)?;
                } else {
                    fs::write(m, b"").map_err(|e| at(m, e))?;
                }
            }
            mount(&own, m, None, libc::MS_BIND | libc::MS_REC, None)
                .map_err(|e| format!("bind the runtime's {} back: {e}", m.display()))?;
            rebound += 1;
        }
        if rebound > 0 {
            log.push(format!(
                "/{tree}: {rebound} runtime mount(s) bound back on top"
            ));
        }
        Ok(log)
    }

    /// Unmount every overlaid tree and the scratch tmpfs: the container sees its own trees again.
    pub fn reset(plan: &Plan) -> Result<Vec<String>, String> {
        guard()?;
        let o = &plan.overlay;
        let _turn = turn(&o.state)?;
        let mut log = Vec::new();
        for tree in OVERLAY_TREES {
            let target = Path::new("/").join(tree);
            while ours(top_at(&read_mounts()?, &target), "overlay") {
                detach(&target).map_err(|e| format!("unmount {}: {e}", target.display()))?;
                log.push(format!("/{tree}: overlay removed"));
            }
        }
        if ours(top_at(&read_mounts()?, &o.state), "tmpfs") {
            detach(&o.state).map_err(|e| format!("unmount {}: {e}", o.state.display()))?;
            log.push(format!("scratch on {} discarded", o.state.display()));
        }
        if log.is_empty() {
            log.push("nothing was applied".into());
        }
        Ok(log)
    }

    fn count_upper(dir: &Path, files: &mut usize, whiteouts: &mut usize) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let Ok(m) = fs::symlink_metadata(e.path()) else {
                continue;
            };
            if m.is_dir() {
                count_upper(&e.path(), files, whiteouts);
            } else if is_whiteout(&m) {
                *whiteouts += 1;
            } else {
                *files += 1;
            }
        }
    }

    pub fn status(plan: &Plan) -> Result<serde_json::Value, String> {
        let o = &plan.overlay;
        let mounts = read_mounts()?;
        let state = load_state(&o.state);
        let mut trees = serde_json::Map::new();
        for tree in &o.trees {
            let target = Path::new("/").join(tree);
            let upper = o.state.join(tree).join("upper");
            let (mut files, mut whiteouts) = (0usize, 0usize);
            count_upper(&upper, &mut files, &mut whiteouts);
            let ts = state.trees.get(tree);
            trees.insert(
                tree.clone(),
                serde_json::json!({
                    "target": target,
                    "applied": ours(top_at(&mounts, &target), "overlay"),
                    "layers": [upper, o.repo_path.join(tree), o.state.join("base").join(tree)],
                    "scratch_files": files,
                    "scratch_whiteouts": whiteouts,
                    "hidden_or_replaced": ts.map(|t| t.made.clone()).unwrap_or_default(),
                    "runtime_mounts": ts.map(|t| t.runtime.clone()).unwrap_or_default(),
                    "mounts": ts.map_or(0, |t| t.generation),
                    "exclude": entries_under(&o.exclude, tree),
                    "opaque": entries_under(&o.opaque, tree),
                }),
            );
        }
        Ok(serde_json::json!({
            "repo": o.repo,
            "state": o.state,
            "scratch_mounted": ours(top_at(&mounts, &o.state), "tmpfs"),
            "trees": trees,
        }))
    }

    pub fn status_lines(v: &serde_json::Value) -> Vec<String> {
        let mut out = vec![format!(
            "repo {} scratch {} ({})",
            v["repo"].as_str().unwrap_or_default(),
            v["state"].as_str().unwrap_or_default(),
            if v["scratch_mounted"].as_bool() == Some(true) {
                "mounted"
            } else {
                "not mounted"
            }
        )];
        if let Some(trees) = v["trees"].as_object() {
            for (tree, t) in trees {
                out.push(format!(
                    "/{tree}: {} | scratch {} file(s), {} whiteout(s) | hidden or replaced {} | runtime mounts {}",
                    if t["applied"].as_bool() == Some(true) { "overlaid" } else { "not overlaid" },
                    t["scratch_files"],
                    t["scratch_whiteouts"],
                    t["hidden_or_replaced"].as_array().map_or(0, Vec::len),
                    t["runtime_mounts"].as_array().map_or(0, Vec::len),
                ));
            }
        }
        out
    }

    fn wait(fd: i32, timeout_ms: i32) -> Result<bool, String> {
        let mut p = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            // SAFETY: p is one valid pollfd for the duration of the call.
            let rc = unsafe { libc::poll(&mut p, 1, timeout_ms) };
            if rc >= 0 {
                return Ok(rc > 0);
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(format!("poll: {e}"));
            }
        }
    }

    fn add_watches(fd: i32, dir: &Path, dirs: &mut BTreeMap<i32, PathBuf>) {
        let Ok(path) = c(dir) else { return };
        // SAFETY: path is NUL-terminated and outlives the call.
        let wd = unsafe {
            libc::inotify_add_watch(
                fd,
                path.as_ptr(),
                WATCH_MASK | libc::IN_ONLYDIR | libc::IN_DONT_FOLLOW,
            )
        };
        if wd < 0 {
            return;
        }
        dirs.insert(wd, dir.to_path_buf());
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                add_watches(fd, &e.path(), dirs);
            }
        }
    }

    /// Read one batch of events; true when one changed the tree's shape.
    fn drain(fd: i32, buf: &mut [u8], dirs: &mut BTreeMap<i32, PathBuf>) -> bool {
        // SAFETY: buf is valid for writes of buf.len() bytes.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            return false;
        }
        let n = n as usize;
        let header = std::mem::size_of::<libc::inotify_event>();
        let (mut off, mut structural) = (0usize, false);
        while off + header <= n {
            // SAFETY: the kernel wrote a whole inotify_event header at off (off + header <= n);
            // read_unaligned does not need the buffer to be aligned for it.
            let ev: libc::inotify_event =
                unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off).cast()) };
            let end = (off + header + ev.len as usize).min(n);
            let raw = &buf[off + header..end];
            let name = raw.split(|b| *b == 0).next().unwrap_or_default();
            if ev.mask & (WATCH_MASK | libc::IN_Q_OVERFLOW) != 0 {
                structural = true;
            }
            if ev.mask & libc::IN_ISDIR != 0 && ev.mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0
            {
                if let Some(parent) = dirs.get(&ev.wd).cloned() {
                    add_watches(fd, &parent.join(OsStr::from_bytes(name)), dirs);
                }
            }
            if ev.mask & libc::IN_IGNORED != 0 {
                dirs.remove(&ev.wd);
            }
            off += header + ev.len as usize;
        }
        structural
    }

    /// Apply, then refresh after every create, delete or rename under the repo
    /// trees (debounced), so renamed and newly named files show without a manual
    /// refresh. In-place edits need none: overlayfs reads the repo file itself.
    pub fn watch(root: Option<&Path>) -> Result<(), String> {
        let mut plan = super::load_plan(root)?;
        for line in apply(&plan, false)? {
            println!("[workspace:overlay] {line}");
        }
        // SAFETY: inotify_init1 has no pointer arguments.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(format!("inotify_init1: {}", io::Error::last_os_error()));
        }
        let mut dirs = BTreeMap::new();
        for tree in &plan.overlay.trees {
            add_watches(fd, &plan.overlay.repo_path.join(tree), &mut dirs);
        }
        println!(
            "[workspace:overlay] watching {} directories under {}",
            dirs.len(),
            plan.overlay.repo_path.display()
        );
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            if !wait(fd, -1)? {
                continue;
            }
            let mut structural = drain(fd, &mut buf, &mut dirs);
            let debounce = i32::try_from(plan.overlay.watch_debounce_ms).unwrap_or(i32::MAX);
            while wait(fd, debounce)? {
                structural |= drain(fd, &mut buf, &mut dirs);
            }
            if !structural {
                continue;
            }
            if !is_applied(&plan) {
                println!("[workspace:overlay] the overlay was reset; watch exits");
                return Ok(());
            }
            match super::load_plan(root) {
                Ok(p) => plan = p,
                Err(e) => eprintln!("[workspace:overlay] keeping the previous plan: {e}"),
            }
            match apply(&plan, true) {
                Ok(lines) => {
                    for l in lines {
                        println!("[workspace:overlay] refresh: {l}");
                    }
                }
                Err(e) => eprintln!("[workspace:overlay] refresh failed: {e}"),
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const DOC: &str = r#"
[identity]
fullname = "MiOS Operator"
email = "mios@localhost"
[urls]
repo = "https://example.invalid/MiOS.git"
[workspace]
root = "/workspaces"
primary = "MiOS"
code_workspace = "mios.code-workspace"
repos = [
  { name = "MiOS", url = "${MIOS_URLS_REPO}", label = "MiOS (system root)" },
  { name = "mios-bootstrap", url = "${MIOS_URLS_BOOTSTRAP_REPO}", label = "mios-bootstrap (installer and user overlay)" },
  { name = "-dev-loop", url = "${MIOS_URLS_DEV_LOOP_REPO}" },
]
[workspace.git]
sign_commits = false
signing_format = "ssh"
signing_key = ""
[workspace.push]
branch_prefix = "mios-"
system_trees = ["usr"]
system_exclude = ["usr/lib/systemd"]
exclude = [".env"]
[workspace.overlay]
repo = "MiOS"
trees = ["usr", "etc"]
state = "/run/mios/workspace-overlay"
scratch_size = "4g"
watch_debounce_ms = 500
exclude = ["etc/shadow", "etc/sudoers.d"]
opaque = ["usr/lib/mios/mios.d"]
"#;

    fn env() -> BTreeMap<String, String> {
        [
            ("MIOS_URLS_REPO", "https://example.invalid/MiOS.git"),
            (
                "MIOS_URLS_BOOTSTRAP_REPO",
                "https://example.invalid/mios-bootstrap.git",
            ),
            (
                "MIOS_URLS_DEV_LOOP_REPO",
                "https://example.invalid/-dev-loop.git",
            ),
            ("MIOS_PORTS_CODE_SERVER", "8900"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    fn doc() -> Value {
        DOC.parse().unwrap()
    }

    fn plan_of(doc: &Value) -> Result<Plan, String> {
        let e = env();
        plan_from(doc, |n| e.get(n).cloned())
    }

    fn set(doc: &mut Value, path: &[&str], value: Value) {
        let (last, parents) = path.split_last().unwrap();
        let mut cur = doc;
        for p in parents {
            cur = cur.get_mut(*p).unwrap();
        }
        cur.as_table_mut()
            .unwrap()
            .insert((*last).to_string(), value);
    }

    fn repo_url(doc: &mut Value, i: usize, url: &str) {
        let repos = doc["workspace"]["repos"].as_array_mut().unwrap();
        repos[i]
            .as_table_mut()
            .unwrap()
            .insert("url".into(), Value::from(url));
    }

    fn strings(v: &[&str]) -> Value {
        Value::Array(v.iter().map(|s| Value::from(*s)).collect())
    }

    #[test]
    fn resolves_every_reference_into_paths_under_the_root() {
        let plan = plan_of(&doc()).unwrap();
        assert_eq!(plan.root, PathBuf::from("/workspaces"));
        assert_eq!(
            plan.code_workspace,
            PathBuf::from("/workspaces/mios.code-workspace")
        );
        let names: Vec<&str> = plan.repos.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["MiOS", "mios-bootstrap", "-dev-loop"]);
        assert_eq!(plan.repos[0].url, "https://example.invalid/MiOS.git");
        assert_eq!(plan.repos[0].url_ref, "${MIOS_URLS_REPO}");
        assert_eq!(plan.repos[2].path, PathBuf::from("/workspaces/-dev-loop"));
        assert_eq!(
            plan.repos[2].label, "-dev-loop",
            "a missing label is the name"
        );
        assert_eq!(plan.overlay.repo_path, PathBuf::from("/workspaces/MiOS"));
        assert_eq!(plan.overlay.trees, ["usr", "etc"]);
        assert_eq!(plan.git.user_name, "MiOS Operator");
        assert_eq!(plan.git.user_email, "mios@localhost");
    }

    #[test]
    fn a_literal_url_is_refused() {
        let mut d = doc();
        repo_url(&mut d, 1, "https://example.invalid/mios-bootstrap.git");
        let e = plan_of(&d).unwrap_err();
        assert!(e.contains("never a literal"), "{e}");
        for bad in [
            "prefix-${MIOS_URLS_REPO}",
            "${MIOS_URLS_REPO}${MIOS_URLS_REPO}",
            "${mios_urls_repo}",
            "${MIOS_}",
        ] {
            let mut d = doc();
            repo_url(&mut d, 0, bad);
            assert!(plan_of(&d).is_err(), "{bad} must not count as a reference");
        }
    }

    #[test]
    fn a_reference_outside_the_remote_registries_is_refused() {
        let mut d = doc();
        repo_url(&mut d, 0, "${MIOS_PORTS_CODE_SERVER}");
        assert!(plan_of(&d).unwrap_err().contains("MIOS_URLS_"));
    }

    #[test]
    fn an_unresolved_reference_names_its_variable() {
        let mut d = doc();
        repo_url(&mut d, 0, "${MIOS_URLS_NOT_A_KEY}");
        assert!(plan_of(&d)
            .unwrap_err()
            .contains("MIOS_URLS_NOT_A_KEY does not resolve"));
    }

    #[test]
    fn a_resolved_value_that_is_not_a_git_remote_is_refused() {
        let d = doc();
        let mut e = env();
        e.insert("MIOS_URLS_REPO".into(), "not a remote".into());
        assert!(plan_from(&d, |n| e.get(n).cloned())
            .unwrap_err()
            .contains("not a git remote"));
        e.insert("MIOS_URLS_REPO".into(), "${MIOS_URLS_OTHER}".into());
        assert!(plan_from(&d, |n| e.get(n).cloned()).is_err());
        e.insert(
            "MIOS_URLS_REPO".into(),
            "file:///srv/mirror/MiOS.git".into(),
        );
        assert!(
            plan_from(&d, |n| e.get(n).cloned()).is_ok(),
            "a local mirror is a remote"
        );
    }

    #[test]
    fn names_must_be_one_directory_and_unique() {
        for bad in ["..", ".", "a/b", "", "with space"] {
            let mut d = doc();
            let repos = d["workspace"]["repos"].as_array_mut().unwrap();
            repos[1]
                .as_table_mut()
                .unwrap()
                .insert("name".into(), Value::from(bad));
            assert!(plan_of(&d).is_err(), "{bad:?} must be refused");
        }
        let mut d = doc();
        let repos = d["workspace"]["repos"].as_array_mut().unwrap();
        repos[1]
            .as_table_mut()
            .unwrap()
            .insert("name".into(), Value::from("MiOS"));
        assert!(plan_of(&d).unwrap_err().contains("twice"));
    }

    #[test]
    fn primary_and_overlay_repo_must_be_in_the_table() {
        let mut d = doc();
        set(&mut d, &["workspace", "primary"], Value::from("nope"));
        assert!(plan_of(&d).unwrap_err().contains("primary"));
        let mut d = doc();
        set(
            &mut d,
            &["workspace", "overlay", "repo"],
            Value::from("nope"),
        );
        assert!(plan_of(&d)
            .unwrap_err()
            .contains("[workspace.overlay].repo"));
    }

    #[test]
    fn only_usr_and_etc_are_overlaid() {
        for trees in [vec!["usr", "var"], vec!["srv"], vec!["usr", "usr"], vec![]] {
            let mut d = doc();
            set(&mut d, &["workspace", "overlay", "trees"], strings(&trees));
            assert!(plan_of(&d).is_err(), "{trees:?} must be refused");
        }
        let mut d = doc();
        set(
            &mut d,
            &["workspace", "overlay", "trees"],
            strings(&["etc"]),
        );
        set(
            &mut d,
            &["workspace", "overlay", "exclude"],
            strings(&["etc/shadow"]),
        );
        set(&mut d, &["workspace", "overlay", "opaque"], strings(&[]));
        assert_eq!(plan_of(&d).unwrap().overlay.trees, ["etc"]);
    }

    #[test]
    fn exclude_and_opaque_entries_stay_below_an_overlaid_tree() {
        for bad in [
            "var/lib/x",
            "etc/../x",
            "/etc/shadow",
            "etc",
            "etc/",
            "etc//x",
            "usr/./x",
        ] {
            let mut d = doc();
            set(
                &mut d,
                &["workspace", "overlay", "exclude"],
                strings(&[bad]),
            );
            assert!(plan_of(&d).is_err(), "exclude {bad:?} must be refused");
            let mut d = doc();
            set(&mut d, &["workspace", "overlay", "opaque"], strings(&[bad]));
            assert!(plan_of(&d).is_err(), "opaque {bad:?} must be refused");
        }
    }

    #[test]
    fn signing_follows_workspace_git_and_needs_a_key() {
        let mut d = doc();
        set(
            &mut d,
            &["workspace", "git", "sign_commits"],
            Value::from(true),
        );
        assert!(plan_of(&d).unwrap_err().contains("signing_key"));
        set(
            &mut d,
            &["workspace", "git", "signing_key"],
            Value::from("~/.ssh/id_ed25519.pub"),
        );
        let plan = plan_of(&d).unwrap();
        assert!(plan.git.sign_commits);
        set(
            &mut d,
            &["workspace", "git", "signing_format"],
            Value::from("pgp"),
        );
        assert!(plan_of(&d).unwrap_err().contains("signing_format"));
    }

    #[test]
    fn identity_is_single_line() {
        let mut d = doc();
        set(&mut d, &["identity", "fullname"], Value::from("a\nb"));
        assert!(plan_of(&d).is_err());
        let mut d = doc();
        set(&mut d, &["identity", "email"], Value::from(""));
        assert!(plan_of(&d).is_err());
    }

    #[test]
    fn layer_paths_cannot_break_overlay_options() {
        for (key, bad) in [
            ("root", "/work:spaces"),
            ("root", "relative"),
            ("root", "/a,b"),
        ] {
            let mut d = doc();
            set(&mut d, &["workspace", key], Value::from(bad));
            assert!(plan_of(&d).is_err(), "{bad} must be refused");
        }
        for bad in ["/usr/scratch", "/etc/x", "/workspaces/.overlay", "/run/a b"] {
            let mut d = doc();
            set(&mut d, &["workspace", "overlay", "state"], Value::from(bad));
            assert!(plan_of(&d).is_err(), "state {bad} must be refused");
        }
    }

    #[test]
    fn scratch_size_and_debounce_are_checked() {
        for (good, ok) in [
            ("4g", true),
            ("512m", true),
            ("100", true),
            ("0g", false),
            ("4gb", false),
            ("g", false),
            ("-1", false),
        ] {
            let mut d = doc();
            set(
                &mut d,
                &["workspace", "overlay", "scratch_size"],
                Value::from(good),
            );
            assert_eq!(plan_of(&d).is_ok(), ok, "{good}");
        }
        let mut d = doc();
        set(
            &mut d,
            &["workspace", "overlay", "watch_debounce_ms"],
            Value::from(0),
        );
        assert!(plan_of(&d).is_err());
    }

    #[test]
    fn code_workspace_name_is_a_plain_file() {
        for bad in [
            "../x.code-workspace",
            "sub/x.code-workspace",
            ".hidden.code-workspace",
            "x.json",
        ] {
            let mut d = doc();
            set(&mut d, &["workspace", "code_workspace"], Value::from(bad));
            assert!(plan_of(&d).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn the_code_workspace_lists_every_repo_in_table_order() {
        let plan = plan_of(&doc()).unwrap();
        let want = r#"{
  "folders": [
    {
      "name": "MiOS (system root)",
      "path": "MiOS"
    },
    {
      "name": "mios-bootstrap (installer and user overlay)",
      "path": "mios-bootstrap"
    },
    {
      "name": "-dev-loop",
      "path": "-dev-loop"
    }
  ]
}
"#;
        assert_eq!(render_code_workspace(&plan), want);
    }

    #[test]
    fn write_code_workspace_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let mut d = doc();
        set(
            &mut d,
            &["workspace", "root"],
            Value::from(dir.path().to_str().unwrap()),
        );
        let plan = plan_of(&d).unwrap();
        assert!(write_code_workspace(&plan).unwrap());
        assert!(!write_code_workspace(&plan).unwrap());
        assert_eq!(
            fs::read_to_string(&plan.code_workspace).unwrap(),
            render_code_workspace(&plan)
        );
    }

    #[test]
    fn git_config_unsets_an_empty_signing_key() {
        let plan = plan_of(&doc()).unwrap();
        let ops = git_config_ops(&plan.git);
        assert_eq!(ops[0], ("user.name", Some("MiOS Operator".to_string())));
        assert_eq!(ops[2], ("commit.gpgsign", Some("false".to_string())));
        assert_eq!(ops[4], ("user.signingkey", None));
        let mut g = plan.git.clone();
        g.signing_key = "key".into();
        g.sign_commits = true;
        let ops = git_config_ops(&g);
        assert_eq!(ops[2].1.as_deref(), Some("true"));
        assert_eq!(ops[4].1.as_deref(), Some("key"));
    }

    /// The shipped vendor SSOT: every MiOS repo, each url one reference to a [urls] key.
    #[test]
    fn the_vendor_table_names_every_repo_by_reference() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let merged = mios_resolver::resolve_vendor_projection(&root).unwrap();
        let mut exports = mios_resolver::emit::build_exports_map(&merged, 0);
        mios_resolver::emit::resolve_cross_references(&mut exports);
        let plan = plan_from(&merged, |n| exports.get(n).cloned()).unwrap();
        let names: Vec<&str> = plan.repos.iter().map(|r| r.name.as_str()).collect();
        for want in ["MiOS", "mios-bootstrap", "mios-micro", "-dev-loop"] {
            assert!(names.contains(&want), "[workspace].repos lacks {want}");
        }
        let urls = merged["urls"].as_table().unwrap();
        for r in &plan.repos {
            let var = reference_name(&r.url_ref).unwrap();
            let key = var.strip_prefix("MIOS_URLS_").unwrap().to_lowercase();
            // A [urls] key may itself name the key that declares the remote
            // ([urls].bootstrap_repo names [bootstrap].bootstrap_repo).
            let declared = urls
                .get(&key)
                .and_then(Value::as_str)
                .map(|raw| mios_resolver::emit::resolve_sole_reference(&merged, raw).unwrap());
            assert_eq!(
                declared.as_deref(),
                Some(r.url.as_str()),
                "{} -> [urls].{key}",
                r.name
            );
        }
        assert_eq!(plan.primary, "MiOS");
        assert_eq!(plan.overlay.repo, "MiOS");
        assert_eq!(plan.overlay.trees, ["usr", "etc"]);
        assert!(!plan.git.sign_commits && plan.git.signing_key.is_empty());
        for must in ["etc/sudoers.d", "etc/shadow", "etc/mios/secrets.env"] {
            assert!(
                plan.overlay.exclude.iter().any(|e| e == must),
                "exclude lacks {must}"
            );
        }
        let rendered: serde_json::Value =
            serde_json::from_str(&render_code_workspace(&plan)).unwrap();
        assert_eq!(
            rendered["folders"].as_array().unwrap().len(),
            plan.repos.len()
        );
    }

    fn have_git() -> bool {
        Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    fn sh_git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@localhost",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn sync_clones_fast_forwards_and_never_drops_local_work() {
        if !have_git() {
            eprintln!("git is unavailable; skipped");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path();
        let origin = t.join("origin.git");
        let seed = t.join("seed");
        fs::create_dir_all(&seed).unwrap();
        sh_git(
            t,
            &[
                "init",
                "--quiet",
                "--bare",
                "--initial-branch=main",
                origin.to_str().unwrap(),
            ],
        );
        sh_git(&seed, &["init", "--quiet", "--initial-branch=main"]);
        fs::write(seed.join("a.txt"), "1\n").unwrap();
        sh_git(&seed, &["add", "a.txt"]);
        sh_git(&seed, &["commit", "--quiet", "-m", "one"]);
        sh_git(
            &seed,
            &["push", "--quiet", origin.to_str().unwrap(), "main"],
        );

        let mut d = doc();
        set(
            &mut d,
            &["workspace", "root"],
            Value::from(t.join("ws").to_str().unwrap()),
        );
        let url = format!("file://{}", origin.display());
        let e: BTreeMap<String, String> = [
            ("MIOS_URLS_REPO", url.as_str()),
            ("MIOS_URLS_BOOTSTRAP_REPO", url.as_str()),
            ("MIOS_URLS_DEV_LOOP_REPO", url.as_str()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let plan = plan_from(&d, |n| e.get(n).cloned()).unwrap();
        let repo = &plan.repos[0];

        let r = sync_repo(repo, &plan.git, true);
        assert_eq!(r.state, "missing", "offline never clones");

        let r = sync_repo(repo, &plan.git, false);
        assert_eq!(r.state, "cloned", "{}", r.detail);
        assert_eq!(r.default_branch.as_deref(), Some("main"));
        assert_eq!(r.origin_matches, Some(true));
        let cfg = |k: &str| git(Some(&repo.path), &["config", "--local", k]).stdout;
        assert_eq!(cfg("user.name"), "MiOS Operator");
        assert_eq!(cfg("user.email"), "mios@localhost");
        assert_eq!(cfg("commit.gpgsign"), "false");
        assert_eq!(cfg("gpg.format"), "ssh");
        assert!(!git(Some(&repo.path), &["config", "--local", "user.signingkey"]).ok);
        assert_eq!(
            git(
                Some(&repo.path),
                &["rev-parse", "--abbrev-ref", "main@{upstream}"]
            )
            .stdout,
            "origin/main"
        );

        assert_eq!(sync_repo(repo, &plan.git, false).state, "up-to-date");

        fs::write(seed.join("a.txt"), "2\n").unwrap();
        sh_git(&seed, &["commit", "--quiet", "-am", "two"]);
        sh_git(
            &seed,
            &["push", "--quiet", origin.to_str().unwrap(), "main"],
        );
        let r = sync_repo(repo, &plan.git, false);
        assert_eq!(r.state, "fast-forwarded", "{}", r.detail);
        assert_eq!(fs::read_to_string(repo.path.join("a.txt")).unwrap(), "2\n");

        fs::write(repo.path.join("a.txt"), "local\n").unwrap();
        fs::write(seed.join("a.txt"), "3\n").unwrap();
        sh_git(&seed, &["commit", "--quiet", "-am", "three"]);
        sh_git(
            &seed,
            &["push", "--quiet", origin.to_str().unwrap(), "main"],
        );
        let r = sync_repo(repo, &plan.git, false);
        assert_eq!(r.state, "kept", "{}", r.detail);
        assert_eq!(
            fs::read_to_string(repo.path.join("a.txt")).unwrap(),
            "local\n",
            "a dirty checkout is never touched"
        );

        sh_git(&repo.path, &["commit", "--quiet", "-am", "mine"]);
        let r = sync_repo(repo, &plan.git, false);
        assert_eq!(r.state, "diverged", "{}", r.detail);
        assert_eq!(
            fs::read_to_string(repo.path.join("a.txt")).unwrap(),
            "local\n"
        );

        let other = &plan.repos[1];
        fs::create_dir_all(&other.path).unwrap();
        fs::write(other.path.join("keep"), "x").unwrap();
        assert_eq!(
            sync_repo(other, &plan.git, false).state,
            "failed",
            "an occupied non-checkout is left alone"
        );
        assert!(other.path.join("keep").exists());
    }

    #[cfg(target_os = "linux")]
    mod overlay_parts {
        use super::super::overlay::*;
        use std::path::{Path, PathBuf};

        const MOUNTINFO: &str = "\
24 1 0:21 / / rw,relatime - overlay overlay rw,lowerdir=/l,upperdir=/u,workdir=/w
25 24 0:22 /userdata/resolv.conf /etc/resolv.conf rw - ext4 /dev/sdc rw
26 24 0:22 /userdata/hosts /etc/hosts rw - ext4 /dev/sdc rw
27 24 0:23 / /run/mios/workspace-overlay rw - tmpfs mios-workspace rw,size=4g
28 27 0:21 /etc /run/mios/workspace-overlay/base/etc rw - overlay overlay rw
29 24 0:24 / /etc rw - overlay mios-workspace rw,lowerdir=/workspaces/MiOS/etc:/run/x
30 24 0:25 / /mnt/with\\040space rw - tmpfs none rw
";

        #[test]
        fn mountinfo_is_parsed_with_escapes() {
            let m = parse_mountinfo(MOUNTINFO);
            assert_eq!(m.len(), 7);
            assert_eq!(m[1].mount_point, PathBuf::from("/etc/resolv.conf"));
            assert_eq!(m[3].source, SOURCE);
            assert_eq!(m[6].mount_point, PathBuf::from("/mnt/with space"));
        }

        #[test]
        fn the_last_mount_at_a_point_is_the_one_a_lookup_sees() {
            let mut m = parse_mountinfo(MOUNTINFO);
            assert!(ours(top_at(&m, Path::new("/etc")), "overlay"));
            assert!(ours(
                top_at(&m, Path::new("/run/mios/workspace-overlay")),
                "tmpfs"
            ));
            assert!(!ours(top_at(&m, Path::new("/usr")), "overlay"));
            m.push(m[1].clone());
            m.last_mut().unwrap().mount_point = PathBuf::from("/etc");
            assert!(
                !ours(top_at(&m, Path::new("/etc")), "overlay"),
                "something mounted over ours"
            );
        }

        #[test]
        fn runtime_submounts_are_the_runtime_s_own() {
            let m = parse_mountinfo(MOUNTINFO);
            let r = runtime_submounts(
                &m,
                Path::new("/etc"),
                Path::new("/run/mios/workspace-overlay"),
            );
            assert_eq!(
                r,
                [
                    PathBuf::from("/etc/resolv.conf"),
                    PathBuf::from("/etc/hosts")
                ]
            );
            assert!(runtime_submounts(
                &m,
                Path::new("/usr"),
                Path::new("/run/mios/workspace-overlay")
            )
            .is_empty());
        }

        #[test]
        fn overlay_options_stack_scratch_over_repo_over_base() {
            let o = overlay_options(
                Path::new("/workspaces/MiOS/usr"),
                Path::new("/run/s/base/usr"),
                Path::new("/run/s/usr/upper"),
                Path::new("/run/s/usr/work-3"),
                false,
            );
            assert_eq!(o, "lowerdir=/workspaces/MiOS/usr:/run/s/base/usr,upperdir=/run/s/usr/upper,workdir=/run/s/usr/work-3");
            assert!(overlay_options(
                Path::new("/a"),
                Path::new("/b"),
                Path::new("/c"),
                Path::new("/d"),
                true
            )
            .ends_with(",userxattr"));
        }

        #[test]
        fn entries_are_split_per_tree() {
            let list = vec![
                "etc/shadow".to_string(),
                "etc/sudoers.d".to_string(),
                "usr/lib/mios/mios.d".to_string(),
                "etcetera/x".to_string(),
            ];
            assert_eq!(entries_under(&list, "etc"), ["shadow", "sudoers.d"]);
            assert_eq!(entries_under(&list, "usr"), ["lib/mios/mios.d"]);
        }
    }
}
