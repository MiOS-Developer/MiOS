// AI-hint: Tests of mios-terminal, the one entry of every local and SSH terminal: where it routes to, its test guard, and the shell profile around it.
// AI-related: src/mios-rs/mios-tests/src/terminal_tmux/tmux_os.rs, usr/libexec/mios/mios-terminal, etc/profile.d/50-mios.sh
use super::*;
use std::os::unix::net::UnixListener;

/// Answers as every program mios-terminal calls and records each call with the terminal settings it got.
const BACKEND: &str = r#"#!/bin/sh
kind=${0##*/}
printf '%s|%s|%s|%s|%s|%s\n' "$kind" "$*" "$TERM" "$COLORTERM" "$MIOS_THEME_PROJECTED" "$MIOS_OMP_THEME" >> "$ROOT/calls"
case "$kind $1.$2" in
"toml terminal.sessions.program") echo "$ROOT/bin/native" ;;
"toml terminal.sessions.selector") echo "$SELECTOR" ;;
"toml terminal.sessions.new_session_name") echo MiOS-Test ;;
"toml keybindings.tmux.desktop.enabled") echo true ;;
"toml keybindings.tmux.desktop.binary") echo "$ROOT/bin/tmux" ;;
"toml mcp.agents.binary") echo /bin/true ;;
toml*) echo false ;;
"gen tmux-client-env"*) [ -z "$SSH_CONNECTION" ] || printf 'TERM=xterm-256color\nCOLORTERM=truecolor\n' ;;
"gen terminal-config"*)
    while [ "$1" != --action ]; do shift; done
    action=${2:-$DEFAULT}
    case "$action" in ai|terminal|agents|system) ;; *) exit 64 ;; esac
    printf '%s\n' private-test existing Agents /bin/true /bin/true System "$action" "$ROOT" "$ROOT" ;;
"gen render-tmux-theme"*)
    while [ "$1" != --runtime ]; do shift; done
    mkdir -p "$2" && : > "$2/tmux.conf" && echo '{}' > "$2/mios.omp.json" ;;
tmux*) case " $* " in *" has-session "*) [ -z "$CREATE" ] || exit 1 ;; esac ;;
esac
"#;

struct Entry {
    dir: tempfile::TempDir,
}
#[derive(Debug)]
struct Call {
    kind: String,
    args: String,
    /// TERM, COLORTERM, MIOS_THEME_PROJECTED, MIOS_OMP_THEME.
    env: Vec<String>,
}
impl Entry {
    fn new() -> Out<Entry> {
        let dir = tempfile::tempdir()?;
        let bin = dir.path().join("bin");
        let mut source = text("usr/libexec/mios/mios-terminal").to_string();
        for (path, name) in [
            ("/usr/bin/mios-toml-get", "toml"),
            ("/usr/libexec/mios/mios-gen", "gen"),
            ("/usr/bin/mios-gen", "gen"),
            ("/usr/bin/miosd", "native"),
            ("/usr/libexec/mios/mios-mcp-server", "workspace"),
            ("tmux", "tmux"),
        ] {
            stand_in(&bin, name, BACKEND);
            if name != "tmux" {
                source = source.replace(path, &bin.join(name).display().to_string());
            }
        }
        stand_in(dir.path(), "entry", &source);
        Ok(Entry { dir })
    }
    fn run(&self, program: &str, env: &[(&str, &str)]) -> Run {
        let root = inside(&self.dir, "");
        let bin = format!("{root}/bin:/usr/bin:/bin");
        let base = [
            ("PATH", &bin[..]),
            ("HOME", &root),
            ("XDG_RUNTIME_DIR", &root),
            ("ROOT", &root),
            ("TERM", "linux"),
            ("SELECTOR", "true"),
            ("DEFAULT", "ai"),
        ];
        let all = base.iter().chain(env);
        all.fold(run(program), |run, (name, value)| run.env(name, value))
    }
    fn calls(&self) -> Vec<Call> {
        let log = fs::read_to_string(inside(&self.dir, "calls")).unwrap_or_default();
        let call = |line: &str| {
            let mut fields = line.split('|').map(String::from);
            Call {
                kind: fields.next().unwrap(),
                args: fields.next().unwrap(),
                env: fields.collect(),
            }
        };
        log.lines().map(call).collect()
    }
    /// What mios-terminal called, started without a terminal.
    fn piped(&self, args: &str, env: &[(&str, &str)]) -> Out<Vec<Call>> {
        fs::remove_file(inside(&self.dir, "calls")).ok();
        let entry = inside(&self.dir, "entry");
        self.run(&entry, env).args(args.split_whitespace()).ok()?;
        Ok(self.calls())
    }
    /// The same on a terminal of its own; `before` runs it as somebody else.
    fn on_tty(&self, before: &str, args: &str, env: &[(&str, &str)]) -> Out<Vec<Call>> {
        fs::remove_file(inside(&self.dir, "calls")).ok();
        let entry = format!("{before} {} {args}", inside(&self.dir, "entry"));
        self.run("script", env)
            .args(["-qec", &entry, "/dev/null"])
            .ok()?;
        Ok(self.calls())
    }
}
fn find<'a>(calls: &'a [Call], kind: &str, args: &str) -> Option<&'a Call> {
    calls
        .iter()
        .find(|c| c.kind == kind && c.args.contains(args))
}
/// The selector and the native desktop, which nobody may enter without asking.
fn detour(calls: &[Call]) -> bool {
    let starts =
        |call: &&Call| call.args.starts_with("sessions") || call.args.starts_with("desktop");
    calls
        .iter()
        .filter(starts)
        .any(|call| call.kind == "native")
}
const SSH: &[(&str, &str)] = &[
    ("SSH_CONNECTION", "fixture"),
    ("SSH_TTY", "/dev/pts/fixture"),
];

