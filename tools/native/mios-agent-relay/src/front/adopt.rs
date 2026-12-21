// AI-hint: Stop one owned worker, and adopt external lanes as read-only viewer tiles.
// AI-related: usr/lib/mios/mios_worker_launch.py
//! An adopted lane is one something else started. Its record is an ordinary launch receipt in the
//! "viewing" state, which every `cli_started` consumer passes over. The lane is never signalled.
use super::{
    common::*,
    desk::{workspace_call, WORKSPACE_OBSERVER_COMMAND},
    fleet::fleet_lease,
    headctx::*,
    ledger::*,
    names::{ADOPT_FIELDS, LANE_VIEWER, VIEWER_SLOT_BUDGET},
};
use crate::{arr, obj};
use mios_runtime::support::Json;
use std::{
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{fs::MetadataExt, process::ExitStatusExt},
    },
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const RELEASE_SETTLE: Duration = Duration::from_secs(3);

fn pidfd_open(pid: i64) -> io::Result<File> {
    // SAFETY: the call takes two integers; a descriptor it returns is new and owned only here.
    unsafe {
        match libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) {
            fd if fd >= 0 => Ok(File::from_raw_fd(fd as i32)),
            _ => Err(io::Error::last_os_error()),
        }
    }
}
fn terminate(process: &File) -> io::Result<()> {
    let (fd, none) = (process.as_raw_fd(), std::ptr::null::<libc::siginfo_t>());
    // SAFETY: `process` keeps the descriptor open, and the kernel accepts a null siginfo.
    match unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd, libc::SIGTERM, none, 0) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}
/// Which of these processes have exited, once one has or `ms` passed (-1: no limit).
fn wait_exit(processes: &[&File], ms: i32) -> Vec<bool> {
    let watch = |process: &&File| libc::pollfd {
        fd: process.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let mut fds: Vec<_> = processes.iter().map(watch).collect();
    // SAFETY: `fds` is a valid array of that length for the whole call.
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
    fds.iter().map(|fd| fd.revents != 0).collect()
}

fn on(ui: &Json, args: &[&str]) -> Res<String> {
    tmux(ui.s("socket"), args)
}
fn ui(ctx: &Json) -> &Json {
    ctx.get("ui").unwrap_or(&Json::Null)
}
fn managed(ui: &Json) -> Res<bool> {
    let observer = obj! { "observer_command" => WORKSPACE_OBSERVER_COMMAND };
    let layout = workspace_call("resize", Some(ui), observer)?;
    Ok(layout.get("managed").is_some_and(Json::truthy))
}
fn is_head() -> bool {
    verified_workspace().as_deref() == Some("workspace_head")
}
fn visible(ctx: &Json) -> bool {
    ctx.get("visible").is_some_and(Json::truthy)
}

fn stop_pane_witness(row: &Json, ctx: &Json) -> Res<()> {
    let format = "#{pane_id}|#{session_name}|#{window_id}|#{pane_pid}|#{@mios-worker-launch-id}|#{@mios-workspace-worker}|#{@mios-mcp-owner}";
    let ask = ["display-message", "-p", "-t", row.s("pane"), format];
    let line = on(ui(ctx), &ask)?;
    let fields: Vec<&str> = line.split('|').collect();
    let boot = row.int("bootstrap_pid").unwrap_or(0).to_string();
    let launch = row.s("launch_id");
    if fields.len() != 7 || fields[3..] != [&boot, launch, ctx.s("head_pane"), launch] {
        return blocked("worker_binding_unverified");
    }
    let place = obj! { "session" => fields[1], "window" => fields[2] };
    if fields[0] != row.s("pane") || !worker_window_allowed(&place, row)? {
        return blocked("worker_wrong_workspace");
    }
    Ok(())
}

/// SIGTERM to process `pid`, still the `start`ed child of this receipt's bootstrap. The intent is
/// recorded before the signal, so an interrupted stop is never replayed. Holds the store lock.
fn signal_child(
    ledger: &Ledger,
    row: &mut Json,
    request_id: &str,
    (pid, boot, start): (i64, i64, i64),
    unverified: &str,
    recheck: impl FnOnce(&Json) -> Res<()>,
) -> Res<Json> {
    let boot_start = row.int("bootstrap_start");
    let verify = || {
        let (parent, born) = process_identity(pid)?;
        let same = (parent, born as i64) == (boot, start)
            && Some(process_identity(boot)?.1 as i64) == boot_start;
        same.then_some(())
            .ok_or_else(|| Fail::Blocked(unverified.into()))
    };
    let process = verify()
        .and_then(|()| Ok(pidfd_open(pid)?))
        .map_err(|error| match error {
            Fail::Blocked(_) => error,
            _ => Fail::Blocked("pidfd_open_failed".into()),
        })?;
    verify()?;
    recheck(row)?;
    let mut stop = obj! { "request_id" => request_id, "state" => "stop_outcome_unknown", "requested_ns" => now_ns() };
    row.put("stop", &stop);
    ledger.write(row)?;
    let state = match terminate(&process) {
        Ok(()) => "signal_requested",
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) => "target_exited_before_signal",
        Err(_) => "signal_failed",
    };
    stop.put("state", state);
    stop.put("resolved_ns", now_ns());
    row.put("stop", &stop);
    ledger.write(row)?;
    Ok(stop)
}
/// The recorded stop of this receipt, when this request already made it.
fn prior_stop(row: &Json, request_id: &str) -> Res<Option<Json>> {
    let Some(prior) = row.get("stop").filter(|stop| stop.truthy()) else {
        return Ok(None);
    };
    if prior.s("request_id") != request_id {
        return blocked("stop_already_recorded");
    }
    let mut receipt = obj! { "launch_id" => row.s("launch_id") }.with(prior);
    receipt.put("duplicate", true);
    Ok(Some(receipt))
}

