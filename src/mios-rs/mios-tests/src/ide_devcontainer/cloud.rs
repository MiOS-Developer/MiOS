// AI-hint: Tests of the cloud and Codespaces workspaces, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, .devcontainer/cloud-shell/bootstrap.sh, .devcontainer/codespaces/startup.sh, .devcontainer/cloud-shell/inplace-debian/manage.py, usr/libexec/mios/mios-toml-get, usr/libexec/mios/mios-ai-firstboot, usr/libexec/mios-flatpak-install
use crate::support::*;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    os::unix::{
        fs::{symlink, MetadataExt, PermissionsExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

type Got<T> = Result<T, Box<dyn Error>>;

const BOOTSTRAP: &str = ".devcontainer/cloud-shell/bootstrap.sh";
const GETTER: &str = "usr/libexec/mios/mios-toml-get";
const SSOT: &str = "usr/share/mios/mios.toml";
/// The settings getter and what it reads beside mios.toml.
const RESOLVER: [&str; 4] = [
    GETTER,
    "usr/libexec/mios/mios_cli.py",
    "usr/lib/mios/mios_toml.py",
    "usr/share/mios/reference/alias-derivation.tsv",
];
const DEBIAN: &str = ".devcontainer/cloud-shell/inplace-debian";
/// A stand-in that only writes down how it was called.
const LOGS: &str = "#!/bin/sh\necho \"${0##*/} $*\" >> \"$STUB_LOG\"\n";
const NO_ROOM: i64 = 999_999;

fn want(path: &[&str]) -> &'static str {
    setting(path).as_str().unwrap()
}
fn gce(key: &str) -> &'static str {
    want(&["deployment", "cloud", "gce", key])
}
fn json(path: &str) -> Value {
    serde_json::from_str(text(path)).unwrap()
}
fn found(program: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut hits = std::env::split_paths(&path).map(|dir| dir.join(program));
    hits.find(|file| file.is_file())
        .unwrap_or_else(|| panic!("no {program}"))
}
fn str(value: &Value) -> &str {
    value.as_str().unwrap()
}
/// This field of every row.
fn column<'a>(rows: &'a Value, key: &str) -> Vec<&'a str> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|row| str(&row[key]))
        .collect()
}
fn repositories() -> Vec<&'static str> {
    let repos = setting(&["workspace", "repos"]).as_array().unwrap();
    repos
        .iter()
        .map(|repo| repo["name"].as_str().unwrap())
        .collect()
}
fn show(path: &Path) -> String {
    path.display().to_string()
}
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}
fn soon(what: &str, ready: impl Fn() -> bool) -> Check {
    let end = Instant::now() + Duration::from_secs(120);
    while !ready() {
        if Instant::now() > end {
            return Err(format!("never happened: {what}").into());
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}
fn root() -> Got<bool> {
    Ok(run("id").args(["-u"]).ok()?.trim() == "0")
}
/// The text with every path moved into `dir`; one that is gone fails the case.
fn moved(text: &str, dir: &Path, pairs: &[(&str, &str)]) -> Got<String> {
    pairs.iter().try_fold(text.to_owned(), |text, (old, new)| {
        has(&text, &[old])?;
        Ok(text.replace(old, dir.join(new).to_str().unwrap()))
    })
}

/// A checkout holding the cloud scripts and the shipped settings they read, with stand-in programs before PATH.
struct Cloud {
    dir: tempfile::TempDir,
    settings: toml::Table,
}
impl Cloud {
    fn new() -> Cloud {
        let mut files = vec![
            BOOTSTRAP,
            ".devcontainer/devcontainer.json",
            ".devcontainer/artifact-builder/devcontainer.json",
            "tools/lib/miosd.sh",
        ];
        files.extend(RESOLVER);
        // Only these sections: the resolver takes a second to read the whole file.
        let settings =
            "image deployment identity workspace edge tailscale blade desktop field ai llamacpp"
                .split(' ')
                .map(|name| (name.to_owned(), setting(&[name]).clone()))
                .collect();
        let cloud = Cloud {
            dir: tree(&files),
            settings,
        };
        cloud.write("calls", "");
        cloud.set(&[]);
        cloud
    }
    fn path(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }
    fn write(&self, path: &str, content: &str) -> PathBuf {
        write(&self.path(path), content);
        self.path(path)
    }
    fn stub(&self, name: &str, body: &str) {
        stand_in(&self.path("bin"), name, &format!("{LOGS}{body}\n"));
    }
    /// Writes the checkout's mios.toml with these settings changed.
    fn set(&self, changes: &[(&str, toml::Value)]) {
        let mut table = self.settings.clone();
        for (path, value) in changes {
            let mut names = path.split('.');
            let mut here = &mut table[names.next().unwrap()];
            for name in names {
                here = &mut here[name];
            }
            *here = value.clone();
        }
        self.write(SSOT, &toml::to_string(&table).unwrap());
    }
    /// The calls of the stand-ins since the last look.
    fn calls(&self) -> String {
        let calls = fs::read_to_string(self.path("calls")).unwrap();
        self.write("calls", "");
        calls
    }
    fn env(&self, command: Run) -> Run {
        command
            .env("MIOS_NATIVE_BIN_DIR", "")
            .env("MIOS_TOML_ROOT", self.dir.path())
            .env("MIOS_TOML_GET", self.path(GETTER))
            .env("STUB_LOG", self.path("calls"))
            .env("MIOS_DEPLOYMENT_CLOUD_RUNTIME", "podman")
            .env("MIOS_DEPLOYMENT_CLOUD_WRAPPER", self.path("mios-dev"))
            .env("MIOS_DEPLOYMENT_CLOUD_STATE_DIRECTORY", self.path("state"))
            .path_first(&self.path("bin"))
            .limit(300)
    }
    fn run(&self, mode: &str) -> Run {
        self.env(run("bash").args([self.path(BOOTSTRAP).to_str().unwrap(), mode]))
    }
    fn get(&self, section: &str, key: &str) -> Got<String> {
        let value = self.env(run(self.path(GETTER)).args([section, key])).ok()?;
        Ok(value.trim().to_lowercase())
    }
    /// A catalog of compiled programs: the getter and this certificate client.
    fn catalog(&self, client: &str) {
        let getter = format!(
            "#!/bin/sh\nunset MIOS_NATIVE_BIN_DIR\nexec {:?} \"$@\"\n",
            self.path(GETTER)
        );
        stand_in(&self.path("native"), "mios-toml-get", &getter);
        stand_in(&self.path("native"), "mios-ssh-ca", client);
    }
    /// A tailscaled that only opens its socket.
    fn tailscaled(&self) {
        self.stub("tailscale", "");
        let open = "for a; do case $a in --socket=*) python3 -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' \"${a#*=}\" ;; esac; done";
        self.stub("tailscaled", open);
    }
    /// A miosd that cannot join the tailnet, as without a saved token; `built` puts it where cargo leaves it.
    fn miosd(&self, built: bool) {
        let miosd = "#!/bin/sh\n[ $# -gt 1 ] || { echo mios-tailscale-sync; exit; }\necho \"miosd $* $MIOS_HOST_TOML_D\" >> \"$STUB_LOG\"\nexit 1\n";
        if !built {
            stand_in(&self.path("bin"), "miosd", miosd);
            return;
        }
        self.stub("rustc", "echo 'host: this-host'");
        let made = stand_in(self.dir.path(), "made", miosd);
        let to = "for a; do [ \"$last\" != --target-dir ] || to=$a; last=$a; done";
        let to = format!("{to}; to=$to/this-host/release; mkdir -p $to; cp {made:?} $to/miosd");
        self.stub("cargo", &to);
    }
    fn overlay(&self) -> Check {
        self.write("etc/mios/mios.d/50-cloud.toml", &self.run("overlay").ok()?);
        Ok(())
    }
    /// A container store without images, with room for the full image, the core profile, both or neither.
    fn store(&self, full: i64, core: i64) -> PathBuf {
        let store = self.write("store/x", "").parent().unwrap().to_owned();
        let body = format!(
            "case \"$1\" in info) echo {} ;; image|container) exit 1 ;; esac",
            show(&store)
        );
        self.stub("podman", &body);
        self.set(&[
            ("deployment.cloud.min_free_gb", full.into()),
            ("deployment.cloud.core_min_free_gb", core.into()),
            ("deployment.cloud.build_free_gb", 0.into()),
        ]);
        store
    }
    /// A script of the repo in this checkout, with its paths moved into the temporary tree.
    fn script(&self, path: &str, pairs: &[(&str, &str)]) -> Got<PathBuf> {
        let script = moved(text(path), self.dir.path(), pairs)?;
        Ok(stand_in(self.dir.path(), path, &script))
    }
}

/// manage.py of the Debian bundle for a prefix in this folder.
fn debian(dir: &Path) -> Got<impl Fn(&str) -> Got<Done>> {
    fs::create_dir(dir.join("prefix"))?;
    let script = moved(
        text(&format!("{DEBIAN}/manage.py")),
        dir,
        &[
            ("/workspace/mios-inplace-dev", "prefix"),
            ("/workspace/MiOS", repo().to_str().unwrap()),
        ],
    )?;
    let script = stand_in(dir, "manage.py", &script);
    Ok(move |mode: &str| {
        run("python3")
            .args([script.as_os_str(), mode.as_ref()])
            .done()
    })
}

/// ENTRYPOINT and CMD of the last stage of a Containerfile.
fn starts(path: &str) -> [Value; 2] {
    let lines: Vec<&str> = text(path).lines().collect();
    let last = lines
        .iter()
        .rposition(|line| line.starts_with("FROM "))
        .unwrap();
    ["ENTRYPOINT ", "CMD "].map(|word| {
        let line = lines[last..]
            .iter()
            .rev()
            .find_map(|line| line.strip_prefix(word));
        serde_json::from_str(line.unwrap_or("null")).unwrap()
    })
}

/// The built miosd, looked for where tools/lib/miosd.sh looks.
fn miosd_path() -> Got<PathBuf> {
    let set = |name: &str| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let built = repo().join("src/mios-rs/target");
    let mut places: Vec<PathBuf> = set("MIOS_MIOSD_BIN").into_iter().collect();
    places.extend(set("MIOS_NATIVE_BIN_DIR").map(|dir| dir.join("miosd")));
    places.extend(
        ["release", "x86_64-unknown-linux-musl/release", "debug"]
            .map(|dir| built.join(dir).join("miosd")),
    );
    places.push("/usr/bin/miosd".into());
    let place = places.into_iter().find(|place| place.is_file());
    Ok(place
        .ok_or("needs miosd: cd src/mios-rs && cargo build -p miosd")?
        .canonicalize()?)
}

/// The first line of `text` that starts with `from`, up to the first line that is `to`.
fn block<'a>(text: &'a str, from: &str, to: &str) -> &'a str {
    let start = text
        .find(&format!("\n{from}"))
        .unwrap_or_else(|| panic!("no {from}"))
        + 1;
    let end = text[start..].find(&format!("\n{to}\n")).unwrap();
    &text[start..start + end + to.len() + 1]
}

