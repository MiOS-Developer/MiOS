// AI-hint: Desktop helper panes: allocate, retire, verify and drive witnessed worker panes.
// AI-related: usr/libexec/mios/mios-mcp-server
use super::{
    common::*,
    desk::{workspace_call, WORKSPACE_OBSERVER_COMMAND},
    names::PANE_TAGS,
};
use crate::{arr, obj};
use mios_runtime::support::Json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions, Permissions, TryLockError},
    io::{ErrorKind, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{mpsc, Mutex},
    time::{Duration, Instant},
};

/// Everything that identifies a new helper pane; cleanup acts only while all of it still holds.
const IDENTITY: &str = "#{session_id}|#{window_id}|#{pane_id}|#{pane_pid}|#{pane_tty}|#{@mios-mcp-owner}|#{@mcp_slot}|#{@mcp_owner}|#{@mcp_pane}";

/// One helper pane this session owns.
#[derive(Clone, Debug)]
pub struct Slot {
    pub pane: String,
    pub pid: String,
    pub start: Option<u64>,
    pub tty: String,
    pub upstream: i64,
    pub dynamic: bool,
    pub workspace_ui: Json,
}
/// The desktop side of a bridge: its bound pane (`ui`), owner id, helper environment and slots.
pub struct Desktop {
    pub ui: Json,
    pub owner_id: String,
    pub config: Json,
    pub env: Vec<(String, String)>,
    pub slots: Mutex<BTreeMap<i64, Slot>>,
}
/// Where a new helper pane goes.
struct Place {
    slot: i64,
    physical: i64,
    desktop: bool,
    /// The workspace gave one of its waiting cells.
    reserved: bool,
    ui: Json,
}
/// A new pane once its whole identity was read back.
struct Witness {
    identity: String,
    pid: String,
    start: u64,
}

fn moved<T>() -> Res<T> {
    fail("worker moved outside its managed workspace")
}
fn is_window(text: &str) -> bool {
    matches(r"@[0-9]+", text)
}
fn is_session(text: &str) -> bool {
    matches(r"\$[0-9]+", text)
}
fn digits(text: &str) -> bool {
    matches(r"[0-9]+", text)
}
fn helper_start(pid: &str) -> Res<u64> {
    own_proc_start(pid.parse().map_err(|_| "desktop helper process exited")?).map_err(|error| {
        match error {
            Fail::Other(text) if text.starts_with("process ") => {
                Fail::Other(format!("desktop helper {text}"))
            }
            other => other,
        }
    })
}
/// Workspace ordinals are not tmux-mcp's recyclable per-transport slots.
fn next_workspace_slot(rows: &str, head: &str, reserve_first: bool) -> i64 {
    let mut used: BTreeSet<i64> = reserve_first.then_some(1).into_iter().collect();
    for row in rows.lines() {
        let mut parts = row.splitn(3, '|').skip(1);
        if let (Some(owner), Some(slot)) = (parts.next(), parts.next()) {
            if owner == head && digits(slot) && slot.len() <= 10 {
                used.extend(slot.parse::<i64>());
            }
        }
    }
    (1..).find(|n| !used.contains(n)).unwrap_or(1)
}
/// The title of a workspace cell without a worker, when it is short plain text.
fn empty_cell_label() -> Res<Option<String>> {
    let config = config()?;
    let label = need(&config, "mcp.tmux.workspace")?.s("empty_spawn_cell_label");
    let plain = !label.is_empty()
        && label.chars().count() <= 72
        && !label
            .chars()
            .any(|c| c < ' ' || c == '\u{7f}' || "#{}".contains(c));
    Ok(plain.then(|| label.to_owned()))
}
fn result(text: String, data: Option<Json>) -> Json {
    let mut wire = obj! { "content" => arr![obj! { "type" => "text", "text" => text }] };
    if let Some(data) = data {
        wire.put("structuredContent", data);
    }
    wire.put("isError", false);
    wire
}
fn json_result(data: Json) -> Json {
    result(data.dumps(false, true), Some(data))
}
/// `path.read_text(errors="replace")`, or "" for a file the command never wrote.
fn read_text(path: &Path) -> Res<String> {
    match fs::read(path) {
        Ok(bytes) => Ok(text(&bytes).replace("\r\n", "\n").replace('\r', "\n")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error.into()),
    }
}

impl Desktop {
    fn tmux(&self, args: &[&str]) -> Res<String> {
        tmux(self.ui.s("socket"), args)
    }
    fn show(&self, pane: &str, format: &str) -> Res<String> {
        self.tmux(&["display-message", "-p", "-t", pane, format])
    }
    fn mark(&self, pane: &str, option: &str, value: &str) -> Res<()> {
        self.tmux(&["set-option", "-p", "-t", pane, option, value])
            .map(drop)
    }
    fn held(&self, slot: i64) -> Option<Slot> {
        lock(&self.slots).get(&slot).cloned()
    }

