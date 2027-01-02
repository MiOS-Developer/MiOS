// AI-hint: Shared native terminal policy and monitor layouts for Windows and Linux consumers.
// AI-related: usr/share/mios/mios.toml, tools/native/mios-resolver/src/emit.rs
use serde_json::Value;

/// One validated terminal policy consumed by Linux and Windows launchers.
pub fn terminal_config(
    config: &Value,
    requested: &str,
    default_action: bool,
) -> Result<[String; 9], String> {
    let identifier = |path: &str, spaces: bool| -> Result<String, String> {
        let value = text(config, path)?;
        if !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_' || (spaces && c == b' '))
        {
            return Err(format!("Invalid SSOT tmux identifier {path}"));
        }
        Ok(value)
    };
    let selected = if requested.is_empty() && default_action {
        text(config, "/terminal/desktop/default_action")?
    } else {
        requested.into()
    };
    let actions = config
        .pointer("/keybindings/actions")
        .and_then(Value::as_array)
        .ok_or("SSOT keybindings.actions must be an array")?;
    let action = |id: &str, key: &str| -> Result<String, String> {
        let item = actions
            .iter()
            .find(|a| a["id"].as_str() == Some(id))
            .ok_or_else(|| format!("Unknown MiOS terminal action: {id}"))?;
        let value = item[key]
            .as_str()
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            .ok_or_else(|| format!("Invalid terminal action {id}.{key}"))?;
        Ok(value.into())
    };
    let path = |key: &str| -> Result<String, String> {
        let value = text(config, key)?;
        if !value.starts_with('/') {
            return Err(format!("SSOT {key} must be an absolute guest path"));
        }
        Ok(value)
    };
    Ok([
        identifier("/terminal/desktop/namespace", false)?,
        identifier("/terminal/desktop/session", false)?,
        identifier("/terminal/desktop/views/agents/window_name", true)?,
        action("agents", "command")?,
        if selected.is_empty() {
            String::new()
        } else {
            action(&selected, "command")?
        },
        if selected.is_empty() {
            String::new()
        } else {
            action(&selected, "label")?
        },
        selected,
        path("/terminal/desktop/start_directory")?,
        path("/terminal/desktop/socket_root")?,
    ])
}