pub fn stop_worker(ctx: &Json, args: &Json) -> Res<Json> {
    let keys = ["request_id", "launch_id", "generation", "head_token"];
    let shaped = args.rows().len() == keys.len()
        && keys
            .iter()
            .all(|key| args.get(key).and_then(Json::as_str).is_some());
    let [request_id, launch_id, generation, token] = keys.map(|key| args.s(key));
    if !shaped
        || !is_id(request_id)
        || !is_hex(launch_id)
        || !(32..=256).contains(&token.chars().count())
    {
        return blocked("invalid_worker_stop_arguments");
    }
    if !is_head() || !visible(ctx) {
        return blocked("not_workspace_head");
    }
    if ctx.s("generation") != generation {
        return blocked("stale_generation");
    }
    fleet_lease(ctx, token)?;
    let ledger = ledger(None)?;
    if ledger
        .get(launch_id)?
        .is_some_and(|row| row.is_true("adopted"))
    {
        return release_viewer(ctx, &ledger, launch_id, request_id);
    }
    ledger.locked(|| {
        stop_held(ctx, &ledger, launch_id, request_id, |row| {
            let fresh = head_context(false)?;
            if !visible(&fresh) || !matches_head(row, &fresh) {
                return blocked("stale_generation");
            }
            stop_pane_witness(row, &fresh)?;
            fleet_lease(&fresh, token).map(drop)
        })
    })
}
fn stop_held(
    ctx: &Json,
    ledger: &Ledger,
    launch_id: &str,
    request_id: &str,
    recheck: impl FnOnce(&Json) -> Res<()>,
) -> Res<Json> {
    let mut row = match ledger.get(launch_id)? {
        Some(row) if matches_head(&row, ctx) => row,
        _ => return blocked("receipt_not_in_workspace"),
    };
    if row.is_true("adopted") {
        return blocked("receipt_changed");
    }
    if let Some(done) = prior_stop(&row, request_id)? {
        return Ok(done);
    }
    let ids = ["cli_pid", "bootstrap_pid", "cli_start"].map(|key| row.int(key));
    let [Some(pid), Some(boot), Some(start)] = ids else {
        return blocked("worker_stop_identity_unverified");
    };
    if row.s("state") != "cli_started"
        || pid <= 1
        || boot <= 1
        || pid == boot
        || !is_pane(row.s("pane"))
    {
        return blocked("worker_stop_identity_unverified");
    }
    stop_pane_witness(&row, ctx)?;
    let target = (pid, boot, start);
    let unverified = "worker_stop_identity_unverified";
    let stop = signal_child(ledger, &mut row, request_id, target, unverified, recheck)?;
    Ok(obj! { "launch_id" => launch_id }.with(&stop))
}

