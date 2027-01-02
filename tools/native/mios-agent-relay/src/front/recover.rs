// AI-hint: Gives the unfinished files of a dead headless worker to a new one, as an operator's private manifest and fence say.
// AI-related: tools/native/mios-agent-relay/src/front/mod.rs, tools/native/mios-agent-relay/src/front/worker.rs, tools/native/mios-agent-relay/src/front/ledger.rs
use super::{common::*, fleet, headctx, ledger, mail};
use crate::obj;
use ledger::{worktree_identity, Ledger};
use mios_runtime::support::{Finished, Json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions, Permissions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

/// Where the operator puts reviewed manifests and fences, and the coordinator its run.
pub struct Roots {
    pub adopt: PathBuf,
    pub fences: PathBuf,
    pub fleet: PathBuf,
    /// Whether no fleet run is at work in this server.
    pub idle: fn() -> bool,
}
impl Roots {
    pub fn installed() -> Roots {
        Roots {
            adopt: "/var/lib/mios/workspace/adopt".into(),
            fences: "/var/lib/mios/workspace/fences".into(),
            fleet: fleet::fleet_dir(),
            idle: fleet::no_active_run,
        }
    }
}

const MANIFEST_LIMIT: u64 = 1 << 20;
const PATCH_LIMIT: u64 = 64 << 20;
const SOURCE_LIMIT: usize = 256 << 20;
const KINDS: [&str; 3] = ["staged", "unstaged", "untracked"];

struct Entry {
    path: String,
    kind: &'static str,
    sha256: String,
    bytes: Vec<u8>,
    mode: u32,
}
/// A checked manifest: its own fields, the patch, and the files it names as they were when checked.
pub struct Adoption {
    fields: Json,
    patch: Vec<u8>,
    entries: Vec<Entry>,
}
impl Adoption {
    pub fn s(&self, key: &str) -> &str {
        self.fields.s(key)
    }
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
/// What is in PATH when it is a file of this account's alone, no link and within LIMIT. None: it cannot be opened.
fn private_file(path: &Path, limit: u64) -> Option<Res<(Vec<u8>, u32)>> {
    let mut options = OpenOptions::new();
    options.read(true);
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(path).ok()?;
    let info = file.metadata().ok()?;
    let mut raw = Vec::new();
    let fits = file.take(limit + 1).read_to_end(&mut raw).is_ok() && raw.len() as u64 <= limit;
    let own = info.is_file() && info.uid() == uid() && info.mode() & 0o077 == 0;
    Some(match own && fits {
        true => Ok((raw, info.mode() & 0o7777)),
        false => fail("not a private file"),
    })
}
fn run_git(tree: &str, args: &[&str], input: Option<&[u8]>, seconds: u64) -> Res<Finished> {
    let mut cmd = Command::new("git");
    // A manifest's path is a name, never a pattern.
    cmd.args(["--literal-pathspecs", "-C", tree]).args(args);
    capture(cmd, input, Duration::from_secs(seconds))
}
fn git(tree: &str, args: &[&str], input: Option<&[u8]>, seconds: u64) -> Res<Vec<u8>> {
    let done = run_git(tree, args, input, seconds)?;
    match done.code {
        0 => Ok(done.stdout),
        code => fail(format!("git {} ended with {code}", args.join(" "))),
    }
}
fn git_says(tree: &str, args: &[&str]) -> Res<bool> {
    Ok(run_git(tree, args, None, 10)?.code == 0)
}

/// ROOT/NAME, with no link on the way. CREATE makes the directories that are missing.
fn inside(root: &str, name: &str, create: bool) -> Res<PathBuf> {
    let full = Path::new(root).join(name);
    let mut above = PathBuf::from(root);
    let parents = Path::new(name)
        .parent()
        .into_iter()
        .flat_map(Path::components);
    for part in parents {
        above.push(part);
        let mut info = fs::symlink_metadata(&above);
        if info.is_err() && create {
            fs::DirBuilder::new().mode(0o700).create(&above)?;
            info = fs::symlink_metadata(&above);
        }
        if !info.is_ok_and(|info| info.is_dir()) {
            return blocked("adopt_source_parent_invalid");
        }
    }
    match fs::symlink_metadata(&full) {
        Ok(info) if info.is_symlink() => blocked("adopt_source_symlink"),
        _ => Ok(full),
    }
}
/// The mode of NAME in the index of TREE, when it is one plain file there.
fn index_mode(tree: &str, name: &str) -> Res<Option<u32>> {
    let listed = git(tree, &["ls-files", "-s", "-z", "--", name], None, 5)?;
    let mut rows = listed
        .split(|byte| *byte == 0)
        .filter(|row| !row.is_empty());
    Ok(match (rows.next(), rows.next()) {
        (Some(row), None) if row.starts_with(b"100644 ") => Some(0o644),
        (Some(row), None) if row.starts_with(b"100755 ") => Some(0o755),
        _ => None,
    })
}
/// The bytes and the mode of one unfinished file.
fn source(tree: &str, name: &str, kind: &str) -> Res<(Vec<u8>, u32)> {
    let path = inside(tree, name, false)?;
    if kind == "staged" {
        let Some(mode) = index_mode(tree, name)? else {
            return blocked("adopt_index_entry_invalid");
        };
        return Ok((git(tree, &["show", &format!(":{name}")], None, 5)?, mode));
    }
    let info = fs::symlink_metadata(&path)?;
    let tracked = git_says(tree, &["ls-files", "--error-unmatch", "--", name])?;
    if !info.is_file() || (kind == "untracked") == tracked {
        return blocked("adopt_source_kind_changed");
    }
    Ok((fs::read(path)?, info.mode() & 0o7777))
}
/// TREE holds exactly the changes the manifest names, each of its kind.
fn only_these_changes(tree: &str, entries: &[Entry]) -> Res<bool> {
    let all = [
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--ignored=matching",
    ];
    let listed = git(tree, &all, None, 10)?;
    let mut found = BTreeSet::new();
    for row in listed
        .split(|byte| *byte == 0)
        .filter(|row| !row.is_empty())
    {
        let (Some(flags), Some(Ok(name))) = (row.get(..2), row.get(3..).map(std::str::from_utf8))
        else {
            return Ok(false);
        };
        match flags {
            b"??" | b"!!" => drop(found.insert((name, "untracked"))),
            _ => found.extend(
                flags
                    .iter()
                    .zip(KINDS)
                    .filter(|flag| *flag.0 != b' ')
                    .map(|flag| (name, flag.1)),
            ),
        }
    }
    Ok(found
        == entries
            .iter()
            .map(|entry| (&*entry.path, entry.kind))
            .collect())
}

/// PATH when it is spelled as a real path directly in ROOT.
fn direct<'a>(root: &Path, path: &'a str) -> Option<&'a Path> {
    let path = Path::new(path);
    (ledger::canonical_path(path) && path.parent() == Some(root)).then_some(path)
}
/// The manifest at PATH when it has the checksum the operator's head was given, and everything it names still holds.
pub fn load_manifest(root: &Path, path: &str, expected: &str) -> Res<Adoption> {
    let Some(path) = direct(root, path).filter(|_| is_hex(expected)) else {
        return blocked("adopt_manifest_path_invalid");
    };
    if ledger::checked_directory(root, true).is_err() {
        return blocked("adopt_manifest_root_unverified");
    }
    let raw = match private_file(path, MANIFEST_LIMIT) {
        None => return blocked("adopt_manifest_unavailable"),
        Some(Ok((raw, _))) if sha256(&raw) == expected => raw,
        _ => return blocked("adopt_manifest_unverified"),
    };
    let fields = std::str::from_utf8(&raw)
        .ok()
        .and_then(|text| strict_json(text).ok());
    let Some((fields, listed)) = fields.as_ref().and_then(checked_fields) else {
        return blocked("adopt_manifest_invalid");
    };
    let old = fields.s("old_worktree");
    let patch = direct(root, fields.s("source_patch")).filter(|_| {
        ledger::canonical_path(Path::new(old)) && is_hex(fields.s("source_patch_sha256"))
    });
    let Some(patch) = patch else {
        return blocked("adopt_manifest_path_invalid");
    };
    let patch = match private_file(patch, PATCH_LIMIT) {
        None => return blocked("adopt_patch_unavailable"),
        Some(Ok((raw, _))) if sha256(&raw) == fields.s("source_patch_sha256") => raw,
        _ => return blocked("adopt_patch_unverified"),
    };
    let (from, to) = (fields.s("old_revision"), fields.s("base_revision"));
    if worktree_identity(old)?.0 != from
        || !git_says(old, &["merge-base", "--is-ancestor", from, to])?
    {
        return blocked("adopt_ancestry_unverified");
    }
    let (mut entries, mut seen, mut total) = (Vec::new(), BTreeSet::new(), 0);
    for row in listed {
        let kind = KINDS.into_iter().find(|kind| row.s("kind") == *kind);
        let (path, hash) = (row.get("path").and_then(Json::as_str), row.s("sha256"));
        let (Some(kind), Some(path), 3, true) = (kind, path, row.rows().len(), is_hex(hash)) else {
            return blocked("adopt_entry_invalid");
        };
        let parts = Path::new(path).components();
        let plain = parts
            .clone()
            .all(|part| matches!(part, Component::Normal(name) if name != ".git"));
        // Rebuilt from its parts, so "a//b" and "a/./b" do not name a second file.
        if path.is_empty()
            || !plain
            || parts.collect::<PathBuf>().as_os_str() != path
            || !seen.insert((path, kind))
        {
            return blocked("adopt_entry_path_invalid");
        }
        if kind != "untracked" && !git_says(old, &["diff", "--quiet", from, to, "--", path])? {
            return blocked("adopt_source_base_conflict");
        }
        let (bytes, mode) = source(old, path, kind)?;
        total += bytes.len();
        if total > SOURCE_LIMIT || sha256(&bytes) != hash {
            return blocked("adopt_source_hash_changed");
        }
        let (path, sha256) = (path.to_owned(), hash.to_owned());
        entries.push(Entry {
            path,
            kind,
            sha256,
            bytes,
            mode,
        });
    }
    if !only_these_changes(old, &entries)? {
        return blocked("adopt_old_inventory_changed");
    }
    let fields = fields.clone();
    Ok(Adoption {
        fields,
        patch,
        entries,
    })
}
/// The manifest's fields and its entries, when each field is there, alone and well formed.
fn checked_fields(fields: &Json) -> Option<(&Json, &[Json])> {
    let ids = [
        "old_worker_id",
        "new_worker_id",
        "old_task_id",
        "new_task_id",
    ];
    let revisions = ["old_revision", "base_revision"];
    let rest = ["old_worktree", "source_patch", "source_patch_sha256"];
    let Some(Json::List(entries)) = fields.get("entries") else {
        return None;
    };
    let good = fields.rows().len() == ids.len() + revisions.len() + rest.len() + 2
        && is_hex(fields.s("old_generation"))
        && ids.iter().all(|key| is_id(fields.s(key)))
        && revisions
            .iter()
            .all(|key| fleet::is_revision(fields.s(key)))
        && rest.iter().all(|key| !fields.s(key).is_empty())
        && (1..=512).contains(&entries.len());
    good.then_some((fields, entries))
}

