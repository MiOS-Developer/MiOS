// AI-hint: Saves a screenshot of the desktop to a file with the first capture backend that works, or with the one the settings name.
// AI-related: usr/libexec/mios/mios-computer-use
use super::{
    cu_base::{cu, env, have_wayland, which, PROG},
    cu_portal,
};
use crate::support::{run, Finished, Outcome};
use std::{
    fs::{self, File},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[];

const SLOW: Option<Duration> = Some(Duration::from_secs(30));
/// In the order they are tried. Only `wsl_windows` has other names in the settings.
const BACKENDS: &[&str] = &[
    "native",
    "portal",
    "grim",
    "gnome",
    "spectacle",
    "wsl_windows",
];
const WINDOWS_POWERSHELL: &str = "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe";
const WINDOWS_CAPTURE: &str = "\
$p=Join-Path $env:TEMP ('mios-cu-'+[guid]::NewGuid().ToString('N')+'.png');\
Add-Type -AssemblyName System.Windows.Forms,System.Drawing;\
$b=[System.Windows.Forms.SystemInformation]::VirtualScreen;\
$bmp=New-Object System.Drawing.Bitmap($b.Width,$b.Height);\
$g=[System.Drawing.Graphics]::FromImage($bmp);\
$g.CopyFromScreen($b.X,$b.Y,0,0,$bmp.Size);\
$bmp.Save($p,[System.Drawing.Imaging.ImageFormat]::Png);\
$g.Dispose();$bmp.Dispose();Write-Output $p";

/// Capture the desktop to `out` and print which backend did it. A backend counts as working when it
/// reports success and leaves a non-empty file; `[computer_use].capture_backend` picks just one.
pub fn capture(out: &str) -> Outcome<()> {
    // Spelled the short way, like the message: `./a//o.png/` is a/o.png.
    let parts = Path::new(out).components();
    let mut path: PathBuf = parts.filter(|part| *part != Component::CurDir).collect();
    if path.as_os_str().is_empty() {
        path.push(".");
    }
    let out = path.to_str().ok_or("unusable output path")?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let wanted = match cu("capture_backend").as_deref() {
        Some("wsl" | "windows") => Some("wsl_windows"),
        Some("wsl_windows") | None => None,
        Some(name) => BACKENDS.iter().copied().find(|known| *known == name),
    };
    let done = BACKENDS
        .iter()
        .filter(|name| wanted.is_none_or(|only| only == **name))
        .find(|name| attempt(name, out) && has_content(&path))
        .ok_or(
            "no working capture backend (install mios-shot / grim / gnome-screenshot / spectacle, \
             or enable the Screenshot portal)",
        )?;
    println!("[{PROG}] screenshot saved to {out} (backend={done})");
    Ok(())
}

fn has_content(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

/// The finished command, or None when it did not start or end in time. `run` alone would wait for
/// ever on a process the command left behind with its output open.
fn finish(argv: &[&str], limit: Option<Duration>) -> Option<Finished> {
    let Some(end) = limit else {
        return run(argv, None, None).ok();
    };
    let argv: Vec<String> = argv.iter().map(|arg| arg.to_string()).collect();
    let (tell, told) = mpsc::channel();
    thread::spawn(move || {
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let _ = tell.send(run(&argv, None, limit));
    });
    // The extra second is for `run` to kill and reap the command itself.
    let done = told.recv_timeout(end + Duration::from_secs(1)).ok()?.ok()?;
    (!done.timed_out).then_some(done)
}

fn attempt(backend: &str, out: &str) -> bool {
    let ran = |argv: &[&str], limit| finish(argv, limit).is_some_and(|done| done.code == 0);
    match backend {
        "native" => {
            let argv = ["mios-shot", "all", "--quiet", "--no-copy", "--file", out];
            have_wayland() && ran(&argv, SLOW)
        }
        "portal" => cu_portal::screenshot(Path::new(out)),
        "grim" => ran(&["grim", out], None),
        "gnome" => ran(&["gnome-screenshot", "-f", out], None),
        "spectacle" => ran(&["spectacle", "-b", "-n", "-o", out], None),
        _ => windows(out).is_ok(),
    }
}

/// Windows saves to its own temporary folder; the file is moved from there to `out`.
fn windows(out: &str) -> Outcome<()> {
    if !Path::new("/mnt/wslg").exists() && env("WSL_DISTRO_NAME").is_none() {
        return Err("not a WSL guest".into());
    }
    let shell = which("powershell.exe").unwrap_or_else(|| WINDOWS_POWERSHELL.into());
    let shell = shell.to_str().ok_or("unusable powershell.exe path")?;
    let argv = [
        shell,
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        WINDOWS_CAPTURE,
    ];
    let shot = finish(&argv, SLOW).ok_or("Windows capture failed")?;
    let text = std::str::from_utf8(&shot.stdout)?;
    let saved = text
        .split(char::is_control)
        .map(str::trim)
        .rfind(|line| !line.is_empty());
    let saved = saved
        .filter(|_| shot.code == 0)
        .ok_or("Windows capture failed")?;
    let limit = Some(Duration::from_secs(5));
    let found = finish(&["wslpath", "-u", saved], limit).ok_or("no answer from wslpath")?;
    let from = std::str::from_utf8(&found.stdout)?.trim();
    let meta = fs::metadata(from)?;
    let same = |to: fs::Metadata| (to.dev(), to.ino()) == (meta.dev(), meta.ino());
    if !meta.is_file() || fs::metadata(out).is_ok_and(same) {
        return Err("the picture cannot be copied".into());
    }
    // Not fs::copy: it would also give `out` the wide-open mode of a file on a Windows drive.
    let mut source = File::open(from)?;
    std::io::copy(&mut source, &mut File::create(out)?)?;
    Ok(fs::remove_file(from)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::PermissionsExt, process::Command};

    /// Not a test of its own: `shoot` runs it in a process with its own environment.
    #[test]
    fn child() {
        if let Some(out) = env("CU_SCREEN_TEST_OUT") {
            if let Err(e) = capture(&out) {
                println!("[error] {e}");
            }
        }
    }

    /// Capture to new/o.png with only these stub commands on PATH; the line printed, without the
    /// directory, and the commands that ran.
    fn shoot(dir: &Path, stubs: &[(&str, &str)], vars: &[(&str, &str)]) -> (String, String) {
        let (bin, log) = (dir.join("bin"), dir.join("log"));
        let _ = fs::remove_dir_all(&bin);
        let _ = fs::remove_file(&log);
        fs::create_dir(&bin).unwrap();
        for (name, body) in stubs {
            let stub = bin.join(name);
            let text = format!("#!/bin/sh\necho {name} >>{}\n{body}\n", log.display());
            fs::write(&stub, text).unwrap();
            fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let done = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "port::cu_screen::tests::child", "--nocapture"])
            .env_clear()
            .env("PATH", &bin)
            .env("HOME", dir)
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
            .env("CU_SCREEN_TEST_OUT", dir.join("new/o.png"))
            .envs(vars.iter().copied())
            .output()
            .unwrap();
        let text = String::from_utf8(done.stdout).unwrap();
        let said = text.lines().find_map(|line| Some(&line[line.find('[')?..]));
        let said = said.unwrap_or(&text);
        let ran = fs::read_to_string(log).unwrap_or_default();
        (
            said.replace(&format!("{}/", dir.display()), ""),
            ran.replace('\n', " "),
        )
    }

    fn saved(backend: &str) -> String {
        format!("[mios-computer-use] screenshot saved to new/o.png (backend={backend})")
    }

    #[test]
    fn the_first_backend_that_leaves_an_image_wins() {
        let dir = tempfile::tempdir().unwrap();
        let stubs = [
            ("mios-shot", "exit 1"),
            ("grim", ":>\"$1\""),
            ("gnome-screenshot", "echo \"$@\" >\"$2\""),
            ("spectacle", "echo \"$@\" >\"$4\""),
        ];
        let wayland = [("WAYLAND_DISPLAY", "w")];
        assert_eq!(
            shoot(dir.path(), &stubs, &wayland),
            (saved("gnome"), "mios-shot grim gnome-screenshot ".into())
        );
        // Without a Wayland display the native tool is not even started.
        let (_, ran) = shoot(dir.path(), &stubs, &[]);
        assert_eq!(ran, "grim gnome-screenshot ");
    }

    #[test]
    fn the_native_tool_is_asked_to_be_quiet() {
        let dir = tempfile::tempdir().unwrap();
        let stubs = [("mios-shot", "echo \"$@\" >\"$5\"")];
        let vars = [
            ("WAYLAND_DISPLAY", "w"),
            ("MIOS_CU_CAPTURE_BACKEND", "native"),
        ];
        assert_eq!(shoot(dir.path(), &stubs, &vars).0, saved("native"));
        let out = dir.path().join("new/o.png");
        let asked = format!("all --quiet --no-copy --file {}\n", out.display());
        assert_eq!(fs::read_to_string(out).unwrap(), asked);
    }

    #[test]
    fn a_path_is_used_and_printed_the_short_way() {
        let dir = tempfile::tempdir().unwrap();
        let out = format!("{}/.//new/./o.png/", dir.path().display());
        let stubs = [("grim", "echo >\"$1\"")];
        let vars = [("CU_SCREEN_TEST_OUT", out.as_str())];
        assert_eq!(shoot(dir.path(), &stubs, &vars).0, saved("grim"));
    }

    #[test]
    fn a_command_that_leaves_its_output_open_does_not_block() {
        let limit = Some(Duration::from_millis(100));
        let start = std::time::Instant::now();
        assert!(finish(&["sh", "-c", "sleep 5 &"], limit).is_none());
        assert!(finish(&["sleep", "5"], limit).is_none());
        assert!(start.elapsed() < Duration::from_secs(4));
        assert_eq!(finish(&["true"], limit).unwrap().code, 0);
    }

    #[test]
    fn a_named_backend_is_the_only_one_tried() {
        let dir = tempfile::tempdir().unwrap();
        let stubs = [("grim", "exit 1"), ("spectacle", "echo \"$@\" >\"$4\"")];
        let only = |name| shoot(dir.path(), &stubs, &[("MIOS_CU_CAPTURE_BACKEND", name)]);
        let (said, ran) = only("grim");
        assert!(said.starts_with("[error] no working capture backend (install mios-shot / grim"));
        assert_eq!(ran, "grim ");
        assert_eq!(only("spectacle"), (saved("spectacle"), "spectacle ".into()));
        // An unknown name means every backend.
        assert_eq!(only("bogus").1, "grim spectacle ");
    }

    #[test]
    fn a_windows_capture_is_moved_without_its_mode() {
        let dir = tempfile::tempdir().unwrap();
        let shot = dir.path().join("shot.png");
        fs::write(&shot, "png").unwrap();
        fs::set_permissions(&shot, fs::Permissions::from_mode(0o777)).unwrap();
        let out = dir.path().join("new/o.png");
        fs::create_dir(dir.path().join("new")).unwrap();
        fs::write(&out, "").unwrap();
        fs::set_permissions(&out, fs::Permissions::from_mode(0o600)).unwrap();
        let path = format!("[ \"$2\" = 'C:\\s.png' ] && echo {}", shot.display());
        let stubs = [
            (
                "powershell.exe",
                "printf 'note\\r\\nC:\\\\s.png\\r\\n\\r\\n'",
            ),
            ("wslpath", path.as_str()),
        ];
        let vars = [
            ("WSL_DISTRO_NAME", "d"),
            ("MIOS_CU_CAPTURE_BACKEND", "windows"),
        ];
        let (said, ran) = shoot(dir.path(), &stubs, &vars);
        assert_eq!(
            (said, ran.as_str()),
            (saved("wsl_windows"), "powershell.exe wslpath ")
        );
        assert_eq!(fs::read(&out).unwrap(), b"png");
        assert_eq!(out.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!shot.exists());

        // Neither the picture itself nor a directory is copied over the output.
        let own = [stubs[0], ("wslpath", "echo \"$CU_SCREEN_TEST_OUT\"")];
        assert!(shoot(dir.path(), &own, &vars).0.starts_with("[error]"));
        assert_eq!(fs::read(&out).unwrap(), b"png");
        fs::create_dir(&shot).unwrap();
        assert!(shoot(dir.path(), &stubs, &vars).0.starts_with("[error]"));
        assert_eq!(fs::read(&out).unwrap(), b"png");
    }
}
