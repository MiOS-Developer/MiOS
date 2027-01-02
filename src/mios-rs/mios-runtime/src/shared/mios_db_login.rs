// AI-hint: How a program on this machine signs in to PostgreSQL (mios-pgvector): its own role over the peer-authenticated socket, or the configured host, user and password.
// AI-related: usr/lib/mios/mios_db_login.py, usr/libexec/mios/db/mios-db-signin.py, usr/share/mios/mios.toml [pgvector.signin] [shared_login], usr/lib/systemd/system/mios-pgvector-backup.service
//! A program with its own role connects through a socket and the kernel tells PostgreSQL its Linux
//! account, so there is no password. mios-db-signin writes the list of those programs.
use crate::support::{at, run as run_command, Outcome};
use postgres::{config::SslMode, Client, Config, NoTls, SimpleQueryMessage};
use std::{
    collections::HashMap,
    fmt, fs,
    io::{Read, Seek},
    net::SocketAddr,
    ops::{Deref, DerefMut},
    os::{
        fd::OwnedFd,
        unix::{fs::MetadataExt, net::UnixListener, process::CommandExt},
    },
    process::{Child, Command, Stdio},
    sync::{mpsc, OnceLock},
    time::Duration,
};

const FOLDER: &str = "/run/mios-pgvector";
/// What belongs to the login database that all machines share.
pub const SHARED: &str = "/var/lib/mios/login";
const PORT: &str = "MIOS_PORTS_PGVECTOR";

pub const TOOLS: &[crate::Tool] = &[("mios_db_login.py", run)];

/// Has no Debug form, so that no message can print the password.
#[derive(Clone, PartialEq)]
pub struct Login {
    /// A host name or address, or the folder of a socket.
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub dbname: String,
}

/// The login of this program, from its environment.
pub fn login() -> Outcome<Login> {
    login_with(&[])
}

/// The same with some settings given: (MIOS_PGVECTOR_..., value).
pub fn login_with(given: &[(&str, String)]) -> Outcome<Login> {
    let of = |name: &str| given.iter().find(|set| set.0 == name);
    let env = |name: &str| std::env::var(name).ok();
    resolve(
        |name| of(name).map(|set| set.1.clone()).or_else(|| env(name)),
        own_role,
    )
}

impl Login {
    pub fn config(&self) -> Config {
        let mut server = Config::new();
        server.host(&self.host).port(self.port);
        server.user(&self.user).dbname(&self.dbname);
        if !self.password.is_empty() {
            server.password(&self.password);
        }
        server
    }
}

/// Connects within `limit`. The driver limits only the wait for the TCP connection. A server that accepts it
/// and then says nothing, as one that is starting can, is given up here.
pub fn sign_in(mut server: Config, limit: Duration) -> Outcome<Client> {
    server.connect_timeout(limit);
    let (send, answer) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(server.connect(NoTls));
    });
    Ok(answer
        .recv_timeout(limit)
        .map_err(|_| "the server gave no answer in time")??)
}

/// The login with the settings `env` returns; an empty one counts as unset.
fn resolve(
    env: impl Fn(&str) -> Option<String>,
    own_role: impl FnOnce() -> Outcome<Option<String>>,
) -> Outcome<Login> {
    let set = |name: &str| env(name).filter(|value| !value.is_empty());
    let or = |name: &str, default: &str| set(name).unwrap_or_else(|| default.into());
    let port = set(PORT).map_or_else(ssot_port, Ok)?;
    let mut found = Login {
        host: or("MIOS_PGVECTOR_HOST", "localhost"),
        port: port
            .trim()
            .parse()
            .map_err(|_| format!("{PORT} is not a port number: {port:?}"))?,
        user: or("MIOS_PGVECTOR_USER", "mios"),
        password: or("MIOS_PGVECTOR_PASS", ""),
        dbname: or("MIOS_PGVECTOR_DB", "mios"),
    };
    if matches!(found.host.as_str(), "localhost" | "127.0.0.1" | "::1") {
        if let Some(role) = own_role()? {
            found.host = format!("{FOLDER}/socket");
            found.user = role;
            found.password.clear();
        }
    }
    Ok(found)
}

