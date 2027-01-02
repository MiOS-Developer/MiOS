// AI-hint: Proves that every check of the drift gate can fail: one row per planted fault, with the check that must go red and what it must say.
// AI-related: automation/98-drift-checks.sh, src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-gate/src/negative_coverage.rs
use crate::support::*;
use std::{
    collections::HashSet,
    error::Error,
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use tempfile::TempDir;

mod agent_plane;
mod build_and_images;
mod code_and_ratchets;
mod copies_and_registries;
mod docs_and_manual;
mod media_and_installers;
mod names_and_values;
mod network_and_access;
mod nodes_and_blades;
mod phases_and_steps;
mod ports_and_literals;
mod projections;
mod resolvers;
mod secrets_and_accounts;
mod tasks_and_registers;
mod units;
mod units_and_trust;
mod verbs_and_look;
mod versions_and_pins;
mod windows_and_shell;

const FAULTS: &[&[Fault]] = &[
    agent_plane::FAULTS,
    build_and_images::FAULTS,
    code_and_ratchets::FAULTS,
    copies_and_registries::FAULTS,
    docs_and_manual::FAULTS,
    media_and_installers::FAULTS,
    names_and_values::FAULTS,
    network_and_access::FAULTS,
    nodes_and_blades::FAULTS,
    phases_and_steps::FAULTS,
    ports_and_literals::FAULTS,
    projections::FAULTS,
    resolvers::FAULTS,
    secrets_and_accounts::FAULTS,
    tasks_and_registers::FAULTS,
    units::FAULTS,
    units_and_trust::FAULTS,
    verbs_and_look::FAULTS,
    versions_and_pins::FAULTS,
    windows_and_shell::FAULTS,
];
/// Faults that a row cannot express: they use [`Tree`] themselves. Name a case after the check it breaks.
const CASES: &[&[Case]] = &[
    agent_plane::CASES,
    build_and_images::CASES,
    code_and_ratchets::CASES,
    copies_and_registries::CASES,
    docs_and_manual::CASES,
    media_and_installers::CASES,
    names_and_values::CASES,
    network_and_access::CASES,
    nodes_and_blades::CASES,
    phases_and_steps::CASES,
    ports_and_literals::CASES,
    projections::CASES,
    resolvers::CASES,
    secrets_and_accounts::CASES,
    tasks_and_registers::CASES,
    units::CASES,
    units_and_trust::CASES,
    verbs_and_look::CASES,
    versions_and_pins::CASES,
    windows_and_shell::CASES,
];

const GATE: &str = "automation/98-drift-checks.sh";

/// One change to the tree. All but `Loose` and `Lost` are made before git's index is written.
pub enum Do {
    Write(&'static str, &'static str),
    /// Written with its executable bit.
    Program(&'static str, &'static str),
    Append(&'static str, &'static str),
    /// Every `.1` in the file becomes `.2`; it must be there.
    Swap(&'static str, &'static str, &'static str),
    /// A link at `.0` to `.1`.
    Link(&'static str, &'static str),
    /// The tree never had this path.
    Gone(&'static str),
    /// Written, but not tracked.
    Loose(&'static str, &'static str),
    /// Tracked, but missing from the worktree.
    Lost(&'static str),
    /// A variable for the gate; `<root>` is the tree.
    Env(&'static str, &'static str),
}
use Do::*;

/// What the check runs on. Prefer `Files`: it is quick, and nothing else in the repo can turn it red.
pub enum Base {
    /// Copies of these tracked files, and nothing else. The check must pass on them.
    Files(&'static [&'static str]),
    /// The whole checkout. A fault counts when the check says something it did not say before.
    Whole,
    /// The whole checkout after `mios-gen sync`.
    Rendered,
}

use Base::*;

/// The row's name, the changes, and every text the check must say. No text: the check must accept it.
pub type Row = (&'static str, &'static [Do], &'static [&'static str]);

pub struct Fault {
    /// The name main() of the gate starts it by.
    pub check: &'static str,
    pub base: Base,
    /// Made for every row, before its own changes, and for the clean run.
    pub setup: &'static [Do],
    pub rows: &'static [Row],
}

/// A tree of its own to break. For faults that a table row cannot express.
pub struct Tree {
    dir: TempDir,
    env: Vec<(&'static str, String)>,
}

impl Tree {
    pub fn new(base: &Base, changes: &[&[Do]]) -> Result<Tree, Box<dyn Error>> {
        let dir = match base {
            Base::Files(paths) => {
                let dir = tempfile::tempdir_in(scratch())?;
                paths.iter().try_for_each(|path| {
                    copy(&repo().join(path), &dir.path().join(path))
                        .map_err(|e| format!("{path}: {e}"))
                })?;
                dir
            }
            Base::Whole => linked(whole())?,
            Base::Rendered => linked(rendered())?,
        };
        let mut tree = Tree { dir, env: vec![] };
        let changes: Vec<&Do> = changes.iter().copied().flatten().collect();
        for change in &changes {
            tree.make(change, false)?;
        }
        if matches!(base, Base::Files(_)) {
            tree.git(&["init", "-q"])?;
        }
        tree.git(&["add", "-A", "-f"])?;
        for change in &changes {
            tree.make(change, true)?;
        }
        Ok(tree)
    }

    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    pub fn text(&self, path: &str) -> String {
        fs::read_to_string(self.root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    /// Replaces a file instead of changing it in place: a whole tree shares its files with the others.
    pub fn put(&self, path: &str, content: &str) -> Check {
        let path = self.root().join(path);
        let mode = fs::metadata(&path).map(|m| m.permissions()).ok();
        fs::remove_file(&path).ok();
        write(&path, content);
        mode.map_or(Ok(()), |mode| Ok(fs::set_permissions(&path, mode)?))
    }

    pub fn git(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        git(self.root(), args)
    }

    fn make(&mut self, change: &Do, after_index: bool) -> Check {
        if after_index != matches!(change, Loose(..) | Lost(_)) {
            return Ok(());
        }
        match change {
            Write(path, text) | Loose(path, text) => self.put(path, text)?,
            Program(path, text) => {
                self.put(path, text)?;
                fs::set_permissions(self.root().join(path), fs::Permissions::from_mode(0o755))?;
            }
            Append(path, text) => self.put(path, &(self.text(path) + text))?,
            Swap(path, old, new) => {
                let text = self.text(path);
                if !text.contains(old) {
                    return Err(format!("nothing to change: {path} has no {old:?}").into());
                }
                self.put(path, &text.replace(old, new))?;
            }
            Link(path, to) => {
                let path = self.root().join(path);
                fs::remove_file(&path).ok();
                fs::create_dir_all(path.parent().unwrap())?;
                symlink(to, path)?;
            }
            Gone(path) | Lost(path) => {
                let there = self.root().join(path);
                fs::remove_file(&there)
                    .or_else(|_| fs::remove_dir_all(&there))
                    .map_err(|e| format!("{path}: {e}"))?;
            }
            Env(name, value) => {
                let value = value.replace("<root>", &self.root().to_string_lossy());
                self.env.push((name, value));
            }
        }
        Ok(())
    }

    /// Runs one check of this checkout's gate on the tree. The exit code and all it said, the tree shown as `<root>`.
    pub fn gate(&self, check: &str) -> Result<Done, Box<dyn Error>> {
        let root = self.root();
        let mut run = run("bash").args([GATE, check]).limit(300);
        for name in [
            "MIOS_DRIFT_CHECK_ROOT",
            "MIOS_DRIFT_ROOT",
            "MIOS_TOML_ROOT",
            "MIOS_THEME_ROOT",
        ] {
            run = run.env(name, root);
        }
        run = run
            .env("MIOS_NATIVE_BIN_DIR", programs())
            .env("TMPDIR", scratch());
        for (name, value) in &self.env {
            run = run.env(name, value);
        }
        let mut done = run.done()?;
        let shown = root.to_string_lossy();
        done.out = (done.out + &done.err).replace(&*shown, "<root>");
        done.err.clear();
        // A row that hides the programs itself wants to read just that.
        let hidden = (self.env.iter()).any(|(name, _)| *name == "MIOS_NATIVE_BIN_DIR");
        if !hidden && done.out.contains("is not built") {
            skip(format!("{check} needs a program: {}", done.out))?;
        }
        Ok(done)
    }
}

fn git(root: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
    run("git")
        .args(["-C".as_ref(), root.as_os_str()])
        .args(args)
        .limit(300)
        .ok()
}

/// Commits everything in the tree.
fn commit(tree: &Tree) -> Check {
    tree.git(&["add", "-A", "-f"])?;
    let who = [
        "user.name=A",
        "user.email=a@localhost",
        "commit.gpgsign=false",
    ];
    let who: Vec<&str> = who.iter().flat_map(|set| ["-c", set]).collect();
    tree.git(&[&who[..], &["commit", "-qm", "a"]].concat())?;
    Ok(())
}

/// A copy with the same time, so that git need not read it again.
fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to.parent().unwrap())?;
    if let Ok(target) = fs::read_link(from) {
        return symlink(target, to);
    }
    fs::copy(from, to)?;
    fs::File::open(to)?.set_modified(fs::metadata(from)?.modified()?)
}

/// Where every tree of this run lives, until [`Scratch`] is dropped.
static SCRATCH: Mutex<Option<TempDir>> = Mutex::new(None);
fn scratch() -> PathBuf {
    let mut dir = SCRATCH.lock().unwrap();
    let dir = dir.get_or_insert_with(|| tempfile::tempdir().unwrap());
    dir.path().to_owned()
}
struct Scratch;
impl Drop for Scratch {
    fn drop(&mut self) {
        SCRATCH.lock().unwrap().take();
    }
}

/// A copy of the checkout as it is now, uncommitted changes included, made once.
fn whole() -> &'static Path {
    static COPY: OnceLock<PathBuf> = OnceLock::new();
    COPY.get_or_init(|| {
        let dir = &scratch().join("whole");
        fs::create_dir(dir).unwrap();
        let absolute = |what: &[&str]| {
            let asked = [&["rev-parse", "--path-format=absolute"], what].concat();
            PathBuf::from(git(repo(), &asked).unwrap().trim())
        };
        let (own, shared) = (dir.join(".git"), absolute(&["--git-common-dir"]));
        git(dir, &["init", "-q"]).unwrap();
        // Links to the same file share their change time, so git must not read anything into it.
        for (name, value) in [("core.trustctime", "false"), ("core.checkStat", "minimal")] {
            git(dir, &["config", name, value]).unwrap();
        }
        let objects = format!("{}\n", shared.join("objects").display());
        write(&own.join("objects/info/alternates"), &objects);
        if shared.join("shallow").is_file() {
            copy(&shared.join("shallow"), &own.join("shallow")).unwrap();
        }
        copy(&absolute(&["--git-path", "index"]), &own.join("index")).unwrap();
        // The ratchets compare with origin/main; here that is the commit the tree stands on.
        let head = git(repo(), &["rev-parse", "HEAD"]).unwrap();
        for name in ["HEAD", "refs/remotes/origin/main"] {
            git(dir, &["update-ref", name, head.trim()]).unwrap();
        }
        for path in files("") {
            let from = repo().join(path);
            if from.symlink_metadata().is_ok() {
                copy(&from, &dir.join(path)).unwrap();
            }
        }
        git(dir, &["add", "-A"]).unwrap();
        dir.clone()
    })
}

/// The whole checkout after `mios-gen sync`, made once.
fn rendered() -> &'static Path {
    static COPY: OnceLock<PathBuf> = OnceLock::new();
    COPY.get_or_init(|| {
        let dir = &scratch().join("rendered");
        let copied = run("cp").args(["-a".as_ref(), whole(), dir]).ok();
        copied.unwrap();
        let sync = run(programs().join("mios-gen"))
            .args(["sync", "--root"])
            .args([dir]);
        let sync = sync.dir(dir).env("MIOS_NATIVE_BIN_DIR", programs());
        sync.limit(600).ok().unwrap();
        git(dir, &["add", "-A", "-f"]).unwrap();
        dir.clone()
    })
}

/// A tree that shares its files with `from`.
fn linked(from: &Path) -> Result<TempDir, Box<dyn Error>> {
    let dir = tempfile::Builder::new()
        .prefix("fault")
        .tempdir_in(scratch())?;
    let from = format!("{}/.", from.display());
    run("cp").args(["-al", &from]).args([dir.path()]).ok()?;
    // Git writes these, so they are the tree's own.
    for own in ["index", "config", "HEAD"] {
        let own = dir.path().join(".git").join(own);
        let bytes = fs::read(&own)?;
        fs::remove_file(&own)?;
        fs::write(&own, bytes)?;
    }
    Ok(dir)
}

/// One folder with the newest build of every native program, for `MIOS_NATIVE_BIN_DIR`.
pub fn programs() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        if let Some(given) = std::env::var_os("MIOS_NATIVE_BIN_DIR") {
            return given.into();
        }
        let mut newest = std::collections::HashMap::new();
        for tree in ["src/mios-rs", "tools/native"] {
            for target in [
                "",
                "x86_64-unknown-linux-musl",
                "aarch64-unknown-linux-musl",
            ] {
                for profile in ["release", "debug"] {
                    let dir = repo().join(tree).join("target").join(target).join(profile);
                    for file in fs::read_dir(dir).into_iter().flatten().flatten() {
                        let Ok(about) = file.metadata() else { continue };
                        if !about.is_file() || about.permissions().mode() & 0o111 == 0 {
                            continue;
                        }
                        let built = about.modified().unwrap();
                        let best = newest
                            .entry(file.file_name())
                            .or_insert((built, file.path()));
                        if best.0 < built {
                            *best = (built, file.path());
                        }
                    }
                }
            }
        }
        let dir = scratch().join("programs");
        fs::create_dir(&dir).unwrap();
        for (name, (_, path)) in newest {
            symlink(path, dir.join(name)).unwrap();
        }
        dir
    })
}

