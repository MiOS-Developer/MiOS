// AI-hint: Connects the operator's graphical agent apps to the MiOS IDE: the IDE's /workspaces checkouts, and the IDE image's tools through ssh into a second container without the host's root or podman.
// AI-doc: usr/share/doc/mios/guides/agent-apps.md
// AI-related: usr/share/mios/mios.toml [agent_cli.desktop_apps.ide], src/mios-rs/miosd/src/ide.rs, usr/libexec/mios/mios-ide-ssh
use super::launch::{err, name_ok, private_dir, write, Account};
use super::string;
use crate::ide::{denied, Ide};
use std::fs::{self, Permissions};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use toml::Value;

/// Where an app finds the ssh client files, and the socket that leads into the tools container.
pub const CLIENT: &str = "/run/mios-ide";
pub const SOCKET: &str = "/run/mios-ide.sock";
/// The ssh host name the apps use.
const HOST: &str = "mios-ide";
/// The same keys inside the tools container.
const KEYS: &str = "/run/mios-ide-apps";

/// What the launcher adds to the sandbox of an account the IDE belongs to.
pub struct Workspace {
    pub checkouts: PathBuf,
    pub at: String,
    pub client: PathBuf,
    tools: Tools,
}

#[derive(Clone)]
struct Tools {
    container: String,
    image: String,
    sshd: String,
    /// `podman run` for the container, once.
    run: Vec<String>,
    ready: Arc<Mutex<bool>>,
}

/// The account's own podman. A MiOS desktop session points `podman` at the system's, which has neither this image nor the folders.
fn own_podman() -> Command {
    let mut command = Command::new("podman");
    for name in ["CONTAINER_HOST", "CONTAINER_CONNECTION"] {
        command.env_remove(name);
    }
    command
}

fn podman(args: &[&str]) -> Result<String, String> {
    let out = own_podman()
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("podman could not start: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// An ed25519 key made once.
fn key(path: &Path) -> Result<String, String> {
    if !path.is_file() {
        let status = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", HOST, "-f"])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()
            .map_err(|e| format!("ssh-keygen could not start: {e}"))?;
        // Two apps opened at once: the loser finds the winner's key.
        if !status.success() && !path.is_file() {
            return Err("ssh-keygen failed".into());
        }
    }
    fs::read_to_string(path.with_extension("pub")).map_err(err)
}

fn ssh_config(user: &str) -> String {
    format!(
        "Host {HOST}\n  User {user}\n  ProxyCommand nc -U {SOCKET}\n  IdentityFile {CLIENT}/key\n  IdentitiesOnly yes\n  UserKnownHostsFile {CLIENT}/known_hosts\n  StrictHostKeyChecking yes\n"
    )
}

/// `mios-ide [command]`: the command in the tools container, in the same folder. One argument is a shell line, as with ssh.
fn command_script(root: &str) -> String {
    format!(
        r#"#!/bin/bash
# Runs a command with the MiOS IDE's tools, in this folder; without one, opens a shell there.
case $# in 0) run='exec bash -l' ;; 1) run=$1 ;; *) run=$(printf '%q ' "$@") ;; esac
[[ -t 0 && -t 1 ]] && tty=-t || tty=-T
exact=false
IFS=: read -r -a exact_roots <<< "$MIOS_IDE_EXACT_CWD_ROOTS"
for folder in "${{exact_roots[@]}}"; do
    if [[ -n "$folder" && ( "$PWD" == "$folder" || "$PWD" == "$folder/"* ) ]]; then exact=true; break; fi
done
if [[ $exact == true ]]; then
    remote="cd $(printf %q "$PWD") 2>/dev/null || {{ echo 'MiOS IDE cannot access this legacy worktree; refusing to run in a different checkout.' >&2; exit 72; }}; $run"
else
    remote="cd $(printf %q "$PWD") 2>/dev/null || cd {root}; $run"
fi
exec ssh $tty {HOST} "bash -lc $(printf %q "$remote")"
"#
    )
}

/// Opt-in path compatibility for a migrated ChatGPT profile, never a host home mount.
/// The caller has already admitted the operator to the existing IDE connection.
pub(super) struct LegacyChatgptPaths {
    pub alias: Option<String>,
    pub roots: Vec<String>,
    pub mounts: Vec<(PathBuf, String)>,
}

fn owned_canonical_dir(path: &Path, uid: u32) -> Result<PathBuf, String> {
    let metadata = fs::symlink_metadata(path).map_err(err)?;
    if !metadata.is_dir()
        || metadata.uid() != uid
        || metadata.mode() & 0o022 != 0
        || path.canonicalize().map_err(err)? != path
    {
        return Err("legacy worktree path is not a canonical account-owned directory".into());
    }
    Ok(path.to_path_buf())
}

// Git administration files are tiny, account-owned, regular, and never symlinks.
fn legacy_git_text(path: &Path, uid: u32) -> Result<String, String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(err)?;
    let metadata = file.metadata().map_err(err)?;
    if !metadata.is_file()
        || metadata.uid() != uid
        || metadata.mode() & 0o022 != 0
        || metadata.len() > 4096
    {
        return Err("invalid legacy git administration file".into());
    }
    let mut text = String::new();
    file.take(4097).read_to_string(&mut text).map_err(err)?;
    if text.len() > 4096 {
        return Err("oversize legacy git administration file".into());
    }
    let value = text.trim_end_matches(['\r', '\n']);
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err("invalid legacy git administration path".into());
    }
    Ok(value.to_string())
}