/// Runs mios-ai-firstboot; its fetcher proves the models unless `broken`.
fn ai_firstboot(cloud: &Cloud, engine: &str, broken: bool) -> Got<(String, String)> {
    for name in ["systemctl", "loginctl", "logger", "sudo"] {
        cloud.stub(name, "");
    }
    cloud.stub("id", "exit 1");
    cloud.stub("podman", "case \"$*\" in *'image exists'*) exit 1 ;; esac");
    let ready = cloud.path("models/.ready");
    let fetch = format!("touch {ready:?}");
    cloud.stub("fetch", if broken { "exit 1" } else { &fetch });
    stand_in(&cloud.path("venv/bin"), "hermes", "#!/bin/sh\n");
    stand_in(
        &cloud.path("venv/bin"),
        "python3",
        &LOGS.replace("${0##*/}", "snapshot"),
    );
    cloud.write(
        "images",
        "docker.io/example/inference:latest\nlocalhost/mios-fixture:latest\n",
    );
    fs::create_dir_all(cloud.path("var/llamacpp/models"))?;
    let models = cloud.path("models").to_str().unwrap().into();
    cloud.set(&[
        ("llamacpp.models_dir", models),
        ("ai.heavy_engine", engine.into()),
    ]);
    let script = cloud.script(
        "usr/libexec/mios/mios-ai-firstboot",
        &[
            ("/etc/mios/install.env", "none"),
            ("/usr/libexec/mios/mios-models-firstboot", "bin/fetch"),
            ("/usr/lib/mios/agents/.venv", "venv"),
            ("/usr/share/mios/llamacpp/models", "models"),
            ("/usr/share/mios/vllm/model", "vllm"),
            ("/usr/lib/mios/bake/plan.d/firstboot.list", "images"),
            ("/usr/libexec/mios/seed-db-config.py", "none"),
            ("/var/lib/mios", "var"),
        ],
    )?;
    let out = cloud
        .env(run(script))
        .env("MIOS_SGLANG_BAKE_MODEL", "example/model")
        .env("MIOS_PG_WAIT_RETRIES", "0")
        .ok()?;
    // The database is not there, so no run may retire the unit.
    assert!(!cloud.path("var/.ai-firstboot-done").exists());
    Ok((out, cloud.calls()))
}

/// The Ignition config, its file contents decoded under "text".
fn ignition(cloud: &Cloud, env: &[(&str, &str)]) -> Got<Value> {
    const DECODE: &str = "import base64, json, sys
doc = json.load(sys.stdin)
for f in doc['storage']['files']:
    head, body = f['contents']['source'].split(',', 1)
    assert head == 'data:;base64' and f['path'].startswith('/') and isinstance(f['mode'], int), f
    f['text'] = base64.b64decode(body).decode()
print(json.dumps(doc))";
    let doc = with(cloud.run("gce-ignition"), env).ok()?;
    let doc = run("python3").args(["-c", DECODE]).input(&doc).ok()?;
    Ok(serde_json::from_str(&doc)?)
}
fn with(command: Run, env: &[(&str, &str)]) -> Run {
    env.iter().fold(command, |command, (name, value)| {
        command.env(&format!("MIOS_DEPLOYMENT_CLOUD_GCE_{name}"), value)
    })
}
/// The entry with this name or path in a list of the Ignition config.
fn named<'a>(list: &'a Value, name: &str) -> Option<&'a Value> {
    let mut rows = list.as_array().unwrap().iter();
    rows.find(|row| row["name"] == name || row["path"] == name)
}
fn body<'a>(doc: &'a Value, path: &str) -> &'a str {
    let file = named(&doc["storage"]["files"], path);
    file.unwrap_or_else(|| panic!("no {path}"))["text"]
        .as_str()
        .unwrap()
}
const REBASE: &str = "/etc/mios-cloud/rebase.sh";

/// A checkout whose getter would answer `selected-source`, and the environment to ask it.
fn getter() -> (tempfile::TempDir, impl Fn(&Path, &str) -> Run) {
    let dir = tree(&RESOLVER);
    write(
        &dir.path().join(SSOT),
        "[probe]\nvalue = \"selected-source\"\n",
    );
    let ask = |root: &Path, catalog: &str| {
        run(root.join(GETTER))
            .args(["--vendor", "probe", "value"])
            .env("MIOS_TOML_ROOT", root)
            .env("MIOS_NATIVE_BIN_DIR", catalog)
    };
    (dir, ask)
}
fn answers(path: &Path, word: &str) {
    stand_in(path, "mios-toml-get", &format!("#!/bin/sh\necho {word}\n"));
}

/// Applies, changes, watches and resets the repo overlay inside a throwaway root folder.
const OVERLAY: &str = r#"
set -u
R=/workspaces/MiOS
W() { "$MIOSD" workspace --root /ssot "$@"; }
check() { what="$1"; shift; "$@" || echo "FAILED: $what"; }
hidden() { ! test -e "$1"; }
unmounted() { ! grep -q ' mios-workspace ' /proc/self/mountinfo; }
soon() { n=0; until "$@" 2>/dev/null; do n=$((n+1)); [ $n -lt 1200 ] || return 1; sleep 0.1; done; }
own() { for f in resolv.conf passwd sudoers.d/own; do grep -qx "own $f" "/etc/$f" || return 1; done; }
W overlay apply >/dev/null || exit 1
check 'the repo is live' cmp /usr/share/mios/mios.toml $R/usr/share/mios/mios.toml
check 'the repo is live in /etc' grep -qx repo /etc/tmux.conf
echo edited >> $R/etc/tmux.conf
check 'an edit in place is live' grep -qx edited /etc/tmux.conf
echo new > $R/usr/share/mios/new
check 'a new file is live' grep -qx new /usr/share/mios/new
echo v2 > $R/usr/share/mios/new.tmp; mv -f $R/usr/share/mios/new.tmp $R/usr/share/mios/new
W overlay refresh >/dev/null
check 'a replaced file is live after a refresh' grep -qx v2 /usr/share/mios/new
echo scratch > /usr/share/mios/scratch
check 'a write stays out of the repo' hidden $R/usr/share/mios/scratch
check 'a write lands in scratch' test -e /run/mios/workspace-overlay/usr/upper/share/mios/scratch
W overlay refresh >/dev/null
check 'a refresh keeps scratch' grep -qx scratch /usr/share/mios/scratch
check 'the runtime files and accounts stay the container'\''s' own
check 'no sudo policy comes from the repo' hidden /etc/sudoers.d/repo
check 'a drop-in of the repo shows' test -e /usr/lib/mios/mios.d/10-repo.toml
check 'a drop-in the repo lacks is hidden' hidden /usr/lib/mios/mios.d/90-stale.toml
W overlay watch > /tmp/watch 2>&1 &
check 'watch starts' soon grep -q ' watching ' /tmp/watch
cat /usr/share/mios/late 2>/dev/null
echo late > $R/usr/share/mios/late
echo v3 > $R/usr/share/mios/new.tmp; mv -f $R/usr/share/mios/new.tmp $R/usr/share/mios/new
check 'watch follows a replaced file' soon grep -qx v3 /usr/share/mios/new
check 'watch follows a file missed before' soon grep -qx late /usr/share/mios/late
W overlay status >/dev/null || echo 'FAILED: status'
W overlay reset >/dev/null || echo 'FAILED: reset'
check 'reset leaves no mount' unmounted
check 'reset gives the own settings back' grep -qx '# own' /usr/share/mios/mios.toml
check 'reset gives the own drop-in back' test -e /usr/lib/mios/mios.d/90-stale.toml
check 'reset drops scratch' hidden /usr/share/mios/scratch
check 'reset leaves the runtime files alone' own
echo after > $R/usr/share/mios/new.tmp; mv -f $R/usr/share/mios/new.tmp $R/usr/share/mios/new
soon grep -q 'watch exits' /tmp/watch || { echo 'FAILED: watch sees the reset and exits'; kill $!; }
wait $! || echo 'FAILED: the exit code of watch'
check 'watch mounts nothing after a reset' unmounted
check 'the own files stay after a reset' hidden /usr/share/mios/new
echo finished
"#;

