// AI-hint: Tests of files kept equal with the installer repository and rendered from templates, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
};
use tempfile::{tempdir, TempDir};

const SSOT: &str = "usr/share/mios/mios.toml";
const TEMPLATES: &str = "usr/share/mios/templates";

/// Fails unless the program ended with `code` and said every text.
fn ends(done: Done, code: i32, says: &[&str]) -> Check {
    let all = done.out + &done.err;
    if done.code != code {
        return Err(format!("exit {} instead of {code}: {all}", done.code).into());
    }
    has(&all, says).map_err(|e| format!("{e}\n{all}").into())
}
/// Replaces `from`, which must be there, in a file.
fn edit(file: &Path, from: &str, to: &str) {
    let old = fs::read_to_string(file).unwrap();
    assert!(old.contains(from), "{} lacks {from}", file.display());
    fs::write(file, old.replace(from, to)).unwrap();
}
fn words<const N: usize>(line: &str) -> [&str; N] {
    let words: Vec<&str> = line.split_whitespace().collect();
    words.try_into().unwrap()
}
fn json_of(file: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap()
}
fn put(file: &Path, value: &Value) {
    write(file, &format!("{value:#}\n"));
}

// ---- the installer repository ----

const MIRROR: &str = r#"[bootstrap.sync]
mirror_files = ["shared.txt"]
not_mirrored = ["mios.toml"]
mirror_toml_tables = ["ports"]
mirror_toml_keys = ["theme.padding"]
[ports]
alpha = 9
beta = 2
[theme]
padding = "0"
"#;
/// This repository in `main` and an installer checkout in `boot`, both with a git index.
fn mirror(boot_toml: &str) -> TempDir {
    let dir = tempdir().unwrap();
    write(&dir.path().join("main").join(SSOT), MIRROR);
    write(&dir.path().join("main/shared.txt"), "authority\n");
    write(&dir.path().join("boot/shared.txt"), "authority\n");
    write(&dir.path().join("boot/mios.toml"), boot_toml);
    for repo in ["main", "boot"] {
        let git = run("sh").args(["-c", "git init -q && git add -A"]);
        git.dir(&dir.path().join(repo)).ok().unwrap();
    }
    dir
}
fn bootstrap_sync(dir: &Path, boot: &str, flags: &[&str]) -> Run {
    native("mios-gen")
        .args(["bootstrap-sync", "--root"])
        .args([dir.join("main")])
        .args(["--bootstrap"])
        .args([dir.join(boot)])
        .args(flags)
}
fn installer_drift() -> Check {
    let dir = mirror("[ports]\nalpha = 1\nbeta = 2\nstale = 1\n[theme]\npadding = \"8\"\n");
    let sync = |boot, flags: &[&str]| bootstrap_sync(dir.path(), boot, flags);
    let said = sync("boot", &["--check"]).refused("drifted")?;
    for key in ["ports.alpha", "ports.stale", "theme.padding"] {
        has(&said, &[&format!("mios.toml: {key}")])?;
    }
    lacks(&said, &["ports.beta"])?;
    sync("boot", &["--check", "--apply"]).refused("cannot be used with")?;
    sync("boot", &["--check"]).refused("mios.toml: ports.alpha")?;
    sync("absent", &["--check"]).refused("Law 15 NOT checked")?;
    sync("boot", &["--apply"]).ok()?;
    sync("boot", &["--check"]).ok()?;
    Ok(())
}

fn installer_settings() -> Check {
    let names = |key| -> Vec<&str> {
        let list = setting(&["bootstrap", "sync", key]).as_array().unwrap();
        list.iter().map(|v| v.as_str().unwrap()).collect()
    };
    let files = names("mirror_files");
    assert!(!files.is_empty() && !files.contains(&"installation/mios-mon.py"));
    assert!(repo().join("usr/libexec/mios/mios-mon.py").is_file());
    let mut keys = names("mirror_toml_keys");
    keys.sort_unstable();
    // The installer offers the [identity] defaults before MiOS is on the machine.
    assert_eq!(
        keys.join(" "),
        "bootstrap.dev_vm.minimum_cpus bootstrap.windows_install_mode identity.default_password \
         identity.fullname identity.hostname identity.username network.bind_all network.loopback \
         network.win_tailscale_ip theme.padding theme.scrollbar_state"
    );
    Ok(())
}

fn installer_copy() -> Check {
    let dir = tempdir()?;
    let copy = dir.path().join("mios.toml");
    write(&copy, text(SSOT));
    let check = |boot: &Path| {
        let sync = miosd("mios-sync-toml").args(["--check"]);
        sync.env("MIOS_BOOTSTRAP_ROOT", boot)
    };
    has(&check(dir.path()).ok()?, &["up-to-date"])?;
    edit(&copy, "\n[ports]\n", "\n[ports]\nplanted = 1\n");
    check(dir.path()).refused("[ports]")?;
    let real = std::env::var_os("MIOS_BOOTSTRAP_ROOT")
        .map_or_else(|| repo().join("../mios-bootstrap"), Into::into);
    if !real.join("mios.toml").is_file() {
        return skip("no mios-bootstrap checkout: set MIOS_BOOTSTRAP_ROOT");
    }
    has(&check(&real).ok()?, &["up-to-date"])
}

fn organisation() -> Check {
    let old = Regex::new(r"(?:github\.com|githubusercontent\.com|repos)/mios-dev(?:[^\w-]|$)")?;
    for (url, found) in [
        ("x https://github.com/mios-dev/MiOS y", true),
        ("https://raw.githubusercontent.com/mios-dev/x", true),
        ("https://github.com/mios-developer/MiOS", false),
        ("ghcr.io/mios-dev/mios-micro:latest", false),
    ] {
        assert_eq!(old.is_match(url), found, "{url}");
    }
    for key in [
        ["bootstrap", "mios_repo"],
        ["bootstrap", "bootstrap_repo"],
        ["urls", "repo"],
    ] {
        has(
            setting(&key).as_str().unwrap(),
            &["https://github.com/mios-developer/"],
        )?;
    }
    let left: Vec<&str> = text(SSOT)
        .lines()
        .filter(|line| old.is_match(line))
        .collect();
    assert!(left.is_empty(), "old names left:\n{}", left.join("\n"));
    Ok(())
}

