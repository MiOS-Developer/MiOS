// AI-hint: Hands one connection of the operator's IDE ssh socket (stdin and stdout) to sshd in inetd mode inside the running IDE container, with key sign-in only.
// AI-related: usr/share/mios/mios.toml [ide.ssh], usr/lib/systemd/user/mios-ide-ssh.socket, usr/lib/systemd/user/mios-ide-ssh@.service, usr/share/containers/systemd/users/mios-ide.container
use crate::support::{at, config, quiet_pipe, Outcome};
use mios_resolver::{emit, runtime::expand_refs_with, stack_offset_of};
use std::{
    fs::{self, DirBuilder, File, Permissions},
    io::{self, ErrorKind},
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
};

pub const TOOLS: &[crate::Tool] = &[("mios-ide-ssh", main)];

const PODMAN: &str = "/usr/bin/podman";
const SSH_KEYGEN: &str = "/usr/bin/ssh-keygen";
const USAGE: &str = "usage: mios-ide-ssh [-h] {serve,args}";

#[derive(Debug, PartialEq)]
struct Settings {
    state: String,
    sshd: String,
    container: String,
}

fn settings(merged: &toml::Value) -> Outcome<Settings> {
    if at(merged, "ide.ssh.enabled").and_then(toml::Value::as_bool) != Some(true) {
        return Err("[ide.ssh].enabled is not true".into());
    }
    let text =
        |key| at(merged, key).map(|value| value.as_str().map_or(value.to_string(), str::to_owned));
    let mut exports = emit::build_exports_map(merged, stack_offset_of(merged));
    emit::resolve_cross_references(&mut exports);
    exports.retain(|name, _| name.starts_with("MIOS_")); // no other name is a reference
    let expand = |raw: String| {
        expand_refs_with(&raw, |name| exports.get(name).cloned())
            .ok()
            .filter(|full| !full.contains("${"))
            .ok_or_else(|| format!("unresolved reference in {raw:?}"))
    };
    let ide_dir = expand(text("paths.var_ide_dir").ok_or("[paths].var_ide_dir is not set")?)?;
    let ide_dir = ide_dir.trim_end_matches('/');
    let state = normal(&expand(text("ide.ssh.state_dir").unwrap_or_default())?);
    let sshd = text("ide.ssh.sshd").unwrap_or_default();
    // The container mounts the IDE home at the same path; a state folder elsewhere would not be there.
    if !state.starts_with(&format!("{ide_dir}/")) || !sshd.starts_with('/') {
        return Err(format!(
            "[ide.ssh].state_dir {state:?} is not inside {ide_dir} or sshd {sshd:?} is no absolute path"
        )
        .into());
    }
    let container = text("containers.mios-ide.Container.ContainerName");
    Ok(Settings {
        state,
        sshd,
        container: container.unwrap_or_else(|| "mios-ide".into()),
    })
}

/// `path` without `.`, `..` and doubled slashes, links not followed.
fn normal(path: &str) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            part => parts.push(part),
        }
    }
    // POSIX keeps exactly two leading slashes apart from one, and so does the check on the state folder.
    let root = match path.len() - path.trim_start_matches('/').len() {
        0 => "",
        2 => "//",
        _ => "/",
    };
    format!("{root}{}", parts.join("/"))
}

/// Nothing comes from /etc/ssh. Local forwards carry the editor to its server; nothing is opened on the
/// machine for anybody else.
fn sshd_argv(cfg: &Settings) -> Vec<String> {
    let mut argv = [&cfg.sshd, "-i", "-e", "-f", "/dev/null"]
        .map(str::to_owned)
        .to_vec();
    for option in [
        &format!("HostKey={}/host_ed25519", cfg.state),
        &format!("AuthorizedKeysFile={}/authorized_keys", cfg.state),
        "AuthenticationMethods=publickey",
        "PubkeyAuthentication=yes",
        "PasswordAuthentication=no",
        "KbdInteractiveAuthentication=no",
        "UsePAM=no",
        "PermitRootLogin=no",
        "PermitUserEnvironment=no",
        "PidFile=none",
        "AllowTcpForwarding=local",
        "GatewayPorts=no",
        "X11Forwarding=no",
        "PermitTunnel=no",
        "Subsystem=sftp internal-sftp",
    ] {
        argv.extend(["-o".into(), option.to_owned()]);
    }
    argv
}

