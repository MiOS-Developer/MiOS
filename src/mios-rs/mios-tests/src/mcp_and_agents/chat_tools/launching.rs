// AI-hint: Tests of the launchers behind the chat front end's tools: finding an app by name, starting it here or on Windows, and saying honestly whether it opened, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/mcp_and_agents/chat_tools.rs, usr/libexec/mios/mios-launch, usr/libexec/mios/mios-windows, usr/libexec/mios/mios-find, usr/libexec/mios/mios-gui, usr/libexec/mios/mios-apps
use super::{closed_port, fields, Server};
use crate::support::*;
use serde_json::{json, Value};
use std::{fs, os::unix::fs::symlink, path::PathBuf};
use tempfile::TempDir;

/// A desktop made of stand-ins: every launcher finds only what a case puts in `dir`, and Windows is a server here.
struct Desk {
    dir: TempDir,
    windows: Server,
}
/// Answers like the Windows desktop's executor, with these replies to /launch and, in turn, to /windows.
fn desk_with(launched: Value, mut windows: Vec<Option<Value>>) -> Desk {
    let windows = Server::new(move |request| {
        let body = match request.path.as_str() {
            "/health" => json!({"ok": true}),
            "/launch" => launched.clone(),
            "/windows" if windows.len() > 1 => windows.remove(0)?,
            "/windows" => windows[0].clone()?,
            _ => return Some((404, "{}".into())),
        };
        Some((200, body.to_string()))
    });
    let desk = Desk {
        dir: tempfile::tempdir().unwrap(),
        windows,
    };
    desk.settings("");
    desk.apps(&[]);
    for (name, body) in [
        (
            "mios-apps",
            "echo x >> \"${0%/bin/*}/asked\"; cat \"${0%/bin/*}/inventory\"",
        ),
        ("mios-app-type", "printf '%s\\n' \"$1\""),
        ("mios-everything", "exit 0"),
        ("mios-find", "exit 1"),
        ("mios-gen", "exit 1"),
        ("flatpak", "exit 0"),
    ] {
        desk.stub(name, body);
    }
    desk
}
fn seen(ids: &[i64]) -> Option<Value> {
    let windows: Vec<Value> = ids
        .iter()
        .map(|id| json!({"hwnd": id, "title": "Window"}))
        .collect();
    Some(json!({"ok": true, "windows": windows}))
}
fn desk() -> Desk {
    let target = json!({"id": "win-test", "platform": "windows", "session_id": "s1", "backend": "oscontrol"});
    desk_with(
        json!({"ok": true, "fired": true, "launched": true, "target": "x", "execution_target": target}),
        vec![seen(&[])],
    )
}
impl Desk {
    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn stub(&self, name: &str, body: &str) -> PathBuf {
        stand_in(&self.at("bin"), name, &format!("#!/bin/sh\n{body}\n"))
    }
    /// A program that adds its arguments to the file `log` and ends with this code.
    fn recorder(&self, name: &str, log: &str, code: i32) {
        self.stub(
            name,
            &format!(
                "printf '%s\\n' \"$*\" >> '{}'; exit {code}",
                self.at(log).display()
            ),
        );
    }
    /// The lines of a file, which it then removes; none when there is no file.
    fn take(&self, log: &str) -> Vec<String> {
        let lines = fs::read_to_string(self.at(log)).unwrap_or_default();
        fs::remove_file(self.at(log)).ok();
        lines.lines().map(String::from).collect()
    }
    fn settings(&self, more: &str) {
        write(
            &self.at("mios.toml"),
            &format!("[os_control]\nexecutor_transport = \"http\"\n{more}"),
        );
    }
    /// What `mios-apps --json` lists: category, name, description, launch command.
    fn apps(&self, rows: &[App]) {
        let line = |a: &App| {
            json!({"category": a.0, "name": a.1, "description": a.2, "launch": a.3}).to_string()
                + "\n"
        };
        write(
            &self.at("inventory"),
            &rows.iter().map(line).collect::<String>(),
        );
    }
    /// A desktop entry in one of the data folders `xdg-home` and `xdg-dir`.
    fn entry(&self, folder: &str, name: &str, category: &str) -> PathBuf {
        let program = self.stub(&format!("{name}-bin"), "exit 0");
        let file = self.at(folder).join(format!("applications/{name}.desktop"));
        write(
            &file,
            &format!(
                "[Desktop Entry]\nName={name}\nExec={}\nCategories={category};\n",
                program.display()
            ),
        );
        file
    }
    fn run(&self, script: &str, args: &[&str]) -> Run {
        self.run_file(&repo().join("usr/libexec/mios").join(script), args)
    }
    fn run_file(&self, script: &std::path::Path, args: &[&str]) -> Run {
        self.dressed(run("bash").args([script]).args(args))
    }
    /// The same without HOME and the person's data folder.
    fn run_homeless(&self, script: &str, args: &[&str]) -> Run {
        let script = repo().join("usr/libexec/mios").join(script);
        self.dressed(
            run("env")
                .args(["-u", "HOME", "-u", "XDG_DATA_HOME", "bash"])
                .args([script])
                .args(args),
        )
    }
    fn dressed(&self, run: Run) -> Run {
        let libexec = repo().join("usr/libexec/mios");
        let path = std::env::var("PATH").unwrap();
        run.env(
            "PATH",
            format!("{}:{}:{path}", self.at("bin").display(), libexec.display()),
        )
        .env("MIOS_VENDOR_TOML", self.at("mios.toml"))
        .env("MIOS_HOST_TOML", self.at("absent"))
        .env("MIOS_USER_TOML", self.at("absent"))
        .env("MIOS_OSCONTROL_EXECUTOR", &self.windows.url)
        .env("MIOS_PORTS_OSCONTROL", closed_port().to_string())
        .env("MIOS_AGENT_ENV_DIR", self.dir.path())
        .env("MIOS_WIN_NATIVE_CACHE", self.at("windows-native.cache"))
        .env("MIOS_GAMES_CACHE", self.at("windows-games.cache"))
        .env("MIOS_WINDOWS_PWSH", self.at("pwsh"))
        .env("MIOS_LAUNCH_NO_PREFLIGHT", "1")
        .env("XDG_DATA_HOME", self.at("xdg-home"))
        .env(
            "XDG_DATA_DIRS",
            format!(":{}:", self.at("xdg-dir").display()),
        )
        .limit(120)
    }
    /// A copy of a launcher that believes it runs inside Windows.
    fn on_windows(&self, script: &str) -> PathBuf {
        write(&self.at("version"), "Linux Microsoft WSL2");
        let source = text(&format!("usr/libexec/mios/{script}"))
            .replace("/mnt/c/Windows/System32/cmd.exe", "/bin/sh")
            .replace("[ -d /mnt/c/Windows ]", "[ -d /usr ]")
            .replace("/proc/version", &self.at("version").display().to_string());
        let copy = stand_in(&self.at("usr/libexec/mios"), script, &source);
        symlink(repo().join("usr/lib"), self.at("usr/lib")).ok();
        copy
    }
    /// The launches Windows was asked for since the last look: the app and the window title to wait for.
    fn launched(&self) -> Vec<(String, String)> {
        let mut asked = self.windows.asked.lock().unwrap();
        let word = |body: &Value, key: &str| body[key].as_str().unwrap().to_owned();
        let launched = asked.iter().filter(|r| r.path == "/launch");
        let launched = launched
            .map(|r| (word(&r.body, "app"), word(&r.body, "verify")))
            .collect();
        asked.clear();
        launched
    }
}
type App = (&'static str, &'static str, &'static str, &'static str);
const RETOOL: App = (
    "linux-rpm-gui",
    "sample-retool",
    "System Retool",
    "mios-gui bad",
);
const TOOLKIT: App = (
    "linux-flatpak",
    "alpha-toolkit",
    "Alpha Toolkit",
    "mios-gui good",
);
const NEITHER: &str = "[mios-find.aliases]\neditor = \"absent-editor\"\n";

