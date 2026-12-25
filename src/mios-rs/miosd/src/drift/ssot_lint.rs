// AI-hint: SSOT lint checks: the gate script and native mios-ssot-lint agree, and the linter names a planted orphan.
// AI-related: tools/native/mios-ssot-lint, automation/97-ssot-lint.sh

use super::{Check, DriftCtx, Verdict};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

pub struct SSOTLintEquivalenceCheck;
impl Check for SSOTLintEquivalenceCheck {
    fn id(&self) -> &'static str {
        "check_ssot_lint_equivalence"
    }
    fn describe(&self) -> &'static str {
        "Assert native mios-ssot-lint matches 97-ssot-lint.sh and still names a planted orphan"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        check(ctx, std::env::var_os("MIOS_SSOT_LINT_BIN"))
    }
}

fn check(ctx: &DriftCtx, override_path: Option<OsString>) -> Verdict {
    super::audit::verdict(native_lint(ctx, override_path).and_then(|native| {
        let agreed = equivalence(ctx, &native)?;
        still_detects_orphans(ctx, &native)?;
        Ok(format!("{agreed}; it names a planted orphan placeholder"))
    }))
}

const LEGACY_LINT: &str = "automation/97-ssot-lint.sh";

/// Same resolution as `audit::native`: the `MIOS_SSOT_LINT_BIN` override alone
/// when set, else the release/install locations. Absent is a Fail: the legacy
/// skip-unless-CI is how the twin could go unbuilt and still read as equivalent.
fn native_lint(ctx: &DriftCtx, override_path: Option<OsString>) -> Result<PathBuf, String> {
    let filename = format!("mios-ssot-lint{}", std::env::consts::EXE_SUFFIX);
    let mut candidates = Vec::<PathBuf>::new();
    if let Some(path) = override_path {
        candidates.push(path.into());
    } else {
        for directory in [
            "tools/native/target/release",
            "src/mios-rs/target/release",
            "usr/bin",
            "usr/libexec/mios",
        ] {
            candidates.push(ctx.root.join(directory).join(&filename));
        }
        if let Some(parent) = std::env::current_exe()
            .ok()
            .as_deref()
            .and_then(Path::parent)
        {
            candidates.push(parent.join(&filename));
        }
        candidates.push(Path::new("/usr/bin").join(&filename));
        candidates.push(Path::new("/usr/libexec/mios").join(&filename));
    }
    candidates.into_iter().find(|path| path.is_file()).ok_or_else(|| {
        format!("required native mios-ssot-lint unavailable (set MIOS_SSOT_LINT_BIN or install the SSOT release catalog), so its equivalence to {LEGACY_LINT} is unverified")
    })
}

/// Both lints run against the same root, stdout and stderr merged as `2>&1`
/// does, and must agree on exit code and on output once root spellings are
/// normalised. Agreement is the property: a lint that fails identically in both
/// languages is still equivalent (97-ssot-lint is gated on its own).
fn equivalence(ctx: &DriftCtx, native: &Path) -> super::audit::Audit {
    let script = ctx.root.join(LEGACY_LINT);
    if !script.is_file() {
        return Err(format!(
            "{LEGACY_LINT} is missing, so mios-ssot-lint has nothing to be equivalent to"
        ));
    }
    let mut legacy = Command::new("bash");
    legacy.arg(&script);
    let (bash_status, bash_output) =
        merged(legacy, &ctx.root).map_err(|e| format!("bash {LEGACY_LINT}: {e}"))?;
    let (rust_status, rust_output) = merged(Command::new(native), &ctx.root)
        .map_err(|e| format!("{}: {e}", native.display()))?;
    let (bash_code, rust_code) = match (bash_status.code(), rust_status.code()) {
        (Some(bash), Some(rust)) => (bash, rust),
        _ => return Err(format!("a lint was killed by a signal (bash {LEGACY_LINT} {bash_status}, mios-ssot-lint {rust_status})")),
    };
    if bash_code != rust_code {
        return Err(format!("mios-ssot-lint exit code ({rust_code}) differs from bash {LEGACY_LINT} ({bash_code})\n--- bash\n{bash_output}\n--- mios-ssot-lint\n{rust_output}"));
    }
    let (bash_lines, rust_lines) = (
        normalize(&bash_output, &ctx.root),
        normalize(&rust_output, &ctx.root),
    );
    if bash_lines != rust_lines {
        let (bash, rust): (Vec<_>, Vec<_>) =
            (bash_lines.lines().collect(), rust_lines.lines().collect());
        let line = bash
            .iter()
            .zip(&rust)
            .position(|(a, b)| a != b)
            .unwrap_or(bash.len().min(rust.len()));
        return Err(format!(
            "mios-ssot-lint output differs from bash {LEGACY_LINT} (exit codes both {bash_code}); first difference at output line {}:\n  bash: {}\n  rust: {}",
            line + 1,
            bash.get(line).unwrap_or(&"<end of output>"),
            rust.get(line).unwrap_or(&"<end of output>")
        ));
    }
    Ok(format!(
        "mios-ssot-lint ({}) byte-identical to bash {LEGACY_LINT} after root normalisation: exit {bash_code}, {} line(s)",
        native.display(),
        bash_lines.lines().count()
    ))
}