/// `[ports].pgvector` as the resolver exports it. A layer that is broken or that this account may not
/// read is left out, so that a typing error in one file does not cut every program off from the database.
fn ssot_port() -> Outcome<String> {
    static FOUND: OnceLock<String> = OnceLock::new();
    if let Some(port) = FOUND.get() {
        return Ok(port.clone());
    }
    let mut merged = toml::Value::Table(toml::Table::new());
    for path in mios_resolver::layers::resolve_layer_paths(None) {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if let Ok(layer) = text.parse::<toml::Table>() {
            mios_resolver::merge::deep_merge(&mut merged, toml::Value::Table(layer));
        }
    }
    mios_resolver::ports::derive_ports(&mut merged);
    mios_resolver::names::overlay_inputs(&mut merged, |name| std::env::var(name).ok())?;
    let offset = mios_resolver::stack_offset_of(&merged);
    let mut exports = mios_resolver::emit::build_exports_map(&merged, offset);
    mios_resolver::emit::resolve_cross_references(&mut exports);
    let port = exports
        .remove(PORT)
        .filter(|value| !value.is_empty() && !value.contains("${"))
        .ok_or_else(|| format!("{PORT} does not resolve from the layered mios.toml SSOT"))?;
    Ok(FOUND.get_or_init(|| port).clone())
}

/// This program's own role: the one of the systemd service it runs in, else the one of its account.
fn own_role() -> Outcome<Option<String>> {
    let read = |path: &str| match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            Err(format!("{path}: {error}"))
        }
        Err(_) => Ok(None),
    };
    let Some(logins) = read(&format!("{FOLDER}/logins"))? else {
        return Ok(None);
    };
    let Some(cgroup) = read("/proc/self/cgroup")? else {
        return Ok(None);
    };
    role_in(&logins, &cgroup, account)
}

fn role_in(
    logins: &str,
    cgroup: &str,
    account: impl FnOnce() -> Outcome<Option<String>>,
) -> Outcome<Option<String>> {
    if logins.trim().is_empty() {
        return Ok(None);
    }
    let Some(account) = account()? else {
        return Ok(None);
    };
    let mut mine = HashMap::new();
    for line in logins.lines().filter(|line| !line.trim().is_empty()) {
        let words: Vec<_> = line.split_whitespace().collect();
        let [who, service, role] = words[..] else {
            return Err(format!("{FOLDER}/logins: not \"account service role\": {line:?}").into());
        };
        if who == account {
            mine.insert(service, role);
        }
    }
    Ok(cgroup
        .split(['/', '\n'])
        .find_map(|service| mine.get(service))
        .or_else(|| mine.get("*"))
        .map(|role| (*role).to_owned()))
}

/// The name of this process's account. `id` also knows the accounts systemd makes for a service, which
/// a static binary cannot look up itself.
fn account() -> Outcome<Option<String>> {
    let done = run_command(&["id", "-un"], None, Some(Duration::from_secs(5)))?;
    if done.timed_out {
        return Err("id -un gave no answer".into());
    }
    let name = String::from_utf8(done.stdout)?;
    Ok((done.code == 0).then(|| name.trim_end().to_owned()))
}

/// The libpq address of `login`, password included.
pub fn url(login: &Login) -> String {
    format!(
        "postgresql://{}:{}@{}:{}/{}",
        quote(&login.user),
        quote(&login.password),
        quote(&login.host),
        login.port,
        login.dbname
    )
}

fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~".contains(&byte) {
            out.push(byte.into());
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// (machine, connection text) of the login database all machines share, `[shared_login]` of `view`, in
/// their order; empty without one. The machine's own server is reached directly and the others at their
/// address on the tailnet. The key is not in the text. `view` has its ports derived.
pub fn shared(view: &toml::Value, folder: &str) -> Outcome<Vec<(String, String)>> {
    let Some(machines) = at(view, "shared_login.machines") else {
        return Ok(Vec::new());
    };
    let machines = machines
        .as_table()
        .ok_or("[shared_login].machines is not a table")?;
    if machines.is_empty() {
        return Ok(Vec::new());
    }
    let port = at(view, "ports.login_db")
        .and_then(toml::Value::as_integer)
        .ok_or("[ports].login_db is not set")?;
    let me = at(view, "shared_login.machine")
        .and_then(toml::Value::as_str)
        .unwrap_or_default();
    machines
        .iter()
        .map(|(name, address)| {
            let address = address
                .as_str()
                .ok_or_else(|| format!("[shared_login].machines.{name} is not an address"))?;
            let address = if name == me { "127.0.0.1" } else { address };
            Ok((
                name.clone(),
                format!(
                    "host={name} hostaddr={address} port={port} dbname=login user={me} \
                     sslmode=verify-full sslcert={folder}/crt sslrootcert={folder}/machines"
                ),
            ))
        })
        .collect()
}

