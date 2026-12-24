// AI-hint: `miosd dotfiles <status|diff|sync>` -- Rust orchestrator behind the `mios dotfiles` verb and the
// AI-hint: mios-sync-theme.service boot oneshot (task 2034). Port of usr/libexec/mios/mios-dotfiles; the
// AI-hint: projection engine (mios-dotfiles-render) and the --bridge-only theme bridge stay external helpers.
// AI-related: usr/libexec/mios/mios-dotfiles, usr/libexec/mios/mios-dotfiles-render, usr/libexec/mios/mios-sync-theme
//! Read-only by default: `status`/`diff` shell the engine dry-run; only `sync` writes, and the engine owns
//! the backup + HOME-scope guarantees.

use regex::Regex;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Ok,
    Skip,
    Change,
    Refuse,
    Unknown,
}

/// Map a surface's engine line(s) to an outcome class. REFUSED trumps all, a platform skip is clean,
/// a write / pending write is a change, else up-to-date.
pub fn classify(rests: &[String]) -> Class {
    let text = rests.join(" || ");
    if text.contains("REFUSED") {
        Class::Refuse
    } else if text.contains("skipping") {
        Class::Skip
    } else if text.contains("wrote") || text.contains("WOULD-write") {
        Class::Change
    } else if text.contains("up-to-date") {
        Class::Ok
    } else {
        Class::Unknown
    }
}

/// Group engine output lines by surface, preserving first-seen order.
pub fn parse_surfaces(raw: &str) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    let Ok(re) = Regex::new(r"^\[mios-dotfiles-render\] (?:diff|apply) ([A-Za-z0-9_-]+): (.*)$")
    else {
        return out;
    };
    for line in raw.lines() {
        if let Some(c) = re.captures(line.trim()) {
            let (n, r) = (c[1].to_string(), c[2].to_string());
            match out.iter_mut().find(|(k, _)| *k == n) {
                Some((_, v)) => v.push(r),
                None => out.push((n, vec![r])),
            }
        }
    }
    out
}

fn dest_of(rests: &[String]) -> String {
    let patterns: Vec<Regex> = [
        r"up-to-date \((.*)\)$",
        r"WOULD-write (.*?) \[",
        r"^wrote (.*)$",
    ]
    .iter()
    .filter_map(|p| Regex::new(p).ok())
    .collect();
    for r in rests {
        if r.contains("registry") {
            return "(Windows registry HKCU\\Console\\MiOS)".into();
        }
        for re in &patterns {
            if let Some(c) = re.captures(r) {
                return c[1].to_string();
            }
        }
    }
    String::new()
}

fn label(apply: bool, c: Class) -> &'static str {
    match c {
        Class::Ok => "up-to-date",
        Class::Skip => "skip",
        Class::Change if apply => "applied",
        Class::Change => "would-change",
        Class::Refuse => "REFUSED",
        Class::Unknown => "?",
    }
}

/// Per-surface table plus tally; returns (changed, refused).
fn summary(surfaces: &[(String, Vec<String>)], apply: bool, out: &mut String) -> (usize, usize) {
    let width = surfaces.iter().map(|(n, _)| n.len()).max().unwrap_or(8);
    let (mut ok, mut change, mut skip, mut refuse, mut unk) = (0, 0, 0, 0, 0);
    for (name, rests) in surfaces {
        let c = classify(rests);
        match c {
            Class::Ok => ok += 1,
            Class::Change => change += 1,
            Class::Skip => skip += 1,
            Class::Refuse => refuse += 1,
            Class::Unknown => unk += 1,
        }
        let note = match c {
            Class::Skip | Class::Refuse => {
                let j = rests.join(" ");
                if c == Class::Skip {
                    j.split(" -- ").next().unwrap_or("").to_string()
                } else {
                    j
                }
            }
            _ => dest_of(rests),
        };
        out.push_str(&format!(
            "  {:<w$}  {:<12}  {}\n",
            name,
            label(apply, c),
            note,
            w = width
        ));
    }
    let verb = if apply { "changed" } else { "would change" };
    out.push_str(&format!(
        "\n  tally: {change} {verb}, {ok} up-to-date, {skip} skipped (not applicable here), {refuse} refused{}\n",
        if unk > 0 { format!(", {unk} unrecognized") } else { String::new() }
    ));
    (change, refuse)
}