/// Bring the files into the new worktree and prove that it then differs from its revision in them alone.
pub fn apply(adoption: &Adoption, new: &str) -> Res<()> {
    let old = adoption.s("old_worktree");
    let (from, to) = (worktree_identity(old)?, worktree_identity(new)?);
    if old == new
        || from.0 != adoption.s("old_revision")
        || to.0 != adoption.s("base_revision")
        || from.1 != to.1
    {
        return blocked("adopt_worktree_provenance_changed");
    }
    copy(adoption, old, new).or_else(|error| match error {
        Fail::Blocked(_) => Err(error),
        _ => blocked("adopt_patch_apply_failed"),
    })
}
fn copy(adoption: &Adoption, old: &str, new: &str) -> Res<()> {
    let entries = &adoption.entries;
    if !only_these_changes(old, entries)? {
        return blocked("adopt_old_inventory_changed");
    }
    git(new, &["apply", "--check", "-"], Some(&adoption.patch), 20)?;
    git(new, &["apply", "-"], Some(&adoption.patch), 20)?;
    let mut ordered: Vec<&Entry> = entries.iter().collect();
    ordered.sort_by_key(|entry| {
        (
            &entry.path,
            KINDS.iter().position(|kind| *kind == entry.kind),
        )
    });
    for entry in ordered {
        let (name, held) = (&*entry.path, (&entry.bytes, entry.mode));
        let (bytes, mode) = source(old, name, entry.kind)?;
        if (&bytes, mode) != held || sha256(&bytes) != entry.sha256 {
            return blocked("adopt_source_changed_after_preflight");
        }
        let target = inside(new, name, true)?;
        let known = format!("{}:{name}", adoption.s("base_revision"));
        if entry.kind == "untracked" && git_says(new, &["cat-file", "-e", &known])? {
            return blocked("adopt_untracked_conflict");
        }
        let mut file = tempfile::Builder::new()
            .prefix(".adopt-")
            .tempfile_in(target.parent().unwrap_or(&target))?;
        file.write_all(&bytes)?;
        file.as_file()
            .set_permissions(Permissions::from_mode(mode))?;
        file.as_file().sync_all()?;
        file.persist(&target).map_err(|failed| failed.error)?;
        let staged = entry.kind == "staged";
        if staged {
            git(new, &["add", "-f", "--", name], None, 5)?;
        }
        let info = fs::symlink_metadata(&target)?;
        let arrived = info.is_file() && (&fs::read(&target)?, info.mode() & 0o7777) == held;
        let indexed = || {
            let shown = git(new, &["show", &format!(":{name}")], None, 5)?;
            Ok::<_, Fail>(index_mode(new, name)? == Some(mode) && shown == entry.bytes)
        };
        if !arrived || (staged && !indexed()?) {
            return blocked("adopt_destination_bytes_or_mode_changed");
        }
    }
    if !only_these_changes(new, entries)? {
        return blocked("adopt_patch_scope_or_kind_changed");
    }
    if !only_these_changes(old, entries)? {
        return blocked("adopt_old_inventory_changed");
    }
    Ok(())
}
/// Take away the worktree made for a refused adoption: still at its own revision and of the head's repository.
pub fn remove_worktree(head: &str, path: &str, revision: &str) -> Res<()> {
    let (held, common) = worktree_identity(path)?;
    if held != revision || common != worktree_identity(head)?.1 {
        return blocked("adopt_rollback_unverified");
    }
    git(head, &["worktree", "remove", "--force", path], None, 20)?;
    Ok(())
}

