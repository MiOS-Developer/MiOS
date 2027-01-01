// AI-hint: Refreshes the MiOS theme everywhere: the /etc/mios/theme bridge, every rendered surface, optionally the home folder, then the icons.
// AI-related: usr/share/mios/mios.toml [colors] [dotfiles.registry], src/mios-rs/mios-runtime/src/port/mios_dotfiles_render.rs, src/mios-rs/mios-runtime/src/port/mios_generate_icons.rs, usr/lib/systemd/system/mios-sync-theme.service
use crate::support::{quiet_pipe, Outcome};
use std::{
    ffi::OsString,
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub const TOOLS: &[crate::Tool] = &[("mios-sync-theme", main)];

const BRIDGE: [&str; 2] = ["theme.json", "mios-theme.css"];

/// Runs another tool of this program and returns its exit status.
type Start<'a> = &'a dyn Fn(&[&str], &[(&str, &Path)], Quiet) -> Outcome<i32>;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Quiet {
    No,
    Output,
}

/// `[engine]` is the MIOS_DOTFILES_RENDER override; every other tool is this program again.
fn start(argv: &[&str], environment: &[(&str, &Path)], quiet: Quiet) -> Outcome<i32> {
    let engine = std::env::var_os("MIOS_DOTFILES_RENDER").filter(|path| !path.is_empty());
    let mut command = match (argv[0], engine) {
        ("mios-dotfiles-render", Some(engine)) => Command::new(engine),
        (tool, _) => {
            let mut command = Command::new(std::env::current_exe()?);
            command.args(["run", tool]);
            command
        }
    };
    // A unit or a key binding starts this: no tool may wait for a terminal.
    command.stdin(Stdio::null());
    if quiet == Quiet::Output {
        command.stdout(Stdio::null());
    }
    let status = command
        .args(&argv[1..])
        .envs(environment.iter().copied())
        .status()?;
    Ok(status.code().unwrap_or(1))
}

fn mode(path: &Path, bits: u32) -> Outcome<()> {
    Ok(fs::set_permissions(path, fs::Permissions::from_mode(bits))?)
}

/// Any other argument is ignored, so an older caller keeps working.
fn refresh(args: &[String], to: &Path, start: Start, out: &mut dyn Write) -> Outcome<i32> {
    let asked = |flag: &str| args.iter().any(|arg| arg == flag);
    let check = asked("--check");
    let warn = |text: &str| eprintln!("[mios-sync-theme] WARNING: {text}");

    // tempfile alone follows the umask; the preview is for this user only.
    let private = || {
        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
    };
    let scratch = check.then(private).transpose()?;
    let bridge = scratch.as_ref().map_or(to, |dir| dir.path());
    let render = [
        "mios-dotfiles-render",
        "render",
        "theme-bridge-json",
        "theme-bridge-css",
    ];
    let code = start(&render, &[("MIOS_THEME_OUT_DIR", bridge)], Quiet::Output)?;
    if code != 0 {
        return Ok(code);
    }
    if check {
        for name in BRIDGE {
            writeln!(out, "-- would write {}/{name} --", to.display())?;
            out.write_all(&fs::read(bridge.join(name))?)?;
        }
    } else {
        mode(to, 0o755)?;
        for name in BRIDGE {
            mode(&to.join(name), 0o644)?;
        }
        let to = to.display();
        writeln!(
            out,
            "[mios-sync-theme] wrote {to}/theme.json + {to}/mios-theme.css"
        )?;
    }
    out.flush()?;
    if asked("--bridge-only") {
        return Ok(0);
    }

    let preview = |tool, verb| start(&[tool, verb], &[], Quiet::No).map(drop);
    let apply = |tool, verb, failed: &str| {
        let done = start(&[tool, verb], &[], Quiet::No);
        if !matches!(done, Ok(0)) {
            warn(failed);
        }
    };
    if check {
        preview("mios-theme-render", "check")?;
        if asked("--apply-home") {
            preview("mios-dotfiles", "diff")?;
        }
        return Ok(0);
    }
    apply(
        "mios-theme-render",
        "render",
        "surface projection reported errors",
    );
    if asked("--apply-home") {
        apply(
            "mios-dotfiles",
            "sync",
            "the home folder was not fully updated",
        );
    }
    let theme = to.join("theme.json");
    if !matches!(
        start(
            &["mios-generate-icons"],
            &[("MIOS_THEME_JSON", &theme)],
            Quiet::No
        ),
        Ok(0)
    ) {
        warn("mios-generate-icons reported errors");
    }
    let _ = Command::new("gtk-update-icon-cache")
        .args(["-f", "-t", "/usr/share/icons/MiOS"])
        .stderr(Stdio::null())
        .status();
    Ok(0)
}

pub fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let set: Option<OsString> =
        std::env::var_os("MIOS_THEME_OUT_DIR").filter(|dir| !dir.is_empty());
    let to = set.map_or_else(|| PathBuf::from("/etc/mios/theme"), PathBuf::from);
    refresh(args, &to, &start, &mut std::io::stdout()).unwrap_or_else(|error| {
        eprintln!("[mios-sync-theme] {error}");
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn each_call_starts_the_right_tools_and_leaves_a_checked_theme_alone() {
        let full = ["mios-dotfiles-render", "mios-theme-render render"];
        // arguments, the renderer's exit status, the status returned, the tools started after it
        type Row<'a> = (&'a [&'a str], i32, i32, &'a [&'a str]);
        let rows: &[Row] = &[
            (&["--bridge-only"], 0, 0, &[]),
            (&["--bridge-only"], 3, 3, &[]),
            (&[], 0, 0, &[full[1], "mios-generate-icons"]),
            (&["--unknown"], 0, 0, &[full[1], "mios-generate-icons"]),
            (
                &["--apply-home"],
                0,
                0,
                &[full[1], "mios-dotfiles sync", "mios-generate-icons"],
            ),
            (&["--check"], 0, 0, &["mios-theme-render check"]),
            (
                &["--check", "--apply-home"],
                0,
                0,
                &["mios-theme-render check", "mios-dotfiles diff"],
            ),
            (&["--check", "--bridge-only"], 0, 0, &[]),
        ];
        for (args, engine, code, later) in rows {
            let home = tempfile::tempdir().unwrap();
            let to = home.path().join("theme");
            fs::create_dir(&to).unwrap();
            let (calls, written) = (RefCell::new(Vec::new()), RefCell::new(PathBuf::new()));
            let start = |argv: &[&str], set: &[(&str, &Path)], quiet: Quiet| -> Outcome<i32> {
                if argv[0] != "mios-dotfiles-render" {
                    calls.borrow_mut().push(argv.join(" "));
                    if argv[0] == "mios-generate-icons" {
                        assert_eq!(set, [("MIOS_THEME_JSON", to.join("theme.json").as_path())]);
                    }
                    // A later tool that fails is a warning, never the exit status.
                    return Ok(1);
                }
                assert_eq!(
                    (argv.len(), set[0].0, quiet),
                    (4, "MIOS_THEME_OUT_DIR", Quiet::Output)
                );
                if args.contains(&"--check") {
                    let bits = fs::metadata(set[0].1).unwrap().permissions().mode() & 0o777;
                    assert_eq!(bits, 0o700, "the preview is private");
                }
                *written.borrow_mut() = set[0].1.to_path_buf();
                if engine == &0 {
                    for name in BRIDGE {
                        fs::write(set[0].1.join(name), format!("{name}\n")).unwrap();
                    }
                }
                Ok(*engine)
            };
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            let mut out = Vec::new();
            assert_eq!(
                refresh(&args, &to, &start, &mut out).unwrap(),
                *code,
                "{args:?}"
            );
            assert_eq!(calls.into_inner(), *later, "{args:?}");
            let (out, at, written) = (
                String::from_utf8(out).unwrap(),
                to.display(),
                written.into_inner(),
            );
            if args.iter().any(|arg| arg == "--check") {
                assert_eq!(out, format!("-- would write {at}/theme.json --\ntheme.json\n-- would write {at}/mios-theme.css --\nmios-theme.css\n"));
                assert!(
                    written != to && !written.exists(),
                    "the preview's own folder is gone"
                );
                assert_eq!(
                    fs::read_dir(&to).unwrap().count(),
                    0,
                    "{args:?}: nothing written"
                );
            } else if *engine == 0 {
                assert_eq!(
                    out,
                    format!("[mios-sync-theme] wrote {at}/theme.json + {at}/mios-theme.css\n")
                );
                for (path, bits) in [
                    (to.clone(), 0o755),
                    (to.join(BRIDGE[0]), 0o644),
                    (to.join(BRIDGE[1]), 0o644),
                ] {
                    assert_eq!(
                        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                        bits
                    );
                }
            }
        }
        // A renderer that says it worked and wrote nothing is a failure, not an empty theme.
        let to = tempfile::tempdir().unwrap();
        for args in [&["--check".to_string()][..], &[]] {
            assert!(
                refresh(args, to.path(), &|_, _, _| Ok(0), &mut Vec::new()).is_err(),
                "{args:?}"
            );
        }
    }
}
