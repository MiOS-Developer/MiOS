// AI-hint: Tree hygiene checks: injected test fixtures left in tracked files, negative tests never invoked or never written, and tracked files that cannot be read.
// AI-related: usr/share/mios/mios.toml, tests/drift-gate-negatives.sh, automation/98-drift-checks.sh, src/mios-rs/mios-build/src/lib.rs
use super::support::{at, ssot, text_lossy, toml_file, tracked, tracked_modes, Check, Ctx, SSOT};
use regex::Regex;
use std::collections::{BTreeSet, VecDeque};
use std::io::{self, ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

pub const CHECKS: &[super::Named] = &[
    ("leaked-fixtures", leaked_fixtures),
    ("negatives-registered", |ctx| {
        negatives_registered(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
    ("tracked-readable", |ctx| {
        tracked_readable(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
];
pub const TOOLS: &[super::Tool] = &[];

/// Assembled, so that this file is not its own first finding.
const MARKER: &str = concat!("neg", "test");
/// What a test that hides a file renames it to.
const BACKUP_SUFFIXES: [&str; 8] = [
    ".bak",
    ".negbak",
    ".orig",
    ".rej",
    ".softtest.bak",
    ".neg-hidden",
    ".neg-bak",
    ".negtmp",
];
/// Files that may name the fixtures: the harness, the gate, and indexes that quote them.
const MARKER_ALLOWED: [&str; 8] = [
    "tests/drift-gate-negatives.sh",
    "tools/check-testhygiene.py",
    "automation/98-drift-checks.sh",
    "usr/share/mios/reference/manual-corpus.tsv",
    "automation/manifest.json",
    "tools/manifest.json",
    "specs/manifest.json",
    "root-manifest.json",
];

const HARNESS: &str = "tests/drift-gate-negatives.sh";
const GATE: &str = "automation/98-drift-checks.sh";

/// An I/O error in the words Python uses for it, keeping its kind.
fn os_error(e: &io::Error, path: &Path) -> io::Error {
    let code = e.raw_os_error().unwrap_or(0);
    let text = e.to_string();
    let why = text.split(" (os error").next().unwrap_or(&text);
    io::Error::new(
        e.kind(),
        format!("[Errno {code}] {why}: '{}'", path.display()),
    )
}

fn unix_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn leaked_fixtures(ctx: &Ctx) -> Check {
    let read = tracked(&ctx.root, &[]).and_then(|p| Ok((p, ssot_or_empty(&ctx.root)?)));
    let (paths, ssot) = match read {
        Ok(read) => read,
        Err(why) => return Check::cannot_run(why),
    };
    let Some(ceiling) = at(&ssot, "tests.max_leaked_fixtures") else {
        return Check::of(
            vec!["mios.toml has no [tests].max_leaked_fixtures -- an absent ceiling is a broken ratchet, not an open one".into()],
            "",
        );
    };
    let Some(limit) = ceiling.as_integer() else {
        return Check::cannot_run("[tests].max_leaked_fixtures is not an integer");
    };
    let mut leaks = Vec::new();
    for path in paths {
        if BACKUP_SUFFIXES.iter().any(|s| path.ends_with(s)) {
            leaks.push(format!(
                "{path}: a backup file is tracked; a negative test left it behind"
            ));
        }
        if MARKER_ALLOWED.contains(&path.as_str()) {
            continue;
        }
        let bytes = match std::fs::read(ctx.root.join(&path)) {
            Ok(bytes) => bytes,
            // Nothing to scan: a link to a directory, or a file tracked-readable reports.
            Err(e)
                // A name that is not UTF-8 arrives altered, so its absence proves nothing.
                if !path.contains('\u{FFFD}')
                    && matches!(
                        e.kind(),
                        ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::IsADirectory
                    ) =>
            {
                continue
            }
            Err(e) => return Check::cannot_run(format!("{path} cannot be scanned: {e}")),
        };
        let text: String = bytes.utf8_chunks().map(|c| c.valid()).collect();
        for (n, line) in unix_newlines(&text).split('\n').enumerate() {
            if line.contains(MARKER) {
                let shown: String = line.trim().chars().take(90).collect();
                leaks.push(format!(
                    "{path}:{}: carries an injected test fixture: {shown}",
                    n + 1
                ));
            }
        }
    }
    let count = leaks.len();
    let summary = format!("{count}/{limit} leaked fixture(s) in the tracked tree");
    if count as i64 <= limit {
        return Check::pass(summary);
    }
    if count > 20 {
        leaks.truncate(20);
        leaks.push(format!("... and {} more", count - 20));
    }
    leaks.push(format!("leaked fixtures {count} > ceiling {limit}"));
    Check::of(leaks, summary)
}

/// The vendor mios.toml, or an empty document where there is none.
fn ssot_or_empty(root: &Path) -> Result<toml::Value, String> {
    if root.join(SSOT).exists() {
        ssot(root)
    } else {
        Ok(toml::Value::Table(toml::Table::new()))
    }
}

fn negatives_registered(root: &Path) -> Result<Check, String> {
    let failed = |findings| Ok(Check::of(findings, ""));
    let read = |rel: &str| {
        let path = root.join(rel);
        text_lossy(&path)
            .map(|t| unix_newlines(&t))
            .map_err(|e| os_error(&e, &path))
    };
    let captures = |pattern: &str, text: &str| -> Result<Vec<String>, String> {
        let re = Regex::new(pattern).map_err(|e| e.to_string())?;
        Ok(re.captures_iter(text).map(|c| c[1].to_owned()).collect())
    };

    let harness = match read(HARNESS) {
        Ok(text) => text,
        Err(e) => return failed(vec![format!("{HARNESS} unreadable: {e}")]),
    };
    let defined: BTreeSet<_> = captures(r"(?m)^(test_[a-z0-9_]+)\(\)", &harness)?
        .into_iter()
        .collect();
    let mut invoked = captures(r"(?m)^\s*_run_test\s+(test_[a-z0-9_]+)\s*$", &harness)?;
    invoked.extend(captures(r"(?m)^\s*(test_[a-z0-9_]+)\s*$", &harness)?);
    let orphans: Vec<_> = defined.iter().filter(|t| !invoked.contains(t)).collect();
    if !orphans.is_empty() {
        let mut out =
            vec!["negative test(s) defined but never invoked -- coverage that is not:".to_owned()];
        out.extend(orphans.iter().take(15).map(|o| format!("  {o}")));
        if orphans.len() > 15 {
            out.push(format!("  ... and {} more", orphans.len() - 15));
        }
        return failed(out);
    }

    let unread = "cannot read the gate or [tests].max_checks_without_negative";
    let gate = match read(GATE) {
        Ok(text) => text,
        Err(e) => return failed(vec![format!("{unread}: {e}")]),
    };
    if let Err(e) = read(SSOT) {
        return failed(vec![format!("{unread}: {e}")]);
    }
    let ssot = ssot(root).map_err(|e| format!("{unread}: {e}"))?;
    let Some(tests) = ssot.get("tests") else {
        return failed(vec![format!("{unread}: 'tests'")]);
    };
    let Some(ceiling) = tests.get("max_checks_without_negative") else {
        return failed(vec![format!("{unread}: 'max_checks_without_negative'")]);
    };
    let ceiling = ceiling
        .as_integer()
        .ok_or("[tests].max_checks_without_negative is not an integer")?;

    let main = captures(r"(?ms)^main\(\) \{(.*?)^\}", &gate)?;
    let Some(body) = main.first() else {
        return failed(vec![format!(
            "could not locate main() in {GATE} -- the dispatch list is the subject"
        )]);
    };
    let dispatched = captures(
        r"(?m)^[ \t]*(?:_run_check[ \t]+)?(check_[a-z0-9_]+)[ \t]*$",
        body,
    )?;
    if dispatched.len() < 50 {
        return failed(vec![format!(
            "only {} dispatched checks parsed from main() -- the subject list is wrong",
            dispatched.len()
        )]);
    }
    let covered = captures(
        r#"(?:_neg_gate|\.sh"|"\$[A-Za-z_]\w*")[\s\\]+"?(check_[a-z0-9_]+)\b"#,
        &harness,
    )?;
    let uncovered: BTreeSet<_> = dispatched.iter().filter(|c| !covered.contains(c)).collect();
    let count = uncovered.len();
    if count as i64 > ceiling {
        let mut out = vec![format!(
            "drift checks with no negative test: {count} > ceiling {ceiling} (write one, then lower [tests].max_checks_without_negative)"
        )];
        out.extend(uncovered.iter().take(15).map(|c| format!("  {c}")));
        return failed(out);
    }
    Ok(Check::pass(format!(
        "{} negative test(s), all invoked; {count}/{ceiling} dispatched check(s) have none",
        defined.len()
    )))
}

fn tracked_readable(root: &Path) -> Result<Check, String> {
    let modes = tracked_modes(root)?;
    let root = &absolute(root).map_err(|e| format!("{}: {e}", root.display()))?;
    // A mask declares a disabled unit; its /dev/null is not content borrowed from the host.
    let mask = Regex::new(
        r"(?:^|/)(?:etc|usr/lib)/systemd/(?:system|user)/[^/]+\.(?:service|socket|target|timer|path|mount|automount|slice|scope|swap)$",
    )
    .map_err(|e| e.to_string())?;
    let (mut missing, mut unreadable) = (Vec::new(), Vec::new());
    let mut native = None;
    for (rel, mode) in &modes {
        match readable(root, rel, mode, &mask, &mut native) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {
                missing.push(format!("tracked but absent from the worktree: {rel}"));
            }
            Err(e) => unreadable.push(format!("tracked but unreadable: {rel} ({e})")),
        }
    }
    let total = missing.len() + unreadable.len();
    if total == 0 {
        return Ok(Check::pass("every tracked file is present and readable"));
    }
    missing.truncate(20);
    unreadable.truncate(20);
    missing.append(&mut unreadable);
    if total > 20 {
        missing.push(format!("... and {} more", total - 20));
    }
    missing.push(format!(
        "{total} tracked file(s) cannot be read, so every corpus-scanning gate silently drops them and still reports clean"
    ));
    Ok(Check::of(missing, ""))
}

/// Whether one tracked node can be read, following links as the image would. `native` is the
/// native catalog, read when the first link needs it.
fn readable(
    root: &Path,
    rel: &str,
    mode: &str,
    mask: &Regex,
    native: &mut Option<Result<BTreeSet<String>, String>>,
) -> io::Result<()> {
    if rel.chars().any(|c| c < ' ') {
        return Err(io::Error::other("control character in tracked source path"));
    }
    let link = mode == "120000";
    if link {
        let (dir, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        let node = rooted_resolve(root, dir, &BTreeSet::new())?.join(name);
        if !node.symlink_metadata()?.is_symlink() {
            return Err(io::Error::other(
                "tracked symlink was replaced by a non-link node",
            ));
        }
        if mask.is_match(rel) && node.read_link()? == Path::new("/dev/null") {
            return Ok(());
        }
    }
    let path = match rooted_resolve(root, rel, &BTreeSet::new()) {
        // Only a declared native output may be absent before the build.
        Err(e) if link && e.kind() == ErrorKind::NotFound => {
            return match native.get_or_insert_with(|| native_install_paths(root)) {
                Ok(paths) => rooted_resolve(root, rel, paths).map(|_| ()),
                Err(why) => Err(io::Error::other(why.clone())),
            };
        }
        resolved => resolved?,
    };
    let read = if path.is_dir() && (link || mode == "160000") {
        std::fs::read_dir(&path).and_then(|mut d| d.next().transpose().map(|_| ()))
    } else if path.is_file() {
        std::fs::File::open(&path).and_then(|mut f| f.read(&mut [0]).map(|_| ()))
    } else {
        return Err(io::Error::other(
            "tracked source target is not a regular file",
        ));
    };
    read.map_err(|e| os_error(&e, &path))
}

/// `path` made absolute, with `..` folded lexically.
fn absolute(path: &Path) -> io::Result<PathBuf> {
    let mut out = PathBuf::new();
    for part in std::path::absolute(path)?.components() {
        if part == Component::ParentDir {
            out.pop();
        } else {
            out.push(part);
        }
    }
    Ok(out)
}

/// Whether `text` is absolute inside the image, and its components.
fn image_path(root: &Path, text: &str) -> io::Result<(bool, VecDeque<String>)> {
    if text.chars().any(|c| c < ' ') {
        return Err(io::Error::other("control character in rooted path"));
    }
    let root = root.to_string_lossy();
    let text = match text.strip_prefix(&*root) {
        Some(rest) if root != "/" && (rest.is_empty() || rest.starts_with('/')) => rest,
        _ => text,
    };
    let parts = text.split('/').filter(|p| !p.is_empty() && *p != ".");
    Ok((text.starts_with('/'), parts.map(str::to_owned).collect()))
}

/// Resolves every link component of `path` inside `root`, never following a host path. A path
/// that is absent resolves only when it is one of `declared`; otherwise the error is NotFound.
fn rooted_resolve(root: &Path, path: &str, declared: &BTreeSet<String>) -> io::Result<PathBuf> {
    let (_, mut pending) = image_path(root, path)?;
    let mut here: Vec<String> = Vec::new();
    let mut followed = 0;
    while let Some(part) = pending.pop_front() {
        if part == ".." {
            if here.pop().is_none() {
                return Err(io::Error::other("symlink target escapes the checkout root"));
            }
            continue;
        }
        here.push(part);
        let node = root.join(here.join("/"));
        let kind = match node.symlink_metadata() {
            Ok(meta) => meta.file_type(),
            Err(e) => {
                let climbs = pending.iter().any(|p| p == "..");
                here.extend(pending);
                let tail = here.join("/");
                if e.kind() == ErrorKind::NotFound
                    && !climbs
                    && declared.contains(&format!("/{tail}"))
                {
                    return Ok(root.join(tail));
                }
                return Err(os_error(&e, &node));
            }
        };
        if kind.is_symlink() {
            followed += 1;
            if followed > 40 {
                return Err(io::Error::other("symlink cycle or excessive indirection"));
            }
            here.pop();
            let target = node.read_link().map_err(|e| os_error(&e, &node))?;
            let (from_root, mut target) = image_path(root, &target.to_string_lossy())?;
            target.append(&mut pending);
            pending = target;
            if from_root {
                here.clear();
            }
        } else if !pending.is_empty() && !kind.is_dir() {
            return Err(io::Error::new(
                ErrorKind::NotADirectory,
                node.display().to_string(),
            ));
        }
    }
    Ok(root.join(here.join("/")))
}

/// Image paths the native build installs; empty when the tree declares no native catalog.
fn native_install_paths(root: &Path) -> Result<BTreeSet<String>, String> {
    let policy = match rooted_resolve(root, SSOT, &BTreeSet::new()) {
        Ok(path) => path,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(e) => return Err(format!("cannot resolve native installation policy: {e}")),
    };
    let vendor =
        toml_file(&policy).map_err(|e| format!("cannot read native installation policy: {e}"))?;
    let Some(native) = at(&vendor, "build.native") else {
        return Ok(BTreeSet::new());
    };
    let failed = |e: String| format!("native installation metadata failed: {e}");
    let targets = mios_build::native_target_plan(root, "linux").map_err(failed)?;
    // The plan also reads the host layer, which must not move what the vendor policy installs.
    let layered = mios_resolver::resolve_projection(root).map_err(|e| failed(e.to_string()))?;
    for key in ["workspaces", "windows_only", "categories", "aliases"] {
        if native.get(key) != at(&layered, "build.native").and_then(|n| n.get(key)) {
            return Err(format!(
                "inconsistent native installation metadata: the host layer changes [build.native].{key}"
            ));
        }
    }
    let mut paths = BTreeSet::new();
    for target in targets {
        let public = target.expose_bin.then(|| "/usr/bin".to_owned());
        for dir in [target.install_dir]
            .into_iter()
            .chain(target.compat_dirs)
            .chain(public)
        {
            for name in std::iter::once(&target.binary).chain(&target.named_aliases) {
                paths.insert(format!("{dir}/{name}"));
            }
        }
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn write(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn link(root: &Path, rel: &str, target: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _ = std::fs::remove_file(&path);
        std::os::unix::fs::symlink(target, path).unwrap();
    }

    fn git(root: &Path, args: &[&str]) {
        let out = Command::new("git").arg("-C").arg(root).args(args).output();
        assert!(out.unwrap().status.success());
    }

    fn run(name: &str, root: &Path) -> Check {
        let check = CHECKS.iter().find(|c| c.0 == name).unwrap().1;
        check(&Ctx {
            root: root.to_owned(),
            args: Vec::new(),
        })
    }

    #[test]
    fn injected_fixtures_and_backups_count_against_the_ceiling() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git(root, &["init", "-q"]);
        write(root, SSOT, "[tests]\nmax_leaked_fixtures = 0\n");
        write(root, HARNESS, MARKER);
        write(root, "a.txt", "one\n");
        git(root, &["add", "-A"]);
        let clean = run("leaked-fixtures", root);
        assert_eq!(clean.summary, "0/0 leaked fixture(s) in the tracked tree");
        assert!(clean.findings.is_empty() && clean.cannot_run.is_none());

        write(root, "a.txt", &format!("one\r\n  # mios-{MARKER}-x  \n"));
        write(root, "b.orig", "");
        git(root, &["add", "-A"]);
        assert_eq!(
            run("leaked-fixtures", root).findings,
            [
                format!("a.txt:2: carries an injected test fixture: # mios-{MARKER}-x"),
                "b.orig: a backup file is tracked; a negative test left it behind".into(),
                "leaked fixtures 2 > ceiling 0".into(),
            ]
        );
        write(root, SSOT, "");
        assert!(run("leaked-fixtures", root).findings[0].contains("an absent ceiling"));
        std::fs::remove_dir_all(root.join(".git")).unwrap();
        assert!(run("leaked-fixtures", root).cannot_run.is_some());
    }

    #[test]
    fn every_negative_test_runs_and_enough_checks_have_one() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let checks: String = (10..60).map(|n| format!("    check_c{n}\n")).collect();
        write(root, GATE, &format!("main() {{\n{checks}}}\n"));
        write(root, SSOT, "[tests]\nmax_checks_without_negative = 49\n");
        let harness = "test_a() {\n    _neg_gate check_c10\n}\n_run_test test_a\n";
        write(root, HARNESS, harness);
        let clean = run("negatives-registered", root);
        assert_eq!(
            clean.summary,
            "1 negative test(s), all invoked; 49/49 dispatched check(s) have none"
        );
        assert!(clean.findings.is_empty() && clean.cannot_run.is_none());

        write(root, SSOT, "[tests]\nmax_checks_without_negative = 48\n");
        let over = run("negatives-registered", root).findings;
        assert_eq!(over.len(), 16);
        assert_eq!(over[0], "drift checks with no negative test: 49 > ceiling 48 (write one, then lower [tests].max_checks_without_negative)");
        assert_eq!(over[1], "  check_c11");

        write(root, HARNESS, &format!("{harness}test_b() {{\n:\n}}\n"));
        assert_eq!(
            run("negatives-registered", root).findings,
            [
                "negative test(s) defined but never invoked -- coverage that is not:",
                "  test_b"
            ]
        );
        write(root, HARNESS, harness);
        std::fs::remove_file(root.join(SSOT)).unwrap();
        let gone = run("negatives-registered", root).findings;
        assert!(gone[0]
            .starts_with("cannot read the gate or [tests].max_checks_without_negative: [Errno 2]"));
        std::fs::remove_file(root.join(HARNESS)).unwrap();
        let gone = run("negatives-registered", root).findings;
        assert!(gone[0].starts_with(&format!(
            "{HARNESS} unreadable: [Errno 2] No such file or directory: '"
        )));
    }

    #[test]
    fn tracked_nodes_are_read_inside_the_image_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git(root, &["init", "-q"]);
        write(root, "data/a.txt", "x");
        write(root, "plain.txt", "x");
        link(root, "dir", "data");
        link(root, "etc/systemd/system/off.service", "/dev/null");
        link(root, "from-root", "/data/a.txt");
        git(root, &["add", "-A"]);
        let clean = run("tracked-readable", root);
        assert_eq!(clean.summary, "every tracked file is present and readable");
        assert!(clean.findings.is_empty() && clean.cannot_run.is_none());

        std::fs::remove_file(root.join("plain.txt")).unwrap();
        link(root, "dir", "dir");
        link(root, "from-root", "/etc/passwd");
        link(root, "etc/systemd/system/off.service", "../../../../up");
        assert_eq!(
            run("tracked-readable", root).findings,
            [
                "tracked but absent from the worktree: from-root",
                "tracked but absent from the worktree: plain.txt",
                "tracked but unreadable: dir (symlink cycle or excessive indirection)",
                "tracked but unreadable: etc/systemd/system/off.service (symlink target escapes the checkout root)",
                "4 tracked file(s) cannot be read, so every corpus-scanning gate silently drops them and still reports clean",
            ]
        );
    }

    #[test]
    fn a_declared_output_resolves_while_absent_and_no_other_path_does() {
        let tmp = tempfile::tempdir().unwrap();
        let root = &absolute(tmp.path()).unwrap();
        link(root, "usr/libexec/mios/worker", "/usr/bin/worker");
        let declared = BTreeSet::from(["/usr/bin/worker".to_owned()]);
        let resolve = |d: &BTreeSet<String>| rooted_resolve(root, "usr/libexec/mios/worker", d);
        assert_eq!(resolve(&declared).unwrap(), root.join("usr/bin/worker"));
        let gone = resolve(&BTreeSet::new()).unwrap_err();
        assert_eq!(gone.kind(), ErrorKind::NotFound);
    }

    #[test]
    fn the_native_catalog_declares_linux_outputs_and_their_aliases_only() {
        let root = absolute(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")).unwrap();
        let paths = native_install_paths(&root).unwrap();
        for declared in [
            "/usr/bin/mios-gate",
            "/usr/libexec/mios/mios-gate",
            "/usr/bin/mios-build-tail",
        ] {
            assert!(paths.contains(declared), "{declared}");
        }
        assert!(!paths.contains("/usr/bin/mios-launch"));
        assert!(native_install_paths(Path::new("/nonexistent"))
            .unwrap()
            .is_empty());
    }
}
