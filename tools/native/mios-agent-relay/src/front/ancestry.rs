// AI-hint: Find the native head this stdio server runs under from its own process ancestry, when the client passed on no tmux variables.
// AI-related: tools/native/mios-agent-relay/src/front/desk.rs, tools/native/mios-agent-relay/src/front/headctx.rs
use super::{common::*, desk, ledger};
use crate::obj;
use mios_runtime::support::Json;
use std::{
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

static ALLOWED: AtomicBool = AtomicBool::new(false);
/// Terminal-only, worker, catalog and HTTP servers keep their narrower contract.
pub fn allow(plain: bool) {
    ALLOWED.store(plain, Ordering::Relaxed);
}

/// (pid, (parent pid, start time)), from this process upwards.
type Chain = [(i64, (i64, u64))];
/// The head's own process: pid, its identity, worktree and revision.
type Actor = (i64, (i64, u64), String, String);

const FIELDS: &str = "#{pane_id}|#{pane_pid}|#{@mios-workspace-head}|#{@mios-agent-role}|#{pid}|#{pane_dead}|#{@mios-agent-kind}";

/// What the search looks at.
struct World<'a> {
    own: i64,
    sockets: Vec<PathBuf>,
    identity: &'a dyn Fn(i64) -> Res<(i64, u64)>,
    tmux: &'a dyn Fn(&str, &[&str]) -> Res<String>,
    actor: &'a dyn Fn(&str, &Chain) -> Res<Actor>,
    bind: &'a dyn Fn(&str, &str) -> Res<Option<Json>>,
    launch: &'a dyn Fn(&Json) -> Res<Json>,
}

/// The binding of the one managed, visible head pane this process descends from (the keys of
/// `human_tmux_context`). A given pane, a private helper, a worker, a detached process or two matching
/// panes prove nothing.
pub fn head_context() -> Option<Json> {
    const GIVEN: [&str; 6] = [
        "TMUX",
        "TMUX_PANE",
        "MIOS_TMUX_UI_SOCKET",
        "MIOS_TMUX_UI_PANE",
        "TMUXOS_HELPER",
        "MIOS_WORKER_LAUNCH_ID",
    ];
    let role = std::env::var_os("MIOS_AGENT_ROLE").unwrap_or_default();
    if !ALLOWED.load(Ordering::Relaxed)
        || GIVEN.iter().any(|name| std::env::var_os(name).is_some())
        || !(role.is_empty() || role == "head")
    {
        return None;
    }
    let config = config().ok()?;
    let name = config.at("keybindings.socket_name")?.as_str()?;
    if !matches("[A-Za-z0-9_-]+", name) {
        return None;
    }
    let uid = uid();
    let world = World {
        own: std::process::id().into(),
        sockets: vec![
            format!("/run/user/{uid}/tmux-{uid}/{name}").into(),
            format!("/run/mios-tmux/{name}").into(),
            format!("/tmp/tmux-{uid}/{name}").into(),
        ],
        identity: &ledger::process_identity,
        tmux: &tmux,
        actor: &|kind, between| {
            let folder = std::env::current_dir()?;
            actor(
                &agent_cli_config()?,
                kind,
                between,
                &folder,
                Path::new("/proc"),
            )
        },
        bind: &|socket, pane| desk::human_tmux_context(Some(socket), Some(pane)),
        launch: &|ui| desk::workspace_call("launch-context", Some(ui), obj! {}),
    };
    find(&world).ok().flatten()
}

/// A socket only its owner, this account, can reach, at a path without links.
fn private_socket(path: &Path) -> bool {
    let uid = uid();
    let parent = path
        .parent()
        .and_then(|parent| parent.symlink_metadata().ok());
    !path.ancestors().any(Path::is_symlink)
        && path
            .symlink_metadata()
            .is_ok_and(|node| node.file_type().is_socket() && node.uid() == uid)
        && parent.is_some_and(|parent| parent.uid() == uid && parent.mode() & 0o077 == 0)
}