/// The gate script runs the native linter, so agreement alone cannot tell a
/// working linter from one that reports nothing. A Quadlet placeholder no SSOT
/// tier emits goes into a private copy of the linter's inputs, never into the
/// tree under test, and the linter must refuse it by name.
fn still_detects_orphans(ctx: &DriftCtx, native: &Path) -> Result<(), String> {
    const UNITS: &str = "usr/share/containers/systemd";
    let scratch = super::regen::Scratch::new()?;
    let copied = |path: &str, result: std::io::Result<()>| {
        result.map_err(|e| format!("{path}: cannot copy a lint input: {e}"))
    };
    for file in [
        "tools/lib/userenv.sh",
        "usr/share/mios/reference/env-baseline.txt",
    ] {
        let to = scratch.path().join(file);
        copied(
            file,
            to.parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::copy(ctx.root.join(file), &to).map(|_| ())),
        )?;
    }
    let units = scratch.path().join(UNITS);
    copied(UNITS, super::regen::copy_dir(&ctx.root.join(UNITS), &units))?;
    // Assembled so that no scan of this source reads it as a variable in use.
    let probe = ["MIOS", "ORPHAN", "PROBE"].join("_");
    std::fs::write(
        units.join("zz-probe.container"),
        format!("[Container]\nEnvironment=PROBE=${{{probe}}}\n"),
    )
    .map_err(|e| format!("cannot plant an orphan placeholder: {e}"))?;
    let (status, output) = merged(Command::new(native), scratch.path())
        .map_err(|e| format!("{}: {e}", native.display()))?;
    if status.success() || !output.contains(&probe) {
        return Err(format!("mios-ssot-lint passed a Quadlet placeholder no SSOT tier emits ({status}) -- the linter no longer detects orphans"));
    }
    Ok(())
}

/// Run with stdout and stderr on ONE pipe, so interleaving is preserved exactly
/// as a shell `2>&1` would. The soft-mode switch is removed so both are compared
/// on their strict path.
fn merged(mut command: Command, root: &Path) -> Result<(ExitStatus, String), String> {
    let (mut reader, writer) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
    let error_writer = writer.try_clone().map_err(|e| format!("pipe: {e}"))?;
    let mut child = command
        .current_dir(root)
        .env("MIOS_SSOT_LINT_ROOT", root)
        .env_remove("MIOS_SSOT_LINT_SOFT")
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(error_writer)
        .spawn()
        .map_err(|e| e.to_string())?;
    // The Command still owns the parent's write ends; until it is dropped the
    // pipe never reaches EOF.
    drop(command);
    let mut output = Vec::new();
    reader.read_to_end(&mut output).map_err(|e| e.to_string())?;
    let status = child.wait().map_err(|e| e.to_string())?;
    Ok((status, String::from_utf8_lossy(&output).into_owned()))
}