/// Verify the reciprocal linked-worktree registration; do not infer ownership from a name.
fn registered_legacy_worktree(path: &Path, common: &Path, uid: u32) -> Result<(), String> {
    owned_canonical_dir(path, uid)?;
    let dotgit = path.join(".git");
    let text = legacy_git_text(&dotgit, uid)?;
    let raw = text
        .strip_prefix("gitdir: ")
        .ok_or("not a linked Git worktree")?;
    let admin = path.join(raw).canonicalize().map_err(err)?;
    let admin_parent = common.join("worktrees");
    if admin.parent() != Some(admin_parent.as_path()) {
        return Err("worktree does not belong to the approved Git common directory".into());
    }
    owned_canonical_dir(&admin, uid)?;
    let registered = legacy_git_text(&admin.join("gitdir"), uid)?;
    if admin.join(registered).canonicalize().map_err(err)? != dotgit {
        return Err("worktree registration does not point back to this directory".into());
    }
    let registered_common = legacy_git_text(&admin.join("commondir"), uid)?;
    if admin.join(registered_common).canonicalize().map_err(err)? != common {
        return Err("worktree common directory changed".into());
    }
    Ok(())
}

/// A mount may cover only a place the app has nothing in. bwrap leaves the empty folder behind, and a sign-in link starts the
/// app again while it runs, so that empty folder has to be accepted every time.
fn free_mountpoint(path: &Path, uid: u32) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta)
            if meta.is_dir()
                && meta.uid() == uid
                && meta.mode() & 0o022 == 0
                && fs::read_dir(path).map_err(err)?.next().is_none() =>
        {
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(format!("{} would hide the app's own data", path.display())),
    }
}

