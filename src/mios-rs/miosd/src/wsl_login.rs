// AI-hint: `miosd wsl-login`: the Windows host's root entry into a logind user session on a WSL guest. Runs as root
// (wsl.exe -u root), then execs [terminal.windows].login_runuser -l for the MiOS login, so pam_systemd opens a
// Class=user session and the terminal desktop and user units can start; `wsl.exe -u <user>` lands outside logind.
// The working directory travels as login_cwd_env, login_preserve_env survive the login, and every argument is
// shell-quoted for runuser -c so it arrives unchanged.
// AI-related: usr/share/mios/mios.toml [terminal.windows], usr/share/mios/windows/mios-native-client-setup.ps1,
// tools/native/mios-launch/src/main.rs, tools/native/mios-service-core/src/launcher.rs
// AI-doc: usr/share/doc/mios/manual/root.md

use std::path::Path;

/// The resolved login: the program to exec, its arguments and the variables to set first.
#[derive(Debug, PartialEq)]
pub struct Plan {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

fn env_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .enumerate()
            .all(|(i, c)| c == b'_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit()))
}

fn login_name(name: &str) -> bool {
    !name.is_empty()
        && name != "root"
        && name.len() <= 32
        && name.bytes().enumerate().all(|(i, c)| {
            c == b'_' || c.is_ascii_lowercase() || (i > 0 && (c.is_ascii_digit() || c == b'-'))
        })
}

/// POSIX shell quoting: plain words stay bare, anything else is single-quoted with embedded quotes escaped.
pub fn quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"@%+=:,./-_".contains(&c))
    {
        return arg.into();
    }
    format!("'{}'", arg.replace('\'', r"'\''"))
}

