// AI-hint: The `mios dotfiles` verb: runs the renderer's diff or apply and summarises what it says about each surface.
// AI-related: usr/libexec/mios/mios-dotfiles, usr/libexec/mios/mios-dotfiles-render, src/mios-rs/miosd/src/dotfiles/cmd.rs
use crate::support::{quiet_pipe, standard_flags, Outcome};
use std::{
    fmt::Write,
    io::Read,
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::Command,
};

pub const TOOLS: &[crate::Tool] = &[("mios-dotfiles", main)];

const ENGINE: &str = "mios-dotfiles-render";

const DOC: &str = "Compatibility CLI for the miosd-owned dotfiles dispatch contract (ADR-0010).

Thin, read-only-by-default legacy orchestrator over the Python transition renderer:
  status        list registered surfaces, which apply to THIS platform, and
                whether each is up-to-date or would-change (engine dry-run).
  diff [names]  show what `sync` WOULD write to live HOME (writes nothing).
  sync [names]  apply every apply-eligible surface to live HOME (backup-safe,
  apply         HOME-scoped -- both guaranteed by the engine, not us).
An optional trailing surface-name list narrows diff/sync to those surfaces
(passed straight through to the engine); default is every registered surface.";

const USAGE: &str = "usage: mios dotfiles <status|diff|sync> [surface...]
  status        list surfaces + which apply here + up-to-date/would-change
  diff [names]  preview what sync WOULD write to your HOME (writes nothing)
  sync [names]  apply the SSOT dotfiles to your HOME (backup-safe, HOME-scoped)
  apply         alias for sync

With no surface names, every registered surface is considered; a surface
with no apply target for this platform is a clean skip.
";

/// In tally order.
#[derive(Clone, Copy, PartialEq)]
enum Class {
    Ok,
    Change,
    Skip,
    Refuse,
    Unknown,
}

/// What the renderer said about one surface, in its order.
type Surface = (String, Vec<String>);

/// The directory holding the renderer: beside the name this was called by, or beside the real binary.
fn libexec() -> PathBuf {
    let called = std::env::args().next().filter(|name| name.contains('/'));
    let dirs: Vec<PathBuf> = called
        .map(PathBuf::from)
        .into_iter()
        .chain(std::env::current_exe())
        .filter_map(|path| Some(path.parent()?.to_owned()))
        .collect();
    let beside = dirs.iter().find(|dir| dir.join(ENGINE).is_file());
    beside.or(dirs.first()).cloned().unwrap_or_default()
}

/// Run the renderer once; its exit status and its stdout and stderr interleaved as written.
fn run_engine(dir: &Path, verb: &str, names: &[String]) -> Outcome<(i32, String)> {
    let engine = dir.join(ENGINE);
    if !engine.is_file() {
        return Err(format!("projection engine not found: {}", engine.display()).into());
    }
    let root = match std::env::var_os("MIOS_THEME_ROOT").filter(|root| !root.is_empty()) {
        Some(root) => root.into(),
        None => dir.join("../../..").canonicalize()?,
    };
    let (mut reader, writer) = std::io::pipe()?;
    let mut child = Command::new(&engine)
        .arg(verb)
        .args(names)
        .env("MIOS_THEME_ROOT", root)
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", engine.display()))?;
    let mut raw = Vec::new();
    reader.read_to_end(&mut raw)?;
    let status = child.wait()?;
    let code = status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(1));
    Ok((code, String::from_utf8_lossy(&raw).into_owned()))
}

fn surfaces(raw: &str) -> Vec<Surface> {
    let mut found: Vec<Surface> = Vec::new();
    for line in raw.lines() {
        let said = line
            .trim()
            .strip_prefix("[mios-dotfiles-render] ")
            .and_then(|l| l.strip_prefix("diff ").or_else(|| l.strip_prefix("apply ")))
            .and_then(|l| l.split_once(": "));
        let Some((name, rest)) = said else { continue };
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
        if name.is_empty() || !name.chars().all(plain) {
            continue;
        }
        match found.iter_mut().find(|row| row.0 == name) {
            Some(row) => row.1.push(rest.into()),
            None => found.push((name.into(), vec![rest.into()])),
        }
    }
    found
}