const PATIENCE: Duration = Duration::from_secs(3);

/// An openssl ends by itself once its connection is closed, and says goodbye to the server first.
struct Tunnel(Child);
impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self.0.wait();
    }
}

/// A connection to the shared login database. The fields end in this order.
pub struct Shared {
    client: Client,
    _tunnel: Tunnel,
}
impl Deref for Shared {
    type Target = Client;
    fn deref(&self) -> &Client {
        &self.client
    }
}
impl DerefMut for Shared {
    fn deref_mut(&mut self) -> &mut Client {
        &mut self.client
    }
}

/// Opens `link`, a libpq text of `shared`. The static binary has no TLS of its own, so
/// openssl carries the connection from a socket only this account reaches. It checks the server as libpq's
/// sslmode=verify-full does: the certificate is one of the file's, and it has the machine's name.
pub fn dial(link: &str, key: &str) -> Outcome<Shared> {
    let link: HashMap<_, _> = link
        .split_whitespace()
        .map(|word| word.split_once('='))
        .collect::<Option<_>>()
        .ok_or("a name or folder has a space in it")?;
    let of = |name: &str| link.get(name).copied().unwrap_or_default();
    // Never a name that would have to be looked up.
    let address = SocketAddr::new(of("hostaddr").parse()?, of("port").parse()?);
    // As libpq: nobody else may read the key, except that root's may be readable for a group.
    let file = fs::metadata(key).map_err(|error| format!("{key}: {error}"))?;
    let others = if file.uid() == 0 { 0o037 } else { 0o077 };
    if !file.is_file() || file.mode() & others != 0 {
        return Err(format!("{key}: not a file that only its owner can read").into());
    }
    let mine = of("sslcert");
    fs::metadata(mine).map_err(|error| format!("{mine}: {error}"))?;
    let near = tempfile::tempdir()?;
    let listener = UnixListener::bind(near.path().join(".s.PGSQL.1"))?;
    let mut config = Config::new();
    config.host_path(near.path()).port(1);
    config.user(of("user")).dbname(of("dbname"));
    config.ssl_mode(SslMode::Disable);
    let (done, connected) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(config.connect(NoTls));
    });
    let stream = listener.accept()?.0;
    let mut said = tempfile::tempfile()?;
    let mut openssl = Command::new("openssl");
    // SAFETY: prctl is async-signal-safe. A kill of this program ends openssl too, also before it has a
    // connection, when it does not look at its input.
    unsafe {
        openssl.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    let mut tunnel = openssl
        // Without -verify the checks are only reported; without -nocommands a "Q" in the data ends it.
        .args(["s_client", "-quiet", "-no_ign_eof", "-nocommands"])
        .args(["-starttls", "postgres", "-min_protocol", "TLSv1.2"])
        .args(["-verify", "9", "-verify_return_error", "-verify_quiet"])
        .args(["-no-CApath", "-no-CAstore", "-CAfile", of("sslrootcert")])
        .args(["-verify_hostname", of("host"), "-servername", of("host")])
        .args(["-cert", mine, "-key", key])
        .args(["-connect", &address.to_string()])
        .stdin(Stdio::from(OwnedFd::from(stream.try_clone()?)))
        .stdout(Stdio::from(OwnedFd::from(stream)))
        .stderr(said.try_clone()?)
        .spawn()
        .map_err(|error| format!("openssl: {error}"))?;
    // It holds the socket too, and then the end of openssl would not end the connection.
    drop(openssl);
    let failed = match connected.recv_timeout(PATIENCE) {
        Ok(Ok(client)) => {
            return Ok(Shared {
                client,
                _tunnel: Tunnel(tunnel),
            })
        }
        Ok(Err(error)) => Some(error),
        Err(_) => None,
    };
    let _ = tunnel.kill();
    let _ = tunnel.wait();
    let Some(error) = failed else {
        return Err("no answer in time".into());
    };
    if let Some(answer) = error.as_db_error() {
        return Err(answer.to_string().into());
    }
    let mut why = String::new();
    said.rewind()?;
    said.read_to_string(&mut why)?;
    Err(reason(&why).into())
}

/// The first error openssl names: a failed check, or an entry of its error queue
/// (thread:error:code:library:function:reason:file:line:data).
fn reason(said: &str) -> String {
    let Some(line) = said.lines().find(|line| line.contains("error:")) else {
        return match said.trim() {
            "" => "the server closed the connection or has no TLS".into(),
            said => format!("the connection ended: {said}"),
        };
    };
    match line.splitn(9, ':').collect::<Vec<_>>()[..] {
        [_, "error", _, _, _, reason, _, _, data] => format!("{reason} {data}").trim().to_owned(),
        _ => line.to_owned(),
    }
}

