// AI-hint: Tests of the development image, its accounts and the bundled agent installs, as one table of cases.
// AI-related: automation/72-hermes-agent.sh, .devcontainer/Containerfile, .devcontainer/boot-mios-systems.sh, .devcontainer/cloud-shell/bootstrap.sh, tools/lib/ci-runtime.sh, src/mios-rs/mios-gate/src/port/ci_suites.rs
use crate::support::*;
use std::{
    collections::BTreeSet,
    fs,
    net::TcpListener,
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

const STAGE: &str = "automation/72-hermes-agent.sh";
const DEV: &str = ".devcontainer/Containerfile";
const BOOT: &str = ".devcontainer/boot-mios-systems.sh";
const SETUP: &str = ".devcontainer/setup-devcontainer.sh";
const TOML_GET: &str = "usr/libexec/mios/mios-toml-get";
const INIT: [&str; 2] = ["hermes_cli/__init__.py", "gateway/__init__.py"];

/// The part of a file from `start` up to `end`.
fn part<'a>(whole: &'a str, start: &str, end: &str) -> &'a str {
    let from = whole.find(start).unwrap_or_else(|| panic!("no {start}"));
    let rest = &whole[from..];
    &rest[..rest.find(end).unwrap_or_else(|| panic!("no {end}"))]
}
fn sha(path: &Path) -> String {
    run("sha256sum").args([path]).ok().unwrap()[..64].to_owned()
}

/// A temporary folder; its `bin` comes first on the PATH of what runs in it.
struct Room(tempfile::TempDir);
impl Room {
    fn new() -> Room {
        Room(tempfile::tempdir().unwrap())
    }
    fn at(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }
    /// `at` as text.
    fn name(&self, path: &str) -> String {
        self.at(path).to_str().unwrap().to_owned()
    }
    fn put(&self, path: &str, content: &str) {
        write(&self.at(path), content);
    }
    fn tool(&self, path: &str, script: &str) {
        stand_in(self.0.path(), path, script);
    }
    /// A file's text, empty when there is none.
    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.at(path)).unwrap_or_default()
    }
    fn has(&self, path: &str) -> bool {
        self.at(path).symlink_metadata().is_ok()
    }
    fn bash(&self, script: &str) -> Run {
        let run = run("bash").args(["-euo", "pipefail", "-c", script]);
        run.path_first(&self.at("bin")).env("BOX", self.0.path())
    }
    fn git(&self, folder: &str, args: &str) -> String {
        let me = "-c user.name=MiOS -c user.email=mios@example.invalid";
        let git = self.bash(&format!("git {me} {args}"));
        let out = git.dir(&self.at(folder)).ok().unwrap();
        out.trim().to_owned()
    }
    /// Makes a folder a repository with one commit, and names it.
    fn commit(&self, folder: &str) -> String {
        for step in ["init -q", "add -A", "commit -qm fixture"] {
            self.git(folder, step);
        }
        self.git(folder, "rev-parse HEAD")
    }
}

// ---- the agent install, automation/72-hermes-agent.sh ----

const VENDOR: &str = "agents/persistent source";
/// The version is the case's own, so the machine's Python does not decide the outcome.
const VENV_PYTHON: &str = "#!/usr/bin/env python3
import os, sys
sys.argv = sys.argv[1:]
sys.version_info = (3, int(os.environ['MINOR']))
exec(sys.stdin.read())
";
const VENV_PIP: &str = r#"#!/bin/bash
[[ "$*" != *setuptools* ]] || exit 0
printf '%s|' "$@" >> "$BOX/pip.log"; echo >> "$BOX/pip.log"
[ "$(wc -l < "$BOX/pip.log")" -gt "$PIP_FAILS" ]
"#;
const MAKE_VENV: &str = r#"#!/bin/sh
[ "$1" = -m ] || exit 0
mkdir -p "$3/bin"; cp "$BOX/venv/pip" "$3/bin/pip"; cp "$BOX/venv/python" "$3/bin/python3.13"
"#;
/// The whole stage in a room, up to the `hermes` command that no stand-in pip makes.
fn install_room() -> Room {
    let room = Room::new();
    fs::create_dir(room.at("automation")).unwrap();
    for shared in ["automation/lib", "usr", "tools"] {
        symlink(repo().join(shared), room.at(shared)).unwrap();
    }
    let stage = text(STAGE).replace("/usr/lib/mios/agents", &room.name("agents"));
    let stage = stage.replace("/usr/share/mios/vendored", &room.name("vendored"));
    room.put(STAGE, &stage);
    room.put("requirements.txt", "");
    let needs = room.name("requirements.txt");
    let packages = "[packages.ai]\npython_lock = []\npython_requirements";
    room.put("mios.toml", &format!("{packages} = [\"{needs}\"]\n"));
    room.put("source/fixture/pyproject.toml", "[project]\n");
    INIT.iter()
        .for_each(|file| room.put(&format!("source/fixture/{file}"), ""));
    room.tool("bin/sleep", "#!/bin/sh\n");
    room.tool("bin/python3.13", MAKE_VENV);
    room.tool("venv/python", VENV_PYTHON);
    room.tool("venv/pip", VENV_PIP);
    fs::create_dir_all(room.at("vendored/wheels")).unwrap();
    pack_agent(&room);
    room
}
fn pack_agent(room: &Room) {
    let archive = "\"$BOX/vendored/wheels/hermes_agent.tar.gz\"";
    let pack = format!("tar -C \"$BOX/source\" -czf {archive} fixture");
    room.bash(&pack).ok().unwrap();
}
/// Runs the stage of an online build with these settings; `refusal` empty: source, pip and import proof were all accepted.
fn install(room: &Room, settings: &[(&str, &str)], refusal: &str) -> Check {
    let mut stage = room
        .bash(&format!("bash \"$BOX/{STAGE}\""))
        .env("MIOS_TOML", room.at("mios.toml"))
        .env("MIOS_HERMES_DIR", room.at(VENDOR))
        .env("MIOS_HERMES_VENV", room.at("agents/venv"))
        .env("PYTHONPATH", room.at(VENDOR))
        .env("MIOS_ONLINE_BUILD", "1")
        .env("PIP_FAILS", "0")
        .env("MINOR", "13");
    for (name, value) in settings {
        stage = stage.env(name, value);
    }
    let last = "no 'hermes' entry-point";
    let why = if refusal.is_empty() { last } else { refusal };
    stage.refused(why).map(drop)
}