/// What a check said, without the lines it says on every run.
fn lines(said: &str) -> HashSet<&str> {
    said.lines().map(str::trim).collect()
}

fn run_fault(fault: &Fault) -> Check {
    let clean = Tree::new(&fault.base, &[fault.setup])?.gate(fault.check)?;
    if matches!(fault.base, Base::Files(_)) && clean.code != 0 {
        return Err(format!(
            "red on a clean tree, so no fault proves anything:\n{}",
            clean.out
        )
        .into());
    }
    if fault.rows.is_empty() {
        return Err("no fault is planted".into());
    }
    let before = lines(&clean.out);
    let mut wrong = Vec::new();
    for (name, changes, says) in fault.rows {
        let why = match Tree::new(&fault.base, &[fault.setup, changes]) {
            Ok(tree) => judge(&tree.gate(fault.check)?, &before, clean.code, says),
            Err(e) => Some(e.to_string()),
        };
        wrong.extend(why.map(|why| format!("[{name}] {why}")));
    }
    match wrong.is_empty() {
        true => Ok(()),
        false => Err(wrong.join("\n").into()),
    }
}

/// Like a [`Fault`], on a tree whose generated files are rendered first: the committed ones may be older than mios.toml.
fn after_render(
    check: &str,
    files: &'static [&'static str],
    render: fn(&Tree) -> Check,
    rows: &[Row],
) -> Check {
    let tree = || -> Result<Tree, Box<dyn Error>> {
        let tree = Tree::new(&Files(files), &[])?;
        render(&tree)?;
        Ok(tree)
    };
    let clean = tree()?.gate(check)?;
    if clean.code != 0 {
        return Err(format!("red on a freshly rendered tree:\n{}", clean.out).into());
    }
    for (name, changes, says) in rows {
        let mut tree = tree()?;
        for change in *changes {
            tree.make(change, false)?;
        }
        if let Some(why) = judge(&tree.gate(check)?, &lines(&clean.out), 0, says) {
            return Err(format!("[{name}] {why}").into());
        }
    }
    Ok(())
}