fn lane_viewer(cfg: &Json) -> Res<String> {
    let named = cfg.at("mcp.tmux.workspace.lane_viewer");
    let value = named.map_or(Some(LANE_VIEWER), Json::as_str).unwrap_or("");
    let safe = value.starts_with('/')
        && !value.contains(['\n', '\0'])
        && executable(Path::new(value))
        && std::fs::metadata(value).is_ok_and(|info| info.mode() & 0o022 == 0);
    if !safe {
        return blocked("lane_viewer_not_installed");
    }
    Ok(value.into())
}

fn adopt_shape(args: &Json) -> Res<i64> {
    let shaped = args.rows().len() == ADOPT_FIELDS.len()
        && ADOPT_FIELDS
            .iter()
            .all(|key| args.get(key).and_then(Json::as_str).is_some());
    let caption = args.s("caption");
    let path = |key| {
        let path = args.s(key);
        path.starts_with('/') && path.len() <= 4096 && !path.contains(['\n', '\0'])
    };
    if !shaped
        || !is_id(args.s("lane_id"))
        || !is_id(args.s("harness"))
        || !matches(r"[A-Za-z0-9][A-Za-z0-9_.:@/+-]{0,63}", args.s("model"))
        || !matches(r"[1-9][0-9]{0,9}", args.s("pid"))
        || caption.trim().is_empty()
        || caption.len() > 256
        || caption.contains(|c: char| c.is_ascii_control())
        || !path("worktree")
        || !path("log_path")
    {
        return blocked("invalid_adopt_arguments");
    }
    let pid = args.s("pid").parse();
    pid.or_else(|_| blocked("invalid_adopt_arguments"))
}

/// Kernel evidence for each claim about a lane; its start time and the worktree's revision.
fn verify_lane(args: &Json, pid: i64, ctx: &Json) -> Res<(Json, String)> {
    let start = lane_identity(pid)?;
    if descendant(std::process::id().into(), pid) {
        return blocked("adopt_pid_is_head");
    }
    let worktree = args.s("worktree");
    let (revision, _) = worktree_identity(worktree)?;
    if worktree == ctx.s("head_worktree") {
        return blocked("adopt_worktree_is_head");
    }
    match std::fs::read_link(format!("/proc/{pid}/cwd")) {
        Ok(cwd) if cwd.as_os_str() == worktree => {}
        Ok(_) => return blocked("adopt_cwd_mismatch"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return blocked("adopt_pid_not_running")
        }
        Err(_) => return blocked("adopt_cwd_unverified"),
    }
    let log = Path::new(args.s("log_path"));
    let info = match log.symlink_metadata() {
        Ok(info) => info,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return blocked("adopt_log_missing")
        }
        Err(_) => return blocked("adopt_log_unverified"),
    };
    if !info.is_file() {
        return blocked("adopt_log_not_regular");
    }
    if log.canonicalize()? != log {
        return blocked("adopt_log_not_canonical");
    }
    if info.uid() != uid() {
        return blocked("adopt_log_not_owned");
    }
    // The cwd and log reads happened between two identity samples of one process.
    if lane_identity(pid)? != start {
        return blocked("adopt_pid_changed");
    }
    Ok((start, revision))
}

/// Open one Agents tile through the native slot allocator, which runs the worker bootstrap.
pub fn split_tile(ctx: &Json, ledger: &Ledger, row: &Json, max_slots: i64) -> Res<Json> {
    if !managed(ui(ctx))? {
        return Ok(obj! { "managed" => false, "blocker" => "workspace_not_visible" });
    }
    let tile = obj! { "generation" => row.s("generation"), "launch_id" => row.s("launch_id"),
    "ledger" => ledger.root.to_string_lossy().as_ref(), "directory" => row.s("worktree"), "max_slots" => max_slots };
    workspace_call("launch-worker", Some(ui(ctx)), tile)
}

