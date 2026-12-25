// AI-hint: Helper functions for running generator scripts and diffing against committed SSOT targets in clean environments.
// AI-related: automation/98-drift-checks.sh, src/mios-rs/miosd/src/drift/mod.rs

use super::{DriftCtx, Verdict};
use std::collections::BTreeSet;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// Compare a projection with what its committed shell renderer writes over it.
pub fn regen_and_diff_shell(
    ctx: &DriftCtx,
    script_relpath: &str,
    out_env: &str,
    target: &str,
) -> Verdict {
    if !ctx.root.join(script_relpath).is_file() {
        return Verdict::Fail(format!(
            "Renderer not found: {script_relpath} (registered by a drift check)"
        ));
    }
    regen_and_diff(ctx, script_relpath, out_env, target, false)
}

/// Compare a projection with what a registered native build phase writes.
pub fn regen_and_diff_phase(ctx: &DriftCtx, phase: &str, out_env: &str, target: &str) -> Verdict {
    regen_and_diff(ctx, phase, out_env, target, true)
}

fn regen_and_diff(
    ctx: &DriftCtx,
    renderer: &str,
    out_env: &str,
    target: &str,
    registered: bool,
) -> Verdict {
    let committed = ctx.root.join(target);
    if !committed.exists() {
        return Verdict::Fail(format!("Target artifact missing: {target}"));
    }
    // An all-empty projection matches an all-empty render byte for byte, yet
    // nothing was compared: zero non-empty committed files is could-not-run.
    if content_files(&committed) == 0 {
        return Verdict::Fail(format!(
            "{target}: no non-empty committed projection file to compare, so drift is unverifiable"
        ));
    }
    super::audit::verdict((|| {
        let scratch = Scratch::new()?;
        let out_path = if committed.is_dir() {
            scratch.path().to_owned()
        } else {
            scratch
                .path()
                .join(committed.file_name().unwrap_or_default())
        };
        // A shell renderer edits in place, so it starts from the committed
        // artifact. A native phase writes the whole artifact and starts from
        // nothing: seeded, one that wrote nothing would match itself.
        if !registered {
            if committed.is_dir() {
                copy_dir(&committed, &out_path)
            } else {
                fs::copy(&committed, &out_path).map(|_| ())
            }
            .map_err(|e| format!("Cannot seed scratch from {target}: {e}"))?;
        }

        // Both kinds render through the running miosd, never an older installed
        // one. A test's injected tool directory replaces it.
        let miosd = match &ctx.tool_dir {
            Some(dir) => dir.join("miosd"),
            None => env::current_exe()
                .map_err(|e| format!("Cannot resolve native phase dispatcher: {e}"))?,
        };
        let mut cmd = if registered {
            let mut command = Command::new(&miosd);
            command
                .args(["build-phase", "--root"])
                .arg(&ctx.root)
                .args(["--phase", renderer]);
            command
        } else {
            let mut command = Command::new("bash");
            command.arg(ctx.root.join(renderer));
            command
        };
        cmd.env_clear();
        if let Some(path) = env::var_os("PATH") {
            cmd.env("PATH", path);
        }
        let toml = ctx.root.join("usr/share/mios/mios.toml");
        let out = cmd
            .env("MIOS_TOML", &toml)
            .env("MIOS_VENDOR_TOML", &toml)
            .env("MIOS_ROOT", &ctx.root)
            .env("MIOS_MIOSD_BIN", &miosd)
            .env(out_env, &out_path)
            .output()
            .map_err(|e| format!("Failed to run {renderer}: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "Renderer {renderer} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let drifted = diff_tree(&committed, &out_path)
            .map_err(|e| format!("{target}: cannot compare the projection: {e}"))?;
        if drifted.is_empty() {
            Ok(format!("{target} matches the SSOT projection"))
        } else {
            Err(format!(
                "{target} drifted from mios.toml -- re-run {renderer}: {}",
                drifted.join(", ")
            ))
        }
    })())
}

/// A private directory of this process, removed when dropped.
pub(super) struct Scratch(PathBuf);

impl Scratch {
    pub(super) fn new() -> Result<Self, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let path = env::temp_dir().join(format!(
                "mios-drift-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                // Left behind by an earlier process of the same id.
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format!("Cannot create scratch dir: {e}")),
            }
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let to = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

/// Committed projection files (the file itself, or the files directly under the
/// directory, as diff_tree compares them) whose content is not blank.
fn content_files(committed: &Path) -> usize {
    let blank = |p: &Path| fs::read(p).map_or(true, |b| b.iter().all(u8::is_ascii_whitespace));
    if committed.is_file() {
        return usize::from(!blank(committed));
    }
    fs::read_dir(committed).map_or(0, |entries| {
        entries
            .flatten()
            .filter(|e| e.path().is_file() && !blank(&e.path()))
            .count()
    })
}

/// Names that differ in content, or that only one side holds. Line endings are
/// normalised: a Windows checkout and the Linux build must not read as drift.
fn diff_tree(committed: &Path, rendered: &Path) -> std::io::Result<Vec<String>> {
    fn norm(path: &Path) -> std::io::Result<Vec<u8>> {
        let bytes = fs::read(path)?;
        let lines: Vec<_> = bytes
            .split(|b| *b == b'\n')
            .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
            .collect();
        Ok(lines.join(&b'\n').trim_ascii_end().to_vec())
    }
    fn files(dir: &Path) -> std::io::Result<BTreeSet<OsString>> {
        let mut names = BTreeSet::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.path().is_file() {
                names.insert(entry.file_name());
            }
        }
        Ok(names)
    }
    let mut out = Vec::new();
    if committed.is_file() {
        let name = committed.file_name().unwrap_or_default().to_string_lossy();
        if !rendered.is_file() {
            out.push(format!("{name}: committed, but the renderer removes it"));
        } else if norm(committed)? != norm(rendered)? {
            out.push(name.into_owned());
        }
        return Ok(out);
    }
    let (have, want) = (files(committed)?, files(rendered)?);
    for name in have.union(&want) {
        let label = name.to_string_lossy();
        if !want.contains(name) {
            out.push(format!("{label}: committed, but the renderer removes it"));
        } else if !have.contains(name) {
            out.push(format!(
                "{label}: the renderer produces it, but it is not committed"
            ));
        } else if norm(&committed.join(name))? != norm(&rendered.join(name))? {
            out.push(label.into_owned());
        }
    }
    Ok(out)
}

/// Select an executable for the running platform, never a Windows PE on Linux.
pub fn resolve_native_generator(ctx: &DriftCtx, name: &str) -> Option<std::path::PathBuf> {
    let executable = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    if let Some(directory) = env::var_os("MIOS_NATIVE_BIN_DIR") {
        let path = std::path::PathBuf::from(directory).join(&executable);
        return path.is_file().then_some(path);
    }
    let mut candidates = ["tools/native/target/release", "tools/native/target/debug"]
        .map(|dir| ctx.root.join(dir).join(&executable))
        .to_vec();
    if cfg!(unix) {
        candidates.extend(
            ["/usr/bin", "/usr/libexec/mios"]
                .map(|dir| std::path::Path::new(dir).join(&executable)),
        );
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Compare all projections and restore all snapshots even when generation fails.
// No check calls the native variant yet; its comparison is covered by the tests below.
#[allow(dead_code)]
pub fn regen_and_compare_native(ctx: &DriftCtx, bin_name: &str, targets: &[&str]) -> Verdict {
    let Some(bin) = resolve_native_generator(ctx, bin_name) else {
        return Verdict::Fail(format!("native generator not built: {bin_name} -- build it: cd tools/native && cargo build -p {bin_name}"));
    };
    compare_native_run(ctx, &bin.display().to_string(), targets, || {
        let mut cmd = Command::new(&bin);
        cmd.env_clear().current_dir(&ctx.root);
        for key in ["PATH", "HOME", "USERPROFILE", "SystemRoot", "TEMP", "TMP"] {
            if let Some(value) = env::var_os(key) {
                cmd.env(key, value);
            }
        }
        cmd.env("MIOS_ROOT", &ctx.root)
            .env("MIOS_DRIFT_ROOT", &ctx.root);
        let output = cmd
            .output()
            .map_err(|e| format!("execute {}: {e}", bin.display()))?;
        if !output.status.success() {
            return Err(format!(
                "{} exited with error {}: {}",
                bin.display(),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(())
    })
}

#[allow(dead_code)]
fn compare_native_run(
    ctx: &DriftCtx,
    label: &str,
    targets: &[&str],
    generate: impl FnOnce() -> Result<(), String>,
) -> Verdict {
    if targets.is_empty() {
        return Verdict::Fail("native projection target set is empty".into());
    }
    let mut snapshots = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for target in targets {
        let relative = std::path::Path::new(target);
        if relative.is_absolute()
            || !seen.insert(target)
            || relative
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Verdict::Fail(format!("invalid or duplicate projection target {target}"));
        }
        let path = ctx.root.join(target);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_file() => m,
            Ok(_) => {
                return Verdict::Fail(format!("Target artifact {target} is not a regular file"))
            }
            Err(e) => return Verdict::Fail(format!("Target artifact {target} unreadable: {e}")),
        };
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) => return Verdict::Fail(format!("Target artifact {target} unreadable: {e}")),
        };
        snapshots.push((*target, path, bytes, metadata.permissions()));
    }
    let generated = generate();
    let after = snapshots
        .iter()
        .map(|(_, p, _, _)| fs::read(p))
        .collect::<Vec<_>>();
    let mut failures = Vec::new();
    // Attempt every restore; one failure must not prevent the others.
    for (target, path, bytes, permissions) in &snapshots {
        if let Err(e) =
            fs::write(path, bytes).and_then(|()| fs::set_permissions(path, permissions.clone()))
        {
            failures.push(format!("restore {target} failed: {e}"));
        }
    }
    if let Err(e) = generated {
        failures.push(e);
    }
    for ((target, _, before, _), result) in snapshots.iter().zip(after) {
        match result {
            Err(e) => failures.push(format!("read regenerated {target} failed: {e}")),
            Ok(now) if &now != before => failures.push(format!(
                "{target}: committed {} bytes, generator renders {}",
                before.len(),
                now.len()
            )),
            Ok(_) => {}
        }
    }
    if !failures.is_empty() {
        return Verdict::Fail(format!("{label} projection verification failed: {}; run tools/sync-generated.sh for stale projections", failures.join("; ")));
    }
    Verdict::Pass(format!(
        "{} projection(s) match what {label} renders ({} bytes total)",
        snapshots.len(),
        snapshots.iter().map(|(_, _, b, _)| b.len()).sum::<usize>()
    ))
}

/// Table fixtures shared by the drift modules' tests.
#[cfg(all(test, unix))]
pub(super) mod testkit {
    // Test code: unwrap() is the intended failure mode -- a panic here IS the
    // assertion. Scoped to this module so production unwraps stay lint errors.
    #![allow(clippy::unwrap_used)]

    use super::super::{Check, DriftCtx, Verdict};
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use tempfile::TempDir;

    /// Injected stand-in tools live here in a fixture tree.
    pub const TOOLS: &str = "stubs";

    /// (path, new content); `None` removes the path.
    pub type Edit<'a> = (&'a str, Option<&'a str>);

    /// (case name, change planted, exact verdict).
    pub type Row<'a> = (&'a str, &'a [Edit<'a>], &'a str);

    pub fn put(root: &Path, (rel, body): Edit) {
        let path = root.join(rel);
        let Some(body) = body else {
            if path.is_dir() {
                fs::remove_dir_all(path).unwrap();
            } else {
                fs::remove_file(path).unwrap();
            }
            return;
        };
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        if body.starts_with("#!/bin/sh") {
            // Installed by a child: a concurrently forked test process must not
            // hold the program open for writing while it is executed.
            let source = path.with_extension("source");
            fs::write(&source, body).unwrap();
            let done = Command::new("install")
                .args(["-m", "755"])
                .args([&source, &path])
                .status()
                .unwrap();
            assert!(done.success(), "install {rel}: {done}");
            fs::remove_file(source).unwrap();
        } else {
            fs::write(path, body).unwrap();
        }
    }

    pub fn tree(files: &[Edit]) -> (TempDir, DriftCtx) {
        let temp = tempfile::tempdir().unwrap();
        for file in files {
            put(temp.path(), *file);
        }
        let ctx = DriftCtx {
            root: temp.path().into(),
            soft: false,
            in_image: false,
            git_ok: false,
            incomplete_tree: false,
            tool_dir: Some(temp.path().join(TOOLS)),
        };
        (temp, ctx)
    }

    /// The verdict as printed, with the fixture root and the operating system's
    /// error texts replaced by stable words.
    pub fn text(verdict: &Verdict, root: &Path) -> String {
        let text = verdict
            .to_string()
            .replace(&*root.to_string_lossy(), "ROOT");
        regex::Regex::new(r"[A-Z][^:;\n]*\(os error \d+\)")
            .unwrap()
            .replace_all(&text, "OS ERROR")
            .into_owned()
    }

    /// Collects every row that missed, so one run names all of them.
    #[derive(Default)]
    pub struct Misses(Vec<String>);

    impl Misses {
        pub fn check(&mut self, row: &str, got: &str, want: &str) {
            if got != want {
                self.0
                    .push(format!("{row}:\n  got:  {got}\n  want: {want}"));
            }
        }

        /// Run a registered check on a fresh copy of `base` for every row.
        pub fn run(&mut self, check: &dyn Check, base: &[Edit], rows: &[Row]) {
            for (name, edits, want) in rows {
                let (temp, ctx) = tree(base);
                for edit in *edits {
                    put(temp.path(), *edit);
                }
                let got = text(&check.run(&ctx), temp.path());
                self.check(&format!("{} / {name}", check.id()), &got, want);
            }
        }

        pub fn finish(self) {
            assert!(
                self.0.is_empty(),
                "{} row(s) failed\n{}",
                self.0.len(),
                self.0.join("\n")
            );
        }
    }

    /// A test function with one table.
    pub fn run_rows(check: &dyn Check, base: &[Edit], rows: &[Row]) {
        let mut misses = Misses::default();
        misses.run(check, base, rows);
        misses.finish();
    }
}

#[cfg(all(test, unix))]
mod tests {
    // Test code: unwrap() is the intended failure mode -- a panic here IS the
    // assertion. Scoped to this module so production unwraps stay lint errors.
    #![allow(clippy::unwrap_used)]

    use super::testkit::{put, text, tree, Edit, Misses};
    use super::*;

    /// Every target is restored whatever the generator did, and a target set
    /// that cannot be snapshotted stops the run before the generator starts.
    #[test]
    fn native_comparison_reports_drift_and_restores_every_target() {
        type Generate = fn(&Path) -> Result<(), String>;
        let clean: Generate = |_| Ok(());
        /// Name, edits, targets, generator, whether it may run, verdict.
        type Case<'a> = (
            &'a str,
            &'a [Edit<'a>],
            &'a [&'a str],
            Generate,
            bool,
            &'a str,
        );
        let rows: [Case; 11] = [
            ("clean", &[], &["a", "b"], clean, true,
             "[PASS] 2 projection(s) match what fixture renders (14 bytes total)"),
            ("both targets stale", &[], &["a", "b"], |root| {
                fs::write(root.join("a"), b"changed").unwrap();
                fs::write(root.join("b"), b"also changed").unwrap();
                Ok(())
            }, true, "[FAIL] fixture projection verification failed: a: committed 8 bytes, generator renders 7; b: committed 6 bytes, generator renders 12; run tools/sync-generated.sh for stale projections"),
            ("generator fails after partial output", &[], &["a", "b"], |root| {
                fs::write(root.join("a"), b"partial output").unwrap();
                Err("planted generator failure".into())
            }, true, "[FAIL] fixture projection verification failed: planted generator failure; a: committed 8 bytes, generator renders 14; run tools/sync-generated.sh for stale projections"),
            ("a removed target does not match an empty original", &[("a", Some(""))], &["a"], |root| {
                fs::remove_file(root.join("a")).unwrap();
                Ok(())
            }, true, "[FAIL] fixture projection verification failed: read regenerated a failed: OS ERROR; run tools/sync-generated.sh for stale projections"),
            ("one failed restore does not stop the others", &[], &["a", "b"], |root| {
                fs::remove_file(root.join("a")).unwrap();
                fs::create_dir(root.join("a")).unwrap();
                fs::write(root.join("b"), b"modified").unwrap();
                Ok(())
            }, true, "[FAIL] fixture projection verification failed: restore a failed: OS ERROR; read regenerated a failed: OS ERROR; b: committed 6 bytes, generator renders 8; run tools/sync-generated.sh for stale projections"),
            ("empty target set", &[], &[], clean, false,
             "[FAIL] native projection target set is empty"),
            ("target listed twice", &[], &["a", "a"], clean, false,
             "[FAIL] invalid or duplicate projection target a"),
            ("target outside the root", &[], &["../a"], clean, false,
             "[FAIL] invalid or duplicate projection target ../a"),
            ("absolute target", &[], &["/a"], clean, false,
             "[FAIL] invalid or duplicate projection target /a"),
            ("target missing", &[("a", None)], &["a"], clean, false,
             "[FAIL] Target artifact a unreadable: OS ERROR"),
            ("target is a directory", &[("a", None), ("a/x", Some(""))], &["a"], clean, false,
             "[FAIL] Target artifact a is not a regular file"),
        ];
        let mut misses = Misses::default();
        for (name, edits, targets, generate, runs, want) in rows {
            let (temp, ctx) = tree(&[("a", Some("original")), ("b", Some("second"))]);
            let root = temp.path();
            for edit in edits {
                put(root, *edit);
            }
            let read = |file: &str| {
                fs::read_to_string(root.join(file)).unwrap_or_else(|_| "<unreadable>".into())
            };
            let before = [read("a"), read("b")].join("|");
            let ran = std::cell::Cell::new(false);
            let verdict = compare_native_run(&ctx, "fixture", targets, || {
                ran.set(true);
                generate(root)
            });
            misses.check(name, &text(&verdict, root), want);
            misses.check(
                name,
                &format!("generator ran: {}", ran.get()),
                &format!("generator ran: {runs}"),
            );
            let restored = if name.starts_with("one failed restore") {
                "<unreadable>|second".to_owned()
            } else {
                before
            };
            misses.check(name, &[read("a"), read("b")].join("|"), &restored);
        }
        misses.finish();
    }

    /// `$OUT` is the scratch copy a renderer writes; a phase is dispatched
    /// through the injected miosd and starts from an empty scratch.
    #[test]
    fn a_projection_must_equal_a_fresh_render() {
        const FILE: Edit = ("a.txt", Some("line 1\nline 2\n"));
        const CONF: Edit = ("out/other.conf", Some("a=1\n"));
        const UNIT: Edit = ("out/unit.service", Some("ExecStart=/bin/true"));
        const DRIFT: &str = "drifted from mios.toml -- re-run render.sh";
        /// Name, edits, target, whether it is a phase, renderer body, verdict.
        type Case<'a> = (&'a str, &'a [Edit<'a>], &'a str, bool, &'a str, String);
        let rows: [Case; 17] = [
            ("all-empty projection", &[("out/00.toml", Some(""))], "out", false, ":",
             "[FAIL] out: no non-empty committed projection file to compare, so drift is unverifiable".into()),
            ("blank projection file", &[("a.txt", Some(" \n"))], "a.txt", false, ":",
             "[FAIL] a.txt: no non-empty committed projection file to compare, so drift is unverifiable".into()),
            ("projection missing", &[], "out", false, ":",
             "[FAIL] Target artifact missing: out".into()),
            ("renderer missing", &[FILE, ("render.sh", None)], "a.txt", false, ":",
             "[FAIL] Renderer not found: render.sh (registered by a drift check)".into()),
            ("renderer fails", &[FILE], "a.txt", false, "echo boom >&2; exit 3",
             "[FAIL] Renderer render.sh failed: boom".into()),
            ("in-place renderer has nothing to change", &[CONF], "out", false, ":",
             "[PASS] out matches the SSOT projection".into()),
            ("only line endings differ", &[("a.txt", Some("line 1\r\nline 2\n"))], "a.txt", false,
             r"printf 'line 1\nline 2\n' > $OUT", "[PASS] a.txt matches the SSOT projection".into()),
            ("one file drifted", &[FILE], "a.txt", false, r"printf 'line 1\nline DIFFERENT\n' > $OUT",
             format!("[FAIL] a.txt {DRIFT}: a.txt")),
            ("one file of a directory drifted", &[UNIT, CONF], "out", false, "echo a=2 > $OUT/other.conf",
             format!("[FAIL] out {DRIFT}: other.conf")),
            ("bytes that are not text drifted", &[FILE], "a.txt", false,
             r"printf '\377\n' > $OUT; printf '\376\n' > $MIOS_ROOT/a.txt", format!("[FAIL] a.txt {DRIFT}: a.txt")),
            ("rendered file never committed", &[CONF], "out", false, "echo b=1 > $OUT/new.conf",
             format!("[FAIL] out {DRIFT}: new.conf: the renderer produces it, but it is not committed")),
            ("committed file no longer rendered", &[UNIT, CONF], "out", false, "rm $OUT/other.conf",
             format!("[FAIL] out {DRIFT}: other.conf: committed, but the renderer removes it")),
            ("phase renders the same", &[FILE], "a.txt", true, r"printf 'line 1\nline 2\n' > $OUT",
             "[PASS] a.txt matches the SSOT projection".into()),
            ("phase renders something else", &[UNIT, CONF], "out", true,
             "echo a=2 > $OUT/other.conf; echo ExecStart=/bin/true > $OUT/unit.service",
             format!("[FAIL] out {DRIFT}: other.conf")),
            ("phase writes no file", &[FILE], "a.txt", true, ":",
             format!("[FAIL] a.txt {DRIFT}: a.txt: committed, but the renderer removes it")),
            ("phase writes nothing into a directory", &[CONF], "out", true, ":",
             format!("[FAIL] out {DRIFT}: other.conf: committed, but the renderer removes it")),
            ("phase dispatcher missing", &[FILE, ("stubs/miosd", None)], "a.txt", true, ":",
             "[FAIL] Failed to run render.sh: OS ERROR".into()),
        ];
        let mut misses = Misses::default();
        for (name, edits, target, phase, renderer, want) in rows {
            let miosd = format!("#!/bin/sh\n[ \"$*\" = \"build-phase --root $MIOS_ROOT --phase render.sh\" ] || exit 64\n{renderer}\n");
            let (temp, ctx) = tree(&[("render.sh", Some(renderer)), ("stubs/miosd", Some(&miosd))]);
            for edit in edits {
                put(temp.path(), *edit);
            }
            let compare = if phase {
                regen_and_diff_phase
            } else {
                regen_and_diff_shell
            };
            let verdict = compare(&ctx, "render.sh", "OUT", target);
            misses.check(name, &text(&verdict, temp.path()), &want);
        }
        misses.finish();
    }
}