fn find(world: &World) -> Res<Option<Json>> {
    let mut chain: Vec<(i64, (i64, u64))> = Vec::new();
    let mut current = world.own;
    while current > 1 && chain.len() < 128 && chain.iter().all(|row| row.0 != current) {
        let Ok(identity) = (world.identity)(current) else {
            break;
        };
        chain.push((current, identity));
        current = identity.0;
    }
    if chain.len() < 3 {
        return Ok(None);
    }
    let place = |pid: &str| {
        let pid: i64 = pid.parse().ok()?;
        chain.iter().position(|row| row.0 == pid)
    };
    let mut found = Vec::new();
    for path in world.sockets.iter().filter(|path| private_socket(path)) {
        let socket = path.to_string_lossy().into_owned();
        let Ok(rows) = (world.tmux)(&socket, &["list-panes", "-a", "-F", FIELDS]) else {
            continue;
        };
        for line in rows.lines() {
            let fields: Vec<&str> = line.split('|').collect();
            let [pane, process, head, "head", server, "0", kind] = fields[..] else {
                continue;
            };
            if !is_pane(pane) || head != pane || !matches("[a-z][a-z0-9-]*", kind) {
                continue;
            }
            if let (Some(at), Some(above)) = (place(process), place(server)) {
                if 0 < at && at < above {
                    let row = [pane, server, kind, line].map(str::to_owned);
                    found.push((socket.clone(), at, row));
                }
            }
        }
    }
    let [(socket, at, [pane, server, kind, line])] = &found[..] else {
        return Ok(None);
    };
    let between = &chain[1..*at];
    let actor = (world.actor)(kind, between)?;
    let Some(ui) = (world.bind)(socket, pane)? else {
        return Ok(None);
    };
    if ui.s("pane") != pane || ui.s("tmux").rsplit(',').nth(1) != Some(server) {
        return Ok(None);
    }
    let launch = (world.launch)(&ui)?;
    let is = |key: &str| launch.get(key).is_some_and(Json::truthy);
    if !is("managed")
        || !is("visible")
        || !is("generation")
        || launch.s("head") != pane
        || launch.s("window") != ui.s("window")
    {
        return Ok(None);
    }
    // A reused pid, a moved parent, another pane or a new head must not keep what was seen before.
    let same_chain = || {
        chain
            .iter()
            .all(|(pid, seen)| (world.identity)(*pid).is_ok_and(|now| now == *seen))
    };
    let shown = ["display-message", "-p", "-t", pane, FIELDS];
    if !same_chain() || (world.tmux)(socket, &shown)?.trim() != line {
        return Ok(None);
    }
    let fresh = (world.launch)(&ui)?;
    let same = ["managed", "head", "window", "visible", "generation"]
        .iter()
        .all(|key| fresh.get(key) == launch.get(key));
    if !same || !same_chain() || (world.actor)(kind, between)? != actor {
        return Ok(None);
    }
    Ok(Some(ui))
}

