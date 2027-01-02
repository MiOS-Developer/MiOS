// AI-hint: Find the native head or worker pane this stdio server runs under from its own process ancestry, when the client passed on no tmux variables.
// AI-related: tools/native/mios-agent-relay/src/front/desk.rs, tools/native/mios-agent-relay/src/front/headctx.rs
use super::{catalog, common::*, desk, headctx, ledger};
use crate::obj;
use mios_runtime::support::Json;
use std::{
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

static ALLOWED: AtomicBool = AtomicBool::new(false);
static HTTP: AtomicBool = AtomicBool::new(false);
/// Terminal-only, worker, catalog and HTTP servers keep their narrower contract.
pub fn allow(plain: bool, http: bool) {
    ALLOWED.store(plain && !http, Ordering::Relaxed);
    HTTP.store(http, Ordering::Relaxed);
}

/// (pid, (parent pid, start time)), from this process upwards.
type Chain = [(i64, (i64, u64))];
/// The head's own process: pid, its identity, worktree and revision.
type Actor = (i64, (i64, u64), String, String);

/// What the client hands on when it runs in a pane it knows of.
const GIVEN: [&str; 5] = [
    "TMUX",
    "TMUX_PANE",
    "MIOS_TMUX_UI_SOCKET",
    "MIOS_TMUX_UI_PANE",
    "TMUXOS_HELPER",
];
const WORKER_FIELDS: &str = "#{pane_id}|#{pane_pid}|#{pid}|#{pane_dead}|#{@mios-workspace-head}|#{@mios-worker-launch-id}|#{@mios-workspace-worker}|#{@mios-mcp-owner}|#{@mios-workspace-slot}|#{@mios-agent-role}";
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
    let role = std::env::var_os("MIOS_AGENT_ROLE").unwrap_or_default();
    if !ALLOWED.load(Ordering::Relaxed)
        || GIVEN
            .iter()
            .chain(&["MIOS_WORKER_LAUNCH_ID"])
            .any(|name| std::env::var_os(name).is_some())
        || !(role.is_empty() || role == "head")
    {
        return None;
    }
    let world = World {
        own: std::process::id().into(),
        sockets: sockets()?,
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

/// Where the desktop's tmux server listens.
fn sockets() -> Option<Vec<PathBuf>> {
    let config = config().ok()?;
    let name = config.at("terminal.desktop.namespace")?.as_str()?;
    if !matches("[A-Za-z0-9_-]+", name) {
        return None;
    }
    let uid = uid();
    Some(vec![
        format!("/run/user/{uid}/tmux-{uid}/{name}").into(),
        format!("/run/mios-tmux/{name}").into(),
        format!("/tmp/tmux-{uid}/{name}").into(),
    ])
}

/// The binding of the one live worker pane this process descends from: a launched worker's, or a slot of a nested
/// workflow. The caller still proves the receipt or the slot.
pub fn worker_context() -> Option<Json> {
    let marker = std::env::var_os("MIOS_WORKER_LAUNCH_ID").unwrap_or_default();
    let marker = marker.to_str().filter(|id| id.is_empty() || is_hex(id))?;
    let role = std::env::var_os("MIOS_AGENT_ROLE").unwrap_or_default();
    if HTTP.load(Ordering::Relaxed)
        || !(ALLOWED.load(Ordering::Relaxed) || catalog::has_scope("workspace_worker"))
        || GIVEN.iter().any(|name| std::env::var_os(name).is_some())
        || !(role.is_empty() || role == "worker")
    {
        return None;
    }
    let world = World {
        own: std::process::id().into(),
        sockets: sockets()?,
        identity: &ledger::process_identity,
        tmux: &tmux,
        actor: &|_, _| fail("a worker is proved by its receipt"),
        bind: &|socket, pane| desk::human_tmux_context(Some(socket), Some(pane)),
        launch: &|_| fail("a worker is proved by its receipt"),
    };
    let (ui, launch) = find_worker(&world, marker).ok().flatten()?;
    headctx::own_worktree().ok()?;
    if !launch.is_empty() {
        let row = headctx::ledger(None).ok()?.get(&launch).ok()??;
        let inside =
            |folder: PathBuf| Some(folder.starts_with(fs::canonicalize(row.s("worktree")).ok()?));
        if !inside(std::env::current_dir().ok()?)? {
            return None;
        }
        ledger::worktree_identity(row.s("worktree")).ok()?;
    }
    Some(ui)
}
/// (its binding, its launch ID or "")
fn find_worker(world: &World, marker: &str) -> Res<Option<(Json, String)>> {
    let chain = chain(world);
    if chain.len() < 3 {
        return Ok(None);
    }
    let mut found = Vec::new();
    for path in world.sockets.iter().filter(|path| private_socket(path)) {
        let socket = path.to_string_lossy().into_owned();
        let Ok(rows) = (world.tmux)(&socket, &["list-panes", "-a", "-F", WORKER_FIELDS]) else {
            continue;
        };
        for line in rows.lines() {
            let fields: Vec<&str> = line.split('|').collect();
            let [pane, process, server, "0", head, launch, worker_of, owner, slot, role] =
                fields[..]
            else {
                continue;
            };
            let launched = is_hex(launch) && owner == launch;
            let nested = launch.is_empty()
                && role == "worker"
                && matches("[0-9]+", slot)
                && !owner.is_empty();
            if is_pane(pane)
                && head != pane
                && is_pane(worker_of)
                && (launched || nested)
                && (marker.is_empty() || marker == launch)
                && below(&chain, process, server).is_some()
            {
                found.push((
                    socket.clone(),
                    [pane, server, launch, line].map(str::to_owned),
                ));
            }
        }
    }
    let [(socket, [pane, server, launch, line])] = &found[..] else {
        return Ok(None);
    };
    let Some(ui) = (world.bind)(socket, pane)? else {
        return Ok(None);
    };
    let shown = ["display-message", "-p", "-t", pane, WORKER_FIELDS];
    let proved = ui.s("pane") == pane
        && ui.s("tmux").rsplit(',').nth(1) == Some(server)
        && same_chain(world, &chain)
        && (world.tmux)(socket, &shown)?.trim() == line
        && same_chain(world, &chain);
    Ok(proved.then(|| (ui, launch.clone())))
}

/// This process and those above it, as far as they are this account's.
fn chain(world: &World) -> Vec<(i64, (i64, u64))> {
    let mut chain: Vec<(i64, (i64, u64))> = Vec::new();
    let mut current = world.own;
    while current > 1 && chain.len() < 128 && chain.iter().all(|row| row.0 != current) {
        let Ok(identity) = (world.identity)(current) else {
            break;
        };
        chain.push((current, identity));
        current = identity.0;
    }
    chain
}
/// A reused pid or a moved parent must not keep what was seen before.
fn same_chain(world: &World, chain: &Chain) -> bool {
    chain
        .iter()
        .all(|(pid, seen)| (world.identity)(*pid).is_ok_and(|now| now == *seen))
}
/// Where PROCESS stands in CHAIN: above this process and below SERVER.
fn below(chain: &Chain, process: &str, server: &str) -> Option<usize> {
    let place = |pid: &str| {
        let pid: i64 = pid.parse().ok()?;
        chain.iter().position(|row| row.0 == pid)
    };
    let (at, above) = (place(process)?, place(server)?);
    (0 < at && at < above).then_some(at)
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
    let chain = chain(world);
    if chain.len() < 3 {
        return Ok(None);
    }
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
            if let Some(at) = below(&chain, process, server) {
                let row = [pane, server, kind, line].map(str::to_owned);
                found.push((socket.clone(), at, row));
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
    let shown = ["display-message", "-p", "-t", pane, FIELDS];
    if !same_chain(world, &chain) || (world.tmux)(socket, &shown)?.trim() != line {
        return Ok(None);
    }
    let fresh = (world.launch)(&ui)?;
    let same = ["managed", "head", "window", "visible", "generation"]
        .iter()
        .all(|key| fresh.get(key) == launch.get(key));
    if !same || !same_chain(world, &chain) || (world.actor)(kind, between)? != actor {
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
ok|rows=junk~%8|400|%8|head|200|0|grok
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
rows=%8|400|%8|head|200|0|grok~%8|400|%8|head|200|0|grok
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
                    "list-panes" => set("rows").unwrap_or(ROW).replace('~', "\n"),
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

    /// One line per case: what differs from a launched worker found, as `name=value`; only `ok` cases find it.
    #[test]
    fn only_one_unchanged_live_worker_pane_above_this_process_counts() {
        let held = tempfile::tempdir().unwrap();
        let base = held.path().canonicalize().unwrap();
        fs::set_permissions(&base, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        let path = base.join("s");
        let _listening = UnixListener::bind(&path).unwrap();
        let socket = path.to_str().unwrap();
        let id = "a".repeat(64);
        const PANE: &str = "%8|400|200|0|%1|ID|%1|ID|2|worker";
        const SLOT: &str = "%8|400|200|0|%1||%1|owner|2|worker";
        for case in [
            format!("ok|rows={PANE}"),
            format!("ok|rows={SLOT}"),
            format!("ok|rows=junk~{PANE}"),
            format!("ok|marker={id}"),
            format!("marker={}", "b".repeat(64)),
            format!("rows={PANE}~{SLOT}"),
            format!("rows={}", PANE.replace("|0|", "|1|")),
            format!("rows={}", PANE.replace("0|%1", "0|%8")),
            format!("rows={}", PANE.replace("|%1|ID|2", "||ID|2")),
            format!("rows={}", PANE.replace("ID|2", "other|2")),
            format!("rows={}", PANE.replace("400|200", "600|200")),
            format!("rows={}", PANE.replace("400|200", "200|400")),
            format!("rows={}", PANE.replace("400", "700")),
            format!("rows={}", SLOT.replace("worker", "head")),
            format!("rows={}", SLOT.replace("|2|", "||")),
            format!("rows={}", SLOT.replace("owner", "")),
            format!("current={SLOT}"),
            "bind=%9".into(),
            "changed=400".into(),
        ] {
            let want = case.starts_with("ok");
            let (key, value) = case.trim_start_matches("ok|").split_once('=').unwrap();
            let set = |name: &str, usual: &str| {
                if key == name { value } else { usual }
                    .replace("ID", &id)
                    .replace('~', "\n")
            };
            let looked = Cell::new(0);
            let identity = |pid: i64| {
                looked.set(looked.get() + 1);
                let (_, (parent, start)) = *CHAIN.iter().find(|row| row.0 == pid).ok_or("gone")?;
                let changed = looked.get() > 6 && set("changed", "") == pid.to_string();
                Ok((parent, start + u64::from(changed)))
            };
            let tmux = |_: &str, args: &[&str]| {
                let now = set("rows", PANE);
                Ok(match args[0] {
                    "list-panes" => now,
                    _ => set("current", now.lines().last().unwrap()),
                })
            };
            let bind = |_: &str, _: &str| {
                Ok(Some(
                    obj! { "pane" => set("bind", "%8"), "tmux" => format!("{socket},200,0") },
                ))
            };
            let world = World {
                own: 600,
                sockets: vec![path.clone()],
                identity: &identity,
                tmux: &tmux,
                actor: &|_, _| fail("not asked"),
                bind: &bind,
                launch: &|_| fail("not asked"),
            };
            let marker = set("marker", "");
            let found = find_worker(&world, &marker).ok().flatten();
            assert_eq!(found.is_some(), want, "{case}");
            let launched = !value.contains("owner");
            assert!(
                found.is_none_or(|found| found.1 == if launched { &*id } else { "" }),
                "{case}"
            );
        }
    }
}
