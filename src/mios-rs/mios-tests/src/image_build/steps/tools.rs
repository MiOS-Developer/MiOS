// AI-hint: Tests of what the scripts do for the source tools and the Justfile.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_build_step/tools.rs, src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use std::{fs, os::unix::fs::symlink, path::Path};
use tempfile::TempDir;

const TOML: &str = "usr/share/mios/mios.toml";

/// A folder with these settings, copies of these files, and launchers that run this checkout's programs.
fn checkout(settings: &str, files: &[&str]) -> TempDir {
    let dir = tree(files);
    write(&dir.path().join(TOML), settings);
    for launcher in ["native.sh", "miosd.sh"] {
        let real = repo().join("tools/lib").join(launcher);
        let script = format!("#!/bin/sh\nexec bash '{}' \"$@\"\n", real.display());
        stand_in(&dir.path().join("tools/lib"), launcher, &script);
    }
    dir
}

/// A script of `dir`, with the stand-ins of its bin/ first in PATH.
fn script(dir: &Path, name: &str) -> Run {
    let run = run("bash").args([dir.join(name)]).dir(dir);
    run.path_first(&dir.join("bin"))
}

/// A recipe of the Justfile as `just` would run it in `dir`, for recipes of one shell command.
fn recipe(dir: &Path, name: &str) -> Run {
    let (_, body) = text("Justfile").split_once(&format!("\n{name}")).unwrap();
    let (_, body) = body.split_once(":\n").unwrap();
    let body = body.split("\n\n").next().unwrap().trim_start();
    let folder = dir.to_str().unwrap();
    let body = body.replace("{{justfile_directory()}}", folder);
    let body = body.replace("{{mode}}", "$MODE");
    assert!(!body.contains("{{"), "{body}");
    let run = run("sh").args(["-cu", body.trim_start_matches('@')]);
    run.dir(dir).path_first(&dir.join("bin"))
}

fn code(run: Run) -> Result<i32, Box<dyn std::error::Error>> {
    Ok(run.done()?.code)
}

