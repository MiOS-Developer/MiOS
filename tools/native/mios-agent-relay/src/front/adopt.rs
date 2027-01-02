// AI-hint: Stop one owned worker, and adopt external lanes as read-only viewer tiles.
// AI-related: tools/native/mios-agent-relay/src/front/mod.rs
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

/// Process `pid`, found by `verify` before and after it is opened, so a reused number is refused.
fn verified_process(pid: i64, verify: impl Fn() -> Res<()>) -> Res<File> {
    let process = verify()
        .and_then(|()| Ok(pidfd_open(pid)?))
        .map_err(|error| match error {
            Fail::Blocked(_) => error,
            _ => Fail::Blocked("pidfd_open_failed".into()),
        })?;
    verify()?;
    Ok(process)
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
    let process = verified_process(pid, verify)?;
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
        Some(row) if matches_head(&row, ctx) || same_lineage(&row, ctx) => row,
        _ => return blocked("receipt_not_in_workspace"),
    };
    if row.is_true("adopted") {
        return blocked("receipt_changed");
    }
    if let Some(done) = prior_stop(&row, request_id)? {
        return Ok(done);
    }
    // A worker of an earlier generation is never signalled. It is only seen to be gone.
    if !matches_head(&row, ctx) {
        if !reclaimable(&row, ctx) {
            return blocked("worker_stop_identity_unverified");
        }
        return Ok(obj! {
            "launch_id" => launch_id, "request_id" => request_id, "state" => "target_exited_before_signal",
        });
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
    // POSIX gives exactly two leading slashes their own meaning, which comparing `Path`s misses.
    let slashes = args
        .s("log_path")
        .bytes()
        .take_while(|b| *b == b'/')
        .count();
    if slashes == 2 || log.canonicalize()? != log {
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
    admit(&ledger, &payload, &open, None)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::{fs::PermissionsExt, process::CommandExt},
        process::Child,
    };

    /// Runs as the head or a tile in a tmux pane; a head answers in the file ADOPT_OUT names.
    #[test]
    #[ignore = "started by the other tests"]
    fn probe() {
        if let Some(launch) = env("ADOPT_TILE") {
            let ledger = ledger(None).unwrap();
            let row = ledger.locked(|| ledger.get(&launch)).unwrap().unwrap();
            let code = viewer_bootstrap(&ledger, &row, &launch).unwrap();
            let out = format!("{}.{launch}", env("ADOPT_OUT").unwrap());
            fs::write(&out, code.to_string()).unwrap();
            std::process::exit(code);
        }
        set_verified_workspace(Some("workspace_head".into()));
        let ask = strict_json(&env("ADOPT_ASK").unwrap()).unwrap();
        let ctx = head_context(false).unwrap();
        let store = ledger(None).unwrap();
        let answers = ask.list("each").iter().map(|args| {
            let answer = match ask.s("do") {
                "adopt" => adopt(&ctx, args),
                "stop" => stop_worker(&ctx, args),
                "slot" => {
                    let role = (!args.is_true("unwitnessed")).then(|| "workspace_head".into());
                    set_verified_workspace(role);
                    release_adopted_slot(args.int("slot").unwrap()).map(|r| r.to_json())
                }
                "budget" => {
                    let ctx = ctx.clone().with(args);
                    worker_slot_budget(&store, &ctx, 4).map(|n| n.to_json())
                }
                _ => adopted_status(&store, &store.get(args.s("launch_id"))?.unwrap()),
            };
            Ok(match answer {
                Err(Fail::Blocked(code)) => code.to_json(),
                other => other?,
            })
        });
        let answers: Res<Vec<Json>> = answers.collect();
        let out = env("ADOPT_OUT").unwrap();
        fs::write(
            format!("{out}.part"),
            answers.unwrap().to_json().dumps(true, true),
        )
        .unwrap();
        fs::rename(format!("{out}.part"), out).unwrap();
    }

    const POLICY: &str = r#"
[terminal.desktop]
session = "ops"
namespace = "mios-human"
start_directory = "/"
[terminal.desktop.layout.workspace]
worker_layout = "balanced"
[mcp]
python = "python3"
[mcp.agents]
enabled = true
max_receipts = 64
binary = "DIR/relay"
[mcp.tmux]
enabled = true
max_slots = 4
[mcp.tmux.workspace]
lane_viewer = "DIR/viewer"
[mcp.tmux.workspace.head]
relay_id_prefix = "head-"
prompt_file = "/x"
[mcp.tmux.workspace.dispatch]
poll_s = 30
"#;
    /// The native workspace and relay: opens real tiles, tagged as the slot allocator tags them.
    const RELAY: &str = r#"body=$(cat)
field() { printf '%s' "$body" | sed -n "s/.*\"$1\": \"\([^\"]*\)\".*/\1/p"; }
[ -z "$(field action)" ] || echo "$(field action)" >> DIR/calls
case "$1 $(field action)$(field token)" in
--state*refused*) echo '{"ok": false, "error": "denied"}' ;;
--state*) echo "{\"ok\": true, \"result\": {\"agent_id\": \"$(field agent_id)\"}}" ;;
*launch-context) echo '{"ok": true, "result": {"managed": true, "head": "%0", "window": "@0", "generation": "g1", "visible": true}}' ;;
*resize) echo '{"ok": true, "result": {"managed": true}}' ;;
*launch-worker) launch=$(field launch_id); printf '%s\n' "$body" >> DIR/opened
pane=$(tmux -S DIR/mios-human split-window -d -t %0 -P -F '#{pane_id}' -c "$(field directory)" -e ADOPT_TILE="$launch" "exec DIR/probe 2>>DIR/tile.err")
for tag in worker-launch-id=$launch mcp-owner=$launch workspace-worker=%0 workspace-slot=5; do
tmux -S DIR/mios-human set-option -p -t "$pane" "@mios-${tag%%=*}" "${tag#*=}"; done
echo "{\"ok\": true, \"result\": {\"managed\": true, \"pane\": \"$pane\"}}" ;;
esac"#;

    struct Fleet {
        root: tempfile::TempDir,
        lane: Child,
    }
    impl Drop for Fleet {
        fn drop(&mut self) {
            let _ = tmux(&self.file("mios-human"), &["kill-server"]);
            let _ = self.lane.kill();
            let _ = self.lane.wait();
        }
    }
    impl Fleet {
        fn new() -> Fleet {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().to_str().unwrap().to_owned();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
            for name in ["lane", "lane/sub", "head", "state", "dir.log"] {
                fs::create_dir(root.path().join(name)).unwrap();
            }
            for repo in ["lane", "head"] {
                for git in [
                    "-c init.defaultBranch=main init -q",
                    "-c user.name=t -c user.email=t@example.invalid commit -q --allow-empty -m init",
                ] {
                    let line = format!("git -C {dir}/{repo} {git}");
                    output(&line.split(' ').collect::<Vec<_>>(), Duration::from_secs(9)).unwrap();
                }
            }
            fs::write(root.path().join("lane.log"), "x\n").unwrap();
            std::os::unix::fs::symlink("lane.log", root.path().join("link.log")).unwrap();
            fs::write(root.path().join("mios.toml"), POLICY.replace("DIR", &dir)).unwrap();
            let me = std::env::current_exe().unwrap();
            let probe = format!(
                "exec {} --ignored --exact --nocapture front::adopt::tests::probe",
                me.display()
            );
            for (name, body) in [
                ("relay", RELAY),
                ("viewer", "exec sleep 300"),
                ("probe", &probe),
            ] {
                let path = root.path().join(name);
                fs::write(&path, format!("#!/bin/sh\n{}\n", body.replace("DIR", &dir))).unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            let lane = sleeper(&format!("{dir}/lane"));
            let fleet = Fleet { root, lane };
            let mut server = Command::new("tmux");
            server.args(["-f", "/dev/null", "-S", &fleet.file("mios-human")]);
            server.args("new-session -d -s ops -x 160 -y 48".split(' '));
            server.arg("sleep 300");
            server
                .current_dir(fleet.root.path().join("head"))
                .env_clear()
                .envs([
                    ("PATH", env("PATH").unwrap()),
                    ("HOME", account_home().to_str().unwrap().into()),
                    ("MIOS_AGENT_RELAY_STATE", fleet.file("state")),
                    ("MIOS_VENDOR_TOML", fleet.file("mios.toml")),
                    ("MIOS_VENDOR_TOML_D", fleet.file("none")),
                    ("MIOS_HOST_TOML", fleet.file("none.toml")),
                    ("MIOS_USER_TOML", fleet.file("none.toml")),
                    ("ADOPT_OUT", fleet.file("out")),
                ]);
            let made = capture(server, None, Duration::from_secs(9)).unwrap();
            assert_eq!(made.code, 0);
            for option in [
                "-g remain-on-exit off",
                "-p -t %0 remain-on-exit on",
                "-p -t %0 @mios-workspace-head %0",
                "-p -t %0 @mios-agent-role head",
            ] {
                fleet.tmux(&format!("set-option {option}"));
            }
            fleet
        }
        fn file(&self, name: &str) -> String {
            self.root.path().join(name).to_str().unwrap().into()
        }
        fn tmux(&self, line: &str) -> String {
            let words: Vec<_> = line.split(' ').collect();
            tmux(&self.file("mios-human"), &words).unwrap()
        }
        /// What the head answers to `what` for each of these arguments.
        fn ask(&self, what: &str, each: &[Json]) -> Vec<Json> {
            let _ = fs::remove_file(self.file("out"));
            let ask = obj! { "do" => what, "each" => each }.dumps(false, true);
            let ask = format!("ADOPT_ASK={ask}");
            let (dir, probe) = (self.file("head"), self.file("probe"));
            let mut argv: Vec<&str> = "respawn-pane -k -t %0 -c".split(' ').collect();
            argv.extend([&*dir, "-e", &ask, &probe]);
            tmux(&self.file("mios-human"), &argv).unwrap();
            let text = until(
                || fs::read_to_string(self.file("out")).ok(),
                || self.tmux("capture-pane -p -t %0"),
            );
            let Json::List(answers) = strict_json(&text).unwrap() else {
                panic!("{text}")
            };
            answers
        }
        fn title(&self) -> String {
            self.tmux("display-message -p -t %1 #{pane_title}|#{@mios-workspace-viewer}|#{@mios-agent-kind}")
        }
        fn lane_args(&self, change: Json) -> Json {
            obj! { "lane_id" => "lane-7", "worktree" => self.file("lane"), "pid" => self.lane.id().to_string(),
            "log_path" => self.file("lane.log"), "harness" => "codex", "model" => "local-14b", "caption" => "A #{x} lane" }
            .with(&change)
        }
        fn ledger(&self) -> Ledger {
            Ledger::new(Path::new(&self.file("state/worker-launches")), 64).unwrap()
        }
        fn receipt(&self, launch: &str, key: &str, value: &str) -> Json {
            let find = || {
                self.ledger()
                    .get(launch)
                    .unwrap()
                    .filter(|row| row.s(key) == value)
            };
            until(find, || {
                format!(
                    "{:?} {:?}",
                    self.ledger().get(launch),
                    fs::read_to_string(self.file("tile.err"))
                )
            })
        }
    }
    fn sleeper(dir: &str) -> Child {
        Command::new("sleep")
            .arg("300")
            .current_dir(dir)
            .spawn()
            .unwrap()
    }
    fn until<T>(find: impl Fn() -> Option<T>, why: impl Fn() -> String) -> T {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            match find() {
                Some(found) => return found,
                None if Instant::now() > end => panic!("{}", why()),
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    fn stop(launch: &str, change: Json) -> Json {
        obj! { "request_id" => "stop-1", "launch_id" => launch, "generation" => "g1", "head_token" => "t".repeat(32) }
            .with(&change)
    }

    #[test]
    fn a_refused_lane_opens_nothing_and_an_adopted_one_is_shown_until_released() {
        let mut fleet = Fleet::new();
        let file = |name: &str| fleet.file(name);
        // Only root can make another account's process and log; for anyone else root's own will do.
        let nobody = 65534;
        let mut foreign = Command::new("sleep");
        foreign.arg("300").current_dir("/");
        let (mut foreign, their_log) = if uid() == 0 {
            fs::write(file("their.log"), "x\n").unwrap();
            std::os::unix::fs::chown(file("their.log"), Some(nobody), None).unwrap();
            let child = foreign.uid(nobody).spawn().unwrap();
            (Some(child), file("their.log"))
        } else {
            (None, "/etc/passwd".into())
        };
        let theirs = foreign.as_ref().map_or(1, Child::id).to_string();
        let mut gone = Command::new("true").spawn().unwrap();
        gone.wait().unwrap();
        let mut at = ["head", "lane/sub"].map(|dir| sleeper(&file(dir)));
        let [in_head, in_sub] = [0, 1].map(|n| at[n].id().to_string());
        let server = fleet.tmux("display-message -p -t %0 #{pid}");
        let blocked = |cases: &[(&str, &[Json])]| {
            let asked = cases.iter().flat_map(|(_, all)| all.iter());
            let asked: Vec<_> = asked.map(|row| fleet.lane_args(row.clone())).collect();
            let codes = cases
                .iter()
                .flat_map(|(code, all)| all.iter().map(move |row| (code, row)));
            let answers = fleet.ask("adopt", &asked);
            assert_eq!(answers.len(), asked.len());
            for ((code, change), answer) in codes.zip(answers) {
                assert_eq!(answer, code.to_json(), "{change:?}");
            }
        };
        blocked(&[
            (
                "invalid_adopt_arguments",
                &[
                    obj! { "pid" => "12x" },
                    obj! { "pid" => 12 },
                    obj! { "extra" => "x" },
                    obj! { "caption" => "a\u{1b}[2Jb" },
                    obj! { "caption" => " " },
                    obj! { "model" => "a b" },
                    obj! { "worktree" => "lane" },
                ],
            ),
            (
                "adopt_pid_not_running",
                &[obj! { "pid" => gone.id().to_string() }],
            ),
            ("adopt_pid_not_owned", &[obj! { "pid" => theirs }]),
            ("adopt_log_not_owned", &[obj! { "log_path" => their_log }]),
            ("adopt_cwd_mismatch", &[obj! { "pid" => &in_head }]),
            (
                "worktree_root_required",
                &[obj! { "pid" => &in_sub, "worktree" => file("lane/sub") }],
            ),
            (
                "adopt_worktree_is_head",
                &[obj! { "pid" => &in_head, "worktree" => file("head") }],
            ),
            (
                "adopt_log_missing",
                &[obj! { "log_path" => file("none.log") }],
            ),
            (
                "adopt_log_unverified",
                &[obj! { "log_path" => file("lane.log/") }],
            ),
            (
                "adopt_log_not_regular",
                &["dir.log", "link.log"].map(|name| obj! { "log_path" => file(name) }),
            ),
            (
                "adopt_log_not_canonical",
                &[format!("/{}", file("lane.log")), file("lane/../lane.log")]
                    .map(|path| obj! { "log_path" => path }),
            ),
            ("adopt_pid_is_head", &[obj! { "pid" => server }]),
        ]);
        // A viewer another account could rewrite is refused like a missing one.
        let viewer = |mode| fs::set_permissions(file("viewer"), fs::Permissions::from_mode(mode));
        viewer(0o775).unwrap();
        blocked(&[("lane_viewer_not_installed", &[obj! {}])]);
        viewer(0o755).unwrap();
        fs::rename(file("viewer"), file("away")).unwrap();
        blocked(&[("lane_viewer_not_installed", &[obj! {}])]);
        fs::rename(file("away"), file("viewer")).unwrap();
        assert!(!Path::new(&file("opened")).exists());
        let calls = |fleet: &Fleet| {
            let calls = fs::read_to_string(fleet.file("calls")).unwrap();
            let mut calls: Vec<_> = calls.lines().map(str::to_owned).collect();
            calls.retain(|action| action != "launch-context");
            calls
        };
        assert_eq!(calls(&fleet), Vec::<String>::new());
        assert_eq!(fleet.tmux("list-panes -a -F #{pane_id}"), "%0");
        let receipts = fs::read_dir(file("state/worker-launches")).unwrap();
        let mut receipts = receipts.map(|entry| entry.unwrap().path());
        assert!(!receipts.any(|path| path.extension().is_some_and(|kind| kind == "json")));
        for child in at.iter_mut().chain(&mut foreign) {
            child.kill().unwrap();
            child.wait().unwrap();
        }

        let adopted = fleet.ask("adopt", &[fleet.lane_args(obj! {})]).remove(0);
        assert_eq!(
            (adopted.is_true("adopted"), adopted.get("counted")),
            (true, Some(&Json::Bool(false))),
            "{adopted:?}"
        );
        assert_eq!(adopted.get("duplicate"), Some(&Json::Bool(false)));
        assert_eq!(
            (adopted.s("state"), adopted.is_true("viewer")),
            ("admitted", true)
        );
        assert_eq!(
            (adopted.s("lane_state"), adopted.int("lane_pid")),
            ("running", Some(fleet.lane.id().into()))
        );
        let launch = adopted.s("launch_id").to_owned();
        let row = fleet.receipt(&launch, "state", "viewing");
        assert_eq!(
            row.get("viewer_command"),
            Some(&arr![fleet.file("viewer"), fleet.file("lane")])
        );
        assert_eq!(
            ["worker_id", "agent", "log_path"].map(|key| row.s(key)),
            ["lane-7", "codex", &fleet.file("lane.log")]
        );
        assert_eq!(
            fleet.title(),
            "lane-7 · local-14b · A x lane · viewer|1|codex"
        );

        let mut other = sleeper(&fleet.file("lane"));
        let again = fleet.ask(
            "adopt",
            &[
                fleet.lane_args(obj! { "caption" => "Renamed" }),
                fleet.lane_args(obj! { "pid" => other.id().to_string() }),
                fleet.lane_args(obj! { "lane_id" => "lane-8", "pid" => other.id().to_string() }),
            ],
        );
        assert_eq!(
            (again[0].s("launch_id"), again[0].is_true("duplicate")),
            (launch.as_str(), true)
        );
        assert_eq!(
            again[1..],
            [
                "lane_id_conflict".to_json(),
                "worker_or_worktree_already_reserved".to_json()
            ]
        );
        assert_eq!(calls(&fleet)[..2], ["resize", "launch-worker"]);
        // One tile, from the lane's worktree and within the viewers' own bound.
        let opened = fs::read_to_string(fleet.file("opened")).unwrap();
        let tile = strict_json(opened.trim()).unwrap();
        assert_eq!(
            (tile.s("directory"), tile.s("ledger"), tile.int("max_slots")),
            (
                &*fleet.file("lane"),
                &*fleet.file("state/worker-launches"),
                Some(VIEWER_SLOT_BUDGET)
            )
        );
        // A tile without a receipt and one of another head count for nothing.
        for tags in [("%0", 6, "c".repeat(64)), ("%9", 5, launch.clone())] {
            let pane = fleet.tmux("split-window -d -t %0 -P -F #{pane_id} sleep 300");
            for (tag, value) in [
                ("workspace-worker", tags.0),
                ("workspace-slot", &tags.1.to_string()),
                ("worker-launch-id", &tags.2),
            ] {
                fleet.tmux(&format!("set-option -p -t {pane} @mios-{tag} {value}"));
            }
        }
        let nowhere = obj! { "ui" => obj! { "socket" => "/none" } };
        assert_eq!(
            fleet.ask("budget", &[obj! {}, nowhere]),
            [Json::Int(5), Json::Int(4)]
        );
        let release = |id: &str| stop(&launch, obj! { "request_id" => id });
        assert_eq!(
            fleet.ask("stop", &[release("release-1")]),
            ["adopted_lane_running".to_json()]
        );
        let status = fleet
            .ask("status", &[obj! { "launch_id" => launch }])
            .remove(0);
        assert_eq!(
            (status.s("state"), status.s("lane_state")),
            ("viewing", "running")
        );
        assert!(fleet.lane.try_wait().unwrap().is_none());

        // The 30 s poll interval never has to pass: the lane's exit itself wakes its viewer.
        let end = Instant::now();
        fleet.lane.kill().unwrap();
        fleet.lane.wait().unwrap();
        assert!(fleet
            .receipt(&launch, "lane_state", "finished")
            .has("lane_finished_ns"));
        until(
            || fleet.title().contains("finished").then_some(()),
            || fleet.title(),
        );
        assert!(end.elapsed() < Duration::from_secs(10));
        let status = fleet
            .ask("status", &[obj! { "launch_id" => launch }])
            .remove(0);
        assert_eq!(
            (status.s("state"), status.s("lane_state")),
            ("viewing", "finished")
        );

        let slots = [
            obj! { "slot" => 6 },
            obj! { "slot" => 5, "unwitnessed" => true },
            obj! { "slot" => 5 },
        ];
        let released = fleet.ask("slot", &slots);
        assert_eq!(released[..2], [Json::Null, Json::Null]);
        assert_eq!(
            ["state", "lane_state", "layout_status"].map(|key| released[2].s(key)),
            ["signal_requested", "finished", "managed"]
        );
        for pane in ["%2", "%3"] {
            fleet.tmux(&format!("kill-pane -t {pane}"));
        }
        assert_eq!(
            fleet.receipt(&launch, "state", "exited").int("exit_code"),
            Some(-15)
        );
        assert_eq!(fleet.tmux("list-panes -a -F #{pane_id}"), "%0");
        let first = release(&format!("release-{}", &launch[..40]));
        let repeat = fleet.ask("stop", &[first, release("release-1")]);
        assert!(repeat[0].is_true("duplicate") && !repeat[0].has("layout_status"));
        assert_eq!(repeat[1], "stop_already_recorded".to_json());
        assert!(other.try_wait().unwrap().is_none());
        // One worktree is one lane, also after its tile is gone.
        let late = obj! { "lane_id" => "lane-8", "pid" => other.id().to_string() };
        assert_eq!(
            fleet.ask("adopt", &[fleet.lane_args(late)]),
            ["worker_or_worktree_already_reserved".to_json()]
        );
        other.kill().unwrap();
        other.wait().unwrap();
    }

    /// What happens between the last check of a process and its signal.
    fn a_signal_needs_its_process_and_a_recorded_intent() {
        let root = tempfile::tempdir().unwrap();
        let ledger = Ledger::new(&root.path().join("l"), 5).unwrap();
        let mut child = sleeper("/");
        let (pid, me) = (i64::from(child.id()), i64::from(std::process::id()));
        let start = |pid| process_identity(pid).unwrap().1 as i64;
        let target = (pid, me, start(pid));
        let mut row = obj! { "launch_id" => "a".repeat(64), "bootstrap_start" => start(me) };

        // Its number was given to another process while it was opened.
        let looks = std::cell::Cell::new(0);
        let reused = verified_process(pid, || {
            looks.set(looks.get() + 1);
            if looks.get() == 1 {
                Ok(())
            } else {
                blocked("reused")
            }
        });
        assert_eq!(
            (reused.err(), looks.get()),
            (Some(Fail::Blocked("reused".into())), 2)
        );

        // No signal without a receipt of the intent.
        let store = ledger.root.clone();
        let lost = signal_child(&ledger, &mut row, "r", target, "x", |_| {
            Ok(fs::rename(&store, store.with_extension("gone"))?)
        });
        assert!(lost.is_err());
        std::thread::sleep(Duration::from_millis(100));
        assert!(child.try_wait().unwrap().is_none());
        fs::rename(store.with_extension("gone"), &store).unwrap();

        // The worker is asked to end, not killed.
        let sent = signal_child(&ledger, &mut row, "r", target, "x", |_| Ok(()));
        assert_eq!(sent.unwrap().s("state"), "signal_requested");
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));

        // A worker that ended first was not signalled.
        let mut child = sleeper("/");
        let pid = i64::from(child.id());
        let target = (pid, me, start(pid));
        let ended = signal_child(&ledger, &mut row, "r", target, "x", |_| {
            child.kill()?;
            child.wait()?;
            Ok(())
        });
        assert_eq!(ended.unwrap().s("state"), "target_exited_before_signal");
    }

    #[test]
    fn one_owned_worker_is_stopped_once() {
        a_signal_needs_its_process_and_a_recorded_intent();
        let mut fleet = Fleet::new();
        let launch = "a".repeat(64);
        let made = fleet.ask("adopt", &[fleet.lane_args(obj! {})]).remove(0);
        let mut row = fleet.receipt(made.s("launch_id"), "state", "viewing");
        // A native worker's receipt over the same tile: its CLI is the bootstrap's direct child.
        row = row.clone().with(
            &obj! { "launch_id" => launch, "adopted" => false, "state" => "cli_started",
            "cli_pid" => row.get("viewer_pid"), "cli_start" => row.get("viewer_start") },
        );
        let one = |change: Json| fleet.ask("stop", &[stop(&launch, change)]).remove(0);
        fleet.ledger().write(&row).unwrap();
        for (change, code) in [
            (
                obj! { "head_token" => "short" },
                "invalid_worker_stop_arguments",
            ),
            (obj! { "generation" => "old" }, "stale_generation"),
            (
                obj! { "head_token" => "refused".repeat(5) },
                "head_relay_auth_required",
            ),
            (
                obj! { "launch_id" => "b".repeat(64) },
                "receipt_not_in_workspace",
            ),
            (obj! {}, "worker_binding_unverified"),
        ] {
            assert_eq!(one(change), code.to_json(), "{code}");
        }
        for tag in ["worker-launch-id", "mcp-owner"] {
            fleet.tmux(&format!("set-option -p -t %1 @mios-{tag} {launch}"));
        }
        // A reused PID has another start time, and an old receipt has none.
        for start in [Json::Int(1), Json::Null] {
            let old = row.clone().with(&obj! { "cli_start" => start });
            fleet.ledger().write(&old).unwrap();
            assert_eq!(one(obj! {}), "worker_stop_identity_unverified".to_json());
            assert!(!fleet.ledger().get(&launch).unwrap().unwrap().has("stop"));
        }
        // A stop whose outcome was never recorded is not sent again; the signal below finds the worker.
        let unknown = obj! { "request_id" => "stop-1", "state" => "stop_outcome_unknown" };
        let pending = row.clone().with(&obj! { "stop" => unknown });
        fleet.ledger().write(&pending).unwrap();
        assert_eq!(one(obj! {}).s("state"), "stop_outcome_unknown");
        assert_eq!(
            one(obj! { "request_id" => "stop-2" }),
            "stop_already_recorded".to_json()
        );
        fleet.ledger().write(&row).unwrap();
        let stopped = one(obj! {});
        assert_eq!(stopped.s("state"), "signal_requested", "{stopped:?}");
        fleet.receipt(made.s("launch_id"), "state", "exited");
        let duplicate = stopped.with(&obj! { "duplicate" => true });
        assert_eq!(one(obj! {}).dumps(true, true), duplicate.dumps(true, true));
        assert_eq!(
            one(obj! { "request_id" => "stop-2" }),
            "stop_already_recorded".to_json()
        );

        // A tile whose recorded viewer is no longer the configured one runs nothing.
        let launch = "c".repeat(64);
        row = row.with(
            &obj! { "launch_id" => launch, "adopted" => true, "state" => "dispatching",
            "viewer_command" => ["/bin/sh", &fleet.file("lane")] },
        );
        row.take("pane");
        let open = |fleet: &Fleet, row: &Json| {
            fleet.ledger().write(row).unwrap();
            let open = obj! { "action" => "launch-worker", "launch_id" => row.s("launch_id"), "directory" => fleet.file("lane") };
            let mut relay = Command::new(fleet.file("relay"));
            relay.arg("--workspace");
            let open = open.dumps(false, true);
            capture(relay, Some(open.as_bytes()), Duration::from_secs(9)).unwrap();
        };
        open(&fleet, &row);
        assert_eq!(
            fleet.receipt(&launch, "state", "blocked").s("blocker"),
            "viewer_contract_changed"
        );
        let told = || fs::read_to_string(fleet.file("tile.err")).ok();
        let told = || told().filter(|text| !text.is_empty());
        assert_eq!(
            until(told, || "no error text".into()),
            "[mios-viewer] viewer_contract_changed\n"
        );

        // A lane that ended before its tile started is finished at once; the viewer ends by itself.
        fs::write(fleet.file("viewer"), "#!/bin/sh\nsleep 0.6\n").unwrap();
        fleet.lane.kill().unwrap();
        fleet.lane.wait().unwrap();
        let launch = "d".repeat(64);
        row = row.with(
            &obj! { "launch_id" => launch, "viewer_command" => [fleet.file("viewer"), fleet.file("lane")] },
        );
        open(&fleet, &row);
        let ended = fleet.receipt(&launch, "state", "exited");
        assert_eq!(
            (ended.int("exit_code"), ended.s("lane_state")),
            (Some(0), "finished")
        );
        let code = || fs::read_to_string(fleet.file(&format!("out.{launch}"))).ok();
        let code = until(|| code().filter(|c| !c.is_empty()), || "no code".into());
        assert_eq!(code, "0");
        assert!(is_pane(ended.s("pane")) && ended.int("viewer_pid") != ended.int("lane_pid"));
    }
}