/// Runs one shell function of a launcher on its own; `end` matches the line that closes it, or the last one before that.
fn function(script: &str, name: &str, end: &str, code: &str) -> Run {
    let cut = format!("/^ *{name}() *{{/,/{end}/{{/^}}$/d;p}}");
    let eval =
        format!("eval \"$(sed -n '{cut}' usr/libexec/mios/{script}; echo; echo '}}')\"; {code}");
    run("bash").args(["-c", &eval])
}

const CASES: &[Case] = &[
    (
        "Windows gets an app, a store app, a path or an address as what it is",
        || {
            let desk = desk();
            // The name, the cached inventory, the Start Menu's answer, what Windows starts, the title it waits for ("*": any).
            for (name, cache, start, app, title) in [
            ("Alpha Synthetic App", "", "proto://launch/99", "proto://launch/99", "*"),
            ("Vendor Sample App", "", r"shell:appsFolder\Vendor.Sample_abc123!App", r"shell:appsFolder\Vendor.Sample_abc123!App", "*"),
            ("scheme:open-panel", "", "", "scheme:open-panel", ""),
            ("proto://a/b", "", "", "proto://a/b", ""),
            ("scheme+v2:open", "", "", "scheme+v2:open", ""),
            (r"shell:appsFolder\proto://launch/99", "", "", "proto://launch/99", ""),
            (r"shell:AppsFolder\scheme:open-panel", "", "", "scheme:open-panel", ""),
            (r"shell:AppsFolder\Vendor.Sample_abc123!App", "", "", r"shell:AppsFolder\Vendor.Sample_abc123!App", "Sample"),
            (r"SHELL:APPSFOLDER\Vendor.Pkg_hash!App", "", "", r"SHELL:APPSFOLDER\Vendor.Pkg_hash!App", "Pkg"),
            ("shell:appsFolder/SingleName_hash!App", "", "", "shell:appsFolder/SingleName_hash!App", "SingleName"),
            ("SHELL:APPSFOLDER/SingleName_hash!App", "", "", "SHELL:APPSFOLDER/SingleName_hash!App", "SingleName"),
            (r"C:\Apps\tool.exe", "", "", r"C:\Apps\tool.exe", "tool"),
            ("Demo Tool", r"Demo Tool|C:\Tools\demo.exe", "", r"C:\Tools\demo.exe", "*"),
            ("App: Subtitle", r"App: Subtitle|C:\Apps\Subtitle.exe", "", r"C:\Apps\Subtitle.exe", "App: Subtitle"),
            ("Mounted", "Mounted|/mnt/d/Apps/m.exe", "", r"D:\Apps\m.exe", "*"),
            // A word inside another word is no match, the start of one is.
            ("tool", "Sample Retool|C:\\Tools\\retool.exe|windows-gui\nAlpha Toolkit|C:\\Tools\\alpha.exe", "", r"C:\Tools\alpha.exe", "*"),
        ] {
            write(&desk.at("windows-native.cache"), &format!("{cache}|windows-gui\n"));
            stand_in(desk.dir.path(), "pwsh", &format!("#!/bin/sh\nprintf '%s\\n' '{start}'\n"));
            desk.stub("wslpath", r"[ $1 = -w ] && [ $2 = /mnt/d/Apps/m.exe ] && echo 'D:\Apps\m.exe'");
            desk.run("mios-windows", &["launch", name]).ok().map_err(|e| format!("{name}: {e}"))?;
            let sent = desk.launched();
            assert_eq!(sent.len(), 1, "{name}");
            assert_eq!(sent[0].0, app, "{name}");
            assert!(title == "*" || sent[0].1 == title, "{name} waits for {}", sent[0].1);
        }

            fs::remove_file(desk.at("pwsh"))?;
            // What mios-find knows counts only when it is a Windows launch.
            desk.recorder("mios-gui", "gui", 0);
            for (name, found, app) in [
                (
                    "sample-win-app",
                    r#"mios-windows launch "proto://launch/77""#,
                    Some("proto://launch/77"),
                ),
                ("missing-win-app", "mios-gui sample-retool", None),
                ("tool", "", None),
            ] {
                write(
                    &desk.at("windows-native.cache"),
                    "Sample Retool|C:\\Tools\\retool.exe|windows-gui\n",
                );
                desk.stub("mios-find", &format!("echo '{found}'"));
                let done = desk.run("mios-windows", &["launch", name]).done()?;
                assert_eq!(done.code, i32::from(app.is_none()), "{name}: {}", done.err);
                let sent: Vec<String> = desk.launched().into_iter().map(|sent| sent.0).collect();
                assert_eq!(sent, Vec::from_iter(app), "{name}");
            }
            assert!(desk.take("gui").is_empty(), "a Linux app must not start");
            Ok(())
        },
    ),
    (
        "the general launcher passes Windows targets on unchanged",
        || {
            let desk = desk();
            write(
                &desk.at("windows-native.cache"),
                "App: Subtitle|C:\\Apps\\Subtitle.exe|windows-gui\n",
            );
            let launcher = desk.on_windows("mios-launch");
            for (name, app, title) in [
                ("proto://a/b", "proto://a/b", ""),
                ("scheme:action", "scheme:action", ""),
                ("scheme+v2:open", "scheme+v2:open", ""),
                (r"windows C:\Apps\tool.exe", r"C:\Apps\tool.exe", "tool"),
                ("App: Subtitle", r"C:\Apps\Subtitle.exe", "App: Subtitle"),
            ] {
                desk.run_file(&launcher, &[name])
                    .ok()
                    .map_err(|e| format!("{name}: {e}"))?;
                assert_eq!(desk.launched(), [(app.into(), title.into())], "{name}");
            }
            // Only a bare name loses its .exe, and a printed hyphen is an ordinary one in any locale.
            desk.recorder("mios-windows", "windows", 0);
            for (name, passed) in [
                (r"C:\Apps\tool.exe", r"C:\Apps\tool.exe"),
                ("D:/Apps/tool.exe", "D:/Apps/tool.exe"),
                ("/mnt/d/Apps/tool.exe", "/mnt/d/Apps/tool.exe"),
                ("tool.exe", "tool"),
                ("dark\u{2011}tool.exe", "dark-tool"),
            ] {
                desk.run("mios-launch", &[name]).env("LC_ALL", "C").ok()?;
                assert_eq!(desk.take("windows"), [format!("launch {passed}")], "{name}");
            }
            Ok(())
        },
    ),
    (
        "a name that fits several games is answered with their list, drawn by the monitor when it is there",
        || {
            let desk = desk();
            write(&desk.at("windows-games.cache"), "Same Game|a\nSame Game|b\n");
            let launcher = desk.on_windows("mios-launch");
            let mut lists = Vec::new();
            for monitor in ["exit 3", "[ \"$1\" = --selector ] || exit 2; printf '<%s>' \"$@\"; cat"] {
                stand_in(&desk.at("usr/libexec/mios"), "mios-mon", &format!("#!/bin/bash\n{monitor}\n"));
                let run = desk.run_file(&launcher, &["Same Game"]).env("COLUMNS", "60");
                let done = run.done()?;
                assert_eq!(done.code, 2, "{}", done.err);
                lists.push(done.err.split_once("games cache:\n").unwrap().1.to_owned());
            }
            assert_eq!(lists, [
                "  Same Game\n  Same Game\nRe-run with the exact display name\n",
                "<--selector><--cols><60><Launcher: ambiguous><Re-run with the exact display name>Same Game\nSame Game\n",
            ]);
            Ok(())
        },
    ),
    (
        "all launchers tell an address from a title or a path",
        || {
            for script in ["mios-launch", "mios-windows", "mios-apps"] {
                let code = r#"for s in proto://a/b scheme:action scheme+v2:open "App: Subtitle" "windows C:\\Apps\\tool.exe" "C:\\Apps\\tool.exe"; do _is_protocol_uri "$s" && echo yes || echo no; done"#;
                let said = function(script, "_is_protocol_uri", "^}$", code).ok()?;
                assert_eq!(
                    said.split_whitespace().collect::<Vec<_>>(),
                    ["yes", "yes", "yes", "no", "no", "no"],
                    "{script}"
                );
            }
            let url = "https://example.com/a?b=1";
            assert_eq!(
                function(
                    "mios-open-url",
                    "_to_windows_url",
                    "^}$",
                    &format!("_to_windows_url '{url}'")
                )
                .ok()?
                .trim(),
                url
            );
            Ok(())
        },
    ),
    (
        "the PowerShell the Windows launcher writes is quoted for PowerShell",
        || {
            let desk = desk();
            let log = desk.at("asked-pwsh");
            let script = format!("#!/bin/sh\nprintf '%s' \"$*\" > '{}'\necho 'shell:appsFolder\\Vendor.Pkg_hash!App'\n", log.display());
            stand_in(desk.dir.path(), "pwsh", &script);
            desk.run("mios-windows", &["launch", "Vendor Sample App"])
                .ok()?;
            assert_eq!(
                desk.launched()[0].0,
                r"shell:appsFolder\Vendor.Pkg_hash!App"
            );
            let asked = fs::read_to_string(log)?;
            has(&asked, &[r"'shell:appsFolder\' + $aid"])?;
            lacks(&asked, &[r"'shell:appsFolder\\'"])?;
            let code = r#"_build_uri_center_ps "Start-Process 'proto://a''b'" "Tool's Window""#;
            has(
                &function("mios-windows", "_build_uri_center_ps", "^PSEOF$", code).ok()?,
                &["$hint = 'Tool''s Window'", "Start-Process 'proto://a''b'"],
            )
        },
    ),
    ("scripts dressed up as addresses are refused", || {
        let desk = desk();
        for bad in [
            "javascript:alert(1)",
            "  JaVaScRiPt:alert(document.cookie)",
            "vbscript:msgbox(1)",
            "data:text/html,<h1>x</h1>",
            r"shell:AppsFolder\javascript:alert(1)",
        ] {
            let done = desk.run("mios-windows", &["launch", bad]).done()?;
            assert_eq!(done.code, 64, "{bad}: {}", done.err);
            has(&done.err, &["refused unsafe URL scheme"])?;
            if !bad.starts_with("shell:") {
                let done = desk.run("mios-launch", &[bad]).done()?;
                assert_eq!(done.code, 64, "{bad}: {}", done.err);
                has(&done.err, &["refused unsafe URL scheme"])?;
            }
        }
        assert!(desk.launched().is_empty());
        Ok(())
    }),
    (
        "a launch Windows started but did not show is no success and no failure",
        || {
            for (reply, wanted) in [
                (
                    json!({"fired": true, "launched": false, "target": "x"}),
                    json!({"dispatched": true, "confirmed": false, "status": "dispatched_unconfirmed"}),
                ),
                // Shown without having been started contradicts itself.
                (
                    json!({"fired": false, "launched": true}),
                    json!({"dispatched": null, "confirmed": false, "status": "unknown"}),
                ),
            ] {
                let done = desk_with(reply, vec![seen(&[])])
                    .run("mios-windows", &["launch", "steam://rungameid/284160"])
                    .done()?;
                assert_eq!(done.code, 69, "{}", done.err);
                fields(&serde_json::from_str(&done.out)?, wanted)?;
            }
            Ok(())
        },
    ),
    (
        "an app is found by the start of its words, its role or a near miss",
        || {
            const SHIMS: &[App] = &[
                (
                    "mios-shim",
                    "mios-text-edit",
                    "AI-hint: robust text primitive",
                    "mios-text-edit",
                ),
                (
                    "mios-shim",
                    "mios-as-operator",
                    "AI-hint: operator privilege helper",
                    "mios-as-operator",
                ),
                (
                    "linux-flatpak",
                    "alpha-tool",
                    "Sample prose editing utility",
                    "good",
                ),
            ];
            const EDITOR: App = ("linux-rpm-gui", "installed-tool", "Text Editor", "good");
            const NAMED: &[App] = &[
                RETOOL,
                (
                    "windows-gui",
                    "Sample Alpha Insiders",
                    "Windows app",
                    "good",
                ),
                ("linux-rpm-gui", "sample-fm", "File Manager", "files"),
            ];
            const ALPHA: &str = "[aliases]\neditor = \"alpha\"\n";
            let second = NEITHER.to_owned() + "[aliases]\neditor = \"installed-tool\"\n";
            // Settings, inventory, a desktop entry with its category, the words asked for, the launch command found.
            for (more, apps, entry, words, found) in [
                ("", &[RETOOL][..], None, "tool", None),
                ("", &[RETOOL, TOOLKIT], None, "tool", Some("mios-gui good")),
                ("", SHIMS, None, "qedit", None),
                ("", SHIMS, None, "operatr", None),
                ("", SHIMS, None, "operat", None),
                ("", SHIMS, None, "proes", None),
                ("", SHIMS, None, "operator", Some("mios-as-operator")),
                ("", SHIMS, None, "alpa tool", Some("good")),
                // An alias counts only when its app is installed.
                (
                    &second,
                    &[RETOOL, EDITOR],
                    Some(("installed-tool", "TextEditor")),
                    "dark\u{2011}theme editor",
                    Some("good"),
                ),
                (NEITHER, &[RETOOL], None, "dark\u{2013}theme editor", None),
                (ALPHA, NAMED, None, "dark\u{2011}theme editor", Some("good")),
                (
                    ALPHA,
                    NAMED,
                    Some(("sample-fm", "System;FileManager")),
                    "files",
                    Some("files"),
                ),
            ] {
                let desk = desk();
                desk.settings(more);
                desk.apps(apps);
                if let Some((name, category)) = entry {
                    desk.entry("xdg-home", name, category);
                }
                let done = desk.run("mios-find", &[words]).done()?;
                let said = (done.code == 0).then_some(done.out.trim());
                assert_eq!(
                    (said, done.code),
                    (found, i32::from(found.is_none())),
                    "{words}: {}",
                    done.err
                );
                assert_eq!(
                    desk.take("asked").len(),
                    1,
                    "{words}: the inventory is read once"
                );
            }
            Ok(())
        },
    ),
    (
        "a search for an app answers in JSON whatever happens",
        || {
            let desk = desk();
            desk.apps(&[("linux-flatpak", "sample-alpha", "Alpha Tool", "good")]);
            for (name, broken, code, wanted, why) in [
                ("sample-alpha", false, 0, json!({"ok": true}), ""),
                (
                    "absent-target",
                    false,
                    1,
                    json!({"ok": false, "query": "absent-target", "error": "no_match"}),
                    "no match",
                ),
                (
                    "sample-alpha",
                    true,
                    3,
                    json!({"ok": false, "error": "no_match"}),
                    "returned no inventory",
                ),
            ] {
                if broken {
                    desk.stub("mios-apps", "echo 'inv fail' >&2; exit 1");
                }
                // The process number names the file it keeps its errors in.
                let script = repo().join("usr/libexec/mios/mios-find");
                let done = desk
                    .dressed(
                        run("sh")
                            .args(["-c", "echo $$ >&2; exec bash \"$@\"", "x"])
                            .args([script])
                            .args(["--json", name]),
                    )
                    .done()?;
                assert_eq!(done.code, code, "{}", done.err);
                let answer: Value = serde_json::from_str(&done.out)?;
                fields(&answer, wanted)?;
                fields(&answer, json!({"verb": "mios_find", "exit_code": code}))?;
                has(
                    answer["stderr_preview"].as_str().unwrap_or_default(),
                    &[why],
                )?;
                if code == 0 {
                    assert_eq!(answer["resolved"]["launch"], "good");
                }
                let pid = done.err.lines().next().unwrap();
                assert!(!PathBuf::from(format!("/tmp/.mios-find-err.{pid}")).exists());
            }
            Ok(())
        },
    ),
    (
        "the general launcher starts what it finds and nothing else",
        || {
            let desk = desk();
            desk.recorder("mios-gui", "gui", 0);
            // By description: the start of a word, never the middle.
            for (apps, code, started) in [
                (&[RETOOL][..], 1, vec![]),
                (&[RETOOL, TOOLKIT], 0, vec!["good"]),
            ] {
                desk.apps(apps);
                let done = desk.run("mios-launch", &["tool"]).done()?;
                assert_eq!(
                    (done.code, desk.take("gui")),
                    (code, started.into_iter().map(String::from).collect()),
                    "{}",
                    done.err
                );
            }
            // By role, through a desktop entry of the person or the system, when the alias is not installed.
            desk.apps(&[]);
            desk.settings(NEITHER);
            for (folder, name) in [
                ("xdg-home", "sample-editor"),
                ("xdg-dir", "sample-dir-editor"),
            ] {
                let entry = desk.entry(folder, name, "TextEditor");
                desk.run("mios-launch", &["dark\u{2011}theme editor"])
                    .ok()?;
                assert_eq!(desk.take("gui"), [name]);
                fs::remove_file(entry)?;
            }
            let done = desk
                .run("mios-launch", &["dark\u{2011}theme editor"])
                .done()?;
            assert_eq!((done.code, desk.take("gui").len()), (1, 0), "{}", done.err);
            Ok(())
        },
    ),
    (
        "a broken inventory does not stop the other ways to start an app",
        || {
            let desk = desk();
            desk.stub("mios-apps", "echo 'apps error' >&2; exit 1");
            fs::remove_file(desk.at("bin/mios-find"))?;
            desk.stub("sample-linux-cli", "echo LINUX_CLI_OK");
            write(
                &desk.at("windows-games.cache"),
                "Sample: Game-Title|proto://game/42\n",
            );
            assert_eq!(desk.run("mios-find", &["sample-linux-cli"]).done()?.code, 3);
            let done = desk
                .run("mios-windows", &["launch", "sample-linux-cli"])
                .done()?;
            assert_eq!(done.code, 1, "{}", done.err);
            has(&done.err, &["unknown app"])?;
            assert_eq!(
                desk.run("mios-launch", &["sample-linux-cli"]).ok()?.trim(),
                "LINUX_CLI_OK"
            );
            desk.run("mios-launch", &["Sample: Game\u{2011}Title"])
                .ok()?;
            assert_eq!(desk.launched()[0].0, "proto://game/42");
            assert_eq!(
                desk.run("mios-launch", &["completely-absent-target"])
                    .done()?
                    .code,
                1
            );
            Ok(())
        },
    ),
    (
        "an open window is only raised in the session that asked",
        || {
            let target = json!({"id": "other", "platform": "windows", "session_id": "other", "backend": "win32"});
            let window =
                json!({"hwnd": 10, "title": "Target Window", "_execution_target_id": "other"});
            let desk = desk_with(
                json!({}),
                vec![Some(
                    json!({"ok": true, "execution_target": target, "windows": [window]}),
                )],
            );
            desk.recorder("mios-windows", "windows", 0);
            let launcher = desk.on_windows("mios-launch");
            stand_in(
                &desk.at("usr/libexec/mios"),
                "mios-computer-use",
                "#!/bin/sh\nexit 64\n",
            );
            for (session, raised) in [("mine", false), ("other", true)] {
                let said = desk
                    .run_file(&launcher, &["Target Window"])
                    .env("MIOS_LAUNCH_NO_PREFLIGHT", "")
                    .env("MIOS_EXECUTION_SESSION", session)
                    .ok()?;
                assert_eq!(
                    said.contains(r#""already_running": true"#),
                    raised,
                    "{session}: {said}"
                );
                assert_eq!(
                    desk.take("windows").len(),
                    usize::from(!raised),
                    "{session}"
                );
            }
            Ok(())
        },
    ),
    (
        "the app starter says an app opened only when a window appears",
        || {
            // What /windows answers in turn (none: it drops the connection), how the program ends, the exit code, what is said.
            for (windows, ends, code, said) in [
                (
                    vec![seen(&[1]), seen(&[1, 2])],
                    3,
                    0,
                    "Opened sameexec (desktop)",
                ),
                (vec![None, seen(&[42])], 3, 0, "Opened sameexec (desktop)"),
                (vec![seen(&[10])], 3, 3, "window NOT confirmed"),
                (vec![None], 3, 3, "window NOT confirmed"),
                (vec![None], 0, 3, "window NOT confirmed"),
                (vec![seen(&[1])], 17, 17, "launch call failed"),
            ] {
                let desk = desk_with(json!({}), windows);
                // Named like its own program, so that a search for the process would find the starter itself.
                let entry = desk.at("xdg-dir/applications/sameexec.desktop");
                write(&entry, "[Desktop Entry]\nName=SameExec\nExec=sameexec %u\n");
                desk.recorder("mios-browser", "browser", ends);
                let done = desk
                    .run_homeless("mios-gui", &["sameexec"])
                    .env("MIOS_LAUNCH_CONFIRM_SECS", "2")
                    .done()?;
                assert_eq!(done.code, code, "{said}: {}", done.err);
                has(&done.err, &[said])?;
                lacks(&done.err, &["process IS alive", "unbound variable"])?;
                assert_eq!(
                    desk.take("browser"),
                    [format!("--desktop-file {} --", entry.display())]
                );
                if said.contains("NOT") {
                    has(&done.err, &["process not detected"])?;
                }
            }
            // The failure of an app's own start script is passed on too.
            let desk = desk();
            stand_in(&desk.at("shims"), "sample-shim", "#!/bin/sh\n# MiOS shim for the sample\n# flatpak-launch org.example.Sample\nexit 17\n");
            let source = text("usr/libexec/mios/mios-gui")
                .replace("/usr/local/bin", &desk.at("shims").display().to_string());
            let done = desk
                .run_file(&stand_in(desk.dir.path(), "gui", &source), &["sample-shim"])
                .done()?;
            assert_eq!(done.code, 17, "{}", done.err);
            has(&done.err, &["launch call failed"])?;
            lacks(&done.err, &["unbound variable"])
        },
    ),
    ("both starters work for an account without a home", || {
        let desk = desk_with(json!({}), vec![seen(&[10]), seen(&[10, 20])]);
        desk.settings(NEITHER);
        desk.recorder("mios-browser", "browser", 3);
        let entry = desk.entry("xdg-dir", "sample-dir-editor", "TextEditor");
        let words = ["dark\u{2011}theme editor"];
        let done = desk
            .run_homeless("mios-launch", &words)
            .env("MIOS_LAUNCH_CONFIRM_SECS", "2")
            .done()?;
        assert_eq!(done.code, 0, "{}", done.err);
        has(&done.err, &["Opened sample-dir-editor (desktop)"])?;
        lacks(&done.err, &["unbound variable"])?;
        assert_eq!(
            desk.take("browser"),
            [format!("--desktop-file {} --", entry.display())]
        );
        fs::remove_file(entry)?;
        for (run, why) in [
            (
                desk.run_homeless("mios-launch", &words),
                "no resolution for",
            ),
            (
                desk.run_homeless("mios-gui", &["sample-dir-editor"])
                    .env("XDG_DATA_DIRS", ":"),
                "no shim, flatpak, or host GUI matching 'sample-dir-editor'",
            ),
        ] {
            let done = run.done()?;
            assert_eq!(done.code, 1, "{}", done.err);
            has(&done.err, &[why])?;
            lacks(&done.err, &["unbound variable"])?;
        }
        assert!(desk.take("browser").is_empty());
        Ok(())
    }),
    (
        "the app starter's help survives any number of installed apps",
        || {
            let desk = desk();
            // More than a pipe holds, so the list is cut off while it is still being written.
            let many = "i=1; while [ $i -le 1200 ]; do printf 'Sample Application Entry Number %04d\\torg.example.SampleApp%04d\\n' $i $i; i=$((i + 1)); done";
            for (list, args, shown) in [
                (many, &["--help"][..], 40),
                (many, &[], 40),
                ("exit 1", &["--help"], 0),
            ] {
                desk.stub("flatpak", list);
                let help = desk.run("mios-gui", args).ok()?;
                has(&help, &["usage: mios-gui"])?;
                assert_eq!(
                    help.lines()
                        .filter(|line| line.starts_with("  flatpak: "))
                        .count(),
                    shown
                );
            }
            Ok(())
        },
    ),
    (
        "the inventory lists services without asking Windows, and Windows apps as launch commands",
        || {
            let desk = desk();
            for name in ["mios-windows", "win-scan", "windows-pwsh"] {
                desk.recorder(name, "called", 1);
            }
            let apps = desk.on_windows("mios-apps");
            let port = setting(&["ports", "searxng"]).to_string();
            let list =
                |category: &str, pwsh: &str| -> Result<Vec<Value>, Box<dyn std::error::Error>> {
                    let run = desk.run_file(&apps, &["--json", "--category", category]);
                    let run = run
                        .env("MIOS_WIN_SCAN", desk.at("bin/win-scan"))
                        .env("MIOS_PORTS_SEARXNG", &port);
                    let done = run
                        .env("MIOS_WINDOWS_PWSH", desk.at(pwsh))
                        .env("WINDOWS_POWERSHELL", desk.at("bin/windows-pwsh"))
                        .done()?;
                    assert_eq!(done.code, 0, "{}", done.err);
                    lacks(&done.err, &["MIOS_URLS_SEARXNG is unresolved"])?;
                    done.out
                        .lines()
                        .map(|line| Ok(serde_json::from_str(line)?))
                        .collect()
                };
            let rows = list("service-url", "none")?;
            assert!(rows.len() >= 5 && rows.iter().all(|row| row["category"] == "service-url"));
            assert!(rows
                .iter()
                .any(|row| row["name"] == "searxng"
                    && row["launch"].as_str().unwrap().contains(&port)));
            assert!(desk.take("called").is_empty(), "Windows was asked");

            let entries = [
                ("Proto App", "proto://launch/42", ""),
                ("Scheme App", "scheme:action", ""),
                ("Scheme Plus App", "scheme+v2:open", ""),
                ("Drive App", r"C:\Tools\demo.exe", ""),
                ("Prefixed App", r"shell:AppsFolder\Vendor.One_abc!App", ""),
                ("Colon Title App", "App: Subtitle", r"shell:AppsFolder\"),
                ("Store App", "Vendor.Store_abc123!App", r"shell:AppsFolder\"),
            ];
            write(
                &desk.at("windows-apps.cache"),
                &entries
                    .map(|(name, id, _)| format!("{name}|{id}\n"))
                    .concat(),
            );
            let rows = list("windows-app", "none")?;
            for (name, id, prefix) in entries {
                let row = rows
                    .iter()
                    .find(|row| row["description"] == format!("{name} ({id})"));
                let launch = format!("mios-windows launch \"{prefix}{id}\"");
                assert_eq!(row.ok_or(name)?["launch"], launch);
            }
            // MiOS's own setting for PowerShell wins over the general one.
            desk.take("called");
            stand_in(
                desk.dir.path(),
                "pwsh",
                "#!/bin/sh\necho 'Demo Start Menu App'\n",
            );
            let rows = list("windows-gui", "pwsh")?;
            assert!(rows.iter().any(|row| row["name"] == "Demo Start Menu App"));
            lacks(
                &fs::read_to_string(desk.at("called")).unwrap_or_default(),
                &["NonInteractive"],
            )
        },
    ),
    (
        "the package manager gets its arguments as data, not as a command line",
        || {
            if PathBuf::from("/mnt/c/Users").exists() || installed("winget.exe") {
                return skip("this machine has the real package manager");
            }
            let desk = desk();
            desk.stub(
                "mios-windows",
                &format!("printf '%s\\n' \"$@\" > '{}'", desk.at("windows").display()),
            );
            let query = r#"package & echo unrequested 'quote' and "double" $env:SECRET %PATH%"#;
            desk.run("mios-winget", &["search", query]).done()?;
            let sent = desk.take("windows");
            assert_eq!(sent.len(), 2, "{sent:?}");
            assert_eq!(sent[0], "ps");
            has(&sent[1], &["& winget.exe @miosArgs; exit $LASTEXITCODE"])?;
            lacks(&sent[1], &["echo unrequested"])?;
            let data = sent[1]
                .split("FromBase64String('")
                .nth(1)
                .unwrap()
                .split('\'')
                .next()
                .unwrap();
            let args: Vec<String> =
                serde_json::from_str(&run("base64").args(["-d"]).input(data).ok()?)?;
            assert_eq!(args[..2], ["search", query]);
            Ok(())
        },
    ),
    ("the scripts no case here runs whole still parse", || {
        for script in ["mios-doctor", "mios-open-url"] {
            let script = format!("usr/libexec/mios/{script}");
            run("bash").args(["-n", &script]).ok()?;
        }
        Ok(())
    }),
];

#[test]
fn launching() {
    table(CASES);
}
