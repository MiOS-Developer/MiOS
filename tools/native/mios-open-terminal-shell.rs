// AI-hint: Native executable adapter for Open Terminal's single-executable SHELL contract.
// AI-related: /usr/share/mios/templates/rust, [terminal.tuis], [open_terminal.shell], mios-bashrc
// AI-functions: main
// Scaffolded by miosd scaffold rust; configuration resolved from native layered SSOT.

use std::os::unix::process::CommandExt;
use std::process::Command;

/// The shell's argv and its extra KEY=value environment, in order.
type ShellPlan = (Vec<String>, Vec<(String, String)>);

fn shell_plan(config: &toml::Value) -> Result<ShellPlan, String> {
    let shell = config
        .get("open_terminal")
        .and_then(|v| v.get("shell"))
        .ok_or("missing open_terminal.shell")?;
    let id = shell
        .get("native_tui")
        .and_then(toml::Value::as_str)
        .ok_or("missing open_terminal.shell.native_tui")?;
    let interactive = shell
        .get("interactive")
        .and_then(toml::Value::as_bool)
        .ok_or("missing boolean open_terminal.shell.interactive")?;
    let mut argv = mios_resolver::terminal_tuis::catalog(config)?
        .into_iter()
        .find(|row| row.id == id)
        .ok_or("configured native shell is absent from terminal.tuis")?
        .argv;
    if interactive {
        argv.push("-i".into());
    }
    let values = shell
        .get("environment")
        .and_then(toml::Value::as_array)
        .ok_or("missing open_terminal.shell.environment")?;
    let mut environment = Vec::new();
    for value in values {
        let (key, value) = value
            .as_str()
            .and_then(|v| v.split_once('='))
            .ok_or("shell environment must contain KEY=value strings")?;
        if key.is_empty()
            || key.bytes().enumerate().any(|(i, c)| {
                !(c == b'_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit()))
            })
            || value.chars().any(char::is_control)
        {
            return Err("invalid shell environment entry".into());
        }
        if environment.iter().any(|(existing, _)| existing == key) {
            return Err("duplicate shell environment key".into());
        }
        environment.push((key.to_owned(), value.to_owned()));
    }
    Ok((argv, environment))
}

fn main() {
    let (argv, environment) = mios_resolver::resolve_merged(None, false)
        .map_err(|_| "native configuration resolution failed".to_owned())
        .and_then(|config| shell_plan(&config))
        .unwrap_or_else(|_| {
            eprintln!("MiOS native shell configuration is invalid");
            std::process::exit(78);
        });
    let program = &argv[0];
    let mut child = Command::new(program);
    child.args(&argv[1..]).envs(environment);
    let error = child.exec();
    eprintln!("MiOS native shell could not start ({:?})", error.kind());
    std::process::exit(126);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> toml::Value {
        toml::from_str(
            r#"
            [open_terminal.shell]
            native_tui = "terminal-shell"
            interactive = true
            environment = ["MIOS_SESSION_BARE=1", "MIOS_TMUX_HELPER=1"]
            [terminal.tui_launcher]
            sections = ["shell"]
            [[terminal.tuis]]
            id = "terminal-shell"
            label = "Native shell"
            section = "shell"
            mode = "window"
            argv = ["/bin/bash", "--noprofile", "--rcfile", "/native shell/config"]
        "#,
        )
        .unwrap()
    }

    #[test]
    fn shell_plan_preserves_argv_without_shell_expansion() {
        let (argv, environment) = shell_plan(&config()).unwrap();
        assert_eq!(
            argv,
            [
                "/bin/bash",
                "--noprofile",
                "--rcfile",
                "/native shell/config",
                "-i"
            ]
        );
        assert_eq!(environment[1], ("MIOS_TMUX_HELPER".into(), "1".into()));
    }

    #[test]
    fn shell_plan_obeys_resolved_operator_settings() {
        let mut config = config();
        config["open_terminal"]["shell"]["interactive"] = false.into();
        config["terminal"]["tuis"][0]["argv"] =
            toml::Value::Array(vec!["/bin/zsh".into(), "-f".into()]);
        assert_eq!(shell_plan(&config).unwrap().0, ["/bin/zsh", "-f"]);
    }

    #[test]
    fn shell_plan_fails_closed_on_missing_or_invalid_settings() {
        for entry in ["BAD KEY=x", "1KEY=x", "KEY=x\n", "NO_EQUALS"] {
            let mut config = config();
            config["open_terminal"]["shell"]["environment"] =
                toml::Value::Array(vec![entry.into()]);
            assert!(shell_plan(&config).is_err());
        }
        let mut config = config();
        config["open_terminal"]["shell"]["native_tui"] = "absent".into();
        assert!(shell_plan(&config).is_err());
        config["open_terminal"]["shell"]
            .as_table_mut()
            .unwrap()
            .remove("interactive");
        assert!(shell_plan(&config).is_err());
    }
}