/// The operator's own word that the peer behind a roster is offline, for exactly these tasks and this dead generation.
fn offline_fence(
    root: &Path,
    relay: &Path,
    fence: &str,
    node: &str,
    ctx: &Json,
    old: &str,
    tasks: [&str; 2],
) -> Res<()> {
    let parts: Vec<&str> = fence.split(':').collect();
    let [name, hash, current] = parts[..] else {
        return blocked("offline_ps5_fence_binding_changed");
    };
    if ledger::checked_directory(root, true).is_err()
        || current != ctx.s("generation")
        || !is_hex(hash)
    {
        return blocked("offline_ps5_fence_binding_changed");
    }
    let record = root.join(name);
    let Some(read) = private_file(&record, MANIFEST_LIMIT) else {
        return blocked("offline_ps5_fence_unavailable");
    };
    let read = read.ok().filter(|(_, mode)| *mode == 0o600);
    let record = read.and_then(|(raw, _)| strict_json(std::str::from_utf8(&raw).ok()?).ok());
    let said = [
        ("node", node),
        ("generation", old),
        ("roster_name", name),
        ("roster_sha256", hash),
        ("authorized_by", "operator"),
    ];
    let holds = record.is_some_and(|record| {
        let named: Option<Vec<&str>> = match record.get("tasks") {
            Some(Json::List(named)) => named.iter().map(Json::as_str).collect(),
            _ => None,
        };
        record.rows().len() == said.len() + 2
            && said.iter().all(|(key, value)| record.s(key) == *value)
            && record.int("authorized_at") > Some(0)
            && named.is_some_and(|named| tasks.iter().all(|task| named.contains(task)))
    });
    if !holds {
        return blocked("offline_ps5_fence_unverified");
    }
    let roster = relay.join(name);
    if fs::symlink_metadata(&roster)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        return Ok(());
    }
    match private_file(&roster, MANIFEST_LIMIT) {
        None => blocked("offline_ps5_roster_unverified"),
        Some(Ok((raw, _))) if sha256(&raw) == hash => Ok(()),
        _ => blocked("offline_ps5_roster_changed"),
    }
}

