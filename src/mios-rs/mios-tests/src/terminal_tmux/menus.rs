// AI-hint: Tests of the menus, launchers, profile and key maps, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/terminal_tmux.rs, src/mios-rs/mios-tests/src/support.rs, usr/share/mios/tmux/mios-keys.tmux.conf, etc/profile.d/50-mios.sh, usr/bin/@
use crate::support::*;
use regex::Regex;
use std::{
    fs,
    path::{Path, PathBuf},
    thread::sleep,
    time::{Duration, Instant},
};
use toml::Value;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const KEYS: &str = "usr/share/mios/tmux/mios-keys.tmux.conf";
const TOML: &str = "usr/share/mios/mios.toml";
const PROFILE: &str = "etc/profile.d/50-mios.sh";

fn word(path: &[&str]) -> &'static str {
    setting(path).as_str().unwrap()
}
fn list(value: &Value) -> Vec<&str> {
    let items = value.as_array().unwrap();
    items.iter().map(|v| v.as_str().unwrap()).collect()
}
/// The row of a table array that has this id.
fn row<'a>(rows: &'a mut Value, id: &str) -> &'a mut Value {
    let rows = rows.as_array_mut().unwrap().iter_mut();
    let mut found = rows.filter(|r| r["id"].as_str() == Some(id));
    found.next().unwrap_or_else(|| panic!("no row {id}"))
}
/// A tree whose mios.toml is the shipped one with this change.
fn changed(change: impl Fn(&mut Value)) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut data = Value::Table(settings().clone());
    change(&mut data);
    write(&dir.path().join(TOML), &toml::to_string(&data).unwrap());
    dir
}
fn until(what: &str, mut check: impl FnMut() -> Res<bool>) -> Check {
    let end = Instant::now() + Duration::from_secs(20);
    while !check()? {
        if Instant::now() > end {
            return Err(format!("never happened: {what}").into());
        }
        sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// A private tmux server under test ("inner"). Its clients run in the windows of a second private server ("outer"),
/// which is their terminal: it shows what they draw and types what they read.
struct Tmux {
    dir: tempfile::TempDir,
    size: (&'static str, &'static str),
}
struct Client {
    name: String,
    window: String,
}
impl Drop for Tmux {
    fn drop(&mut self) {
        for server in ["inner", "outer"] {
            self.call(server, &["kill-server"]).done().ok();
        }
    }
}
impl Tmux {
    fn new(conf: &str, size: (&'static str, &'static str)) -> Tmux {
        let dir = tempfile::tempdir().unwrap();
        let miosd = format!("bash {}/tools/lib/native.sh miosd ", repo().display());
        write(
            &dir.path().join("inner.conf"),
            &conf.replace("/usr/bin/miosd ", &miosd),
        );
        write(&dir.path().join("outer.conf"), "set -g status off\n");
        Tmux { dir, size }
    }
    fn call(&self, server: &str, args: &[&str]) -> Run {
        let at = |name: &str| self.dir.path().join(name);
        run("tmux")
            .args([Path::new("-S"), &at(server), Path::new("-f")])
            .args([at(&format!("{server}.conf"))])
            .args(args)
            .env("HOME", self.dir.path())
            .env("SHELL", "/bin/bash")
            .env("MIOS_SKIP_MOTD", "1")
            .env("MIOS_VENDOR_TOML", repo().join(TOML))
            .env("MIOS_HOST_TOML", at("no-host.toml"))
            .limit(20)
    }
    fn inner(&self, args: &[&str]) -> Res<String> {
        Ok(self.call("inner", args).ok()?.trim_end().into())
    }
    fn outer(&self, args: &[&str]) -> Res<String> {
        Ok(self.call("outer", args).ok()?.trim_end().into())
    }
    /// Attaches a client of this terminal type; the first one starts the server.
    fn client(&self, term: &str) -> Res<Client> {
        let at = |name: &str| self.dir.path().join(name).display().to_string();
        let attach = format!(
            "env -u TMUX -u TMUX_PANE TERM={term} tmux -S {} -f {} new-session -A -s u1",
            at("inner"),
            at("inner.conf")
        );
        let show = ["-P", "-F", "#{pane_tty} #{pane_id}"];
        let new = if self.call("outer", &["has-session"]).done()?.code == 0 {
            self.outer(&[&["new-window"], &show[..], &[&attach]].concat())?
        } else {
            let sized = ["new-session", "-d", "-x", self.size.0, "-y", self.size.1];
            self.outer(&[&sized[..], &show, &[&attach]].concat())?
        };
        let (name, window) = new.split_once(' ').ok_or("no window")?;
        let client = Client {
            name: name.into(),
            window: window.into(),
        };
        until("the client attaches and draws", || {
            let names = self.call("inner", &["list-clients", "-F", "#{client_name}"]);
            let attached = names.done()?.out.lines().any(|l| l == name);
            Ok(attached && !self.screen(&client)?.trim().is_empty())
        })?;
        Ok(client)
    }
    fn screen(&self, client: &Client) -> Res<String> {
        self.outer(&["capture-pane", "-p", "-t", &client.window])
    }
    fn ask(&self, target: &str, format: &str) -> Res<String> {
        self.inner(&["display-message", "-p", "-t", target, format])
    }
}

/// The controller opens the MiOS menu with `send-keys -c CLIENT -K` and the words the server publishes; the bare
/// `mios-menu` alias opens the root menu on a client tmux picks, and cannot be aimed.
fn the_menu_opens_on_the_client_that_asked() -> Check {
    // An older tmux does not give a popup the keys sent this way.
    super::tmux_os::need(&["miosd"])?;
    let tmux = Tmux::new(text(KEYS), ("100", "40"));
    let (a, b) = (
        tmux.client("xterm-256color")?,
        tmux.client("xterm-256color")?,
    );
    let keys = tmux.inner(&["show", "-sv", "@mios-menu-keys"])?;
    let keys: Vec<&str> = keys.split(' ').collect();
    let menu_key = word(&["keybindings", "tmux", "menu_key"]);
    assert_eq!(keys, [word(&["keybindings", "tmux_prefix"]), menu_key]);
    let send = |client: &Client, keys: &[&str]| {
        tmux.inner(&[&["send-keys", "-c", &client.name, "-K"], keys].concat())
    };
    let launcher = word(&["keybindings", "tmux", "launcher", "help"]);
    let menus = setting(&["keybindings", "tmux", "menus"]);
    let root = row(&mut menus.clone(), "root")["items"].clone();
    let mut labels = root.as_array().unwrap().iter().map(|i| i.get("label"));
    let menu = labels.find_map(|l| l?.as_str()).unwrap();
    let shows = |client: &Client, what: &str| Ok(tmux.screen(client)?.contains(what));

    send(&b, &keys)?;
    until("the launcher opens on b", || shows(&b, launcher))?;
    lacks(&tmux.screen(&a)?, &[launcher, menu])?;
    tmux.inner(&["split-window", "-d", "-t", "u1"])?;
    assert_eq!(tmux.ask("u1", "#{window_zoomed_flag}")?, "0");
    // In tmux 3.4 alone a popup reads an injected key as NUL, so there it is typed at b's terminal.
    if run("tmux").args(["-V"]).ok()?.trim() == "tmux 3.4" {
        tmux.outer(&["send-keys", "-t", &b.window, "z"])?;
    } else {
        send(&b, &["z"])?;
    }
    until("its Zoom row acts", || {
        Ok(tmux.ask("u1", "#{window_zoomed_flag}")? == "1")
    })?;
    until("it closes after the action", || Ok(!shows(&b, launcher)?))?;

    let aimed = tmux.call("inner", &["mios-menu", "-c", &b.name]);
    aimed.refused("too many arguments")?;
    for client in [&a, &b] {
        lacks(&tmux.screen(client)?, &[menu])?;
    }
    // tmux 3.8 draws a menu for every client of its window, so each client gets a window of its own.
    tmux.inner(&["new-session", "-d", "-s", "u2"])?;
    tmux.inner(&["switch-client", "-c", &a.name, "-t", "u2"])?;
    // Before tmux 3.8 the command only returns once the menu is closed.
    let bare = "tmux -S \"$1\" mios-menu >/dev/null 2>&1 &";
    let socket = tmux.dir.path().join("inner");
    run("sh")
        .args(["-c", bare, "sh", socket.to_str().unwrap()])
        .ok()?;
    until("the bare alias opens the menu on one client", || {
        Ok(shows(&a, menu)? != shows(&b, menu)?)
    })
}

/// `mouse_terms` turns mouse reports on for terminals whose terminfo does not mention a mouse.
fn listed_terminals_get_mouse_reports() -> Check {
    if !installed("tmux") || !installed("script") {
        return skip("tmux or script is not installed");
    }
    // The terminal here is a silent one: tmux itself answers the client's questions and would be given a mouse.
    let drawn = |keys: &str, term: &str| -> Res<String> {
        let tmux = Tmux::new(keys, ("80", "24"));
        let at = |name: &str| tmux.dir.path().join(name).display().to_string();
        let (socket, conf) = (at("inner"), at("inner.conf"));
        let session = format!(
            "tmux -S {socket} -f {conf} new-session \
             'tmux show -s terminal-features | grep mouse; echo READY; sleep 2'"
        );
        let drawn = run("script")
            .args(["-qec", &session, "/dev/null"])
            .env("TERM", term)
            .ok()?;
        has(&drawn, &["READY"])?;
        Ok(drawn)
    };
    let on = "\x1b[?1000h";
    let shipped = drawn(text(KEYS), "linux")?;
    has(&shipped, &[on])?;
    let terms = list(setting(&["keybindings", "tmux", "mouse_terms"]));
    assert!(terms.contains(&"linux"), "the text console has no mouse");
    for term in terms {
        has(&shipped, &[&format!("] {term}:mouse")])?;
    }
    for terms in [vec!["vt220"], vec![]] {
        let dir = tempfile::tempdir()?;
        let mut data = Value::Table(settings().clone());
        data["keybindings"]["tmux"]["mouse_terms"] = terms.clone().into();
        let input = dir.path().join("in.json");
        write(&input, &serde_json::to_string(&data)?);
        let made = native("mios-unit-gen")
            .args(["keybindings", "--from-json"])
            .args([&input])
            .args(["--emit-json"])
            .ok()?;
        let made: serde_json::Value = serde_json::from_str(&made)?;
        let keys = made[KEYS].as_str().ok_or("no key file")?;
        let reports = drawn(keys, "vt220")?.contains(on);
        assert_eq!(reports, !terms.is_empty(), "{terms:?}");
    }
    Ok(())
}

/// A click reaches the program under it once, at that program's own cell, whatever the status lines and split are.
fn clicks_land_on_the_cell_that_was_painted() -> Check {
    if !installed("tmux") {
        return skip("tmux is not installed");
    }
    const MARK: &str = "R3747"; // Painted at column 4, row 3 of the pane.
    const HIT: &str = "\x1b[<0;5;4M\x1b[<0;5;4m";
    let tmux = Tmux::new(text(KEYS), ("80", "24"));
    let client = tmux.client("xterm-256color")?;
    let type_in = |keys: &str| tmux.outer(&["send-keys", "-t", &client.window, "-l", keys]);
    let click = |x: usize, y: usize| type_in(&format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m"));
    for (position, lines) in [
        ("top", 0),
        ("top", 1),
        ("bottom", 1),
        ("top", 2),
        ("bottom", 2),
        ("top", 5),
        ("bottom", 5),
    ] {
        let status = match lines {
            0 => "off".into(),
            1 => "on".into(),
            n => format!("{n}"),
        };
        tmux.inner(&["set", "-t", "u1", "status", &status])?;
        tmux.inner(&["set", "-t", "u1", "status-position", position])?;
        for line in 0..lines {
            let option = format!("status-format[{line}]");
            tmux.inner(&["set", "-t", "u1", &option, &format!("STATUS{line}")])?;
        }
        for split in ["", "-v", "-h"] {
            let label = format!("{lines} status lines at the {position}, split {split:?}");
            let log = tmux.dir.path().join(format!("{position}{lines}{split}"));
            let probe = format!(
                "stty raw -echo; printf '\\033[?1003h\\033[?1006h\\033[2J\\033[4;5H{MARK}'; exec cat >{}",
                log.display()
            );
            let mut pane = tmux.ask("u1", "#{pane_id}")?;
            tmux.inner(&["kill-pane", "-a", "-t", &pane])?;
            tmux.inner(&["respawn-pane", "-k", "-t", &pane, "sleep 60"])?;
            until("the last mark is gone", || {
                Ok(!tmux.screen(&client)?.contains(MARK))
            })?;
            if !split.is_empty() {
                // The new pane, the one away from the corner, holds the program.
                let new = ["-P", "-F", "#{pane_id}", "-t", &pane, "sleep 60"];
                pane = tmux.inner(&[&["split-window", split], &new[..]].concat())?;
            }
            tmux.inner(&["respawn-pane", "-k", "-t", &pane, &probe])?;
            until(&format!("{label}: the mark is painted"), || {
                Ok(tmux.screen(&client)?.contains(MARK))
            })?;
            let place = tmux.ask(&pane, "#{pane_left} #{pane_top}")?;
            let (left, top) = place.split_once(' ').ok_or("no place")?;
            let (left, top): (usize, usize) = (left.parse()?, top.parse()?);
            assert_eq!(
                (left > 0, top > 0),
                (split == "-h", split == "-v"),
                "{label}"
            );
            let above = if position == "top" { lines } else { 0 };
            let screen = tmux.screen(&client)?;
            let painted: Vec<(usize, usize)> = screen
                .lines()
                .enumerate()
                .filter_map(|(y, line)| Some((line[..line.find(MARK)?].chars().count(), y)))
                .collect();
            assert_eq!(painted, [(left + 4, top + 3 + above)], "{label}\n{screen}");
            let shown = tmux.inner(&["capture-pane", "-p", "-t", &pane])?;
            assert_eq!(shown.lines().nth(3), Some(&*format!("    {MARK}")));

            // The program's whole input so far. A click that must go nowhere is followed by one that must arrive.
            let mut got = String::new();
            let mut reads = |more: &str| {
                got += more;
                until(&format!("{label}: input {got:?}"), || {
                    let now = fs::read_to_string(&log)?;
                    match got.starts_with(&now) {
                        true => Ok(now == got),
                        false => Err(format!("{label}: read {now:?}, not {got:?}").into()),
                    }
                })
            };
            let (x, y) = (left + 5, top + above + 4);
            click(x, y)?;
            reads(HIT)?;
            if above > 0 {
                // Without the status lines the click is that many rows too high, or outside the program.
                click(x, y - above)?;
                if above < 4 {
                    let row = 4 - above;
                    reads(&format!("\x1b[<0;5;{row}M\x1b[<0;5;{row}m"))?;
                }
            }
            if lines > 0 {
                click(70, if position == "top" { 1 } else { 24 })?;
            }
            match split {
                "-h" => drop(click(left, y)?),
                "-v" => drop(click(x, top + above)?),
                _ => {}
            }
            click(x, y)?;
            reads(HIT)?;
            // 300 ms after two quick clicks tmux acts on a double click, which would select a word now.
            sleep(Duration::from_millis(400));
            fs::write(tmux.ask(&pane, "#{pane_tty}")?, "\x1b[?1003l\x1b[?1006l")?;
            until("the program stops asking for the mouse", || {
                Ok(tmux.ask(&pane, "#{mouse_any_flag}")? == "0")
            })?;
            click(x, y)?;
            tmux.inner(&["send-keys", "-t", &pane, "-l", "k"])?;
            reads("k")?;
        }
    }
    Ok(())
}

/// The theme and prompt a terminal loads at start come from mios-gen alone, and a bad setting writes nothing.
fn the_terminal_theme_is_rendered_by_one_program() -> Check {
    const TEMPLATE: &str = "usr/share/mios/theme/templates/oh-my-posh.omp.json.tmpl";
    // A terminal starts in the caller's home, so a relative root would not find the installed settings.
    for (path, calls) in [("usr/libexec/mios/mios-terminal", 2), (PROFILE, 1)] {
        let calls_found = text(path).matches("render-tmux-theme --root / --runtime");
        assert_eq!(calls_found.count(), calls, "{path}");
        lacks(text(path), &["render-tmux-theme --runtime"])?;
    }
    let dir = tempfile::tempdir()?;
    let (called, user) = (dir.path().join("called"), dir.path().join("user.toml"));
    for tool in ["python3", "mios-unit-gen"] {
        let script = format!("#!/bin/sh\necho {tool} >>{}\nexit 9\n", called.display());
        stand_in(&dir.path().join("bin"), tool, &script);
    }
    let render = |root: &Path, out: &Path, setting: &str| {
        write(&user, setting);
        native("mios-gen")
            .args(["render-tmux-theme", "--root"])
            .args([root, Path::new("--runtime"), out])
            .path_first(&dir.path().join("bin"))
            .env("MIOS_UNIT_GEN", dir.path().join("bin/mios-unit-gen"))
            .env("MIOS_TOML_ROOT", root)
            .env("MIOS_HOST_TOML", dir.path().join("no-host.toml"))
            .env("MIOS_USER_TOML", &user)
    };
    let read = |out: &Path, name: &str| fs::read_to_string(out.join(name));

    let out = dir.path().join("shipped");
    render(repo(), &out, "").ok()?;
    let conf = read(&out, "tmux.conf")?;
    assert!(conf.contains(text(KEYS)), "the key bindings are not in it");
    let prompt = read(&out, "mios.omp.json")?;
    assert!(prompt.ends_with("}\n") && prompt.is_ascii());
    lacks(&prompt, &["@MIOS:"])?;
    let data: serde_json::Value = serde_json::from_str(&prompt)?;
    assert!(data["blocks"][0]["segments"][0]["style"].is_string());
    has(&prompt, &["\"powerline\"", "powerline_symbol"])?;

    let out = dir.path().join("ascii");
    render(repo(), &out, "[theme.prompt]\nglyph_mode = \"ascii\"\n").ok()?;
    let prompt = read(&out, "mios.omp.json")?;
    let data: serde_json::Value = serde_json::from_str(&prompt)?;
    assert!(data["blocks"][0]["segments"][0]["style"].is_string());
    lacks(&prompt, &["\"powerline\"", "powerline_symbol"])?;

    let refuse = |root: &Path, setting: &str, why: &str| -> Check {
        let out = dir.path().join("refused");
        render(root, &out, setting).refused(why)?;
        for file in ["tmux.conf", "mios.omp.json"] {
            assert!(!out.join(file).exists(), "{file} written, though {why}");
        }
        Ok(())
    };
    let emoji = "[theme.prompt]\nglyph_mode = \"emoji\"\n";
    refuse(repo(), emoji, "glyph modes")?;
    let root = tree(&[TOML, TEMPLATE]);
    render(root.path(), &dir.path().join("copy"), "").ok()?;
    let token = text(TEMPLATE).replacen("@MIOS:accent@", "@MIOS:no_such_token@", 1);
    write(&root.path().join(TEMPLATE), &token);
    refuse(root.path(), "", "no_such_token")?;
    assert!(!called.exists(), "called {}", fs::read_to_string(&called)?);
    Ok(())
}

/// A host offers a session only when the entry and its transport both list the host's role.
fn a_role_is_offered_what_both_lists_name() -> Check {
    let resolve = |root: &Path, role: &str, entry: &str, transport: &str| {
        native("miosd")
            .args(["remote-session", "resolve", "--host", "h1"])
            .args(["--dns-name", "h1.example", "--root"])
            .args([root])
            .args(["--role", role, "--entry", entry, "--transport", transport])
    };
    for role in ["device", "blade", "dev", "node", "windows"] {
        let target = resolve(repo(), role, "tmux-os", "terminal").ok()?;
        has(&target, &["\"entry\": \"tmux-os\"", "ssh://h1.example"])?;
    }
    let refused = "is not offered on h1";
    resolve(repo(), "nonesuch", "tmux-os", "terminal").refused(refused)?;
    resolve(repo(), "device", "mios", "rdp").refused(refused)?;
    for (rows, id) in [("transports", "terminal"), ("entries", "tmux-os")] {
        let root = changed(|data| {
            let row = row(&mut data["remote"]["sessions"][rows], id);
            let roles = row["roles"].as_array_mut().unwrap();
            roles.retain(|role| role.as_str() != Some("device"));
        });
        resolve(root.path(), "device", "tmux-os", "terminal").refused(refused)?;
    }
    Ok(())
}

/// The generated copies of the session tables carry the same ids and roles as mios.toml.
fn the_session_tables_are_projected_whole() -> Check {
    let field = Regex::new(r#"\b(?:id = ("[^"]+")|roles = (\[[^\]]*\]))"#)?;
    let web = text("usr/share/mios/configurator/mios.html");
    let web = &web[web.find("[remote.sessions]").ok_or("not in the web page")?..];
    for name in ["transports", "entries"] {
        let mut wanted = Vec::new();
        for row in setting(&["remote", "sessions", name]).as_array().unwrap() {
            wanted.extend([row["id"].to_string(), row["roles"].to_string()]);
        }
        let start = web.find(&format!("\n{name} = [\n")).ok_or("no web table")?;
        let table = &web[start..];
        let mut copies = vec![("mios.html", &table[..table.find("\n]").unwrap()])];
        let variable = format!("MIOS_REMOTE_SESSIONS_{}", name.to_uppercase());
        for path in [
            "automation/lib/globals.sh",
            "automation/lib/globals.ps1",
            "usr/share/mios/reference/env-baseline.txt",
        ] {
            let whole = Regex::new(&format!(r"(?m)^.*\b{variable}\b[^{{]*?(\{{ .*)$"))?;
            let line = whole.captures(text(path)).ok_or(path)?.get(1).unwrap();
            copies.push((path, line.as_str()));
        }
        for (path, copy) in copies {
            let found: Vec<&str> = field
                .captures_iter(copy)
                .map(|c| c.get(1).or(c.get(2)).unwrap().as_str())
                .collect();
            assert_eq!(found, wanted, "{path} {name}");
        }
    }
    Ok(())
}

/// What is wrong with [terminal.desktop].
fn desktop_problems(data: &Value) -> Vec<String> {
    let Some(desktop) = data["terminal"].get("desktop") else {
        return vec!["no [terminal.desktop]".into()];
    };
    let (layout, mut wrong) = (&desktop["layout"], Vec::new());
    for (names, tables) in [
        (&layout["views_order"], "views"),
        (&desktop["environments"], "env"),
    ] {
        for name in list(names) {
            if desktop[tables].get(name).is_none() {
                wrong.push(format!("{tables}.{name} has no table"));
            }
        }
    }
    let workspace = &data["mcp"]["tmux"]["workspace"];
    if layout.get("head_percent").is_some() && workspace.get("head_percent").is_some() {
        wrong.push("head_percent is set twice".into());
    }
    wrong
}
fn the_terminal_desktop_tables_agree() -> Check {
    let mut data = Value::Table(settings().clone());
    assert!(desktop_problems(&data).is_empty());
    let desktop = &data["terminal"]["desktop"];
    let shapes = ["sysrescue", "vm", "wsl", "cloud", "windows"];
    assert_eq!(list(&desktop["environments"]), shapes);
    let first = &data["terminal"]["monitor"]["desktop_panel"]["default_view"];
    assert!(desktop["views"].get(first.as_str().unwrap()).is_some());
    has(text(TOML), &["\"terminal.desktop.views.agents.order\""])?;

    let desktop = &mut data["terminal"]["desktop"];
    let order = desktop["layout"]["views_order"].as_array_mut().unwrap();
    order.push("ghost".into());
    let layout = desktop["layout"].as_table_mut().unwrap();
    layout.insert("head_percent".into(), 38.into());
    desktop["env"].as_table_mut().unwrap().remove("vm");
    let wrong = [
        "views.ghost has no table",
        "env.vm has no table",
        "head_percent is set twice",
    ];
    assert_eq!(desktop_problems(&data), wrong);
    let terminal = data["terminal"].as_table_mut().unwrap();
    terminal.remove("desktop");
    assert_eq!(desktop_problems(&data), ["no [terminal.desktop]"]);
    Ok(())
}

/// What is wrong with [keymap]: its three fixed shortcuts and its two editing modes.
fn keymap_problems(data: &Value) -> Vec<String> {
    const ANCHORS: [(&str, &str); 3] = [
        ("close-window", "SUPER+q"),
        ("browser", "SUPER+b"),
        ("terminal", "SUPER+space"),
    ];
    let Some(map) = data.get("keymap") else {
        return vec!["no [keymap]".into()];
    };
    let actions = &data["keybindings"]["global"]["action_argv"];
    let known = |action: &str| {
        ["hypr:killactive", "exec:mios-terminal"].contains(&action) || actions.get(action).is_some()
    };
    let mut wrong = Vec::new();
    for (name, chord) in ANCHORS {
        let Some(bind) = map["bind"].get(name) else {
            wrong.push(format!("{name} is missing"));
            continue;
        };
        if !bind["chord"].as_str().unwrap().eq_ignore_ascii_case(chord) {
            wrong.push(format!("{name} is not {chord}"));
        }
        if !known(bind["action"].as_str().unwrap()) {
            wrong.push(format!("{name} does nothing known"));
        }
    }
    for mode in ["vim", "emacs"] {
        let moves = map["mode"]
            .get(mode)
            .and_then(|m| m.get("move")?.as_table());
        if !list(&map["modes"]).contains(&mode) || moves.is_none_or(|m| m.is_empty()) {
            wrong.push(format!("mode {mode} is incomplete"));
        }
    }
    let mut anchors = list(&map["anchors"]);
    anchors.sort_unstable();
    if anchors != ["browser", "close-window", "terminal"] {
        wrong.push("anchors differ".into());
    }
    wrong
}
fn the_keymap_is_complete() -> Check {
    let data = Value::Table(settings().clone());
    assert!(keymap_problems(&data).is_empty());
    let broken = |change: &dyn Fn(&mut Value)| {
        let mut data = data.clone();
        change(&mut data["keymap"]);
        keymap_problems(&data)
    };
    for name in ["close-window", "browser", "terminal"] {
        let wrong = broken(&|map| drop(map["bind"].as_table_mut().unwrap().remove(name)));
        assert_eq!(wrong, [format!("{name} is missing")]);
    }
    let wrong = broken(&|map| map["bind"]["close-window"]["chord"] = "SUPER+c".into());
    assert_eq!(wrong, ["close-window is not SUPER+q"]);
    let wrong = broken(&|map| map["bind"]["browser"]["action"] = "mios:nothing".into());
    assert_eq!(wrong, ["browser does nothing known"]);
    let wrong = broken(&|map| drop(map["mode"].as_table_mut().unwrap().remove("vim")));
    assert_eq!(wrong, ["mode vim is incomplete"]);
    let mut none = data.clone();
    none.as_table_mut().unwrap().remove("keymap");
    assert_eq!(keymap_problems(&none), ["no [keymap]"]);
    Ok(())
}

fn there_is_one_profile_file_per_shell() -> Check {
    let mut files: Vec<_> = fs::read_dir(repo().join("etc/profile.d"))?
        .map(|entry| entry.unwrap().file_name())
        .collect();
    files.sort();
    assert_eq!(files, ["50-mios.csh", "50-mios.sh"]);
    run("bash").args(["-n", PROFILE]).ok()?;
    let budget = setting(&["legibility", "file_budget", "domains", "etc", "max_files"]);
    assert!(
        budget.as_integer().unwrap() <= 85,
        "the budget of etc grew back"
    );
    // The last block of the file: a short name for a program that is installed under a longer one.
    let bin = tempfile::tempdir()?;
    stand_in(bin.path(), "codium", "#!/bin/sh\n");
    let aliases = format!("source {PROFILE} >/dev/null 2>&1; alias");
    let aliases = run("bash")
        .args(["--norc", "-ic", &aliases])
        .path_first(bin.path())
        .ok()?;
    has(&aliases, &["alias zai='zai-cli'"])?;
    assert_eq!(
        aliases.contains("alias code='codium'"),
        !installed("code"),
        "code stands for codium only where there is no code"
    );
    Ok(())
}

/// An interactive login opens the MiOS terminal once; a shell inside it stays a plain shell.
fn a_login_opens_the_terminal_once() -> Check {
    if !installed("script") {
        return skip("script, which gives a program a terminal, is not installed");
    }
    const GUARD: &str = "    [ -z \"${MIOS_MOTD_SHOWN:-}\" ] || return 0\n";
    let whole = text(PROFILE);
    let start = whole.find("# Snippet: zz-mios-motd.sh").ok_or("no block")?;
    let block = &whole[start..];
    let block = &block[..block.find("unset -f _mios_profile_step").unwrap()];
    has(block, &[GUARD])?;
    let login = |block: &str, attach: &str, env: &[(&str, &str)]| -> Res<Vec<String>> {
        let dir = tempfile::tempdir()?;
        let d = dir.path().display();
        let mut block = block.to_string();
        for (real, name) in [
            ("/usr/libexec/mios/mios-terminal", "mios-terminal"),
            ("/usr/bin/mios-toml-get", "mios-toml-get"),
        ] {
            block = block.replace(real, &format!("{d}/{name}"));
        }
        write(&dir.path().join("block.sh"), &block);
        // The stand-in terminal opens a shell that reads the same block, at most three deep.
        stand_in(
            dir.path(),
            "mios-terminal",
            &format!(
                "#!/bin/bash\necho \"terminal $MIOS_MOTD_SHOWN\" >>{d}/log\n\
                 [ \"$(grep -c ^terminal {d}/log)\" -lt 3 ] || exit 0\n\
                 exec bash --noprofile --norc -ic '. {d}/block.sh; echo nested >>{d}/log'\n"
            ),
        );
        stand_in(
            dir.path(),
            "mios-toml-get",
            &format!(
                "#!/bin/sh\ncase \"$1 $2\" in\n'terminal.startup auto_attach') echo {attach} ;;\n\
                 'mcp.agents binary') echo {d}/relay ;;\n*) exit 1 ;;\nesac\n"
            ),
        );
        let relay = format!("#!/bin/sh\necho \"workspace $*\" >>{d}/log\n");
        stand_in(dir.path(), "relay", &relay);
        let shell =
            format!("bash --noprofile --norc -ic '. {d}/block.sh; echo returned >>{d}/log'");
        let mut session = run("script").args(["-qec", &shell, "/dev/null"]);
        for (name, value) in env {
            session = session.env(name, value);
        }
        session.ok()?;
        let log = fs::read_to_string(dir.path().join("log"))?;
        Ok(log.lines().map(String::from).collect())
    };
    let shown = ("MIOS_MOTD_SHOWN", "1");
    assert_eq!(login(block, "true", &[])?, ["terminal 1", "nested"]);
    assert_eq!(login(block, "true", &[shown])?, ["returned"]);
    let pane = login(block, "true", &[shown, ("TMUX", "/tmp/fake,1,0")])?;
    assert_eq!(pane, ["workspace --workspace-hook ensure", "returned"]);
    assert_eq!(login(block, "false", &[])?, ["returned"]);
    let unguarded = login(&block.replace(GUARD, ""), "true", &[])?;
    assert_eq!(unguarded.iter().filter(|l| *l == "terminal 1").count(), 3);
    Ok(())
}

/// The names in [agent_cli].tools that are MiOS's own, or not.
fn agents(own: bool) -> Vec<&'static str> {
    let rows = setting(&["agent_cli", "tools"]).as_array().unwrap();
    let is_own = |row: &&Value| row.get("system_owned").and_then(Value::as_bool) == Some(true);
    rows.iter()
        .filter(|row| is_own(row) == own)
        .map(|row| row["name"].as_str().unwrap())
        .collect()
}
/// `@` asks MiOS AI, never a mios verb; only a name typed against it reaches another agent.
fn an_at_prompt_reaches_the_right_agent() -> Check {
    let dir = tempfile::tempdir()?;
    let mios: PathBuf = stand_in(dir.path(), "mios", "#!/bin/sh\nprintf '%s|' \"$@\"\n");
    let at = |args: &[&str], typed: &str| {
        native("mios-agent-relay")
            .args(["run", "@"])
            .args(args)
            .input(typed)
            .env("MIOS_AT_MIOS_BIN", &mios)
            .env("MIOS_VENDOR_TOML", repo().join(TOML))
            .ok()
    };
    let others = agents(false);
    let first = others[0];
    for name in &others {
        let sent = at(&[&format!("--agent={name}"), "explain this file"], "")?;
        assert_eq!(sent, format!("agent|{name}|explain this file|"));
        let upper = name.to_uppercase();
        let sent = at(&[&format!("--agent={upper}"), "hi"], "")?;
        assert_eq!(sent, format!("agent|{name}|hi|"));
        // After a space the same name is only the first word of a question.
        for word in [name.to_string(), name[..1].to_uppercase() + &name[1..]] {
            let question = format!("{word} Shannon invented what?");
            assert_eq!(at(&[&question], "")?, format!("--no-tools|{question}|"));
        }
    }
    assert_eq!(
        at(&[&format!("--agent={first}")], "")?,
        format!("agent|{first}|")
    );
    for name in agents(true).into_iter().chain(["hello"]) {
        let sent = at(&[&format!("--agent={name}"), "there"], "")?;
        assert_eq!(sent, format!("--no-tools|{name} there|"));
    }
    for prompt in ["status", "update", "why is the fan loud"] {
        assert_eq!(at(&[prompt], "")?, format!("--no-tools|{prompt}|"));
    }
    assert_eq!(at(&[], "status\n")?, "--no-tools|status|");

    // The login shell turns the typed line into those arguments, and keeps the space after @ meaningful.
    let typed = format!(
        "lines=(\"$@\"); set --; source {PROFILE} >/dev/null 2>&1; for line in \"${{lines[@]}}\"; do \
         READLINE_LINE=$line; __mios_at_dispatch; eval \"set -- $READLINE_LINE\"; shift; \
         printf '%s|' \"$@\"; echo; done"
    );
    let sent = run("bash")
        .args(["--norc", "-ic", &typed, "x"])
        .args([format!("@{first} fix this"), format!("@ {first} fix this")])
        .args(["@ status"])
        .ok()?;
    let sent: Vec<&str> = sent.lines().collect();
    let wanted = [
        &*format!("--agent={first}|fix this|"),
        &format!("{first} fix this|"),
        "status|",
    ];
    assert!(sent.ends_with(&wanted), "{sent:?}");
    Ok(())
}

const CASES: &[Case] = &[
    (
        "the menu opens on the client that asked",
        the_menu_opens_on_the_client_that_asked,
    ),
    (
        "listed terminals get mouse reports",
        listed_terminals_get_mouse_reports,
    ),
    (
        "clicks land on the cell that was painted",
        clicks_land_on_the_cell_that_was_painted,
    ),
    (
        "the terminal theme is rendered by one program",
        the_terminal_theme_is_rendered_by_one_program,
    ),
    (
        "a role is offered what both lists name",
        a_role_is_offered_what_both_lists_name,
    ),
    (
        "the session tables are projected whole",
        the_session_tables_are_projected_whole,
    ),
    (
        "the terminal desktop tables agree",
        the_terminal_desktop_tables_agree,
    ),
    ("the keymap is complete", the_keymap_is_complete),
    (
        "there is one profile file per shell",
        there_is_one_profile_file_per_shell,
    ),
    (
        "a login opens the terminal once",
        a_login_opens_the_terminal_once,
    ),
    (
        "an at prompt reaches the right agent",
        an_at_prompt_reaches_the_right_agent,
    ),
];

#[test]
fn menus() {
    table(CASES);
}