pub(super) fn legacy_chatgpt_paths(
    cfg: &Value,
    who: &Account,
    shares: &[(String, PathBuf)],
    state: &Path,
) -> Result<LegacyChatgptPaths, String> {
    let mut result = LegacyChatgptPaths {
        alias: None,
        roots: Vec::new(),
        mounts: Vec::new(),
    };
    let Some(spec) = cfg.get("ide").and_then(|v| v.get("chatgpt_legacy_paths")) else {
        return Ok(result); // No new authority unless the operator explicitly configures it.
    };
    let account_home = who.home.canonicalize().map_err(err)?;
    owned_canonical_dir(&account_home, who.uid)?;
    let private_home = PathBuf::from(format!("/home/{}", who.name));
    // A legacy home alias must resolve to this same account on the host.
    // In the sandbox the symlink points ONLY at the dedicated private app state.
    if account_home != private_home {
        if account_home.parent() != Some(Path::new("/home"))
            || !account_home
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(name_ok)
            || private_home.canonicalize().map_err(err)? != account_home
        {
            return Err("legacy home alias is not an exact same-account /home alias".into());
        }
        result.alias = Some(
            account_home
                .to_str()
                .ok_or("invalid home alias")?
                .to_string(),
        );
    }
    let common = PathBuf::from(string(spec, "git_common")?);
    owned_canonical_dir(&common, who.uid)?;
    // Git metadata must already be reachable through a normal shared user folder.
    // No extra Git common directory or credentials are projected by this feature.
    let prefix = shares
        .iter()
        .find(|(_, host)| {
            common.strip_prefix(host).ok().is_some_and(|p| {
                p.components().count() == 2 && p.file_name().is_some_and(|n| n == ".git")
            })
        })
        .ok_or("approved Git common directory is not in an existing shared folder")?;
    if prefix.1.parent() != Some(account_home.as_path())
        || prefix.1.file_name().and_then(|n| n.to_str()) != Some(prefix.0.as_str())
    {
        return Err("Git common directory would not retain its original path".into());
    }
    let roots = spec
        .get("roots")
        .and_then(Value::as_array)
        .ok_or("legacy worktree roots must be an explicit list")?;
    if roots.is_empty() || roots.len() > 8 {
        return Err("invalid number of legacy worktree roots".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    for raw in roots {
        let root = PathBuf::from(raw.as_str().ok_or("invalid legacy worktree root")?);
        owned_canonical_dir(&root, who.uid)?;
        let name = root
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| name_ok(s))
            .ok_or("invalid legacy worktree root name")?;
        if !root.is_absolute()
            || root == account_home
            || account_home.starts_with(&root)
            || common.starts_with(&root)
            || shares
                .iter()
                .any(|(_, p)| root.starts_with(p) || p.starts_with(&root))
            || !seen.insert(root.clone())
        {
            return Err("overlapping or duplicate legacy worktree root".into());
        }
        let destination = if root.starts_with(&account_home) {
            if root.parent() != Some(account_home.as_path()) {
                return Err("legacy home worktree root must be a direct folder".into());
            }
            free_mountpoint(&state.join(name), who.uid)?;
            private_home.join(name)
        } else if root.starts_with("/var/lib/mios")
            && root.parent() == Some(Path::new("/var/lib/mios"))
        {
            root.clone()
        } else {
            return Err(
                "external legacy worktree root is outside the MiOS worktree namespace".into(),
            );
        };
        result.roots.push(
            destination
                .to_str()
                .ok_or("invalid worktree root mount")?
                .to_string(),
        );
        for (index, entry) in fs::read_dir(&root).map_err(err)?.enumerate() {
            if index >= 1024 {
                return Err("legacy worktree root exceeds bounded inventory".into());
            }
            let entry = entry.map_err(err)?;
            let child = entry.path();
            let Some(name) = child
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| name_ok(s))
            else {
                continue;
            };
            if registered_legacy_worktree(&child, &common, who.uid).is_err() {
                continue; // Never mount unregistered, other-owner or symlink entries.
            }
            result.mounts.push((
                child.clone(),
                destination
                    .join(name)
                    .to_str()
                    .ok_or("invalid worktree mount")?
                    .into(),
            ));
        }
    }
    result.mounts.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(result)
}