/// A refusal trumps everything, then a platform skip, then a write.
fn classify(rests: &[String]) -> Class {
    let says = |word: &str| rests.iter().any(|rest| rest.contains(word));
    if says("REFUSED") {
        Class::Refuse
    } else if says("skipping") {
        Class::Skip
    } else if says("wrote") || says("WOULD-write") {
        Class::Change
    } else if says("up-to-date") {
        Class::Ok
    } else {
        Class::Unknown
    }
}

fn destination(rests: &[String]) -> &str {
    let named = |rest: &'_ String| -> Option<(usize, usize)> {
        let after = |mark: &str| rest.find(mark).map(|at| at + mark.len());
        if let Some(from) = after("up-to-date (").filter(|_| rest.ends_with(')')) {
            return Some((from, rest.len() - 1));
        }
        if let Some(from) = after("WOULD-write ") {
            if let Some(length) = rest[from..].find(" [") {
                return Some((from, from + length));
            }
        }
        rest.starts_with("wrote ").then_some((6, rest.len()))
    };
    for rest in rests {
        if rest.contains("registry") {
            return "(Windows registry HKCU\\Console\\MiOS)";
        }
        if let Some((from, to)) = named(rest) {
            return &rest[from..to];
        }
    }
    ""
}

fn reason(rests: &[String]) -> String {
    let joined = rests.join(" ");
    joined.split(" -- ").next().unwrap_or_default().to_owned()
}

/// One row per surface and the tally; returns how many were refused.
fn summary(out: &mut String, rows: &[Surface], apply: bool) -> usize {
    let width = rows.iter().map(|row| row.0.len()).max().unwrap_or(8);
    let mut tally = [0; 5];
    for (name, rests) in rows {
        let class = classify(rests);
        tally[class as usize] += 1;
        let (label, note) = match class {
            Class::Ok => ("up-to-date", destination(rests).to_owned()),
            Class::Change if apply => ("applied", destination(rests).to_owned()),
            Class::Change => ("would-change", destination(rests).to_owned()),
            Class::Skip => ("skip", reason(rests)),
            Class::Refuse => ("REFUSED", rests.join(" ")),
            Class::Unknown => ("?", destination(rests).to_owned()),
        };
        let _ = writeln!(out, "  {name:<width$}  {label:<12}  {note}");
    }
    let [ok, change, skip, refused, unknown] = tally;
    let verb = if apply { "changed" } else { "would change" };
    let _ = write!(
        out,
        "\n  tally: {change} {verb}, {ok} up-to-date, {skip} skipped (not applicable here), {refused} refused"
    );
    if unknown > 0 {
        let _ = write!(out, ", {unknown} unrecognized");
    }
    out.push('\n');
    refused
}

fn status(out: &mut String, rows: Vec<Surface>) -> usize {
    let (skipped, applies): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .partition(|row| classify(&row.1) == Class::Skip);
    let _ = writeln!(
        out,
        "MiOS dotfiles -- SSOT projection status (linux)\n\nApplicable on this platform ({}):",
        applies.len()
    );
    let refused = if applies.is_empty() {
        out.push_str("  (none)\n");
        0
    } else {
        summary(out, &applies, false)
    };
    if !skipped.is_empty() {
        let _ = writeln!(
            out,
            "\nNot applicable here ({} -- other-OS/system surfaces):",
            skipped.len()
        );
        let width = skipped.iter().map(|row| row.0.len()).max().unwrap_or(0);
        for (name, rests) in &skipped {
            let _ = writeln!(out, "  {name:<width$}  {}", reason(rests));
        }
    }
    out.push_str("\nRun `mios dotfiles diff` to preview, `mios dotfiles sync` to apply.\n");
    refused
}

