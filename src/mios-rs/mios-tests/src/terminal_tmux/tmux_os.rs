// AI-hint: Tests of Tmux OS on private tmux servers: menus, floating panes, the launcher, the AI workspace layout, the terminal entry and the native desktop.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/tmux/mios-keys.tmux.conf, usr/libexec/mios/mios-terminal, tools/native/mios-gen/src/tmux_os.rs, tools/native/mios-agent-relay/src/workspace_hook.rs
use crate::support::*;
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    thread::sleep,
    time::{Duration, Instant},
};

mod desktop;
mod entry;
mod popups;
mod workspace;

type Out<T> = Result<T, Box<dyn std::error::Error>>;

fn oom_policy(unit: &str) -> Check {
    match unit_values(unit, "Scope", "OOMPolicy")[..] {
        ["continue"] => Ok(()),
        ref other => Err(format!("OOMPolicy in [Scope] is {other:?}").into()),
    }
}

const CASES: &[Case] = &[(
    "one process out of memory does not end its whole pane",
    || {
        oom_policy(text(
            "usr/lib/systemd/user/tmux-spawn-.scope.d/10-mios-oom.conf",
        ))?;
        for bad in [
            "[Scope]\nOOMPolicy=stop\n",
            "[Service]\nOOMPolicy=continue\n",
            "[Scope]\nMemoryMax=8G\n",
        ] {
            assert!(oom_policy(bad).is_err(), "accepted: {bad}");
        }
        Ok(())
    },
)];

#[test]
fn tmux_os() {
    table(CASES);
}

/// Asks until there is an answer; an error counts as "not yet".
fn wait<T>(what: &str, seconds: u64, mut ask: impl FnMut() -> Out<Option<T>>) -> Out<T> {
    let end = Instant::now() + Duration::from_secs(seconds);
    loop {
        let last = ask();
        if let Ok(Some(answer)) = last {
            return Ok(answer);
        }
        if Instant::now() > end {
            let why = last.err().map_or(String::new(), |e| format!(" ({e})"));
            return Err(format!("never happened: {what}{why}").into());
        }
        sleep(Duration::from_millis(80));
    }
}
fn until(what: &str, mut ask: impl FnMut() -> Out<bool>) -> Check {
    wait(what, 25, || Ok(ask()?.then_some(())))
}
fn pause(milliseconds: u64) {
    sleep(Duration::from_millis(milliseconds));
}

/// The tmux MiOS ships where it is installed, else the one on PATH.
fn tmux_program() -> PathBuf {
    let shipped = setting(&["keybindings", "tmux", "desktop", "binary"]);
    let shipped = PathBuf::from(shipped.as_str().unwrap());
    if shipped.is_file() {
        shipped
    } else {
        "tmux".into()
    }
}
/// Skips the case where tmux is older than `[keybindings.tmux.float].min_version` or one of the programs is not built.
fn need(programs: &[&str]) -> Check {
    let digits = |text: &str| -> Vec<u32> {
        text.split(|c: char| !c.is_ascii_digit())
            .filter_map(|n| n.parse().ok())
            .collect()
    };
    let version = run(tmux_program()).args(["-V"]).ok().unwrap_or_default();
    let least = setting(&["keybindings", "tmux", "float", "min_version"]);
    let least = least.as_str().unwrap();
    if digits(&version) < digits(least) {
        return skip(format!("tmux {least} or newer is needed, not {version:?}"));
    }
    for program in programs {
        if native(program).done()?.code == 127 {
            return skip(format!("{program} is not built"));
        }
    }
    Ok(())
}

/// A private tmux server, looked at by real clients that run in the windows of a second private server.
struct Os {
    dir: tempfile::TempDir,
    env: Vec<(String, String)>,
}

/// Where the installed programs are named, and which stand-in of this checkout answers instead.
const INSTALLED: &[(&str, &str)] = &[
    ("/usr/libexec/mios/mios-terminal", "mios-terminal"),
    ("/usr/libexec/mios/mios-agent-relay", "mios-agent-relay"),
    ("/usr/libexec/mios/mios-mcp-server", "mios-mcp-server"),
    ("/usr/libexec/mios/mios-gen", "mios-gen"),
    ("/usr/bin/mios-gen", "mios-gen"),
    ("/usr/libexec/mios/mios-unit-gen", "mios-unit-gen"),
    ("/usr/bin/miosd", "miosd"),
    ("/usr/bin/mios-toml-get", "mios-toml-get"),
];
const INNER: &str = "mios-tmuxos-test-i";
const OUTER: &str = "mios-tmuxos-test-o";

