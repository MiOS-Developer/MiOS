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
    if defined.is_empty() {
        return failed(vec![format!(
            "{HARNESS} defines no negative test -- the subject of this check is missing"
        )]);
    }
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
    missing.append(&mut unreadable);
    missing.truncate(20);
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
    for key in [
        "workspaces",
        "windows_only",
        "categories",
        "aliases",
        "folded",
    ] {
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
        paths.extend(target.folded_links);
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::super::support::fixture::{none_differ, verify, Do, Do::*, Row};
    use super::*;

    #[test]
    fn leaks_unrun_tests_and_unreadable_files_are_named() {
        const LEAKS: &str = "leaked-fixtures";
        const NONE_ALLOWED: Do = Write(SSOT, "[tests]\nmax_leaked_fixtures = 0\n");
        const LEAK: Do = Write(
            "a.txt",
            concat!("one\r\n  # mios-", "neg", "test-x  \nthree\n"),
        );
        const A_LEAKS: &str = concat!(
            "a.txt:2: carries an injected test fixture: # mios-",
            "neg",
            "test-x"
        );
        let many: String = (0..22).map(|_| format!("{MARKER}\n")).collect();
        let mut many_leaks: Vec<_> = (1..=20)
            .map(|n| format!("a.txt:{n}: carries an injected test fixture: {MARKER}"))
            .collect();
        many_leaks.extend([
            "... and 2 more".into(),
            "leaked fixtures 22 > ceiling 0".into(),
        ]);
        let long_line = format!("{MARKER}{}", "x".repeat(200));
        let cut_line = format!(
            "a.txt:1: carries an injected test fixture: {}",
            &long_line[..90]
        );

        const NEGATIVES: &str = "negatives-registered";
        const TESTS: &str = "test_a() {\n    _neg_gate check_c10\n    bash \"x.sh\" check_c11\n    \"$GATE\" check_c12\n}\ntest_b() {\n    :\n}\n_run_test test_a\n    test_b\n";
        let calls: String = (10..60)
            .map(|n| format!("    {}check_c{n}\n", ["", "_run_check "][n % 2]))
            .collect();
        let gate = format!("main() {{\n{calls}}}\n");
        let (gate, uncalled) = (Write(GATE, &gate), format!("{TESTS}test_c() {{\n:\n}}\n"));
        let many_uncalled: String = (10..27).map(|n| format!("test_x{n}() {{\n")).collect();
        let mut many_orphans =
            vec!["negative test(s) defined but never invoked -- coverage that is not:".to_owned()];
        many_orphans.extend((10..25).map(|n| format!("  test_x{n}")));
        many_orphans.push("  ... and 2 more".into());
        let mut uncovered = vec!["drift checks with no negative test: 47 > ceiling 46 (write one, then lower [tests].max_checks_without_negative)".to_owned()];
        uncovered.extend((13..28).map(|n| format!("  check_c{n}")));
        const AT_47: Do = Write(SSOT, "[tests]\nmax_checks_without_negative = 47\n");

        const READABLE: &str = "tracked-readable";
        const ALL_READ: &str = "clean: every tracked file is present and readable";
        const ONE_GONE: &str = "1 tracked file(s) cannot be read, so every corpus-scanning gate silently drops them and still reports clean";
        const TREE: &[Do] = &[
            Write("data/a.txt", "x"),
            Write("plain.txt", "x"),
            Write("odd:part\\name.txt", "x"),
            Link("dir", "data"),
            Link("etc/systemd/system/off.service", "/dev/null"),
            Link("docs/overlay/usr/lib/systemd/user/off.socket", "/dev/null"),
            Link("from-root", "/data/a.txt"),
            Link("from-checkout", "<root>/data/a.txt"),
            Link("lib/up", "../data/a.txt"),
            Link("through-dir", "/dir/a.txt"),
            Link("odd", "/odd:part\\name.txt"),
        ];
        let long = "x".repeat(300);
        let long_error = format!("tracked but unreadable: etc/systemd/system/off.service ([Errno 36] File name too long: '<root>/etc/systemd/system/{long}')");
        let names: Vec<_> = (10..32).map(|n| format!("f{n}")).collect();
        let written: Vec<_> = names.iter().map(|n| Write(n, "x")).collect();
        let mut spoiled: Vec<_> = names.iter().map(|n| Remove(n)).collect();
        spoiled.push(Write("f10/x", ""));
        let mut many_gone: Vec<_> = names[1..21]
            .iter()
            .map(|n| format!("tracked but absent from the worktree: {n}"))
            .collect();
        many_gone.push("... and 2 more".into());
        many_gone.push(ONE_GONE.replacen('1', "22", 1));

        const NATIVE: &[Do] = &[
            Write(
                SSOT,
                r#"[build.native]
workspaces = ["tools/native"]
windows_only = ["win-only"]
[build.native.linux]
jobs = 1
targets = { x86_64 = "x86_64-unknown-linux-musl" }
linker = "rust-lld"
rustflags = ["-C", "target-feature=+crt-static"]
pie = { x86_64 = true }
[build.native.categories.cli]
binaries = ["tool"]
install_dir = "/usr/bin"
expose_bin = false
compat_dirs = ["/usr/libexec/mios"]
[build.native.categories.apps]
binaries = ["win-only"]
install_dir = "/usr/bin"
expose_bin = false
compat_dirs = []
[build.native.categories.services]
binaries = []
install_dir = "/usr/libexec/mios"
expose_bin = false
compat_dirs = []
[build.native.categories.daemons]
binaries = ["miosd", "inside"]
install_dir = "/usr/libexec/mios"
expose_bin = true
compat_dirs = []
[build.native.folded]
miosd = ["inside"]
[build.native.aliases.observe]
binary = "miosd"
command = "build-status"
platform = "linux"
"#,
            ),
            Write(
                "tools/native/Cargo.toml",
                r#"[package]
name = "fixture"
version = "0.0.0"
edition = "2021"
[workspace]
[[bin]]
name = "tool"
path = "main.rs"
[[bin]]
name = "win-only"
path = "main.rs"
[[bin]]
name = "miosd"
path = "main.rs"
[[bin]]
name = "inside"
path = "main.rs"
"#,
            ),
            Write(
                "tools/native/Cargo.lock",
                "version = 4\n\n[[package]]\nname = \"fixture\"\nversion = \"0.0.0\"\n",
            ),
            Write("tools/native/main.rs", "fn main() {}\n"),
            Link("bin/alias", "/usr/libexec/mios/observe"),
            Link("bin/daemon", "../usr/bin/miosd"),
            Link("bin/folded", "/usr/bin/inside"),
            Link("bin/tool", "/usr/libexec/mios/tool"),
        ];

        let rows: &[Row] = &[
            (
                "the harness may name its fixtures; links to directories hold none",
                LEAKS,
                &[&[
                    NONE_ALLOWED,
                    Write(HARNESS, MARKER),
                    Write("a.txt", "one\n"),
                    Write("data/b.txt", ""),
                    Link("dir", "data"),
                ]],
                &[Write("untracked.bak", MARKER)],
                &["clean: 0/0 leaked fixture(s) in the tracked tree"],
            ),
            (
                "an injected marker and a backup",
                LEAKS,
                &[&[NONE_ALLOWED, LEAK, Write("b.orig", "")]],
                &[],
                &[
                    A_LEAKS,
                    "b.orig: a backup file is tracked; a negative test left it behind",
                    "leaked fixtures 2 > ceiling 0",
                ],
            ),
            (
                "a marker split by a byte that is not text",
                LEAKS,
                &[&[
                    NONE_ALLOWED,
                    Bytes("a.bin", concat!("neg", "\u{1}", "test").as_bytes()),
                    Bytes("b.bin", b"neg\xfftest"),
                ]],
                &[],
                &[
                    concat!(
                        "b.bin:1: carries an injected test fixture: ",
                        "neg",
                        "test"
                    ),
                    "leaked fixtures 1 > ceiling 0",
                ],
            ),
            (
                "every name a hidden file is given",
                LEAKS,
                &[&[
                    NONE_ALLOWED,
                    Write("a.bak", ""),
                    Write("b.ps1.negbak", ""),
                    Write("c.rej", ""),
                    Write("d.softtest.bak", ""),
                    Write("e.md.neg-hidden", ""),
                    Write("f.neg-bak", ""),
                    Write("g.negtmp", ""),
                ]],
                &[],
                &[
                    "a.bak: a backup file is tracked; a negative test left it behind",
                    "b.ps1.negbak: a backup file is tracked; a negative test left it behind",
                    "c.rej: a backup file is tracked; a negative test left it behind",
                    "d.softtest.bak: a backup file is tracked; a negative test left it behind",
                    "e.md.neg-hidden: a backup file is tracked; a negative test left it behind",
                    "f.neg-bak: a backup file is tracked; a negative test left it behind",
                    "g.negtmp: a backup file is tracked; a negative test left it behind",
                    "leaked fixtures 7 > ceiling 0",
                ],
            ),
            (
                "the first twenty leaks are shown",
                LEAKS,
                &[&[NONE_ALLOWED, Write("a.txt", &many)]],
                &[],
                &many_leaks.iter().map(String::as_str).collect::<Vec<_>>(),
            ),
            (
                "a long line is cut",
                LEAKS,
                &[&[NONE_ALLOWED, Write("a.txt", &long_line)]],
                &[],
                &[&cut_line, "leaked fixtures 1 > ceiling 0"],
            ),
            (
                "leaks up to the ceiling",
                LEAKS,
                &[&[Write(SSOT, "[tests]\nmax_leaked_fixtures = 1\n"), LEAK]],
                &[],
                &["clean: 1/1 leaked fixture(s) in the tracked tree"],
            ),
            (
                "no ceiling on leaks",
                LEAKS,
                &[&[Write(SSOT, "")]],
                &[],
                &["mios.toml has no [tests].max_leaked_fixtures -- an absent ceiling is a broken ratchet, not an open one"],
            ),
            (
                "no mios.toml for the leaks",
                LEAKS,
                &[&[NONE_ALLOWED]],
                &[Remove(SSOT)],
                &["mios.toml has no [tests].max_leaked_fixtures -- an absent ceiling is a broken ratchet, not an open one"],
            ),
            (
                "a leak ceiling that is not a number",
                LEAKS,
                &[&[Write(SSOT, "[tests]\nmax_leaked_fixtures = \"0\"\n")]],
                &[],
                &["cannot run: [tests].max_leaked_fixtures is not an integer"],
            ),
            (
                "a file that cannot be scanned",
                LEAKS,
                &[&[NONE_ALLOWED, Link("loop", "loop")]],
                &[],
                &["cannot run: loop cannot be scanned: Too many levels of symbolic links (os error 40)"],
            ),
            (
                "no checkout to list",
                LEAKS,
                &[&[NONE_ALLOWED]],
                &[Remove(".git")],
                &["cannot run: git ls-files failed in <root> (exit 128): fatal: not a git repository*"],
            ),
            (
                "every test invoked, each way a check is covered",
                NEGATIVES,
                &[&[gate, AT_47, Write(HARNESS, TESTS)]],
                &[],
                &["clean: 2 negative test(s), all invoked; 47/47 dispatched check(s) have none"],
            ),
            (
                "more uncovered checks than the ceiling",
                NEGATIVES,
                &[&[gate, Write(SSOT, "[tests]\nmax_checks_without_negative = 46\n"), Write(HARNESS, TESTS)]],
                &[],
                &uncovered.iter().map(String::as_str).collect::<Vec<_>>(),
            ),
            (
                "a test nothing invokes",
                NEGATIVES,
                &[&[gate, AT_47, Write(HARNESS, &uncalled)]],
                &[],
                &[
                    "negative test(s) defined but never invoked -- coverage that is not:",
                    "  test_c",
                ],
            ),
            (
                "the first fifteen of them are shown",
                NEGATIVES,
                &[&[Write(HARNESS, &many_uncalled)]],
                &[],
                &many_orphans.iter().map(String::as_str).collect::<Vec<_>>(),
            ),
            (
                "a harness without a test",
                NEGATIVES,
                &[&[gate, Write(SSOT, "[tests]\nmax_checks_without_negative = 99\n"), Write(HARNESS, "")]],
                &[],
                &["tests/drift-gate-negatives.sh defines no negative test -- the subject of this check is missing"],
            ),
            (
                "no harness",
                NEGATIVES,
                &[&[gate, AT_47]],
                &[],
                &["tests/drift-gate-negatives.sh unreadable: [Errno 2] No such file or directory: '<root>/tests/drift-gate-negatives.sh'"],
            ),
            (
                "no gate",
                NEGATIVES,
                &[&[AT_47, Write(HARNESS, TESTS)]],
                &[],
                &["cannot read the gate or [tests].max_checks_without_negative: [Errno 2] No such file or directory: '<root>/automation/98-drift-checks.sh'"],
            ),
            (
                "no mios.toml for the ceiling",
                NEGATIVES,
                &[&[gate, Write(HARNESS, TESTS)]],
                &[],
                &["cannot read the gate or [tests].max_checks_without_negative: [Errno 2] No such file or directory: '<root>/usr/share/mios/mios.toml'"],
            ),
            (
                "no [tests]",
                NEGATIVES,
                &[&[gate, Write(SSOT, ""), Write(HARNESS, TESTS)]],
                &[],
                &["cannot read the gate or [tests].max_checks_without_negative: 'tests'"],
            ),
            (
                "no ceiling on uncovered checks",
                NEGATIVES,
                &[&[gate, Write(SSOT, "[tests]\n"), Write(HARNESS, TESTS)]],
                &[],
                &["cannot read the gate or [tests].max_checks_without_negative: 'max_checks_without_negative'"],
            ),
            (
                "that ceiling is not a number",
                NEGATIVES,
                &[&[gate, Write(SSOT, "[tests]\nmax_checks_without_negative = \"9\"\n"), Write(HARNESS, TESTS)]],
                &[],
                &["cannot run: [tests].max_checks_without_negative is not an integer"],
            ),
            (
                "a gate without main()",
                NEGATIVES,
                &[&[AT_47, Write(GATE, "check_a\n"), Write(HARNESS, TESTS)]],
                &[],
                &["could not locate main() in automation/98-drift-checks.sh -- the dispatch list is the subject"],
            ),
            (
                "a gate that dispatches next to nothing",
                NEGATIVES,
                &[&[AT_47, Write(GATE, "main() {\n    check_a\n    # check_b\n}\n"), Write(HARNESS, TESTS)]],
                &[],
                &["only 1 dispatched checks parsed from main() -- the subject list is wrong"],
            ),
            (
                "links resolve inside the image root, and a mask is no source",
                READABLE,
                &[TREE],
                &[],
                &[ALL_READ],
            ),
            (
                "a host path never stands in for a checkout one",
                READABLE,
                &[TREE],
                &[
                    Remove("plain.txt"),
                    Link("dir", "dir"),
                    Link("from-root", "/etc/passwd"),
                    Link("etc/systemd/system/off.service", "../../../../up"),
                    Remove("through-dir"),
                ],
                &[
                    "tracked but absent from the worktree: from-root",
                    "tracked but absent from the worktree: plain.txt",
                    "tracked but absent from the worktree: through-dir",
                    "tracked but unreadable: dir (symlink cycle or excessive indirection)",
                    "tracked but unreadable: etc/systemd/system/off.service (symlink target escapes the checkout root)",
                    "5 tracked file(s) cannot be read, so every corpus-scanning gate silently drops them and still reports clean",
                ],
            ),
            (
                "nodes of the wrong kind and links the system refuses",
                READABLE,
                &[TREE],
                &[
                    Remove("plain.txt"),
                    Write("plain.txt/x", ""),
                    Write("from-root", "x"),
                    Link("lib/up", "../data/a.txt/deeper"),
                    Link("etc/systemd/system/off.service", &long),
                ],
                &[
                    &long_error,
                    "tracked but unreadable: from-root (tracked symlink was replaced by a non-link node)",
                    "tracked but unreadable: lib/up (<root>/data/a.txt)",
                    "tracked but unreadable: plain.txt (tracked source target is not a regular file)",
                    "4 tracked file(s) cannot be read, so every corpus-scanning gate silently drops them and still reports clean",
                ],
            ),
            (
                "/dev/null outside a unit's own name, and a gap before ..",
                READABLE,
                &[&[
                    Write("data/a.txt", "x"),
                    Link("etc/systemd/system/m.service.wants/w.service", "/dev/null"),
                    Link("gap", "/missing/../data/a.txt"),
                    Link("usr/lib/mios/source.py", "/dev/null"),
                ]],
                &[],
                &[
                    "tracked but absent from the worktree: etc/systemd/system/m.service.wants/w.service",
                    "tracked but absent from the worktree: gap",
                    "tracked but absent from the worktree: usr/lib/mios/source.py",
                    "3 tracked file(s) cannot be read, so every corpus-scanning gate silently drops them and still reports clean",
                ],
            ),
            (
                "a control character in a name",
                READABLE,
                &[&[Write("a\nb", "x")]],
                &[],
                &["tracked but unreadable: a\nb (control character in tracked source path)", ONE_GONE],
            ),
            (
                "a submodule is a directory",
                READABLE,
                &[&[Write("a", "x")]],
                &[
                    Git(&["update-index", "--add", "--cacheinfo", "160000,1111111111111111111111111111111111111111,here"]),
                    Git(&["update-index", "--add", "--cacheinfo", "160000,1111111111111111111111111111111111111111,gone"]),
                    Write("here/x", ""),
                ],
                &["tracked but absent from the worktree: gone", ONE_GONE],
            ),
            (
                "the first twenty nodes are shown, absent ones before unreadable ones",
                READABLE,
                &[&written],
                &spoiled,
                &many_gone.iter().map(String::as_str).collect::<Vec<_>>(),
            ),
            (
                "a tree that is no checkout",
                READABLE,
                &[TREE],
                &[Remove(".git")],
                &["cannot run: tracked node root is not a Git checkout"],
            ),
            (
                "a checkout with nothing tracked",
                READABLE,
                &[],
                &[],
                &["cannot run: git listed no tracked nodes"],
            ),
            (
                "what the native build installs may be absent, aliases and folded programs too",
                READABLE,
                &[NATIVE],
                &[],
                &[ALL_READ],
            ),
            (
                "a link to anything else may not, nor may the link itself",
                READABLE,
                &[NATIVE, &[Link("bin/unknown", "/usr/bin/unknown"), Link("bin/windows", "/usr/bin/win-only")]],
                &[Remove("bin/tool")],
                &[
                    "tracked but absent from the worktree: bin/tool",
                    "tracked but absent from the worktree: bin/unknown",
                    "tracked but absent from the worktree: bin/windows",
                    "3 tracked file(s) cannot be read, so every corpus-scanning gate silently drops them and still reports clean",
                ],
            ),
            (
                "a tree without a native catalog declares nothing",
                READABLE,
                &[&[Write(SSOT, ""), Link("tool", "/usr/bin/tool")]],
                &[],
                &["tracked but absent from the worktree: tool", ONE_GONE],
            ),
            (
                "a policy that is not TOML",
                READABLE,
                &[&[Write(SSOT, "[build.native"), Link("tool", "/usr/bin/tool")]],
                &[],
                &["tracked but unreadable: tool (cannot read native installation policy: <root>/usr/share/mios/mios.toml: *", ONE_GONE],
            ),
            (
                "a policy the planner refuses",
                READABLE,
                &[&[Write(SSOT, "[build.native]\nworkspaces = []\ncategories = \"bad\"\n"), Link("tool", "/usr/bin/tool")]],
                &[],
                &["tracked but unreadable: tool (native installation metadata failed: *", ONE_GONE],
            ),
            (
                "a policy that cannot be resolved",
                READABLE,
                &[&[Link("usr/share/mios", "/usr/share/mios"), Link("tool", "/usr/bin/tool")]],
                &[],
                &[
                    "tracked but unreadable: tool (cannot resolve native installation policy: symlink cycle or excessive indirection)",
                    "tracked but unreadable: usr/share/mios (symlink cycle or excessive indirection)",
                    "2 tracked file(s) cannot be read, so every corpus-scanning gate silently drops them and still reports clean",
                ],
            ),
            (
                "a host layer that moves what the vendor policy installs",
                READABLE,
                &[NATIVE],
                &[
                    Remove("bin/alias"),
                    Remove("bin/daemon"),
                    Remove("bin/tool"),
                    Write("etc/mios/mios.toml", "[build.native]\nwindows_only = []\n"),
                ],
                &[
                    "tracked but absent from the worktree: bin/alias",
                    "tracked but absent from the worktree: bin/daemon",
                    "tracked but absent from the worktree: bin/tool",
                    "tracked but unreadable: bin/folded (inconsistent native installation metadata: the host layer changes [build.native].windows_only)",
                    "4 tracked file(s) cannot be read, so every corpus-scanning gate silently drops them and still reports clean",
                ],
            ),
            (
                "a host layer that unfolds a program",
                READABLE,
                &[NATIVE],
                &[Write("etc/mios/mios.toml", "[build.native.folded]\nmiosd = []\n")],
                &[
                    "tracked but unreadable: bin/alias (inconsistent native installation metadata: the host layer changes [build.native].folded)",
                    "tracked but unreadable: bin/daemon (inconsistent native installation metadata: the host layer changes [build.native].folded)",
                    "tracked but unreadable: bin/folded (inconsistent native installation metadata: the host layer changes [build.native].folded)",
                    "tracked but unreadable: bin/tool (inconsistent native installation metadata: the host layer changes [build.native].folded)",
                    "4 tracked file(s) cannot be read, so every corpus-scanning gate silently drops them and still reports clean",
                ],
            ),
        ];
        verify(CHECKS, rows);
    }

    #[test]
    fn the_shipped_catalog_and_the_image_root_are_read_as_installed() {
        let root = absolute(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")).unwrap();
        let paths = native_install_paths(&root).unwrap();
        let mut failed = Vec::new();
        for (path, declared) in [
            ("/usr/bin/mios-gate", true),
            ("/usr/libexec/mios/mios-gate", true),
            ("/usr/bin/mios-build-tail", true),
            ("/usr/bin/mios-resolver", true),
            ("/usr/bin/mios-launch", false),
        ] {
            if paths.contains(path) != declared {
                failed.push(format!("[{path}] declared: {}", !declared));
            }
        }
        // `/` is an image root like any other: nothing is stripped from a path below it.
        let target = "/usr/share/containers/systemd/core.container";
        let checkout = format!("/checkout{target}");
        let inside = image_path(Path::new("/checkout"), &checkout).unwrap();
        if image_path(Path::new("/"), target).unwrap() != inside {
            failed.push(format!("[/] {target} is not {inside:?}"));
        }
        none_differ(failed);
    }
}
