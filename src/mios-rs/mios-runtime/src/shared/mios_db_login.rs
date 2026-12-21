// AI-hint: How a program on this machine signs in to PostgreSQL (mios-pgvector): its own role over the peer-authenticated socket, or the configured host, user and password.
// AI-related: usr/lib/mios/mios_db_login.py, usr/libexec/mios/db/mios-db-signin.py, usr/share/mios/mios.toml [pgvector.signin] [shared_login], usr/lib/systemd/system/mios-pgvector-backup.service
//! A program with its own role connects through a socket and the kernel tells PostgreSQL its Linux
//! account, so there is no password. mios-db-signin writes the list of those programs.
use crate::support::{at, run as run_command, Outcome};
use std::{
    collections::HashMap, fmt, os::unix::process::CommandExt, process::Command, sync::OnceLock,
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
    resolve(|name| std::env::var(name).ok(), own_role)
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

    const LOGINS: &str =
        "mios-ai mios-daemon.service mios_daemon\nmios-ai * mios_agents\nroot * mios\n\n";

    fn takes(account: &str, cgroup: &str, logins: &str, env: &[(&str, &str)]) -> Outcome<Login> {
        resolve(
            |name| {
                let found = env.iter().find(|row| row.0 == name);
                found
                    .map(|row| row.1.to_owned())
                    .or_else(|| (name == PORT).then(|| "8600".into()))
            },
            || role_in(logins, cgroup, || Ok(Some(account.into()))),
        )
    }

    fn made(host: &str, user: &str, password: &str) -> Login {
        Login {
            host: host.into(),
            port: 8600,
            user: user.into(),
            password: password.into(),
            dbname: "mios".into(),
        }
    }

    #[test]
    fn a_program_takes_the_role_of_its_service_then_of_its_account() {
        let socket = "/run/mios-pgvector/socket";
        let daemon = "0::/system.slice/mios-daemon.service\n";
        let secret = [("MIOS_PGVECTOR_PASS", "x")];
        for (account, cgroup, logins, expected) in [
            ("mios-ai", daemon, LOGINS, made(socket, "mios_daemon", "")),
            (
                "mios-ai",
                "0::/user.slice\n",
                LOGINS,
                made(socket, "mios_agents", ""),
            ),
            ("editor", daemon, LOGINS, made("localhost", "mios", "x")),
            ("mios-ai", daemon, "\n", made("localhost", "mios", "x")),
        ] {
            assert!(takes(account, cgroup, logins, &secret).unwrap() == expected);
        }
        let remote = [("MIOS_PGVECTOR_HOST", "db.example")];
        let there = takes("mios-ai", daemon, LOGINS, &remote).unwrap();
        assert!(there == made("db.example", "mios", ""));
    }

    #[test]
    fn an_account_has_a_name_or_no_role() {
        assert!(account().unwrap().is_some());
        assert_eq!(role_in(LOGINS, "", || Ok(None)).unwrap(), None);
    }

    #[test]
    fn a_bad_list_or_port_is_an_error() {
        assert!(takes("editor", "0::/\n", "a b\n", &[]).is_err());
        assert!(takes("editor", "", LOGINS, &[(PORT, "abc")]).is_err());
        assert_eq!(
            takes("root", "", LOGINS, &[(PORT, " 8601 ")]).unwrap().port,
            8601
        );
    }

    #[test]
    fn the_address_is_the_one_python_builds_and_the_driver_reads_the_socket() {
        let odd = Login {
            host: "::1".into(),
            port: 8600,
            user: "a b@/~é".into(),
            password: "p:%?".into(),
            dbname: "m x".into(),
        };
        assert_eq!(
            url(&odd),
            "postgresql://a%20b%40%2F~%C3%A9:p%3A%25%3F@%3A%3A1:8600/m x"
        );
        let socket = url(&made("/run/mios-pgvector/socket", "a", ""));
        assert_eq!(
            socket,
            "postgresql://a:@%2Frun%2Fmios-pgvector%2Fsocket:8600/mios"
        );
        let read: postgres::Config = socket.parse().unwrap();
        assert_eq!(
            read.get_hosts(),
            [postgres::config::Host::Unix(
                "/run/mios-pgvector/socket".into()
            )]
        );
    }

    #[test]
    fn shared_names_every_machine_in_order() {
        let view: toml::Value = toml::from_str(
            "[ports]\nlogin_db = 8610\n[shared_login]\nmachine = 'b'\n\
             machines = { b = '100.64.0.2', a = '100.64.0.1' }",
        )
        .unwrap();
        let text = |name: &str, address: &str| {
            let tail = "port=8610 dbname=login user=b sslmode=verify-full sslcert=/x/crt sslrootcert=/x/machines";
            (
                name.to_owned(),
                format!("host={name} hostaddr={address} {tail}"),
            )
        };
        assert_eq!(
            shared(&view, "/x").unwrap(),
            [text("b", "127.0.0.1"), text("a", "100.64.0.1")]
        );
        let none: toml::Value = toml::from_str("[shared_login]\nmachines = {}").unwrap();
        assert!(shared(&none, SHARED).unwrap().is_empty());
        let no_port: toml::Value = toml::from_str("[shared_login.machines]\na = 'x'").unwrap();
        assert!(shared(&no_port, SHARED).is_err());
    }

    /// Runs only in the process the next test starts, because `run` replaces the process.
    #[test]
    #[ignore = "started by the_command_finds_the_login_in_its_environment"]
    fn become_the_command() {
        let line = std::env::var("MIOS_TEST_COMMAND").unwrap();
        let args: Vec<String> = line.split('\t').map(str::to_owned).collect();
        std::process::exit(run(&args));
    }

    #[test]
    fn the_command_finds_the_login_in_its_environment() {
        let root = tempfile::tempdir().unwrap();
        let vendor = root.path().join("usr/share/mios");
        std::fs::create_dir_all(&vendor).unwrap();
        let config = "[ports]\npgvector = 1\n[ports.categories.data]\nbase = 7000\nstride = 5\n\
                      members = ['other', 'pgvector']\n";
        std::fs::write(vendor.join("mios.toml"), config).unwrap();
        let start = |command: &str, root: &std::path::Path| {
            Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "--nocapture"])
                .arg("shared::mios_db_login::tests::become_the_command")
                .env_clear()
                .env("PATH", std::env::var("PATH").unwrap())
                .env("HOME", root)
                .env("MIOS_TOML_ROOT", root)
                .env("MIOS_PGVECTOR_HOST", "db.example")
                .env("MIOS_PGVECTOR_PASS", "s3")
                .env("MIOS_TEST_COMMAND", command)
                .output()
                .unwrap()
        };
        let show = "sh\t-c\techo \"=$PGHOST $PGPORT $PGUSER $PGPASSWORD $PGDATABASE\"; exit 7";
        let done = start(show, root.path());
        let out = String::from_utf8_lossy(&done.stdout).into_owned();
        assert_eq!(done.status.code(), Some(7), "{done:?}");
        assert!(out.ends_with("=db.example 7005 mios s3 mios\n"), "{out}");

        // A broken layer above the vendor's is left out.
        let host = root.path().join("etc/mios");
        std::fs::create_dir_all(&host).unwrap();
        std::fs::write(host.join("mios.toml"), "[ports.categories.data\nbase = 1").unwrap();
        let done = start(show, root.path());
        assert!(String::from_utf8_lossy(&done.stdout).ends_with("=db.example 7005 mios s3 mios\n"));

        let missing = start("/no/such", root.path());
        assert_eq!(missing.status.code(), Some(1));
        let said = String::from_utf8_lossy(&missing.stderr).into_owned();
        assert!(
            said.contains("/no/such: No such file") && !said.contains("s3"),
            "{said}"
        );

        std::fs::write(vendor.join("mios.toml"), "[ports]\n").unwrap();
        let unset = start(show, root.path());
        assert_eq!(unset.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&unset.stderr).contains("does not resolve"));
    }
}