/// `verb` is status, diff or apply. A template or registry fault (3) is passed on; a refusal is 1.
/// Returns the exit code, the text for stdout and the warning that follows it on stderr.
fn report(verb: &str, code: i32, raw: &str) -> (i32, String, &'static str) {
    let apply = verb == "apply";
    let rows = surfaces(raw);
    let mut out = String::new();
    if rows.is_empty() {
        let code = if code == 0 { 1 } else { code };
        return (code, out, "no surfaces reported by the engine");
    }
    let refused = if verb == "status" {
        status(&mut out, rows)
    } else {
        out.push_str(if apply {
            "MiOS dotfiles -- sync to live HOME (linux):\n\n"
        } else {
            "MiOS dotfiles -- would-write preview (linux):\n\n"
        });
        summary(&mut out, &rows, apply)
    };
    let warning = if apply && refused > 0 {
        "one or more surfaces were REFUSED by the engine's \
         HOME-scope backstop (target resolves outside HOME) -- left untouched"
    } else {
        ""
    };
    let code = if code == 3 { 3 } else { (refused > 0).into() };
    (code, out, warning)
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    if let Some(code) = standard_flags("mios-dotfiles", DOC, args) {
        return code;
    }
    let verb = match args.first().map(String::as_str) {
        None => {
            print!("{USAGE}");
            return 2;
        }
        Some("-h" | "--help" | "help") => {
            print!("{USAGE}");
            return 0;
        }
        Some("sync") => "apply",
        Some(verb @ ("status" | "diff" | "apply")) => verb,
        Some(other) => {
            eprint!("[mios-dotfiles] unknown subcommand '{other}'\n\n{USAGE}");
            return 2;
        }
    };
    let asked = if verb == "apply" { verb } else { "diff" };
    let (code, raw) = run_engine(&libexec(), asked, &args[1..]).unwrap_or_else(|error| {
        eprintln!("[mios-dotfiles] {error}");
        (127, String::new())
    });
    let (code, out, warning) = report(verb, code, &raw);
    print!("{out}");
    if !warning.is_empty() {
        eprintln!("[mios-dotfiles] {warning}");
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = "\
[mios-dotfiles-render] diff long-name_1: up-to-date (/h/a (b))
[mios-dotfiles-render] diff noT: no template (x.tmpl) -- skipping
[mios-dotfiles-render] diff b: WOULD-write /h/b [json-merge] [x]
[mios-dotfiles-render] diff reg: WOULD-write registry HKCU\\a = 1
[mios-dotfiles-render] diff odd: hmm
  noise
[mios-dotfiles-render] diff bad name: x
[mios-dotfiles-render] diff r: REFUSED -- /etc/x: outside HOME
";

    /// What the Python printed for DIFF.
    const STATUS: &str = "MiOS dotfiles -- SSOT projection status (linux)

Applicable on this platform (5):
  long-name_1  up-to-date    /h/a (b)
  b            would-change  /h/b
  reg          would-change  (Windows registry HKCU\\Console\\MiOS)
  odd          ?             \n  r            REFUSED       REFUSED -- /etc/x: outside HOME

  tally: 2 would change, 1 up-to-date, 0 skipped (not applicable here), 1 refused, 1 unrecognized

Not applicable here (1 -- other-OS/system surfaces):
  noT  no template (x.tmpl)

Run `mios dotfiles diff` to preview, `mios dotfiles sync` to apply.
";

    #[test]
    fn the_renderer_is_run_and_its_answer_summarised() {
        let backup = "[mios-dotfiles-render] apply b: backed up existing -> /h/b.bak\n\
                      [mios-dotfiles-render] apply b: wrote /h/b\n";
        let applied = "MiOS dotfiles -- sync to live HOME (linux):\n\n  b  applied       /h/b\n\n  \
                       tally: 1 changed, 0 up-to-date, 0 skipped (not applicable here), 0 refused\n";
        let silent = "no surfaces reported by the engine";
        let refused = "one or more surfaces were REFUSED by the engine's HOME-scope backstop \
                       (target resolves outside HOME) -- left untouched";
        for (verb, engine_code, raw, code, text, warning) in [
            ("status", 1, DIFF, 1, Some(STATUS), ""),
            ("apply", 0, backup, 0, Some(applied), ""),
            ("apply", 0, DIFF, 1, None, refused),
            ("diff", 3, DIFF, 3, None, ""),
            ("diff", 0, "", 1, Some(""), silent),
            ("diff", -9, "Traceback", -9, Some(""), silent),
        ] {
            let label = format!("{verb} after {engine_code}: {raw}");
            let got = report(verb, engine_code, raw);
            assert_eq!((got.0, got.2), (code, warning), "{label}");
            if let Some(text) = text {
                assert_eq!(got.1, text, "{label}");
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let error = run_engine(dir.path(), "diff", &[]).unwrap_err().to_string();
        assert!(error.starts_with("projection engine not found: "));
        std::os::unix::fs::symlink("/bin/echo", dir.path().join(ENGINE)).unwrap();
        assert_eq!(
            run_engine(dir.path(), "apply", &["a b".into()]).unwrap(),
            (0, "apply a b\n".into())
        );
    }
}