/// A checkout for `just gate-rust-coverage` whose cargo measures this many percent.
fn covered(percent: &str, floor: &str) -> TempDir {
    let settings = format!(
        "# kept\n[testing.rust_coverage.crates.a]\nworkspace = \"w\"\npackage = \"p\"\nfloor = 0.0 # first\n\
         [testing.rust_coverage.crates.b]\nworkspace = \"w\"\npackage   = \"p\"\nfloor     = {floor} # kept too\n"
    );
    let dir = checkout(&settings, &[]);
    fs::create_dir(dir.path().join("w")).unwrap();
    let report = format!(r#"{{"data":[{{"totals":{{"lines":{{"percent":{percent}}}}}}}]}}"#);
    let cargo = format!(
        "#!/bin/sh\n[ \"${{PWD##*/}} $*\" = 'w llvm-cov --summary-only --json -p p' ] || exit 9\n\
         [ {percent} != 0 ] || {{ echo no profile data >&2; exit 3; }}\necho '{report}'\n"
    );
    stand_in(&dir.path().join("bin"), "cargo", &cargo);
    dir
}

pub const CASES: &[Case] = &[
    ("a program built into miosd is found where only miosd is built", || {
        let dir = tree(&["tools/lib/native.sh", TOML]);
        let build = dir.path().join("src/mios-rs/target/debug");
        fs::create_dir_all(&build)?;
        symlink("/bin/bash", build.join("miosd"))?;
        let start = |program: &str| {
            let run = script(dir.path(), "tools/lib/native.sh");
            let run = run.env("MIOS_NATIVE_BIN_DIR", "/nonexistent");
            run.args([program, "-c", "echo \"$0\""])
        };
        assert_eq!(start("mios-toml-get").ok()?, "mios-toml-get\n");
        start("mios-none").refused("mios-none is not built")?;
        Ok(())
    }),
    ("the advisory audit scans every lock file and refuses settings it cannot read", || {
        let good = "[ci.rust_audit]\ntool_version = \"1.2.3\"\nargs = [\"--deny\", \"warnings\"]\n\
                    lockfiles = [\"a.lock\", \"b.lock\"]\n";
        const WORKSPACE: [&str; 3] = ["Cargo.toml", "Cargo.lock", "deny.toml"];
        let audit = |settings: &str, files: &[&str]| {
            let dir = checkout(settings, &["tools/mios-rust-audit.sh"]);
            write(&dir.path().join("a.lock"), "");
            write(&dir.path().join("b.lock"), "");
            for file in files {
                write(&dir.path().join("tools/native").join(file), "");
            }
            let cargo = "#!/bin/sh\necho \"$*\" >>log\n[ \"$*\" != 'audit --version' ] || echo cargo-audit 1.2.3\n";
            stand_in(&dir.path().join("bin"), "cargo", cargo);
            let done = script(dir.path(), "tools/mios-rust-audit.sh").done();
            let log = fs::read_to_string(dir.path().join("log")).unwrap_or_default();
            let root = format!("{}/", dir.path().display());
            done.map(|done| (done.code, log.replace(&root, "")))
        };
        let calls = "metadata --manifest-path tools/native/Cargo.toml --locked --no-deps --format-version 1\n\
                     deny --version\ndeny --manifest-path tools/native/Cargo.toml check\naudit --version\naudit --deny warnings --file a.lock\naudit --deny warnings --file b.lock\n";
        assert_eq!(audit(good, &WORKSPACE)?, (0, calls.into()));
        // The workspace of the native tools has one lock file and its policy.
        let stray = ["Cargo.toml", "Cargo.lock", "deny.toml", "one/Cargo.lock"];
        for files in [&WORKSPACE[1..], &WORKSPACE[..2], &["Cargo.toml", "deny.toml"], &stray] {
            assert_eq!(audit(good, files)?, (1, String::new()), "{files:?}");
        }
        for (from, to) in [
            ("tool_version", "version"),
            ("args", "words"),
            ("\"a.lock\", \"b.lock\"", ""),
            ("[ci", "[[ci"),
        ] {
            let (code, log) = audit(&good.replace(from, to), &WORKSPACE)?;
            assert_ne!(code, 0, "{to}");
            lacks(&log, &["--file"])?;
        }
        Ok(())
    }),
    ("the template gate fails on settings it cannot read instead of passing with none", || {
        let good = "[template_gate]\nstages = []\nproducers = [{ path = \"tools/a.py\" }]\n";
        for (settings, says) in [
            (good, "no golden byte-parity command"),
            ("[template_gate", "cannot parse"),
            ("[template_gate]\nproducers = [{ parity = \"x\" }]\n", "path is not set"),
        ] {
            let dir = checkout(settings, &["tools/template-gate.sh"]);
            for only in [&["--guard-only"][..], &[]] {
                script(dir.path(), "tools/template-gate.sh").args(only).refused(says)?;
            }
        }
        let none = checkout("[ports]\n", &["tools/template-gate.sh"]);
        script(none.path(), "tools/template-gate.sh").refused("template_gate.stages is not set")?;
        let dir = checkout(good, &["tools/template-gate.sh"]);
        write(&dir.path().join("tools/a.py"), "");
        let run = script(dir.path(), "tools/template-gate.sh");
        has(&run.ok()?, &["producer present: tools/a.py", "all stages passed"])
    }),
    ("the offline installer takes the archive that the stick's settings name", || {
        let settings = |archive: &str| format!("[field.data_partition]\nlabel = \"D\"\nimage_archive = {archive}\n");
        let dir = checkout(&settings("\"own.tar\""), &["tools/install.sh"]);
        let at = |path: &str| dir.path().join(path);
        stand_in(&at("bin"), "blkid", "#!/bin/sh\nexit 2\n");
        stand_in(&at("bin"), "mios-install", "#!/bin/sh\necho \"$5\"\n");
        for file in ["own.tar", "a b.tar"] {
            write(&at("usb/D").join(file), "");
        }
        write(&at("usb/D/mios.toml"), "");
        for (stick, archive) in [
            (settings("\" /a b.tar \""), "D/a b.tar"),
            (settings("\"\""), "D/own.tar"),
            ("[broken".into(), "D/own.tar"),
            (settings("\"../a b.tar\""), "MiOS-Repo/mios-latest.tar"),
        ] {
            write(&at("usb/MiOS-Repo/mios.toml"), &stick);
            let run = script(dir.path(), "tools/install.sh").env("MIOS_USB_MP", at("usb"));
            let out = run.args(["--target-disk", "/dev/null", "--dry-run"]).ok()?;
            assert_eq!(out, format!("oci-archive:{}\n", at("usb").join(archive).display()), "{stick}");
        }
        Ok(())
    }),
    ("the console image check wants every kernel argument of the settings, and at least one", || {
        let dir = checkout("", &["tools/ps5-verify-image.sh"]);
        write(&dir.path().join("r/usr/lib/bootc/kargs.d/10-mios-ps5.toml"), "kargs = [\"a=1\", \"b\"]");
        for (settings, says) in [
            ("[ps5]\nkargs = [\"a=1\", \"b\"]", "PASS boot-kargs             2 [ps5].kargs present"),
            ("[ps5]\nkargs = [\"a=1\", \"c\"]", "FAIL boot-kargs             kargs missing: c"),
            ("[ps5]\nkargs = []", "FAIL boot-kargs             no [ps5].kargs"),
            ("[ps5", "FAIL boot-kargs             no [ps5].kargs"),
        ] {
            write(&dir.path().join(TOML), settings);
            let run = script(dir.path(), "tools/ps5-verify-image.sh").args(["--rootfs", "r"]);
            run.refused(says)?;
        }
        Ok(())
    }),
    ("a verification snapshot goes where the settings say", || {
        let dir = checkout("", &["tools/mios-verify-snapshot"]);
        let to = dir.path().join("snapshots");
        let commit = "git init -q && git -c user.name=t -c user.email=t@example.invalid commit -q --allow-empty -m one";
        run("sh").args(["-c", commit]).dir(dir.path()).ok()?;
        for (reference, code) in [("HEAD", 0), ("none", 2)] {
            let settings = format!("[verify_snapshot]\nroot = \"{}\"\ndefault_ref = \"{reference}\"\n", to.display());
            write(&dir.path().join(TOML), &settings);
            let done = script(dir.path(), "tools/mios-verify-snapshot").args(["create"]).done()?;
            assert_eq!(done.code, code, "{}", done.err);
            assert_eq!(Path::new(done.out.trim()).starts_with(&to), code == 0);
        }
        Ok(())
    }),
    ("just supply-chain checks every workspace of the settings and fails without them", || {
        let good = "[rust.supply_chain]\nworkspaces = [\"one\", \"two\"]\n";
        for (settings, wanted) in [(good, 0), ("[rust.supply_chain]\n", 1), ("[rust", 1)] {
            let dir = checkout(settings, &[]);
            for workspace in ["one", "two"] {
                fs::create_dir(dir.path().join(workspace))?;
            }
            let cargo = "#!/bin/sh\n[ \"$2\" = --version ] || echo \"${PWD##*/} $*\"\n";
            stand_in(&dir.path().join("bin"), "cargo", cargo);
            let done = recipe(dir.path(), "supply-chain").done()?;
            assert_eq!(done.code, wanted, "{}", done.err);
            let ran = ["one deny check", "one audit", "two deny check", "two audit"];
            if wanted == 0 { has(&done.out, &ran)? } else { lacks(&done.out, &ran)? }
        }
        Ok(())
    }),
    ("just build-core builds the floor profile, with the Portal only if that profile has its phase", || {
        let shipped = text(TOML);
        let phase = setting(&["desktop", "portal", "gecko", "phase_script"]).as_str().unwrap();
        let phases = setting(&["build", "phases", "list"]).as_array().unwrap();
        let portal = phases.iter().find(|p| p["script"].as_str() == Some(phase)).unwrap();
        let portal = format!("\"{}\"", portal["name"].as_str().unwrap());
        // The floor profile's own list comes first after its heading.
        let (before, floor) = shipped.split_once("\n[profiles.core]\n").unwrap();
        let without = format!("{before}\n[profiles.core]\n{}", floor.replacen(&portal, "\"cleanup\"", 1));
        for (settings, wanted) in [
            (shipped.to_owned(), Ok("required")),
            (without, Ok("skip")),
            (shipped.replace("\nfloor            = true\n", "\n"), Err("no floor profile")),
            (shipped.replace("\nphase_script = ", "\nscript = "), Err("Portal phase")),
        ] {
            let dir = checkout(&settings, &[]);
            let tag = "#!/bin/sh\n[ \"$*\" = 'image core_local_tag' ] && echo core:tag\n";
            stand_in(&dir.path().join("usr/libexec/mios"), "mios-toml-get", tag);
            let just = "#!/bin/sh\necho \"$* $MIOS_LOCAL_TAG $MIOS_PROFILES_DEFAULT $MIOS_BUILD_PORTAL\"\n";
            stand_in(&dir.path().join("bin"), "just", just);
            let build = recipe(dir.path(), "build-core");
            match wanted {
                Ok(portal) => assert_eq!(build.ok()?, format!("build core:tag core {portal}\n")),
                Err(why) => {
                    assert_eq!(code(recipe(dir.path(), "build-core"))?, 3);
                    lacks(&build.refused(why)?, &["build core:tag"])?;
                }
            }
        }
        Ok(())
    }),
    ("just gate-rust-coverage refuses less than the floor, and a ratchet only raises it", || {
        for (percent, floor, mode, wanted, after) in [
            ("50.0", "50.0", "check", 0, "50.0"),
            ("40.0", "50.0", "check", 1, "50.0"),
            ("40.0", "50.0", "ratchet", 1, "50.0"),
            ("63.47", "50", "ratchet", 0, "63.4"),
            ("63.47", "0.0", "check", 0, "0.0"),
            ("50.04", "50.0", "ratchet", 0, "50.0"),
            ("0", "0.0", "ratchet", 1, "0.0"),
            ("\"x\"", "0.0", "ratchet", 1, "0.0"),
        ] {
            let dir = covered(percent, floor);
            let done = recipe(dir.path(), "gate-rust-coverage").env("MODE", mode).done()?;
            let what = format!("{percent} {floor} {mode}: {done:?}");
            assert_eq!(done.code, wanted, "{what}");
            assert_eq!(done.out.contains("FAIL b fell below its floor"), percent == "40.0", "{what}");
            let kept = fs::read_to_string(dir.path().join(TOML))?;
            let first = if mode == "ratchet" && wanted == 0 { after } else { "0.0" };
            has(&kept, &["# kept\n", &format!("\nfloor = {first} # first\n"), &format!("\nfloor     = {after} # kept too\n")])?;
        }
        Ok(())
    }),
];