impl Os {
    /// `host` is the machine's own mios.toml; the user layer does not exist, so nothing personal is read.
    fn new(host: &str) -> Out<Os> {
        // Short, for the length limit of a socket path; private, or the programs refuse it.
        let private = fs::Permissions::from_mode(0o700);
        let dir = tempfile::Builder::new()
            .prefix("mtt.")
            .permissions(private.clone())
            .tempdir_in("/tmp")?;
        let at = |name: &str| inside(&dir, name);
        let native = repo().join("tools/lib/native.sh").display().to_string();
        for name in ["mios-gen", "mios-unit-gen", "miosd", "mios-toml-get"] {
            let script = format!("#!/bin/sh\nexec {native} {name} \"$@\"\n");
            stand_in(&dir.path().join("bin"), name, &script);
        }
        let relay = format!("#!/bin/sh\nexec {native} mios-agent-relay");
        let bin = dir.path().join("bin");
        stand_in(&bin, "mios-agent-relay", &format!("{relay} \"$@\"\n"));
        let server = format!("{relay} run mios-mcp-server \"$@\"\n");
        stand_in(&bin, "mios-mcp-server", &server);
        // Panes whose program is not on this machine would close at once; tmux starts every pane through this shell.
        let shell = "#!/bin/sh\ncase \"$2\" in */usr/bin/mios*|*btop*) exec sleep 3600 ;; esac\nexec /bin/sh \"$@\"\n";
        stand_in(&bin, "pane-shell", shell);
        let tui = "#!/bin/sh\nread -r cg < /proc/$$/cgroup\necho \"$*|$cg\" >> \"$TUI_LOG\"\necho \"FAKE-TUI $*\"\nexec sleep 300\n";
        stand_in(&bin, "fake-tui", tui);
        symlink(which(&tmux_program())?, bin.join("tmux"))?;
        fs::create_dir(dir.path().join("run"))?;
        fs::set_permissions(at("run"), private)?;
        write(&dir.path().join("host.toml"), host);
        let path = format!("{}:{}", at("bin"), std::env::var("PATH")?);
        let vendor = repo().join("usr/share/mios/mios.toml");
        let vendor = vendor.display().to_string();
        let env = [
            ("TMUX_TMPDIR", at("")),
            ("HOME", at("")),
            ("XDG_CONFIG_HOME", at("cfg")),
            ("XDG_RUNTIME_DIR", at("run")),
            ("MIOS_TOML_ROOT", repo().display().to_string()),
            ("MIOS_TOML", vendor.clone()),
            ("MIOS_VENDOR_TOML", vendor),
            ("MIOS_HOST_TOML", at("host.toml")),
            ("MIOS_USER_TOML", at("none.toml")),
            ("MIOS_VENDOR_TOML_D", at("none.d")),
            ("MIOS_HOST_TOML_D", at("none.d")),
            ("MIOS_USER_TOML_D", at("none.d")),
            ("MIOS_UNIT_GEN", at("bin/mios-unit-gen")),
            ("MIOS_TERMINAL_TEST_SOCKET_DIR", at("")),
            ("MIOS_TERMINAL_TEST_SOCKET", INNER.into()),
            ("MIOS_TERMINAL_TEST_GEN", at("bin/mios-gen")),
            ("MIOS_TERMINAL_TEST_MIOSD", at("bin/miosd")),
            ("TUI_LOG", at("tui.log")),
            ("TERM", "xterm-256color".into()),
            ("PATH", path),
        ];
        let env = env.map(|(name, value)| (name.to_string(), value)).into();
        let os = Os { dir, env };
        let terminal = os.here(text("usr/libexec/mios/mios-terminal"));
        stand_in(&bin, "mios-terminal", &terminal);
        Ok(os)
    }
    /// A server running the generated tmux.conf. The workspace hooks are off unless `host` turns them on.
    fn start(host: &str, columns: u32, rows: u32) -> Out<Os> {
        let host = format!("[mcp.tmux.workspace]\nglobal_sessions = false\n{host}");
        let mut os = Os::new(&host)?;
        os.set("TMUXOS_HELPER", "1");
        os.serve(columns, rows)?;
        os.tmux(&["set", "-g", "default-command", "bash --norc --noprofile"])?;
        Ok(os)
    }
    fn serve(&self, columns: u32, rows: u32) -> Check {
        let conf = self.render("runtime")?;
        let (dir, x, y) = (self.at(""), columns.to_string(), rows.to_string());
        self.tmux(&[
            "-f",
            &conf,
            "new-session",
            "-d",
            "-s",
            "main",
            "-c",
            &dir,
            "-x",
            &x,
            "-y",
            &y,
            "bash --norc --noprofile",
        ])
        .map(|_| ())
    }
    fn at(&self, name: &str) -> String {
        inside(&self.dir, name)
    }
    fn set(&mut self, name: &str, value: &str) {
        self.env.retain(|(known, _)| known != name);
        self.env.push((name.into(), value.into()));
    }
    /// The text with every installed program, and the installed tree, replaced by those of this checkout.
    fn here(&self, text: &str) -> String {
        let text = text.replace("--root /", &format!("--root {}", root()));
        INSTALLED.iter().fold(text, |text, (path, name)| {
            text.replace(path, &self.at(&format!("bin/{name}")))
        })
    }
    fn run(&self, program: &str) -> Run {
        let ours = self.dir.path().join("bin").join(program);
        let run = run(if ours.exists() { ours } else { program.into() });
        let run = self.env.iter().fold(run, |run, (k, v)| run.env(k, v));
        run.dir(self.dir.path())
    }
    /// Renders the tmux configuration for the settings as they are now and returns its path.
    fn render(&self, folder: &str) -> Out<String> {
        let out = self.at(folder);
        self.run("mios-gen")
            .args(["render-tmux-theme", "--root", root(), "--runtime", &out])
            .ok()?;
        let conf = format!("{out}/test.conf");
        fs::write(
            &conf,
            self.here(&fs::read_to_string(format!("{out}/tmux.conf"))?),
        )?;
        Ok(conf)
    }
    fn tmux(&self, args: &[&str]) -> Out<String> {
        let run = self.run("tmux").args(["-L", INNER]).args(args);
        match run.limit(20).ok() {
            Ok(out) => Ok(out.trim_end_matches('\n').into()),
            Err(e) => Err(format!("tmux {args:?}: {e}").into()),
        }
    }
    /// [`Os::tmux`] for a command without spaces inside its arguments.
    fn t(&self, command: &str) -> Out<String> {
        self.tmux(&command.split_whitespace().collect::<Vec<_>>())
    }
    /// One format of a pane, window or session.
    fn ask(&self, target: &str, format: &str) -> Out<String> {
        self.tmux(&["display-message", "-p", "-t", target, format])
    }
    /// The same format of every pane of `target`.
    fn panes(&self, target: &str, format: &str) -> Out<Vec<String>> {
        let all = self.tmux(&["list-panes", "-t", target, "-F", format])?;
        Ok(all.lines().map(String::from).collect())
    }
    fn sessions(&self) -> Out<Vec<String>> {
        let all = self.t("list-sessions -F #{session_name}")?;
        Ok(all.lines().map(String::from).collect())
    }
    /// Runs a program of this checkout on a pane, the way a key binding does.
    fn job(&self, pane: &str, command: &str) -> Check {
        let line = format!("TMUX_PANE={pane} {}/{command}", self.at("bin"));
        self.tmux(&["run-shell", "-b", "-t", pane, &line])
            .map(|_| ())
    }
    fn tui_log(&self) -> String {
        fs::read_to_string(self.at("tui.log")).unwrap_or_default()
    }
    /// How often the stand-in program was started with exactly these arguments.
    fn started(&self, args: &str) -> usize {
        let log = self.tui_log();
        log.lines()
            .filter(|line| line.split('|').next() == Some(args))
            .count()
    }