// ---- the dashboard page of the agent ----

const BACKEND: &str = "paired backend";
const SERVER: &str = "paired backend/hermes_cli/web_server.py";
const INDEX: &str = "paired backend/hermes_cli/web_dist/index.html";
const SCRIPT: &str = "paired backend/hermes_cli/web_dist/assets/index.js";
const RECEIPT: &str = "page/mios-dashboard-artifact.json";
const HTML: &str = r#"<script type="module" src="/assets/index.js"></script><link rel="stylesheet" href="/assets/index.css">"#;
/// Answers for this room's archive, its digest and the page folder.
const PAGE_SETTINGS: &str = r#"#!/bin/sh
case "$3" in
ai.hermes_dashboard_artifact) echo "$BOX/page.tar.gz" ;;
ai.hermes_dashboard_artifact_sha256) echo "$DIGEST" ;;
units) echo '{"hermes-dashboard.service": {"Service": {"Environment": "A=b", "Environment#4": ["HERMES_WEB_DIST='"$BOX"'/page"]}}}' ;;
esac
"#;
/// A built page beside its backend.
fn page_room() -> Room {
    let room = Room::new();
    for file in ["hermes_cli/main.py", "hermes_cli/web_server.py"] {
        room.put(&format!("{BACKEND}/{file}"), "# paired source\n");
    }
    for file in ["web/package.json", "package-lock.json"] {
        room.put(&format!("{BACKEND}/{file}"), "{}");
    }
    room.put(INDEX, HTML);
    room.put(SCRIPT, "console.log('built')");
    room.put(&SCRIPT.replace(".js", ".css"), "body{margin:0}");
    room.tool("toml-get", PAGE_SETTINGS);
    let log = "#!/bin/sh\necho \"$*\" >> \"$BOX/calls\"; pwd >> \"$BOX/folders\"\n";
    ["bin/npm", "bin/node"]
        .iter()
        .for_each(|name| room.tool(name, log));
    room
}
/// Runs one of the stage's own dashboard functions.
fn page(room: &Room, call: &str) -> Run {
    let (first, after) = ("\n_guard_hermes_dashboard_build() {", "\n_PREPARE_SPA ||");
    let functions = part(text(STAGE), first, after);
    let functions = functions.replace("/run/.containerenv", &room.name("containerenv"));
    let log = "mios_err() { echo \"$*\" >&2; }; mios_ok() { :; }";
    room.bash(&format!("{log}\n{functions}\n{call}"))
        .env("STAGE_ROOT", repo())
        .env("VENV_ROOT", room.at(BACKEND))
        .env("MIOS_TOML_GET", room.at("toml-get"))
}
fn publish(room: &Room) -> Run {
    let built = "\"$VENV_ROOT/hermes_cli/web_dist\"";
    let call = format!("_install_hermes_dashboard_dist \"$VENV_ROOT\" {built} \"$BOX/page\"");
    page(room, &call)
}
/// The stage's own choice between the shipped archive and a build.
fn prepare(room: &Room, digest: &str) -> Run {
    page(room, "_PREPARE_SPA").env("DIGEST", digest)
}
/// Packs the `good` page after one change; the stage must refuse it.
fn refuse_packed(room: &Room, change: &str, undo: &str, why: &str) -> Check {
    let pack = "tar -P -czf ../page.tar.gz ${extra:-} *";
    let steps = format!("cd \"$BOX/good\"; {change}; {pack}; {undo}");
    room.bash(&steps).ok()?;
    let digest = sha(&room.at("page.tar.gz"));
    prepare(room, &digest).refused(why).map(drop)
}

// ---- the container's account ----

/// Every account tool of the dev Containerfile, over a private passwd and group file.
const ACCOUNT_TOOL: &str = r#"#!/bin/bash
name="${0##*/}"; echo "$name" >> "$BOX/calls"
[ "$name" != "$FAIL" ] || exit 7
add() { echo "$1:x:1000:1000::/var/home/$1:/bin/bash" >> "$BOX/passwd"; echo "$1:x:1000:" >> "$BOX/group"; }
entry() { awk -F: -v k="$2" '$1==k || $3==k { print; found=1; exit } END { exit !found }' "$BOX/$1"; }
case "$name" in
    mios-subuid-alloc) [ "$1" != --user ] || echo "$2:100000:65536" ;;
    mios-toml-get)
        case "$2" in username) echo "$IMAGE" ;; shell) echo /bin/bash ;; root) echo /workspaces ;; *) echo mios.code-workspace ;; esac ;;
    getent) entry "$1" "$2" ;;
    id)
        line="$(entry passwd "$2")" || exit 1
        if [ "$1" = -u ]; then echo "$line" | cut -d: -f3; else entry group "$(echo "$line" | cut -d: -f4)" | cut -d: -f1; fi ;;
    systemd-sysusers)
        if [ "${1:-}" = - ]; then read -r _ user _; add "$user"; elif [ "$DECLARED" = 1 ]; then add "$IMAGE"; fi ;;
    usermod) sed -i "s,^$6:\(.*\):/[^:]*:,$2:\1:$4:," "$BOX/passwd" ;;
    groupmod) sed -i "s,^$3:,$2:," "$BOX/group" ;;
    setpriv) grep -q "^$2 ALL=" "$BOX/sudoers.d/90-mios-devcontainer" ;;