/// None for an account the IDE does not belong to, and on a machine without it.
pub fn prepare(
    doc: &Value,
    cfg: &Value,
    who: &Account,
    rootfs: &Path,
) -> Result<Option<Workspace>, String> {
    let Some(spec) = cfg
        .get("ide")
        .filter(|s| s.get("enabled").and_then(Value::as_bool) == Some(true))
    else {
        return Ok(None);
    };
    let ide = Ide::from_doc(doc)?;
    if denied(&ide, Path::new("/"), &who.name).is_some() {
        return Ok(None);
    }
    let Ok(checkouts) = ide.workspaces.canonicalize() else {
        return Ok(None);
    };
    if fs::metadata(&checkouts).map_err(err)?.uid() != who.uid {
        return Err(format!(
            "{} is not this account's folder",
            checkouts.display()
        ));
    }
    let at = string(super::field(doc, "workspace")?, "root")?.to_string();
    for made_by_the_build in [at.trim_start_matches('/'), "etc/ssh"] {
        if !rootfs.join(made_by_the_build).is_dir() {
            return Err("the installed app image is older than this connection".into());
        }
    }
    let container = string(spec, "container")?.to_string();
    let volume = string(spec, "home_volume")?.to_string();
    if !name_ok(&container) || !name_ok(&volume) || !at.starts_with('/') {
        return Err("invalid [agent_cli.desktop_apps.ide]".into());
    }

    let state = who.home.join(".local/share/mios/agent-apps/.ide");
    let (client, host_keys) = (state.join("client"), state.join("container"));
    for dir in [&state, &client, &host_keys, &client.join("bin")] {
        private_dir(dir, who.uid)?;
    }
    let authorized = key(&client.join("key"))?;
    let host_key = key(&host_keys.join("host"))?;
    write(&host_keys.join("authorized_keys"), &authorized)?;
    fs::set_permissions(
        host_keys.join("authorized_keys"),
        Permissions::from_mode(0o600),
    )
    .map_err(err)?;
    write(&client.join("known_hosts"), &format!("{HOST} {host_key}"))?;
    let script = client.join("bin").join(HOST);
    write(&script, &command_script(&at))?;
    fs::set_permissions(&script, Permissions::from_mode(0o755)).map_err(err)?;

    let home = format!("/var/home/{}", who.name);
    let run = [
        "run",
        "--detach",
        "--replace",
        "--pull=never",
        "--init",
        "--name",
        &container,
        "--userns=keep-id",
        "--user",
        &format!("{}:{}", who.uid, who.gid),
        // As in the IDE: the checkouts keep their own labels.
        "--security-opt=label=disable",
        "--memory",
        string(spec, "memory")?,
        "--volume",
        &format!("{}:{at}", checkouts.display()),
        "--volume",
        &format!("{}:{KEYS}:ro", host_keys.display()),
        "--volume",
        &format!("{volume}:{home}"),
        "--workdir",
        &at,
        "--entrypoint",
        "sleep",
        &ide.image,
        "infinity",
    ]
    .map(String::from)
    .to_vec();
    Ok(Some(Workspace {
        checkouts,
        at,
        client,
        tools: Tools {
            container,
            image: ide.image,
            sshd: string(super::field(super::field(doc, "ide")?, "ssh")?, "sshd")?.to_string(),
            run,
            ready: Arc::new(Mutex::new(false)),
        },
    }))
}

impl Tools {
    /// The container, started when it does not run yet. It outlives the app, so a build an agent left there goes on.
    fn start(&self) -> Result<(), String> {
        let mut ready = self.ready.lock().map_err(err)?;
        if *ready {
            return Ok(());
        }
        let state = podman(&[
            "container",
            "inspect",
            "--format",
            "{{.State.Running}}",
            &self.container,
        ]);
        if state.as_deref() != Ok("true") {
            podman(&["image", "exists", &self.image])
                .map_err(|_| format!("the MiOS IDE image {} is not built yet", self.image))?;
            // Another app may be starting it at this moment; then it runs by now.
            if let Err(e) = podman(&self.run.iter().map(String::as_str).collect::<Vec<_>>()) {
                podman(&["container", "exists", &self.container]).map_err(|_| e)?;
            }
        }
        *ready = true;
        Ok(())
    }

    fn sshd(&self) -> Vec<String> {
        let mut argv: Vec<String> = [&self.sshd, "-i", "-e", "-f", "/dev/null"]
            .map(String::from)
            .to_vec();
        for option in [
            format!("HostKey={KEYS}/host"),
            format!("AuthorizedKeysFile={KEYS}/authorized_keys"),
            "AuthenticationMethods=publickey".into(),
            "UsePAM=no".into(),
            "PermitRootLogin=no".into(),
            "PidFile=none".into(),
            // Editors reach their own server in there through local forwards.
            "AllowTcpForwarding=local".into(),
            "PermitTunnel=no".into(),
            "Subsystem=sftp internal-sftp".into(),
        ] {
            argv.extend(["-o".into(), option]);
        }
        argv
    }

