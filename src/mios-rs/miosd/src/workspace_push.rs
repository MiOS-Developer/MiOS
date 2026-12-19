// AI-hint: `miosd workspace push` (`mios sync`): a [workspace] checkout's local changes go upstream on a [workspace.push].branch_prefix branch with a draft pull request, never to the default branch. Excluded paths stay local, a credential in what would be sent stops it, and --from-system first merges the running system's own edits under [workspace.push].system_trees onto the primary checkout (three-way, the system's commit as the base).
// AI-related: src/mios-rs/miosd/src/workspace.rs, usr/bin/mios, usr/share/mios/mios.toml [workspace.push] [ide].system_root, usr/share/doc/mios/guides/ide.md
// AI-functions: push, slug, changes, bring_from_system

use crate::workspace::{Plan, PushPolicy, Repo};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What the caller asked for.
pub struct Request<'a> {
    pub message: &'a str,
    pub repo: Option<&'a str>,
    pub from_system: bool,
    pub dry_run: bool,
    pub ready: bool,
}

/// git's raw output; Err is what it said.
fn git(dir: &Path, args: &[&str], stdin: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0");
    run(cmd, stdin).map_err(|e| {
        let verb = args.iter().find(|a| !a.starts_with('-')).unwrap_or(&"");
        format!("git {verb}: {e}")
    })
}

fn run(mut cmd: Command, stdin: Option<&[u8]>) -> Result<Vec<u8>, String> {
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    // Written from its own thread: a filter that answers as it reads would fill both pipes.
    let writer = child.stdin.take().map(|mut pipe| {
        let data = stdin.unwrap_or_default().to_vec();
        std::thread::spawn(move || drop(pipe.write_all(&data)))
    });
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if let Some(w) = writer {
        let _ = w.join();
    }
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

fn line(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).trim().to_string()
}

fn names(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect()
}

/// A branch name out of the message: lower case words joined by '-'.
pub fn slug(message: &str) -> String {
    let mut out = String::new();
    for word in message
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        if !out.is_empty() && out.len() + 1 + word.len() > 48 {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.extend(word.chars().take(48).map(|c| c.to_ascii_lowercase()));
    }
    out
}

/// An entry with a '/' names that path and what is under it; one without, that name anywhere.
fn excluded(path: &str, exclude: &[String]) -> bool {
    exclude.iter().any(|e| {
        if e.contains('/') {
            path == e
                || path
                    .strip_prefix(e.as_str())
                    .is_some_and(|r| r.starts_with('/'))
        } else {
            path.split('/').any(|part| part == e)
        }
    })
}

/// (staged, path) of every local change, untracked files included.
fn changes(dir: &Path) -> Result<Vec<(bool, String)>, String> {
    let out = git(
        dir,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ],
        None,
    )?;
    let mut list = Vec::new();
    for entry in names(&out) {
        let (state, path) = entry.split_at_checked(3).ok_or("git status: short entry")?;
        if state.contains('U') || state.starts_with("AA") || state.starts_with("DD") {
            return Err(format!("{path} has an unresolved merge; resolve it first"));
        }
        list.push((!state.starts_with([' ', '?']), path.to_string()));
    }
    Ok(list)
}