esac
"#;
const ACCOUNT_TOOLS: &str = "mios-toml-get mios-subuid-alloc miosd getent id systemd-sysusers systemd-tmpfiles usermod groupmod chage install cp chown visudo setpriv sudo";
/// The Containerfile step that makes the account, on one line.
fn account_step() -> String {
    let step = part(text(DEV), "\nRUN ", "\nENV ");
    step["\nRUN ".len()..].replace("\\\n", " ")
}
/// Runs that step for `wanted` on an image whose own account is IMAGE; `had` is its passwd entry, if any.
/// Its group has the account's name unless the settings give a GROUP.
fn provision(wanted: &str, had: &str, settings: &str) -> (Room, Done) {
    let room = Room::new();
    fs::create_dir(room.at("sudoers.d")).unwrap();
    for tool in ACCOUNT_TOOLS.split(' ') {
        if !settings.contains(&format!("MISSING={tool}")) {
            room.tool(&format!("bin/{tool}"), ACCOUNT_TOOL);
        }
    }
    let mut step = account_step().replace("/usr/bin/miosd", "miosd");
    step = step.replace("/usr/libexec/mios/", &room.name("bin/"));
    for file in ["sudoers.d", "subuid", "subgid"] {
        step = step.replace(&format!("/etc/{file}"), &room.name(file));
    }
    let mut run = room.bash(&step).env("MIOS_IDENTITY_USERNAME", wanted);
    let settings = format!("IMAGE=user DECLARED=1 FAIL= {settings}");
    let mut group = had.split(':').next().unwrap();
    for setting in settings.split_whitespace() {
        let (name, value) = setting.split_once('=').unwrap();
        run = run.env(name, value);
        if name == "IMAGE" {
            room.put("subuid", &format!("{value}:100000:65536\n"));
        }
        if name == "GROUP" {
            group = value;
        }
    }
    room.put("group", "");
    if !had.is_empty() {
        room.put("group", &format!("{group}:x:1000:\n"));
    }
    room.put("passwd", had);
    let done = run.done().unwrap();
    (room, done)
}

const NATIVE_GETTER: &str = "#!/usr/bin/env python3
import os, sys
root = os.environ['MIOS_TOML_ROOT']
open(root + '/native-called', 'w').write(' '.join(sys.argv[1:]))
sys.path.insert(0, root + '/usr/lib/mios')
import mios_toml
print(mios_toml.section(mios_toml.load_vendor(), 'identity').get('username', ''))
";
/// `boot-mios-systems.sh MODE` as this account, in a checkout that names `fx-user` unless `with` has `bare`.
/// `with` may add the `host`'s own settings and a `native` getter. An empty `refusal`: the guard let it go on.
fn guard(mode: &str, account: &str, uid: &str, with: &str, refusal: &str) -> Check {
    let room = Room(tree(&[
        TOML_GET,
        "usr/libexec/mios/mios_cli.py",
        "usr/lib/mios/mios_toml.py",
        "usr/share/mios/reference/alias-derivation.tsv",
    ]));
    let modes = "\ncase \"${1:-start}\" in";
    assert!(text(BOOT).contains(modes));
    let stop = "() { echo guard-passed; exit 0; }\n";
    let stops = format!("\nmios_create{stop}mios_start{stop}{modes}");
    room.put(".devcontainer/boot.sh", &text(BOOT).replace(modes, &stops));
    let named = |name: &str| format!("[identity]\nusername = '{name}'\n");
    if !with.contains("bare") {
        room.put("usr/share/mios/mios.toml", &named("fx-user"));
    }
    let id = format!("#!/bin/sh\n[ \"$1\" = -un ] && echo {account} || echo {uid}\n");
    room.tool("bin/id", &id);
    let boot = room.bash(&format!("bash \"$BOX/.devcontainer/boot.sh\" {mode}"));
    // A fresh container names a native catalog that is not built yet.
    let mut boot = boot.env("MIOS_NATIVE_BIN_DIR", room.at("absent"));
    if with.contains("host") {
        room.put("host.toml", &named("host-user"));
        room.put("host.d/99-identity.toml", &named("fragment-user"));
        boot = boot.env("MIOS_VENDOR_TOML", room.at("host.toml"));
        boot = boot.env("MIOS_VENDOR_TOML_D", room.at("host.d"));
        boot = boot.env("MIOS_TOML", room.at("host.toml"));
        boot = boot.env("MIOS_TOML_ROOT", room.at("host-root"));
    }
    if with.contains("native") {
        room.tool("tools/native/target/release/mios-toml-get", NATIVE_GETTER);
    }
    if refusal.is_empty() {
        has(&boot.ok()?, &["guard-passed"])?;
    } else {
        lacks(&boot.refused(refusal)?, &["guard-passed"])?;
    }
    if with.contains("native") {
        assert_eq!(room.read("native-called"), "--vendor identity username");
    }
    Ok(())
}

/// `sudo podman`, failing as the case says.
const PODMAN: &str = r#"#!/bin/bash
[ "$1" = podman ] || exit 99
shift; all="${*//$'\n'/ }"; echo "$all" >> "$BOX/calls"
case "$all" in
    create\ *) [ "$FAULT" != taken ] || exit 125; echo fixture-id ;;
    "start fixture-id") [ "$FAULT" != start ] ;;
    *" /usr/share/mios/source-revision") [ "$FAULT" != no-revision ] || exit 1; [ "$FAULT" = stale ] && echo 0000 || echo "$REVISION" ;;
    *" /usr/share/mios/source-state") [ "$FAULT" != no-state ] || exit 1; [ "$FAULT" = dirty-image ] && echo dirty || echo clean ;;
    *"MIOS_IDENTITY_USERNAME=developer fixture-id"*account-wiring.sh) [ "$FAULT" != account ] ;;
    "exec --user developer fixture-id "*) [ "$FAULT" != attach ] ;;
    "rm --force fixture-id") ;;
    *) exit 99 ;;