/// None of the marks that keep a shell out of the interface.
const PLAIN: &[(&str, &str)] = &[
    ("TMUX", ""),
    ("STY", ""),
    ("MIOS_SKIP_MOTD", ""),
    ("MIOS_MOTD_SHOWN", ""),
    ("TMUXOS_HELPER", ""),
    ("TMUXOS_SESSION_BARE", ""),
];

const CASES: &[Case] = &[
    (
        "the default app comes before the selector and the desktop",
        || {
            let entry = Entry::new()?;
            for app in ["ai", "terminal"] {
                for selector in ["true", "false"] {
                    let calls = entry.piped("", &[("DEFAULT", app), ("SELECTOR", selector)])?;
                    assert!(!detour(&calls), "{calls:?}");
                    assert_eq!(
                        find(&calls, "workspace", "--workspace").is_some(),
                        app == "ai"
                    );
                    assert_eq!(find(&calls, "workspace", "").is_some(), app == "ai");
                    assert!(find(&calls, "tmux", "attach-session").is_some());
                }
            }
            Ok(())
        },
    ),
    ("a named action goes only where it says", || {
        let entry = Entry::new()?;
        let native = |calls: &[Call]| -> Vec<String> {
            let native = calls.iter().filter(|call| call.kind == "native");
            native.map(|call| call.args.clone()).collect()
        };
        assert_eq!(
            native(&entry.piped("--picker", &[])?),
            ["sessions --root /"]
        );
        assert_eq!(native(&entry.piped("--desktop", &[])?), ["desktop"]);
        let calls = entry.piped("--shell", &[("CREATE", "1")])?;
        assert!(find(&calls, "workspace", "").is_none());
        assert!(find(&calls, "tmux", "new-session").is_some());
        let calls = entry.piped("--session kept", &[])?;
        assert!(!detour(&calls) && find(&calls, "tmux", "new-session").is_none());
        assert!(
            find(&calls, "tmux", "attach-session -t =kept").is_some(),
            "{calls:?}"
        );
        for how in ["--new", "--bare"] {
            let calls = entry.piped(how, &[("CREATE", "1")])?;
            assert!(!detour(&calls) && find(&calls, "tmux", "attach-session").is_some());
            let made = find(&calls, "tmux", "new-session").unwrap();
            has(&made.args, &["/usr/share/mios/tmux/mios-bashrc"])?;
            assert_eq!(made.env[2], "1");
            assert!(Path::new(&made.env[3]).is_file(), "{made:?}");
            assert_eq!(made.args.contains("TMUXOS_SESSION_BARE=1"), how == "--bare");
        }
        Ok(())
    }),
    (
        "an SSH login signs in first and is told its terminal has colour",
        || {
            if !installed("script") {
                return skip("script (util-linux) gives the terminal");
            }
            let entry = Entry::new()?;
            let remote = [("SSH_CONNECTION", "fixture"), ("SSH_TTY", "")];
            for (env, term, colour) in [
                (&[][..], "linux", ""),
                (&remote, "xterm-256color", "truecolor"),
            ] {
                let calls = entry.on_tty("", "", env)?;
                assert_eq!(
                    find(&calls, "workspace", "").unwrap().env[..2],
                    [term, colour]
                );
            }
            let calls = entry.on_tty("", "", SSH)?;
            let login = find(&calls, "native", "").unwrap();
            assert_eq!(
                (&login.args[..], &login.env[0][..]),
                ("desktop login --root /", "xterm-256color")
            );
            // After the login the same entry must not ask again.
            let calls = entry.on_tty("", "--default", SSH)?;
            assert!(find(&calls, "workspace", "--workspace").is_some() && !detour(&calls));
            Ok(())
        },
    ),
    (
        "an SSH terminal that belongs to the transport is not sent to sign in",
        || {
            if !installed("script") || run("id").args(["-u"]).ok()?.trim() != "0" {
                return skip("needs root and script to give the entry a terminal it does not own");
            }
            // The sign-in service can never verify such a terminal, so the client would be stuck there.
            let entry = Entry::new()?;
            run("chown")
                .args(["-R", "nobody", &inside(&entry.dir, "")])
                .ok()?;
            let calls = entry.on_tty("setpriv --reuid=nobody --clear-groups", "", SSH)?;
            assert!(
                find(&calls, "native", "desktop login").is_none(),
                "{calls:?}"
            );
            assert!(
                find(&calls, "tmux", "attach-session").is_some(),
                "{calls:?}"
            );
            Ok(())
        },
    ),
    (
        "a shell that runs a command or a copy never opens the interface",
        || {
            let entry = Entry::new()?;
            let profile = text("etc/profile.d/50-mios.sh");
            let from = profile.find("# Snippet: zz-mios-motd.sh").unwrap();
            let ours = inside(&entry.dir, "entry");
            stand_in(entry.dir.path(), "attach", "#!/bin/sh\necho true\n");
            let snippet = profile[from..]
                .replace("/usr/libexec/mios/mios-terminal", &ours)
                .replace("/usr/bin/mios-toml-get", &inside(&entry.dir, "attach"));
            let script = entry.dir.path().join("profile");
            write(&script, &snippet);
            let shell = "bash --noprofile --norc";
            let source = format!(". {}", script.display());
            for (interactive, command, output) in [
                ("", "printf done", "done"),
                ("", "cat", "a file"),
                ("-i", "printf done", "done"),
            ] {
                let command = format!("{shell} {interactive} -c '{source}; {command}' 2>/dev/null");
                let shell = entry.run("sh", PLAIN).input("a file");
                assert_eq!(shell.args(["-c", &command]).ok()?, output);
            }
            let on_tty = |interactive: &str| {
                let command = format!("{shell} {interactive} -c '{source}'");
                let run = entry.run("script", PLAIN);
                run.args(["-qec", &command, "/dev/null"]).ok()
            };
            on_tty("")?;
            assert!(entry.calls().is_empty(), "{:?}", entry.calls());
            on_tty("-i")?;
            assert!(!entry.calls().is_empty(), "a login shell opens it");
            Ok(())
        },
    ),
    (
        "an app from outside uses the private test socket and moves nobody's window",
        outside,
    ),
    (
        "only a live compositor instance reaches the tmux server",
        adopted_instance,
    ),
    (
        "after a new desktop login new panes address the compositor that runs",
        relogin,
    ),
    (
        "a new shell reloads only the human server, and only for a changed configuration",
        reload,
    ),
];
#[test]
fn entry() {
    table(CASES);
}