/// The first value of the first row that `sql` gives at `link`, as text.
pub fn ask_shared(link: &str, key: &str, sql: &str) -> Outcome<String> {
    let rows = dial(link, key)?.simple_query(sql)?;
    let row = rows.iter().find_map(|message| match message {
        SimpleQueryMessage::Row(row) => row.get(0),
        _ => None,
    });
    Ok(row.ok_or("no answer")?.to_owned())
}

/// `mios_db_login.py COMMAND...`: become a program of PostgreSQL that finds this login in its environment.
pub fn run(args: &[String]) -> i32 {
    let failed = |error: &dyn fmt::Display| {
        eprintln!("mios_db_login: {error}");
        1
    };
    let login = match login() {
        Ok(login) => login,
        Err(error) => return failed(&error),
    };
    let Some((program, rest)) = args.split_first() else {
        return failed(&"no command given");
    };
    let error = Command::new(program)
        .args(rest)
        .env("PGHOST", login.host)
        .env("PGPORT", login.port.to_string())
        .env("PGUSER", login.user)
        .env("PGPASSWORD", login.password)
        .env("PGDATABASE", login.dbname)
        .exec();
    failed(&format_args!("{program}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        net::{TcpListener, TcpStream},
    };

    #[test]
    fn a_silent_server_is_given_up() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut server = Config::new();
        let port = silent.local_addr().unwrap().port();
        server.host("127.0.0.1").port(port).user("mios");
        let error = sign_in(server, Duration::from_millis(300)).err().unwrap();
        assert_eq!(error.to_string(), "the server gave no answer in time");
    }

    #[test]
    fn a_login_comes_from_the_role_list_and_the_settings() {
        let ai = "mios-ai";
        let list =
            "mios-ai mios-daemon.service mios_daemon\nmios-ai * mios_agents\nroot * mios\n\n";
        let socket = "/run/mios-pgvector/socket";
        let daemon = "0::/system.slice/mios-daemon.service\n";
        let person = "0::/user.slice\n";
        let made = |host: &str, user: &str, password: &str| Login {
            host: host.into(),
            port: 8600,
            user: user.into(),
            password: password.into(),
            dbname: "mios".into(),
        };
        let own = |user| Some(made(socket, user, ""));
        let common = || Some(made("localhost", "mios", "x"));
        let remote = Some(made("db.example", "mios", ""));
        let moved = Some(Login {
            port: 8601,
            ..made(socket, "mios", "")
        });
        let pass = ("MIOS_PGVECTOR_PASS", "x");
        let host = ("MIOS_PGVECTOR_HOST", "db.example");
        for (label, account, cgroup, logins, set, expected) in [
            ("service", ai, daemon, list, pass, own("mios_daemon")),
            ("account", ai, person, list, pass, own("mios_agents")),
            ("not listed", "editor", daemon, list, pass, common()),
            ("empty list", ai, daemon, "\n", pass, common()),
            ("other host", ai, daemon, list, host, remote),
            ("port", "root", "", list, (PORT, " 8601 "), moved),
            ("bad port", "editor", "", list, (PORT, "abc"), None),
            ("bad list", "editor", "0::/\n", "a b\n", pass, None),
        ] {
            let env = |name: &str| {
                let row = [set, (PORT, "8600")].into_iter().find(|row| row.0 == name);
                row.map(|row| row.1.to_owned())
            };
            let role = || role_in(logins, cgroup, || Ok(Some(account.into())));
            // Not assert_eq: a Login cannot be printed.
            assert!(resolve(env, role).ok() == expected, "{label}");
        }
        let named = |name: &str| {
            let rows = [
                ("MIOS_PGVECTOR_HOST", "h"),
                (PORT, "5544"),
                ("MIOS_PGVECTOR_USER", "u"),
                ("MIOS_PGVECTOR_PASS", "p"),
                ("MIOS_PGVECTOR_DB", "d"),
            ];
            let row = rows.into_iter().find(|row| row.0 == name);
            row.map(|row| row.1.to_owned())
        };
        let all = resolve(named, || Ok(Some("unused".into()))).unwrap();
        let wanted = Login {
            port: 5544,
            dbname: "d".into(),
            ..made("h", "u", "p")
        };
        assert!(all == wanted, "every setting named");
        assert_eq!(
            url(&all),
            "postgresql://u:p@h:5544/d",
            "every setting named"
        );
        assert!(account().unwrap().is_some());
        assert_eq!(role_in(list, "", || Ok(None)).unwrap(), None);

        let odd = Login {
            dbname: "m x".into(),
            ..made("::1", "a b@/~é", "p:%?")
        };
        // The address Python builds.
        assert_eq!(
            url(&odd),
            "postgresql://a%20b%40%2F~%C3%A9:p%3A%25%3F@%3A%3A1:8600/m x"
        );
        let address = url(&made(socket, "a", ""));
        assert_eq!(
            address,
            "postgresql://a:@%2Frun%2Fmios-pgvector%2Fsocket:8600/mios"
        );
        let read: postgres::Config = address.parse().unwrap();
        assert_eq!(
            read.get_hosts(),
            [postgres::config::Host::Unix(socket.into())]
        );

        let machines = |text: &str| shared(&toml::from_str(text).unwrap(), "/x");
        let row = |name: &str, address: &str| {
            let tail = "port=8610 dbname=login user=b sslmode=verify-full sslcert=/x/crt sslrootcert=/x/machines";
            (
                name.to_owned(),
                format!("host={name} hostaddr={address} {tail}"),
            )
        };
        assert_eq!(
            machines(
                "[ports]\nlogin_db = 8610\n[shared_login]\nmachine = 'b'\n\
                 machines = { b = '100.64.0.2', a = '100.64.0.1' }"
            )
            .unwrap(),
            [row("b", "127.0.0.1"), row("a", "100.64.0.1")]
        );
        assert!(machines("[shared_login]\nmachines = {}")
            .unwrap()
            .is_empty());
        assert!(machines("[shared_login.machines]\na = 'x'").is_err());
    }

    #[test]
    fn a_command_finds_the_login_in_its_environment() {
        // `run` replaces the process, so this test starts itself again for each case.
        if let Ok(line) = std::env::var("MIOS_TEST_COMMAND") {
            let args: Vec<String> = line.split('\t').map(str::to_owned).collect();
            std::process::exit(run(&args));
        }
        let root = tempfile::tempdir().unwrap();
        let [vendor, host] = ["usr/share/mios", "etc/mios"].map(|folder| {
            let folder = root.path().join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            folder.join("mios.toml")
        });
        let ports = "[ports]\npgvector = 1\n[ports.categories.data]\nbase = 7000\nstride = 5\n\
                     members = ['other', 'pgvector']\n";
        let broken = "[ports.categories.data\nbase = 1";
        let show = "sh\t-c\techo \"=$PGHOST $PGPORT $PGUSER $PGPASSWORD $PGDATABASE\"; exit 7";
        let shown = "=db.example 7005 mios s3 mios\n";
        for (label, layer, text, command, code, says) in [
            ("vendor", &vendor, ports, show, 7, shown),
            ("broken layer left out", &host, broken, show, 7, shown),
            (
                "no program",
                &host,
                broken,
                "/no/such",
                1,
                "/no/such: No such file",
            ),
            ("no port", &vendor, "[ports]\n", show, 1, "does not resolve"),
        ] {
            std::fs::write(layer, text).unwrap();
            let done = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("shared::mios_db_login::tests::a_command_finds_the_login_in_its_environment")
                .env_clear()
                .env("PATH", std::env::var("PATH").unwrap())
                .env("HOME", root.path())
                .env("MIOS_TOML_ROOT", root.path())
                .env("MIOS_PGVECTOR_HOST", "db.example")
                .env("MIOS_PGVECTOR_PASS", "s3")
                .env("MIOS_TEST_COMMAND", command)
                .output()
                .unwrap();
            assert_eq!(done.status.code(), Some(code), "{label}: {done:?}");
            if code == 7 {
                let out = String::from_utf8_lossy(&done.stdout);
                assert!(out.ends_with(says), "{label}: {out}");
            } else {
                let error = String::from_utf8_lossy(&done.stderr);
                assert!(
                    error.contains(says) && !error.contains("s3"),
                    "{label}: {error}"
                );
            }
        }
    }

    #[test]
    fn links_are_read_and_failures_have_a_short_reason() {
        // An address is never a name, and nothing is left out.
        for (link, expected) in [
            ("hostaddr=localhost port=1", "invalid IP address syntax"),
            (
                "hostaddr=::1 port=1",
                "/no/key: No such file or directory (os error 2)",
            ),
            (
                "hostaddr=::1 port=1 user=a b",
                "a name or folder has a space in it",
            ),
        ] {
            let error = dial(link, "/no/key").err().unwrap().to_string();
            assert_eq!(error, expected, "{link}");
        }
        for (said, expected) in [
            (
                "40C7:error:8000006F:system library:BIO_connect:Connection refused:../b.c:114:calling connect()\nconnect:errno=111\n",
                "Connection refused calling connect()",
            ),
            (
                "depth=0 CN = a\nverify error:num=62:hostname mismatch\n40C7:error:0A000086:x\n",
                "verify error:num=62:hostname mismatch",
            ),
            ("write:errno=104\n", "the connection ended: write:errno=104"),
            ("", "the server closed the connection or has no TLS"),
        ] {
            assert_eq!(reason(said), expected, "{said}");
        }
    }

    fn certificate(folder: &std::path::Path, name: &str) {
        let made = Command::new("openssl")
            .args(["req", "-x509", "-newkey", "ec", "-pkeyopt"])
            .args(["ec_paramgen_curve:P-256", "-nodes", "-days", "2"])
            .args(["-subj", &format!("/CN={name}"), "-addext"])
            .arg(format!("subjectAltName=DNS:{name}"))
            .args(["-addext", "basicConstraints=critical,CA:FALSE"])
            .args(["-keyout", &format!("{name}.key"), "-out", name])
            .current_dir(folder)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    /// Dials a server that has the certificate of `a` and lets in anyone who shows that of `me`.
    fn dialled(folder: &std::path::Path, host: &str, known: &str) -> Outcome<String> {
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let inner = free.local_addr().unwrap();
        drop(free);
        let mut tls = Command::new("openssl")
            .args(["s_server", "-quiet", "-naccept", "1", "-cert", "a"])
            .args(["-key", "a.key", "-CAfile", "me", "-Verify", "1"])
            .args(["-verify_return_error", "-accept", &inner.to_string()])
            .current_dir(folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let (mut answers, mut asked) = (tls.stdin.take().unwrap(), tls.stdout.take().unwrap());
        let front = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = front.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut client = front.accept().unwrap().0;
            client.read_exact(&mut [0; 8]).unwrap();
            let mut server = loop {
                match TcpStream::connect(inner) {
                    Ok(server) => break server,
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            };
            client.write_all(b"S").unwrap();
            let (mut from, mut to) = (client.try_clone().unwrap(), server.try_clone().unwrap());
            std::thread::spawn(move || std::io::copy(&mut from, &mut to));
            let _ = std::io::copy(&mut server, &mut client);
        });
        std::thread::spawn(move || {
            if asked.read(&mut [0; 512]).unwrap() > 0 {
                // AuthenticationOk, ReadyForQuery
                let ready = b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I";
                answers.write_all(ready).unwrap();
                if asked.read(&mut [0; 512]).unwrap() > 0 {
                    // One row with one text, "[]".
                    let row =
                        b"T\0\0\0\x1a\0\x01r\0\0\0\0\0\0\0\0\0\0\x19\xff\xff\xff\xff\xff\xff\0\0\
                                D\0\0\0\x0c\0\x01\0\0\0\x02[]C\0\0\0\x0dSELECT 1\0Z\0\0\0\x05I";
                    answers.write_all(row).unwrap();
                }
                let _ = asked.read_to_end(&mut Vec::new());
            }
        });
        let at = |name: &str| folder.join(name).to_str().unwrap().to_owned();
        let link = format!(
            "host={host} hostaddr=127.0.0.1 port={port} dbname=login user=me sslmode=verify-full \
             sslcert={} sslrootcert={}",
            at("me"),
            at(known)
        );
        let said = ask_shared(&link, &at("me.key"), "SELECT");
        let _ = tls.kill();
        let _ = tls.wait();
        said
    }

    #[test]
    fn only_a_known_server_with_the_right_name_is_talked_to() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        certificate(folder, "a");
        certificate(folder, "me");
        let refused = |host, known| dialled(folder, host, known).err().unwrap().to_string();
        assert_eq!(dialled(folder, "a", "a").unwrap(), "[]");
        assert_eq!(refused("b", "a"), "verify error:num=62:hostname mismatch");
        assert!(refused("a", "me").starts_with("verify error:num=18:"));
        let key = folder.join("me.key");
        fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(refused("a", "a").ends_with("not a file that only its owner can read"));
    }
}