// ---- the editor and devcontainer files made from [dotfiles] ----

const DOTFILES: &str = r#"[dotfiles.vscode]
desktop_only_keys = ["window.customTitleBarVisibility", "window.titleBarStyle"]
user_only_keys = []
unregistered_keys = ["vscode_custom_css.policy"]
client_portable_surfaces = [".devcontainer/devcontainer.json", "x.code-workspace"]
bootstrap_client_portable_surfaces = [".devcontainer/devcontainer.json"]
[dotfiles.devcontainer]
forward_port_keys = ["web", "api"]
container_env_keys = ["MIOS_AI_ENDPOINT"]
host_requirements = { cpus = 8, memory = "32gb", storage = "64gb" }
[ports]
stack_id = 0
web = 9100
api = 9200
[ai]
endpoint = "http://localhost:${MIOS_PORTS_API}/v1"
[theme.edge]
code_server_density = "compact"
code_server_modern_ui = true
[workspace]
root = "/workspaces"
primary = "MiOS"
devcontainer = ".devcontainer/devcontainer.json"
repos = [{ name = "MiOS", url = "https://example.invalid/MiOS.git" }]
[identity]
username = "fx-user"
"#;
const DEV: &str = "MiOS/.devcontainer/devcontainer.json";
const BOOT_DEV: &str = "mios-bootstrap/.devcontainer/devcontainer.json";
const WORKSPACE: &str = "MiOS/x.code-workspace";
const PROFILE: &str = "MiOS/.dotfiles/vscode/settings.json";
const SURFACES: &[&str] = &["--client-surfaces"];

struct Dotfiles(TempDir);
impl Dotfiles {
    /// A checkout and an installer checkout whose surfaces still carry the whole profile.
    fn stale() -> Self {
        let it = Self(tempdir().unwrap());
        write(&it.at("MiOS").join(SSOT), DOTFILES);
        let mut settings = json!({
            "workbench.colorTheme": "MiOS-Dev", "window.titleBarStyle": "custom",
            "window.customTitleBarVisibility": "never", "editor.fontSize": 15,
            "window.density.layout": "compact", "workbench.experimental.modernUI": true,
        });
        put(&it.at(PROFILE), &settings);
        put(
            &it.at("MiOS/.dotfiles/code-server/settings.json"),
            &settings,
        );
        write(
            &it.at("MiOS/usr/share/mios/keybindings/vscode-settings.json"),
            "{}\n",
        );
        settings["vscode_custom_css.policy"] = true.into();
        settings["zenMode.showTabs"] = "none".into();
        put(
            &it.at(WORKSPACE),
            &json!({"folders": [], "settings": settings}),
        );
        let dev = json!({
            "build": {"dockerfile": "Containerfile", "args": {"KEEP_ME": "preserved"}},
            "containerEnv": {"MIOS_AI_ENDPOINT": "http://127.0.0.1:8080/v1", "MIOS_AI_ROLE": "builder"},
            "customizations": {"vscode": {"settings": settings}}, "forwardPorts": [8080, 11450],
        });
        put(&it.at(DEV), &dev);
        put(&it.at(BOOT_DEV), &dev);
        it
    }
    fn synced() -> Self {
        let it = Self::stale();
        it.sync(&[]).ok().unwrap();
        it
    }
    fn at(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }
    fn env(&self, run: Run) -> Run {
        run.env("MIOS_ROOT", self.at("MiOS"))
            .env("MIOS_BOOTSTRAP_ROOT", self.at("mios-bootstrap"))
    }
    fn sync(&self, flags: &[&str]) -> Run {
        self.env(native("mios-gen").args(["sync-dotfiles"]).args(flags))
    }
    fn check(&self, code: i32, says: &[&str]) -> Check {
        ends(
            self.sync(&["--check", "--client-surfaces"]).done()?,
            code,
            says,
        )
    }
    fn change(&self, file: &str, how: impl FnOnce(&mut Value)) {
        let mut value = json_of(&self.at(file));
        how(&mut value);
        put(&self.at(file), &value);
    }
}

fn dotfiles_stale() -> Check {
    let it = Dotfiles::stale();
    it.check(
        1,
        &[
            "DRIFT MiOS/.devcontainer/devcontainer.json: desktop-only key window.customTitleBarVisibility",
            "unregistered key vscode_custom_css.policy",
            "DRIFT MiOS/.devcontainer/devcontainer.json: forwardPorts [8080, 11450] differs from the [dotfiles.devcontainer].forward_port_keys projection [9100, 9200]",
            "DRIFT mios-bootstrap/.devcontainer/devcontainer.json: containerEnv.MIOS_AI_ENDPOINT 'http://127.0.0.1:8080/v1' differs from the resolved SSOT value 'http://localhost:9200/v1'",
            "DRIFT MiOS/.devcontainer/devcontainer.json: build.args.MIOS_IDENTITY_USERNAME None differs from the [identity].username projection 'fx-user'",
            "DRIFT mios-bootstrap/.devcontainer/devcontainer.json: hostRequirements None differs",
        ],
    )?;
    it.sync(&[]).ok()?;
    for file in [DEV, BOOT_DEV, WORKSPACE] {
        let doc = json_of(&it.at(file));
        let settings = doc.pointer("/customizations/vscode/settings");
        assert_eq!(
            settings.unwrap_or(&doc["settings"]),
            &json!({"workbench.colorTheme": "MiOS-Dev", "editor.fontSize": 15, "zenMode.showTabs": "none",
                "window.density.layout": "compact", "workbench.experimental.modernUI": true}),
            "{file}"
        );
        let owned = [
            "forwardPorts",
            "containerEnv",
            "hostRequirements",
            "remoteUser",
        ]
        .map(|k| &doc[k]);
        if file == WORKSPACE {
            assert_eq!(owned, [&Value::Null; 4]);
            continue;
        }
        let args = json!({"KEEP_ME": "preserved", "MIOS_IDENTITY_USERNAME": "fx-user"});
        assert_eq!(doc["build"]["args"], args, "{file}");
        let env =
            json!({"MIOS_AI_ENDPOINT": "http://localhost:9200/v1", "MIOS_AI_ROLE": "builder"});
        let host = json!({"cpus": 8, "memory": "32gb", "storage": "64gb"});
        assert_eq!(
            owned,
            [&json!([9100, 9200]), &env, &host, &Value::Null],
            "{file}"
        );
    }
    let desktop = json_of(&it.at("MiOS/etc/skel/.config/Code/User/settings.json"));
    assert_eq!(desktop["window.customTitleBarVisibility"], "never");
    it.sync(&["--check"]).ok()?;
    it.check(0, &[])
}