/// Exit code: engine rc 3 propagates, a refusal is a soft 1, platform skips never fail.
pub fn rc_for(engine_rc: i32, refused: usize) -> i32 {
    if engine_rc == 3 {
        3
    } else if refused > 0 {
        1
    } else {
        0
    }
}

fn root() -> PathBuf {
    std::env::var_os("MIOS_THEME_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn engine_path() -> PathBuf {
    std::env::var_os("MIOS_DOTFILES_ENGINE")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("usr/libexec/mios/mios-dotfiles-render"))
}

fn run_engine(eng: &Path, verb: &str, names: &[String]) -> (i32, String) {
    if !eng.is_file() {
        eprintln!(
            "[miosd dotfiles] projection engine not found: {}",
            eng.display()
        );
        return (127, String::new());
    }
    match Command::new(eng)
        .arg(verb)
        .args(names)
        .env("MIOS_THEME_ROOT", root())
        .stdin(Stdio::null())
        .output()
    {
        Ok(o) => {
            let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
            s.push_str(&String::from_utf8_lossy(&o.stderr));
            (o.status.code().unwrap_or(1), s)
        }
        Err(e) => {
            eprintln!("[miosd dotfiles] cannot run engine: {e}");
            (127, String::new())
        }
    }
}

const USAGE: &str = "usage: miosd dotfiles <status|diff|sync> [surface...]\n  status        list surfaces + which apply here + up-to-date/would-change\n  diff [names]  preview what sync WOULD write to your HOME (writes nothing)\n  sync [names]  apply the SSOT dotfiles to your HOME (backup-safe, HOME-scoped)\n  sync --bridge-only  regenerate only the /etc/mios/theme bridge (boot oneshot)\n";

/// Entry point. Returns the process exit code; unknown subcommand is 2 so callers can fall back.
pub fn run(args: &[String]) -> i32 {
    let Some(cmd) = args.first().map(String::as_str) else {
        print!("{USAGE}");
        return 2;
    };
    let rest: Vec<String> = args[1..].to_vec();
    match cmd {
        "-h" | "--help" | "help" => {
            print!("{USAGE}");
            0
        }
        "status" | "diff" => dry(cmd == "status", &rest),
        "sync" | "apply" => {
            if rest.iter().any(|a| a == "--bridge-only") {
                return bridge_only();
            }
            sync(&rest)
        }
        _ => {
            eprintln!("[miosd dotfiles] unknown subcommand {cmd:?}\n\n{USAGE}");
            2
        }
    }
}

fn dry(status: bool, names: &[String]) -> i32 {
    let (rc, raw) = run_engine(&engine_path(), "diff", names);
    let surfaces = parse_surfaces(&raw);
    if surfaces.is_empty() {
        eprintln!("[miosd dotfiles] no surfaces reported by the engine");
        return if rc == 0 { 1 } else { rc };
    }
    let mut out = String::new();
    let refused;
    if status {
        let (skipped, applies): (Vec<_>, Vec<_>) = surfaces
            .into_iter()
            .partition(|(_, r)| classify(r) == Class::Skip);
        out.push_str("MiOS dotfiles -- SSOT projection status (linux)\n\n");
        out.push_str(&format!(
            "Applicable on this platform ({}):\n",
            applies.len()
        ));
        refused = if applies.is_empty() {
            out.push_str("  (none)\n");
            0
        } else {
            summary(&applies, false, &mut out).1
        };
        if !skipped.is_empty() {
            out.push_str(&format!(
                "\nNot applicable here ({} -- other-OS/system surfaces):\n",
                skipped.len()
            ));
            let w = skipped.iter().map(|(n, _)| n.len()).max().unwrap_or(0);
            for (n, r) in &skipped {
                let j = r.join(" ");
                out.push_str(&format!(
                    "  {:<w$}  {}\n",
                    n,
                    j.split(" -- ").next().unwrap_or(""),
                    w = w
                ));
            }
        }
        out.push_str("\nRun `mios dotfiles diff` to preview, `mios dotfiles sync` to apply.\n");
    } else {
        out.push_str("MiOS dotfiles -- would-write preview (linux):\n\n");
        refused = summary(&surfaces, false, &mut out).1;
    }
    print!("{out}");
    rc_for(rc, refused)
}