/// Adopted viewer panes of this head, counted the way the native allocator counts slots.
fn viewer_tiles(ledger: &Ledger, ctx: &Json) -> Res<i64> {
    let format = "#{@mios-workspace-worker}|#{@mios-worker-launch-id}";
    let mut count = 0;
    for line in on(ui(ctx), &["list-panes", "-a", "-F", format])?.lines() {
        let (head, launch) = line.split_once('|').unwrap_or((line, ""));
        if head == ctx.s("head_pane") && is_hex(launch) {
            let row = ledger.get(launch)?;
            count += i64::from(row.is_some_and(|r| r.is_true("adopted") && matches_head(&r, ctx)));
        }
    }
    Ok(count)
}
/// Widen the worker slot budget by live viewer tiles; on doubt count none (fewer workers).
pub fn worker_slot_budget(ledger: &Ledger, ctx: &Json, max_slots: i64) -> Res<i64> {
    let viewers = viewer_tiles(ledger, ctx).unwrap_or(0);
    Ok(max_slots.saturating_add(viewers).min(VIEWER_SLOT_BUDGET))
}

fn finished_now() -> Json {
    obj! { "lane_state" => "finished", "lane_finished_ns" => now_ns() }
}
/// Public adopted receipt refreshed from kernel evidence; an exited lane reads finished.
pub fn adopted_status(ledger: &Ledger, row: &Json) -> Res<Json> {
    let mut row = row.clone();
    let launch_id = row.s("launch_id").to_owned();
    let boot = row
        .int("bootstrap_pid")
        .and_then(|pid| process_identity(pid).ok());
    if row.s("state") == "viewing"
        && boot.map(|(_, start)| start as i64) != row.int("bootstrap_start").or(Some(-1))
    {
        let closed = obj! { "state" => "exited", "blocker" => "viewer_tile_closed" };
        row = ledger.update(&launch_id, &["viewing"], closed)?;
    }
    if row.s("lane_state") != "finished" && !lane_running(&row) {
        row = ledger.update(&launch_id, RECEIPT_STATES, finished_now())?;
    }
    Ok(public(&row))
}

/// Record one running external lane for this witnessed head and open its viewer tile.
pub fn adopt(ctx: &Json, args: &Json) -> Res<Json> {
    let pid = adopt_shape(args)?;
    let lane = args.s("lane_id");
    if lane == ctx.s("head_id") {
        return blocked("worker_is_head");
    }
    let ledger = ledger(None)?;
    let request_id = format!("adopt-{lane}");
    if let Some(prior) = ledger.get(&digest(&arr![ctx.s("head_id"), request_id]))? {
        if !prior.is_true("adopted") || !matches_head(&prior, ctx) {
            return blocked("receipt_not_in_workspace");
        }
        if prior.s("worktree") != args.s("worktree") || prior.int("lane_pid") != Some(pid) {
            return blocked("lane_id_conflict");
        }
        return Ok(adopted_status(&ledger, &prior)?.with(&obj! { "duplicate" => true }));
    }
    if !visible(ctx) {
        return blocked("workspace_not_visible");
    }
    let viewer = lane_viewer(&*settings()?)?;
    let (start, revision) = verify_lane(args, pid, ctx)?;
    let mut payload = obj! {
        "request_id" => request_id, "worker_id" => lane, "task_id" => lane, "agent" => args.s("harness"),
        "revision" => revision, "lane_pid" => pid, "lane_start" => start, "lane_state" => "running",
        "adopted" => true, "viewer" => true, "counted" => false, "execution" => "adopted",
        "viewer_command" => [viewer.as_str(), args.s("worktree")],
    };
    for key in ["worktree", "model", "caption", "log_path"] {
        payload.put(key, args.get(key));
    }
    for key in "generation head_id head_pane socket window session profile".split(' ') {
        payload.put(key, ctx.get(key));
    }
    let open = |row: &Json| split_tile(ctx, &ledger, row, VIEWER_SLOT_BUDGET);
    admit(&ledger, &payload, &open)
}