    /// One connection: sshd inside the container, on the app's end of the socket.
    fn serve(&self, stream: UnixStream) -> Result<(), String> {
        self.start()?;
        let input: OwnedFd = stream.try_clone().map_err(err)?.into();
        let output: OwnedFd = stream.into();
        own_podman()
            .args(["exec", "--interactive", &self.container])
            .args(self.sshd())
            .stdin(input)
            .stdout(output)
            .stderr(Stdio::null())
            .status()
            .map(|_| ())
            .map_err(err)
    }
}

impl Workspace {
    /// The socket only this app's sandbox gets; it lasts as long as the launch.
    pub fn listen(&self, socket: &Path) -> Result<(), String> {
        let listener = UnixListener::bind(socket).map_err(err)?;
        let tools = self.tools.clone();
        std::thread::spawn(move || {
            if let Err(e) = tools.start() {
                eprintln!("[miosd] agent-apps: no IDE tools for this app yet: {e}");
            }
            for stream in listener.incoming().flatten() {
                let tools = tools.clone();
                std::thread::spawn(move || {
                    if let Err(e) = tools.serve(stream) {
                        eprintln!("[miosd] agent-apps: IDE tools: {e}");
                    }
                });
            }
        });
        Ok(())
    }

    /// The app's own ssh settings name the host once; the person's other entries stay.
    pub fn ssh_settings(&self, home: &Path, who: &Account) -> Result<(), String> {
        let dir = home.join(".ssh");
        private_dir(&dir, who.uid)?;
        let file = dir.join("config");
        let old = fs::read_to_string(&file).unwrap_or_default();
        if old.lines().any(|l| l.trim() == format!("Host {HOST}")) {
            return Ok(());
        }
        write(&file, &format!("{}\n{old}", ssh_config(&who.name)))?;
        fs::set_permissions(&file, Permissions::from_mode(0o600)).map_err(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(name: &str) -> Account {
        let home = std::env::temp_dir();
        Account {
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
            name: name.into(),
            home,
        }
    }

    #[test]
    fn legacy_ide_cwd_does_not_fall_back_to_another_checkout() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let tools = dir.join("ssh");
        let script = dir.join("mios-ide");
        fs::write(&tools, "#!/bin/bash\n# Local-only test stand-in for ssh. Execute its shell command without any network.\nexec bash -c \"$3\"\n").unwrap();
        fs::set_permissions(&tools, Permissions::from_mode(0o700)).unwrap();
        fs::write(&script, command_script(dir.to_str().unwrap())).unwrap();
        let missing = dir.join("legacy/nonexistent");
        let run = |exact: bool| {
            Command::new("bash")
                .args(["-c", "PWD=$1; source \"$2\" 'printf reached'", "fixture"])
                .arg(&missing)
                .arg(&script)
                .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
                .env(
                    "MIOS_IDE_EXACT_CWD_ROOTS",
                    if exact {
                        dir.join("legacy").to_string_lossy().into_owned()
                    } else {
                        String::new()
                    },
                )
                .output()
                .unwrap()
        };
        let denied = run(true);
        assert_eq!(denied.status.code(), Some(72));
        assert!(!String::from_utf8_lossy(&denied.stdout).contains("reached"));
        let ordinary = run(false);
        assert!(ordinary.status.success());
        assert_eq!(ordinary.stdout, b"reached");
    }

    #[test]
    fn a_mountpoint_left_by_an_earlier_start_is_reused_and_data_is_not_hidden() {
        let state = tempfile::tempdir().expect("state");
        let (uid, at) = (account("user").uid, state.path().join("wt"));
        assert!(free_mountpoint(&at, uid).is_ok());
        fs::create_dir(&at).expect("left behind");
        for _ in 0..2 {
            assert!(free_mountpoint(&at, uid).is_ok());
        }
        assert!(free_mountpoint(&at, uid + 1).is_err());
        fs::set_permissions(&at, Permissions::from_mode(0o777)).expect("mode");
        assert!(free_mountpoint(&at, uid).is_err());
        fs::set_permissions(&at, Permissions::from_mode(0o755)).expect("mode");
        fs::write(at.join("note"), "x").expect("data");
        assert!(free_mountpoint(&at, uid).is_err());
        let link = state.path().join("link");
        std::os::unix::fs::symlink(state.path(), &link).expect("link");
        assert!(free_mountpoint(&link, uid).is_err());
        assert!(free_mountpoint(&at.join("note"), uid).is_err());
    }

    #[test]
    fn legacy_paths_require_opt_in_and_reciprocal_registration() {
        let home = tempfile::tempdir().unwrap();
        let who = account("user");
        let cfg = toml::from_str::<Value>("").unwrap();
        let none = legacy_chatgpt_paths(&cfg, &who, &[], home.path()).unwrap();
        assert!(none.alias.is_none() && none.roots.is_empty() && none.mounts.is_empty());

        let base = home.path().canonicalize().unwrap();
        let common = base.join("common");
        let admin = common.join("worktrees/linked");
        let worktree = base.join("linked");
        fs::create_dir_all(&admin).unwrap();
        fs::create_dir(&worktree).unwrap();
        let dotgit = worktree.join(".git");
        fs::write(&dotgit, format!("gitdir: {}\n", admin.display())).unwrap();
        fs::write(admin.join("gitdir"), format!("{}\n", dotgit.display())).unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        assert!(registered_legacy_worktree(&worktree, &common, who.uid).is_ok());

        fs::write(admin.join("gitdir"), "/not-this-worktree\n").unwrap();
        assert!(registered_legacy_worktree(&worktree, &common, who.uid).is_err());
        fs::write(admin.join("gitdir"), format!("{}\n", dotgit.display())).unwrap();
        fs::remove_file(&dotgit).unwrap();
        std::os::unix::fs::symlink(admin.join("gitdir"), &dotgit).unwrap();
        assert!(registered_legacy_worktree(&worktree, &common, who.uid).is_err());
    }

    #[test]
    fn only_the_operator_gets_the_ide() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let doc = mios_resolver::resolve_merged(Some(&root), false).expect("ssot");
        let cfg = super::super::config(&doc).expect("config");
        assert_eq!(cfg["ide"]["enabled"].as_bool(), Some(true));
        assert!(prepare(&doc, cfg, &account("gaboo"), Path::new("/"))
            .expect("other account")
            .is_none());
    }