fn sync(names: &[String]) -> i32 {
    let (rc, raw) = run_engine(&engine_path(), "apply", names);
    let surfaces = parse_surfaces(&raw);
    if surfaces.is_empty() {
        eprintln!("[miosd dotfiles] no surfaces reported by the engine");
        return if rc == 0 { 1 } else { rc };
    }
    let mut out = String::from("MiOS dotfiles -- sync to live HOME (linux):\n\n");
    let (_, refused) = summary(&surfaces, true, &mut out);
    print!("{out}");
    if refused > 0 {
        eprintln!("[miosd dotfiles] one or more surfaces were REFUSED by the engine's HOME-scope backstop -- left untouched");
    }
    rc_for(rc, refused)
}

/// Theme bridge for the boot oneshot. The bridge writer is still the helper script; its exit status is
/// passed through so the unit's degrade-open fallback and `SuccessExitStatus=0 1` behave as before.
fn bridge_only() -> i32 {
    let helper = std::env::var_os("MIOS_SYNC_THEME")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("usr/libexec/mios/mios-sync-theme"));
    match Command::new(&helper).arg("--bridge-only").status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(e) => {
            eprintln!("[miosd dotfiles] cannot run {}: {e}", helper.display());
            127
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_reports_are_run_parsed_classified_and_summed_up() {
        let raw = "[mios-dotfiles-render] diff a: up-to-date (/h/a)\n[mios-dotfiles-render] diff b: WOULD-write /h/b [x]\n[mios-dotfiles-render] diff c: skipping -- win\n";
        let parsed = parse_surfaces(raw);
        assert_eq!(parsed.len(), 3, "surfaces parsed");
        for (label, rests, class) in [
            ("up-to-date", &parsed[0].1, Class::Ok),
            ("WOULD-write", &parsed[1].1, Class::Change),
            ("skipping", &parsed[2].1, Class::Skip),
            ("REFUSED", &vec!["REFUSED x".into()], Class::Refuse),
        ] {
            assert_eq!(classify(rests), class, "{label}");
        }
        for (engine_rc, refused, rc) in [(3, 0, 3), (0, 1, 1)] {
            assert_eq!(
                rc_for(engine_rc, refused),
                rc,
                "engine {engine_rc}, refused {refused}"
            );
        }

        // echo repeats its arguments, so a surface name can carry what the engine would report.
        let said = "\n[mios-dotfiles-render] diff a: up-to-date (/h/a)\n[mios-dotfiles-render] diff b: skipping -- win";
        let (rc, raw) = run_engine(Path::new("/bin/echo"), "diff", &[said.into()]);
        assert_eq!(
            (rc, raw),
            (0, format!("diff {said}\n")),
            "the engine runs as a program"
        );
        let mut out = String::new();
        let (_, refused) = summary(&parse_surfaces(said), false, &mut out);
        assert_eq!(rc_for(rc, refused), 0, "diff");
        assert!(out.contains("up-to-date"), "diff: {out}");
        assert_eq!(run(&["bogus".into()]), 2, "bogus");
    }
}