/// Build the runuser invocation from [terminal.windows].
pub fn plan(
    windows: &toml::Value,
    user: &str,
    cwd: &Path,
    command: &[String],
) -> Result<Plan, String> {
    let text = |key: &str| {
        windows
            .get(key)
            .and_then(toml::Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("SSOT terminal.windows.{key} must be a string"))
    };
    let runuser = text("login_runuser")?;
    if !runuser.starts_with('/') || runuser.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("SSOT terminal.windows.login_runuser must be an absolute guest path".into());
    }
    let cwd_env = text("login_cwd_env")?;
    if !env_name(&cwd_env) {
        return Err(
            "SSOT terminal.windows.login_cwd_env must be an environment variable name".into(),
        );
    }
    let mut keep = windows
        .get("login_preserve_env")
        .and_then(toml::Value::as_array)
        .ok_or("SSOT terminal.windows.login_preserve_env must be an array")?
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|s| env_name(s))
                .map(str::to_owned)
                .ok_or_else(|| {
                    "SSOT terminal.windows.login_preserve_env holds a non-variable name".to_string()
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if !login_name(user) {
        return Err(format!("{user:?} is not an unprivileged login name"));
    }
    if command.is_empty() {
        return Err("no command to run in the login session".into());
    }
    let cwd = cwd.to_str().ok_or("the working directory is not UTF-8")?;
    keep.push(cwd_env.clone());
    let quoted: Vec<String> = command.iter().map(|a| quote(a)).collect();
    Ok(Plan {
        program: runuser,
        args: vec![
            "-l".into(),
            user.into(),
            "-w".into(),
            keep.join(","),
            "-c".into(),
            format!("cd -- \"${cwd_env}\" && exec {}", quoted.join(" ")),
        ],
        env: vec![(cwd_env, cwd.into())],
    })
}

/// An interactive Windows/WSL terminal needs a controlling PTY in the
/// authenticated guest login. Without the runuser relay, ConPTY updates the
/// outer winsize but the guest tmux client never receives SIGWINCH.
fn configure_login_terminal(plan: &mut Plan, interactive: bool) {
    if interactive {
        plan.args.insert(0, "--pty".into());
    }
}

/// Resolve the layered SSOT and replace this process with the login. Returns only on failure.
pub fn run(user: &str, command: &[String]) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    if unsafe { libc::geteuid() } != 0 {
        return Err(
            "wsl-login runs as root (wsl.exe -u root) and drops to the MiOS login itself".into(),
        );
    }
    let doc = mios_resolver::resolve_merged(None, false).map_err(|e| e.to_string())?;
    let windows = doc
        .get("terminal")
        .and_then(|t| t.get("windows"))
        .ok_or("SSOT [terminal.windows] is missing")?;
    let cwd = std::env::current_dir().map_err(|e| format!("working directory: {e}"))?;
    let mut plan = plan(windows, user, &cwd, command)?;
    let interactive = unsafe { libc::isatty(libc::STDIN_FILENO) } == 1
        && unsafe { libc::isatty(libc::STDOUT_FILENO) } == 1;
    configure_login_terminal(&mut plan, interactive);
    let error = std::process::Command::new(&plan.program)
        .args(&plan.args)
        .envs(plan.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .exec();
    Err(format!("could not start {}: {error}", plan.program))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn windows() -> toml::Value {
        toml::toml! {
            login_runuser = "/usr/sbin/runuser"
            login_cwd_env = "MIOS_LOGIN_CWD"
            login_preserve_env = ["WT_SESSION", "WT_PROFILE_ID", "WSLENV", "COLORTERM"]
        }
        .into()
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn plans_a_login_shell_with_the_kept_variables_and_the_working_directory() {
        let plan = plan(
            &windows(),
            "user",
            Path::new("/mnt/c/Users/user"),
            &args(&["/usr/libexec/mios/mios-terminal", "--action", "ai"]),
        )
        .expect("plan");
        assert_eq!(plan.program, "/usr/sbin/runuser");
        assert_eq!(
            plan.args,
            args(&[
                "-l",
                "user",
                "-w",
                "WT_SESSION,WT_PROFILE_ID,WSLENV,COLORTERM,MIOS_LOGIN_CWD",
                "-c",
                "cd -- \"$MIOS_LOGIN_CWD\" && exec /usr/libexec/mios/mios-terminal --action ai",
            ])
        );
        assert_eq!(
            plan.env,
            vec![("MIOS_LOGIN_CWD".into(), "/mnt/c/Users/user".into())]
        );
    }

    #[test]
    fn forwards_terminal_resize_only_for_interactive_logins() {
        let mut plain = plan(
            &windows(),
            "user",
            Path::new("/mnt/c/Users/user"),
            &args(&["/usr/libexec/mios/mios-terminal"]),
        )
        .unwrap();
        let original = plain.args.clone();
        configure_login_terminal(&mut plain, false);
        assert_eq!(plain.args, original);
        configure_login_terminal(&mut plain, true);
        assert_eq!(plain.args[0], "--pty");
        assert_eq!(&plain.args[1..], original.as_slice());
    }

    #[test]
    fn quoted_arguments_survive_a_real_shell_unchanged() {
        let originals = args(&[
            "a b",
            "it's",
            "$HOME",
            "",
            "x;y",
            "*",
            "new\nline",
            "--flag=v",
        ]);
        let quoted: Vec<String> = originals.iter().map(|a| quote(a)).collect();
        let out = std::process::Command::new("sh")
            .args(["-c", &format!("printf '%s\\0' {}", quoted.join(" "))])
            .output()
            .expect("sh");
        let got: Vec<String> = String::from_utf8(out.stdout)
            .expect("utf8")
            .split_terminator('\0')
            .map(str::to_owned)
            .collect();
        assert_eq!(got, originals);
    }

    #[test]
    fn negative_root_and_malformed_names_are_refused() {
        let cmd = args(&["/bin/true"]);
        for user in ["root", "", "Bad", "x y", "-x", "a;b"] {
            assert!(
                plan(&windows(), user, Path::new("/"), &cmd).is_err(),
                "{user:?}"
            );
        }
        assert!(plan(&windows(), "user", Path::new("/"), &[]).is_err());
    }

    #[test]
    fn negative_unsafe_ssot_values_are_refused() {
        let cmd = args(&["/bin/true"]);
        for (key, value) in [
            ("login_runuser", toml::Value::from("runuser")),
            ("login_runuser", toml::Value::from("/usr/sbin/runuser -x")),
            ("login_cwd_env", toml::Value::from("A-B")),
            ("login_cwd_env", toml::Value::from("1X")),
            (
                "login_preserve_env",
                toml::Value::from(vec!["OK", "NOT;OK"]),
            ),
        ] {
            let mut table = windows();
            table
                .as_table_mut()
                .expect("table")
                .insert(key.into(), value);
            assert!(plan(&table, "user", Path::new("/"), &cmd).is_err(), "{key}");
        }
    }
}