fn debian_pins() -> Check {
    let lock = json(&format!("{DEBIAN}/package-lock.json"));
    let version = str(&lock["packages"]["node_modules/opencode-ai"]["version"]);
    for (name, package) in lock["packages"].as_object().unwrap() {
        if let Some(url) = package["resolved"].as_str() {
            assert!(
                url.starts_with("https://registry.npmjs.org/"),
                "{name}: {url}"
            );
            assert!(
                package["integrity"]
                    .as_str()
                    .is_some_and(|sum| !sum.is_empty()),
                "{name}"
            );
        }
    }
    // The Codespace installs the release of the lock and expects it.
    has(
        text(".devcontainer/codespaces/workspace-tools.sh"),
        &[
            &format!("lock=$PWD/{DEBIAN}/package-lock.json\n"),
            ".packages[\"node_modules/opencode-ai\"].version' \"$lock\")\n",
            " \"opencode-ai@$opencode\"\n",
        ],
    )?;
    has(
        text(".devcontainer/codespaces/startup.sh"),
        &[&format!("opencode --version)\" = {version}\n")],
    )?;
    let pin = regex::Regex::new(r"^[A-Za-z0-9_.\-\[\]]+==[A-Za-z0-9_.+\-]+$")?;
    let lines = text(&format!("{DEBIAN}/python-requirements.lock")).lines();
    for line in lines.filter(|line| !line.is_empty() && !line.starts_with('#')) {
        assert!(pin.is_match(line), "{line}");
    }
    let sums = run("sha256sum").args(["-c", "--quiet", "SHA256SUMS"]);
    sums.dir(&repo().join(DEBIAN)).ok()?;
    let summed: Vec<_> = text(&format!("{DEBIAN}/SHA256SUMS"))
        .lines()
        .map(|row| &row[66..])
        .collect();
    let mut held = files(&format!("^{DEBIAN}/"))
        .into_iter()
        .map(|path| &path[DEBIAN.len() + 1..]);
    assert_eq!(
        held.find(|name| *name != "SHA256SUMS" && !summed.contains(name)),
        None,
        "not in SHA256SUMS"
    );
    Ok(())
}

fn debian_keeps_user_files() -> Check {
    let dir = tempfile::tempdir()?;
    let manage = debian(dir.path())?;
    let bin = dir.path().join("prefix/bin");
    write(&bin.join("cargo"), "the user's");
    let entries = || -> Got<Value> {
        let manifest = fs::read_to_string(dir.path().join("prefix/manifest.json"))?;
        let mut entries = serde_json::from_str::<Value>(&manifest)?["entries"].take();
        // Python run by another case may add this folder to the checkout meanwhile.
        let list = entries.as_array_mut().ok_or("no entries")?;
        list.retain(|entry| !entry["path"].as_str().unwrap().ends_with("__pycache__"));
        Ok(entries)
    };
    assert_eq!(manage("stage")?.code, 2);
    let staged = entries()?;
    assert!(bin.join("rustc").exists());
    assert_eq!(manage("stage")?.code, 2);
    assert_eq!(entries()?, staged);
    fs::write(bin.join("tmux"), "edited")?;
    assert_eq!(manage("rollback")?.code, 1);
    assert_eq!(fs::read_to_string(bin.join("tmux"))?, "edited");
    assert_eq!(fs::read_to_string(bin.join("cargo"))?, "the user's");
    assert!(!bin.join("rustc").exists());

    let dir = tempfile::tempdir()?;
    let manage = debian(dir.path())?;
    let outside = dir.path().join("outside");
    fs::create_dir(&outside)?;
    symlink(&outside, dir.path().join("prefix/bin"))?;
    let done = manage("stage")?;
    assert_ne!(done.code, 0);
    has(&done.err, &["Refusing write beneath symlink ancestor"])?;
    assert_eq!(fs::read_dir(&outside)?.count(), 0);
    Ok(())
}