fn dotfiles_settings() -> Check {
    let it = Dotfiles::synced();
    let ssot = it.at("MiOS").join(SSOT);
    let edge = "code_server_density = \"compact\"\ncode_server_modern_ui = true\n";
    // Setting text, its replacement, the exit code, what the check says.
    let changes = r#"
"window.customTitleBarVisibility",| |1|SSOT key window.customTitleBarVisibility is missing from the surface
["web", "api"]|["api", "web"]|1|projection [9200, 9100]
stack_id = 0|stack_id = 1|1|projection [19100, 19200]
stack_id = 0|stack_id = 1|1|resolved SSOT value 'http://localhost:19200/v1'
"compact"|"spacious"|1|DRIFT .dotfiles/vscode/settings.json: window.density.layout is 'compact', mios.toml [theme.edge].code_server_density renders 'spacious'
"api"]|"nope"]|3|names 'nope', which is not an integer [ports] key
forward_port_keys =|other =|3|forward_port_keys
MIOS_AI_ENDPOINT|MIOS_NOPE|3|names 'MIOS_NOPE', which the resolver does not emit
container_env_keys =|other =|3|container_env_keys
host_requirements =|other =|3|host_requirements
"32gb"|"32"|3|host_requirements
cpus = 8|cpus = 0|3|host_requirements
username =|other =|3|[identity].username
fx-user|Not A User|3|[identity].username
code_server_density =|other =|3|[theme.edge] lacks code_server_density
["window.customTitleBarVisibility", "window.titleBarStyle"]|[]|3|desktop_only_keys is empty or absent
[dotfiles.vscode]|[meta]|3|is empty or absent"#;
    for line in changes.trim().lines() {
        let [from, to, code, says] = line.split('|').collect::<Vec<_>>()[..] else {
            panic!("{line}");
        };
        edit(&ssot, from, to);
        it.check(code.parse()?, &[says])
            .map_err(|e| format!("{line}: {e}"))?;
        write(&ssot, DOTFILES);
    }
    it.check(0, &[])?;

    edit(
        &ssot,
        edge,
        "code_server_density = \"spacious\"\ncode_server_modern_ui = false\n",
    );
    edit(&ssot, "fx-user", "another-user");
    it.sync(&[]).ok()?;
    for file in [
        PROFILE,
        "MiOS/.dotfiles/code-server/settings.json",
        "MiOS/etc/skel/.local/share/code-server/User/settings.json",
    ] {
        let doc = json_of(&it.at(file));
        let edge =
            ["window.density.layout", "workbench.experimental.modernUI"].map(|key| &doc[key]);
        assert_eq!(edge, [&json!("spacious"), &json!(false)], "{file}");
    }
    for file in [DEV, BOOT_DEV] {
        let doc = json_of(&it.at(file));
        assert_eq!(
            doc["build"]["args"]["MIOS_IDENTITY_USERNAME"],
            "another-user"
        );
        assert_eq!(
            doc["customizations"]["vscode"]["settings"]["window.density.layout"],
            "spacious"
        );
        assert!(doc.get("remoteUser").is_none());
    }
    it.sync(&["--check"]).ok()?;
    Ok(())
}

fn dotfiles_edited() -> Check {
    let it = Dotfiles::synced();
    let clean = json_of(&it.at(DEV));
    for (at, key, value, says) in [
        ("/customizations/vscode/settings", "window.customTitleBarVisibility", "never", "DRIFT MiOS/.devcontainer/devcontainer.json: desktop-only key window.customTitleBarVisibility"),
        ("/build/args", "MIOS_IDENTITY_USERNAME", "stale-user", "build.args.MIOS_IDENTITY_USERNAME 'stale-user' differs"),
        ("/hostRequirements", "storage", "32gb", "'storage': '32gb'} differs"),
        ("", "remoteUser", "mios-dev", "remoteUser 'mios-dev' must not be set"),
        // Even the right name: a literal outranks the image's own USER.
        ("", "remoteUser", "fx-user", "remoteUser 'fx-user' must not be set"),
    ] {
        it.change(DEV, |doc| doc.pointer_mut(at).unwrap()[key] = value.into());
        it.check(1, &[says])?;
        ends(it.sync(&["--check"]).done()?, 1, &[says])?;
        it.sync(SURFACES).ok()?;
        assert_eq!(json_of(&it.at(DEV)), clean, "{key} was not repaired");
    }
    it.check(0, &[])
}

