// AI-hint: How `mios-inputd serve` starts, idles and fails, in a private root without any device, compositor or login service.
// AI-related: tools/native/mios-inputd/src/runtime.rs, usr/lib/systemd/user/mios-inputd.service
use crate::{lacks, uid, until, Host, Running, BIN};
use std::{
    fs,
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::PermissionsExt, process::CommandExt},
    },
    process::Command,
};

const TTY: &str = "TYPE=tty\nVTNR=7\nTTY=tty7";

/// A root folder that is all serve can see, with this user's session active on its seat.
struct Private {
    host: Host,
    user: u32,
}
impl Private {
    fn new(session: &str, uinput: bool) -> Private {
        let pad =
            "[keybindings.global.controller]\nlegacy_pad_state_path = \"/run/runtime/pad.bin\"\n";
        let private = Private {
            host: Host::with(pad),
            user: if uid() == 0 { 1000 } else { uid() },
        };
        let (host, user) = (&private.host, private.user);
        host.write(
            &format!("run/systemd/users/{user}"),
            "STATE=active\nDISPLAY=fixture\n",
        );
        host.write("run/systemd/seats/seat-fixture", "ACTIVE=fixture\n");
        host.write(
            "run/systemd/sessions/fixture",
            &format!("UID={user}\n{session}\nSEAT=seat-fixture\nACTIVE=1\n"),
        );
        for folder in ["bin", "dev/input", "run/runtime"] {
            fs::create_dir_all(host.path(folder)).unwrap();
        }
        fs::copy(BIN, host.path("bin/mios-inputd")).unwrap();
        // The shipped program is static; a build for another target brings the libraries it names.
        let named = Command::new("ldd").arg(BIN).output();
        let named = named.map_or(String::new(), |out| {
            String::from_utf8_lossy(&out.stdout).into_owned()
        });
        for library in named
            .split_whitespace()
            .filter(|word| word.starts_with("/lib"))
        {
            let inside = host.path(&library[1..]);
            fs::create_dir_all(inside.parent().unwrap()).unwrap();
            fs::copy(library, inside).unwrap();
        }
        // Only a file, for the access check: no device can be made through it.
        if uinput {
            host.write("dev/uinput", "");
            private.mode("dev/uinput", 0o666);
        }
        private.mode("", 0o755);
        private.mode("run", 0o755);
        private.mode("run/runtime", 0o700);
        private.own("run/runtime");
        private
    }
    fn mode(&self, name: &str, mode: u32) {
        fs::set_permissions(self.host.path(name), fs::Permissions::from_mode(mode)).unwrap();
    }
    fn own(&self, name: &str) {
        std::os::unix::fs::chown(self.host.path(name), Some(self.user), Some(self.user)).unwrap();
    }
    /// The running program and its root; None when this machine cannot confine it.
    fn serve(self) -> Option<(Running, Private)> {
        let mut command = if uid() == 0 {
            let root = std::ffi::CString::new(self.host.dir.path().as_os_str().as_bytes()).unwrap();
            let user = self.user;
            let mut command = Command::new("/bin/mios-inputd");
            // SAFETY: only system calls between fork and exec.
            unsafe {
                command.pre_exec(move || {
                    let confined = libc::chroot(root.as_ptr()) == 0
                        && libc::chdir(c"/".as_ptr()) == 0
                        && libc::setgroups(0, std::ptr::null()) == 0
                        && libc::setgid(user) == 0
                        && libc::setuid(user) == 0;
                    if confined {
                        Ok(())
                    } else {
                        Err(std::io::Error::last_os_error())
                    }
                });
            }
            command
        } else {
            if lacks("/usr/bin/bwrap") {
                return None;
            }
            let mut command = Command::new("/usr/bin/bwrap");
            command.arg("--bind").arg(self.host.dir.path());
            command.args(["/", "--die-with-parent", "/bin/mios-inputd"]);
            command
        };
        command
            .args(["--root", "/", "serve"])
            .env_clear()
            .env("HOME", "/run/runtime")
            .env("XDG_RUNTIME_DIR", "/run/runtime");
        Some((Running::start(&mut command), self))
    }
}

#[test]
fn switched_off_it_ends_at_once_and_well() {
    for off in ["enabled = false", "exclusive_grab = false"] {
        let host = Host::with(&format!("[keybindings.global.controller]\n{off}\n"));
        let out = host.run(&["serve"], "");
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{said}");
        assert!(said.contains(r#""serve":"disabled""#), "{said}");
    }
}

#[test]
fn without_a_pad_or_access_it_waits_and_stops_cleanly() {
    for (session, uinput, reason) in [(TTY, false, "/dev/uinput"), ("TYPE=wayland", true, "")] {
        let Some((mut serve, _root)) = Private::new(session, uinput).serve() else {
            return;
        };
        let idle = |s: &Running| {
            let idle = s.said("discovery");
            idle.iter().any(|v| {
                v["discovery"] == "idle" && v["reason"].as_str().is_some_and(|r| r.contains(reason))
            })
        };
        assert!(until(8, || idle(&serve)), "{}", serve.log());
        // It must stay: ending here would be a restart loop.
        assert_eq!(serve.ended(1), None, "{}", serve.log());
        assert_eq!(serve.stop(), Some(0), "{}", serve.log());
        assert!(!serve.log().contains(r#""mode":"bridge""#));
    }
}

#[test]
fn a_second_owner_is_an_error() {
    let private = Private::new("TYPE=wayland", true);
    let path = private.host.path("run/runtime/mios-inputd.lock");
    let lock = fs::File::create(&path).unwrap();
    private.own("run/runtime/mios-inputd.lock");
    // SAFETY: an open descriptor.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let Some((mut serve, _root)) = private.serve() else {
        return;
    };
    assert_eq!(serve.ended(10), Some(1), "{}", serve.log());
    assert!(serve.log().contains("already owns"), "{}", serve.log());
}