fn entrypoints() -> Check {
    let agents = "usr/share/mios/agents/Containerfile";
    let start =
        |args: &str| -> [Value; 2] { [serde_json::from_str(args).unwrap(), Value::Array(vec![])] };
    assert_eq!(starts(agents), start(r#"["/usr/bin/tmux", "-D"]"#));
    assert_eq!(
        starts("usr/share/mios/ide/Containerfile"),
        start(r#"["/usr/bin/tini-static", "-s", "--", "/usr/bin/code-server"]"#)
    );
    let steps = text(agents)
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'));
    lacks(
        &steps.collect::<Vec<_>>().join("\n"),
        &["code-server", "mios-vscode-custom-css"],
    )?;

    let unit = text("usr/lib/systemd/system/mios-agents.service");
    lacks(unit, &["--bind-addr", "mios-credential apply"])?;
    let unit = unit.replace("\\\n", " ");
    let words: Vec<&str> = unit_values(&unit, "Service", "ExecStart")[0]
        .split_whitespace()
        .collect();
    assert_eq!(
        words.last(),
        Some(&"localhost/mios-agents:latest"),
        "arguments after the image"
    );
    assert!(
        words.contains(&"--init"),
        "nothing reaps what podman exec leaves"
    );

    let editor = want(&["containers", "mios-ide", "Container", "Exec"]);
    assert!(editor.starts_with("--"), "{editor}");
    has(editor, &["--socket ", "--config "])
}

fn local_dev_container() -> Check {
    let local = json(want(&["workspace", "devcontainer"]));
    assert_eq!(local["build"]["dockerfile"], "Containerfile");
    assert_eq!(
        local["build"]["args"]["MIOS_IDENTITY_USERNAME"],
        want(&["identity", "username"])
    );
    assert_eq!(local["workspaceFolder"], want(&["workspace", "root"]));
    assert_eq!(local.get("remoteUser"), None);
    has(
        str(&local["postStartCommand"]),
        &["boot-mios-systems.sh start"],
    )?;

    let workspace = json("mios.code-workspace");
    let folders = column(&workspace["folders"], "path");
    let siblings = repositories().into_iter().skip(1);
    let wanted: Vec<_> = siblings.map(|name| format!("../{name}")).collect();
    assert_eq!(folders[0], ".");
    assert_eq!(folders[1..], wanted);
    Ok(())
}

fn codespace_profile() -> Check {
    let config = json(".devcontainer/codespaces/devcontainer.json");
    assert!(config.get("build").is_none() && config.get("features").is_none());
    assert_eq!(config["updateRemoteUserUID"], false);
    assert_eq!(config["image"], want(&["image", "core_ref"]));
    assert_eq!(config["workspaceFolder"], "/workspaces/MiOS");
    has(
        str(&config["workspaceMount"]),
        &["target=/workspaces/MiOS,"],
    )?;
    assert_eq!(
        config["postStartCommand"],
        "bash /workspaces/MiOS/.devcontainer/codespaces/startup.sh"
    );
    assert_eq!(config["waitFor"], "postStartCommand");

    let settings = &config["customizations"]["vscode"]["settings"];
    for (key, value) in [
        (
            "python.defaultInterpreterPath",
            "/usr/bin/python3.13".into(),
        ),
        ("terminal.integrated.enablePersistentSessions", false.into()),
        (
            "workbench.secondarySideBar.defaultVisibility",
            "hidden".into(),
        ),
        ("mistral-vibe-code.openOnStartup", Value::from(false)),
    ] {
        assert_eq!(settings[key], value, "{key}");
    }
    let default = str(&settings["terminal.integrated.defaultProfile.linux"]);
    let terminal = &settings["terminal.integrated.profiles.linux"][default];
    assert_eq!(terminal["path"], "/usr/sbin/runuser");
    let args = r#"["-u", "user", "--", "/usr/libexec/mios/mios-terminal", "--action", "terminal"]"#;
    assert_eq!(terminal["args"], serde_json::from_str::<Value>(args)?);
    for name in ["TMUX", "TMUX_PANE"] {
        assert_eq!(terminal["env"].get(name), Some(&Value::Null), "{name}");
    }
    has(
        text(".devcontainer/codespaces/startup.sh"),
        &[
            "/usr/bin/python3.13 -c",
            "install-root-overlay.sh\"\n",
            "terminal-runtime-check --root /",
        ],
    )
}

fn codespace_hooks() -> Check {
    let hook = |name: &str| format!(".devcontainer/codespaces/{name}.sh");
    for name in ["startup", "workspace-tools"] {
        run("bash").args(["-n", &hook(name)]).ok()?;
    }
    run("bash")
        .args([hook("startup")])
        .refused("only runs inside a GitHub Codespace")?;
    run("bash").args([hook("workspace-tools")]).refused("")?;

    let dir = tempfile::tempdir()?;
    let at = |name: &str| dir.path().join(name);
    write(&at("docker"), "");
    write(&at("os"), "ID=fedora\n");
    fs::create_dir_all(at("MiOS"))?;
    let as_root = |name: &str| text(&hook(name)).replace("$EUID", "0");
    // As root, startup.sh prepares the tools and then goes on as the user.
    for name in ["bash", "runuser"] {
        stand_in(&at("bin"), name, LOGS);
    }
    let startup = moved(
        &as_root("startup"),
        dir.path(),
        &[("/.dockerenv", "docker"), ("/workspaces/MiOS", "MiOS")],
    )?;
    let hooked = |command: Run| {
        command
            .env("CODESPACES", "1")
            .env("STUB_LOG", at("calls"))
            .path_first(&at("bin"))
    };
    hooked(run("sh").args([
        "-c",
        "exec \"$0\" -c \"$1\"",
        found("bash").to_str().unwrap(),
        &startup,
    ]))
    .ok()?;
    let calls = fs::read_to_string(at("calls"))?;
    let calls: Vec<_> = calls.lines().collect();
    assert_eq!(calls[0], "bash .devcontainer/codespaces/workspace-tools.sh");
    assert!(
        calls[1].starts_with("runuser -u user -- ") && calls[1].ends_with("/startup.sh"),
        "{}",
        calls[1]
    );
    assert_eq!(calls.len(), 2);

    // workspace-tools.sh reaches its installer only on a complete base.
    fs::remove_file(at("bin/bash"))?;
    stand_in(&at("bin"), "rpm", "#!/bin/sh\nexit 1\n");
    stand_in(&at("bin"), "dnf5", &format!("{LOGS}exit 9\n"));
    let tools = moved(
        &as_root("workspace-tools"),
        dir.path(),
        &[
            ("/.dockerenv", "docker"),
            ("/etc/os-release", "os"),
            ("/usr/libexec/mios", "base"),
            ("/usr/lib/mios/mcp/.venv/bin", "base"),
        ],
    )?;
    let base = ["mios-mcp-server", "python3", "tmux-mcp"];
    for missing in ["", "os"].into_iter().chain(base) {
        write(
            &at("os"),
            if missing == "os" {
                "ID=debian\n"
            } else {
                "ID=fedora\n"
            },
        );
        write(&at("calls"), "");
        for name in base {
            let code = i32::from(name == missing && name != "mios-mcp-server");
            // Python must be asked for the libraries that the MCP server needs.
            let proof = if name == "python3" {
                "case \"$*\" in *'from mcp import Client'*) ;; *) exit 1 ;; esac\ncase \"$*\" in *'import uvicorn'*) ;; *) exit 1 ;; esac\n"
            } else {
                ""
            };
            let program = stand_in(
                &at("base"),
                name,
                &format!("#!/bin/sh\n{proof}exit {code}\n"),
            );
            if name == missing {
                fs::set_permissions(program, fs::Permissions::from_mode(0o644))?;
            }
        }
        assert_ne!(hooked(run("bash").args(["-c", &tools])).done()?.code, 0);
        let calls = fs::read_to_string(at("calls"))?;
        assert_eq!(
            calls.contains("dnf5 -y install "),
            missing.is_empty(),
            "{missing}: {calls}"
        );
        assert!(
            !missing.is_empty() || calls.contains(" python3.13 "),
            "{calls}"
        );
    }
    Ok(())
}

fn codespace_checkouts() -> Check {
    let startup = text(".devcontainer/codespaces/startup.sh");
    let dir = tempfile::tempdir()?;
    let at = |path: &str| dir.path().join(path);
    write(&at("repo").join(SSOT), "checkout");
    write(&at("image").join(SSOT), "image");
    let link = block(startup, "if [[ -x /usr/libexec/mios/tmux-mcp", "fi")
        .replace("/usr/libexec/mios/tmux-mcp", "/bin/sh")
        .replace("sudo -n ln", "ln")
        .replace("\"${src#", "\"$image${src#");
    for _ in 0..2 {
        run("bash")
            .args(["-euc", &link])
            .env("root", at("repo"))
            .env("image", at("image"))
            .ok()?;
        assert_eq!(
            fs::read_link(at("image").join(SSOT))?,
            at("repo").join(SSOT)
        );
    }

    stand_in(&at("bin"), "git", LOGS);
    fs::create_dir(at("mios-micro"))?;
    symlink("nowhere", at("-dev-loop"))?;
    let clone = block(startup, "for repository in", "done");
    run("bash")
        .args(["-euc", clone])
        .env("root", at("repo"))
        .env("STUB_LOG", at("calls"))
        .path_first(&at("bin"))
        .ok()?;
    let wanted = format!(
        "git clone -- https://github.com/mios-developer/mios-bootstrap.git {}\n",
        show(&at("mios-bootstrap"))
    );
    assert_eq!(fs::read_to_string(at("calls"))?, wanted);
    Ok(())
}

fn cloud_scripts() -> Check {
    for name in [
        "bootstrap",
        "claude-code-cloud",
        "codex-cloud",
        "agent-environment",
    ] {
        let path = format!(".devcontainer/cloud-shell/{name}.sh");
        run("bash").args(["-n", &path]).ok()?;
        lacks(text(&path), &[want(&["image", "ref"]), "machine-os"])
            .map_err(|e| format!("{path}: {e}"))?;
    }
    Ok(())
}

fn agent_environment() -> Check {
    let named: Value = serde_json::from_str(text(".agents/environment.json"))?;
    let script = ".devcontainer/cloud-shell/agent-environment.sh";
    assert_eq!(named["install"], format!("bash {script} install"));
    let odd = run("bash").args([script, "no-such-mode"]).done()?;
    assert_eq!(odd.code, 2, "{}", odd.err);
    let bare = tempfile::tempdir()?;
    for tool in ["bash", "dirname", "readlink"] {
        let found = run("sh").args(["-c", &format!("command -v {tool}")]).ok()?;
        std::os::unix::fs::symlink(found.trim(), bare.path().join(tool))?;
    }
    let check = run(bare.path().join("bash")).args([script, "check"]);
    check.env("PATH", bare.path()).refused("missing: cargo")?;
    Ok(())
}

fn preflight() -> Check {
    let (full, core) = (want(&["image", "ref"]), want(&["image", "core_ref"]));
    let cloud = Cloud::new();
    for (full_gb, core_gb, chosen) in [
        (0, 0, Some((full, "full", core))),
        (0, NO_ROOM, Some((full, "full", core))),
        (NO_ROOM, 0, Some((core, "core", full))),
        (NO_ROOM, NO_ROOM - 1, None),
    ] {
        fs::remove_dir_all(cloud.path("state")).ok();
        let store = cloud.store(full_gb, core_gb);
        let recorded = cloud.path("state/image.ref");
        let Some((image, profile, other)) = chosen else {
            let why = cloud
                .run("preflight")
                .refused(&format!("{full_gb} GB needed"))?;
            has(
                &why,
                &[
                    &format!("{core_gb} GB for the core profile {core}"),
                    full,
                    store.to_str().unwrap(),
                ],
            )?;
            assert!(cloud.path("state/preflight.failed").is_file() && !recorded.exists());
            continue;
        };
        let done = cloud.run("preflight").done()?;
        assert_eq!(done.code, 0, "{done:?}");
        assert_eq!(fs::read_to_string(recorded)?.trim(), image);
        has(
            &done.err,
            &[&format!("image: {image} (the {profile} profile)")],
        )?;
        if profile == "core" {
            has(
                &done.err,
                &[
                    "holds the core profile",
                    &format!("not the full image ({full_gb} GB)"),
                ],
            )?;
        }
        let status = cloud.run("status").done()?;
        assert_eq!(status.code, 3, "{status:?}");
        has(
            &status.out,
            &[&format!(
                "MiOS image {image} (the {profile} profile) is not pulled"
            )],
        )?;
        lacks(&status.out, &[other])?;
    }
    Ok(())
}

fn session_setup() -> Check {
    if !root()? {
        return skip("the setup starts a tailnet node, which needs root");
    }
    // A host without miosd builds it, which the setup does not wait for.
    for (gb, built) in [(NO_ROOM, false), (0, true)] {
        let cloud = Cloud::new();
        cloud.store(gb, gb);
        for name in ["ssh", "ssh-keygen"] {
            cloud.stub(name, "");
        }
        // The node opens its socket; joining then fails.
        cloud.tailscaled();
        cloud.miosd(built);
        // The certificate client waits, so a setup that waits for it cannot return before it ends.
        cloud.catalog(&format!(
            "{LOGS}cat /proc/$$/stat > \"$STUB_LOG.stat\"
n=0; until test -e \"$STUB_LOG.go\" || test $n -ge 1200; do n=$((n+1)); sleep 0.1; done
echo client ended; echo client ended >> \"$STUB_LOG\"\n"
        ));
        let setup = cloud
            .run("claude-code")
            .env("MIOS_NATIVE_BIN_DIR", cloud.path("native"))
            .env("MIOS_MIOSD_BIN", cloud.path("bin/miosd"))
            .done()?;
        assert_eq!(setup.code, 0, "{setup:?}");
        let calls = || fs::read_to_string(cloud.path("calls")).unwrap();
        lacks(&calls(), &["client ended"])?;
        soon("the certificate request in the background", || {
            calls().contains("mios-ssh-ca request ")
                && fs::read(cloud.path("calls.stat")).is_ok_and(|stat| !stat.is_empty())
        })?;
        lacks(&calls(), &["client ended"])?;
        let node = show(&cloud.path("state/tailscale"));
        let sync = format!("miosd run mios-tailscale-sync --mesh-only --socket={node}/tailscaled.sock {node}/mios.d\n");
        has(&calls(), &[&sync])?;
        assert_eq!(calls().contains("cargo build "), built);
        // Its own session, so the end of the setup's terminal does not stop it.
        let session = |stat: &Path| -> Got<String> {
            let stat = fs::read_to_string(stat)?;
            let mut fields = stat.rsplit(')').next().unwrap().split_whitespace();
            Ok(fields.nth(3).ok_or("no session")?.to_owned())
        };
        assert_ne!(
            session(&cloud.path("calls.stat"))?,
            session(Path::new("/proc/self/stat"))?
        );
        cloud.write("calls.go", "");
        soon("the end of the certificate request", || {
            calls().contains("client ended")
        })?;
        let log = fs::read_to_string(cloud.path("state/ssh-cert.log"))?;
        has(&log, &["client ended"])?;

        let wrapper = fs::read_to_string(cloud.path("mios-dev"))?;
        has(
            &wrapper,
            &[&format!("bash {} enter", show(&cloud.path(BOOTSTRAP)))],
        )?;
        assert_eq!(mode(&cloud.path("mios-dev")), 0o755);
        assert_eq!(cloud.path("state/preflight.failed").exists(), gb > 0);
        if gb == 0 {
            has(&setup.err, &["pulling"])?;
            soon("the end of the pull", || {
                cloud.path("state/pull.rc").exists()
            })?;
            has(&calls(), &["podman pull "])?;
        } else {
            lacks(&calls(), &["podman pull "])?;
            let status = cloud.run("status").done()?;
            assert_eq!(status.code, 1, "{status:?}");
            has(
                &status.out,
                &["the preflight failed", &format!("{gb} GB needed")],
            )?;
        }
    }
    Ok(())
}

fn built_miosd() -> Check {
    if !root()? {
        return skip("a tailnet node needs root");
    }
    let cloud = Cloud::new();
    cloud.tailscaled();
    let absent = cloud.path("bin/miosd");
    let join = || cloud.run("tailnet").env("MIOS_MIOSD_BIN", &absent);
    // Without cargo nothing is built, and the node is not started either.
    cloud.stub("cargo", "exit 1");
    cloud.stub("rustc", "echo 'host: this-host'");
    join().refused("building miosd failed")?;
    lacks(&cloud.calls(), &["tailscaled "])?;
    cloud.miosd(true);
    for first in [true, false] {
        assert_eq!(join().done()?.code, 1);
        let calls = cloud.calls();
        has(&calls, &["miosd run mios-tailscale-sync --mesh-only "])?;
        // One build serves every later start.
        assert_eq!(calls.contains("cargo build "), first, "{calls}");
    }
    Ok(())
}

fn ssh_certificate() -> Check {
    // (a node runs, ssh_config.d exists, the request is granted)
    for (node, dropins, granted) in [
        (false, true, true),
        (true, true, true),
        (true, false, true),
        (true, true, false),
    ] {
        let cloud = Cloud::new();
        let dropin = cloud.path("ssh_config.d/50-ca.conf");
        if dropins {
            fs::create_dir(cloud.path("ssh_config.d"))?;
        }
        cloud.set(&[(
            "deployment.cloud.ssh.config_dropin",
            dropin.to_str().unwrap().into(),
        )]);
        cloud.stub("ssh", "");
        cloud.stub("ssh-keygen", "");

        let code = i32::from(!granted);
        let client = format!(
            "{LOGS}echo \"$MIOS_VENDOR_TOML $MIOS_HOST_TOML_D\" >> \"$STUB_LOG\"\nexit {code}\n"
        );
        cloud.catalog(&client);
        let sock = cloud
            .write("state/tailscale/x", "")
            .with_file_name("tailscaled.sock");
        let _held = node.then(|| UnixListener::bind(&sock).unwrap());
        let command = cloud
            .run("ssh-cert")
            .env("MIOS_NATIVE_BIN_DIR", cloud.path("native"));
        let keys = cloud.path("state/ssh");
        if !node {
            command.refused("run bootstrap.sh tailnet first")?;
            assert_eq!(cloud.calls(), "");
            continue;
        }
        let done = command.done()?;
        assert_eq!(done.code == 0, granted, "{done:?}");
        let wanted = format!(
            "mios-ssh-ca request --dir {} --socket {}\n{} {}\n",
            show(&keys),
            show(&sock),
            show(&cloud.path(SSOT)),
            show(&sock.with_file_name("mios.d"))
        );
        assert_eq!(cloud.calls(), wanted);
        assert_eq!(mode(&keys), 0o700);
        // Only root can add to the system's ssh_config.
        if granted && dropins && root()? {
            has(
                &fs::read_to_string(&dropin)?,
                &[&format!("\nInclude {}/ssh_config\n", show(&keys))],
            )?;
        } else {
            assert!(!dropin.exists());
            assert_eq!(
                done.err
                    .contains(&format!("use ssh -F {}/ssh_config", show(&keys))),
                granted
            );
        }
    }
    Ok(())
}

fn overlay_settings() -> Check {
    let cloud = Cloud::new();
    let overlay: toml::Table = cloud.run("overlay").ok()?.parse()?;
    assert_eq!(
        Some(&overlay),
        setting(&["deployment", "cloud", "overlay"]).as_table()
    );
    // (section, key, shipped, in the cloud)
    let rows = [
        ("ai", "firstboot_pulls", "true", "false"),
        ("desktop", "runtime_installs", "true", "false"),
        ("blade", "type", "hybrid", "headless"),
        ("tailscale", "mode", "kernel", "userspace"),
        ("tailscale", "advertise_exit_node", "true", "true"),
        ("tailscale", "socks5_server", "", "127.0.0.1:1055"),
    ];
    for (section, key, shipped, _) in rows {
        assert_eq!(cloud.get(section, key)?, shipped, "{section}.{key}");
    }
    cloud.overlay()?;
    for (section, key, _, overlaid) in rows {
        assert_eq!(cloud.get(section, key)?, overlaid, "{section}.{key}");
    }
    assert_eq!(cloud.get("tailscale", "shields_up")?, "true");
    Ok(())
}

fn first_boot() -> Check {
    let shipped = want(&["ai", "heavy_engine"]);
    for engine in ["vllm", "auto", "llamacpp", "llamacpp-vulkan", shipped] {
        let cloud = Cloud::new();
        let (out, calls) = ai_firstboot(&cloud, engine, false)?;
        has(
            &calls,
            &[
                "fetch ",
                "pull docker.io/example/inference:latest",
                "systemctl restart mios-llm-light",
            ],
        )?;
        lacks(&calls, &["pull localhost/", "mios-agent-pipe"])?;
        // Only these engines read a snapshot; a stale bake setting must not download one.
        let snapshot = ["vllm", "sglang"].contains(&engine);
        assert_eq!(
            calls.contains("snapshot - example/model"),
            snapshot,
            "{engine}: {calls}"
        );
        assert_eq!(
            out.contains("Fetching vLLM model weights"),
            snapshot,
            "{engine}"
        );
        has(&out, &["ggufs=ok"])?;
        // The timer's next try provisions nothing and must leave the lanes up.
        lacks(
            &ai_firstboot(&cloud, engine, false)?.1,
            &["systemctl restart", "daemon-reload"],
        )?;
    }
    let cloud = Cloud::new();
    let (out, calls) = ai_firstboot(&cloud, shipped, true)?;
    has(
        &out,
        &["verified model provisioning incomplete", "ggufs=missing"],
    )?;
    lacks(&calls, &["restart mios-llm-light"])?;

    cloud.overlay()?;
    let (out, calls) = ai_firstboot(&cloud, "vllm", false)?;
    has(&out, &["[ai].firstboot_pulls is false"])?;
    lacks(&calls, &["fetch ", "snapshot", "pull docker.io"])
}

fn fetchers() -> Check {
    // Undeclared, these keys would silently mean the fetchers' built-in defaults.
    assert!(setting(&["ai", "firstboot_pulls"]).is_bool());
    assert!(setting(&["ai", "firstboot_bound_images"]).is_array());
    for (tool, marker) in [
        ("mios-models-firstboot", ".models-firstboot-done-v2"),
        (
            "mios-bound-images-firstboot",
            ".bound-images-firstboot-done",
        ),
    ] {
        let cloud = Cloud::new();
        cloud.stub("curl", "exit 22");
        cloud.stub(
            "podman",
            "case $1 in pull) : > \"$STUB_LOG.held\" ;; image) test -e \"$STUB_LOG.held\" ;; esac",
        );
        cloud.set(&[
            (
                "llamacpp.models_dir",
                cloud.path("models").to_str().unwrap().into(),
            ),
            ("llamacpp.bake_models", "t.gguf=example/repo:t.gguf".into()),
        ]);
        cloud.write(
                "etc/mios/mios.d/20-operator.toml",
                "[ai]\nfirstboot_models = []\nfirstboot_bound_images = [{ image = \"registry.invalid/operator:current\" }]\n",
            );
        let fetch = || {
            cloud
                .env(miosd(tool))
                .env("MIOS_VENDOR_TOML", cloud.path(SSOT))
                .env("MIOS_HOST_TOML", cloud.path("etc/mios/mios.toml"))
                .env("MIOS_HOST_TOML_D", cloud.path("etc/mios/mios.d"))
                .env("MIOS_HF_ENDPOINT", "https://huggingface.co")
                .env("MIOS_MODELS_STATE_DIR", cloud.path("var"))
                .env("MIOS_BOUND_IMAGES_STATE_DIR", cloud.path("var"))
                .ok()
        };
        let out = fetch()?;
        let calls = cloud.calls();
        let models = tool.starts_with("mios-models");
        let wanted = if models {
            "/api/models/example/repo/"
        } else {
            "podman pull registry.invalid/operator:current"
        };
        has(&calls, &[wanted]).map_err(|e| format!("{e}\n{calls}{out}"))?;
        assert_eq!(
            calls.matches("podman pull").count(),
            usize::from(!models),
            "{calls}"
        );
        assert_eq!(
            cloud.path("var").join(marker).is_file(),
            !models,
            "{tool}: {out}"
        );
        if !models {
            // Once complete, a later boot asks the container runtime for nothing.
            has(&fetch()?, &["already completed"])?;
            assert_eq!(cloud.calls(), "", "{tool}");
        }

        fs::remove_dir_all(cloud.path("var")).ok();
        cloud.overlay()?;
        has(&fetch()?, &["[ai].firstboot_pulls is false"])?;
        assert_eq!(cloud.calls(), "", "{tool}");
        assert!(!cloud.path("var").join(marker).exists());
    }
    Ok(())
}

fn apps() -> Check {
    let shipped = want(&["field", "mirrors", "flatpak_dir"]);
    // (mirror status, its folder, where it is, whether it is used)
    for (status, folder, place, used) in [
        ("", shipped, "", false),
        ("ok", shipped, "own volume", true),
        ("ok", "apps", "own volume", true),
        ("skipped", shipped, "own volume", false),
        ("ok", shipped, "one drive", true),
        ("", shipped, "one drive", false),
        ("", shipped, "cloud", false),
    ] {
        let cloud = Cloud::new();
        let volume = cloud.path("ventoy");
        fs::create_dir(&volume)?;
        let data = cloud.path("ventoy/MiOS-Data");
        let mirror = data.join(folder).join(".ostree/repo");
        if !status.is_empty() {
            fs::create_dir_all(&mirror)?;
            write(
                &data.join("manifest.json"),
                &format!(r#"{{"mirrors": {{"flatpak": {{"status": "{status}"}}}}}}"#),
            );
        }
        cloud.set(&[("field.mirrors.flatpak_dir", folder.into())]);
        if place == "cloud" {
            cloud.overlay()?;
        }
        cloud.write("apps", "MIOS_DESKTOP_FLATPAKS=org.example.App\n");
        cloud.stub("flatpak", "case $1 in remote-list) echo flathub ;; esac");
        stand_in(&cloud.path("bin"), "logger", "#!/bin/sh\n");
        cloud.stub("blkid", "exit 2");
        let mounted = if place == "one drive" {
            volume.to_str().unwrap()
        } else {
            ""
        };
        cloud.stub(
            "findmnt",
            &format!("case \"$*\" in *-S*) ;; *) echo /; echo '{mounted}' ;; esac"),
        );
        let script = cloud.script(
            "usr/libexec/mios-flatpak-install",
            &[
                ("/usr/lib/mios/userenv.sh", "apps"),
                ("/usr/share/mios/flatpak-list", "none"),
                ("/var/lib/mios", "var"),
            ],
        )?;
        let mut command = cloud.env(run(script));
        if place == "own volume" {
            command = command.env("MIOS_DATA_MP", &data);
        }
        let out = command.ok()?;
        let calls = cloud.calls();
        if place == "cloud" {
            has(&out, &["[desktop].runtime_installs is false"])?;
            lacks(&calls, &["flatpak "])?;
            continue;
        }
        let from = if used {
            format!("--sideload-repo={} ", show(&mirror))
        } else {
            String::new()
        };
        let wanted = format!("flatpak install --system --noninteractive --or-update -y {from}flathub org.example.App\n");
        has(&calls, &[&wanted])
            .map_err(|e| format!("{status} {folder} {place}: {e}\n{calls}{out}"))?;
        assert_eq!(out.contains("not marked ok"), status == "skipped", "{out}");
    }
    Ok(())
}

fn gce_node() -> Check {
    assert_eq!(gce("image_project"), "fedora-coreos-cloud");
    assert!(gce("image_family").starts_with("fedora-coreos-"));
    assert!(setting(&["deployment", "cloud", "gce"])
        .get("container")
        .is_none());
    let cloud = Cloud::new();
    let doc = ignition(&cloud, &[])?;
    // The node boots MiOS; it never runs it in a container.
    lacks(
        &doc.to_string(),
        &["startup-script", "podman", "apt-get", "ubuntu"],
    )?;
    assert_eq!(
        doc["ignition"],
        serde_json::json!({"version": gce("ignition_version")})
    );
    assert_eq!(
        named(&doc["storage"]["files"], REBASE).unwrap()["mode"],
        0o755
    );
    let units = &doc["systemd"]["units"];
    let unit = |name: &str| named(units, name).unwrap();
    assert_eq!(unit("mios-cloud-rebase.service")["enabled"], true);
    let rebase = unit("mios-cloud-rebase.service")["contents"]
        .as_str()
        .unwrap();
    let once = format!("!{}", gce("rebase_stamp"));
    assert_eq!(unit_values(rebase, "Unit", "ConditionPathExists"), [once]);
    assert_eq!(
        unit_values(rebase, "Unit", "After"),
        ["network-online.target"]
    );
    assert_eq!(
        unit_values(rebase, "Service", "ExecStart"),
        [format!("/bin/bash {REBASE}")]
    );
    assert_eq!(
        *unit("zincati.service"),
        serde_json::json!({"name": "zincati.service", "mask": true})
    );
    has(
        unit("mios-cloud-report.service")["contents"]
            .as_str()
            .unwrap(),
        &["bootc status", "StandardOutput=journal+console"],
    )?;

    // The rendered script, with only stand-ins and these host tools on PATH.
    let image = want(&["image", "ref"]);
    let stamp = cloud.path("rebased");
    let script = moved(
        body(&doc, REBASE),
        cloud.dir.path(),
        &[(gce("rebase_stamp"), "rebased")],
    )?;
    fs::create_dir_all(cloud.path("tools"))?;
    for name in ["bash", "sh", "dirname", "install"] {
        symlink(found(name), cloud.path("tools").join(name))?;
    }
    for (bootc, ostree, switched_by) in [
        (Some(0), 0, Some(format!("bootc switch {image}\n"))),
        (
            Some(1),
            0,
            Some(format!(
                "rpm-ostree rebase ostree-unverified-registry:{image}\n"
            )),
        ),
        (
            None,
            0,
            Some(format!(
                "rpm-ostree rebase ostree-unverified-registry:{image}\n"
            )),
        ),
        (None, 1, None),
    ] {
        fs::remove_file(&stamp).ok();
        fs::remove_dir_all(cloud.path("bin")).ok();
        cloud.stub("systemctl", "");
        cloud.stub("rpm-ostree", &format!("exit {ostree}"));
        if let Some(code) = bootc {
            cloud.stub("bootc", &format!("exit {code}"));
        }
        let path = format!(
            "{}:{}",
            show(&cloud.path("bin")),
            show(&cloud.path("tools"))
        );
        let done = cloud
            .env(run(found("bash")).args(["-c", &script]))
            .env("PATH", path)
            .done()?;
        let calls = cloud.calls();
        let label = format!("bootc {bootc:?}, rpm-ostree {ostree}: {done:?}\n{calls}");
        assert_eq!(done.code == 0, switched_by.is_some(), "{label}");
        assert_eq!(
            calls.contains("systemctl reboot"),
            switched_by.is_some(),
            "{label}"
        );
        assert_eq!(calls.contains("rpm-ostree"), bootc != Some(0), "{label}");
        // Without the stamp a failed switch is tried again.
        assert_eq!(
            fs::read_to_string(&stamp).ok(),
            switched_by.is_some().then(|| format!("{image}\n")),
            "{label}"
        );
        assert!(calls.contains(&switched_by.unwrap_or_default()), "{label}");
    }
    Ok(())
}

fn gce_keys() -> Check {
    const PUBLIC: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAID7YQhhJamADFnQC48a test@gce";
    const TAILNET: &str = "tskey-auth-kTESTONLY0CNTRL-0123456789abcdefTESTONLY";
    let cloud = Cloud::new();
    let private = |content: &str, mode: u32| {
        let path = cloud.write("tailnet-key", content);
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path.display().to_string()
    };
    let keys = cloud
        .write("keys", &format!("# the coordinator\n{PUBLIC}\n"))
        .display()
        .to_string();
    let key_file = private(&format!("{TAILNET}\n"), 0o600);
    let (node_key, dropin, cleanup) = (
        gce("node_auth_key_file"),
        gce("dropin"),
        "mios-cloud-authkey-cleanup.service",
    );

    let bare = ignition(&cloud, &[])?;
    assert_eq!(
        bare["passwd"]["users"],
        serde_json::json!([{"name": gce("ssh_user")}])
    );
    assert!(named(&bare["storage"]["files"], node_key).is_none());
    assert!(named(&bare["systemd"]["units"], cleanup).is_none());
    lacks(body(&bare, dropin), &["auth_key_file"])?;
    has(body(&bare, REBASE), &["PULL_SECRET=''\n"])?;

    let doc = ignition(
        &cloud,
        &[
            ("SSH_AUTHORIZED_KEYS_FILE", &keys),
            ("TAILSCALE_AUTH_KEY_FILE", &key_file),
            ("PULL_SECRET", "mios-ghcr-auth"),
        ],
    )?;
    assert_eq!(
        doc["passwd"]["users"],
        serde_json::json!([{"name": gce("ssh_user"), "sshAuthorizedKeys": [PUBLIC]}])
    );
    let holders = doc["storage"]["files"].as_array().unwrap().iter();
    let holders: Vec<_> = holders
        .filter(|file| str(&file["text"]).contains(TAILNET))
        .collect();
    assert_eq!(holders.len(), 1);
    assert_eq!(
        (&holders[0]["path"], &holders[0]["mode"]),
        (&node_key.into(), &0o600.into())
    );
    assert_eq!(holders[0]["text"], format!("{TAILNET}\n"));
    let folder = Path::new(node_key).parent().unwrap().to_str().unwrap();
    assert_eq!(
        named(&doc["storage"]["directories"], folder).unwrap()["mode"],
        0o700
    );
    let layered: toml::Table = body(&doc, dropin).parse()?;
    assert_eq!(
        layered["tailscale"]["auth_key_file"].as_str(),
        Some(node_key)
    );
    let unit = named(&doc["systemd"]["units"], cleanup).unwrap();
    assert_eq!(unit["enabled"], true);
    let unit = str(&unit["contents"]);
    assert_eq!(
        unit_values(unit, "Install", "WantedBy"),
        ["mios-tailscale-sync.service"]
    );
    has(unit, &[&format!("rm -f -- {node_key}"), "BackendState"])?;
    // The registry login comes from Secret Manager, its token on stdin and never in argv.
    let authfile = format!("AUTH_FILE={}\n", gce("auth_file"));
    has(
        body(&doc, REBASE),
        &[
            "PULL_SECRET=mios-ghcr-auth\n",
            "secretmanager.googleapis.com",
            &authfile,
            "-H @- ",
        ],
    )?;

    // The node's own drop-in sorts after the cloud overlay and wins over it.
    let shared = want(&["deployment", "cloud", "dropin"]);
    assert!(Path::new(shared).file_name() < Path::new(dropin).file_name());
    cloud.write(&shared[1..], body(&bare, shared));
    assert_eq!(cloud.get("tailscale", "mode")?, "userspace");
    cloud.write(&dropin[1..], body(&bare, dropin));
    for (section, key, value) in [
        ("tailscale", "mode", "kernel"),
        ("tailscale", "shields_up", "false"),
        ("tailscale.auth_key_mint", "enabled", "false"),
        ("blade", "type", "headless"),
    ] {
        assert_eq!(cloud.get(section, key)?, value, "{section}.{key}");
    }

    let refused = |name: &str, value: &str, why: &str| {
        with(cloud.run("gce-ignition"), &[(name, value)]).refused(why)
    };
    cloud.write("keys", &format!("{PUBLIC}\nnot a key\n"));
    refused("SSH_AUTHORIZED_KEYS_FILE", &keys, "not a public key")?;
    refused(
        "TAILSCALE_AUTH_KEY_FILE",
        &private("tskey-ok\n", 0o644),
        "must be mode 0600",
    )?;
    refused(
        "TAILSCALE_AUTH_KEY_FILE",
        &private("hunter2\n", 0o600),
        "one tskey- pre-auth key",
    )?;
    refused("PULL_SECRET", "a/b;rm", "not a Secret Manager secret id")?;
    Ok(())
}

fn gce_up() -> Check {
    const TAILNET: &str = "tskey-auth-kTESTONLY0CNTRL-0123456789abcdefTESTONLY";
    let cloud = Cloud::new();
    cloud.stub(
        "gcloud",
        "for a; do case $a in user-data=*) cp \"${a#*=}\" \"$STUB_LOG.ign\" ;; esac; done",
    );
    let key = cloud.write("tailnet-key", TAILNET);
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600))?;
    let done = with(
        cloud.run("gce-up"),
        &[("TAILSCALE_AUTH_KEY_FILE", key.to_str().unwrap())],
    )
    .done()?;
    assert_eq!(done.code, 0, "{done:?}");
    let call = cloud.calls();
    let disk = setting(&["deployment", "cloud", "gce", "boot_disk_gb"]);
    let wanted = format!("gcloud compute instances create {} --zone {} --machine-type {} --boot-disk-size {disk}GB --boot-disk-type {} --image-family {} --image-project {} --metadata-from-file user-data=", gce("instance"), gce("zone"), gce("machine_type"), gce("boot_disk_type"), gce("image_family"), gce("image_project"));
    let user_data = call
        .strip_prefix(&wanted)
        .ok_or_else(|| format!("{call}\nexpected {wanted}"))?;
    lacks(&call, &["--scopes"])?;
    lacks(&format!("{call}{}{}", done.out, done.err), &[TAILNET])?;
    has(
        &fs::read_to_string(cloud.path("calls.ign"))?,
        &[gce("node_auth_key_file")],
    )?;
    assert!(
        !Path::new(user_data.trim()).exists(),
        "the rendered config with the key stays behind"
    );

    with(cloud.run("gce-up"), &[("PULL_SECRET", "mios-ghcr-auth")]).ok()?;
    has(&cloud.calls(), &["--scopes cloud-platform"])?;

    let need = 2 * setting(&["deployment", "cloud", "min_free_gb"])
        .as_integer()
        .unwrap();
    with(
        cloud.run("gce-up"),
        &[("BOOT_DISK_GB", &(need - 1).to_string())],
    )
    .refused(&format!("below the {need} GB"))?;
    assert_eq!(cloud.calls(), "");
    with(cloud.run("gce-up"), &[("BOOT_DISK_GB", &need.to_string())]).ok()?;
    has(&cloud.calls(), &[&format!("--boot-disk-size {need}GB")])
}

fn getter_choice() -> Check {
    let by_root = |getter: &Path, root: &Path| {
        run(getter)
            .args(["--vendor", "probe", "value"])
            .env("MIOS_ROOT", root)
            .env("MIOS_NATIVE_BIN_DIR", "")
            .ok()
    };
    let (dir, ask) = getter();
    let at = |path: &str| dir.path().join(path);
    let says = |root: &Path, catalog: &str, word: &str| -> Check {
        assert_eq!(ask(root, catalog).ok()?.trim(), word);
        Ok(())
    };
    // A checkout uses its own release build, then its debug build, then the installed program.
    let builds = "tools/native/target";
    for (place, word) in [
        ("release", "release"),
        ("debug", "debug"),
        ("../../../chosen", "chosen"),
    ] {
        fs::create_dir_all(at(builds).join(place))?;
        answers(&at(builds).join(place), word);
    }
    let catalog = show(&at("chosen"));
    says(dir.path(), &catalog, "chosen")?;
    says(dir.path(), "", "release")?;
    fs::remove_file(at(builds).join("release/mios-toml-get"))?;
    says(dir.path(), "", "debug")?;
    // MIOS_ROOT names the checkout when MIOS_TOML_ROOT does not.
    let other = at("other");
    answers(&other.join("tools/native/target/release"), "other");
    assert_eq!(by_root(&at(GETTER), &other)?.trim(), "other");
    let both = ask(dir.path(), "").env("MIOS_ROOT", &other);
    assert_eq!(both.ok()?.trim(), "debug");

    // A chosen catalog that cannot answer is an error.
    let chosen = at("chosen/mios-toml-get");
    fs::remove_file(&chosen)?;
    let refused = |why: &str| -> Check {
        lacks(
            &ask(dir.path(), &catalog).refused(why)?,
            &["debug", "selected-source"],
        )
    };
    refused("configured native getter is missing")?;
    write(&chosen, "not executable");
    refused("configured native getter is missing, not executable")?;
    fs::remove_file(&chosen)?;
    symlink(at(GETTER), &chosen)?;
    refused("recursive")?;
    fs::remove_file(&chosen)?;
    stand_in(
        &at("chosen"),
        "mios-toml-get",
        "\x7fELFnot-a-real-executable",
    );
    refused("configured native getter could not be executed")?;

    // On the system root the installed program comes first, unless it is this very script.
    let (dir, _) = getter();
    let at = |path: &str| dir.path().join(path);
    let system = text(GETTER).replace("\"/usr/", &format!("\"{}/usr/", dir.path().display()));
    let system = system.replace(
        "== os.path.sep",
        &format!("== os.path.realpath({:?})", dir.path()),
    );
    stand_in(dir.path(), GETTER, &system);
    answers(&at("usr/bin"), "installed");
    answers(&at(builds).join("release"), "release");
    symlink(dir.path(), at("alias"))?;
    for root in [dir.path(), &at("alias")] {
        says(root, "", "installed")?;
    }
    assert_eq!(by_root(&at(GETTER), dir.path())?.trim(), "installed");
    fs::remove_file(at("usr/bin/mios-toml-get"))?;
    symlink(at(GETTER), at("usr/bin/mios-toml-get"))?;
    says(dir.path(), "", "release")?;
    assert_eq!(by_root(&at(GETTER), dir.path())?.trim(), "release");
    Ok(())
}

fn getter_staged() -> Check {
    let ssot = block(text(BOOTSTRAP), "ssot() {", "}");
    let script = format!("set -euo pipefail\ndie() {{ echo \"$*\" >&2; exit 1; }}\n{ssot}\nssot --vendor probe value");
    let (dir, _) = getter();
    let at = |path: &str| dir.path().join(path);
    let ask = |helper: &Path| {
        run("bash")
            .args(["-c", &script])
            .env("ROOT", dir.path())
            .env("MIOS_NATIVE_BIN_DIR", "")
            .env("MIOS_TOML_GET", helper)
    };
    // The Python script runs by its own first line, a compiled program as itself.
    assert_eq!(ask(&at(GETTER)).ok()?, "selected-source\n");
    assert_eq!(&fs::read(found("echo"))?[..4], b"\x7fELF");
    assert_eq!(ask(&found("echo")).ok()?, "--vendor probe value\n");
    ask(&at("missing")).refused("getter must be staged")?;

    for name in ["cosign", "curl", "skopeo"] {
        stand_in(&at("bin"), name, &format!("{LOGS}exit 1\n"));
    }
    run("bash")
        .args(["automation/49-cosign-policy.sh"])
        .env("MIOS_TOML_GET", at("missing"))
        .env("STUB_LOG", at("calls"))
        .path_first(&at("bin"))
        .refused("getter must be staged before signing-policy work")?;
    assert!(
        !at("calls").exists(),
        "work began before the getter was proven"
    );

    let image = text("Containerfile");
    let at = |step: &str| image.find(step).ok_or_else(|| format!("no {step}"));
    let copied = at("COPY --from=rust-builder /out/usr/ /usr/")?;
    assert!(copied < at("bash /tmp/build/automation/55-native-build.sh --toolchain")?);
    assert!(copied < at("CTX=/tmp/build ")?);
    let tools = setting(&["build", "native", "categories", "cli", "binaries"])
        .as_array()
        .unwrap();
    assert!(tools.contains(&"mios-toml-get".into()));
    let interpreted = regex::Regex::new(r#"python3\s+["'][^\n]*mios-toml-get"#)?;
    for path in files(r"^(automation|tools|\.devcontainer)/.*\.sh$") {
        // boot-mios-systems.sh asks the script of its own checkout, which is always Python.
        let own = path.ends_with("/boot-mios-systems.sh");
        assert!(own || !interpreted.is_match(text(path)), "{path}");
    }
    Ok(())
}

fn workspace_sync() -> Check {
    let dir = tempfile::tempdir()?;
    let at = |path: &str| dir.path().join(path);
    let git = |args: &str| {
        let who = "-c user.name=seed -c user.email=seed@localhost -c commit.gpgsign=false -c init.defaultBranch=main ";
        run("git")
            .args((who.to_owned() + args).split(' '))
            .dir(dir.path())
            .ok()
    };
    let mut user = format!("[identity]\nfullname = \"Dry Run\"\nemail = \"dry-run@localhost\"\n[workspace]\nroot = {:?}\n[urls]\n", at("ws"));
    let names = repositories();
    for (name, key) in names
        .iter()
        .zip(["repo", "bootstrap_repo", "dev_loop_repo", "micro_repo"])
    {
        git(&format!("init -q --bare remotes/{name}"))?;
        git(&format!("init -q seeds/{name}"))?;
        write(&at("seeds").join(name).join("README"), "one\n");
        git(&format!("-C seeds/{name} add README"))?;
        git(&format!("-C seeds/{name} commit -q -m one"))?;
        git(&format!(
            "-C seeds/{name} push -q ../../remotes/{name} main"
        ))?;
        user += &format!("{key} = \"file://{}\"\n", show(&at("remotes").join(name)));
    }
    write(&at("user.toml"), &user);
    write(&at("ssot").join(SSOT), text(SSOT));
    let program = miosd_path()?;
    let workspace = |args: &str| {
        let tool = run(&program).args(["workspace", "--root", at("ssot").to_str().unwrap()]);
        tool.args(args.split(' '))
            .env("MIOS_USER_TOML", at("user.toml"))
    };
    let sync = || -> Got<Vec<String>> {
        let report: Value = serde_json::from_str(&workspace("sync --json").ok()?)?;
        let names = column(&report["repos"], "name").into_iter();
        let states = names.zip(column(&report["repos"], "state"));
        Ok(states
            .map(|(name, state)| format!("{name} {state}"))
            .collect())
    };
    let cloned: Vec<_> = names.iter().map(|name| format!("{name} cloned")).collect();
    assert_eq!(sync()?, cloned);
    for name in &names {
        assert_eq!(
            git(&format!("-C ws/{name} config --local user.name"))?,
            "Dry Run\n"
        );
        assert_eq!(
            git(&format!("-C ws/{name} config --local commit.gpgsign"))?,
            "false\n"
        );
    }
    let file = at("ws").join(want(&["workspace", "code_workspace"]));
    let file: Value = serde_json::from_str(&fs::read_to_string(file)?)?;
    let folders = column(&file["folders"], "path");
    assert_eq!(folders, names);

    write(&at("seeds/mios-micro/README"), "two\n");
    git("-C seeds/mios-micro commit -q -am two")?;
    git("-C seeds/mios-micro push -q ../../remotes/mios-micro main")?;
    write(&at("ws/mios-bootstrap/README"), "local\n");
    let states = sync()?.join(", ");
    has(
        &states,
        &["mios-micro fast-forwarded", "mios-bootstrap kept"],
    )?;
    assert_eq!(fs::read_to_string(at("ws/mios-micro/README"))?, "two\n");
    assert_eq!(
        fs::read_to_string(at("ws/mios-bootstrap/README"))?,
        "local\n"
    );

    write(&at("user.toml"), "[workspace]\nrepos = [{ name = \"other\", url = \"https://example.invalid/other.git\" }]\n");
    workspace("plan").refused("never a literal")?;
    Ok(())
}

fn repo_overlay() -> Check {
    let namespace = || {
        let own = if root().is_ok_and(|root| root) {
            ""
        } else {
            "-r"
        };
        run("unshare").args([own, "-m"].into_iter().filter(|arg| !arg.is_empty()))
    };
    if !installed("unshare")
        || namespace()
            .args(["mount", "-t", "tmpfs", "none", "/mnt"])
            .done()?
            .code
            != 0
    {
        return skip("this machine lets no test mount anything");
    }
    let dir = tempfile::tempdir()?;
    let at = |path: &str| dir.path().join(path);
    for (path, content) in [
        ("usr/share/mios/mios.toml", "# own\n"),
        ("usr/lib/mios/mios.d/90-stale.toml", "# stale\n"),
        ("etc/resolv.conf", ""),
        ("etc/passwd", "own passwd\n"),
        ("etc/sudoers.d/own", "own sudoers.d/own\n"),
        ("runtime/resolv.conf", "own resolv.conf\n"),
        ("workspaces/MiOS/etc/tmux.conf", "repo\n"),
        ("workspaces/MiOS/etc/passwd", "repo\n"),
        ("workspaces/MiOS/etc/resolv.conf", "repo\n"),
        ("workspaces/MiOS/etc/sudoers.d/repo", "repo\n"),
        (
            "workspaces/MiOS/usr/lib/mios/mios.d/10-repo.toml",
            "# repo\n",
        ),
        ("workspaces/MiOS/usr/share/mios/mios.toml", text(SSOT)),
        ("ssot/usr/share/mios/mios.toml", text(SSOT)),
        ("test.sh", OVERLAY),
    ] {
        write(&at("root").join(path), content);
    }
    let checkout = at("root/workspaces");
    let before = contents(&checkout)?;
    // A root folder with the host's programs and nothing else of it.
    let enter = r#"
cd "$1" && mount --bind root root && cd root && mkdir -p bin lib lib64 proc dev run tmp host
for d in bin lib lib64; do [ ! -d "/$d" ] || mount --bind "/$d" "$d" || exit 9; done
mount --rbind /proc proc && mount --rbind /dev dev && mount -t tmpfs none run && mount --bind "$2" host &&
mount --bind runtime/resolv.conf etc/resolv.conf || exit 9
exec chroot . /bin/sh /test.sh"#;
    let program = miosd_path()?;
    let done = namespace()
        .args(["sh", "-c", enter, "sh"])
        .args([dir.path(), program.parent().unwrap()])
        .env(
            "MIOSD",
            Path::new("/host").join(program.file_name().unwrap()),
        )
        .env("PATH", "/bin:/usr/bin:/usr/sbin:/sbin")
        .env("container", "test")
        .env("MIOS_USER_TOML", "/none")
        .limit(600)
        .done()?;
    assert!(done.out == "finished\n", "{done:?}");
    // Only what the script wrote on purpose may differ: one edit and two new files.
    let after = contents(&checkout)?;
    let mut changed: Vec<_> = before.keys().chain(after.keys()).collect();
    changed.retain(|path| before.get(*path) != after.get(*path));
    changed.sort();
    changed.dedup();
    let [edited, late, new] = [
        "MiOS/etc/tmux.conf",
        "MiOS/usr/share/mios/late",
        "MiOS/usr/share/mios/new",
    ];
    assert_eq!(changed, [edited, late, new]);
    assert_eq!(
        after[edited],
        (before[edited].0, b"repo\nedited\n".to_vec())
    );
    assert_eq!(
        (&after[late].1[..], &after[new].1[..]),
        (&b"late\n"[..], &b"after\n"[..])
    );
    assert!(!before.contains_key(late) && !before.contains_key(new));
    Ok(())
}

/// Every file, link and device below a folder, with its type and mode and what it holds.
fn contents(dir: &Path) -> Got<BTreeMap<String, (u32, Vec<u8>)>> {
    let find = run("find").args([dir.to_str().unwrap(), "!", "-type", "d", "-printf", "%P\n"]);
    let mut all = BTreeMap::new();
    for name in find.ok()?.lines() {
        let path = dir.join(name);
        let about = fs::symlink_metadata(&path)?;
        let holds = if about.is_symlink() {
            show(&fs::read_link(&path)?).into_bytes()
        } else if about.is_file() {
            fs::read(&path)?
        } else {
            about.rdev().to_string().into_bytes()
        };
        all.insert(name.to_owned(), (about.mode(), holds));
    }
    Ok(all)
}

const CASES: &[Case] = &[
    (
        "the Debian bundle installs only pinned and checksummed files",
        debian_pins,
    ),
    (
        "the Debian bundle never replaces or removes a file of the user",
        debian_keeps_user_files,
    ),
    (
        "the war room starts tmux and the IDE starts code-server, each with only its own arguments",
        entrypoints,
    ),
    (
        "the local dev container and the workspace file follow mios.toml",
        local_dev_container,
    ),
    (
        "the Codespace starts the core image, its hook and one fresh terminal",
        codespace_profile,
    ),
    (
        "the Codespace hooks run only there, and prove the shared base before installing",
        codespace_hooks,
    ),
    (
        "the Codespace serves the mounted checkout and clones only missing neighbours",
        codespace_checkouts,
    ),
    (
        "the cloud scripts parse and name no image themselves",
        cloud_scripts,
    ),
    (
        "the hosted sandbox setup is the named script, and its check misses no tool",
        agent_environment,
    ),
    (
        "the preflight picks the image the container store can hold",
        preflight,
    ),
    (
        "the cloud session setup leaves mios-dev there even when no image fits",
        session_setup,
    ),
    (
        "a cloud host without miosd builds one for its tailnet node, once",
        built_miosd,
    ),
    (
        "a cloud host asks for its SSH certificate over the tailnet node's socket",
        ssh_certificate,
    ),
    (
        "the cloud overlay is mios.toml's own and wins over the shipped settings",
        overlay_settings,
    ),
    (
        "first boot fetches what the engine serves, and nothing on a cloud host",
        first_boot,
    ),
    (
        "the model and image fetchers follow the host's settings",
        fetchers,
    ),
    (
        "apps install from a proven offline mirror, else from the remote, and not on a cloud host",
        apps,
    ),
    (
        "a Compute Engine node boots CoreOS and switches itself to the MiOS image",
        gce_node,
    ),
    (
        "a Compute Engine node gets the given keys, each only where it belongs",
        gce_keys,
    ),
    (
        "gce-up creates a CoreOS machine with room for two images and shows no key",
        gce_up,
    ),
    (
        "the settings getter runs the chosen program and falls back to no other",
        getter_choice,
    ),
    (
        "the cloud setup and the build run the staged getter itself, and stop without one",
        getter_staged,
    ),
    (
        "workspace sync clones every repository with the operator's identity and keeps local edits",
        workspace_sync,
    ),
    (
        "the repo overlay shows the checkout, keeps writes out of it and goes away without a trace",
        repo_overlay,
    ),
];
#[test]
fn cloud() {
    table(CASES);
}