/// Every devcontainer runs the image a setting names; without that setting, its image is the file's own.
fn dotfiles_image() -> Check {
    const SPACE: &str = "MiOS/.devcontainer/codespaces/devcontainer.json";
    const REF: &str = "registry.example/mios:core";
    const OTHER: &str = "registry.example/other@sha256:00";
    let key = "image_key = \"image.core_ref\"\n";
    let list = "image_surfaces = [\".devcontainer/codespaces/devcontainer.json\"]\n";
    let named = |lines: &str, space: Value| {
        let it = Dotfiles::stale();
        let table = "[dotfiles.devcontainer]\n";
        let image = format!("[image]\ncore_ref = \"{REF}\"\n{table}{lines}");
        edit(&it.at("MiOS").join(SSOT), table, &image);
        put(&it.at(SPACE), &space);
        it
    };
    let space = || json!({"name": "fx", "image": OTHER, "KEEP_ME": "preserved"});
    let image_ref = |it: &Dotfiles, file: &str| {
        json_of(&it.at(file))["build"]["args"]["MIOS_IMAGE_REF"].clone()
    };

    let it = named(&format!("{key}{list}"), space());
    it.check(
        1,
        &[
            &format!("build.args.MIOS_IMAGE_REF None differs from the [dotfiles.devcontainer].image_key projection '{REF}'"),
            &format!("DRIFT {SPACE}: image '{OTHER}' differs"),
        ],
    )?;
    it.sync(SURFACES).ok()?;
    for file in [DEV, BOOT_DEV] {
        assert_eq!(image_ref(&it, file), REF, "{file}");
    }
    let wanted = json!({"name": "fx", "image": REF, "KEEP_ME": "preserved"});
    assert_eq!(json_of(&it.at(SPACE)), wanted);

    let absent = key.replace("core_ref", "absent");
    let builds = json!({"build": {"dockerfile": "Containerfile"}});
    for (lines, space, says) in [
        (
            absent + list,
            space(),
            "image_key 'image.absent' does not name a non-empty string key",
        ),
        (list.into(), space(), "image_surfaces needs image_key"),
        (
            format!("{key}{list}"),
            builds,
            "has a build object: an image surface runs the image unchanged",
        ),
    ] {
        named(&lines, space).check(3, &[says])?;
    }

    let it = named("", space());
    it.sync(SURFACES).ok()?;
    assert_eq!(image_ref(&it, DEV), Value::Null);
    assert_eq!(json_of(&it.at(SPACE)), space());
    Ok(())
}

fn dotfiles_sources() -> Check {
    let it = Dotfiles::synced();
    let css = "code-server/code-server-terminal.css";
    let stale = it.at("MiOS/.dotfiles").join(css);
    write(&stale, "/* css */\n");
    let says = format!("DRIFT .dotfiles/{css}: stale copy of the rendered stylesheet");
    ends(it.sync(&["--check"]).done()?, 1, &[&says])?;
    it.sync(&[]).ok()?;
    assert!(!stale.exists() && !it.at("MiOS/usr/share/mios/dotfiles").join(css).exists());

    it.change(PROFILE, |doc| doc["vscode_custom_css.policy"] = true.into());
    let says = "DRIFT .dotfiles/vscode/settings.json: unregistered key vscode_custom_css.policy";
    it.check(1, &[says])?;
    ends(it.sync(&[]).done()?, 1, &[says])
}

fn dotfiles_modes() -> Check {
    let it = Dotfiles::stale();
    let mode = |file| fs::metadata(it.at(file)).unwrap().permissions().mode() & 0o777;
    fs::set_permissions(it.at(DEV), fs::Permissions::from_mode(0o755))?;
    for (umask, bits) in [("022", 0o644), ("027", 0o640)] {
        fs::remove_file(it.at(WORKSPACE))?;
        let script =
            "umask $0; exec bash tools/lib/native.sh mios-gen sync-dotfiles --client-surfaces";
        it.env(run("sh").args(["-c", script, umask])).ok()?;
        assert_eq!(mode(WORKSPACE), bits, "umask {umask}");
    }
    assert_eq!(mode(DEV), 0o755, "a rewrite changed the mode");
    let left = fs::read_dir(it.at("MiOS/.devcontainer"))?.count();
    assert_eq!(left, 1, "a temporary file is left");
    Ok(())
}

fn dotfiles_workspace() -> Check {
    let it = Dotfiles::stale();
    let file = it.at(WORKSPACE);
    fs::remove_file(&file)?;
    it.check(1, &["MiOS/x.code-workspace: client-portable surface"])?;
    assert!(!file.exists(), "a check wrote the file");
    it.sync(SURFACES).ok()?;
    let folders = json!([{"name": "MiOS", "path": "."}]);
    let doc = json_of(&file);
    assert_eq!(
        (&doc["folders"], &doc["settings"]["editor.fontSize"]),
        (&folders, &json!(15))
    );
    assert!(doc["settings"].get("window.titleBarStyle").is_none());
    it.check(0, &[])?;
    let before = fs::read(&file)?;
    it.sync(SURFACES).ok()?;
    assert!(fs::read(&file)? == before, "a second run changed the file");

    let tasks = json!({"version": "2.0.0", "tasks": []});
    it.change(WORKSPACE, |doc| {
        doc["settings"]["editor.wordWrap"] = "on".into();
        doc["tasks"] = tasks.clone();
        doc["folders"] = json!([]);
    });
    it.sync(SURFACES).ok()?;
    let doc = json_of(&file);
    let kept = [
        &doc["settings"]["editor.wordWrap"],
        &doc["tasks"],
        &doc["folders"],
    ];
    assert_eq!(kept, [&json!("on"), &tasks, &folders]);

    fs::remove_file(it.at(DEV))?;
    it.check(1, &[DEV])?;
    it.sync(SURFACES).done()?;
    assert!(!it.at(DEV).exists(), "a devcontainer.json was made up");
    Ok(())
}

// ---- new files from templates ----