/// The legacy sed mapped hard-coded `/mnt/c/MiOS`, `C:\MiOS` and `c:\MiOS` to
/// /ROOT. Here every spelling of the actual root is derived: as given, its
/// canonical form, the WSL `/mnt/<d>/` and Windows `<D>:/` views of each, and
/// either drive-letter case. Backslashes become `/` first, then longest
/// spelling wins. Trailing newlines are dropped as `$(...)` dropped them.
fn normalize(text: &str, root: &Path) -> String {
    let mut seeds = vec![root.to_string_lossy().into_owned()];
    if let Ok(canonical) = root.canonicalize() {
        seeds.push(canonical.to_string_lossy().into_owned());
    }
    let mut spellings = Vec::new();
    for seed in seeds {
        let slashed = seed.replace('\\', "/");
        let slashed = slashed
            .strip_prefix("//?/")
            .unwrap_or(&slashed)
            .trim_end_matches('/')
            .to_owned();
        let bytes = slashed.as_bytes();
        let mut views = vec![slashed.clone()];
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            views.push(format!(
                "/mnt/{}{}",
                (bytes[0] as char).to_ascii_lowercase(),
                &slashed[2..]
            ));
        } else if let Some(rest) = slashed.strip_prefix("/mnt/") {
            let mut chars = rest.chars();
            if let (Some(drive), tail) = (chars.next(), chars.as_str()) {
                if drive.is_ascii_alphabetic() && (tail.is_empty() || tail.starts_with('/')) {
                    views.push(format!("{}:{tail}", drive.to_ascii_uppercase()));
                }
            }
        }
        for view in views {
            let view_bytes = view.as_bytes();
            if view_bytes.len() >= 2 && view_bytes[0].is_ascii_alphabetic() && view_bytes[1] == b':'
            {
                spellings.push(format!(
                    "{}{}",
                    (view_bytes[0] as char).to_ascii_lowercase(),
                    &view[1..]
                ));
                spellings.push(format!(
                    "{}{}",
                    (view_bytes[0] as char).to_ascii_uppercase(),
                    &view[1..]
                ));
            } else {
                spellings.push(view);
            }
        }
    }
    // An empty or bare "/" root has no spelling to normalise: replacing every
    // "/" would mangle both outputs alike and prove nothing.
    spellings.retain(|spelling| !spelling.is_empty());
    spellings.sort_by_key(|spelling| std::cmp::Reverse(spelling.len()));
    spellings.dedup();
    let mut normalized = text.replace('\\', "/");
    for spelling in spellings {
        normalized = normalized.replace(&spelling, "/ROOT");
    }
    normalized.trim_end_matches(['\n', '\r']).to_owned()
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::regen::testkit::{put, text, tree, Edit, Misses};
    use super::*;

    #[test]
    fn the_linter_must_agree_with_the_gate_script_and_name_an_orphan() {
        const LINT: &str = "stubs/mios-ssot-lint";
        const PRINT_ROOT: &str =
            "echo \"[97-ssot-lint] userenv: $MIOS_SSOT_LINT_ROOT/tools/lib/userenv.sh\"\n";
        const ERROR: &str = "echo '[97-ssot-lint] ERROR: dead key' >&2\n";
        const REST: &str = "echo '[97-ssot-lint] checked 1'\ngrep -rhs ORPHAN \"$MIOS_SSOT_LINT_ROOT/usr/share/containers/systemd\"\nexit 1\n";
        const DUMP: &str = "[97-ssot-lint] userenv: ROOT/tools/lib/userenv.sh\n[97-ssot-lint] ERROR: dead key\n[97-ssot-lint] checked 1\n";
        const DIFFERS: &str = "[FAIL] mios-ssot-lint output differs from bash automation/97-ssot-lint.sh (exit codes both 1); first difference at output line";
        const BLIND: &str = "[FAIL] mios-ssot-lint passed a Quadlet placeholder no SSOT tier emits";
        const PASS: &str = "[PASS] mios-ssot-lint (ROOT/stubs/mios-ssot-lint) byte-identical to bash automation/97-ssot-lint.sh after root normalisation: exit 1, 3 line(s); it names a planted orphan placeholder";
        let script = [PRINT_ROOT, ERROR, REST].concat();
        let native = |body: &str| format!("#!/bin/sh\n{body}");
        let windows = native(&script.replace(
            PRINT_ROOT,
            "w=$(printf %s \"$MIOS_SSOT_LINT_ROOT\" | tr / '\\\\')\nprintf '%s\\n' \"[97-ssot-lint] userenv: $w\\\\tools\\\\lib\\\\userenv.sh\"\n",
        ));
        let blind = script.replace("ORPHAN", "NOTHING");
        let green = script.replace("exit 1", "exit 0");
        let twin = native(&script);
        let base: [Edit; 5] = [
            (LEGACY_LINT, Some(&script)),
            (LINT, Some(&twin)),
            ("tools/lib/userenv.sh", Some("")),
            ("usr/share/mios/reference/env-baseline.txt", Some("")),
            (
                "usr/share/containers/systemd/users/a.container",
                Some("[Container]\n"),
            ),
        ];
        let rows: &[(&str, &[Edit], &str)] = &[
            ("twins agree", &[], PASS),
            ("the root in Windows spelling", &[(LINT, Some(&windows))], PASS),
            ("native linter missing", &[(LINT, None)],
             "[FAIL] required native mios-ssot-lint unavailable (set MIOS_SSOT_LINT_BIN or install the SSOT release catalog), so its equivalence to automation/97-ssot-lint.sh is unverified"),
            ("gate script missing", &[(LEGACY_LINT, None)],
             "[FAIL] automation/97-ssot-lint.sh is missing, so mios-ssot-lint has nothing to be equivalent to"),
            ("exit codes differ", &[(LINT, Some(&native(&green)))],
             &format!("[FAIL] mios-ssot-lint exit code (0) differs from bash automation/97-ssot-lint.sh (1)\n--- bash\n{DUMP}\n--- mios-ssot-lint\n{DUMP}")),
            ("lines in another order", &[(LINT, Some(&native(&[ERROR, PRINT_ROOT, REST].concat())))],
             &format!("{DIFFERS} 1:\n  bash: [97-ssot-lint] userenv: /ROOT/tools/lib/userenv.sh\n  rust: [97-ssot-lint] ERROR: dead key")),
            ("one line differs", &[(LINT, Some(&native(&script.replace("checked 1", "checked 2"))))],
             &format!("{DIFFERS} 3:\n  bash: [97-ssot-lint] checked 1\n  rust: [97-ssot-lint] checked 2")),
            ("output ends early", &[(LINT, Some(&native(&script.replace("echo '[97-ssot-lint] checked 1'", ":"))))],
             &format!("{DIFFERS} 3:\n  bash: [97-ssot-lint] checked 1\n  rust: <end of output>")),
            ("linter killed by a signal", &[(LINT, Some("#!/bin/sh\nkill -9 $$\n"))],
             "[FAIL] a lint was killed by a signal (bash automation/97-ssot-lint.sh exit status: 1, mios-ssot-lint signal: 9 (SIGKILL))"),
            ("both fail without naming the orphan", &[(LEGACY_LINT, Some(&blind)), (LINT, Some(&native(&blind)))],
             &format!("{BLIND} (exit status: 1) -- the linter no longer detects orphans")),
            ("both name the orphan and pass it", &[(LEGACY_LINT, Some(&green)), (LINT, Some(&native(&green)))],
             &format!("{BLIND} (exit status: 0) -- the linter no longer detects orphans")),
            ("lint input missing", &[("tools/lib/userenv.sh", None)],
             "[FAIL] tools/lib/userenv.sh: cannot copy a lint input: OS ERROR"),
        ];
        let mut misses = Misses::default();
        for (name, edits, want) in rows {
            let (temp, ctx) = tree(&base);
            for edit in *edits {
                put(temp.path(), *edit);
            }
            let verdict = check(&ctx, Some(temp.path().join(LINT).into()));
            misses.check(name, &text(&verdict, temp.path()), want);
        }
        misses.finish();
    }

    #[test]
    fn normalisation_maps_every_spelling_of_the_actual_root() {
        let mut misses = Misses::default();
        for (name, root, output, want) in [
            (
                "WSL root",
                "/mnt/c/Work/MiOS",
                "a /mnt/c/Work/MiOS/x\nb C:\\Work\\MiOS\\x\nc c:/Work/MiOS/x\n\n",
                "a /ROOT/x\nb /ROOT/x\nc /ROOT/x",
            ),
            (
                "Windows root",
                "D:\\MiOS",
                "D:\\MiOS\\y and /mnt/d/MiOS/y",
                "/ROOT/y and /ROOT/y",
            ),
            (
                "another root is left alone",
                "/var/tmp/other",
                "/mnt/c/MiOS/y",
                "/mnt/c/MiOS/y",
            ),
            ("bare slash has no spelling", "/", "/a/b\n", "/a/b"),
        ] {
            misses.check(name, &normalize(output, Path::new(root)), want);
        }
        misses.finish();
    }
}