const INSTANCE: &str = "HYPRLAND_INSTANCE_SIGNATURE";
/// The command socket of a compositor instance below this runtime folder.
fn command_socket(runtime: &Path, instance: &str) -> Out<UnixListener> {
    let folder = runtime.join("hypr").join(instance);
    fs::create_dir_all(&folder)?;
    Ok(UnixListener::bind(folder.join(".socket.sock"))?)
}

/// The entry that forgets to tell the server.
fn stale(entry: &str) -> String {
    let set = format!("set-environment -g {INSTANCE}");
    assert!(entry.contains(&set));
    entry.replace(&set, "set-environment -g MIOS_PLANTED_STALE")
}

fn adopted_instance() -> Check {
    let entry = Entry::new()?;
    let _live = command_socket(entry.dir.path(), "live_1_1")?;
    // All an instance leaves behind when it ends.
    write(&entry.dir.path().join("hypr/gone_1_1/.socket2.sock"), "");
    let told = |env: &[(&str, &str)]| -> Out<Vec<String>> {
        let calls = entry.piped("--session kept", env)?;
        let tmux = calls.into_iter().filter(|c| c.kind == "tmux");
        let words = tmux.map(|c| {
            c.args
                .split_whitespace()
                .skip(2)
                .collect::<Vec<_>>()
                .join(" ")
        });
        Ok(words.filter(|args| args.contains(INSTANCE)).collect())
    };
    let live = [format!("set-environment -g {INSTANCE} live_1_1")];
    assert_eq!(told(&[(INSTANCE, "live_1_1")])?, live);
    // An SSH login or a console has no instance at all.
    for other in [&[(INSTANCE, "gone_1_1")][..], &[]] {
        assert_eq!(told(other)?, [""; 0]);
    }
    let file = entry.dir.path().join("entry");
    write(&file, &stale(&fs::read_to_string(&file)?));
    assert_eq!(told(&[(INSTANCE, "live_1_1")])?, [""; 0]);
    Ok(())
}