/// The host key is made once. The operator's keys are copied at every connection, so one added or removed on
/// the host counts from the next; with no keys on the host nobody gets in.
fn prepare(state: &Path, home: &Path) -> Outcome<()> {
    if let Some(parent) = state.parent() {
        fs::create_dir_all(parent)?;
    }
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(state)?;
    fs::set_permissions(state, Permissions::from_mode(0o700))?;
    let key = state.join("host_ed25519");
    if !key.is_file() {
        let made = tempfile::Builder::new()
            .prefix(".key-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(state)?;
        let done = Command::new(SSH_KEYGEN)
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "mios-ide", "-f"])
            .arg(made.path().join("k"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()
            .map_err(|e| format!("{SSH_KEYGEN}: {e}"))?;
        if !done.success() {
            return Err(format!("{SSH_KEYGEN} made no host key: {done}").into());
        }
        // A link never replaces: of two first connections at the same moment, the first key stays.
        match fs::hard_link(made.path().join("k"), &key) {
            Ok(()) => fs::rename(made.path().join("k.pub"), state.join("host_ed25519.pub"))?,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    let mut copy = tempfile::Builder::new()
        .prefix(".tmp-")
        .permissions(Permissions::from_mode(0o600))
        .tempfile_in(state)?;
    let keys = home.join(".ssh/authorized_keys");
    if keys.is_file() {
        let mut from = File::open(&keys).map_err(|e| format!("{}: {e}", keys.display()))?;
        io::copy(&mut from, &mut copy)?;
    }
    copy.persist(state.join("authorized_keys"))?;
    Ok(())
}

/// The command that becomes this connection's sshd, or None while the IDE container is not running.
fn connection(cfg: &Settings, podman: &str, home: &Path) -> Outcome<Option<Command>> {
    let found = Command::new(podman)
        .args(["container", "inspect", "--format", "{{.State.Running}}"])
        .arg(&cfg.container)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{podman}: {e}"))?;
    if !found.status.success() || found.stdout.trim_ascii() != b"true" {
        return Ok(None);
    }
    prepare(Path::new(&cfg.state), home)
        .map_err(|e| format!("cannot prepare {}: {e}", cfg.state))?;
    let mut command = Command::new(podman);
    command
        .args(["exec", "-i", &cfg.container])
        .args(sshd_argv(cfg));
    Ok(Some(command))
}

fn serve(cfg: &Settings) -> Outcome<i32> {
    let home = std::env::home_dir().ok_or("no home folder")?;
    match connection(cfg, PODMAN, &home)? {
        Some(mut command) => Err(format!("{PODMAN}: {}", command.exec()).into()),
        None => {
            let name = &cfg.container;
            eprintln!("[mios-ide-ssh] the IDE container {name} is not running");
            Ok(69)
        }
    }
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let verb = match args[..] {
        [verb @ ("serve" | "args")] => verb,
        ["-h" | "--help"] => {
            println!("{USAGE}");
            return 0;
        }
        _ => {
            eprintln!("{USAGE}\nmios-ide-ssh: error: expected one verb, serve or args");
            return 2;
        }
    };
    let cfg = match config().and_then(|merged| settings(&merged)) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("[mios-ide-ssh] {e}");
            return 78;
        }
    };
    if verb == "args" {
        println!("{}", sshd_argv(&cfg).join("\n"));
        return 0;
    }
    serve(&cfg).unwrap_or_else(|e| {
        eprintln!("[mios-ide-ssh] {e}");
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_accepted_and_refused_as_in_python() {
        let accepted = |state: &str| {
            Ok(Settings {
                state: state.into(),
                sshd: "/usr/sbin/sshd".into(),
                container: "mios-ide".into(),
            })
        };
        let outside = |state: &str, sshd: &str| {
            Err(format!(
                "[ide.ssh].state_dir {state:?} is not inside /v/ide or sshd {sshd:?} is no absolute path"
            ))
        };
        let off = || Err("[ide.ssh].enabled is not true".to_owned());
        let sshd = "sshd = '/usr/sbin/sshd'";
        for (ssh, want) in [
            ("ssh = true".to_owned(), off()),
            (format!("ssh = {{ enabled = false, {sshd} }}"), off()),
            (format!("ssh = {{ enabled = 1, {sshd} }}"), off()),
            (
                format!("ssh = {{ enabled = true, {sshd}, state_dir = '${{MIOS_PATHS_VAR_IDE_DIR}}/ssh' }}"),
                accepted("/v/ide/ssh"),
            ),
            (
                format!("ssh = {{ enabled = true, {sshd}, state_dir = '/v/ide/./a//b/' }}"),
                accepted("/v/ide/a/b"),
            ),
            (
                format!("ssh = {{ enabled = true, {sshd}, state_dir = '/v/ide/../x' }}"),
                outside("/v/x", "/usr/sbin/sshd"),
            ),
            (
                format!("ssh = {{ enabled = true, {sshd}, state_dir = '/v/ide/' }}"),
                outside("/v/ide", "/usr/sbin/sshd"),
            ),
            (
                format!("ssh = {{ enabled = true, {sshd}, state_dir = 'v/ide/ssh' }}"),
                outside("v/ide/ssh", "/usr/sbin/sshd"),
            ),
            (
                format!("ssh = {{ enabled = true, {sshd}, state_dir = '//v/ide/ssh' }}"),
                outside("//v/ide/ssh", "/usr/sbin/sshd"),
            ),
            (
                "ssh = { enabled = true, sshd = 'sshd', state_dir = '/v/ide/ssh' }".into(),
                outside("/v/ide/ssh", "sshd"),
            ),
            (
                format!("ssh = {{ enabled = true, {sshd}, state_dir = '${{NOPE}}/x' }}"),
                Err("unresolved reference in \"${NOPE}/x\"".into()),
            ),
            (
                format!("ssh = {{ enabled = true, {sshd}, state_dir = '/v/ide/${{MIOS_OWN}}' }}"),
                accepted("/v/ide/own"),
            ),
            (
                format!("ssh = {{ enabled = true, {sshd}, state_dir = '/v/ide/${{OWN}}' }}"),
                Err("unresolved reference in \"/v/ide/${OWN}\"".into()),
            ),
        ] {
            let merged = format!("[paths]\nvar_ide_dir = '/v/ide'\n[env]\nMIOS_OWN = 'own'\nOWN = 'own'\n[ide]\n{ssh}\n");
            let got = settings(&toml::from_str(&merged).unwrap()).map_err(|e| e.to_string());
            assert_eq!(got, want, "{ssh}");
        }
    }

    /// As shipped: off, on the loopback only, and one program for each connection.
    #[test]
    fn the_shipped_settings_and_units_keep_it_off_and_local() {
        let repo = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
        let read = |path: &str| fs::read_to_string(repo.join(path)).unwrap();
        let mut vendor: toml::Value = toml::from_str(&read("usr/share/mios/mios.toml")).unwrap();
        let is = |path: &str| {
            at(&vendor, path)
                .unwrap_or_else(|| panic!("no {path}"))
                .clone()
        };
        for off in ["ide.ssh.enabled", "tailscale.serve.routes.ide_ssh.enabled"] {
            assert_eq!(is(off).as_bool(), Some(false), "{off}");
        }
        let units = vendor["units"].as_table().unwrap();
        assert_eq!(
            units["mios-ide-ssh.socket"]["enable"].as_bool(),
            Some(false)
        );
        let holds = |path: &str, name: &str| {
            let list = is(path);
            list.as_array()
                .unwrap()
                .iter()
                .any(|row| row.as_str() == Some(name))
        };
        assert!(
            holds("packages.critical.pkgs", "openssh-server"),
            "the IDE image carries sshd"
        );
        assert!(holds("ports.categories.devtools.members", "ide_ssh"));
        let port = is("ports.ide_ssh").as_integer().unwrap();
        let same = is("ports")
            .as_table()
            .unwrap()
            .values()
            .filter(|v| v.as_integer() == Some(port))
            .count();
        assert_eq!(same, 1, "a port of its own");
        let loopback = is("network.loopback").as_str().unwrap().to_owned();
        for (unit, lines) in [
            (
                "usr/lib/systemd/user/mios-ide-ssh.socket",
                vec![
                    // The tailnet reaches it through [tailscale.serve.routes.ide_ssh].
                    format!("ListenStream=${{MIOS_NETWORK_LOOPBACK:-{loopback}}}:${{MIOS_PORTS_IDE_SSH:-{port}}}"),
                    "Accept=yes".into(),
                    "ConditionUser=1000".into(),
                ],
            ),
            (
                "usr/lib/systemd/user/mios-ide-ssh@.service",
                vec![
                    "ExecStart=/usr/libexec/mios/mios-ide-ssh serve".into(),
                    "StandardInput=socket".into(),
                    "StandardOutput=socket".into(),
                ],
            ),
            (
                "usr/lib/systemd/user-preset/90-mios.preset",
                vec!["disable mios-ide-ssh.socket".into()],
            ),
        ] {
            let text = read(unit);
            for line in lines {
                assert!(text.lines().any(|have| have == line), "{unit}: {line}");
            }
        }
        assert!(settings(&vendor).is_err());
        let ssh = |vendor: &mut toml::Value, key: &str, value: toml::Value| {
            let ide = vendor["ide"]["ssh"].as_table_mut().unwrap();
            ide.insert(key.into(), value);
        };
        ssh(&mut vendor, "enabled", true.into());
        let cfg = settings(&vendor).unwrap();
        assert_eq!(cfg.state, "/var/lib/mios/ide/ssh");
        assert_eq!(
            (cfg.sshd.as_str(), cfg.container.as_str()),
            ("/usr/sbin/sshd", "mios-ide")
        );
        ssh(&mut vendor, "state_dir", "/var/lib/mios/elsewhere".into());
        assert!(settings(&vendor).is_err());
    }

    /// A real sign-in through that command line over a pipe, the way the socket hands a connection on. It starts no
    /// listener.
    #[test]
    fn only_a_key_the_operator_has_now_signs_in() {
        const SSHD: &str = "/usr/sbin/sshd";
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0
            || !Path::new(SSHD).is_file()
            || !Path::new("/usr/bin/ssh").is_file()
        {
            eprintln!("skipped: needs OpenSSH and an ordinary login");
            return;
        }
        // sshd refuses keys below a folder that others can write, such as /tmp.
        let home = std::env::home_dir().unwrap();
        let dir = tempfile::Builder::new()
            .prefix("mios-ide-ssh-")
            .tempdir_in(home)
            .unwrap();
        let path = |name: &str| dir.path().join(name);
        for name in ["mine", "other"] {
            let made = Command::new(SSH_KEYGEN)
                .args(["-q", "-t", "ed25519", "-N", "", "-C", name, "-f"])
                .arg(path(name))
                .status();
            assert!(made.unwrap().success());
        }
        fs::create_dir_all(path("home/.ssh")).unwrap();
        let keys = path("home/.ssh/authorized_keys");
        fs::copy(path("mine.pub"), &keys).unwrap();
        let cfg = Settings {
            state: path("state").to_str().unwrap().into(),
            sshd: SSHD.into(),
            container: String::new(),
        };
        let proxy: Vec<String> = sshd_argv(&cfg)
            .iter()
            .map(|arg| format!("'{arg}'"))
            .collect();
        let signs_in = |options: &[&str]| {
            prepare(Path::new(&cfg.state), &path("home")).unwrap();
            let done = Command::new("/usr/bin/ssh")
                .args([
                    "-F",
                    "/dev/null",
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "StrictHostKeyChecking=accept-new",
                    "-o",
                ])
                .arg(format!("UserKnownHostsFile={}", path("known").display()))
                .args(["-o", &format!("ProxyCommand={}", proxy.join(" "))])
                .args(options)
                .args(["ide", "echo signed-in"])
                .stdin(Stdio::null())
                .output()
                .unwrap();
            (
                done.stdout == b"signed-in\n",
                String::from_utf8_lossy(&done.stderr).into_owned(),
            )
        };
        let (mine, other) = (path("mine"), path("other"));
        let with =
            |key: &Path| signs_in(&["-o", "IdentitiesOnly=yes", "-i", key.to_str().unwrap()]);
        let first = with(&mine);
        assert!(first.0, "{}", first.1);
        assert!(!with(&other).0, "a key the host does not take");
        assert!(
            !signs_in(&[
                "-o",
                "PreferredAuthentications=password,keyboard-interactive"
            ])
            .0
        );
        fs::remove_file(&keys).unwrap();
        assert!(!with(&mine).0, "a key removed on the host counts at once");
    }

    #[test]
    fn a_connection_copies_the_keys_and_runs_sshd_only_in_a_running_container() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        let state = path("ide/ssh");
        let cfg = Settings {
            state: state.to_str().unwrap().into(),
            sshd: "/usr/sbin/sshd".into(),
            container: "mios-ide".into(),
        };
        let stub = path("podman");
        let stub = stub.to_str().unwrap();
        fs::create_dir_all(path("home/.ssh")).unwrap();
        let keys = path("home/.ssh/authorized_keys");
        let mut host_key = Vec::new();
        // What inspect prints and returns, the operator's keys, and whether sshd starts.
        for (running, code, operator, starts) in [
            ("false", 0, Some("a"), false),
            ("true", 125, Some("a"), false),
            ("true", 0, Some("a"), true),
            ("true", 0, Some("b"), true),
            ("true", 0, None, true),
        ] {
            let script = format!(
                "#!/bin/sh\n[ \"$*\" != 'container inspect --format {{{{.State.Running}}}} mios-ide' ] || {{ echo {running}; exit {code}; }}\nprintf '%s\\n' \"$@\"\ncat\n"
            );
            // Written by a child: a descriptor open here for writing could leak into another test's
            // child and make the stub busy.
            let made = Command::new("sh")
                .args(["-c", "printf %s \"$1\" >\"$2\" && chmod 755 \"$2\"", "sh"])
                .args([&script, stub])
                .status();
            assert!(made.unwrap().success());
            match operator {
                Some(text) => fs::write(&keys, text).unwrap(),
                None => fs::remove_file(&keys).unwrap(),
            }
            let command = connection(&cfg, stub, &path("home")).unwrap();
            assert_eq!(command.is_some(), starts, "{running} {code}");
            let Some(mut command) = command else {
                assert!(!state.exists(), "nothing is prepared");
                continue;
            };
            let mut child = command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            io::Write::write_all(&mut child.stdin.take().unwrap(), b"SSH-2.0-x\n").unwrap();
            let said = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
            // The Python's own `args` output, with this test's folder in it.
            let state_dir = &cfg.state;
            let want = format!(
                "exec -i mios-ide /usr/sbin/sshd -i -e -f /dev/null -o HostKey={state_dir}/host_ed25519 -o AuthorizedKeysFile={state_dir}/authorized_keys -o AuthenticationMethods=publickey -o PubkeyAuthentication=yes -o PasswordAuthentication=no -o KbdInteractiveAuthentication=no -o UsePAM=no -o PermitRootLogin=no -o PermitUserEnvironment=no -o PidFile=none -o AllowTcpForwarding=local -o GatewayPorts=no -o X11Forwarding=no -o PermitTunnel=no -o Subsystem=sftp internal-sftp SSH-2.0-x"
            );
            assert_eq!(said.lines().collect::<Vec<_>>().join(" "), want);
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
            let copied = state.join("authorized_keys");
            assert_eq!(fs::read_to_string(&copied).unwrap(), operator.unwrap_or(""));
            assert_eq!((mode(&state), mode(&copied)), (0o700, 0o600));
            let key = fs::read(state.join("host_ed25519")).unwrap();
            assert_eq!(mode(&state.join("host_ed25519")), 0o600);
            assert!(host_key.is_empty() || host_key == key, "made once");
            host_key = key;
            // A folder left open to others is closed again by the next connection.
            fs::set_permissions(&state, Permissions::from_mode(0o755)).unwrap();
            let mut left: Vec<_> = fs::read_dir(&state)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            left.sort();
            assert_eq!(
                left,
                ["authorized_keys", "host_ed25519", "host_ed25519.pub"]
            );
        }
        // First connections at the same moment agree on one key.
        let first = path("first");
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| prepare(&first, &path("home")).unwrap());
            }
        });
        let key = first.join("host_ed25519");
        let public = Command::new(SSH_KEYGEN).arg("-yf").arg(&key).output();
        let public = String::from_utf8(public.unwrap().stdout).unwrap();
        let kept = fs::read_to_string(first.join("host_ed25519.pub")).unwrap();
        assert!(public.starts_with("ssh-ed25519 ") && kept.trim() == public.trim());
        // Keys that cannot be copied end the connection instead of leaving the earlier ones in force.
        fs::remove_file(state.join("authorized_keys")).unwrap();
        fs::create_dir(state.join("authorized_keys")).unwrap();
        assert!(connection(&cfg, stub, &path("home")).is_err());
    }
}