esac
"#;
const PROVE: &str = r#"set +e; . tools/lib/ci-runtime.sh; mios_ci_require_cpus() { echo "$*" >> "$BOX/admitted"; test "$2" -ge 4; }
mios_ci_verify_devcontainer_account "$BOX/tree" localhost/mios:test "$BOX/state""#;
/// The fault, the container commands that may still run, and what the refusal says.
const PUBLICATION: &str = "
no-revision | create start exec rm |
stale       | create start exec rm | source revision does not match
no-state    | create start exec exec rm |
dirty-image | create start exec exec rm | built from tracked source changes
account     | create start exec exec exec rm |
attach      | create start exec exec exec exec rm |
taken       | create |
start       | create start rm |
few-cpus    | | AssertionError
remote-user | | must not name a remoteUser
fixed-user  | | must end as USER
unstaged    | | Tracked checkout changes
staged      | | Tracked checkout changes";

/// What `up` of the cloud bootstrap meets around it: its settings and a container runtime.
const CLOUD: &str = r#"
ROOT="$BOX"; STATE="$BOX/state"; CONFIG="$BOX/devcontainer.json"; RT=runtime
log() { :; }; require_root_checkout() { :; }; select_runtime() { :; }; select_config() { :; }
preflight() { :; }; pull_image() { :; }; status() { :; }
die() { echo "$*" >&2; exit 1; }
container_name() { echo box; }
ssot() { [ "$*" != "--vendor identity username" ] || echo user; }
need() { case "$*" in "image ref") echo registry.invalid/mios:latest ;; "workspace root") echo /workspaces ;; *) echo MiOS ;; esac; }
dc_json() { [ "$1" = workspaceFolder ] && echo /workspaces; }
lifecycle() { echo "$1" >> "$BOX/hooks"; }
runtime() {
    echo "$*" >> "$BOX/calls"
    case "$1:$2" in
        container:inspect) echo "sha256:$IMAGE" ;;
        image:inspect) echo sha256:current ;;
        exec:*) [ "$ACCOUNT_UID" != none ] && echo "$ACCOUNT_UID" ;;
    esac
}
"#;
/// The profile's account, the container's image, the account's uid, and what the refusal says.
const WORKSPACES: &str = "
user       | older   | 1000 | older image
user       | current | none | cannot select canonical user
user       | current | 0    | is not UID 1000
user       | current | 2000 | is not UID 1000
root       | current | 1000 | needs a non-root
stale-user | current | 1000 | differs from [identity].username
           | current | 1000 | needs a non-root build.args.MIOS_IDENTITY_USERNAME";

/// The rows of a table above.
fn rows<const N: usize>(table: &'static str) -> impl Iterator<Item = [&'static str; N]> {
    let row = |line: &'static str| line.split('|').map(str::trim).collect::<Vec<_>>();
    let lines = table.lines().skip(1).map(row);
    lines.map(|cells| cells.try_into().unwrap())
}

