// AI-hint: Starts the MiOS desktop's compositor with CAP_SYS_NICE, which the Intel and NVIDIA kernel drivers demand for a
// high-priority graphics context (AMD's accepts the program that owns the screen). It is the one MiOS program with a file
// capability (cap_sys_nice=p, set by automation/65-bake-hyprland.sh). It passes the capability on only to
// /usr/bin/Hyprland with the MiOS session configuration and no loader or driver override in the environment; everything
// else starts without it. Hyprland takes it out of what its children inherit, and mios-pacing gives it up as soon as the
// graphics context exists. Without the file capability this is a plain exec.
// AI-related: tools/native/mios-gen/src/render.rs, automation/65-bake-hyprland.sh, usr/share/doc/mios/compositor-priority.md,
// AI-related: usr/share/mios/hyprland/plugins/mios-pacing/nice_cap.hpp
// AI-functions: main, trusted, pass_on

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::OsString;
    use std::os::unix::process::CommandExt;

    const COMPOSITOR: &str = "/usr/bin/Hyprland";
    const CONFIG: &str = "/usr/share/mios/hyprland/session.lua";
    const CAP_SYS_NICE: u32 = 23;

    #[repr(C)]
    struct Header {
        version: u32,
        pid: i32,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Data {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }

    /// Only the call start-hyprland makes for the MiOS session.
    pub fn trusted(args: &[OsString], env: impl Iterator<Item = OsString>) -> bool {
        let mut rest = args.iter().map(|a| a.to_str().unwrap_or("?"));
        let mut config = false;
        while let Some(a) = rest.next() {
            match a {
                "--watchdog-fd" => {
                    if rest.next().is_none_or(|n| n.parse::<u32>().is_err()) {
                        return false;
                    }
                }
                "--config" if rest.next() == Some(CONFIG) => config = true,
                "--safe-mode" | "--locked" => {}
                _ => return false,
            }
        }
        // Each of these makes the compositor load code from somewhere else.
        const FOREIGN: [&str; 9] = [
            "LD_",
            "GCONV_PATH",
            "GLIBC_TUNABLES",
            "__EGL_",
            "__GLX_",
            "LIBGL_DRIVERS_",
            "GBM_BACKEND",
            "LUA_",
            "AQ_LIBINPUT_PLUGINS",
        ];
        config
            && env
                .filter_map(|k| k.into_string().ok())
                .all(|k| !FOREIGN.iter().any(|f| k.starts_with(f)))
    }

    /// Puts CAP_SYS_NICE into the set that survives the exec of an ordinary program file.
    pub fn pass_on() -> bool {
        let header = Header {
            version: 0x2008_0522,
            pid: 0,
        };
        let mut data = [Data::default(); 2];
        // SAFETY: the kernel reads the header and fills or reads the two data blocks of this version.
        unsafe {
            if libc::syscall(libc::SYS_capget, &header, data.as_mut_ptr()) != 0
                || data[0].permitted & (1 << CAP_SYS_NICE) == 0
            {
                return false;
            }
            data[0].inheritable |= 1 << CAP_SYS_NICE;
            libc::syscall(libc::SYS_capset, &header, data.as_ptr()) == 0
                && libc::prctl(
                    libc::PR_CAP_AMBIENT,
                    libc::PR_CAP_AMBIENT_RAISE,
                    CAP_SYS_NICE as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                ) == 0
        }
    }

    pub fn run() -> String {
        let args: Vec<OsString> = std::env::args_os().skip(1).collect();
        // `--check`: does this machine pass the capability on? mios-gen asks before it starts a session this way.
        if args.len() == 1 && args[0] == "--check" {
            std::process::exit(i32::from(!pass_on()));
        }
        // start-hyprland asks for this signal at its own end; starting a program with a file capability clears it.
        // SAFETY: plain system call.
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) };
        if trusted(&args, std::env::vars_os().map(|(k, _)| k)) {
            pass_on();
        }
        let error = std::process::Command::new(COMPOSITOR).args(&args).exec();
        format!("{COMPOSITOR}: {error}")
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn ask(args: &[&str], env: &[&str]) -> bool {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            trusted(&args, env.iter().map(OsString::from))
        }

        #[test]
        fn only_the_mios_session_gets_the_capability() {
            let session = ["--watchdog-fd", "4", "--config", CONFIG];
            assert!(ask(&session, &["HOME", "AQ_DRM_DEVICES"]));
            assert!(ask(
                &["--watchdog-fd", "4", "--safe-mode", "--config", CONFIG],
                &[]
            ));
            assert!(!ask(&["--config", "/home/someone/hypr.lua"], &[]));
            assert!(!ask(&["--config", CONFIG, "--config", "/tmp/x.lua"], &[]));
            assert!(
                !ask(&["--watchdog-fd", "4"], &[]),
                "the user's own configuration"
            );
            assert!(!ask(&["--watchdog-fd", "x", "--config", CONFIG], &[]));
            assert!(!ask(&["--version"], &[]));
            for k in [
                "LD_PRELOAD",
                "LD_LIBRARY_PATH",
                "__EGL_VENDOR_LIBRARY_FILENAMES",
                "GBM_BACKENDS_PATH",
                "LUA_CPATH",
            ] {
                assert!(!ask(&session, &["HOME", k]), "{k}");
            }
        }
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    eprintln!("mios-compositor-exec: {}", linux::run());
    #[cfg(not(target_os = "linux"))]
    eprintln!("mios-compositor-exec: Linux only");
    std::process::exit(1);
}