/// Runs a scaffolder below `dir`; the path it says it wrote, relative to `dir`.
fn scaffolded(run: Run, dir: &Path) -> Result<String, Box<dyn Error>> {
    let out = run.dir(dir).env("MIOS_DRIFT_CHECK_ROOT", dir).ok()?;
    let line = Regex::new(r"(?m)^Scaffolded new \S+ at: (.+)$")?;
    let file = PathBuf::from(&line.captures(&out).ok_or(out.clone())?[1]);
    assert!(file.is_file(), "said but not written: {}", file.display());
    let file = file.canonicalize()?;
    Ok(file
        .strip_prefix(dir.canonicalize()?)?
        .display()
        .to_string())
}
/// `mios-new` with the settings and templates of `tree`.
fn mios_new(tree: &Path, args: &[&str]) -> Run {
    run("bash")
        .args([repo().join("tools/lib/miosd.sh")])
        .args(["mios-new"])
        .args(args)
        .env("MIOS_TOML", tree.join(SSOT))
        .env("MIOS_TOML_ROOT", tree)
        .env("MIOS_TEMPLATES_DIR", tree.join(TEMPLATES))
}

fn templates_all() -> Check {
    let open = Regex::new(r"\{\{([A-Za-z_][A-Za-z0-9_]*)\}\}")?;
    let declared = setting(&["templates", "placeholders"]).as_table().unwrap();
    let templates = files(&format!("^{TEMPLATES}/"));
    assert!(!templates.is_empty());
    for file in templates.iter().filter(|file| !file.ends_with(".list")) {
        for token in open.captures_iter(text(file)) {
            assert!(
                declared.contains_key(&token[1]),
                "{file}: {} is not declared",
                &token[0]
            );
        }
    }
    let types = mios_new(repo(), &["--list"]).ok()?;
    let types: Vec<&str> = types.split_whitespace().collect();
    assert!(types.contains(&"rust-crate") && !types.contains(&"placeholders"));
    let bad: Vec<String> = thread::scope(|scope| {
        let made = types.iter().map(|kind| {
            let open = &open;
            scope.spawn(move || {
                let dir = tempdir().unwrap();
                let new = mios_new(repo(), &[kind, "probe-x"]);
                let made = new.env("MIOS_DRIFT_CHECK_ROOT", dir.path()).ok();
                let grep = run("grep")
                    .args(["-rE", open.as_str()])
                    .args([dir.path()])
                    .done()
                    .unwrap();
                match made {
                    Ok(_) if grep.code == 1 => None,
                    Ok(_) => Some(format!("{kind} leaves {}", grep.out)),
                    Err(e) => Some(format!("{kind}: {e}")),
                }
            })
        });
        let made: Vec<_> = made.collect();
        made.into_iter().filter_map(|t| t.join().unwrap()).collect()
    });
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    Ok(())
}

fn templates_names() -> Check {
    let dir = tempdir()?;
    let new = |kind, name| scaffolded(mios_new(repo(), &[kind, name]), dir.path());
    let adrs = files(r"^usr/share/doc/mios/adr/[^/]+$");
    for adr in &adrs {
        write(&dir.path().join(adr), "");
    }
    let next = new("adr", "some-new-decision")?;
    let head = next.strip_suffix("some-new-decision.md").unwrap();
    assert!(Regex::new(r"/adr/\d{4}-$")?.is_match(head), "{next}");
    assert!(
        !adrs.is_empty() && !adrs.iter().any(|adr| adr.starts_with(head)),
        "{next} is taken"
    );
    // A step's number is its place in the build, so it gets no next free one.
    for line in "adr 0099-explicit usr/share/doc/mios/adr/0099-explicit.md
        automation-step myfeature automation/99-myfeature.sh
        automation-step 45-myfeature automation/45-myfeature.sh
        python-tool widget usr/libexec/mios/mios-widget.py"
        .lines()
    {
        let [kind, name, want] = words(line);
        assert_eq!(new(kind, name)?, want);
    }
    Ok(())
}

// Whether a prefix counts on is the flag's decision; "0012-" and "99-" mean nothing.
const NEW_SSOT: &str = r#"[templates.placeholders]
[templates.adr]
dest_dir = "adr"
name_prefix = "0012-"
name_ordinal_next = true
name_suffix = ".md"
[templates.automation-step]
dest_dir = "steps"
name_prefix = "99-"
name_ordinal_next = true
name_suffix = ".sh"
[templates.yaml]
dest_dir = "fixed"
name_prefix = "0012-"
name_suffix = ".yaml"
[templates.bash]
dest_dir = "fixed"
name_prefix = "070-"
[templates.python-tool]
dest_dir = "bin"
name_prefix = "tool-"
"#;
fn templates_both() -> Check {
    let native = repo().join("tools/lib/native.sh");
    for both in [true, false] {
        let dir = tempdir()?;
        write(&dir.path().join(SSOT), NEW_SSOT);
        for taken in words::<4>("adr/0001-a.md adr/0003-c.md steps/01-a.sh steps/03-c.sh") {
            write(&dir.path().join(taken), "");
        }
        for line in "adr x adr/0002-x.md
            adr 0040-x adr/0040-x.md
            automation-step x steps/02-x.sh
            yaml x fixed/0012-x.yaml
            bash x fixed/070-x
            python-tool x bin/tool-x
            python-tool tool-y bin/tool-y"
            .lines()
        {
            let [kind, name, want] = words(line);
            write(&dir.path().join(TEMPLATES).join(kind), "{{name}}\n");
            let new = if both {
                mios_new(dir.path(), &[kind, name])
            } else {
                run("bash")
                    .args([&native])
                    .args(["miosd", "scaffold", kind, name])
            };
            assert_eq!(scaffolded(new, dir.path())?, want, "mios-new: {both}");
        }
    }
    Ok(())
}