    #[test]
    fn the_ide_tools_run_in_the_accounts_own_podman() {
        let command = own_podman();
        for name in ["CONTAINER_HOST", "CONTAINER_CONNECTION"] {
            assert!(
                command.get_envs().any(|(k, v)| k == name && v.is_none()),
                "{name}"
            );
        }
        let code = include_str!("workspace.rs");
        let code = code.split("#[cfg(test)]").next().expect("code");
        assert_eq!(code.matches("Command::new(\"podman\")").count(), 1);
    }

    #[test]
    fn the_tools_container_gets_neither_the_host_root_nor_podman() {
        let source = include_str!("workspace.rs");
        let run = source
            .split("let run = [")
            .nth(1)
            .and_then(|s| s.split("infinity").next())
            .expect("run arguments");
        for host in [
            "podman.sock",
            "system_mount",
            "\"--privileged",
            "--network",
            "/:",
        ] {
            assert!(!run.contains(host), "{host}");
        }
    }

    #[test]
    fn ssh_settings_are_added_once_and_keep_the_rest() {
        let home = tempfile::tempdir().expect("home");
        let who = account("user");
        let ws = Workspace {
            checkouts: "/x".into(),
            at: "/workspaces".into(),
            client: "/x".into(),
            tools: Tools {
                container: "c".into(),
                image: "i".into(),
                sshd: "/usr/sbin/sshd".into(),
                run: vec![],
                ready: Arc::new(Mutex::new(false)),
            },
        };
        private_dir(&home.path().join(".ssh"), who.uid).expect("dir");
        write(&home.path().join(".ssh/config"), "Host mine\n").expect("own entry");
        for _ in 0..2 {
            ws.ssh_settings(home.path(), &who).expect("settings");
        }
        let text = fs::read_to_string(home.path().join(".ssh/config")).expect("config");
        assert_eq!(text.matches("Host mios-ide").count(), 1);
        assert!(text.contains("Host mine"));
        assert!(ws.tools.sshd().contains(&"PermitRootLogin=no".to_string()));
    }
}