/// The wsl.exe arguments that run `command` in the guest for the Windows host. A `login` command (the
/// terminal verbs) needs a logind user session: with [terminal.windows].login_handoff it enters as root
/// through login_helper (`miosd wsl-login`), which opens a pam_systemd session for `user` with
/// `runuser -l`; `wsl.exe -u <user>` lands outside logind. `-e` keeps every argument separate (no shell).
/// Other commands, and every command with the hand-off off, run directly as `user`.
pub fn guest_command_args(
    config: &Value,
    distro: &str,
    user: &str,
    directory: &str,
    login: bool,
    command: &[String],
) -> Result<Vec<String>, String> {
    if distro.is_empty() || distro.chars().any(char::is_control) {
        return Err("Invalid WSL distribution name".into());
    }
    if user.is_empty()
        || user == "root"
        || !user
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    {
        return Err("The guest login must be an unprivileged account name".into());
    }
    if command.is_empty() {
        return Err("No guest command".into());
    }
    let handoff = login
        && config
            .pointer("/terminal/windows/login_handoff")
            .and_then(Value::as_bool)
            .ok_or("SSOT terminal.windows.login_handoff must be a boolean")?;
    let mut args: Vec<String> = vec!["-d".into(), distro.into()];
    if handoff {
        let helper = config
            .pointer("/terminal/windows/login_helper")
            .and_then(Value::as_array)
            .and_then(|items| {
                items
                    .iter()
                    .map(|v| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
            })
            .filter(|h| h.first().is_some_and(|p| p.starts_with('/')))
            .ok_or("SSOT terminal.windows.login_helper must start with an absolute guest path")?;
        args.extend([
            "-u".into(),
            "root".into(),
            "--cd".into(),
            directory.into(),
            "-e".into(),
        ]);
        args.extend(helper);
        args.extend(["--user".into(), user.into(), "--".into()]);
    } else {
        args.extend([
            "-u".into(),
            user.into(),
            "--cd".into(),
            directory.into(),
            "--".into(),
        ]);
    }
    args.extend(command.iter().cloned());
    Ok(args)
}

#[cfg(test)]
mod guest_command_tests {
    use super::guest_command_args;
    use serde_json::json;

    fn config(handoff: bool) -> serde_json::Value {
        json!({"terminal": {"windows": {"login_handoff": handoff, "login_helper": ["/usr/bin/miosd", "wsl-login"]}}})
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn terminal_verbs_enter_through_the_login_helper_as_root() {
        let got = guest_command_args(
            &config(true),
            "MiOS-DEV",
            "user",
            "/home/user",
            true,
            &strings(&["/usr/libexec/mios/mios-terminal", "a b", "$HOME"]),
        )
        .expect("args");
        assert_eq!(
            got,
            strings(&[
                "-d",
                "MiOS-DEV",
                "-u",
                "root",
                "--cd",
                "/home/user",
                "-e",
                "/usr/bin/miosd",
                "wsl-login",
                "--user",
                "user",
                "--",
                "/usr/libexec/mios/mios-terminal",
                "a b",
                "$HOME",
            ])
        );
    }

    #[test]
    fn other_commands_and_the_hand_off_off_run_as_the_user() {
        let direct = strings(&[
            "-d",
            "MiOS-DEV",
            "-u",
            "user",
            "--cd",
            "/",
            "--",
            "/usr/bin/btop",
        ]);
        let cmd = strings(&["/usr/bin/btop"]);
        assert_eq!(
            guest_command_args(&config(true), "MiOS-DEV", "user", "/", false, &cmd).expect("off"),
            direct
        );
        assert_eq!(
            guest_command_args(&config(false), "MiOS-DEV", "user", "/", true, &cmd).expect("off"),
            direct
        );
    }

    #[test]
    fn negative_bad_inputs_and_ssot_are_refused() {
        let cmd = strings(&["/bin/true"]);
        assert!(guest_command_args(&config(true), "MiOS-DEV", "root", "/", true, &cmd).is_err());
        assert!(guest_command_args(&config(true), "MiOS-DEV", "a;b", "/", true, &cmd).is_err());
        assert!(guest_command_args(&config(true), "", "user", "/", true, &cmd).is_err());
        assert!(guest_command_args(&config(true), "MiOS-DEV", "user", "/", true, &[]).is_err());
        let relative = json!({"terminal": {"windows": {"login_handoff": true, "login_helper": ["miosd", "wsl-login"]}}});
        assert!(guest_command_args(&relative, "MiOS-DEV", "user", "/", true, &cmd).is_err());
        let missing = json!({"terminal": {"windows": {}}});
        assert!(guest_command_args(&missing, "MiOS-DEV", "user", "/", true, &cmd).is_err());
    }
}

/// The Windows host tmux: the native MiOS-Tmux under %LOCALAPPDATA% ([terminal.windows].mios_tmux)
/// when it is installed, else [terminal.windows].executable from PATH.
pub fn host_tmux_executable(
    config: &Value,
    local_app_data: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, String> {
    let fallback = text(config, "/terminal/windows/executable")?;
    let rel = config
        .pointer("/terminal/windows/mios_tmux")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    if let (Some(base), Some(rel)) = (local_app_data, rel) {
        let parts: Vec<&str> = rel.split(['\\', '/']).collect();
        if rel.contains(':')
            || parts
                .iter()
                .any(|p| p.is_empty() || *p == "." || *p == "..")
        {
            return Err(
                "Invalid SSOT terminal.windows.mios_tmux: a path under %LOCALAPPDATA%".into(),
            );
        }
        let candidate = parts.iter().fold(base.to_path_buf(), |p, c| p.join(c));
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Ok(std::path::PathBuf::from(fallback))
}

pub fn host_tmux_args(config: &Value, config_path: &str) -> Result<Vec<String>, String> {
    if text(config, "/terminal/windows/backend")? != "native-tmux" {
        return Err("Unsupported SSOT terminal.windows.backend".into());
    }
    let socket = text(config, "/terminal/desktop/env/windows/namespace")?;
    let session = text(config, "/terminal/desktop/env/windows/session")?;
    for name in [&socket, &session] {
        if !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        {
            return Err("Invalid native Windows tmux namespace".into());
        }
    }
    Ok(vec![
        "-L".into(),
        socket,
        "-u".into(),
        "-f".into(),
        argument(config_path)?,
        "new-session".into(),
        "-A".into(),
        "-s".into(),
        session,
        text(config, "/terminal/windows/shell")?,
    ])
}

/// Render host policy with conservative glyphs until the outer client font is verified.
pub fn host_tmux_config(config: &Value) -> Result<String, String> {
    host_tmux_config_with_font(config, false)
}

pub fn host_tmux_config_with_font(config: &Value, font_verified: bool) -> Result<String, String> {
    let rows = config
        .pointer("/terminal/scrollback_rows")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
        .ok_or("Invalid SSOT terminal.scrollback_rows")?;
    let shell = text(config, "/terminal/windows/shell")?;
    let mut doc: toml::Value =
        toml::Value::try_from(config).map_err(|e| format!("Invalid tmux SSOT: {e}"))?;
    let mut engine = crate::tmux_theme::TmuxThemeEngine::from_toml(&doc, None, None)?;
    // Native Windows owns its host workspace; Linux callbacks run in its guest tmux server.
    engine.workspace_startup = None;
    // /usr/libexec/mios/mios-sysmon-line exists only on Linux: the host status line has no sysmon segment.
    engine.sysmon = false;
    let mode = text(config, "/terminal/windows/glyph_mode")?;
    match mode.as_str() {
        "ascii" | "auto" if mode == "ascii" || !font_verified => {
            engine.style = "minimal".into();
            engine.glyph_mode = "ascii".into();
        }
        "auto" | "nerd" => (),
        _ => return Err("Invalid SSOT terminal.windows.glyph_mode".into()),
    }
    let actions = doc
        .get_mut("keybindings")
        .and_then(|v| v.get_mut("actions"))
        .and_then(toml::Value::as_array_mut)
        .ok_or("Missing SSOT keybindings.actions")?;
    for action in actions {
        let windows = action
            .get("tmux_command_windows")
            .and_then(toml::Value::as_str)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            .ok_or("Missing or invalid SSOT keybindings.actions.tmux_command_windows")?
            .to_owned();
        action
            .as_table_mut()
            .ok_or("Invalid SSOT keybinding action")?
            .insert("tmux_command".into(), toml::Value::String(windows));
    }
    let bindings = doc
        .get_mut("keybindings")
        .and_then(|v| v.get_mut("tmux"))
        .and_then(|v| v.get_mut("bindings"))
        .and_then(toml::Value::as_array_mut)
        .ok_or("Missing SSOT keybindings.tmux.bindings")?;
    for binding in bindings {
        if let Some(windows) = binding.get("command_windows") {
            let windows = windows
                .as_str()
                .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                .ok_or("Invalid SSOT keybindings.tmux.bindings.command_windows")?
                .to_owned();
            binding
                .as_table_mut()
                .ok_or("Invalid tmux binding")?
                .insert("command".into(), toml::Value::String(windows));
        } else if binding
            .get("command")
            .and_then(toml::Value::as_str)
            .is_some_and(|s| s.starts_with("run-shell"))
        {
            return Err(
                "SSOT run-shell binding requires command_windows for host execution".into(),
            );
        }
    }
    let keys = mios_unit_gen::render_keybindings_for(
        &toml::to_string(&doc).map_err(|e| e.to_string())?,
        "windows",
    )
    .map_err(|e| e.to_string())?;
    let keys = keys
        .get("usr/share/mios/tmux/mios-keys.tmux.conf")
        .ok_or("Native keybindings projection omitted tmux")?;
    let shell_line = host_default_shell(&shell)
        .map(|path| format!("set -g default-shell \"{}\"\n", tmux_quoted(&path)))
        .unwrap_or_default();
    let shell = tmux_quoted(&shell);
    // Theme and keys come from the same engines as the Linux image and runtime.
    // Terminal history wins over the cross-client keyboard history preference.
    let theme = windows_strftime(&engine.generate_config()?);
    Ok(format!("# Generated from layered MiOS SSOT by native Rust.\n{theme}\n{}\nset -g history-limit {rows}\n{shell_line}set -g default-command \"{shell}\"\nset -g automatic-rename on\nset -g automatic-rename-format \"#{{b:pane_current_command}}\"\n", windows_strftime(keys)))
}

/// Rewrite GNU strftime's no-padding flag for the Windows C runtime. tmux expands status formats with the host
/// strftime, and the Windows CRT treats `%-d` as an invalid parameter and ends the server (0xc0000409) whenever a
/// client at least as wide as the wide status variant draws it; its equivalent flag is `%#d`. `%%` stays literal.
pub fn windows_strftime(config: &str) -> String {
    let mut out = String::with_capacity(config.len());
    let mut chars = config.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '%' {
            match chars.peek() {
                Some('%') => out.push(chars.next().unwrap_or('%')),
                Some('-') => {
                    chars.next();
                    out.push('#');
                }
                _ => (),
            }
        }
    }
    out
}

/// Escape a value for a tmux double-quoted word.
fn tmux_quoted(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// The host tmux's default-shell, when the SSOT shell can be one. tmux for Windows accepts only an absolute drive
/// path with backslashes: a bare name such as cmd.exe is refused at load ("not a suitable shell"), and a
/// forward-slash path stops the server when it starts a session. Without the option tmux keeps its own default
/// (%ComSpec%) for run-shell and if-shell, and default-command still opens every pane in the SSOT shell.
pub fn host_default_shell(shell: &str) -> Option<String> {
    let bytes = shell.as_bytes();
    let drive_path = bytes.len() > 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    drive_path.then(|| shell.replace('/', "\\"))
}

/// COLORREF values in Windows Console's BGR-indexed ANSI order. Named default
/// foreground/background remain authoritative over their ANSI slot aliases.
pub fn windows_console_palette(config: &Value) -> Result<[u32; 16], String> {
    let keys = [
        "bg",
        "ansi_4_blue",
        "ansi_2_green",
        "ansi_6_cyan",
        "ansi_1_red",
        "ansi_5_magenta",
        "ansi_3_yellow",
        "fg",
        "ansi_8_bright_black",
        "ansi_12_bright_blue",
        "ansi_10_bright_green",
        "ansi_14_bright_cyan",
        "ansi_9_bright_red",
        "ansi_13_bright_magenta",
        "ansi_11_bright_yellow",
        "ansi_15_bright_white",
    ];
    let mut palette = [0; 16];
    for (slot, key) in keys.iter().enumerate() {
        let value = config["colors"][key]
            .as_str()
            .ok_or_else(|| format!("Missing SSOT colors.{key}"))?;
        if value.len() != 7
            || !value.starts_with('#')
            || !value.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
        {
            return Err(format!("Invalid SSOT colors.{key}"));
        }
        let rgb = u32::from_str_radix(&value[1..], 16).map_err(|e| e.to_string())?;
        palette[slot] = ((rgb & 255) << 16) | (rgb & 0xff00) | (rgb >> 16);
    }
    Ok(palette)
}

fn argument(value: &str) -> Result<String, String> {
    // WT treats semicolons as command separators even without a shell.
    if value.is_empty() || value.chars().any(|c| c.is_control() || c == ';') {
        return Err("Invalid Windows Terminal argument".into());
    }
    Ok(value.into())
}

fn text(config: &Value, path: &str) -> Result<String, String> {
    argument(
        config
            .pointer(path)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("Missing SSOT {path}"))?,
    )
}

/// All policy (backend, window, geometry, profile, theme and mode) comes from
/// the resolver. The caller supplies only the MONITOR command and the shell.
pub fn render_monitor(
    config: &Value,
    monitor: &[&str],
    shell: &str,
    portrait: bool,
) -> Result<Vec<String>, String> {
    if text(config, "/terminal/desktop/env/windows/monitor_backend")? != "windows-terminal" {
        return Err("Unsupported SSOT terminal.desktop.env.windows.monitor_backend".into());
    }
    let dimension = |key: &str| {
        config["terminal"]["desktop"]["layout"]["monitor"][key]
            .as_u64()
            .filter(|n| *n > 0 && *n <= 32767)
            .ok_or_else(|| format!("Invalid SSOT terminal.desktop.layout.monitor.{key}"))
    };
    let mut args = vec![
        "-w".into(),
        text(config, "/terminal/desktop/env/windows/monitor_window_name")?,
        "--size".into(),
        format!("{},{}", dimension("cols")?, dimension("rows")?),
    ];
    match text(config, "/theme/launch_mode")?.as_str() {
        "default" => (),
        "focus" => args.push("--focus".into()),
        "maximized" => args.push("--maximized".into()),
        "fullscreen" => args.push("--fullscreen".into()),
        "focusFullscreen" => args.extend(["--fullscreen".into(), "--focus".into()]),
        _ => return Err("Invalid SSOT theme.launch_mode".into()),
    }
    let percent = |table: &Value, path: &str, key: &str| -> Result<u64, String> {
        table[key]
            .as_u64()
            .filter(|v| *v > 0 && *v < 100)
            .ok_or_else(|| format!("Invalid SSOT {path}.{key}"))
    };
    // ONE head share for every head/monitor split, shared with the Linux tmux
    // workspace; the monitor always takes the rest, in both orientations.
    let portrait_head = percent(
        &config["terminal"]["desktop"]["layout"]["workspace"],
        "terminal.desktop.layout.workspace",
        "head_percent",
    )?;
    let landscape_monitor = 100 - portrait_head;
    let worker_split = (percent(
        &config["terminal"]["desktop"]["layout"]["monitor"],
        "terminal.desktop.layout.monitor",
        "worker_split_percent",
    )? as f64
        / 100.0)
        .to_string();
    let profile = text(config, "/theme/terminal/profile_name")?;
    let scheme = text(config, "/theme/terminal/scheme_name")?;
    let title = text(config, "/terminal/desktop/env/windows/monitor_title")?;
    let shell = argument(shell)?;
    let monitor = monitor
        .iter()
        .map(|part| argument(part))
        .collect::<Result<Vec<_>, _>>()?;
    let pane = |args: &mut Vec<String>, command: &[String], label: &str| {
        args.extend([
            "--profile".into(),
            profile.clone(),
            "--colorScheme".into(),
            scheme.clone(),
            "--title".into(),
            format!("{title}-{label}"),
            "--suppressApplicationTitle".into(),
            "--".into(),
        ]);
        args.extend_from_slice(command);
    };
    let fullscreen = matches!(
        config["theme"]["launch_mode"].as_str(),
        Some("fullscreen" | "focusFullscreen")
    );
    args.push("new-tab".into());
    if portrait && !fullscreen {
        pane(&mut args, &monitor, "monitor");
        args.extend([
            ";".into(),
            "split-pane".into(),
            "-H".into(),
            "-s".into(),
            (portrait_head as f64 / 100.0).to_string(),
        ]);
        pane(&mut args, std::slice::from_ref(&shell), "head");
    } else {
        pane(&mut args, std::slice::from_ref(&shell), "head");
        args.extend([
            ";".into(),
            "split-pane".into(),
            "-V".into(),
            "-s".into(),
            (landscape_monitor as f64 / 100.0).to_string(),
        ]);
        pane(&mut args, &monitor, "monitor");
    }
    if fullscreen {
        for (direction, label) in [("-H", "worker-1"), ("-V", "worker-2")] {
            args.extend([
                ";".into(),
                "split-pane".into(),
                direction.into(),
                "-s".into(),
                worker_split.clone(),
            ]);
            pane(&mut args, std::slice::from_ref(&shell), label);
        }
        args.extend([
            ";".into(),
            "move-focus".into(),
            "up".into(),
            ";".into(),
            "split-pane".into(),
            "-V".into(),
            "-s".into(),
            worker_split,
        ]);
        pane(&mut args, std::slice::from_ref(&shell), "worker-3");
    }
    args.extend([";".into(), "move-focus".into(), "first".into()]);
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn fixture() -> Value {
        json!({"terminal":{"desktop":{"namespace":"guest","session":"MiOS","socket_root":"/tmp","default_action":"ai","start_directory":"/","layout":{"monitor":{"cols":80,"rows":20,"worker_split_percent":50},"workspace":{"head_percent":38}},"views":{"agents":{"window_name":"MiOS Agents"}},"env":{"windows":{"namespace":"host","session":"MiOS-WIN","monitor_backend":"windows-terminal","monitor_window_name":"monitor","monitor_title":"Build"}}},"windows":{"backend":"native-tmux","shell":"cmd.exe"},"scrollback_rows":9000},"keybindings":{"mouse":true,"actions":[{"id":"agents","command":"mios agents --watch","label":"Agents"},{"id":"ai","command":"mios ai","label":"AI"}]},"mcp":{"tmux":{"workspace":{}}},"theme":{"launch_mode":"focus","terminal":{"profile_name":"MiOS-WIN","scheme_name":"MiOS"}}})
    }
    #[test]
    fn the_installed_native_mios_tmux_is_preferred_over_path_tmux() {
        let mut config = fixture();
        config["terminal"]["windows"]["executable"] = json!("tmux.exe");
        config["terminal"]["windows"]["mios_tmux"] = json!(r"MiOS\bin\mios-tmux.exe");
        let local = tempfile::tempdir().unwrap();
        // Not installed yet: PATH tmux.
        let chosen = host_tmux_executable(&config, Some(local.path())).unwrap();
        assert_eq!(chosen, std::path::PathBuf::from("tmux.exe"));
        assert_eq!(
            host_tmux_executable(&config, None).unwrap(),
            std::path::PathBuf::from("tmux.exe")
        );
        // Installed: that exact file.
        let bin = local.path().join("MiOS").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("mios-tmux.exe"), b"MZ").unwrap();
        assert_eq!(
            host_tmux_executable(&config, Some(local.path())).unwrap(),
            bin.join("mios-tmux.exe")
        );
        // A path that escapes %LOCALAPPDATA% is refused, not resolved.
        for bad in [
            r"..\x\tmux.exe",
            r"C:\tmux.exe",
            r"MiOS\\bin\tmux.exe",
            r"MiOS\.\tmux.exe",
        ] {
            config["terminal"]["windows"]["mios_tmux"] = json!(bad);
            assert!(
                host_tmux_executable(&config, Some(local.path())).is_err(),
                "{bad}"
            );
        }
        // Unset or empty keeps the PATH tmux.
        config["terminal"]["windows"]["mios_tmux"] = json!("");
        assert_eq!(
            host_tmux_executable(&config, Some(local.path())).unwrap(),
            std::path::PathBuf::from("tmux.exe")
        );
    }
    #[test]
    fn shared_policy_preserves_host_and_guest_namespaces_and_operator_values() {
        let mut config = fixture();
        assert_eq!(terminal_config(&config, "", true).unwrap()[6], "ai");
        assert_eq!(terminal_config(&config, "", false).unwrap()[4], "");
        config["terminal"]["desktop"]["namespace"] = json!("custom-guest");
        config["terminal"]["desktop"]["socket_root"] = json!("/run/user/1000");
        let policy = terminal_config(&config, "agents", false).unwrap();
        assert_eq!(policy[0], "custom-guest");
        assert_eq!(policy[8], "/run/user/1000");
        let host = host_tmux_args(&config, r"C:\Users\user\host.conf").unwrap();
        assert_eq!(host[1], "host");
        assert!(host.contains(&"cmd.exe".into()));
        assert!(!host.contains(&"custom-guest".into()));
        config["keybindings"]["mouse"] = json!(false);
        // Complete renderer policy is covered with real SSOT below.
    }
    #[test]
    fn landscape_portrait_and_fullscreen_keep_existing_panes() {
        const MONITOR: [&str; 2] = [r"C:\MiOS\bin\mon.exe", "--pipeline"];
        let config = fixture();
        let landscape = render_monitor(&config, &MONITOR, "cmd.exe", false).unwrap();
        assert_eq!(landscape.iter().filter(|a| *a == "--title").count(), 2);
        assert!(landscape
            .windows(4)
            .any(|w| w == ["split-pane", "-V", "-s", "0.62"]));
        let portrait = render_monitor(&config, &MONITOR, "cmd.exe", true).unwrap();
        assert!(portrait
            .windows(4)
            .any(|w| w == ["split-pane", "-H", "-s", "0.38"]));
        let mut config = config;
        config["theme"]["launch_mode"] = json!("fullscreen");
        let full = render_monitor(&config, &MONITOR, "cmd.exe", false).unwrap();
        assert_eq!(full.iter().filter(|a| *a == "--title").count(), 5);
        for args in [&landscape, &portrait, &full] {
            assert_eq!(
                args.windows(3)
                    .filter(|w| w[0] == "--" && w[1..] == MONITOR)
                    .count(),
                1
            );
        }
    }
    #[test]
    fn invalid_config_and_command_separators_fail_before_launch() {
        let mut config = fixture();
        assert!(terminal_config(&config, "unknown", false).is_err());
        config["terminal"]["desktop"]["namespace"] = json!("bad\nname");
        assert!(terminal_config(&config, "", true).is_err());
        let mut config = fixture();
        config["terminal"]["desktop"]["layout"]["workspace"]["head_percent"] = json!(100);
        assert!(render_monitor(&config, &["mon.exe"], "cmd.exe", false).is_err());
        for bad in [
            &["mon.exe; new-tab cmd.exe"][..],
            &["mon.exe", "--pipeline\n"],
            &["mon.exe", ""],
        ] {
            assert!(
                render_monitor(&fixture(), bad, "cmd.exe", false).is_err(),
                "{bad:?}"
            );
        }
        config = fixture();
        config["terminal"]["desktop"]["env"]["windows"]["namespace"] = json!("bad socket");
        assert!(host_tmux_args(&config, "host.conf").is_err());
    }
}