    fn outer(&self, args: &[&str]) -> Out<String> {
        let run = self.run("tmux").args(["-L", OUTER, "-f", "/dev/null"]);
        run.args(args).limit(20).ok()
    }
    /// Runs a command in a terminal of its own, called `name`.
    fn terminal(&self, name: &str, command: &str, columns: u32, rows: u32) -> Check {
        let command = format!("env -u TMUX -u TMUX_PANE {command}");
        let (x, y) = (columns.to_string(), rows.to_string());
        if self.outer(&["has-session", "-t", "=v"]).is_ok() {
            self.outer(&["new-window", "-t", "=v:", "-n", name, &command])?;
        } else {
            self.outer(&[
                "new-session",
                "-d",
                "-s",
                "v",
                "-n",
                name,
                "-x",
                &x,
                "-y",
                &y,
                &command,
            ])?;
            self.outer(&["set", "-g", "escape-time", "0"])?;
        }
        Ok(())
    }
    /// Attaches a real client to `session` and returns its name.
    fn view(&self, name: &str, term: &str, session: &str, size: (u32, u32)) -> Out<String> {
        let attach = format!("TERM={term} tmux -L {INNER} attach -t ={session}");
        self.terminal(name, &attach, size.0, size.1)?;
        wait("the client attaches", 25, || {
            let tty = self.outer(&["display", "-p", "-t", &format!("=v:{name}"), "#{pane_tty}"])?;
            let all = self.t("list-clients -F #{client_name}")?;
            Ok(all.lines().find(|c| *c == tty.trim()).map(String::from))
        })
    }
    /// The usual client: called `view`, a full colour terminal, on session main.
    fn look(&self, columns: u32, rows: u32) -> Out<String> {
        self.view("view", "xterm-256color", "main", (columns, rows))
    }
    fn resize(&self, columns: u32, rows: u32) -> Check {
        let (x, y) = (columns.to_string(), rows.to_string());
        self.outer(&["resize-window", "-t", "=v:view", "-x", &x, "-y", &y])
            .map(|_| ())
    }
    /// Presses keys, by tmux name, in the terminal `name`.
    fn keys_in(&self, name: &str, keys: &str) -> Check {
        let to = format!("=v:{name}");
        let keys = keys.split_whitespace();
        let args: Vec<&str> = ["send-keys", "-t", &to].into_iter().chain(keys).collect();
        self.outer(&args).map(|_| ())
    }
    fn keys(&self, keys: &str) -> Check {
        self.keys_in("view", keys)
    }
    fn typed(&self, text: &str) -> Check {
        self.outer(&["send-keys", "-t", "=v:view", "-l", text])
            .map(|_| ())
    }
    /// Presses and releases a mouse button (0 left, 2 right) at a cell counted from 1.
    fn click(&self, button: u32, x: usize, y: usize) -> Check {
        self.typed(&format!("\x1b[<{button};{x};{y}M\x1b[<{button};{x};{y}m"))
    }
    fn screen(&self, name: &str) -> Out<String> {
        self.outer(&["capture-pane", "-p", "-t", &format!("=v:{name}")])
    }
    /// Waits for a text on the screen and returns the screen.
    fn see(&self, text: &str) -> Out<String> {
        self.see_in("view", text)
    }
    /// Waits for the text on a screen that has stopped changing, so a half-drawn menu is never read.
    fn see_in(&self, name: &str, text: &str) -> Out<String> {
        let mut last = String::new();
        wait(text, 25, || {
            let before = std::mem::replace(&mut last, self.screen(name)?);
            Ok((last == before && last.contains(text)).then(|| last.clone()))
        })
        .map_err(|e| format!("{e}; the screen was:\n{last}").into())
    }
    fn gone(&self, text: &str) -> Check {
        let mut last = String::new();
        until(&format!("{text:?} leaves the screen"), || {
            let before = std::mem::replace(&mut last, self.screen("view")?);
            Ok(last == before && !last.contains(text))
        })
    }
}
impl Drop for Os {
    fn drop(&mut self) {
        for socket in [INNER, OUTER] {
            let kill = self.run("tmux").args(["-L", socket, "kill-server"]);
            kill.limit(20).done().ok();
        }
    }
}

fn root() -> &'static str {
    repo().to_str().unwrap()
}
fn inside(dir: &tempfile::TempDir, name: &str) -> String {
    let path = dir.path().join(name).display().to_string();
    path.trim_end_matches('/').into()
}
fn which(program: &Path) -> Out<PathBuf> {
    if program.is_absolute() {
        return Ok(program.into());
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found = std::env::split_paths(&path).map(|dir| dir.join(program));
    let mut found = found.filter(|file| file.is_file());
    found
        .next()
        .ok_or_else(|| format!("{program:?} is missing").into())
}