fn relogin() -> Check {
    need(&["mios-gen", "mios-unit-gen", "mios-toml-get"])?;
    // What a new pane sees after a second desktop login, and after an SSH login on top of it.
    let seen = |entry: &str| -> Out<[String; 2]> {
        let mut os = Os::new("[mcp.tmux.workspace]\nglobal_sessions = false\n")?;
        os.set("TMUXOS_HELPER", "1");
        let terminal = os.at("bin/mios-terminal");
        stand_in(&os.dir.path().join("bin"), "mios-terminal", &os.here(entry));
        let runtime = os.dir.path().join("run");
        let enter = |count: usize, instance: &str| -> Check {
            let env = match instance {
                "" => format!("env -u {INSTANCE}"),
                _ => format!("env {INSTANCE}={instance}"),
            };
            let start = format!("{env} {terminal} --session env; sleep 30");
            os.terminal(&format!("entry{count}"), &start, 100, 30)?;
            until("the client attaches", || {
                let clients = os.t("list-clients -F #{client_name}")?;
                Ok(clients.lines().count() >= count)
            })
        };
        // Opened by a command with no client and no desktop of its own, as the workspace service does it.
        let new_pane = |name: &str| -> Out<String> {
            let file = os.at(name);
            let print = format!(
                "printf %s \"${{{INSTANCE}-unset}}\" > {file}.new; mv {file}.new {file}; sleep 30"
            );
            os.tmux(&["new-window", "-d", "-t", "=env:", &print])?;
            wait(
                "the pane answers",
                25,
                || Ok(fs::read_to_string(&file).ok()),
            )
        };
        let old = command_socket(&runtime, "old_1_1")?;
        enter(1, "old_1_1")?;
        assert_eq!(new_pane("first")?, "old_1_1");
        drop(old);
        fs::remove_file(runtime.join("hypr/old_1_1/.socket.sock"))?;
        let _new = command_socket(&runtime, "new_1_1")?;
        enter(2, "new_1_1")?;
        let second = new_pane("second")?;
        enter(3, "")?;
        Ok([second, new_pane("third")?])
    };
    let entry = text("usr/libexec/mios/mios-terminal");
    assert_eq!(seen(entry)?, ["new_1_1"; 2]);
    assert_eq!(seen(&stale(entry))?, ["old_1_1"; 2]);
    Ok(())
}