const CASES: &[Case] = &[
    ("a live agent venv is refused before any change", || {
        for put in ["ln -s absent", "mkdir"] {
            let room = install_room();
            let put = format!("mkdir \"$BOX/agents\"; {put} \"$BOX/agents/venv\"");
            room.bash(&put).ok()?;
            install(&room, &[("MIOS_LIVE_APPLY", "1")], "refusing in-place")?;
            assert!(!room.has(VENDOR) && !room.has("pip.log"));
            assert!(room.has("agents/venv"));
        }
        install(&install_room(), &[("MIOS_LIVE_APPLY", "1")], "")
    }),
    ("a truncated agent archive is refused before use", || {
        let room = install_room();
        // Every member is there; only the gzip trailer is gone.
        let archive = room.at("vendored/wheels/hermes_agent.tar.gz");
        let whole = fs::read(&archive)?;
        fs::write(&archive, &whole[..whole.len() - 8])?;
        install(&room, &[], "Invalid Hermes source archive")?;
        assert!(!room.has("agents"));
        fs::write(&archive, whole)?;
        install(&room, &[], "")
    }),
    ("the agent installs editable from its own folder", || {
        for unpacked in [false, true] {
            let room = install_room();
            if unpacked {
                let to = room.at("vendored/hermes-agent");
                fs::rename(room.at("source/fixture"), to)?;
            }
            install(&room, &[], "")?;
            assert!(room.has(&format!("{VENDOR}/pyproject.toml")));
            let pip = room.read("pip.log");
            assert_eq!(pip.lines().count(), 1, "{pip}");
            has(&pip, &[&format!("|-e|{}|", room.name(VENDOR))])?;
            lacks(&pip, &["--ignore-requires-python"])?;
        }
        Ok(())
    }),
    ("only an online build may retry pip on the index", || {
        let room = install_room();
        install(&room, &[("PIP_FAILS", "1")], "")?;
        let pip = room.read("pip.log");
        let offline = pip.lines().map(|call| call.contains("|--no-index|"));
        assert_eq!(offline.collect::<Vec<_>>(), [true, false], "{pip}");
        let wheels = format!("|--find-links={}/|", room.name("vendored/wheels"));
        assert!(pip.lines().all(|call| call.contains(&wheels)), "{pip}");
        // Without a lock file an offline build installs nothing.
        let room = install_room();
        let offline = [("MIOS_ONLINE_BUILD", "0")];
        install(&room, &offline, "offline bakes require a hash-locked")?;
        assert!(!room.has("pip.log"));
        Ok(())
    }),
    ("a failed pip leaves the venv that is there", || {
        let room = install_room();
        room.put("agents/venv/adopted-runtime", "keep");
        let why = "pip install failed after 3 attempts";
        install(&room, &[("PIP_FAILS", "9")], why)?;
        assert_eq!(room.read("agents/venv/adopted-runtime"), "keep");
        assert_eq!(room.read("pip.log").lines().count(), 3);
        Ok(())
    }),
    ("the import proof wants both modules and its Python", || {
        let (room, python) = (install_room(), "Python >=3.11,<3.14");
        for (minor, why) in [("11", ""), ("13", ""), ("10", python), ("14", python)] {
            install(&room, &[("MINOR", minor)], why)?;
        }
        // A sibling folder whose name only starts the same is foreign.
        let foreign = format!("{VENDOR}-foreign");
        INIT.iter()
            .for_each(|file| room.put(&format!("{foreign}/{file}"), ""));
        let path = room.name(&foreign);
        install(&room, &[("PYTHONPATH", &path)], "not under")?;
        let room = install_room();
        fs::remove_dir_all(room.at("source/fixture/gateway"))?;
        pack_agent(&room);
        install(&room, &[], "gateway: resolved to nothing")
    }),
    ("a page replaces the old one and records its source", || {
        let room = page_room();
        room.put("page/old-only.js", "retired");
        let private = "cd \"$BOX/paired backend/hermes_cli\"; chmod -R go= web_dist";
        room.bash(private).ok()?;
        publish(&room).ok()?;
        assert!(!room.has("page/old-only.js"));
        let receipt: serde_json::Value = serde_json::from_str(&room.read(RECEIPT))?;
        for input in ["hermes_cli/main.py", "package-lock.json"] {
            let sum = sha(&room.at(BACKEND).join(input));
            assert_eq!(receipt["source_inputs_sha256"][input], sum);
        }
        let sum = sha(&room.at("page/assets/index.js"));
        assert_eq!(receipt["assets"]["assets/index.js"]["sha256"], sum);
        for (path, mode) in [("page", 0o755), ("page/assets/index.js", 0o644)] {
            let is = fs::metadata(room.at(path))?.permissions().mode();
            assert_eq!(is & 0o777, mode, "{path}");
        }
        lacks(&room.bash("ls -A \"$BOX\"").ok()?, &[".mios-hermes"])
    }),
    ("a broken page never replaces the old one", || {
        let room = page_room();
        room.put("page/adopted", "keep");
        let outside = "external or escaping";
        for (src, why) in [
            ("", "no compiled script"),
            ("/assets/missing.js", "incomplete"),
            ("https://example.invalid/assets/app.js", outside),
            ("/assets/../../outside.js", outside),
        ] {
            room.put(INDEX, &format!("API only<script src=\"{src}\"></script>"));
            publish(&room).refused(why)?;
        }
        room.put(INDEX, HTML);
        room.put(SCRIPT, "");
        publish(&room).refused("incomplete")?;
        room.put("outside.js", "outside");
        fs::remove_file(room.at(SCRIPT))?;
        symlink(room.at("outside.js"), room.at(SCRIPT))?;
        publish(&room).refused(outside)?;
        fs::remove_file(room.at(SCRIPT))?;
        room.put(SCRIPT, "built");
        let unused = room.at(SCRIPT).with_file_name("unused.js");
        symlink(room.at("outside.js"), unused)?;
        publish(&room).refused("contains a symlink")?;
        let left = room.bash("cd \"$BOX/page\"; ls -A; cat adopted").ok()?;
        assert_eq!(left, "adopted\nkeep");
        Ok(())
    }),
    ("the dashboard starts only with its backend's page", || {
        let of = ["units", "hermes-dashboard.service", "Service"];
        let service = |key| setting(&[of[0], of[1], of[2], key]).as_str().unwrap();
        let folder = "HERMES_WEB_DIST=/usr/share/mios/hermes-agent/web_dist";
        assert_eq!(service("Environment#4"), folder);
        let room = page_room();
        let venv = "python3 -m venv --without-pip \"$BOX/venv\"";
        room.bash(venv).ok()?;
        let ask = "import sysconfig; print(sysconfig.get_paths()['purelib'], end='')";
        let site = run(room.at("venv/bin/python3")).args(["-c", ask]).ok()?;
        let site = Path::new(&site);
        INIT.iter()
            .for_each(|file| write(&site.join(file), "raise RuntimeError('imported')\n"));
        let server = site.join("hermes_cli/web_server.py");
        write(&server, "# paired source\n");
        write(&server.with_file_name("main.py"), "# paired source\n");
        let probe = service("ExecCondition");
        let probe = probe.replace("/usr/lib/mios/agents/.venv", &room.name("venv"));
        assert!(probe.starts_with(&room.name("venv/bin/python3")));
        let probe = || room.bash(&probe).env("HERMES_WEB_DIST", room.at("page"));
        // Code 1 makes systemd skip the unit; 255 would mark it failed.
        let refused = || {
            let done = probe().done()?;
            assert_eq!(done.code, 1, "{}", done.err);
            has(&done.err, &["requires a real built SPA"])
        };
        refused()?;
        room.put("page/index.html", "API only");
        room.put("page/assets/unreferenced.js", "unused");
        room.put(RECEIPT, "{}");
        refused()?;
        publish(&room).ok()?;
        probe().ok()?;
        write(&server, "# another backend\n");
        refused()?;
        write(&server, "# paired source\n");
        room.put("page/assets/index.js", "");
        refused()
    }),
    ("npm runs only in the dev container or a bake", || {
        let room = page_room();
        for (engine, name, allowed) in [
            ("", "", false),
            ("podman-6.2", "other", false),
            ("podman-6.2", "podman-MiOS-DEV-../outside", false),
            ("podman-6.2", "podman-MiOS-DEV", true),
            ("buildah-1", "mios-working-container", true),
        ] {
            let marker = format!("engine=\"{engine}\"\nname=\"{name}\"\n");
            room.put("containerenv", &marker);
            let guard = page(&room, "_guard_hermes_dashboard_build");
            if allowed {
                guard.ok()?;
            } else {
                guard.refused("refusing live npm")?;
            }
        }
        Ok(())
    }),
    ("without a shipped page the backend's own is built", || {
        let (room, digest) = (page_room(), "0".repeat(64));
        prepare(&room, &digest).refused("refusing live npm")?;
        assert!(!room.has("calls"));
        room.put("containerenv", "engine=podman-6.2\nname=podman-MiOS-DEV\n");
        prepare(&room, &digest).ok()?;
        let steps = "ci --workspace=web --include-workspace-root=false --ignore-scripts --no-audit --no-fund\nrun build --workspace=web\n";
        assert_eq!(room.read("calls"), steps);
        let here = room.name(BACKEND);
        assert_eq!(room.read("folders"), format!("{here}\n{here}\n"));
        assert!(room.has(RECEIPT));
        Ok(())
    }),
    ("a shipped page installs only whole and paired", || {
        let room = page_room();
        publish(&room).ok()?;
        fs::rename(room.at("page"), room.at("good"))?;
        let pack = "cd \"$BOX/good\"; tar -czf ../page.tar.gz *";
        room.bash(pack).ok()?;
        let digest = sha(&room.at("page.tar.gz"));
        room.put("page/obsolete", "old");
        prepare(&room, &digest).ok()?;
        assert_eq!(room.bash("cd \"$BOX\"; diff -r good page").ok()?, "");
        assert!(!room.has("calls"));

        room.put("page/operator", "keep");
        prepare(&room, &"0".repeat(64)).refused("digest differs")?;
        room.put(SERVER, "# changed\n");
        prepare(&room, &digest).refused("does not match the installed backend")?;
        room.put(SERVER, "# paired source\n");
        for name in ["../escaped", &room.name("escaped")] {
            let extra = format!("extra='../extra --transform=s,^../extra$,{name},'");
            refuse_packed(
                &room,
                &format!("touch ../extra; {extra}"),
                ":",
                "unsafe member",
            )?;
        }
        assert!(!room.has("escaped"));
        for (change, undo, why) in [
            ("ln -s ../../outside link", "rm link", "unsafe member"),
            ("ln assets/index.js link", "rm link", "unsafe member"),
            ("touch unlisted", "rm unlisted", "inventory differs"),
            ("echo x > assets/index.js", ":", "asset differs"),
        ] {
            refuse_packed(&room, change, undo, why)?;
        }
        assert_eq!(room.read("page/operator"), "keep");
        Ok(())
    }),
    ("a stale editor page stops the setup", || {
        let step = part(text(SETUP), "\nCS_CSS=", "\n# Ensure SSOT .dotfiles");
        let room = Room::new();
        symlink(repo(), room.at("MiOS"))?;
        let css = "vscode_css() { echo \"$*\"; [ \"$1\" != \"$FAILS\" ] || return 3; }";
        let setup = |fails| {
            let run = room.bash(&format!("{css}\n{step}\necho went on"));
            let run = run.env("WORKSPACE_DIR", room.at("")).env("FAILS", fails);
            run.env("MIOS_NATIVE_BIN_DIR", "")
        };
        let edge = |key| setting(&["theme", "edge", key]);
        let bar = edge("code_server_scrollbar_px");
        let rim = edge("code_server_perimeter_px");
        let px = format!("--scrollbar-px {bar} --perimeter-px {rim}\n");
        has(&setup("").ok()?, &[&px, "install --all\n", "went on"])?;
        lacks(
            &setup("verify").refused("verify ")?,
            &["install", "went on"],
        )?;
        // A failed extension is reported and no more.
        let reported = "install failed (exit 3)";
        has(&setup("install").ok()?, &[reported, "went on"])
    }),
    ("the editor serves this machine only, on its port", || {
        let literal = regex::Regex::new(r"\b(8900|8080)\b")?;
        assert!(!literal.is_match(text(BOOT)), "a port number in {BOOT}");
        let room = Room::new();
        let step = part(text(BOOT), "\n    MIOS_TOML_GET=", "\n    bash /workspaces");
        let step = step.split("\n    fi\n").next().unwrap().to_owned() + "\n    fi";
        let step = step.replace(
            &format!("/workspaces/MiOS/{TOML_GET}"),
            &room.name("get.py"),
        );
        let get = "import os, sys\nassert sys.argv[1:] == ['ports', 'code_server']\nprint(os.environ['PORT'])\n";
        room.put("get.py", get);
        let editor = "#!/bin/sh\necho \"$*\" > \"$BOX/part\"; mv \"$BOX/part\" \"$BOX/started\"\n";
        room.tool("bin/code-server", editor);
        let start = |port: &str| {
            let run = room.bash(&step).env("PORT", port);
            run.env("XDG_STATE_HOME", room.at("state"))
        };
        for bad in ["", "80a"] {
            start(bad).refused("[ports].code_server did not resolve")?;
        }
        let held = TcpListener::bind("127.0.0.1:0")?;
        let port = held.local_addr()?.port().to_string();
        has(&start(&port).ok()?, &["already listening"])?;
        drop(held);
        has(&start(&port).ok()?, &["code-server started"])?;
        let until = Instant::now() + Duration::from_secs(60);
        while !room.has("started") && Instant::now() < until {
            thread::sleep(Duration::from_millis(20));
        }
        let started = format!("--bind-addr 127.0.0.1:{port}\n");
        assert_eq!(room.read("started"), started);
        Ok(())
    }),
    ("the lifecycle runs its helpers from the checkout", || {
        for script in [BOOT, SETUP].map(text) {
            lacks(script, &["/usr/local/bin/mios-root-overlay"])?;
            let mut lines = script.lines().map(str::trim_start);
            assert!(!lines.any(|line| line.starts_with("mios-agent-pipe-dev")));
        }
        Ok(())
    }),
    ("an image goes out only with source and user proven", || {
        let good = ["", "create start exec exec exec exec rm", ""];
        for [fault, steps, why] in rows(PUBLICATION).chain([good]) {
            let room = Room::new();
            let pick = |wanted, yes, no| if fault == wanted { yes } else { no };
            let settings = "tree/usr/share/mios/mios.toml";
            let cpus = pick("few-cpus", "2", "4");
            let toml = "identity.username='developer'\nci.suite_timeout_s=30\nbootstrap.dev_vm.minimum_cpus=";
            room.put(settings, &format!("{toml}{cpus}\n"));
            let remote = pick("remote-user", "\"remoteUser\": \"developer\", ", "");
            let build = "\"build\": {\"args\": {\"MIOS_IDENTITY_USERNAME\": \"developer\"}}";
            let profile = format!("{{{remote}{build}}}");
            room.put("tree/.devcontainer/devcontainer.json", &profile);
            let last = "\nUSER ${MIOS_IDENTITY_USERNAME:-1000}\n";
            assert!(text(DEV).contains(last));
            let user = pick("fixed-user", "\nUSER 1000\n", last);
            room.put(&format!("tree/{DEV}"), &text(DEV).replace(last, user));
            let revision = room.commit("tree");
            if fault.ends_with("staged") {
                room.put(settings, &(room.read(settings) + "# changed\n"));
            }
            if fault == "staged" {
                room.git("tree", "add -A");
            }
            room.tool("bin/sudo", PODMAN);
            let prove = room.bash(PROVE).env("FAULT", fault);
            let done = prove.env("REVISION", &revision).done()?;
            let calls = room.read("calls");
            let ran = calls.lines().map(|line| line.split(' ').next().unwrap());
            let ran = ran.collect::<Vec<_>>().join(" ");
            assert_eq!(ran, steps, "{fault}: {}", done.err);
            // The CPU floor is admitted once, before any container exists.
            let floor = format!("{} 4\n", room.name("tree"));
            let floor = if steps.is_empty() { "" } else { &floor };
            assert_eq!(room.read("admitted"), floor, "{fault}");
            if steps.ends_with("rm") {
                // It removes the container it created and no other.
                assert_eq!(calls.lines().last(), Some("rm --force fixture-id"));
            }
            assert_eq!(done.code == 0, fault.is_empty(), "{fault}: {}", done.err);
            has(&done.err, &[why])?;
            let receipt = room.read("state/verified-account.txt");
            if !fault.is_empty() {
                assert_eq!(receipt, "", "{fault}");
                continue;
            }
            let proven = format!("source_revision={revision}\nremote_user=developer\nuid=1000\n");
            assert_eq!(receipt, proven);
            let wired = room.read("state/account-wiring.sh");
            assert_eq!(wired.trim_end(), account_step().trim_end());
            has(
                &calls,
                &["--pull=never", "--user 0:0 --cpus 4 --network none"],
            )?;
        }
        Ok(())
    }),
    ("the image records its commit and if it was clean", || {
        let source = text("Containerfile");
        let from = source.find("    git -c safe.directory=/ctx -C /ctx rev-parse");
        let from = from.ok_or("no proof")?;
        let before = &source[source[..from].rfind("\nRUN ").unwrap()..from];
        has(before, &["; set -e; "])?; // a failed proof stops the build
        let proof = part(&source[from..], "", "    dnf clean all;").replace("\\\n", " ");
        let room = Room::new();
        let prove = |tree| {
            let proof = proof.replace("/usr/share/mios/source-", &room.name("source-"));
            room.bash(&proof.replace("/ctx", &room.name(tree)))
        };
        room.put("tree/usr/probe", "clean\n");
        room.put("tree/README.md", "not copied into the build context\n");
        let commit = room.commit("tree");
        fs::remove_file(room.at("tree/README.md"))?;
        prove("tree").ok()?;
        assert_eq!(room.read("source-revision").trim(), commit);
        assert_eq!(room.read("source-state"), "clean\n");
        for change in [
            "echo dirty > usr/probe",
            "git add usr/probe",
            "rm usr/probe",
        ] {
            room.put("source-state", "");
            room.bash(change).dir(&room.at("tree")).ok()?;
            prove("tree").ok()?;
            assert_eq!(room.read("source-state"), "dirty\n", "{change}");
        }
        room.put("broken/.git", "gitdir: /nonexistent/mios-source-control\n");
        prove("broken").refused("not a git repository")?;
        assert_eq!(room.read("source-revision"), "");

        // The check names exactly what the context stage copies.
        let mut copied = BTreeSet::new();
        let context = part(source, "FROM scratch AS ctx", "\nFROM ").lines();
        for copy in context.filter_map(|line| line.strip_prefix("COPY ")) {
            let (path, to) = copy.split_once(' ').unwrap();
            if ![".git", ".staged-portal/"].contains(&path) {
                assert_eq!(to.trim(), format!("/ctx/{path}"));
                copied.insert(path);
            }
        }
        let checked = part(&proof, "HEAD -- ", "; then");
        let checked = checked.split_whitespace().skip(2);
        assert_eq!(checked.collect::<BTreeSet<_>>(), copied);
        assert!(copied.contains("Containerfile"));
        Ok(())
    }),
    ("both pipelines prove the image before it leaves", || {
        let proof = "mios_ci_verify_devcontainer_account . localhost/mios:latest";
        for (pipeline, leaves) in [
            (".github/workflows/mios-ci.yml", "- name: Push the image"),
            (
                ".forgejo/workflows/build-mios.yml",
                "- name: Record the tag",
            ),
        ] {
            has(text(pipeline).split_once(leaves).ok_or(leaves)?.0, &[proof])?;
        }
        Ok(())
    }),
    ("the dev image makes, renames or keeps its account", || {
        let entry = |user, home| format!("{user}:x:1000:1000::{home}/{user}:/bin/bash\n");
        let old = &entry("image-user", "/var/home");
        let kept = &entry("developer", "/home");
        let undeclared = "IMAGE=image-user DECLARED=0";
        let own_group = "IMAGE=image-user DECLARED=0 GROUP=custom-group";
        for (wanted, had, settings, made) in [
            ("user", "", "", &entry("user", "/var/home")),
            ("", "", "", &entry("user", "/var/home")),
            (
                "developer",
                "",
                "IMAGE=image-user",
                &entry("developer", "/var/home"),
            ),
            (
                "developer",
                old,
                undeclared,
                &entry("developer", "/var/home"),
            ),
            (
                "developer",
                "",
                undeclared,
                &entry("developer", "/var/home"),
            ),
            ("developer", kept, own_group, kept),
        ] {
            let (room, done) = provision(wanted, had, settings);
            assert_eq!(done.code, 0, "{}", done.err);
            assert_eq!(&room.read("passwd"), made);
            let user = made.split(':').next().unwrap();
            let group = if had == kept { "custom-group" } else { user };
            assert_eq!(room.read("group"), format!("{group}:x:1000:\n"));
            has(&room.read("subuid"), &[&format!("{user}:")])?;
            let calls = room.read("calls");
            assert!(calls.ends_with("\nsetpriv\n"), "tried last: {calls}");
            if had == kept {
                lacks(&calls, &["usermod", "groupmod", "systemd-sysusers"])?;
            }
        }
        Ok(())
    }),
    ("the dev image refuses a wrong or half-made account", || {
        let refused = |wanted, had, settings: &str, why: &str| {
            let (room, done) = provision(wanted, had, settings);
            assert_ne!(done.code, 0, "{wanted} {had} {settings}");
            assert!(done.err.contains(why), "{why}: {}", done.err);
            (room.read("calls"), room.read("passwd"))
        };
        for name in ["root", "bad user", "0", "-option", "UPPER"] {
            let (calls, _) = refused(name, "", "", "must be a non-root Linux user name");
            assert_eq!(calls, "mios-toml-get\n");
        }
        for tool in ["mios-toml-get", "mios-subuid-alloc"] {
            let why = format!("{tool}; build and publish the current MiOS core image");
            let left = refused("user", "", &format!("MISSING={tool}"), &why);
            assert_eq!(left, Default::default());
        }
        for (had, why) in [
            (
                "other:x:1000:1000::/home/other:/bin/bash\n",
                "unrelated account",
            ),
            (
                "user:x:2000:1000::/home/user:/bin/bash\n",
                "must own UID 1000",
            ),
        ] {
            let (calls, passwd) = refused("user", had, "DECLARED=0", why);
            assert_eq!(passwd, had);
            lacks(&calls, &["usermod"])?;
        }
        for tool in "systemd-sysusers visudo setpriv sudo mios-subuid-alloc miosd".split(' ') {
            let (calls, _) = refused("user", "", &format!("FAIL={tool}"), "");
            assert_eq!(calls.lines().last(), Some(tool), "it went on");
        }
        Ok(())
    }),
    ("editors attach as the account the image has", || {
        let user = setting(&["identity", "username"]).as_str().unwrap();
        assert_ne!(user, "root");
        let last = text(DEV).lines().rfind(|line| line.starts_with("USER "));
        assert_eq!(last, Some("USER ${MIOS_IDENTITY_USERNAME:-1000}"));
        for folder in ["", "artifact-builder/"] {
            let profile = text(&format!(".devcontainer/{folder}devcontainer.json"));
            let profile: serde_json::Value = serde_json::from_str(profile)?;
            for key in ["remoteUser", "containerUser"] {
                assert_eq!(profile.get(key), None, "{folder} {key}");
            }
            assert_eq!(profile["build"]["args"]["MIOS_IDENTITY_USERNAME"], user);
        }
        Ok(())
    }),
    ("a container of another account wants a rebuild", || {
        let renamed = "runs as user (UID 1000), but [identity].username is fx-user (UID 1000).\n[devcontainer:account] The account is created when the image is built: rebuild the container";
        for mode in ["create", "start"] {
            let arm = part(text(BOOT), &format!("\n    {mode})\n"), ";;");
            let first = arm.lines().nth(2).map(str::trim);
            assert_eq!(first, Some("mios_account_guard \"$PWD\""), "{mode}");
            guard(mode, "fx-user", "1000", "", "")?;
            guard(mode, "user", "1000", "", renamed)?;
        }
        let bare = "username did not resolve";
        guard("start", "fx-user", "1001", "", "runs as fx-user (UID 1001)")?;
        guard("start", "fx-user", "1000", "bare", bare)?;
        // The host's own settings must not stand in for the checkout's.
        for with in ["host", "host native"] {
            guard("start", "fx-user", "1000", with, "")?;
            for account in ["host-user", "fragment-user"] {
                guard(
                    "start",
                    account,
                    "1000",
                    with,
                    &format!("runs as {account}"),
                )?;
            }
            guard("start", "host-user", "1000", &format!("{with} bare"), bare)?;
        }
        Ok(())
    }),
    ("a cloud workspace needs a current image and user", || {
        let script = text(".devcontainer/cloud-shell/bootstrap.sh");
        let mut up = CLOUD.to_owned();
        for name in ["dc_user", "container_account", "selected_ref", "up"] {
            up += part(script, &format!("\n{name}() {{\n"), "\n}\n");
            up += "\n}\n";
        }
        up += "up";
        let good = ["user", "current", "1000", ""];
        for [user, image, uid, why] in rows(WORKSPACES).chain([good]) {
            let room = Room::new();
            let args = format!("{{\"MIOS_IDENTITY_USERNAME\": \"{user}\"}}");
            let mut profile = format!("{{\"build\": {{\"args\": {args}}}}}");
            if user.is_empty() {
                profile = "{\"remoteUser\": \"user\"}".into();
            }
            room.put("devcontainer.json", &profile);
            let run = room.bash(&up).env("IMAGE", image).env("ACCOUNT_UID", uid);
            let done = run.done()?;
            assert_eq!(done.code == 0, why.is_empty(), "{why}: {}", done.err);
            has(&done.err, &[why])?;
            // Nothing stops or removes the container that is there, and an old one is not started.
            let calls = room.read("calls");
            assert_eq!(calls.is_empty(), user != "user", "{calls}");
            let harm = |word| ["rm", "stop", "rename"].contains(&word);
            assert!(!calls.split_whitespace().any(harm), "{calls}");
            lacks(&calls, &["exec -u root"])?;
            assert!(image == "current" || !calls.contains("start "), "{calls}");
            if !why.is_empty() {
                assert!(!room.has("hooks") && !room.has("state/lifecycle.created"));
                continue;
            }
            assert_eq!(room.read("hooks"), "postCreateCommand\npostStartCommand\n");
            assert!(room.has("state/lifecycle.created"));
            let build = "--build-arg MIOS_IMAGE_REF=registry.invalid/mios:latest --build-arg MIOS_IDENTITY_USERNAME=user ";
            has(&calls, &[build, "exec -u user box id -u"])?;
        }
        Ok(())
    }),
];
#[test]
fn dev_image() {
    table(CASES);
}
