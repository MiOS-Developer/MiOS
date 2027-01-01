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
        "#!/bin/bash\n# Runs a command with the MiOS IDE's tools, in this folder; without one, opens a shell there.\ncase $# in 0) run='exec bash -l' ;; 1) run=$1 ;; *) run=$(printf '%q ' \"$@\") ;; esac\n[[ -t 0 && -t 1 ]] && tty=-t || tty=-T\nexec ssh $tty {HOST} \"bash -lc $(printf %q \"cd $(printf %q \"$PWD\") 2>/dev/null || cd {root}; $run\")\"\n"
    )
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