fn added_lines(diff: &[u8]) -> String {
    String::from_utf8_lossy(diff)
        .lines()
        .filter(|l| l.starts_with('+') && !l.starts_with("+++ "))
        .map(|l| &l[1..])
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every line the push would publish, read by the credential scanner.
fn refuse_credentials(dir: &Path, base: &str, send: &[String]) -> Result<(), String> {
    let held = PathBuf::from(line(git(dir, &["rev-parse", "--absolute-git-dir"], None)?))
        .join("mios-sync-scan");
    let _ = fs::remove_dir_all(&held);
    let scanned: Result<usize, String> = (|| {
        let mut hits = 0;
        let mut look = |name: &str, text: &str| -> Result<(), String> {
            let file = held.join(name);
            let parent = file.parent().unwrap_or(&held);
            fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
            fs::write(&file, text).map_err(|e| format!("{}: {e}", file.display()))?;
            hits += crate::secret::scan(&file, true).map_err(|e| e.to_string())?;
            Ok(())
        };
        let range = format!("{base}..HEAD");
        let log = git(dir, &["log", "-p", "-U0", "--no-color", &range], None)?;
        look("commits", &added_lines(&log))?;
        let tracked: BTreeSet<String> = names(&git(
            dir,
            &[
                &["--literal-pathspecs", "ls-files", "-z", "--"][..],
                &refs(send),
            ]
            .concat(),
            None,
        )?)
        .into_iter()
        .collect();
        for path in send {
            if tracked.contains(path) {
                let args = [
                    "--literal-pathspecs",
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    "-U0",
                    "HEAD",
                    "--",
                    path,
                ];
                look(path, &added_lines(&git(dir, &args, None)?))?;
            } else if fs::symlink_metadata(dir.join(path)).is_ok_and(|m| m.is_file()) {
                let bytes = fs::read(dir.join(path)).map_err(|e| format!("{path}: {e}"))?;
                look(path, &String::from_utf8_lossy(&bytes))?;
            }
        }
        Ok(hits)
    })();
    let _ = fs::remove_dir_all(&held);
    match scanned? {
        0 => Ok(()),
        n => Err(format!(
            "{n} line(s) look like a credential (named above); nothing was sent"
        )),
    }
}

fn refs(list: &[String]) -> Vec<&str> {
    list.iter().map(String::as_str).collect()
}

fn gh(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("gh");
    cmd.args(args)
        .current_dir(dir)
        .env("GH_PROMPT_DISABLED", "1");
    run(cmd, None).map(line)
}

fn push_repo(
    plan: &Plan,
    repo: &Repo,
    req: &Request,
    say: &mut dyn FnMut(String),
) -> Result<(), String> {
    let dir = repo.path.as_path();
    let default = line(git(
        dir,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
        None,
    )?)
    .strip_prefix("origin/")
    .map(str::to_string)
    .ok_or("origin has no default branch")?;
    let branch = line(
        git(dir, &["symbolic-ref", "--short", "HEAD"], None)
            .map_err(|_| "not on a branch; switch to one first".to_string())?,
    );
    let upstream = format!("origin/{default}");
    let base = line(git(dir, &["merge-base", "HEAD", &upstream], None)?);
    let range = format!("{base}..HEAD");
    let ahead = line(git(dir, &["rev-list", "--count", &range], None)?) != "0";
    let committed = names(&git(
        dir,
        &[
            "log",
            "--format=",
            "--name-only",
            "-z",
            "--no-renames",
            &range,
        ],
        None,
    )?);
    let (stay, send): (Vec<_>, Vec<_>) = changes(dir)?
        .into_iter()
        .partition(|(_, path)| excluded(path, &plan.push.exclude));
    let blocked = stay.iter().filter(|(staged, _)| *staged).map(|(_, p)| p);
    if let Some(path) = blocked
        .chain(committed.iter().filter(|p| excluded(p, &plan.push.exclude)))
        .next()
    {
        return Err(format!(
            "{path} is never sent ([workspace.push].exclude), and it is staged or committed here; take it out first"
        ));
    }
    let send: Vec<String> = send.into_iter().map(|(_, p)| p).collect();
    for (_, path) in &stay {
        say(format!("stays here: {path}"));
    }
    if send.is_empty() && !ahead {
        say(format!("no changes to send (on {branch})"));
        return Ok(());
    }
    for path in &send {
        say(format!("to send: {path}"));
    }
    if req.dry_run {
        return Ok(());
    }
    let name = slug(req.message);
    if name.is_empty() {
        return Err("say what changed: mios sync \"what changed\"".into());
    }
    refuse_credentials(dir, &base, &send)?;
    let hosted = repo.url.starts_with("https://");
    if hosted && gh(dir, &["auth", "status"]).is_err() {
        return Err("sign in to GitHub first: gh auth login (nothing was changed)".into());
    }
    let target = if branch == default {
        let exists = |b: &str| {
            ["refs/heads/", "refs/remotes/origin/"].iter().any(|at| {
                git(
                    dir,
                    &["show-ref", "--verify", "--quiet", &format!("{at}{b}")],
                    None,
                )
                .is_ok()
            })
        };
        let wanted = format!("{}{name}", plan.push.branch_prefix);
        let free = std::iter::once(wanted.clone())
            .chain((2..100).map(|n| format!("{wanted}-{n}")))
            .find(|b| !exists(b))
            .ok_or_else(|| format!("every {wanted} branch name is taken"))?;
        git(dir, &["switch", "--quiet", "--create", &free], None)?;
        free
    } else {
        branch
    };
    if !send.is_empty() {
        git(
            dir,
            &[
                &["--literal-pathspecs", "add", "--all", "--"][..],
                &refs(&send),
            ]
            .concat(),
            None,
        )?;
        git(dir, &["commit", "--quiet", "-m", req.message], None)?;
    }
    // The default branch is reached only through a merged pull request.
    if target == default {
        return Err(format!("refusing to push {default}"));
    }
    let spec = format!("refs/heads/{target}:refs/heads/{target}");
    let helper: &[&str] = if hosted {
        &[
            "-c",
            "credential.helper=",
            "-c",
            "credential.helper=!gh auth git-credential",
        ]
    } else {
        &[]
    };
    git(
        dir,
        &[
            helper,
            &["push", "--quiet", "--set-upstream", "origin", &spec],
        ]
        .concat(),
        None,
    )
    .map_err(|e| format!("the changes are committed on {target}, but not sent: {e}"))?;
    say(format!("sent to {target}"));
    if !hosted {
        return Ok(());
    }
    let open = gh(
        dir,
        &[
            "pr", "list", "--head", &target, "--state", "open", "--json", "url", "--jq", ".[0].url",
        ],
    )
    .unwrap_or_default();
    if !open.is_empty() {
        say(format!("pull request: {open}"));
        return Ok(());
    }
    let title = req.message.lines().next().unwrap_or(&target);
    let mut args = vec![
        "pr",
        "create",
        "--base",
        &default,
        "--head",
        &target,
        "--title",
        title,
        "--body",
        "Sent with `mios sync`.",
    ];
    if !req.ready {
        args.push("--draft");
    }
    let url = gh(dir, &args).map_err(|e| format!("sent to {target}, but no pull request: {e}"))?;
    say(format!("pull request: {url}"));
    Ok(())
}

fn same_text(a: &[u8], b: &[u8]) -> bool {
    let plain = |s: &[u8]| {
        s.iter()
            .copied()
            .filter(|c| *c != b'\r')
            .collect::<Vec<u8>>()
    };
    a == b || plain(a) == plain(b)
}

/// Merge the edits of the running system at `system` onto the clean primary checkout. A file
/// whose content is already a version some upstream branch has is no edit of this system's.
fn bring_from_system(
    dir: &Path,
    system: &Path,
    policy: &PushPolicy,
    write: bool,
    say: &mut dyn FnMut(String),
) -> Result<(), String> {
    if !changes(dir)?.is_empty() {
        return Err("the checkout has changes of its own; send them first".into());
    }
    let listed = names(&git(
        dir,
        &[
            &["ls-tree", "-r", "-z", "--name-only", "HEAD", "--"][..],
            &refs(&policy.system_trees),
        ]
        .concat(),
        None,
    )?);
    let mut edited = Vec::new();
    for path in listed {
        let (here, there) = (dir.join(&path), system.join(&path));
        if excluded(&path, &policy.system_exclude)
            || path.contains('\n')
            || ![&here, &there]
                .iter()
                .all(|p| p.symlink_metadata().is_ok_and(|m| m.is_file()))
        {
            continue;
        }
        if let (Ok(ours), Ok(theirs)) = (fs::read(&here), fs::read(&there)) {
            if !same_text(&ours, &theirs) {
                edited.push((path, theirs));
            }
        }
    }
    let paths: String = edited
        .iter()
        .map(|(p, _)| format!("{}\n", system.join(p).display()))
        .collect();
    let ids = git(
        dir,
        &["hash-object", "--no-filters", "--stdin-paths"],
        Some(paths.as_bytes()),
    )?;
    let known = line(git(dir, &["cat-file", "--batch-check"], Some(&ids))?);
    let held = PathBuf::from(line(git(dir, &["rev-parse", "--absolute-git-dir"], None)?))
        .join("mios-sync-merge");
    let merged: Result<(), String> = (|| {
        for ((path, theirs), state) in edited.iter().zip(known.lines()) {
            if !state.ends_with(" missing") {
                continue;
            }
            let at = format!("HEAD:{path}");
            let from = ["-c", "safe.directory=*", "show", at.as_str()];
            let Ok(base) = git(system, &from, None) else {
                say(format!("left out, its original is unknown: {path}"));
                continue;
            };
            fs::create_dir_all(&held).map_err(|e| format!("{}: {e}", held.display()))?;
            let (b, t) = (held.join("base"), held.join("system"));
            for (file, bytes) in [(&b, &base), (&t, theirs)] {
                fs::write(file, bytes).map_err(|e| format!("{}: {e}", file.display()))?;
            }
            let ours = dir.join(path);
            let args = [
                "merge-file",
                "-p",
                &ours.to_string_lossy(),
                &b.to_string_lossy(),
                &t.to_string_lossy(),
            ];
            match git(dir, &args, None) {
                Err(_) => say(format!("left out, it conflicts with {at}: {path}")),
                Ok(text) if fs::read(&ours).is_ok_and(|now| now == text) => {}
                Ok(text) => {
                    say(format!("edited on the system: {path}"));
                    if write {
                        fs::write(&ours, text).map_err(|e| format!("{path}: {e}"))?;
                    }
                }
            }
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&held);
    merged
}

/// Send each checkout's changes (one, with `req.repo`); Err names the checkouts that failed.
pub fn push(plan: &Plan, req: &Request, say: &mut dyn FnMut(String)) -> Result<(), String> {
    let chosen: Vec<&Repo> = match (req.repo, req.from_system) {
        (Some(name), false) => plan.repos.iter().filter(|r| r.name == name).collect(),
        (_, true) => plan
            .repos
            .iter()
            .filter(|r| r.name == plan.primary)
            .collect(),
        (None, false) => plan.repos.iter().collect(),
    };
    if chosen.is_empty() {
        return Err(format!(
            "{} is not in [workspace].repos",
            req.repo.unwrap_or(&plan.primary)
        ));
    }
    let mut failed = Vec::new();
    for repo in chosen {
        let mut tell = |m: String| say(format!("{}: {m}", repo.name));
        if !repo.path.join(".git").exists() {
            tell(format!("no checkout at {}", repo.path.display()));
            continue;
        }
        let done: Result<(), String> = (|| {
            if req.from_system {
                let system = plan
                    .push
                    .system_roots
                    .iter()
                    .find(|r| r.join("usr/share/mios/mios.toml").is_file())
                    .ok_or("no MiOS system root here")?;
                bring_from_system(&repo.path, system, &plan.push, !req.dry_run, &mut tell)?;
            }
            push_repo(plan, repo, req, &mut tell)
        })();
        if let Err(e) = done {
            failed.push(format!("{}: {e}", repo.name));
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{GitPolicy, OverlayPlan};

    fn g(dir: &Path, args: &[&str]) -> String {
        line(git(dir, args, None).unwrap())
    }

    /// (plan, the seed checkout the tests commit upstream with) over a bare origin.
    fn fixture(t: &Path) -> (Plan, PathBuf) {
        let (origin, seed, ws) = (t.join("origin.git"), t.join("seed"), t.join("ws"));
        let at = |p: &Path| p.to_string_lossy().into_owned();
        g(t, &["init", "-q", "--bare", "-b", "main", &at(&origin)]);
        g(t, &["init", "-q", "-b", "main", &at(&seed)]);
        for (path, text) in [
            ("usr/a.txt", "one\ntwo\nthree\nfour\nfive\n"),
            ("etc/b.conf", "x\n"),
            ("usr/lib/systemd/u.service", "Port=${PORT}\n"),
        ] {
            fs::create_dir_all(seed.join(path).parent().unwrap()).unwrap();
            fs::write(seed.join(path), text).unwrap();
        }
        commit(&seed, "first");
        g(&seed, &["push", "-q", &at(&origin), "main"]);
        g(t, &["clone", "-q", &at(&origin), &at(&ws.join("MiOS"))]);
        let policy = |dir: &Path| {
            g(dir, &["config", "user.name", "t"]);
            g(dir, &["config", "user.email", "t@localhost"]);
            g(dir, &["config", "commit.gpgsign", "false"]);
        };
        policy(&ws.join("MiOS"));
        let plan = Plan {
            root: ws.clone(),
            primary: "MiOS".into(),
            code_workspace: ws.join("mios.code-workspace"),
            repos: vec![Repo {
                name: "MiOS".into(),
                label: "MiOS".into(),
                url_ref: String::new(),
                url: at(&origin),
                path: ws.join("MiOS"),
            }],
            git: GitPolicy {
                user_name: "t".into(),
                user_email: "t@localhost".into(),
                sign_commits: false,
                signing_format: "ssh".into(),
                signing_key: String::new(),
            },
            overlay: OverlayPlan {
                repo: "MiOS".into(),
                repo_path: ws.join("MiOS"),
                trees: vec![],
                state: PathBuf::new(),
                scratch_size: String::new(),
                watch_debounce_ms: 1,
                exclude: vec![],
                opaque: vec![],
            },
            push: PushPolicy {
                branch_prefix: "mios-".into(),
                system_trees: vec!["usr".into()],
                system_exclude: vec!["usr/lib/systemd".into()],
                exclude: vec![".env".into(), "etc/mios/secrets.env".into()],
                system_roots: vec![t.join("system")],
            },
        };
        (plan, seed)
    }

    fn commit(dir: &Path, message: &str) {
        g(dir, &["add", "-A"]);
        let id = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@localhost",
            "-c",
            "commit.gpgsign=false",
        ];
        g(dir, &[&id[..], &["commit", "-q", "-m", message]].concat());
    }

    fn ask(message: &str) -> Request<'_> {
        Request {
            message,
            repo: None,
            from_system: false,
            dry_run: false,
            ready: false,
        }
    }

    fn send(plan: &Plan, req: &Request) -> (Result<(), String>, String) {
        let mut said = Vec::new();
        let r = push(plan, req, &mut |m| said.push(m));
        (r, said.join("\n"))
    }

    #[test]
    fn a_message_names_its_branch() {
        assert_eq!(slug("Fix the Dock's sign-in!"), "fix-the-dock-s-sign-in");
        assert_eq!(slug("  ../../main "), "main");
        assert_eq!(slug("?!"), "");
        assert!(slug(&"word ".repeat(40)).len() <= 48);
    }

    #[test]
    fn changes_go_to_a_branch_and_never_to_main() {
        let t = tempfile::tempdir().unwrap();
        let (plan, _) = fixture(t.path());
        let (dir, origin) = (&plan.repos[0].path, t.path().join("origin.git"));
        let main = g(&origin, &["rev-parse", "main"]);
        assert!(send(&plan, &ask("")).1.contains("no changes"));
        fs::write(dir.join("usr/a.txt"), "one\nTWO\nthree\nfour\nfive\n").unwrap();
        fs::write(dir.join("new file"), "n\n").unwrap();
        fs::write(dir.join(".env"), "A=1\n").unwrap();
        let mut dry = ask("Fix it");
        dry.dry_run = true;
        let (r, said) = send(&plan, &dry);
        assert!(
            r.is_ok() && said.contains("to send: new file") && said.contains("stays here: .env")
        );
        assert_eq!(
            g(dir, &["branch", "--show-current"]),
            "main",
            "a dry run changes nothing"
        );
        assert!(send(&plan, &ask(""))
            .0
            .unwrap_err()
            .contains("say what changed"));
        send(&plan, &ask("Fix it")).0.unwrap();
        assert_eq!(g(&origin, &["rev-parse", "main"]), main, "main never moves");
        let files = g(
            &origin,
            &["show", "--format=%s", "--name-only", "mios-fix-it"],
        );
        assert_eq!(files, "Fix it\n\nnew file\nusr/a.txt");
        // Still on that branch: the next change joins it.
        fs::write(dir.join("new file"), "m\n").unwrap();
        send(&plan, &ask("Again")).0.unwrap();
        assert_eq!(
            g(&origin, &["rev-list", "--count", "main..mios-fix-it"]),
            "2"
        );
    }

    #[test]
    fn a_credential_or_an_excluded_commit_stops_it() {
        let t = tempfile::tempdir().unwrap();
        let (plan, _) = fixture(t.path());
        let (dir, origin) = (&plan.repos[0].path, t.path().join("origin.git"));
        let token = format!("ghp_{}", "a".repeat(36));
        for path in ["usr/a.txt", "fresh"] {
            fs::write(dir.join(path), format!("t {token}\n")).unwrap();
            assert!(
                send(&plan, &ask("x")).0.unwrap_err().contains("credential"),
                "{path}"
            );
            assert_eq!(g(dir, &["branch", "--show-current"]), "main");
            g(dir, &["checkout", "-q", "--", "usr"]);
            let _ = fs::remove_file(dir.join("fresh"));
        }
        // Committed and then removed is still published by a push.
        fs::write(dir.join("fresh"), format!("t {token}\n")).unwrap();
        commit(dir, "oops");
        fs::write(dir.join("fresh"), "clean\n").unwrap();
        assert!(send(&plan, &ask("x")).0.unwrap_err().contains("credential"));
        g(dir, &["reset", "-q", "--hard", "origin/main"]);
        fs::write(dir.join(".env"), "A=1\n").unwrap();
        commit(dir, "env");
        assert!(send(&plan, &ask("x")).0.unwrap_err().contains("never sent"));
        assert_eq!(g(&origin, &["branch", "--format=%(refname:short)"]), "main");
    }

    #[test]
    fn the_systems_own_edits_are_merged_onto_newer_source() {
        let t = tempfile::tempdir().unwrap();
        let (plan, seed) = fixture(t.path());
        let dir = &plan.repos[0].path;
        let (system, origin) = (t.path().join("system"), t.path().join("origin.git"));
        fs::create_dir_all(seed.join("usr/share/mios")).unwrap();
        fs::write(seed.join("usr/share/mios/mios.toml"), "a = 1\n").unwrap();
        fs::write(seed.join("usr/old.txt"), "old\n").unwrap();
        commit(&seed, "second");
        let from = seed.to_string_lossy().into_owned();
        g(t.path(), &["clone", "-q", &from, &system.to_string_lossy()]);
        fs::write(seed.join("usr/a.txt"), "one\ntwo\nthree\nfour\nFIVE\n").unwrap();
        fs::write(seed.join("usr/old.txt"), "newer\n").unwrap();
        commit(&seed, "third");
        g(&seed, &["push", "-q", &origin.to_string_lossy(), "main"]);
        g(dir, &["pull", "-q", "--ff-only"]);
        fs::write(system.join("usr/a.txt"), "ONE\ntwo\nthree\nfour\nfive\n").unwrap();
        fs::write(system.join("usr/share/mios/mios.toml"), "a = 1\r\n").unwrap();
        fs::write(system.join("etc/b.conf"), "this host\n").unwrap();
        fs::write(system.join("usr/lib/systemd/u.service"), "Port=1\n").unwrap();
        let mut req = ask("Hotfix");
        req.from_system = true;
        let (r, said) = send(&plan, &req);
        r.unwrap();
        assert_eq!(said.matches("edited on the system").count(), 1, "{said}");
        assert_eq!(
            g(&origin, &["show", "mios-hotfix:usr/a.txt"]),
            "ONE\ntwo\nthree\nfour\nFIVE",
            "the system's edit and the newer source are both there"
        );
        assert_eq!(
            g(&origin, &["show", "mios-hotfix:usr/old.txt"]),
            "newer",
            "an older file is no edit"
        );
        assert_eq!(
            g(&origin, &["show", "mios-hotfix:etc/b.conf"]),
            "x",
            "/etc is the host's own"
        );
    }
}