fn templates_checkout() -> Check {
    // The launcher's own choice of miosd, printed instead of started.
    let which = "exec() { echo \"$1\"; exit; }; . tools/lib/native.sh miosd";
    let program = run("bash").args(["-c", which]).ok()?;
    let dir = tempdir()?;
    let at = |path: &str| dir.path().join(path);
    fs::copy(program.trim(), at("miosd"))?;
    let new = |checkout: &Path, from: &Path, bin: &str, args: &[&str]| {
        let new = run("bash")
            .args([checkout.join("tools/lib/miosd.sh")])
            .args(["mios-new"])
            .args(args);
        new.dir(from)
            .env("MIOS_MIOSD_BIN", bin)
            .env("MIOS_NATIVE_BIN_DIR", "")
            .ok()
    };
    let outside = at("miosd").display().to_string();
    let out = at("out.md").display().to_string();
    new(
        repo(),
        repo(),
        &outside,
        &["adr", "0099-some-decision", "--out", &out],
    )?;
    has(
        &fs::read_to_string(at("out.md"))?,
        &["\nadr: 0099\ntitle: Some decision\n"],
    )?;

    for name in ["own", "ours", "other"] {
        write(&at(name).join(SSOT), NEW_SSOT);
        write(
            &at(name).join(TEMPLATES).join("yaml"),
            &format!("{name} {{{{name}}}} {{{{path}}}}\n"),
        );
        write(&at(name).join("sub/keep"), "");
        write(
            &at(name).join("tools/lib/miosd.sh"),
            text("tools/lib/miosd.sh"),
        );
        if name != "own" {
            let debug = at(name).join("src/mios-rs/target/debug");
            fs::create_dir_all(&debug)?;
            fs::copy(program.trim(), debug.join("miosd"))?;
        }
    }
    for (checkout, from, bin, name) in [
        ("own", "own", &*outside, "x"),
        ("own", "own/sub", &outside, "y"),
        // A checkout with its own build stays in charge from anywhere.
        ("ours", "other", "", "x"),
        ("ours", "", "", "y"),
        ("ours", "ours", "", "z"),
    ] {
        new(&at(checkout), &at(from), bin, &["yaml", name])?;
        let file = format!("fixed/0012-{name}.yaml");
        let made = fs::read_to_string(at(checkout).join(&file))?;
        assert_eq!(
            made,
            format!("{checkout} {name} /{file}\n"),
            "from {from:?}"
        );
    }
    assert!(!at("other/fixed").exists());
    Ok(())
}

// ---- generators ----

/// A tree with the shipped settings, and miosd working in it through this checkout's mios-gen.
fn generator_tree() -> TempDir {
    let mut paths = files(r"^usr/share/containers/systemd/|^usr/lib/sysusers\.d/");
    paths.push(SSOT);
    let dir = tree(&paths);
    let gen = format!(
        "#!/bin/sh\nexec bash {}/tools/lib/native.sh mios-gen \"$@\"\n",
        repo().display()
    );
    stand_in(dir.path(), "gen", &gen);
    dir
}
fn generate(dir: &Path, gen: &str, args: &[&str]) -> Run {
    native("miosd")
        .args(args)
        .env("MIOS_ROOT", dir)
        .env("MIOS_GEN_BIN", dir.join(gen))
        .env("MIOS_USER_TOML", dir.join("no-user.toml"))
}

fn quadlets() -> Check {
    let dir = generator_tree();
    let generate = |args: &[&str]| generate(dir.path(), "gen", args);
    generate(&["generate-quadlets"]).ok()?;
    generate(&["generate-quadlets", "--check"]).ok()?;
    let unit = dir
        .path()
        .join("usr/share/containers/systemd/mios-headscale.container");
    let planted = fs::read_to_string(&unit)? + "\n# PLANTED\n";
    fs::write(&unit, &planted)?;
    generate(&["generate-quadlets", "--check"]).refused("mios-headscale.container")?;
    assert_eq!(
        fs::read_to_string(&unit)?,
        planted,
        "a check wrote the unit"
    );
    Ok(())
}

fn signature_policy() -> Check {
    let dir = generator_tree();
    let policy = dir.path().join("usr/lib/containers/policy.json");
    let host = dir.path().join("etc/mios/mios.toml");
    let vendor = dir.path().join(SSOT);
    generate(dir.path(), "absent", &["cosign-policy"]).refused("native mios-gen")?;
    assert!(!policy.exists());
    let make = |args: &[&str]| generate(dir.path(), "gen", &[&["cosign-policy"], args].concat());
    write(&host, "[security.sigstore]\npolicy_mode=\"reject\"\n");
    make(&[]).ok()?;
    let first = fs::read_to_string(&policy)?;
    has(&first, &["\"insecureAcceptAnything\""])?;
    // Not even a broken host file changes what the image ships.
    write(&host, "[security.sigstore\n");
    make(&["--check"]).ok()?;
    assert_eq!(fs::read_to_string(&policy)?, first);

    edit(
        &vendor,
        "policy_mode = \"insecureAcceptAnything\"",
        "policy_mode = \"reject\"",
    );
    make(&["--check"]).refused("out of sync")?;
    make(&[]).ok()?;
    let strict = fs::read_to_string(&policy)?;
    has(&strict, &["\"reject\""])?;
    assert_ne!(strict, first);
    write(&vendor, "[security.sigstore\n");
    make(&[]).refused("invalid table header")?;
    assert_eq!(
        fs::read_to_string(&policy)?,
        strict,
        "a failed run lost the policy"
    );
    Ok(())
}