    /// One allocation at a time in this desktop window, across processes; released on drop.
    fn window_lock(&self) -> Res<File> {
        let window = self.ui.s("window").get(1..).unwrap_or_default();
        let path = Path::new(self.ui.s("socket")).with_file_name(format!("mios-mcp-{window}.lock"));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        if file.metadata()?.uid() != uid() {
            return fail("desktop allocation lock has a different owner");
        }
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) if Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(Fail::Timeout("desktop pane allocation is busy".into()))
                }
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
    }

    /// Python's _visible_allocate; the upstream slot number.
    /// Never adopts a user's pane.
    pub fn allocate(&self, slot: i64) -> Res<i64> {
        let _lock = self.window_lock()?;
        let held = self.held(slot);
        if let Some(held) = &held {
            let seen = self.show(&held.pane, "#{@mios-mcp-owner}|#{pane_pid}|#{pane_tty}")?;
            let seen: Vec<&str> = seen.split('|').collect();
            if seen.len() != 3 || seen[0] != self.owner_id {
                return fail("desktop helper pane ownership changed");
            }
            if seen[1] != held.pid {
                return fail("desktop helper pane process witness changed");
            }
            if !held.tty.is_empty() && seen[2] != held.tty {
                return fail("desktop helper pane tty witness changed");
            }
            if held.start.is_some() && Some(helper_start(seen[1])?) != held.start {
                return fail("desktop helper pane process generation changed");
            }
        }
        let rows = self.tmux(&["list-panes", "-a", "-F", "#{pane_id}|#{@mcp_slot}"])?;
        let occupied: BTreeSet<&str> = rows
            .lines()
            .filter_map(|row| row.split_once('|'))
            .filter(|(pane, _)| held.as_ref().is_none_or(|held| held.pane != *pane))
            .map(|(_, slot)| slot)
            .collect();
        let free = |n: &i64| !occupied.contains(n.to_string().as_str());
        let budget = match self.config.int("max_slots") {
            None | Some(0) => 64,
            Some(slots) => slots.max(1),
        };
        let physical = held
            .as_ref()
            .map(|held| held.upstream)
            .filter(free)
            .or_else(|| (1..=budget).find(free))
            .ok_or("desktop window has no free tmux-mcp helper slots")?;
        if let Some(held) = held {
            // Upstream excludes its own head pane when a nested agent starts.
            // Restore this parent's witness only when this parent addresses it.
            for (key, value) in [
                ("@mcp_pane", held.pane.as_str()),
                ("@mcp_owner", "agent"),
                ("@mcp_slot", &physical.to_string()),
            ] {
                self.mark(&held.pane, key, value)?;
            }
            if let Some(held) = lock(&self.slots).get_mut(&slot) {
                held.upstream = physical;
            }
            return Ok(physical);
        }
        let (created, place) = self.open_pane(slot, physical)?;
        let mut witness = None;
        match self.settle(&created, &place, &mut witness) {
            Ok(held) => {
                lock(&self.slots).insert(slot, held);
                Ok(physical)
            }
            Err(error) => {
                let _ = self.abandon(&created, &place, witness);
                Err(error)
            }
        }
    }

    fn open_pane(&self, slot: i64, physical: i64) -> Res<(String, Place)> {
        let shell_env: Vec<String> = self
            .env
            .iter()
            .filter(|(key, _)| key != "TMUX_TMPDIR")
            .map(|(key, value)| sh_quote(&format!("{key}={value}")))
            .collect();
        let command = format!(
            "exec env -i {} TMUXOS_HELPER=1 TMUX=\"$TMUX\" TMUX_PANE=\"$TMUX_PANE\" /bin/bash --noprofile --rcfile /usr/share/mios/tmux/mios-bashrc",
            shell_env.join(" ")
        );
        let (ui, head) = (&self.ui, self.ui.s("pane"));
        let mode = self.show(
            head,
            "#{@mios-desktop-enabled}|#{@mios-desktop-workarea-pane}",
        )?;
        // A desktop worker is a real on-demand shell: the desktop canvas, top TUI
        // and chat/metrics roles are never split for reservations.
        let desktop = mode.starts_with("1|") && mode.matches('|').count() == 1;
        let mut place = Place {
            slot,
            physical,
            desktop,
            reserved: false,
            ui: ui.clone(),
        };
        if !desktop {
            let member = self.show(head, "#{@mios-workspace-head}|#{@mios-workspace-worker}")?;
            if let Some(parent) = member.split('|').find(|part| is_pane(part)) {
                let owner = self.show(
                    parent,
                    "#{session_name}|#{window_id}|#{pane_id}|#{@mios-workspace-head}",
                )?;
                let owner: Vec<&str> = owner.split('|').collect();
                if owner.len() != 4 || owner[2..] != [parent, parent] || !is_window(owner[1]) {
                    return fail("MiOS worker parent is not a witnessed workspace head");
                }
                place.ui = ui
                    .clone()
                    .with(&obj! { "pane" => parent, "session" => owner[0], "window" => owner[1] });
            }
            let claim = obj! { "slot" => slot, "owner" => self.owner_id, "command" => command };
            let claimed = workspace_call("claim", Some(&place.ui), claim)?;
            if !claimed.s("pane").is_empty() {
                place.reserved = true;
                return Ok((claimed.s("pane").to_owned(), place));
            }
        }
        // tmux knows no directory for a pane in the moment that its foreground program ends.
        let mut directory = self.show(head, "#{pane_current_path}")?;
        for _ in 0..20 {
            if !directory.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            directory = self.show(head, "#{pane_current_path}")?;
        }
        if !directory.starts_with('/') || !Path::new(&directory).is_dir() {
            return fail("desktop head working directory is unavailable");
        }
        let directory = directory.replace('#', "##");
        let tail = [
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            head,
            "-c",
            &directory,
            &command,
        ];
        let created = if desktop {
            let config = config()?;
            let policy = need(&config, "keybindings.tmux.desktop")?;
            let size = |key| {
                let cells = policy.int(key).filter(|size| (2..=4096).contains(size));
                cells
                    .map(|cells| cells.to_string())
                    .ok_or("desktop worker launch policy is invalid")
            };
            let (columns, rows) = (size("min_columns")?, size("min_rows")?);
            self.tmux(&[&["new-pane", "-d", "-x", &columns, "-y", &rows], &tail[..]].concat())?
        } else {
            self.tmux(&[&["split-window", "-d", "-v"], &tail[..]].concat())?
        };
        Ok((created, place))
    }

    /// Name the new pane, prove it is the one just made, and fit it into its window.
    fn settle(&self, created: &str, place: &Place, witness: &mut Option<Witness>) -> Res<Slot> {
        let (ui, head) = (&self.ui, self.ui.s("pane"));
        let physical = place.physical.to_string();
        for (key, value) in [
            ("@mcp_pane", created),
            ("@mcp_owner", "agent"),
            ("@mcp_slot", &physical),
            ("@mios-mcp-owner", &self.owner_id),
        ] {
            self.mark(created, key, value)?;
        }
        let identity = self.show(created, IDENTITY)?;
        let fields: Vec<&str> = identity.split('|').collect();
        let mut in_window = fields.get(1) == Some(&ui.s("window"));
        if !in_window && place.reserved {
            let parent = self.show(head, "#{@mios-workspace-head}")?;
            if is_pane(&parent) {
                in_window = self.show(
                    created,
                    "#{session_name}|#{@mios-workspace-storage-for}|#{@mios-workspace-worker}",
                )? == format!("mios-workspace-{}|{parent}|{parent}", &parent[1..]);
            }
        }
        if fields.len() != 9
            || !is_session(fields[0])
            || !in_window
            || fields[2] != created
            || !digits(fields[3])
            || !matches(r"/dev/pts/[0-9]+", fields[4])
            || fields[5..] != [self.owner_id.as_str(), &physical, "agent", created]
        {
            return fail("new desktop helper identity changed");
        }
        let start = helper_start(fields[3])?;
        *witness = Some(Witness {
            identity: identity.clone(),
            pid: fields[3].into(),
            start,
        });
        let title = format!("MiOS worker {}", place.slot);
        self.tmux(&["select-pane", "-t", created, "-T", &title])?;
        let mut parent = String::new();
        if place.desktop {
            workspace_call(
                "desktop-place",
                Some(ui),
                obj! {
                    "pane" => created, "owner" => self.owner_id, "slot" => place.physical,
                    "expected_pid" => fields[3].parse::<i64>().ok(), "expected_start" => start,
                },
            )?;
        } else {
            parent = self.show(head, "#{@mios-workspace-head}")?;
            if !is_pane(&parent) {
                parent = self.show(head, "#{@mios-workspace-worker}")?;
            }
        }
        if is_pane(&parent) {
            self.mark(created, "@mios-workspace-worker", &parent)?;
            if !place.reserved {
                let config = config()?;
                let policy = need(&config, "mcp.tmux.workspace")?;
                let rows = self.tmux(&[
                    "list-panes",
                    "-a",
                    "-F",
                    "#{pane_id}|#{@mios-workspace-worker}|#{@mios-workspace-slot}",
                ])?;
                let slot = next_workspace_slot(&rows, &parent, policy.is_true("empty_spawn_cell"));
                self.mark(created, "@mios-workspace-slot", &slot.to_string())?;
                self.mark(created, "@mios-workspace-dynamic", "1")?;
            }
            self.resize(&place.ui, &parent)?;
        } else if !self
            .tmux(&[
                "list-panes",
                "-t",
                ui.s("window"),
                "-F",
                "#{pane_floating_flag}",
            ])?
            .split_whitespace()
            .any(|flag| flag == "1")
        {
            // Floating panes are not part of a tiled layout; a preset would merge them.
            self.tmux(&["select-layout", "-t", ui.s("window"), "tiled"])?;
        }
        Ok(Slot {
            pane: created.into(),
            pid: self.show(created, "#{pane_pid}")?,
            start: Some(start),
            tty: fields[4].into(),
            upstream: place.physical,
            dynamic: !place.reserved,
            workspace_ui: place.ui.clone(),
        })
    }

    fn resize(&self, ui: &Json, head: &str) -> Res<Json> {
        workspace_call(
            "resize",
            Some(&ui.clone().with(&obj! { "pane" => head })),
            obj! { "observer_command" => WORKSPACE_OBSERVER_COMMAND },
        )
    }

    /// Undo a failed allocation, only while the new pane is still exactly the one made.
    fn abandon(&self, created: &str, place: &Place, witness: Option<Witness>) -> Res<()> {
        if place.reserved {
            workspace_call(
                "release",
                Some(&self.ui),
                obj! { "slot" => place.slot, "owner" => self.owner_id, "pane" => created },
            )?;
            for option in PANE_TAGS {
                self.tmux(&["set-option", "-pqu", "-t", created, option])?;
            }
            if let Some(label) = empty_cell_label()? {
                self.tmux(&["select-pane", "-t", created, "-T", &label])?;
            }
        } else if let Some(seen) = witness {
            if self.show(created, IDENTITY)? == seen.identity
                && helper_start(&seen.pid)? == seen.start
            {
                // if-shell evaluates the witness in the same server command queue as
                // kill-pane. A changed owner, window or PTY leaves even an orphaned pane intact.
                let guard = format!("#{{==:{IDENTITY},{}}}", seen.identity);
                let kill = format!("kill-pane -t {created}");
                self.tmux(&["if-shell", "-F", "-t", created, &guard, &kill])?;
            }
        }
        Ok(())
    }

    /// None retires every slot. Pending timed retirements of these slots are the caller's to cancel.
    pub fn retire(&self, slot: Option<i64>) -> Res<()> {
        let socket = self.ui.s("socket");
        let slots = slot.map_or_else(
            || lock(&self.slots).keys().copied().collect(),
            |slot| vec![slot],
        );
        let mut resized = BTreeSet::new();
        for slot in slots {
            let Some(held) = self.held(slot) else {
                continue;
            };
            // Retire by witnessed pane ID, not a global upstream slot shared by peers.
            let seen = tmux_try(
                socket,
                &[
                    "display-message",
                    "-p",
                    "-t",
                    &held.pane,
                    "#{@mios-mcp-owner}|#{@mios-workspace-worker}|#{@mios-workspace-dynamic}|#{pane_pid}|#{pane_dead}",
                ],
            )?;
            let line = text(&seen.stdout);
            let mut parts = line.trim_end_matches('\n').split('|');
            let mut part = || parts.next().unwrap_or_default();
            let (owner, head, dynamic, pid, dead) = (part(), part(), part(), part(), part());
            if seen.code == 0
                && owner == self.owner_id
                && (pid == held.pid || (dead == "1" && pid.is_empty()))
            {
                for option in PANE_TAGS.iter().chain(&[
                    "@mios-workspace-task-id",
                    "@mios-workspace-task-tag",
                    "@mios-workspace-task-title",
                ]) {
                    tmux_try(socket, &["set-option", "-pqu", "-t", &held.pane, option])?;
                }
                let released = if held.dynamic || dynamic == "1" {
                    Json::Null
                } else {
                    workspace_call(
                        "release",
                        Some(&held.workspace_ui),
                        obj! { "slot" => slot, "owner" => self.owner_id, "pane" => held.pane },
                    )?
                };
                if !released.get("managed").is_some_and(Json::truthy) {
                    self.tmux(&["kill-pane", "-t", &held.pane])?;
                } else if let Some(label) = empty_cell_label()? {
                    tmux_try(socket, &["select-pane", "-t", &held.pane, "-T", &label])?;
                }
                if is_pane(head) {
                    resized.insert(head.to_owned());
                }
            }
            lock(&self.slots).remove(&slot);
        }
        for head in resized {
            let _ = self.resize(&self.ui, &head);
        }
        Ok(())
    }

    /// Python's _verify_parked_overflow_pane witness dict.
    /// Refuses unless socket, workspace head, storage session, pane, owner, membership, slot,
    /// process, PTY and process generation all hold and no foreign pane shares the window.
    pub fn verify_parked(&self, slot: i64) -> Res<Json> {
        let Some(held) = self.held(slot) else {
            return moved();
        };
        let (socket, worker) = (self.ui.s("socket"), held.pane.as_str());
        let bound = self.show(
            self.ui.s("pane"),
            "#{socket_path}|#{@mios-workspace-head}|#{@mios-workspace-worker}|#{@mios-workspace-window}",
        )?;
        let [at, own, parent, main] = bound.split('|').collect::<Vec<_>>()[..] else {
            return moved();
        };
        let head = if is_pane(own) { own } else { parent };
        if at != socket || !is_pane(head) || !is_window(main) {
            return moved();
        }
        let format = "#{pane_id}|#{@mios-workspace-head}|#{@mios-workspace-window}";
        if self.show(head, format)? != format!("{head}|{head}|{main}") {
            return moved();
        }
        let info = self.show(
            worker,
            "#{socket_path}|#{session_id}|#{session_name}|#{@mios-workspace-storage-for}|#{window_id}|#{pane_id}|#{pane_pid}|#{pane_tty}|#{pane_dead}|#{@mios-mcp-owner}|#{@mios-workspace-worker}|#{@mcp_slot}|#{@mcp_owner}|#{@mcp_pane}",
        )?;
        let [at, session_id, session, storage_for, window, pane, pid, tty, dead, owner, member, upstream, kind, named] =
            info.split('|').collect::<Vec<_>>()[..]
        else {
            return moved();
        };
        if at != socket
            || !is_session(session_id)
            || session != format!("mios-workspace-{}", &head[1..])
            || storage_for != head
            || !is_window(window)
            || pane != worker
            || dead != "0"
            || pid != held.pid
            || (!held.tty.is_empty() && tty != held.tty)
            || owner != self.owner_id
            || member != head
            || upstream != held.upstream.to_string()
            || kind != "agent"
            || named != worker
            || (held.start.is_some() && helper_start(pid).ok() != held.start)
        {
            return moved();
        }
        let rows = self.tmux(&[
            "list-panes",
            "-t",
            window,
            "-F",
            "#{pane_id}|#{@mios-workspace-worker}|#{@mios-workspace-anchor-for}",
        ])?;
        let ours = |row: &str| {
            let parts: Vec<&str> = row.split('|').collect();
            parts.len() == 3 && parts[1..].contains(&head)
        };
        if rows.is_empty() || !rows.lines().all(ours) {
            return moved();
        }
        Ok(obj! {
            "pane" => worker, "window" => window, "session" => session,
            "head" => head, "pid" => pid, "slot" => slot,
        })
    }

    /// One tmux command; its output, or its stderr (else WHAT) as the error.
    fn act(&self, args: &[&str], what: &str) -> Res<String> {
        let done = tmux_try(self.ui.s("socket"), args)?;
        if done.code == 0 {
            return Ok(text(&done.stdout).trim_end_matches('\n').to_owned());
        }
        let detail = text(&done.stderr);
        fail(match detail.trim() {
            "" => what,
            detail => detail,
        })
    }

    /// Python's _call_parked_overflow; a CallToolResult.
    pub fn call_parked(
        &self,
        upstream: &str,
        slot: i64,
        args: &Json,
        witness: &Json,
        limit: Option<Duration>,
    ) -> Res<Json> {
        let worker = witness.s("pane");
        if !is_pane(worker) {
            // An empty target would be whatever pane is active on the server.
            return moved();
        }
        let given = |key: &str| args.get(key).filter(|value| value.truthy());
        let word = |key: &str| {
            given(key).map_or_else(String::new, |value| {
                value
                    .as_str()
                    .map_or_else(|| value.dumps(false, false), str::to_owned)
            })
        };
        match upstream {
            "open-pane" => Ok(json_result(obj! {
                "slot" => slot, "created" => false, "isolated" => false,
                "paneId" => worker, "parked" => true,
            })),
            "capture-pane" => {
                let lines = match given("lines") {
                    None => 50,
                    Some(Json::Str(text)) => text
                        .trim()
                        .parse()
                        .map_err(|_| "lines must be an integer")?,
                    Some(Json::Bool(_)) => 1,
                    Some(value) => value.number().ok_or("lines must be an integer")? as i64,
                };
                let from = format!("-{}", lines.max(1));
                let mut cmd = vec!["capture-pane", "-p", "-t", worker, "-S", &from];
                if given("colors").is_some() {
                    cmd.insert(1, "-e");
                }
                let shown = self.act(&cmd, "capture-pane failed on parked overflow pane")?;
                Ok(result(shown, None))
            }
            "send-keys" => {
                let keys = word("keys");
                let mut cmd = vec!["send-keys", "-t", worker];
                if args.get("literal").is_none_or(Json::truthy) {
                    cmd.push("-l");
                }
                cmd.push(&keys);
                self.act(&cmd, "send-keys failed on parked overflow pane")?;
                if given("enter").is_some() {
                    self.act(
                        &["send-keys", "-t", worker, "Enter"],
                        "send-keys Enter failed",
                    )?;
                }
                Ok(json_result(obj! { "slot" => slot, "created" => false }))
            }
            "pane-state" => {
                let state = self.act(
                    &["display-message", "-p", "-t", worker, "#{pane_current_command}|#{pane_pid}|#{pane_dead}|#{pane_width}|#{pane_height}"],
                    "pane-state failed on parked overflow pane",
                )?;
                let parts: Vec<&str> = state.split('|').collect();
                let whole = |at: usize| parts.get(at).and_then(|n| n.parse::<u32>().ok());
                Ok(json_result(obj! {
                    "slot" => slot, "paneId" => worker, "parked" => true, "command" => parts[0],
                    "pid" => whole(1), "isAlive" => parts.get(2) == Some(&"0"),
                    "width" => whole(3), "height" => whole(4),
                }))
            }
            "execute-command" => {
                let seconds = match given("timeoutSeconds").or(self.config.get("timeout_s")) {
                    Some(Json::Str(text)) => text.trim().parse().ok(),
                    Some(Json::Bool(_)) => Some(1.0),
                    value => value.and_then(Json::number),
                }
                .ok_or("timeoutSeconds must be a number")?;
                // Less than nothing has passed already; more than a Duration holds never does.
                let allowed =
                    Duration::try_from_secs_f64(seconds.max(0.0)).unwrap_or(Duration::MAX);
                let allowed = limit.map_or(allowed, |limit| allowed.min(limit));
                self.execute(slot, worker, &word("command"), allowed)
            }
            _ => fail(format!(
                "unsupported parked overflow tmux operation: {upstream}"
            )),
        }
    }

    fn execute(&self, slot: i64, worker: &str, command: &str, allowed: Duration) -> Res<Json> {
        let socket = self.ui.s("socket");
        let channel = format!("mios-ovf-{}", token_hex(8)?);
        let prefix = format!("{channel}-");
        let private = |root: PathBuf| {
            tempfile::Builder::new()
                .prefix(&prefix)
                .permissions(Permissions::from_mode(0o700))
                .tempdir_in(root)
        };
        let directory = private(env("TMPDIR").unwrap_or_else(|| "/tmp".into()).into())
            .or_else(|_| private("/tmp".into()))?;
        let path = |name: &str| directory.path().join(name);
        let (out, code, script) = (path("out"), path("rc"), path("cmd.sh"));
        let quoted = |path: &Path| sh_quote(&path.to_string_lossy());
        fs::write(
            &script,
            format!(
                "(\n{command}\n) >{} 2>&1\nprintf '%s' \"$?\" >{}\ntmux -S {} wait-for -S {channel}\n",
                quoted(&out),
                quoted(&code),
                sh_quote(socket),
            ),
        )?;
        fs::set_permissions(&script, Permissions::from_mode(0o700))?;
        let begun = Instant::now();
        let line = format!("bash {}", quoted(&script));
        self.act(
            &["send-keys", "-t", worker, "-l", &line],
            "execute-command dispatch failed",
        )?;
        self.act(
            &["send-keys", "-t", worker, "Enter"],
            "execute-command Enter failed",
        )?;
        let timed_out = !wait_for(socket, &channel, allowed)?;
        let output = read_text(&out)?;
        let code = read_text(&code)?;
        let exit = code.trim().parse::<i64>().ok().filter(|_| !timed_out);
        Ok(json_result(obj! {
            "slot" => slot,
            "created" => false,
            "output" => output.trim_end_matches('\n'),
            "exitCode" => exit.unwrap_or(-1),
            "timedOut" => timed_out,
            "duration_s" => (begun.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
        }))
    }
}