/// The launch ID of the dead worker's receipt and what the new receipt says of it, when nobody else has a claim to
/// either task, worker or worktree. Called once before the worktree is made and again under the ledger's lock.
pub fn predecessor(
    roots: &Roots,
    config: &Json,
    (ctx, store): (&Json, &Ledger),
    data: &Json,
    collisions: bool,
    adoption: &Adoption,
) -> Res<(String, Json)> {
    let [old_task, new_task, worker, new, left] = [
        "old_task_id",
        "new_task_id",
        "old_worker_id",
        "new_worker_id",
        "old_worktree",
    ]
    .map(|key| adoption.s(key));
    let relay = store.root.parent().ok_or("no relay directory")?;
    let rows = store.all()?;
    if rows.len() as i64 > store.capacity {
        return blocked("receipt_capacity_reached");
    }
    let place = Some(data.s("worktree")).filter(|path| !["", "auto"].contains(path));
    let taken = rows
        .iter()
        .any(|r| r.s("worker_id") == new || place == Some(r.s("worktree")));
    let named = |row: &&Json| {
        ["task_id", "current_task_id", "adopt_old_task_id"]
            .iter()
            .any(|key| [old_task, new_task].contains(&row.s(key)))
    };
    let named: Vec<&Json> = rows.iter().filter(named).collect();
    let old = match named[..] {
        [old] if !collisions && !taken && ledger::reclaimable(old, data) => old,
        _ => return blocked("adopt_receipt_not_reclaimable"),
    };
    let prior = old.s("launch_id");
    let set = |row: &Json, key| row.get(key).is_some_and(Json::truthy);
    let or = |key: &str, other: &str| {
        if old.has(key) {
            old.s(key)
        } else {
            old.s(other)
        }
        .to_owned()
    };
    let (generation, revision) = (adoption.s("old_generation"), adoption.s("old_revision"));
    if old.s("worker_id") != worker
        || old.s("generation") != generation
        || or("current_task_id", "task_id") != old_task
        || old.s("worktree") != left
        || or("checkpoint_revision", "revision") != revision
        || old.s("execution") != "headless"
        || ["paused", "blocker", "adopted"]
            .iter()
            .any(|key| set(old, key))
        || !headctx::same_lineage(old, ctx)
        || fs::symlink_metadata(store.archived(prior)).is_ok()
        || worktree_identity(left)?.0 != revision
        || !fleet::retired_receipts(ctx, std::slice::from_ref(old), relay).contains(prior)
    {
        return blocked("adopt_old_receipt_fence_changed");
    }

    // The run is the one published the older way, and nobody has started it.
    let manifests = fleet::manifests(&roots.fleet)?;
    let listed = manifests.iter().flat_map(|(from, run)| {
        let tasks = run
            .list("tasks")
            .iter()
            .filter(|task| task.s("id") == old_task);
        tasks.map(move |task| (*from, run, task))
    });
    let (run, task) = match listed.collect::<Vec<_>>()[..] {
        [("legacy", run, task)] if (roots.idle)() => (run, task),
        _ => return blocked("fleet_explicit_start_required"),
    };
    let (node, root) = fleet::fleet_identity(ctx, run, config)?;
    let is = |row: &Json, key: &str, allowed: &[&str]| {
        row.get(key)
            .and_then(Json::as_str)
            .is_some_and(|value| allowed.contains(&value))
    };
    // A field that is left out says what the recovery expects.
    let unless = |row: &Json, key: &str, allowed: &[&str]| !row.has(key) || is(row, key, allowed);
    let owner = task.get("owner").unwrap_or(&Json::Null);
    if data.s("task").strip_prefix(ledger::RECOVER) != Some(run.s("run_id"))
        || task.s("node") != node
        || !unless(task, "worktree", &["auto"])
        || !unless(task, "worker_id", &[worker])
        || !(*owner == Json::Null || is(task, "owner", &["", worker, new]))
    {
        return blocked("fleet_assignment_mismatch");
    }

    let state = strict_json(&fs::read_to_string(relay.join("state.json"))?)?;
    let agents = need(&state, "agents")?;
    let head = agents
        .get(ctx.s("head_id"))
        .ok_or("the head is not registered")?;
    let own = i64::from(std::process::id());
    let start = ledger::process_identity(own)?.1 as i64;
    let mail = state.list("messages").iter();
    let waiting = mail
        .filter(|mail| mail.s("status") == "queued")
        .any(|mail| is(mail, "to", &[worker, new]));
    if agents.has(worker)
        || agents.has(new)
        || set(head, "paused")
        || set(head, "closed")
        || head
            .get("expires")
            .and_then(Json::number)
            .is_none_or(|at| at <= now())
        || (head.int("runtime_pid"), head.int("runtime_start")) != (Some(own), Some(start))
        || waiting
    {
        return blocked("legacy_recovery_lease_changed");
    }

    let nothing = obj! {};
    let [canonical, local] = [
        fleet::stored_rows(&root)?,
        fleet::stored_rows(Path::new(ctx.s("head_worktree")))?,
    ];
    let find = |rows: &[Json], id: &str| {
        rows.iter()
            .find(|row| row.s("id") == id)
            .unwrap_or(&nothing)
            .clone()
    };
    let open = |row: &Json, owners: &[&str]| {
        is(row, "owner", owners) && is(row, "status", &["pending", "in_progress"])
    };
    let claims = [find(&canonical, old_task), find(&canonical, new_task)];
    let here = [find(&local, old_task), find(&local, new_task)];
    if !open(&claims[0], &[worker, new])
        || !open(&claims[1], &[new])
        || !open(&here[0], &["", worker, new])
        || !open(&here[1], &["", new])
        || [&claims[1], &here[1]]
            .iter()
            .any(|row| !unless(row, "node", &[&node]))
    {
        return blocked("adopt_canonical_claim_unverified");
    }
    let (rosters, issues) = mail::rosters(relay, None);
    if mail::exclude_peer_claims(claims.to_vec(), &claims, &rosters).len() != claims.len() {
        return blocked("legacy_recovery_claim_changed");
    }
    // The one damaged roster may be the fenced peer's.
    let fence = data.s("offline_fence");
    let damaged = format!(
        "peer_roster_invalid:{}",
        fence.split(':').next().unwrap_or_default()
    );
    if issues.iter().any(|issue| *issue != damaged) {
        return blocked("legacy_recovery_peer_unverified");
    }
    offline_fence(
        &roots.fences,
        relay,
        fence,
        &node,
        ctx,
        generation,
        [old_task, new_task],
    )?;
    let from = obj! {
        "generation" => generation, "worker_id" => worker, "task_id" => old_task, "worktree" => left,
        "revision" => revision, "launch_id" => prior,
    };
    Ok((
        prior.to_owned(),
        obj! { "adopt_old_task_id" => old_task, "adoption_provenance" => from },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arr;

    fn code<T>(done: Res<T>) -> String {
        match done {
            Ok(_) => "done".into(),
            Err(Fail::Blocked(code)) => code,
            Err(error) => format!("failed: {error}"),
        }
    }
    fn sh(dir: &Path, script: &str) -> String {
        let mut cmd = Command::new("sh");
        let who = ["GIT_AUTHOR", "GIT_COMMITTER"];
        for who in who {
            cmd.env(format!("{who}_NAME"), "t")
                .env(format!("{who}_EMAIL"), "t@t");
        }
        let done = cmd.args(["-ec", script]).current_dir(dir).output().unwrap();
        assert!(done.status.success(), "{script}: {}", text(&done.stderr));
        text(&done.stdout).trim_end().to_owned()
    }
    fn save(path: &Path, body: &str, mode: u32) -> String {
        fs::write(path, body).unwrap();
        fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
        sha256(body.as_bytes())
    }

    /// A head's checkout, a dead worker's worktree with one change of each kind, and the manifest that names them.
    fn site() -> (tempfile::TempDir, Json) {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        sh(dir, "umask 022; mkdir -m 700 adopt fences; git init -qb main head; cd head; echo a >a; echo t >t; echo k >k; \
            chmod 755 t; git add .; git commit -qm 1; git worktree add -q --detach ../old; echo k2 >k; \
            git commit -qam 2; git worktree add -q --detach ../new; \
            cd ../old; echo staged >a; git add a; echo later >a; echo t2 >t; mkdir sub; echo n >sub/n; \
            git diff HEAD >../adopt/patch; chmod 600 ../adopt/patch");
        let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
        let revision = |tree: &str| sh(&dir.join(tree), "git rev-parse HEAD");
        let entry = |path: &str, kind: &str, body: &str| obj! { "path" => path, "kind" => kind, "sha256" => sha256(body.as_bytes()) };
        let fields = obj! {
            "old_generation" => "a".repeat(64), "old_worker_id" => "w1", "old_task_id" => "T1", "old_worktree" => at("old"),
            "old_revision" => revision("old"), "base_revision" => revision("head"), "new_worker_id" => "w2",
            "new_task_id" => "T2", "source_patch" => at("adopt/patch"),
            "source_patch_sha256" => sha256(&fs::read(at("adopt/patch")).unwrap()),
            "entries" => arr![entry("a", "staged", "staged\n"), entry("a", "unstaged", "later\n"),
                entry("t", "unstaged", "t2\n"), entry("sub/n", "untracked", "n\n")],
        };
        (temp, fields)
    }
    fn load(dir: &Path, fields: &Json) -> Res<Adoption> {
        let path = dir.join("adopt/m.json");
        let sum = save(&path, &fields.dumps(false, true), 0o600);
        load_manifest(&dir.join("adopt"), path.to_str().unwrap(), &sum)
    }

    /// Codes and outcomes are those of the Python on the same files.
    #[test]
    fn a_manifest_moves_exactly_the_files_it_names() {
        type Change = fn(&Path, &mut Json);
        fn first(fields: &mut Json, key: &str, value: &str) {
            let Some(Json::List(mut entries)) = fields.take("entries") else {
                panic!("no entries");
            };
            entries[0].put(key, value);
            fields.put("entries", Json::List(entries));
        }
        let cases: [(&str, Change); 24] = [
            ("done", |_, _| ()),
            ("adopt_manifest_root_unverified", |dir, _| {
                drop(sh(dir, "chmod 755 adopt"))
            }),
            ("adopt_manifest_invalid", |_, f| f.put("extra", "x")),
            ("adopt_manifest_invalid", |_, f| f.put("entries", arr![])),
            ("adopt_manifest_invalid", |_, f| {
                f.put("new_worker_id", "a b")
            }),
            ("adopt_manifest_invalid", |_, f| {
                f.put("base_revision", "HEAD")
            }),
            ("adopt_manifest_path_invalid", |_, f| {
                f.put("source_patch", "/etc/passwd")
            }),
            ("adopt_manifest_path_invalid", |_, f| {
                f.put("old_worktree", "old")
            }),
            ("adopt_patch_unavailable", |dir, _| {
                drop(sh(dir, "rm adopt/patch"))
            }),
            ("adopt_manifest_path_invalid", |dir, _| {
                drop(sh(dir, "mv adopt/patch p; ln -s ../p adopt/patch"))
            }),
            ("adopt_patch_unverified", |dir, _| {
                drop(sh(dir, "echo >>adopt/patch"))
            }),
            ("adopt_patch_unverified", |dir, _| {
                drop(sh(dir, "chmod 644 adopt/patch"))
            }),
            ("adopt_ancestry_unverified", |_, f| {
                f.put("old_revision", f.s("base_revision").to_owned())
            }),
            ("adopt_entry_invalid", |_, f| first(f, "kind", "ignored")),
            ("adopt_entry_invalid", |_, f| first(f, "more", "x")),
            ("adopt_entry_path_invalid", |_, f| {
                first(f, "path", "sub/../a")
            }),
            ("adopt_entry_path_invalid", |_, f| first(f, "path", "./a")),
            ("adopt_entry_path_invalid", |_, f| {
                first(f, "path", ".git/config")
            }),
            ("adopt_entry_path_invalid", |_, f| {
                first(f, "kind", "unstaged");
                first(f, "sha256", &sha256(b"later\n"));
            }),
            ("adopt_source_base_conflict", |_, f| first(f, "path", "k")),
            ("adopt_index_entry_invalid", |_, f| first(f, "path", "gone")),
            ("adopt_source_hash_changed", |dir, _| {
                drop(sh(dir, "echo x >old/t"))
            }),
            ("adopt_source_parent_invalid", |dir, _| {
                drop(sh(dir, "mv old/sub s; ln -s ../s old/sub"))
            }),
            ("adopt_old_inventory_changed", |dir, _| {
                drop(sh(dir, "echo x >old/other"))
            }),
        ];
        for (index, (expected, change)) in cases.into_iter().enumerate() {
            let (temp, mut fields) = site();
            change(temp.path(), &mut fields);
            assert_eq!(code(load(temp.path(), &fields)), expected, "case {index}");
        }
        let (temp, fields) = site();
        load(temp.path(), &fields).unwrap();
        let root = temp.path().join("adopt");
        let read = |path: &Path, sum: &str| code(load_manifest(&root, path.to_str().unwrap(), sum));
        assert_eq!(
            read(&root.join("m.json"), &"0".repeat(64)),
            "adopt_manifest_unverified"
        );
        assert_eq!(
            read(&root.join("none"), &"0".repeat(64)),
            "adopt_manifest_unavailable"
        );
        assert_eq!(
            read(&temp.path().join("m"), &"0".repeat(64)),
            "adopt_manifest_path_invalid"
        );

        let cases: [(&str, &str); 7] = [
            ("done", ""),
            ("adopt_source_changed_after_preflight", "echo x >old/t"),
            ("adopt_old_inventory_changed", "echo x >old/other"),
            ("adopt_patch_apply_failed", "echo x >new/a"),
            ("adopt_patch_scope_or_kind_changed", "echo x >new/other"),
            (
                "adopt_source_parent_invalid",
                "mkdir out; ln -s ../out new/sub",
            ),
            (
                "adopt_worktree_provenance_changed",
                "cd new; git checkout -q HEAD~",
            ),
        ];
        for (expected, change) in cases {
            let (temp, fields) = site();
            let dir = temp.path();
            let adoption = load(dir, &fields).unwrap();
            sh(dir, change);
            let (head, new) = (dir.join("head"), dir.join("new"));
            let (head, new) = (head.to_str().unwrap(), new.to_str().unwrap());
            assert_eq!(code(apply(&adoption, new)), expected, "{change}");
            if expected == "done" {
                let look = "git status --porcelain -uall; git show :a; cat a t sub/n k; stat -c %a t sub/n";
                let moved = "MM a\n M t\n?? sub/n\nstaged\nlater\nt2\nn\nk2\n755\n644";
                assert_eq!(sh(Path::new(new), look), moved);
                let base = adoption.s("base_revision");
                assert_eq!(
                    code(remove_worktree(head, new, adoption.s("old_revision"))),
                    "adopt_rollback_unverified"
                );
                assert!(Path::new(new).exists());
                assert_eq!(code(remove_worktree(head, new, base)), "done");
                assert!(!Path::new(new).exists());
            }
        }
    }

    struct Panes(String);
    impl Drop for Panes {
        fn drop(&mut self) {
            let _ = tmux(&self.0, &["kill-server"]);
        }
    }

    /// One dead worker gives way, and only while every other witness agrees.
    #[test]
    fn a_dead_worker_is_followed_only_when_nobody_else_has_a_claim() {
        if uid() != 0 {
            return;
        }
        let (temp, fields) = site();
        let dir = temp.path();
        let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
        let adoption = load(dir, &fields).unwrap();
        let panes = Panes(at("s"));
        tmux(
            &panes.0,
            &["-f", "/dev/null", "new-session", "-d", "sleep 60"],
        )
        .unwrap();
        sh(
            dir,
            "mkdir -m 755 fleet; mkdir relay; mkdir -m 700 relay/launches",
        );
        let (old, new) = ("a".repeat(64), "b".repeat(64));
        let profile = obj! { "HOME" => account_home().to_string_lossy().into_owned() };
        let head = format!("head-{}", &new[..8]);
        let ctx = obj! {
            "generation" => &*new, "head_id" => &*head, "socket" => &*panes.0, "ui" => obj! { "socket" => &*panes.0 },
            "head_worktree" => at("head"), "visible" => true, "profile" => profile.clone(),
        };
        let launch = "c".repeat(64);
        let receipt = obj! {
            "launch_id" => &*launch, "generation" => &*old, "head_id" => format!("head-{}", &old[..8]), "worker_id" => "w1",
            "task_id" => "T1", "worktree" => at("old"), "revision" => adoption.s("old_revision"), "execution" => "headless",
            "state" => "cli_started", "socket" => &*panes.0, "profile" => profile, "cli_pid" => 40_000_001,
            "bootstrap_pid" => 40_000_002,
        };
        let name = "peer-0123456789abcdef-members.json";
        let sum = sha256(b"damaged");
        let own = i64::from(std::process::id());
        let state = obj! { "messages" => arr![], "agents" => obj! { &*head => obj! {
            "expires" => now() + 300.0, "runtime_pid" => own, "runtime_start" => ledger::process_identity(own).unwrap().1,
        } } };
        let run = obj! { "run_id" => "r", "head_nodes" => ["n"], "tasks" => arr![obj! { "id" => "T1", "node" => "n" }] };
        let fence = obj! {
            "node" => "n", "generation" => &*old, "roster_name" => name, "roster_sha256" => &*sum,
            "authorized_by" => "operator", "authorized_at" => 1, "tasks" => ["T1", "T2"],
        };
        let task = |id: &str, number: i64, owner: &str| obj! { "id" => id, "number" => number, "owner" => owner, "status" => "pending" };
        let store = Ledger::new(&dir.join("relay/launches"), 2).unwrap();
        let config = obj! {
            "shared_login" => obj! { "machine" => "n" }, "workspace" => obj! { "root" => at(""), "primary" => "head" },
            "mcp" => obj! { "tmux" => obj! { "workspace" => obj! { "worktrees" => obj! {
                "root" => at("trees"), "base_repos" => [at("head")], "base_fallback" => at("none"),
            } } } },
        };
        let data = ctx.clone().with(&obj! {
            "task" => "recover-local:r", "worktree" => "auto", "offline_fence" => format!("{name}:{sum}:{new}"),
        });
        let none = || obj! {};
        // What to change, where, and what is then said.
        for (place, change, expected) in [
            ("", none(), "done"),
            (
                "receipt",
                obj! { "cli_pid" => own, "cli_start" => Json::Null },
                "adopt_receipt_not_reclaimable",
            ),
            (
                "receipt",
                obj! { "task_id" => "T9" },
                "adopt_receipt_not_reclaimable",
            ),
            (
                "receipt",
                obj! { "paused" => true },
                "adopt_old_receipt_fence_changed",
            ),
            (
                "receipt",
                obj! { "execution" => "interactive" },
                "adopt_old_receipt_fence_changed",
            ),
            (
                "receipt",
                obj! { "checkpoint_revision" => "x" },
                "adopt_old_receipt_fence_changed",
            ),
            (
                "second",
                obj! { "worker_id" => "w2", "task_id" => "T3" },
                "adopt_receipt_not_reclaimable",
            ),
            (
                "second",
                obj! { "current_task_id" => "T2" },
                "adopt_receipt_not_reclaimable",
            ),
            (
                "run",
                obj! { "run_id" => "other" },
                "fleet_assignment_mismatch",
            ),
            (
                "run",
                obj! { "tasks" => arr![obj! { "id" => "T1", "node" => "n", "owner" => "w3" }] },
                "fleet_assignment_mismatch",
            ),
            (
                "run",
                obj! { "tasks" => arr![obj! { "id" => "T4", "node" => "n" }] },
                "fleet_explicit_start_required",
            ),
            (
                "run",
                obj! { "head_nodes" => ["m"] },
                "fleet_head_node_unverified",
            ),
            (
                "state",
                obj! { "messages" => arr![obj! { "to" => "w1", "status" => "queued" }] },
                "legacy_recovery_lease_changed",
            ),
            (
                "head",
                obj! { "runtime_pid" => 1 },
                "legacy_recovery_lease_changed",
            ),
            (
                "head",
                obj! { "expires" => 1 },
                "legacy_recovery_lease_changed",
            ),
            (
                "head",
                obj! { "paused" => true },
                "legacy_recovery_lease_changed",
            ),
            (
                "claim",
                obj! { "owner" => "w9" },
                "adopt_canonical_claim_unverified",
            ),
            (
                "claim",
                obj! { "status" => "completed" },
                "adopt_canonical_claim_unverified",
            ),
            (
                "claim",
                obj! { "node" => "m" },
                "adopt_canonical_claim_unverified",
            ),
            (
                "roster",
                obj! { "text" => "other damage" },
                "offline_ps5_roster_changed",
            ),
            ("roster", obj! { "text" => Json::Null }, "done"),
            ("peer", none(), "legacy_recovery_peer_unverified"),
            (
                "fence",
                obj! { "authorized_by" => "head" },
                "offline_ps5_fence_unverified",
            ),
            (
                "fence",
                obj! { "tasks" => ["T1"] },
                "offline_ps5_fence_unverified",
            ),
            (
                "fence",
                obj! { "generation" => &*new },
                "offline_ps5_fence_unverified",
            ),
            ("open fence", none(), "offline_ps5_fence_unverified"),
            ("no fence", none(), "offline_ps5_fence_unavailable"),
            ("busy", none(), "fleet_explicit_start_required"),
        ] {
            let with = |here: &str, row: &Json| {
                if place == here {
                    row.clone().with(&change)
                } else {
                    row.clone()
                }
            };
            for file in fs::read_dir(&store.root).unwrap() {
                fs::remove_file(file.unwrap().path()).unwrap();
            }
            store.write(&with("receipt", &receipt)).unwrap();
            if place == "second" {
                let other = obj! { "launch_id" => "d".repeat(64), "task_id" => "T3", "worker_id" => "w3", "worktree" => "/w" };
                store.write(&other.with(&change)).unwrap();
            }
            let mut state = with("state", &state);
            if place == "head" {
                let agent = state
                    .at(&format!("agents.{head}"))
                    .unwrap()
                    .clone()
                    .with(&change);
                state.put("agents", obj! { &*head => agent });
            }
            save(
                &dir.join("relay/state.json"),
                &state.dumps(false, true),
                0o600,
            );
            save(
                &dir.join("fleet/tasks.json"),
                &with("run", &run).dumps(false, true),
                0o644,
            );
            let rows = [task("T1", 1, "w1"), with("claim", &task("T2", 2, "w2"))]
                .map(|row| row.dumps(false, true));
            fs::write(at("head/tasks.jsonl"), rows.join("\n")).unwrap();
            fs::write(
                at("head/TASKS.md"),
                "<!-- overrides:begin -->\n<!-- overrides:end -->",
            )
            .unwrap();
            let (roster, peer) = (
                dir.join("relay").join(name),
                dir.join("relay/peer-1-members.json"),
            );
            let _ = (fs::remove_file(&roster), fs::remove_file(&peer));
            let _ = fs::remove_file(dir.join("fences").join(name));
            let text = with("roster", &obj! { "text" => "damaged" });
            if let Some(text) = text.get("text").and_then(Json::as_str) {
                save(&roster, text, 0o600);
            }
            if place == "peer" {
                save(&peer, "damaged too", 0o600);
            }
            if place != "no fence" {
                let mode = if place == "open fence" { 0o640 } else { 0o600 };
                save(
                    &dir.join("fences").join(name),
                    &with("fence", &fence).dumps(false, true),
                    mode,
                );
            }
            let idle: fn() -> bool = if place == "busy" { || false } else { || true };
            let roots = Roots {
                adopt: dir.join("adopt"),
                fences: dir.join("fences"),
                fleet: dir.join("fleet"),
                idle,
            };
            let found = predecessor(&roots, &config, (&ctx, &store), &data, false, &adoption);
            if let Ok((prior, said)) = &found {
                assert_eq!((&**prior, said.s("adopt_old_task_id")), (&*launch, "T1"));
                assert_eq!(
                    said.at("adoption_provenance.worker_id")
                        .and_then(Json::as_str),
                    Some("w1")
                );
            }
            assert_eq!(code(found), expected, "{place} {change:?}");
            let held = predecessor(&roots, &config, (&ctx, &store), &data, true, &adoption);
            assert!(held.is_err(), "a collision is never passed");
        }
    }
}