/// The viewer's exit ends its bootstrap and tmux closes the tile; then reflow like a released slot.
fn settle_released_tile(ctx: &Json, pane: &str) -> &'static str {
    let ask = ["display-message", "-p", "-t", pane, "#{pane_id}"];
    let end = Instant::now() + RELEASE_SETTLE;
    while on(ui(ctx), &ask).is_ok_and(|found| found == pane) {
        if Instant::now() >= end {
            return "tile_closing";
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if managed(ui(ctx)).unwrap_or(false) {
        "managed"
    } else {
        "reflow_deferred"
    }
}

/// Close one finished adopted lane's tile. Only its verified viewer child is signalled.
fn release_viewer(ctx: &Json, ledger: &Ledger, launch_id: &str, request_id: &str) -> Res<Json> {
    if !visible(ctx) {
        return blocked("workspace_not_visible");
    }
    let (mut receipt, pane) = ledger.locked(|| {
        let mut row = match ledger.get(launch_id)? {
            Some(row) if row.is_true("adopted") && matches_head(&row, ctx) => row,
            _ => return blocked("receipt_not_in_workspace"),
        };
        if let Some(done) = prior_stop(&row, request_id)? {
            return Ok((done, None));
        }
        if lane_running(&row) {
            return blocked("adopted_lane_running");
        }
        if row.s("lane_state") != "finished" {
            row = row.with(&finished_now());
        }
        let ids = ["viewer_pid", "bootstrap_pid", "viewer_start"].map(|key| row.int(key));
        let [Some(viewer), Some(boot), Some(start)] = ids else {
            return blocked("viewer_not_running");
        };
        let lane = row.int("lane_pid");
        if row.s("state") != "viewing"
            || viewer <= 1
            || boot <= 1
            || viewer == boot
            || lane == Some(viewer)
            || lane == Some(boot)
            || !is_pane(row.s("pane"))
        {
            return blocked("viewer_not_running");
        }
        stop_pane_witness(&row, ctx)?;
        let target = (viewer, boot, start);
        let unverified = "viewer_identity_unverified";
        let stop = signal_child(ledger, &mut row, request_id, target, unverified, |_| Ok(()))?;
        let receipt = obj! { "launch_id" => launch_id }.with(&stop);
        Ok((receipt, Some(row.s("pane").to_owned())))
    })?;
    if let Some(pane) = pane {
        let layout = match receipt.s("state") {
            "signal_failed" => "unchanged",
            _ => settle_released_tile(ctx, &pane),
        };
        receipt.put("lane_state", "finished");
        receipt.put("layout_status", layout);
    }
    Ok(receipt)
}

/// Release a finished adopted lane's tile by its slot; None when the slot holds something else.
pub fn release_adopted_slot(slot: i64) -> Res<Option<Json>> {
    if !(1..=VIEWER_SLOT_BUDGET).contains(&slot) || !is_head() || find_worker()?.is_some() {
        return Ok(None);
    }
    let ctx = head_context(false)?;
    let ledger = ledger(None)?;
    let format = "#{@mios-workspace-worker}|#{@mios-workspace-slot}|#{@mios-worker-launch-id}";
    let panes = on(ui(&ctx), &["list-panes", "-a", "-F", format])?;
    let ours = format!("{}|{slot}|", ctx.s("head_pane"));
    let mut found = panes
        .lines()
        .filter_map(|line| line.strip_prefix(&ours))
        .filter(|launch| is_hex(launch));
    let (Some(launch), None) = (found.next(), found.next()) else {
        return Ok(None);
    };
    if !ledger
        .get(launch)?
        .is_some_and(|row| row.is_true("adopted"))
    {
        return Ok(None);
    }
    release_viewer(&ctx, &ledger, launch, &format!("release-{}", &launch[..40])).map(Some)
}

fn viewer_title(row: &Json, state: &str) -> String {
    let caption: String = row
        .s("caption")
        .replace(|c: char| c.is_ascii_control() || "#{}".contains(c), "");
    let caption: String = caption.trim().chars().take(48).collect();
    let mut parts = vec![row.s("worker_id"), row.s("model"), &caption, state];
    parts.retain(|part| !part.is_empty());
    parts.join(" · ")
}

/// Run an adopted lane's read-only viewer in its witnessed tile and watch the lane process.
pub fn viewer_bootstrap(ledger: &Ledger, row: &Json, launch_id: &str) -> Res<i32> {
    let mut claimed = false;
    let error = match view(ledger, row, launch_id, &mut claimed) {
        Ok(code) => return Ok(code),
        Err(error) => error,
    };
    let (state, blocker) = match &error {
        Fail::Blocked(code) => ("blocked", code.as_str()),
        _ => ("outcome_unknown", "viewer_startup_unverified"),
    };
    if claimed {
        let ended = obj! { "state" => state, "blocker" => blocker };
        ledger.update(launch_id, &["bootstrapping", "viewing"], ended)?;
    }
    eprintln!("[mios-viewer] {blocker}");
    Ok(2)
}
fn view(ledger: &Ledger, row: &Json, launch_id: &str, claimed: &mut bool) -> Res<i32> {
    let Json::List(witness) = startup_witness(row, launch_id)? else {
        return fail("the startup witness is not a pane and its head");
    };
    let [ui, head_ui] = &witness[..] else {
        return fail("the startup witness is not a pane and its head");
    };
    let me = i64::from(std::process::id());
    let row = ledger.claim_bootstrap(launch_id, ui.s("pane"), me)?;
    *claimed = true;
    let expected = need(&row, "profile")?;
    check_profile(expected, &profile(), &account_home().to_string_lossy())?;
    let cfg = settings()?;
    let worktree = row.s("worktree");
    if std::env::current_dir()?.canonicalize()? != Path::new(worktree)
        || row.get("viewer_command") != Some(&arr![lane_viewer(&cfg)?, worktree])
    {
        return blocked("viewer_contract_changed");
    }
    worktree_identity(worktree)?;
    let poll = need(&cfg, "mcp.tmux.workspace.dispatch.poll_s")?.number();
    let Some(poll) = poll.filter(|seconds| *seconds > 0.0) else {
        return blocked("invalid_viewer_poll_interval");
    };
    if !managed(head_ui)? {
        return blocked("workspace_layout_unverified");
    }
    let laid = obj! { "layout_status" => "managed" };
    ledger.update(launch_id, &["bootstrapping"], laid)?;
    let pane = ui.s("pane");
    for (key, value) in [
        ("@mios-workspace-viewer", "1"),
        ("@mios-agent-kind", row.s("agent")),
    ] {
        on(ui, &["set-option", "-p", "-t", pane, key, value])?;
    }
    let title = |state| {
        on(
            ui,
            &["select-pane", "-t", pane, "-T", &viewer_title(&row, state)],
        )
    };
    title("viewer")?;

    let command = row.list("viewer_command");
    let mut argv = command.iter().filter_map(Json::as_str);
    let mut child = Command::new(argv.next().ok_or("empty viewer command")?)
        .args(argv)
        .stdin(Stdio::null())
        .spawn()?;
    let pid = i64::from(child.id());
    let viewer = pidfd_open(pid)?;
    let start = process_identity(pid).ok().filter(|id| id.0 == me);
    let running =
        obj! { "state" => "viewing", "viewer_pid" => pid, "viewer_start" => start.map(|id| id.1) };
    let current = ledger.update(launch_id, &["bootstrapping"], running)?;
    if current.s("state") != "viewing" || current.int("viewer_pid") != Some(pid) {
        // Our own viewer child only; the lane is a separate, unrelated process.
        terminate(&viewer)?;
        if !wait_exit(&[&viewer], 10_000)[0] {
            return fail("the viewer did not stop");
        }
        child.wait()?;
        return blocked("viewer_receipt_changed");
    }
    let mut finished = row.s("lane_state") == "finished";
    // Opened before the identity check below, so a reused PID is never taken for the lane.
    let mut lane = row.int("lane_pid").and_then(|pid| pidfd_open(pid).ok());
    loop {
        if !finished && !lane_running(&row) {
            match ledger.update(launch_id, &["viewing"], finished_now()) {
                Ok(_) => {
                    finished = true;
                    let _ = title("finished");
                }
                // Receipt store busy: keep viewing, record on the next poll.
                Err(Fail::Blocked(_)) => lane = None,
                Err(error) => return Err(error),
            }
        }
        // Without a live lane to watch, only an unrecorded finish needs the timer.
        let (watch, ms) = match &lane {
            _ if finished => (vec![&viewer], -1),
            Some(lane) => (vec![&viewer, lane], -1),
            None => (vec![&viewer], (poll * 1000.0).ceil() as i32),
        };
        let exited = wait_exit(&watch, ms);
        if exited[0] {
            break;
        }
        if exited.get(1) == Some(&true) {
            lane = None;
        }
    }
    let status = child.wait()?;
    let code = status.code().or(status.signal().map(|signal| -signal));
    let ended = obj! { "state" => "exited", "exit_code" => code };
    ledger.update(launch_id, &["viewing"], ended)?;
    Ok(if matches!(code, Some(0 | -15)) { 0 } else { 2 })
}