/// Wait until CHANNEL is signalled, sleeping until then; false when the time ran out.
fn wait_for(socket: &str, channel: &str, allowed: Duration) -> Res<bool> {
    let mut child = Command::new("tmux")
        .args(["-u", "-S", socket, "wait-for", channel])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let (done, ended) = mpsc::channel();
    if let Some(mut pipe) = child.stdout.take() {
        // The pipe closes when the client exits, killed or signalled.
        std::thread::spawn(move || {
            let _ = pipe.read_to_end(&mut Vec::new());
            let _ = done.send(());
        });
    }
    let signalled = ended.recv_timeout(allowed).is_ok();
    if !signalled {
        let _ = child.kill();
    }
    child.wait()?;
    Ok(signalled)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A private tmux server with a head in `mios` and a worker parked in its storage session.
    struct Rig {
        directory: tempfile::TempDir,
        desktop: Desktop,
    }
    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = self.desktop.tmux(&["kill-server"]);
        }
    }
    impl Rig {
        fn tmux(&self, line: &str) -> String {
            let args: Vec<_> = line.split(' ').collect();
            self.desktop.tmux(&args).unwrap()
        }
    }
    fn rig() -> Rig {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("s").display().to_string();
        let shell = "exec env -i PATH=/usr/bin:/bin PS1=ready /bin/bash --noprofile --norc";
        let new = |name: &str, format: &str| {
            let start = "-f /dev/null new-session -d -x 120 -y 40 -P";
            let mut args: Vec<_> = start.split(' ').collect();
            args.extend(["-s", name, "-F", format, shell]);
            tmux(&socket, &args).unwrap()
        };
        let head = new("mios", "#{window_id} #{pane_id}");
        let (window, head) = head.split_once(' ').unwrap();
        let storage = format!("mios-workspace-{}", &head[1..]);
        let worker = new(&storage, "#{pane_id} #{pane_pid} #{pane_tty}");
        let [worker, pid, tty] = worker.split(' ').collect::<Vec<_>>()[..] else {
            panic!("{worker}")
        };
        let held = Slot {
            pane: worker.into(),
            pid: pid.into(),
            start: Some(helper_start(pid).unwrap()),
            tty: tty.into(),
            upstream: 5,
            dynamic: true,
            workspace_ui: Json::Null,
        };
        let desktop = Desktop {
            ui: obj! { "socket" => socket, "pane" => head, "window" => window, "session" => "mios" },
            owner_id: "own".into(),
            config: obj! { "max_slots" => 8, "timeout_s" => 20 },
            env: vec![],
            slots: Mutex::new(BTreeMap::from([(3, held)])),
        };
        let rig = Rig { directory, desktop };
        rig.tmux(&format!(
            "set-option -t {storage} @mios-workspace-storage-for {head}"
        ));
        for (pane, key, value) in [
            (head, "@mios-workspace-window", window),
            (head, "@mios-workspace-head", head),
            (worker, "@mios-mcp-owner", "own"),
            (worker, "@mios-workspace-worker", head),
            (worker, "@mcp_slot", "5"),
            (worker, "@mcp_owner", "agent"),
            (worker, "@mcp_pane", worker),
        ] {
            rig.desktop.mark(pane, key, value).unwrap();
        }
        rig
    }

    #[test]
    fn workspace_ordinals_fill_the_first_gap() {
        let rows = "%1|%0|1\n%2|%0|3\n%3|%9|2\n%4|%0|x\n%5|%0|12345678901\nbare";
        let full: Vec<_> = (1..151).map(|n| format!("%{}|%0|{n}", n + 200)).collect();
        for (rows, reserved, slot) in [
            (rows, false, 2),
            ("", true, 2),
            ("", false, 1),
            ("%9|%0|1\n%10|%2|2", true, 2),
            (&full.join("\n"), true, 151),
        ] {
            let found = next_workspace_slot(rows, "%0", reserved);
            assert_eq!(found, slot, "{rows:?} {reserved}");
        }
    }

    #[test]
    fn a_worker_is_driven_reused_and_retired_only_with_its_marks() {
        let rig = rig();
        let desktop = &rig.desktop;
        let held = desktop.held(3).unwrap();
        let worker = &held.pane;
        let mark = |key: &str, value: &str| desktop.mark(worker, key, value).unwrap();
        let restore = || lock(&desktop.slots).insert(3, held.clone());

        let witness = desktop.verify_parked(3).unwrap();
        assert_eq!(witness.s("pane"), worker);
        for (args, limit, output, code, timed_out) in [
            (
                obj! { "command" => "printf 'a\\r\\nb\\n\\n'; echo é >&2; exit 7" },
                None,
                "a\nb\n\né",
                7,
                false,
            ),
            (
                obj! { "command" => "echo part; sleep 1", "timeoutSeconds" => 0.4 },
                None,
                "part",
                -1,
                true,
            ),
            // A wait longer than the clock can hold still waits, up to the caller's limit.
            (
                obj! { "command" => "sleep 0.3; echo end", "timeoutSeconds" => 1e30 },
                Some(Duration::from_secs(20)),
                "end",
                0,
                false,
            ),
            (
                obj! { "command" => "echo five", "timeoutSeconds" => " 5 " },
                None,
                "five",
                0,
                false,
            ),
        ] {
            let done = desktop.call_parked("execute-command", 3, &args, &witness, limit);
            let done = done.unwrap();
            let data = done.get("structuredContent").unwrap();
            assert_eq!(
                (
                    data.s("output"),
                    data.int("exitCode"),
                    data.is_true("timedOut")
                ),
                (output, Some(code), timed_out),
                "{args:?}"
            );
            let text = done.list("content")[0].s("text");
            assert_eq!(text, data.dumps(false, true), "{args:?}");
        }
        let call = |name: &str, args: Json| desktop.call_parked(name, 3, &args, &witness, None);
        let state = call("pane-state", obj! {}).unwrap();
        let state = state.get("structuredContent").unwrap();
        assert!(state.is_true("isAlive") && state.int("width") == Some(120));
        for (name, args, expected) in [
            (
                "capture-pane",
                obj! { "lines" => arr![1] },
                Err("lines must be an integer"),
            ),
            (
                "send-keys",
                obj! { "keys" => "Not-A-Flag", "enter" => false },
                Ok(
                    r#"{"content": [{"type": "text", "text": "{\"slot\": 3, \"created\": false}"}], "structuredContent": {"slot": 3, "created": false}, "isError": false}"#,
                ),
            ),
            (
                "run-in-repl",
                obj! {},
                Err("unsupported parked overflow tmux operation: run-in-repl"),
            ),
        ] {
            let answer = call(name, args).map(|done| done.dumps(false, true));
            let answer = answer.map_err(|error| error.to_string());
            assert_eq!(
                answer.as_deref().map_err(String::as_str),
                expected,
                "{name}"
            );
        }
        let unproven = desktop.call_parked("send-keys", 3, &obj! { "keys" => "x" }, &obj! {}, None);
        assert!(unproven.is_err());

        // Any changed mark refuses the worker.
        let refused = |changed: &str| {
            let error = desktop.verify_parked(3).unwrap_err().to_string();
            let expected = "worker moved outside its managed workspace";
            assert_eq!(error, expected, "{changed}");
        };
        mark("@mios-mcp-owner", "other");
        refused("owner");
        mark("@mios-mcp-owner", "own");
        let extra = rig.tmux(&format!(
            "split-window -d -P -F #{{pane_id}} -t {worker} sleep 60"
        ));
        refused("second pane");
        rig.tmux(&format!("kill-pane -t {extra}"));
        desktop.verify_parked(3).unwrap();
        lock(&desktop.slots).get_mut(&3).unwrap().start = Some(1);
        refused("start time");
        restore();
        let head = desktop.ui.s("pane");
        let storage = format!("mios-workspace-{}", &head[1..]);
        let store = format!("set-option -t {storage} @mios-workspace-storage-for");
        rig.tmux(&format!("{store} %999"));
        refused("storage session");
        rig.tmux(&format!("{store} {head}"));
        // A second pane keeps the storage session alive while the worker is away.
        let keeper = format!("new-window -d -P -F #{{pane_id}} -t {storage}: sleep 60");
        let keeper = rig.tmux(&keeper);
        rig.tmux("new-session -d -s foreign sleep 60");
        rig.tmux(&format!("break-pane -d -s {worker} -t =foreign:"));
        refused("foreign session");
        rig.tmux(&format!("break-pane -d -s {worker} -t ={storage}:"));
        rig.tmux(&format!("kill-pane -t {keeper}"));
        desktop.verify_parked(3).unwrap();

        assert_eq!(desktop.allocate(3).unwrap(), 5);
        let lock_file = rig
            .directory
            .path()
            .join(format!("mios-mcp-{}.lock", &desktop.ui.s("window")[1..]));
        assert_eq!(fs::metadata(&lock_file).unwrap().mode() & 0o777, 0o600);
        // Another head took the number meanwhile, so this one moves to a free one.
        desktop
            .mark(desktop.ui.s("pane"), "@mcp_slot", "5")
            .unwrap();
        assert_eq!(desktop.allocate(3).unwrap(), 1);
        assert_eq!(desktop.held(3).unwrap().upstream, 1);
        assert_eq!(desktop.show(worker, "#{@mcp_slot}").unwrap(), "1");

        lock(&desktop.slots).get_mut(&3).unwrap().tty = "/dev/pts/none".into();
        assert_eq!(
            desktop.allocate(3).unwrap_err().to_string(),
            "desktop helper pane tty witness changed"
        );
        fs::remove_file(&lock_file).unwrap();
        std::os::unix::fs::symlink("elsewhere", &lock_file).unwrap();
        assert!(desktop.allocate(3).is_err());
        assert!(!rig.directory.path().join("elsewhere").exists());
        fs::remove_file(&lock_file).unwrap();

        // Retiring forgets a foreign pane and kills an owned one.
        restore();
        let alive = || rig.tmux("list-panes -a -F #{pane_id}").contains(worker);
        // Without a workspace head there is no layout to refit.
        mark("@mios-workspace-worker", "");
        mark("@mios-mcp-owner", "other");
        desktop.retire(None).unwrap();
        assert!(alive() && desktop.held(3).is_none());

        mark("@mios-mcp-owner", "own");
        restore();
        desktop.retire(Some(3)).unwrap();
        assert!(!alive() && desktop.held(3).is_none());
    }
}