fn outside() -> Check {
    need(&["mios-gen", "mios-unit-gen", "mios-toml-get"])?;
    let mut os = Os::new(&popups::apps(
        "[terminal.popups]\nenabled = false\n[mcp.tmux.workspace]\nglobal_sessions = false\n",
    ))?;
    os.set("TMUXOS_HELPER", "1");
    let loose = os.dir.path().join("loose");
    fs::create_dir(&loose)?;
    fs::set_permissions(&loose, fs::Permissions::from_mode(0o755))?;
    let operator = setting(&["terminal", "desktop", "namespace"])
        .as_str()
        .unwrap();
    for (name, value) in [
        ("MIOS_TERMINAL_TEST_SOCKET", operator),
        ("MIOS_TERMINAL_TEST_SOCKET_DIR", loose.to_str().unwrap()),
        ("MIOS_TERMINAL_TEST_SOCKET_DIR", "/tmp"),
    ] {
        let run = os.run("mios-terminal").args(["--app", "ok"]);
        let done = run.env(name, value).done()?;
        assert_eq!(done.code, 64, "{name}={value}: {done:?}");
    }
    let terminal = os.at("bin/mios-terminal");
    let base = setting(&["terminal", "sessions", "new_session_name"]);
    let base = base.as_str().unwrap();
    let start = format!("{terminal} --app ok --console 0; sleep 30");
    os.terminal("entry", &start, 100, 30)?;
    let windows = format!("list-windows -t ={base} -F #{{window_name}}|");
    until("the app gets a window", || {
        Ok(os.t(&windows)?.contains("Fake OK|"))
    })?;
    assert_eq!(os.t(&format!("show -qv -t ={base}: @mios-bare"))?, "1");
    let clients = |least: usize| {
        until("the client attaches", || {
            Ok(os.t("list-clients -F #{client_name}")?.lines().count() >= least)
        })
    };
    clients(1)?;
    has(&os.t("display -p #{socket_path}")?, &[&os.at("")])?;

    let session = format!("={base}:");
    os.t(&format!("new-window -d -t {session} -n third sleep 300"))?;
    os.t(&format!("select-window -t {session}third"))?;
    let again = format!("{terminal} --session {base}; sleep 30");
    os.terminal("again", &again, 100, 30)?;
    clients(2)?;
    pause(500);
    assert_eq!(os.ask(&session, "#{window_name}")?, "third");
    Ok(())
}

fn reload() -> Check {
    need(&["mios-gen", "mios-unit-gen", "mios-toml-get"])?;
    let os = Os::start("", 100, 30)?;
    let profile = text("etc/profile.d/50-mios.sh");
    let from = profile.find("# Render on shell startup").unwrap();
    let end = "    unset _mios_projection\nfi\n";
    let to = from + profile[from..].find(end).unwrap() + end.len();
    let snippet = os.here(&profile[from..to]);
    let script = os.dir.path().join("snippet.sh");
    write(&script, &format!("profile() {{\n{snippet}}}\nprofile\n"));
    let tmux = os.t("display -p #{socket_path},#{pid},#{session_id}")?;
    // Whether a key bound by hand is still there after a new shell started.
    let survives = || -> Out<bool> {
        os.t("bind-key Z display-message mios-canary")?;
        os.run("bash").args([&script]).env("TMUX", &tmux).ok()?;
        Ok(os.t("list-keys -T prefix")?.contains("mios-canary"))
    };
    let current = os.t("show -gqv @mios-conf-digest")?;
    os.t("set -g @mios-conf-digest stale")?;
    assert!(survives()?, "this is not the human server");
    os.t(&format!("set -g @mios-conf-digest {current}"))?;
    let human = format!(
        "[mcp.tmux.workspace]\nglobal_sessions = false\n[terminal.desktop]\nnamespace = \"{INNER}\"\nsocket_root = \"{}\"\n",
        os.at("")
    );
    write(&os.dir.path().join("host.toml"), &human);
    assert!(survives()?, "what the human server runs is current");
    os.t("set -g @mios-conf-digest stale")?;
    assert!(!survives()?, "a stale human server is reloaded");
    assert_ne!(os.t("show -gqv @mios-conf-digest")?, "stale");
    assert!(survives()?, "the same configuration is not loaded twice");
    Ok(())
}