/// Why the outcome of a row is not the wanted one.
fn judge(done: &Done, before: &HashSet<&str>, clean_code: i32, says: &[&str]) -> Option<String> {
    let new: Vec<&str> = lines(&done.out).difference(before).copied().collect();
    let new = new.join("\n");
    if says.is_empty() {
        return match clean_code {
            0 => (done.code != 0).then(|| format!("was refused:\n{}", done.out)),
            _ => new
                .contains("VIOLATION")
                .then(|| format!("was refused:\n{new}")),
        };
    }
    if done.code == 0 {
        return Some(format!("was accepted, expected: {says:?}\n{}", done.out));
    }
    let missing = says.iter().find(|text| !new.contains(**text))?;
    Some(format!("refused, but not for: {missing}\n{new}"))
}

/// What the table must not take for a proof.
fn only_the_right_refusal_counts() -> Check {
    const CHECK: &str = "check_fapolicyd_integrity";
    const CONF: &str = "usr/lib/fapolicyd/fapolicyd.conf";
    const SOUND: &[Do] = &[Write(CONF, "integrity = sha256\n")];
    const WEAK: &[Do] = &[Write(CONF, "integrity = size\n")];
    const WHY: &[&str] = &["must set integrity = sha256"];
    type Try = (&'static str, &'static [Do], &'static [Row], &'static str);
    let tries: [Try; 8] = [
        (CHECK, SOUND, &[("a", WEAK, WHY), ("b", SOUND, &[])], ""),
        (CHECK, SOUND, &[("a", SOUND, WHY)], "[a] was accepted"),
        (
            CHECK,
            SOUND,
            &[("a", WEAK, &["other"])],
            "refused, but not for: other",
        ),
        (CHECK, SOUND, &[("a", WEAK, &[])], "[a] was refused"),
        (CHECK, WEAK, &[("a", WEAK, WHY)], "red on a clean tree"),
        (CHECK, SOUND, &[], "no fault is planted"),
        (
            CHECK,
            SOUND,
            &[("a", &[Swap(CONF, "gone", "")], WHY)],
            "nothing to change",
        ),
        (
            "check_nope",
            SOUND,
            &[("a", WEAK, WHY)],
            "Unknown check function",
        ),
    ];
    for (check, setup, rows, why) in tries {
        let fault = Fault {
            check,
            base: Files(&[]),
            setup,
            rows,
        };
        match run_fault(&fault) {
            Ok(()) if why.is_empty() => {}
            Err(e) if !why.is_empty() => has(&e.to_string(), &[why])?,
            got => return Err(format!("{why:?}: {got:?}").into()),
        }
    }
    Ok(())
}

#[test]
fn faults() {
    type Job = Box<dyn Fn() -> Check + Sync>;
    let mut jobs: Vec<(&'static str, Job)> = Vec::new();
    for fault in FAULTS.iter().copied().flatten() {
        let first = fault.rows.first().map_or("", |row| row.0);
        let name = format!("{}: {first}", fault.check).leak();
        jobs.push((name, Box::new(move || run_fault(fault))));
    }
    for &(name, run) in CASES.iter().copied().flatten() {
        jobs.push((name, Box::new(run)));
    }
    jobs.push((
        "the table: only a refusal for the planted reason counts",
        Box::new(only_the_right_refusal_counts),
    ));
    let _trees = Scratch;
    table(&jobs);
}