/// The one process of BETWEEN, the chain below the pane's own, that is the catalogued native program KIND in
/// this process's own worktree, FOLDER.
fn actor(cfg: &Json, kind: &str, between: &Chain, folder: &Path, proc: &Path) -> Res<Actor> {
    let row = cfg.list("tools").iter().find(|row| row.s("name") == kind);
    let native = |row: &&Json| row.s("kind") == "native" && row.s("runtime_backend") != "cloud";
    if row.filter(native).is_none() {
        return fail("the head is not a native agent CLI");
    }
    let prefix = need(cfg, "linux_prefix")?.as_str().unwrap_or_default();
    let program = fs::canonicalize(Path::new(prefix).join("native").join(kind))?;
    // Exactly this worktree, not any directory below the pane's.
    let (revision, _) = ledger::worktree_identity(&folder.to_string_lossy())?;
    let is = |pid: i64, name: &str, want: &Path| {
        fs::read_link(proc.join(pid.to_string()).join(name)).is_ok_and(|path| path == want)
    };
    let mut rows = between
        .iter()
        .filter(|(pid, _)| is(*pid, "exe", &program) && is(*pid, "cwd", folder));
    match (rows.next(), rows.next()) {
        (Some((pid, identity)), None) => Ok((
            *pid,
            *identity,
            folder.to_string_lossy().into_owned(),
            revision,
        )),
        _ => fail("no single head process in this worktree"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arr;
    use std::{cell::Cell, os::unix::fs::symlink, os::unix::net::UnixListener};

    const ROW: &str = "%8|400|%8|head|200|0|grok";
    const CHAIN: [(i64, (i64, u64)); 6] = [
        (600, (500, 6000)),
        (500, (400, 5000)),
        (400, (300, 4000)),
        (300, (200, 3000)),
        (200, (100, 2000)),
        (100, (1, 1000)),
    ];

    /// One line per case: what differs from a head found, as `name=value`; only `ok` cases find it.
    const CASES: &str = "ok
ok|rows=junk\n%8|400|%8|head|200|0|grok
ok|sockets=2
chain=1|# ends at a detached process
chain=2|# ends at another account's process
rows=%8|400|%8|worker|200|0|grok
rows=%8|400|%8|head|200|1|grok
rows=%8|400|%9|head|200|0|grok
rows=8|400|8|head|200|0|grok
rows=%8|400|%8|head|200|0|Grok
rows=%8|600|%8|head|200|0|grok
rows=%8|200|%8|head|400|0|grok
rows=%8|700|%8|head|200|0|grok
rows=%8|400|%8|head|200|0|grok\n%8|400|%8|head|200|0|grok
rows=
actor=1
actor=2
bind=pane
bind=server
bind=none
changed=400
changed=200
current=%8|400|%8|worker|200|0|grok
first=visible
first=managed
first=generation
first=head
first=window
second=generation
second=visible
open=1
open=2";

    #[test]
    fn only_one_unchanged_managed_head_above_this_process_counts() {
        let held = tempfile::tempdir().unwrap();
        let mode = |path: &Path, mode| {
            fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap();
        };
        let base = held.path().canonicalize().unwrap();
        let path = base.join("private/mios-human");
        fs::create_dir(base.join("private")).unwrap();
        mode(&base.join("private"), 0o700);
        let _listening = UnixListener::bind(&path).unwrap();
        symlink(base.join("private"), base.join("alias")).unwrap();
        let socket = path.to_str().unwrap();
        let ui = obj! { "socket" => socket, "pane" => "%8", "window" => "@10", "session" => "mios", "tmux" => format!("{socket},200,0") };
        let gen = obj! { "managed" => true, "head" => "%8", "window" => "@10", "visible" => true, "generation" => "gen-1" };
        for case in CASES.lines() {
            let want = case.starts_with("ok");
            let rest = case.trim_start_matches("ok").trim_start_matches('|');
            let (key, value) = rest.split_once('=').unwrap_or_default();
            let set = |name: &str| (key == name).then_some(value);
            let short: usize = set("chain").map_or(0, |n| n[..1].parse().unwrap());
            let (looked, launched, acted) = (Cell::new(0), Cell::new(0), Cell::new(0));
            let identity = |pid: i64| {
                looked.set(looked.get() + 1);
                let (_, (mut parent, mut start)) = *CHAIN
                    .iter()
                    .take(if short == 2 { 2 } else { 6 })
                    .find(|row| row.0 == pid)
                    .ok_or("process_owner_changed")?;
                if short == 1 && pid == 500 {
                    parent = 1;
                }
                let changed = set("changed").is_some_and(|n| n == pid.to_string());
                // The search itself reads the six processes once.
                if changed && looked.get() > 6 {
                    start += 1;
                }
                Ok((parent, start))
            };
            let tmux = |at: &str, args: &[&str]| {
                assert_eq!((at, args.last()), (socket, Some(&FIELDS)), "{case}");
                Ok(match args[0] {
                    "list-panes" => set("rows").unwrap_or(ROW).replace("\\n", "\n"),
                    _ => set("current").unwrap_or(ROW).to_owned(),
                })
            };
            let acting = |kind: &str, between: &Chain| {
                assert_eq!((kind, between), ("grok", &CHAIN[1..2]), "{case}");
                acted.set(acted.get() + 1);
                match set("actor") {
                    Some("1") => fail("none"),
                    Some(_) => Ok((500 + acted.get(), CHAIN[1].1, "tree".into(), "rev".into())),
                    None => Ok((500, CHAIN[1].1, "tree".into(), "rev".into())),
                }
            };
            let bind = |_: &str, _: &str| {
                Ok(match set("bind") {
                    Some("pane") => Some(ui.clone().with(&obj! { "pane" => "%9" })),
                    Some("server") => Some(
                        ui.clone()
                            .with(&obj! { "tmux" => format!("{socket},201,0") }),
                    ),
                    Some(_) => None,
                    None => Some(ui.clone()),
                })
            };
            let launch = |_: &Json| {
                launched.set(launched.get() + 1);
                let mut row = gen.clone();
                match (set("first"), set("second"), launched.get()) {
                    (Some(name @ ("head" | "window")), _, 1) => row.put(name, "%9"),
                    (Some(name), _, 1) => row.put(name, false),
                    (_, Some("generation"), 2) => row.put("generation", "gen-2"),
                    (_, Some(name), 2) => row.put(name, false),
                    _ => {}
                }
                Ok(row)
            };
            let sockets = match set("open") {
                Some("1") => vec![base.join("alias/mios-human")],
                Some(_) => {
                    mode(&base.join("private"), 0o750);
                    vec![path.clone()]
                }
                None => vec![base.join("gone"), path.clone()],
            };
            let world = World {
                own: 600,
                sockets,
                identity: &identity,
                tmux: &tmux,
                actor: &acting,
                bind: &bind,
                launch: &launch,
            };
            let found = find(&world).ok().flatten();
            assert_eq!(found.is_some(), want, "{case}");
            assert!(found.is_none_or(|found| found == ui), "{case}");
        }
        // The rest of the test binary never allowed the search, so nothing is looked at.
        assert_eq!(head_context(), None);
        the_actor_runs_the_catalogued_program_in_the_same_worktree(&base);
    }

    fn the_actor_runs_the_catalogued_program_in_the_same_worktree(base: &Path) {
        let run = "cd \"$1\" && mkdir -p tree/sub prefix/native proc/500 proc/450 && : > prefix/native/grok-2 \
            && ln -s grok-2 prefix/native/grok && git init -q tree \
            && git -C tree -c user.name=t -c user.email=t@t commit -q --allow-empty -m t";
        let base_text = base.to_str().unwrap();
        output(
            &["sh", "-c", run, "sh", base_text],
            std::time::Duration::from_secs(20),
        )
        .unwrap();
        let (tree, program) = (base.join("tree"), base.join("prefix/native/grok-2"));
        let cfg = |kind: &str, backend: &str| {
            obj! { "linux_prefix" => base.join("prefix").display().to_string(),
            "tools" => arr![obj! { "name" => "grok", "kind" => kind, "runtime_backend" => backend }] }
        };
        let native = cfg("native", "");
        let between = [CHAIN[1], (450, (400, 4500))];
        let proc = base.join("proc");
        let put = |pid: &str, exe: &Path, cwd: &Path| {
            for (name, to) in [("exe", exe), ("cwd", cwd)] {
                let link = proc.join(pid).join(name);
                let _ = fs::remove_file(&link);
                symlink(to, link).unwrap();
            }
        };
        let look =
            |cfg: &Json, kind: &str, folder: &Path| actor(cfg, kind, &between, folder, &proc);
        put("500", &program, &tree);
        put("450", Path::new("/bin/sh"), &tree);
        let found = look(&native, "grok", &tree).unwrap();
        assert_eq!((found.0, found.1), CHAIN[1]);
        assert_eq!(
            (found.2.as_str(), found.3.len()),
            (tree.to_str().unwrap(), 40)
        );
        assert!(look(&native, "codex", &tree).is_err(), "not catalogued");
        assert!(look(&cfg("npm", ""), "grok", &tree).is_err());
        assert!(look(&cfg("native", "cloud"), "grok", &tree).is_err());
        assert!(look(&native, "grok", &tree.join("sub")).is_err());
        put("500", &program, &tree.join("sub"));
        assert!(look(&native, "grok", &tree).is_err(), "another folder");
        put("500", &program, &tree);
        put("450", &program, &tree);
        assert!(look(&native, "grok", &tree).is_err(), "two heads");
    }
}