/// Every machine variant is on the manual page made from the settings.
fn variants_page() -> Check {
    let dir = tree(&[
        SSOT,
        "VERSION",
        "usr/share/doc/mios/manual/ch01-introduction-and-core-concepts.md",
    ]);
    native("mios-gen")
        .args(["render-manpages", "--root"])
        .args([dir.path()])
        .ok()?;
    let page = fs::read_to_string(dir.path().join("usr/share/man/man7/mios-variants.7"))?;
    let variants = setting(&["variants", "entries"]).as_table().unwrap();
    assert!(!variants.is_empty());
    for variant in variants.values() {
        let title = variant["title"].as_str().unwrap().replace('-', "\\-");
        has(&page, &[&format!(".B {title} (")])?;
    }
    Ok(())
}

// ---- the settings themselves ----

/// The tables that a program asks a database for; every one is empty.
fn tables_read(tool: &str) -> Result<BTreeSet<String>, Box<dyn Error>> {
    // Not 127.0.0.1: there a program on a MiOS machine takes the socket of the real database.
    let server = TcpListener::bind("127.0.0.2:0")?;
    let port = server.local_addr()?.port().to_string();
    let asked = Arc::new(Mutex::new(String::new()));
    let log = Arc::clone(&asked);
    thread::spawn(move || -> std::io::Result<()> {
        let mut client = server.accept()?.0;
        let body = |client: &mut TcpStream| {
            let mut size = [0; 4];
            client.read_exact(&mut size)?;
            let mut body = vec![0; u32::from_be_bytes(size) as usize - 4];
            client.read_exact(&mut body).map(|()| body)
        };
        body(&mut client)?;
        let mut answers: Vec<(u8, &[u8])> = vec![(b'R', &[0; 4]), (b'Z', b"I")];
        let mut parameters: &[u8] = &[0, 0];
        loop {
            for (kind, body) in answers {
                let size = (body.len() as u32 + 4).to_be_bytes();
                client.write_all(&[&[kind], &size[..], body].concat())?;
            }
            let mut kind = [0];
            client.read_exact(&mut kind)?;
            let sent = body(&mut client)?;
            answers = match kind[0] {
                b'Q' => vec![(b'C', b"OK\0"), (b'Z', b"I")],
                b'P' => {
                    let sql = String::from_utf8_lossy(&sent);
                    let one = sql.contains("$1");
                    parameters = if one { &[0, 1, 0, 0, 0, 20] } else { &[0, 0] };
                    log.lock().unwrap().push_str(&sql);
                    vec![(b'1', b"")]
                }
                b'D' => vec![(b't', parameters), (b'n', b"")],
                b'B' => vec![(b'2', b"")],
                b'E' => vec![(b'C', b"SELECT 0\0")],
                b'C' => vec![(b'3', b"")],
                b'S' => vec![(b'Z', b"I")],
                _ => return Ok(()),
            };
        }
    });
    let dir = tempdir()?;
    miosd(tool)
        .env("MIOS_PGVECTOR_HOST", "127.0.0.2")
        .env("MIOS_PORTS_PGVECTOR", port)
        .env("MIOS_BUILD_CTX", dir.path())
        .env("TOML_PATH", dir.path().join("mios.toml"))
        .ok()?;
    let asked = asked.lock().unwrap();
    Ok(sql_tables(&asked))
}
fn sql_tables(sql: &str) -> BTreeSet<String> {
    let table = Regex::new(r"\b(?:FROM|JOIN)\s+([a-z_]+)").unwrap();
    let found = table.captures_iter(sql);
    found.map(|name| name[1].to_owned()).collect()
}
fn projectors() -> Check {
    let rows = setting(&["materialize", "projectors"]).as_table().unwrap();
    let value = |row: &'static toml::Value, key| row[key].as_str().unwrap();
    let mut scripts: Vec<&str> = rows.values().map(|row| value(row, "script")).collect();
    scripts.sort_unstable();
    assert_eq!(scripts, files(r"^usr/libexec/mios/materialize-[^/]*\.py$"));
    let gate = text("automation/98-drift-checks.sh").replace('_', "-");
    for (name, row) in rows {
        let keys: Vec<&str> = row.as_table().unwrap().keys().map(String::as_str).collect();
        let known = "db_tables drift_check drift_command emits rust_category script";
        assert_eq!(keys.join(" "), known, "{name}");
        setting(&["rust", "categories", value(row, "rust_category")]);
        let check = row["drift_check"].as_integer().unwrap();
        if check != 0 {
            let command = value(row, "drift_command");
            has(&gate, &[&format!("(check {check})"), command])?;
        }
        let script = value(row, "script");
        let read = if repo().join(script).is_symlink() {
            tables_read(script.rsplit('/').next().unwrap())?
        } else {
            sql_tables(text(script))
        };
        let tables = row["db_tables"].as_array().unwrap();
        assert!(!tables.is_empty(), "{name}: db_tables");
        for table in tables {
            let table = table.as_str().unwrap();
            assert!(read.contains(table), "{name} reads {read:?}, not {table}");
        }
    }
    Ok(())
}

/// Version keys that repeat a pinned sidecar tag by hand instead of deriving from it.
fn repeated_versions(data: &toml::Table) -> Vec<String> {
    let tag = Regex::new(r":v?([0-9][^:/@]*)$").unwrap();
    let mut pins = BTreeMap::new();
    let sidecars = data["image"]["sidecars"].as_table().unwrap();
    for (name, image) in sidecars {
        if let Some(found) = image.as_str().and_then(|image| tag.captures(image)) {
            pins.insert(found[1].to_owned(), name.as_str());
        }
    }
    fn walk(at: &str, table: &toml::Table, pins: &BTreeMap<String, &str>, bad: &mut Vec<String>) {
        for (key, value) in table {
            let path = format!("{at}{key}");
            match value {
                toml::Value::Table(_) if path == "image.sidecars" => {}
                toml::Value::Table(inner) => walk(&format!("{path}."), inner, pins, bad),
                toml::Value::String(version) if key.to_lowercase().contains("version") => {
                    let pinned = pins.contains_key(version.trim_start_matches('v'));
                    if pinned && !table.contains_key("version_from") {
                        bad.push(path);
                    }
                }
                _ => {}
            }
        }
    }
    let mut bad = Vec::new();
    walk("", data, &pins, &mut bad);
    bad
}
fn pinned_versions() -> Check {
    for (image, rest, want) in [
        (
            "r/x:1.2.3",
            "[other]\nx_version = \"v1.2.3\"",
            &["other.x_version"][..],
        ),
        ("r/x:1.2.3", "[a]\nx_version = \"${MIOS_X_VERSION}\"", &[]),
        (
            "r/x:1.2.3",
            "[b]\nversion_from = \"image.sidecars.x\"\nversion = \"1.2.3\"",
            &[],
        ),
        ("r/x:latest", "[a]\nx_version = \"latest\"", &[]),
    ] {
        let data = format!("[image.sidecars]\nx = \"{image}\"\n{rest}").parse()?;
        assert_eq!(repeated_versions(&data), want, "{rest}");
    }
    assert_eq!(repeated_versions(settings()), [""; 0]);
    let devpod = setting(&["image", "sidecars", "devpod"]).as_str().unwrap();
    has(devpod, &["${MIOS_RDE_DEVPOD_VERSION}"])?;
    let version = setting(&["rde", "devpod_version"]).as_str().unwrap();
    assert!(
        Regex::new(r"^\d+\.\d+\.\d+$")?.is_match(version),
        "{version}"
    );
    Ok(())
}

const BASELINE: &str = "usr/share/mios/reference/env-baseline.txt";
fn line_ends_tracked() -> Check {
    // "set" is the explicit pin; every other text file is only "auto".
    for (file, want) in [
        (BASELINE, "set"),
        ("usr/share/mios/names.generated.txt", "set"),
        (SSOT, "set"),
        ("tools/native/mios-golden/tests/x/fixture.txt", "set"),
        ("usr/share/doc/other.txt", "auto"),
    ] {
        let seen = run("git")
            .args(["check-attr", "text", "eol", "--", file])
            .ok()?;
        assert_eq!(seen, format!("{file}: text: {want}\n{file}: eol: lf\n"));
    }
    let clean = |text: &str| {
        !text.starts_with('\u{feff}') && !text.contains("\r\n") && text.ends_with('\n')
    };
    for broken in ["\u{feff}a\n", "a\r\nb\n", "a"] {
        assert!(!clean(broken), "{broken:?}");
    }
    for file in [BASELINE, "usr/share/mios/names.generated.txt", SSOT] {
        assert!(clean(text(file)), "{file}");
    }
    Ok(())
}

fn line_ends_resolver() -> Check {
    let toml = "[ports]\nweb = 9100\n[identity]\nusername = \"fx-user\"\n";
    let names = "MIOS_FX_FIRST\nMIOS_FX_LAST\n";
    let windows = |text: &str| format!("\u{feff}{}", text.replace('\n', "\r\n"));
    let resolve = |format, toml: &str, names: &str| {
        let dir = tempdir().unwrap();
        write(&dir.path().join(SSOT), toml);
        let list = dir.path().join("usr/share/mios/referenced_names.txt");
        write(&list, names);
        let show = native("mios-resolver").args(["--emit", format, "--root"]);
        show.args([dir.path()])
            .env("MIOS_TOML", dir.path().join(SSOT))
            .ok()
    };
    for (format, says) in [
        ("json", &["9100", "fx-user"][..]),
        ("shell", &["9100", "MIOS_FX_FIRST", "MIOS_FX_LAST"]),
    ] {
        let want = resolve(format, toml, names)?;
        has(&want, says)?;
        assert_eq!(resolve(format, &windows(toml), &windows(names))?, want);
    }
    Ok(())
}

fn line_ends_census() -> Check {
    let dir = tree(&[BASELINE, "usr/share/mios/referenced_names.txt"]);
    let base = dir.path().join("census.tsv");
    let census = |flag: &str| {
        let census = native("mios-ssot-lint")
            .args(["census", flag])
            .args([&base]);
        census.env("MIOS_SSOT_LINT_ROOT", dir.path())
    };
    census("--write").ok()?;
    census("--check").ok()?;
    let good = fs::read_to_string(&base)?;
    fs::write(&base, good.replace('\n', "\r\n"))?;
    ends(census("--check").done()?, 1, &["CRLF"])?;
    fs::write(&base, good)?;
    fs::write(
        dir.path().join(BASELINE),
        format!("\u{feff}{}", text(BASELINE)),
    )?;
    ends(census("--check").done()?, 1, &["BOM"])
}

const CASES: &[Case] = &[
    ("installer: drift is named", installer_drift),
    ("installer: what is mirrored", installer_settings),
    ("installer: its mios.toml is equal", installer_copy),
    ("settings: GitHub organisation", organisation),
    ("dotfiles: stale files", dotfiles_stale),
    ("dotfiles: a changed setting", dotfiles_settings),
    ("dotfiles: an edited devcontainer", dotfiles_edited),
    ("dotfiles: the image of a devcontainer", dotfiles_image),
    ("dotfiles: a bad source", dotfiles_sources),
    ("dotfiles: file modes", dotfiles_modes),
    ("dotfiles: a missing workspace", dotfiles_workspace),
    ("templates: every type scaffolds", templates_all),
    ("templates: shipped file names", templates_names),
    ("templates: both scaffolders agree", templates_both),
    ("templates: the right checkout", templates_checkout),
    ("Quadlets: rendered and checked", quadlets),
    ("signature policy: vendor only", signature_policy),
    ("manual: every machine variant", variants_page),
    ("database projectors registered", projectors),
    ("a pin is written once", pinned_versions),
    ("line ends: tracked files", line_ends_tracked),
    ("line ends: the resolver", line_ends_resolver),
    ("line ends: the name census", line_ends_census),
];
#[test]
fn sync() {
    table(CASES);
}
