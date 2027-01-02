// AI-hint: Tests of who may use PostgreSQL and of the login database that machines share, on real throwaway servers.
// AI-related: src/mios-rs/mios-tests/src/database_and_storage.rs, usr/libexec/mios/db/mios-db-signin.py, usr/libexec/mios/db/mios-login-db.py, usr/libexec/mios/db/mios-pgvector-copy.py, usr/share/mios/postgres/login-db.sh, usr/lib/mios/mios_db_login.py
use crate::support::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::{
        fs::{chown, symlink, MetadataExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

type Outcome<T> = Result<T, Box<dyn Error>>;
const TOML: &str = "usr/share/mios/mios.toml";

pub(super) const CASES: &[Case] = &[
    (
        "sign-in files are the same on every installation",
        same_files,
    ),
    ("programs move to their own login step by step", steps),
    (
        "Python programs take the login that is theirs",
        python_login,
    ),
    ("every login has the rights its program needs", rights),
    (
        "a real server lets in only programs with a login",
        signed_in,
    ),
    ("two machines share one login database", shared_login),
    ("the login database keeps each machine's dumps", copies),
    ("Patroni and its vote follow the shipped settings", patroni),
    ("the database containers use the sign-in files", containers),
];

fn wait(what: &str, until: impl Fn() -> bool) -> Check {
    let end = Instant::now() + Duration::from_secs(60);
    while !until() {
        if Instant::now() > end {
            return Err(format!("not after 60 seconds: {what}").into());
        }
        sleep(Duration::from_millis(200));
    }
    Ok(())
}

fn free_port() -> u16 {
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    free.local_addr().unwrap().port()
}

fn is_root() -> bool {
    fs::metadata("/proc/self").unwrap().uid() == 0
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// The build that tools/lib/miosd.sh starts for this tool.
fn miosd_file(tool: &str) -> Outcome<PathBuf> {
    let find =
        r#"exec() { [[ $1 != -a ]] || shift 2; echo "$1"; builtin exit 0; }; . tools/lib/miosd.sh"#;
    let found = run("bash").args(["-c", find, "tools/lib/miosd.sh", tool]);
    // Sourced, so BASH_SOURCE is the launcher and it finds this checkout.
    Ok(PathBuf::from(found.ok()?.trim()))
}

/// The folder with PostgreSQL's server programs; Debian keeps them off PATH.
fn postgres_programs() -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let debian = fs::read_dir("/usr/lib/postgresql").into_iter().flatten();
    let debian = debian.flatten().map(|version| version.path().join("bin"));
    std::env::split_paths(&path)
        .chain(debian)
        .find(|dir| dir.join("initdb").is_file())
}

/// Splits at spaces, but not between single quotes.
fn words(line: &str) -> Vec<String> {
    let word = regex::Regex::new(r"'([^']*)'|(\S+)").unwrap();
    let words = word.captures_iter(line);
    words
        .map(|c| c[c.len() - 1 - usize::from(c.get(2).is_none())].to_owned())
        .collect()
}
/// The rows of a table written as text, with `|` between their cells.
fn cells<const N: usize>(table: &'static str) -> impl Iterator<Item = [&'static str; N]> {
    let lines = table.lines().filter(|line| !line.trim().is_empty());
    lines.map(|line| {
        let cells: Vec<_> = line.split('|').map(str::trim).collect();
        cells
            .try_into()
            .unwrap_or_else(|_| panic!("not {N} cells: {line}"))
    })
}

const NOBODY: u32 = 65534;
const SETPRIV: &str = "setpriv --reuid=65534 --regid=65534 --clear-groups";

/// PATH with PostgreSQL's server programs.
fn path() -> String {
    let programs = postgres_programs().unwrap_or_default();
    format!("{}:{}", programs.display(), std::env::var("PATH").unwrap())
}
/// Runs a command as another account, if this one may: PostgreSQL's server refuses root.
fn user(uid: u32, line: &str) -> Run {
    let ids = SETPRIV.replace("65534", &uid.to_string());
    let line = words(&if is_root() {
        format!("{ids} {line}")
    } else {
        line.into()
    });
    run(&line[0]).args(&line[1..]).env("PATH", path())
}

/// A folder of that ordinary account.
fn folder_for_user() -> Outcome<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755))?;
    if is_root() {
        chown(dir.path(), Some(NOBODY), Some(NOBODY))?;
    }
    Ok(dir)
}

fn signal(name: &str, pids: &[String]) {
    let _ = Command::new("kill")
        .args(["-s", name, "--"])
        .args(pids)
        .stderr(Stdio::null())
        .status();
}

// --- Who may use mios-pgvector --------------------------------------------------------------------------------------

type Files = BTreeMap<String, String>;

/// What mios-db-signin writes with this mios.toml and this machine's own settings, without the random password.
fn signin(vendor: &str, host: &str, env: &[(&str, &str)]) -> Outcome<Files> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    fs::create_dir_all(out.join("socket"))?;
    write(&dir.path().join("mios.toml"), vendor);
    write(&dir.path().join("host.toml"), host);
    // This machine need not have the server's account.
    let own = fs::metadata(&out)?;
    let account = format!("mios-pgvector:x:{}:{}::/:/bin/sh", own.uid(), own.gid());
    let getent = format!("#!/bin/sh\necho {account}\n");
    stand_in(&dir.path().join("bin"), "getent", &getent);
    let mut tool = miosd("mios-db-signin.py")
        .args([&out])
        .path_first(&dir.path().join("bin"))
        .env("MIOS_TOML", dir.path().join("mios.toml"))
        .env("MIOS_HOST_TOML", dir.path().join("host.toml"));
    for (name, value) in env {
        tool = tool.env(name, value);
    }
    tool.ok()?;
    assert_eq!(mode(&out.join("first.env")), 0o600);
    fs::remove_file(out.join("first.env"))?;
    fs::remove_dir(out.join("socket"))?;
    fs::read_dir(&out)?
        .map(|entry| {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            Ok((name, fs::read_to_string(entry.path())?))
        })
        .collect()
}

fn same_files() -> Check {
    let image = signin(text(TOML), "", &[("container", "oci")])?;
    let names: Vec<_> = image.keys().map(String::as_str).collect();
    assert_eq!(
        names.join(" "),
        "logins passwd pg_hba.conf pg_ident.conf roles.sql"
    );
    let windows = text(TOML).replace("\r\n", "\n").replace('\n', "\r\n");
    for (kind, vendor, env) in [
        ("overlay", text(TOML), &[][..]),
        ("package", text(TOML), &[("MIOS_LIVE_APPLY", "1")]),
        ("Windows", &windows, &[("WSL_DISTRO_NAME", "MiOS")]),
    ] {
        assert_eq!(signin(vendor, "", env)?, image, "{kind}");
    }
    // An overlay gets only what is tracked, and each of these brings all of usr/.
    let needed = r"^usr/(lib/mios/mios_(toml|db_login)\.py|libexec/mios/db/mios-db-signin\.py)$";
    assert_eq!(files(needed).len(), 3);
    for (script, line) in [
        ("automation/install-fhs.sh", "for d in usr etc var srv; do"),
        ("installation/mios-install.sh", "mios_root_merge / "),
        ("Containerfile", "automation/01-system-files-overlay.sh"),
    ] {
        has(text(script), &[line])?;
    }
    Ok(())
}

fn roles() -> &'static toml::Table {
    setting(&["pgvector", "signin", "roles"])
        .as_table()
        .unwrap()
}
/// The roles that a program signs in with.
fn logins() -> BTreeSet<&'static str> {
    let own = roles()
        .iter()
        .filter(|(_, role)| role.get("account").is_some());
    own.map(|(name, _)| name.as_str()).collect()
}

fn steps() -> Check {
    let with = |host: &str| signin(text(TOML), &format!("[pgvector.signin]\n{host}\n"), &[]);
    let (shipped, mut moved) = (with("")?, with("moved = ['mios_daemon']")?);
    assert_eq!(shipped["logins"].trim(), "", "nothing changes as shipped");
    has(&shipped["pg_hba.conf"], &["trust"])?;
    let one = moved
        .insert("logins".into(), shipped["logins"].clone())
        .unwrap();
    assert_eq!(one.trim(), "mios-ai mios-daemon.service mios_daemon");
    assert_eq!(moved, shipped, "a move changes only the list of logins");

    let closed = with("closed = true")?;
    let split = |name: &str| -> Vec<Vec<String>> { closed[name].lines().map(words).collect() };
    assert_eq!(
        split("pg_hba.conf").concat().join(" "),
        "local all all peer map=mios"
    );
    let listed = split("logins");
    let listed: BTreeSet<_> = listed.iter().filter_map(|line| line.get(2)).collect();
    assert!(
        listed.into_iter().eq(logins()),
        "every program has its own login"
    );
    has(&closed["roles.sql"], &["ALTER ROLE \"mios\" PASSWORD NULL"])?;
    lacks(&shipped["roles.sql"], &["PASSWORD NULL"])?;
    let mut admins = split("pg_ident.conf");
    admins.retain(|line| line.len() == 3 && ["all", "mios"].contains(&&*line[2]));
    let mut admins: Vec<_> = admins.iter().map(|line| &*line[1]).collect();
    admins.sort_unstable();
    assert_eq!(admins, ["mios-pgvector", "root", "root"]);
    lacks(&closed.into_values().collect::<String>(), &["mios-editor"])
}

/// The library mios_db_login.py as Python programs use it, with this list, Linux account and service.
fn python_login() -> Check {
    const ASK: &str = r#"
import pwd, sys, types
sys.path.insert(0, "usr/lib/mios")
import mios_db_login as db
folder, account, service, host = sys.argv[1:]
db.FOLDER = folder
db.open = lambda path, **how: open(folder + "/cgroup" if path == "/proc/self/cgroup" else path, **how)
pwd.getpwuid = lambda _: types.SimpleNamespace(pw_name=account)
found = db.login({"MIOS_PORTS_PGVECTOR": "8600", "MIOS_PGVECTOR_HOST": host})
print(found["user"], db.url(found).replace(db.quote(folder, safe=""), "%2Ff"))
"#;
    let dir = tempfile::tempdir()?;
    let path = |name: &str| dir.path().join(name);
    let listed = "mios-ai mios-daemon.service mios_daemon\nmios-ai * mios_agents\nroot * mios\n";
    for [label, account, service, list, host, login, at] in cells(
        "a service           | mios-ai     | daemon | listed |            | mios_daemon | %2Ff%2Fsocket
         another program     | mios-ai     | mcp    | listed |            | mios_agents | %2Ff%2Fsocket
         not listed          | mios-editor | daemon | listed |            | mios        | localhost
         an empty list       | mios-ai     | daemon | empty  |            | mios        | localhost
         no list             | mios-ai     | daemon | none   |            | mios        | localhost
         on another machine  | mios-ai     | daemon | listed | db.example | mios        | db.example",
    ) {
        let cgroup = format!("0::/system.slice/mios-{service}.service\n");
        write(&path("cgroup"), &cgroup);
        write(&path("logins"), if list == "listed" { listed } else { "\n" });
        if list == "none" {
            fs::remove_file(path("logins"))?;
        }
        let ask = run("python3").args(["-c", ASK]).args([dir.path()]);
        let got = ask.args([account, service, host]).ok()?;
        let wanted = format!("{login} postgresql://{login}:@{at}:8600/mios");
        assert_eq!(got.trim(), wanted, "{label}");
    }
    Ok(())
}

/// "SELECT table", "INSERT table"... for all SQL in the text.
fn used(sql: &str) -> BTreeSet<String> {
    let find = |pattern: &str| {
        let pattern = regex::Regex::new(pattern).unwrap();
        let found = pattern.captures_iter(sql);
        let words = found.map(|c| [c[1].to_owned(), c[2].to_owned()]);
        words.collect::<Vec<_>>()
    };
    let mut all = find(r"\b(FROM|JOIN|INSERT\s+INTO|UPDATE|DELETE\s+FROM)\s+(\w+)");
    all.extend(find(r"\bINSERT\s+(INTO)\s+(\w+)[^;]*?\bDO\s+UPDATE\b"));
    let verb = |word: &str| match word.split_whitespace().next().unwrap() {
        "FROM" | "JOIN" => "SELECT".to_owned(),
        "INTO" => "UPDATE".to_owned(),
        verb => verb.to_owned(),
    };
    all.iter()
        .map(|[word, table]| format!("{} {table}", verb(word)))
        .collect()
}

fn strings<'a>(role: &'a toml::Value, key: &str) -> Vec<&'a str> {
    let list = role.get(key).and_then(toml::Value::as_array);
    list.map_or(vec![], |list| {
        list.iter().filter_map(|text| text.as_str()).collect()
    })
}

/// What a role may do with whole tables or some of their columns, its groups included.
fn granted(name: &str) -> BTreeSet<String> {
    let Some(role) = roles().get(name) else {
        return BTreeSet::new(); // PostgreSQL's own
    };
    let columns = regex::Regex::new(r"\([^)]*\)").unwrap();
    let mut found: BTreeSet<_> = strings(role, "in").into_iter().flat_map(granted).collect();
    for right in strings(role, "may") {
        let (verbs, tables) = right.split_once(" ON ").unwrap();
        for verb in columns.replace_all(verbs, "").split(',') {
            let rights = tables
                .split(", ")
                .map(|table| format!("{} {table}", verb.trim()));
            found.extend(rights);
        }
    }
    found
}

/// Python and shell programs are read; the compiled ones run in `signed_in` or in their own modules' tests.
fn rights() -> Check {
    let schema = text("usr/share/mios/postgres/schema-init.sql");
    let pipe = files(r"^usr/lib/mios/agent-pipe/.*\.py$");
    let pipe = pipe.into_iter().filter(|path| !path.contains("test_"));
    for (role, sources) in [
        ("mios_agent_pipe", pipe.collect()),
        ("mios_operator", vec!["usr/libexec/mios/mios-login-account"]),
    ] {
        let sources: Vec<_> = sources.into_iter().map(text).collect();
        let mut needs = used(&sources.join("\n"));
        needs.retain(|need| {
            let table = need.split(' ').nth(1).unwrap();
            schema.contains(&format!("CREATE TABLE IF NOT EXISTS {table} "))
        });
        assert!(!needs.is_empty(), "{role} uses the database");
        let given = granted(role);
        let missing: Vec<_> = needs.difference(&given).collect();
        assert!(missing.is_empty(), "{role} may not {missing:?}");
    }

    // A durable trigger adds its event with the rights of the program that changes the row.
    let durable = regex::Regex::new(
        r"CREATE TRIGGER \w+\s[^;]*?\bON (\w+)\s+FOR EACH ROW EXECUTE FUNCTION mios_notify_table_change\([^;)]*'durable'\)",
    )?;
    let durable: Vec<_> = durable
        .captures_iter(schema)
        .map(|c| c[1].to_owned())
        .collect();
    assert!(!durable.is_empty(), "no durable trigger found");
    for role in roles().keys() {
        let given = granted(role);
        let mut fires = durable
            .iter()
            .flat_map(|table| ["INSERT", "UPDATE", "DELETE"].map(|verb| format!("{verb} {table}")));
        if fires.any(|right| given.contains(&right)) {
            assert!(
                given.contains("INSERT event"),
                "{role} may not add its event"
            );
        }
    }

    let changes = |right: &String| {
        let (verb, table) = right.split_once(' ').unwrap();
        verb != "SELECT"
            && ["account", "config_kv", "system_config", "agent_keypair"].contains(&table)
    };
    let mut writers: Vec<_> = roles().keys().map(String::as_str).collect();
    writers.retain(|role| granted(role).iter().any(changes));
    writers.sort_unstable();
    assert_eq!(writers, ["mios_passport", "mios_people"]);
    let named = regex::Regex::new(r"^(SELECT|INSERT|UPDATE) \([a-z_, ]+\) ON account$")?;
    let people = strings(&roles()["mios_people"], "may");
    assert!(!people.is_empty());
    for right in people {
        assert!(
            named.is_match(right) && !right.contains("password"),
            "{right}"
        );
    }

    for service in roles().values().flat_map(|role| strings(role, "services")) {
        let path = format!("usr/lib/systemd/system/{service}");
        if !repo().join(&path).exists() {
            continue; // Another package's, or a container's.
        }
        let values = |key| unit_values(text(&path), "Service", key);
        let hidden = [values("PrivateUsers"), values("DynamicUser")].concat();
        assert!(
            !hidden.iter().any(|on| ["yes", "true"].contains(on)),
            "{service}: no account"
        );
        let families = values("RestrictAddressFamilies");
        assert!(
            families.iter().all(|on| on.contains("AF_UNIX")),
            "{service}: no socket"
        );
    }
    Ok(())
}

/// A PostgreSQL server with the shipped settings, and beside it a folder in which programs run as if it were `/`.
struct Server {
    root: tempfile::TempDir,
    data: tempfile::TempDir,
    port: String,
    process: Option<Child>,
}
impl Drop for Server {
    fn drop(&mut self) {
        if let Some(mut server) = self.process.take() {
            signal("QUIT", &[server.id().to_string()]);
            let _ = server.wait();
        }
    }
}

/// Linux accounts that every machine has, in the place of MiOS's own.
const ACCOUNTS: [(&str, u32); 5] = [
    ("root", 0),
    ("agents", 1),
    ("operator", 2),
    ("editor", 5),
    ("unknown", 4242),
];
fn number(account: &str) -> u32 {
    ACCOUNTS.iter().find(|known| known.0 == account).unwrap().1
}

impl Server {
    fn at(&self, path: &str) -> PathBuf {
        self.root.path().join(path)
    }
    fn log(&self) -> String {
        fs::read_to_string(self.data.path().join("log")).unwrap_or_default()
    }

    /// A program and the libraries it loads.
    fn install(&self, program: &str, to: &str) -> Check {
        let listed = run("ldd").args([program]).done()?.out;
        let libraries = listed
            .split_whitespace()
            .filter(|word| word.starts_with('/'));
        for (from, to) in libraries.map(|path| (path, path)).chain([(program, to)]) {
            let to = self.at(to.trim_start_matches('/'));
            if !to.exists() {
                fs::create_dir_all(to.parent().unwrap())?;
                fs::copy(from, to)?;
            }
        }
        Ok(())
    }

    fn psql(&self, uid: u32, host: &str, role: &str, sql: &str) -> Run {
        let port = &self.port;
        let line =
            format!("psql -h {host} -p {port} -U {role} -d mios -w -XqAt -v ON_ERROR_STOP=1 -c");
        let psql = user(uid, &line).args([sql]);
        psql.env("PGPASSWORD", "mios").env("PGCONNECT_TIMEOUT", "5")
    }
    fn socket(&self, uid: u32, role: &str, sql: &str) -> Run {
        let socket = self.at("run/mios-pgvector/socket");
        self.psql(uid, socket.to_str().unwrap(), role, sql)
    }
    /// The old way in: the address and the password that everyone knows.
    fn tcp(&self, account: &str, sql: &str) -> Run {
        self.psql(number(account), "127.0.0.1", "mios", sql)
    }
    fn admin(&self, sql: &str) -> Outcome<String> {
        Ok(self.socket(NOBODY, "mios", sql).ok()?.trim().to_owned())
    }

    /// The service that programs in this folder see themselves in.
    fn service(&self, name: &str) {
        let cgroup = format!("0::/system.slice/{name}.service\n");
        write(&self.at("proc/self/cgroup"), &cgroup);
    }
    /// A MiOS program in that folder, as this account and in this service.
    fn program(&self, account: &str, service: &str, line: &str) -> Run {
        self.service(service);
        let (uid, root) = (number(account), self.root.path().display());
        let line = format!("chroot --userspec={uid}:{uid} {root} /usr/libexec/mios/{line}");
        let program = run("env").args(words(&line));
        program
            .env("PATH", "/usr/bin:/bin:/usr/sbin")
            .env("HOME", "/tmp")
            .env("MIOS_PORTS_PGVECTOR", &self.port)
    }
    fn who(&self, account: &str) -> Outcome<String> {
        let ask = self.program(account, "any", "mios-pg-query 'SELECT current_user'");
        Ok(ask.ok()?.trim().to_owned())
    }

    /// This machine's settings, and what mios-pgvector.service does with them at a start or reload.
    fn configure(&self, signin: &str) -> Check {
        let mut host = format!(
            "[services.pgvector]\nuser = 'nobody'\n[identity]\nusername = 'bin'\n\
             [pgvector.signin]\n{signin}\n"
        );
        for (role, set) in roles() {
            if set.get("account") == Some(&"mios-ai".into()) {
                host += &format!("[pgvector.signin.roles.{role}]\naccount = 'daemon'\n");
            }
        }
        if version()? < 17 {
            host += "[pgvector.signin.roles.mios_optimize]\nin = ['pg_read_all_data']\n";
        }
        write(&self.at("etc/mios/mios.toml"), &host);
        let tool = miosd("mios-db-signin.py").args([self.at("run/mios-pgvector")]);
        let tool = tool.env("MIOS_TOML", self.at(TOML));
        tool.env("MIOS_HOST_TOML", self.at("etc/mios/mios.toml"))
            .ok()?;
        Ok(())
    }
    fn reload(&self, signin: &str) -> Check {
        self.configure(signin)?;
        let loaded = "SELECT pg_conf_load_time()";
        let before = self.admin(loaded)?;
        let rights = self.at("run/mios-pgvector/roles.sql");
        let load = self
            .socket(NOBODY, "mios", "SELECT 1")
            .args(["-f"])
            .args([rights]);
        load.args(["-c", "SELECT pg_reload_conf()"]).ok()?;
        let read = || self.admin(loaded).is_ok_and(|now| now != before);
        wait("the server reads its settings", read)
    }

    fn start(&mut self) -> Check {
        let data = self.data.path().join("data");
        let new = "initdb -U mios -A trust -E UTF8 --locale=C -N -D";
        user(NOBODY, new).args([&data]).ok()?;
        // The shipped command line, with this folder in the place of `/`.
        let shipped = setting(&["containers", "mios-pgvector", "Container", "Exec"]);
        let folder = format!("{}/run/mios-pgvector", self.root.path().display());
        let shipped = shipped
            .as_str()
            .unwrap()
            .replace("${MIOS_PORTS_PGVECTOR}", &self.port);
        let shipped = shipped.replace("/run/mios-pgvector", &folder);
        let mut line = shipped.replace(",/var/run/postgresql", "");
        if version()? < 18 {
            line = line.replace("log_connections=authentication", "log_connections=on");
        }
        let line = regex::Regex::new(r"\$\{\w+:-([^}]*)\}")?.replace_all(&line, "$1");
        let logged = "-c log_statement=all -c log_line_prefix=%u| -c fsync=off -D";
        let server = Command::new("env")
            .args(words(&format!(
                "{SETPRIV} --pdeathsig=QUIT {line} {logged} {}",
                data.display()
            )))
            .env("PATH", path())
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(self.data.path().join("log"))?)
            .spawn()?;
        self.process = Some(server);
        let make = || {
            self.socket(NOBODY, "mios", "CREATE DATABASE mios")
                .args(["-d", "postgres"])
        };
        let ready = || make().done().is_ok_and(|done| done.code == 0);
        wait("the server starts", ready).map_err(|e| format!("{e}\n{}", self.log()).into())
    }
}

/// PostgreSQL's version.
fn version() -> Outcome<u32> {
    let said = run("postgres")
        .env("PATH", path())
        .args(["--version"])
        .ok()?;
    let digits = regex::Regex::new(r"\d+")?;
    Ok(digits.find(&said).ok_or("no version")?.as_str().parse()?)
}

/// The local model lane: one vector for every question.
fn model_lane() -> Outcome<String> {
    let lane = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}", lane.local_addr()?);
    std::thread::spawn(move || {
        for mut client in lane.incoming().flatten() {
            let _ = client.set_read_timeout(Some(Duration::from_millis(300)));
            let _ = client.read_to_end(&mut Vec::new());
            let body = r#"{"data": [{"embedding": [0.5, 0.5]}]}"#;
            let head = "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length:";
            let _ = write!(client, "{head} {}\r\n\r\n{body}", body.len());
        }
    });
    Ok(url)
}

const KEY: &str = "-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAyHzvocVU1JlIixZ/0i/7eg+c0av1wGRpaeWqgBSZm7E=
-----END PUBLIC KEY-----";

/// What the folder that is `/` for the programs has: MiOS's own programs, stand-ins for others, and files.
fn furnish(server: &Server) -> Check {
    let miosd = miosd_file("mios-db-signin.py")?;
    server.install(miosd.to_str().unwrap(), "/usr/bin/miosd")?;
    for program in ["bash", "sh", "id", "env"] {
        let program = format!("/usr/bin/{program}");
        server.install(&program, &program)?;
    }
    symlink("usr/bin", server.at("bin"))?;
    fs::create_dir_all(server.at("usr/libexec/mios"))?;
    for tool in "pg-query viking directory-lookup ingest knowledge-search skills passport sys-env \
                 people pgvector-optimize.py"
        .split_whitespace()
    {
        let link = server.at("usr/libexec/mios").join(format!("mios-{tool}"));
        symlink("/usr/bin/miosd", link)?;
    }
    let own = text("usr/libexec/mios/mios-db");
    stand_in(&server.at("usr/libexec/mios"), "mios-db", own);
    for (name, says) in [
        ("mios-summarize", r#"{"l0": "a note", "l1": "its text"}"#),
        ("mios-env-probe", r#"{"identity": {"hostname_live": "h"}}"#),
        ("mios-apps", "a"),
        ("tailscale", r#"{"Self": {"DNSName": "a.example.ts.net."}}"#),
        ("openssl", KEY),
    ] {
        stand_in(
            &server.at("usr/bin"),
            name,
            &format!("#!/bin/sh\necho '{says}'\n"),
        );
    }
    let people = "root:x:0:0::/:/bin/sh\ndaemon:x:1:1::/:/bin/sh\nbin:x:2:2::/:/bin/sh\ngames:x:5:5::/:/bin/sh\n";
    for (path, content) in [
        ("etc/passwd", people),
        ("etc/hosts", "127.0.0.1 localhost\n"),
        (TOML, text(TOML)),
        ("dev/null", ""),
        ("dev/urandom", &"mios".repeat(1024)),
        ("run/mios-pgvector/note", ""),
        ("tmp/note.md", "# A note\n\nIts text.\n"),
        (
            "tmp/skills/a.json",
            r#"{"name": "a", "body": {"steps": []}}"#,
        ),
    ] {
        write(&server.at(path), content);
    }
    fs::set_permissions(server.at("tmp"), fs::Permissions::from_mode(0o777))?;
    Ok(())
}

/// Refused at the door; any other failure is not that.
fn kept_out(ask: Run) -> Check {
    let done = ask.done()?;
    let refused =
        done.err.contains("authentication failed") || done.err.contains("no pg_hba.conf entry");
    assert!(done.code != 0 && refused, "not refused: {done:?}");
    Ok(())
}

/// A new database that starts with these settings.
fn live(signin: &str) -> Outcome<Server> {
    let mut server = Server {
        root: folder_for_user()?,
        data: folder_for_user()?,
        port: free_port().to_string(),
        process: None,
    };
    furnish(&server)?;
    server.configure(signin)?;
    server.start()?;
    // Without the pgvector extension, a vector is text and any two are close.
    server.admin(
        "CREATE DOMAIN vector AS text;
         CREATE FUNCTION near(text, text) RETURNS float8 LANGUAGE sql AS 'SELECT 0.1';
         CREATE OPERATOR <=> (LEFTARG = text, RIGHTARG = text, FUNCTION = near)",
    )?;
    let schema = text("usr/share/mios/postgres/schema-init.sql").replace("vector(768)", "vector");
    let load = server.socket(NOBODY, "mios", "SELECT 1").input(&schema);
    load.args(["-v", "ON_ERROR_STOP=0", "-f", "-"]).done()?;
    server.reload(signin)?;
    Ok(server)
}

fn signed_in() -> Check {
    if !is_root() {
        return skip("needs root, to be several Linux accounts");
    }
    if postgres_programs().is_none() {
        return skip("needs a PostgreSQL server");
    }
    // Beside the old access, with a person and a note in the database.
    let server = live("moved = []")?;
    server.admin(&format!(
        "INSERT INTO account (name, kind, uid, is_admin, password_hash)
             VALUES ('anna', 'user', 1000, false, '$6$old');
         INSERT INTO kanban (id, title, status) VALUES ('k1', 'kept', 'open');
         INSERT INTO agent_keypair (agent, kid, public_key_pem) VALUES ('b', 'b-v1', '{KEY}')"
    ))?;
    let hash = "SELECT password_hash FROM account WHERE name = 'anna'";
    assert_eq!(
        server.tcp("editor", hash).ok()?,
        "$6$old\n",
        "today anyone reads this"
    );
    assert_eq!(server.who("agents")?, "mios");

    // One program moves, and back.
    server.reload("moved = ['mios_agents']")?;
    assert_eq!(
        [server.who("agents")?, server.who("root")?],
        ["mios_agents", "mios"]
    );
    server.reload("moved = []")?;
    assert_eq!(server.who("agents")?, "mios");

    // Nobody connects without proof.
    server.reload("closed = true")?;
    for role in logins() {
        kept_out(server.socket(number("editor"), role, "SELECT 1"))?;
    }
    for account in ["editor", "unknown", "agents", "operator"] {
        kept_out(server.socket(number(account), "mios", "SELECT 1"))?;
    }
    kept_out(server.tcp("editor", "UPDATE account SET is_admin = true"))?;
    kept_out(server.tcp("agents", "SELECT 1"))?;
    kept_out(server.program("editor", "any", "mios-pg-query 'SELECT 1'"))?;
    let gone = "SELECT rolpassword IS NULL FROM pg_authid WHERE rolname = 'mios'";
    assert_eq!(server.admin(gone)?, "t", "the published password");
    assert_eq!(
        [server.who("root")?, server.who("agents")?],
        ["mios", "mios_agents"]
    );
    let people = "mios-db --pg 'SELECT count(*) FROM account'";
    assert_eq!(server.program("root", "any", people).ok()?.trim(), "1");

    programs_work(&server)?;
    let agent_pipe = python_works(&server)?;

    // And nothing else.
    for [account, role, sql] in cells(
        "agents   | mios_agents       | SELECT password_hash FROM account
         agents   | mios_agents       | UPDATE account SET is_admin = true
         agents   | mios_agents       | UPDATE agent_keypair SET public_key_pem = 'x'
         agents   | mios_agents       | COPY event (summary) FROM PROGRAM 'id'
         agents   | mios_agents       | SET ROLE mios
         agents   | mios_agents       | CREATE TABLE t (x int)
         agents   | mios_agent_pipe   | UPDATE account SET is_admin = true
         agents   | mios_agent_pipe   | UPDATE verb SET cmd = 'x'
         operator | mios_operator     | SELECT password_hash FROM account
         root     | mios_account_sync | UPDATE account SET is_admin = true
         root     | mios_backup       | DELETE FROM kanban
         root     | mios_sys_env      | SELECT name FROM account",
    ) {
        let ask = server.socket(number(account), role, sql);
        let refused = ask.refused("permission denied");
        refused.map_err(|e| format!("{role}: {sql}: {e}"))?;
    }

    // Undo.
    server.reload("closed = false")?;
    assert_eq!(server.who("agents")?, "mios");
    assert_eq!(
        server.tcp("agents", hash).ok()?,
        "$6$old\n",
        "the old door is open again"
    );
    assert_eq!(
        server.admin("SELECT title FROM kanban WHERE id = 'k1'")?,
        "kept"
    );

    // A new database, closed from the start.
    let new = live("closed = true")?;
    assert_eq!(new.who("agents")?, "mios_agents");
    kept_out(new.tcp("editor", "SELECT 1"))?;
    agent_pipe
}

const LIBRARIES: [&str; 2] = ["usr/lib/mios/agent-pipe", "usr/lib/mios"];
/// MiOS's Python for an account that may not enter this checkout, with these texts changed.
fn python_code(to: &Path, changes: &[(&str, &str)]) {
    let needed = r"^usr/(lib/mios/(agent-pipe/mios_pipe/.*|[^/]*)\.py|share/mios/reference/alias-derivation\.tsv)$";
    for path in files(needed) {
        let change = |code: String, (old, new): &(&str, &str)| code.replace(old, new);
        write(
            &to.join(path),
            &changes.iter().fold(text(path).into(), change),
        );
    }
}
/// The caller's Python libraries, which a clean environment does not have.
fn libraries() -> String {
    std::env::var("PYTHONPATH").unwrap_or_default()
}

/// The Python programs' own database code, with its two fixed paths in the server's folder.
/// The outer result is a failure; the inner one may be a skip, for the end of the case.
fn python_works(server: &Server) -> Outcome<Check> {
    const ASK: &str = r#"
import asyncio, sys, traceback
sys.path[:0] = sys.argv[1:]
import mios_db_config
from mios_pipe.memory import pg
pg._pg_mark_down = traceback.print_exc  # It hides every error.
async def main():
    assert await pg.insert("event", {"source": "test", "kind": "test", "summary": "s"})
    assert await pg.insert("knowledge", {"q": "python question", "answer": "a", "emb": [0.1] * 768})
    assert "python question" in [row["q"] for row in await pg.recall([0.1] * 768, k=50)]
    print(await pg.execute("SELECT current_user AS me", fetch=True))
asyncio.run(main())
print(mios_db_config.load_db_config())
"#;
    let code = server.data.path().join("code");
    let folder = server.at("run/mios-pgvector").display().to_string();
    let cgroup = server.at("proc/self/cgroup").display().to_string();
    let changes = [
        ("/run/mios-pgvector", &*folder),
        ("/proc/self/cgroup", &cgroup),
    ];
    python_code(&code, &changes);
    let python = |uid| {
        user(uid, "python3")
            .env("PYTHONPATH", libraries())
            .env("MIOS_TOML", code.join("mios.toml"))
            .env("MIOS_PORTS_PGVECTOR", &server.port)
    };
    write(&code.join("mios.toml"), text(TOML));

    // The backup's way to pg_dump. Row security does not hide anything from it.
    server.service("mios-pgvector-backup");
    let dump = python(0).args([code.join("usr/lib/mios/mios_db_login.py")]);
    let dump = dump.args(["pg_dump", "--no-password"]).ok()?;
    has(&dump, &["\nk1\t", "\tpipe question\ta\t"])?;

    let agents = number("agents");
    if python(agents).args(["-c", "import psycopg"]).done()?.code != 0 {
        return Ok(skip(
            "the agent-pipe's database code needs Python's psycopg; the rest passed",
        ));
    }
    server.service("mios-agent-pipe");
    server.admin("INSERT INTO config_kv (scope, key, value) VALUES ('test', 'k', '\"v\"')")?;
    let ask = python(agents).args(["-c", ASK]);
    let said = ask.args(LIBRARIES.map(|path| code.join(path))).ok()?;
    has(
        &said,
        &["[{'me': 'mios_agent_pipe'}]", "'test': {'k': 'v'}"],
    )?;
    Ok(Ok(()))
}

/// Every program does its own work, with the login of its service.
fn programs_work(server: &Server) -> Check {
    let before = server.log().len();
    let host = fs::read_to_string(server.at("etc/mios/mios.toml"))?;
    for display in ["Gaboo", "Another"] {
        let person = "[users.gaboo]\nuid = 2000\nmachines = ['*']\nos = ['linux']\n";
        let host = format!("{host}{person}display = '{display}'\n");
        write(&server.at("etc/mios/mios.toml"), &host);
        server.program("root", "mios-people", "mios-people").ok()?;
    }
    let mut work: Vec<[&str; 3]> = cells(
        "agents   | any                     | mios-pg-query --exec-json
         agents   | any                     | mios-ingest --file /tmp/note.md
         agents   | any                     | mios-viking ls knowledge
         agents   | any                     | mios-viking cat knowledge/1
         agents   | any                     | mios-viking find note
         agents   | any                     | mios-directory-lookup a
         agents   | any                     | mios-knowledge-search note
         root     | mios-passport-provision | mios-passport provision --agent a
         root     | mios-passport-provision | mios-passport list
         root     | mios-passport-provision | mios-passport show b
         root     | mios-sys-env-refresh    | mios-sys-env refresh
         root     | mios-sys-env-refresh    | mios-sys-env get
         root     | mios-account-sync       | mios-pg-query 'SELECT to_jsonb(a) FROM account a'
         operator | any                     | mios-pg-query 'SELECT name FROM account LIMIT 1'",
    )
    .collect();
    // Agents run mios-skills too.
    for service in ["mios-skills-miner", "any"] {
        let commands = cells(
            "mios-skills import --source /tmp/skills
             mios-skills mine
             mios-skills list
             mios-skills show a
             mios-skills promote a
             mios-skills reap --apply
             mios-skills export
             mios-skills openai-tools
             mios-skills export-catalog --path /tmp/catalog.json
             mios-skills retire a
             mios-skills delete a",
        );
        work.extend(commands.map(|[line]| ["agents", service, line]));
    }
    // Its login needs a right that PostgreSQL has since 17; before, the owner runs it.
    let owned = ["any", "mios-pgvector-optimize"][usize::from(version()? >= 17)];
    work.push(["root", owned, "mios-pgvector-optimize.py"]);
    let lane = model_lane()?;
    let remember = r#"{"sql": "INSERT INTO agent_memory (mem_key, scope, fact) VALUES ($1, $2, $3)", "params": ["k", "global", "f"]}"#;
    for [account, service, line] in work {
        let sent = server.log().len();
        let mut program = server.program(account, service, line).input(remember);
        for name in ["RAG_EMBED_ENDPOINT", "OWUI_URL", "AGENT_PIPE_ENDPOINT"] {
            program = program.env(&format!("MIOS_{name}"), &lane);
        }
        let embed = format!("{lane}/v1/embeddings");
        let done = program.env("MIOS_VERB_EMBED_URL", embed).done()?;
        let asked = server.log().len() > sent;
        assert!(done.code == 0 && asked, "{line}: asked: {asked}, {done:?}");
    }

    // The server wrote down each login's statements.
    let log = server.log().split_off(before);
    lacks(&log, &["permission denied"])?;
    let mut asked = BTreeMap::<&str, String>::new();
    let mut role = "";
    for line in log.lines() {
        // A line of a longer statement starts with a tab.
        let start = line
            .split_once('|')
            .filter(|start| !start.0.contains(['\t', ' ']));
        role = start.map_or(role, |start| start.0);
        *asked.entry(role).or_default() += &format!("{line}\n");
    }
    for [role, table, verbs] in cells(
        "mios_agents       | agent_memory     | INSERT
         mios_agents       | directory_entry  | SELECT
         mios_agents       | knowledge        | DELETE INSERT SELECT
         mios_agents       | skill            | DELETE INSERT SELECT UPDATE
         mios_skills       | skill            | DELETE INSERT SELECT UPDATE
         mios_skills       | skill_invocation | SELECT
         mios_skills       | tool_call        | SELECT
         mios_passport     | agent_keypair    | INSERT SELECT UPDATE
         mios_sys_env      | sys_env          | INSERT SELECT UPDATE
         mios_people       | account          | INSERT SELECT UPDATE
         mios_account_sync | account          | SELECT
         mios_operator     | account          | SELECT",
    ) {
        let uses = used(asked.get(role).ok_or(role)?);
        for verb in verbs.split(' ') {
            assert!(
                uses.contains(&format!("{verb} {table}")),
                "{role}: {verb} {table}: {uses:?}"
            );
        }
    }
    let pipe = "INSERT INTO event (source, kind, summary) VALUES ('test', 'test', 's');
                INSERT INTO knowledge (q, answer) VALUES ('pipe question', 'a');
                SELECT value FROM config_kv; SELECT password_hash FROM account";
    let pipe = server
        .socket(number("agents"), "mios_agent_pipe", pipe)
        .ok()?;
    has(&pipe, &["$6$old"])
}

// --- The login database that machines share ---------------------------------------------------------------------------

const ADDRESS: [(&str, &str); 2] = [("a", "127.0.0.2"), ("b", "127.0.0.3")];

/// One of two machines, both on this one: its folder, its service and its settings.
struct Machine<'a> {
    name: &'a str,
    top: &'a Path,
    dir: PathBuf,
    port: u16,
    service: Option<Child>,
}
impl Drop for Machine<'_> {
    fn drop(&mut self) {
        self.stop("QUIT");
    }
}

impl<'a> Machine<'a> {
    fn new(top: &'a Path, name: &'a str, port: u16, extra: &str) -> Outcome<Self> {
        let machines = ADDRESS.map(|(name, address)| format!("{name} = '{address}'"));
        let address = ADDRESS.iter().find(|a| a.0 == name).unwrap().1;
        let host = format!(
            "[ports.categories.data]\nbase = {}\n\
             [shared_login]\nmachine = '{name}'\nmachines = {{ {} }}\n\
             [shared_login.settings]\nlisten_addresses = '127.0.0.1,{address}'\n\
             shared_buffers = '16MB'\nmax_connections = '30'\n{extra}\n",
            port - 10,
            machines.join(", ")
        );
        let (dir, service) = (top.join(name), None);
        #[rustfmt::skip]
        let machine = Machine { name, top, dir, port, service };
        let shown = machine.dir.display();
        user(NOBODY, &format!("mkdir -p {shown}/known {shown}/backups")).ok()?;
        write(&machine.at("host.toml"), &host);
        machine
            .login_db(&format!("certificate {shown} {name}"))
            .ok()?;
        machine.prepare("server").ok()?;
        Ok(machine)
    }

    fn at(&self, path: &str) -> PathBuf {
        self.dir.join(path)
    }
    fn log(&self) -> String {
        fs::read_to_string(self.at("log")).unwrap_or_default()
    }
    fn env(&self) -> [(&'static str, String); 6] {
        let dir = self.dir.display().to_string();
        [
            ("PATH", path()),
            ("MIOS_TOML", format!("{dir}/../mios.toml")),
            ("MIOS_HOST_TOML", format!("{dir}/host.toml")),
            ("LOGIN_DIR", dir.clone()),
            ("LOGIN_CHECK_S", "1".into()),
            ("MIOS_LOGIN_FOLDER", dir),
        ]
    }

    /// Runs a command in this machine's folder.
    fn run(&self, line: &str) -> Run {
        let start = user(NOBODY, line).dir(&self.dir);
        let add = |run: Run, (name, value): (&str, String)| run.env(name, value);
        self.env().into_iter().fold(start, add)
    }
    fn login_db(&self, line: &str) -> Run {
        self.run(&format!(
            "{}/miosd run mios-login-db.py {line}",
            self.top.display()
        ))
    }
    /// `server` or `vote` with this machine's folder.
    fn prepare(&self, command: &str) -> Run {
        let dir = self.dir.display();
        self.login_db(&format!("{command} {dir} {dir}"))
    }
    /// The exit code of login-db.sh COMMAND, and all it said.
    fn script(&self, command: &str) -> (i32, String) {
        said(self.run(&format!("bash ../login-db.sh {command}")))
    }
    fn copy(&self, line: &str) -> (i32, String) {
        said(self.run(&format!(
            "{}/miosd run mios-pgvector-copy.py {line}",
            self.top.display()
        )))
    }
    /// The same with less memory than a large dump has.
    fn copy_limited(&self, line: &str) -> (i32, String) {
        said(self.run(&format!(
            "prlimit --data={} -- {}/miosd run mios-pgvector-copy.py {line}",
            32 << 20,
            self.top.display()
        )))
    }

    fn sql(&self, sql: &str) -> String {
        let (dir, port) = (self.dir.display(), self.port);
        let psql = format!("psql -h {dir}/server -p {port} -U postgres -d login -XAtqc");
        said(self.run(&psql).args([sql])).1.trim().to_owned()
    }
    /// The same as this machine, signed in with its certificate at the server of `a`.
    fn sql_at_a(&self, sql: &str) -> String {
        let (dir, port, name) = (self.dir.display(), self.port, self.name);
        let link = format!(
            "host=a hostaddr={} port={port} dbname=login user={name} sslmode=verify-full \
             sslcert={dir}/crt sslrootcert={dir}/machines sslkey={dir}/key",
            ADDRESS[0].1
        );
        said(self.run("psql -XAtc").args([sql, &link])).1
    }
    fn wait(&self, sql: &str, want: &str) -> Check {
        let done = wait(&format!("{}: {want}", self.name), || self.sql(sql) == want);
        done.map_err(|e| format!("{e}\n{}\n{}", self.sql(sql), self.log()).into())
    }
    fn add(&self, id: &str) -> String {
        let row = format!("('{id}', '{id}', '', 'user', 'x', 1)");
        self.sql(&format!("INSERT INTO portal_session VALUES {row}"))
    }

    /// As its service does: prepare, run, and again a second after it ended.
    fn start(&mut self) -> Check {
        // The first line ends everything here if this test is killed.
        let forever =
            "(while [ -d /proc/$TEST ]; do [ -e on ] || exit; sleep 1; done; kill -KILL 0) &
        while [ -e on ]; do
            ../miosd run mios-login-db.py server \"$PWD\" \"$PWD\"; bash ../login-db.sh; sleep 1
        done >> log 2>&1";
        write(&self.at("on"), "");
        let as_user = if is_root() { SETPRIV } else { "" };
        let service = Command::new("env")
            .args(words(&format!("{as_user} bash -c")))
            .arg(forever)
            .env_clear()
            .envs(self.env())
            .env("TEST", std::process::id().to_string())
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .process_group(0)
            .spawn()?;
        self.service = Some(service);
        Ok(())
    }
    /// The server that runs on this machine's data, if one does.
    fn server(&self) -> Option<String> {
        let data = self.at("server/data");
        let pid = fs::read_to_string(data.join("postmaster.pid")).ok()?;
        let pid = pid.lines().next()?.to_owned();
        let own = fs::read_link(format!("/proc/{pid}/cwd")).ok()? == data;
        own.then_some(pid)
    }
    fn stop(&mut self, how: &str) {
        let Some(mut service) = self.service.take() else {
            return;
        };
        let _ = fs::remove_file(self.at("on"));
        let end = Instant::now() + Duration::from_secs(20);
        while service.try_wait().unwrap().is_none() {
            if let Some(server) = self.server() {
                signal(how, &[server]);
            }
            if Instant::now() > end {
                signal("KILL", &[format!("-{}", service.id())]);
            }
            sleep(Duration::from_millis(300));
        }
    }
}

/// The exit code of a command and all it said.
fn said(run: Run) -> (i32, String) {
    let done = run.done().unwrap();
    (done.code, done.out + &done.err)
}

/// The first two machines, each knowing the other, and the first people on `a`.
fn two_machines<'a>(top: &'a Path, extra: [&str; 2]) -> Outcome<[Machine<'a>; 2]> {
    fs::copy(miosd_file("mios-login-db.py")?, top.join("miosd"))?;
    write(&top.join("mios.toml"), text(TOML));
    let script = text("usr/share/mios/postgres/login-db.sh");
    write(&top.join("login-db.sh"), script);
    let port = free_port();
    let a = Machine::new(top, "a", port, extra[0])?;
    let b = Machine::new(top, "b", port, extra[1])?;
    fs::copy(a.at("crt"), b.at("known/a.crt"))?;
    fs::copy(b.at("crt"), a.at("known/b.crt"))?;
    let people = a.login_db("first-account").input("$6$salt$hash").ok()?;
    let first = a.run("tee server/first.sql").input(&people);
    first.ok()?;
    Ok([a, b])
}

const COPY: &str = "SELECT pg_is_in_recovery()";
const LOGINS: &str = "SELECT string_agg(id, ' ' ORDER BY id) FROM portal_session";

fn shared_login() -> Check {
    if postgres_programs().is_none() {
        return skip("needs a PostgreSQL server");
    }
    let top = folder_for_user()?;
    let [mut a, mut b] = two_machines(top.path(), [""; 2])?;
    assert_eq!(mode(&a.at("key")), 0o600);
    assert_eq!(
        a.prepare("vote").done()?.code,
        1,
        "two machines do not vote"
    );
    assert!(!a.at("patroni.yml").exists() && !a.at("vote.yml").exists());

    b.start()?;
    let alone = "No machine is in charge";
    wait("a machine alone waits", || b.log().contains(alone))?;
    assert!(
        !b.at("server/data").exists(),
        "it makes no database of its own"
    );
    a.start()?;
    a.wait("SELECT count(*) FROM account WHERE uid = 1000", "1")?;
    assert!(
        !a.at("server/first.sql").exists(),
        "a file keeps the password hash"
    );
    b.wait(COPY, "t")?;
    a.add("one");
    b.wait(LOGINS, "one")?;
    let current = || b.script("status").1.contains("up to date");
    wait("the copy is up to date", current)?;
    has(&a.script("status").1, &["In charge"])?;
    has(&b.add("x"), &["read-only"])?;
    let set = |hash| said(a.run("bash ../login-db.sh password user").input(hash)).0;
    assert_eq!(set("$6$new$hash\n"), 0);
    assert_ne!(set("plain"), 0, "only a hash is a password");
    assert_eq!(a.sql("SELECT password_hash FROM account"), "$6$new$hash");

    let portal = portal(&b)?;

    // The takeover by command.
    let (code, why) = b.script("takeover");
    assert!(code == 1 && why.contains("still in charge"), "{why}");
    assert_eq!(b.sql(COPY), "t");
    a.stop("INT");
    let (code, why) = b.script("takeover");
    assert!(
        code == 0 && b.sql(COPY) == "f",
        "the other one is off: {why}"
    );
    b.add("two");
    a.start()?;
    a.wait(LOGINS, "one two")?;
    a.wait(COPY, "t")?;
    assert!(
        a.at("server/before").exists(),
        "what the old server had is kept"
    );
    b.stop("QUIT");
    let (code, why) = a.script("takeover");
    b.start()?;
    b.wait(COPY, "t")?;
    assert!(
        code == 0 && a.sql(COPY) == "f",
        "back again, after a crash: {why}"
    );

    // A machine that only lost its network: b cannot see that a still works.
    let others = fs::read_to_string(b.at("others"))?;
    write(&b.at("others"), "");
    let (code, why) = b.script("takeover");
    write(&b.at("others"), &others);
    assert_eq!(code, 0, "{why}");
    a.wait(COPY, "t")?;
    assert_eq!(b.sql(COPY), "f", "the old server steps back");
    b.add("three");
    a.wait(LOGINS, "one three two")?;

    // The copy stands still while b throws away what it needs next and restarts, so it must make itself anew.
    let server = a.server().ok_or("a has no server")?;
    let mut frozen = vec![server.clone()];
    let children = run("pgrep").args(["-P", &server]).ok()?;
    frozen.extend(children.split_whitespace().map(str::to_owned));
    signal("STOP", &frozen);
    b.add("four");
    for pad in ["pad0", "pad1", "pad2"] {
        b.sql("SELECT pg_switch_wal()");
        b.add(pad);
        b.sql("CHECKPOINT");
    }
    b.stop("INT");
    let back = b.start().and_then(|()| b.wait(COPY, "f"));
    signal("CONT", &frozen);
    back?;
    let removed = || b.log().contains("has already been removed");
    wait("what the copy needs is gone", removed)?;
    let all = "four one pad0 pad1 pad2 three two";
    a.wait(LOGINS, all)?;
    assert_eq!(a.sql(COPY), "t");

    // A lost disk.
    a.stop("INT");
    b.stop("INT");
    fs::remove_dir_all(a.at("server/data"))?;
    let tries = |machine: &Machine| machine.log().matches(alone).count();
    let before = tries(&a);
    a.start()?;
    wait("it tries twice", || tries(&a) >= before + 2)?;
    assert!(!a.at("server/data").exists(), "it starts no empty database");
    b.start()?;
    a.wait(LOGINS, all)?;
    portal
}

/// The Portal's own code, with the key as systemd hands it over. Nobody else of the same account gets it from there.
/// The outer result is a failure; the inner one may be a skip, for the end of the case.
fn portal(machine: &Machine) -> Outcome<Check> {
    const ASK: &str = r#"
import asyncio, os, subprocess, sys
folder, *paths = sys.argv[1:]
sys.path[:0] = paths
import mios_toml
from mios_pipe import shared_login
links = shared_login.pg.mios_db_login.shared(mios_toml.derive_ports(mios_toml.base_view()), folder)
shared_login.SERVERS[:] = [links["a"]]
before = asyncio.run(shared_login.ask("SELECT 1 AS one"))
shared_login.take_key(os.open(folder + "/key", os.O_RDONLY))
print(before, asyncio.run(shared_login.ask("SELECT name FROM account")))
key = shared_login._key["sslkey"]
assert b"PRIVATE KEY" in open(key, "rb").read()
print(subprocess.run(["cat", key.replace("self", str(os.getpid()))], capture_output=True, text=True).stderr)
"#;
    let python = |code| {
        let python = machine.run("python3").env("PYTHONPATH", libraries());
        python.args(["-c", code])
    };
    if python("import psycopg").done()?.code != 0 {
        return Ok(skip(
            "the Portal's key needs Python's psycopg; the rest passed",
        ));
    }
    let code = machine.at("code");
    python_code(&code, &[]);
    let paths = LIBRARIES.map(|path| code.join(path));
    let said = python(ASK).args([&machine.dir]).args(paths).ok()?;
    has(&said, &["None [{'name': ", "Permission denied"])?;
    Ok(Ok(()))
}

fn copies() -> Check {
    if postgres_programs().is_none() {
        return skip("needs a PostgreSQL server");
    }
    let top = folder_for_user()?;
    let backups = |name: &str| top.path().join(name).join("backups");
    let own = |name| {
        format!(
            "[pgvector]\nbackup_dir = '{}'\ncopies = 2\n",
            backups(name).display()
        )
    };
    let [mut a, b] = two_machines(top.path(), [&own("a"), &own("b")])?;
    b.prepare("server").ok()?;
    a.start()?;
    a.wait(
        "SELECT count(*) FROM pg_roles WHERE rolname IN ('a', 'b')",
        "2",
    )?;
    // What mios-pgvector-backup.service leaves behind each night.
    let night = |name: &str, stamp: &str| -> Outcome<Vec<u8>> {
        let mut dump = vec![0; 200_000];
        fs::File::open("/dev/urandom")?.read_exact(&mut dump)?;
        let file = backups(name).join(format!("mios-pgvector-{stamp}.sql.gz"));
        fs::write(file, &dump)?;
        Ok(dump)
    };
    let store = |machine: &Machine, says: &str| {
        let (code, said) = machine.copy("store");
        assert!(code == 0 && said.contains(says), "{said}");
    };
    let count = "SELECT count(*) FROM machine_copy";
    let taken =
        "SELECT string_agg(machine || to_char(taken AT TIME ZONE 'UTC', ' DD HH24:MI:SS'), ','
                 ORDER BY taken) FROM machine_copy";

    store(&a, "no dump");
    assert_eq!(a.sql(count), "0");
    night("a", "20261201T003000Z")?;
    night("a", "20261202T003000Z")?;
    store(&a, "");
    assert_eq!(a.sql(taken), "a 02 00:30:00", "the newest is stored");
    let partial = ".mios-pgvector-20261203T003000Z.sql.partial";
    fs::write(backups("a").join(partial), "half")?;
    store(&a, "was stored before");
    assert_eq!(
        a.sql(count),
        "1",
        "none twice, and none that is not finished"
    );
    let older = night("a", "20261203T003000Z")?;
    store(&a, "");
    let newest = night("a", "20261204T003000Z")?;
    store(&a, "");
    assert_eq!(
        a.sql(taken),
        "a 03 00:30:00,a 04 00:30:00",
        "only the last two stay"
    );

    // Back to a file.
    let file = a.at("a-mios-pgvector-20261204T003000Z.sql.gz");
    assert_eq!(a.copy("restore a").0, 0);
    assert!(fs::read(&file)? == newest, "not byte for byte");
    assert_eq!(mode(&file) & 0o077, 0, "only its owner reads it");
    assert_eq!(a.copy("restore a 20261203T003000Z older").0, 0);
    assert!(
        fs::read(a.at("older"))? == older,
        "not the one of that time"
    );
    assert_ne!(a.copy("restore a 20261201T003000Z gone").0, 0);
    assert!(!a.at("gone").exists(), "a removed one is not there");
    fs::write(&file, "mine")?;
    assert_ne!(a.copy("restore a").0, 0);
    assert_eq!(
        fs::read(&file)?,
        b"mine",
        "an existing file is never overwritten"
    );

    // The other machine, through the server of a.
    night("b", "20261204T010000Z")?;
    store(&b, "");
    let of = |machine: &str| a.sql(&format!("{count} WHERE machine = '{machine}'"));
    assert_eq!([of("a"), of("b")], ["2", "1"]);
    assert_eq!(b.copy("restore a 20261204T003000Z read").0, 0);
    assert!(fs::read(b.at("read"))? == newest, "b reads a's copy");
    for [sql, says] in cells(
        "DELETE FROM machine_copy WHERE machine = 'a'              | DELETE 0
         INSERT INTO machine_copy VALUES ('a', now(), '\\x00')      | row-level security
         UPDATE machine_copy SET dump = '\\x00' WHERE machine = 'b' | permission denied",
    ) {
        has(&b.sql_at_a(sql), &[says])?;
    }
    assert_eq!([of("a"), of("b")], ["2", "1"]);
    let (code, listed) = b.copy("list");
    assert!(
        code == 0 && listed.lines().count() == 3,
        "every machine's: {listed}"
    );
    has(&listed, &["200000 bytes"])?;

    // A server that takes no changes gets no copy, but is still read.
    let refuse = "ALTER DATABASE login SET default_transaction_read_only = on";
    assert_eq!(a.sql(refuse), "");
    let (code, why) = b.copy("store");
    assert!(code != 0 && why.contains("No eligible"), "{why}");
    assert_eq!(b.copy("list"), (0, listed));
    let accept = "SET transaction_read_only = off; ALTER DATABASE login RESET ALL";
    assert_eq!(a.sql(accept), "");

    large_copies(&a, &b, &backups("a"))?;
    assert_eq!([of("a"), of("b")], ["2", "1"]);

    // Without shared machines nothing happens.
    night("a", "20261205T003000Z")?;
    write(&a.at("host.toml"), &own("a"));
    store(&a, "is empty");
    assert_eq!(of("a"), "2");
    Ok(())
}

/// A copy travels and is kept in pieces, and counts only whole.
fn large_copies(a: &Machine, b: &Machine, backups: &Path) -> Check {
    let migration = a.at("machines.sql");
    let (server, port) = (a.at("server"), a.port);
    let again = format!(
        "psql -h {} -p {port} -U postgres -d login -Xqv ON_ERROR_STOP=1 -f {}",
        server.display(),
        migration.display()
    );
    a.run(&again).ok()?;
    let count = "SELECT count(*) FROM machine_copy";
    assert_eq!(a.sql(count), "3", "the migration keeps what is there");

    // One from before the pieces, whole in its row. Random bytes do not compress.
    let bytes = "SELECT string_agg(decode(md5(n::text), 'hex'), '' ORDER BY n) FROM generate_series(1, 150000) n";
    let old = "'a', '2026-11-01 UTC'";
    let add = format!("INSERT INTO machine_copy (machine, taken, dump) VALUES ({old}, ({bytes}))");
    assert_eq!(a.sql(&add), "");
    assert_eq!(b.copy("restore a 20261101T000000Z legacy").0, 0);
    let sum = run("md5sum").args([b.at("legacy")]).ok()?;
    let wanted = a.sql("SELECT md5(dump) FROM machine_copy WHERE copy_version = 1");
    assert_eq!(sum.split(' ').next(), Some(&*wanted));
    a.sql("DELETE FROM machine_copy WHERE copy_version = 1");

    let source = backups.join("mios-pgvector-20261206T003000Z.sql.gz");
    let mut random = fs::File::open("/dev/urandom")?.take((48 << 20) + 10);
    std::io::copy(&mut random, &mut fs::File::create(&source)?)?;
    let of = "machine = 'a' AND taken = '2026-12-06 00:30 UTC'";
    let pieces = |of: &str| {
        a.sql(&format!(
            "SELECT count(*) FROM machine_copy_chunk WHERE {of}"
        ))
    };
    let interrupt = "CREATE FUNCTION interrupt_copy() RETURNS trigger LANGUAGE plpgsql AS
            $$ BEGIN RAISE EXCEPTION 'interrupted'; END $$;
        CREATE TRIGGER interrupt_copy BEFORE INSERT ON machine_copy_chunk FOR EACH ROW
            WHEN (NEW.ordinal = 2) EXECUTE FUNCTION interrupt_copy()";
    assert_eq!(a.sql(interrupt), "");
    let (code, why) = a.copy_limited("store");
    assert!(code != 0 && why.contains("interrupted"), "{why}");
    assert_eq!(a.sql(count), "3", "what was there stays");
    assert_eq!(pieces(of), "0", "nothing of a broken one stays");
    a.sql("DROP TRIGGER interrupt_copy ON machine_copy_chunk; DROP FUNCTION interrupt_copy()");

    let both = std::thread::scope(|threads| {
        let jobs = [(); 2].map(|()| threads.spawn(|| a.copy_limited("store")));
        jobs.map(|job| job.join().unwrap())
    });
    let before = both
        .iter()
        .filter(|run| run.1.contains("was stored before"));
    assert!(both.iter().all(|run| run.0 == 0), "{both:?}");
    assert_eq!(before.count(), 1, "two at once store it once: {both:?}");
    assert_eq!(pieces(of), "49");
    assert_eq!(a.sql(&format!("{count} WHERE machine = 'a'")), "2");
    assert_eq!(
        pieces("taken = '2026-12-03 00:30 UTC'"),
        "0",
        "removed whole"
    );
    assert_eq!(pieces("machine = 'b'"), "1");
    let foreign = "INSERT INTO machine_copy_chunk VALUES ('a', '2026-12-06 00:30 UTC', 49, 'bad')";
    has(&b.sql_at_a(foreign), &["row-level security"])?;

    let (code, why) = b.copy_limited("restore a 20261206T003000Z large");
    assert_eq!(code, 0, "{why}");
    run("cmp").args([&source, &b.at("large")]).ok()?;
    assert_eq!(mode(&b.at("large")), 0o600);

    // The same name with other content, and a piece that changed.
    let mut first = [0];
    let mut file = fs::File::options().read(true).write(true).open(&source)?;
    file.read_exact(&mut first)?;
    std::os::unix::fs::FileExt::write_all_at(&file, &[first[0] ^ 1], 0)?;
    let (code, why) = a.copy("store");
    assert!(code != 0 && why.contains("conflicting"), "{why}");
    for (broken, says) in [
        ("UPDATE machine_copy_chunk SET payload = set_byte(payload, 0, get_byte(payload, 0) # 1) WHERE ordinal = 0", "digest mismatch"),
        ("DELETE FROM machine_copy_chunk WHERE ordinal = 5", "chunk count"),
    ] {
        assert_eq!(a.sql(&format!("{broken} AND {of}")), "");
        let (code, why) = b.copy("restore a 20261206T003000Z corrupt");
        assert!(code != 0 && why.contains(says), "{why}");
        assert!(!b.at("corrupt").exists());
    }
    let left = fs::read_dir(b.at(""))?.flatten();
    let left = left.filter(|file| file.file_name().to_string_lossy().starts_with(".tmp"));
    assert_eq!(left.count(), 0, "a broken one leaves no file");
    Ok(())
}

/// What `server` and `vote` of machine a write with the shipped settings and three machines that vote. How each
/// setting is written, and which machines vote, is tested in the program's own module.
fn patroni() -> Check {
    let ports = ["login_db_api", "login_db_vote", "login_db_vote_peer"];
    let category = setting(&["ports", "categories", "login"]);
    assert_eq!(strings(category, "members"), ports);
    let number = |key| category.get(key).and_then(toml::Value::as_integer).unwrap();
    let ports = [0, 1, 2].map(|n| number("base") + n * number("stride"));
    let retired = setting(&["docs", "retired_ports"]).to_string();
    for port in ports {
        lacks(&retired, &[&port.to_string()])?;
    }
    let [api, vote, peer] = ports;

    let written = |use_patroni: bool, extra: &str| -> Outcome<_> {
        let dir = tempfile::tempdir()?;
        let host = format!(
            "[k3s]\nmachines = ['a', 'b', 'c']\n[shared_login]\nmachine = 'a'\nuse_patroni = {use_patroni}\n\
             machines = {{ a = '127.0.0.2', b = '127.0.0.3', c = '127.0.0.4' }}\n\
             [shared_login.settings]\nlisten_addresses = '127.0.0.2'\n[shared_login.patroni]\n{extra}\n"
        );
        write(&dir.path().join("host.toml"), &host);
        let tool = |command: &str| {
            let tool = miosd("mios-login-db.py").args([command]).args([dir.path()]);
            let tool = tool.env("MIOS_TOML", repo().join(TOML));
            tool.env("MIOS_HOST_TOML", dir.path().join("host.toml"))
                .done()
        };
        let done = [tool("server")?, tool("vote")?];
        let read = |name: &str| fs::read_to_string(dir.path().join(name)).ok();
        Ok((done, read("patroni.yml"), read("vote.yml"), read("hosts")))
    };
    let (done, config, votes, _) = written(false, "")?;
    assert_eq!(
        [done[0].code, done[1].code],
        [0, 1],
        "only use_patroni turns it on"
    );
    assert!(config.is_none() && votes.is_none());
    // Each of these can lose a save.
    for [rule, value] in cells(
        "synchronous_mode_strict | false
         synchronous_node_count  | 2
         failsafe_mode           | true",
    ) {
        let (done, config, ..) = written(true, &format!("{rule} = {value}"))?;
        let refused = done[0].code == 1 && done[0].err.contains(rule);
        assert!(refused && config.is_none(), "{done:?}");
    }

    let (done, Some(config), Some(votes), Some(hosts)) = written(true, "")? else {
        return Err("a machine that votes misses a file".into());
    };
    assert_eq!([done[0].code, done[1].code], [0, 0]);
    let database = setting(&["ports", "login_db"]);
    let watchdog = ["off", "automatic"][usize::from(Path::new("/dev/watchdog").exists())];
    let parse = |text: &str| serde_json::from_str::<serde_json::Value>(text);
    for (file, wanted) in [
        (
            parse(&config)?,
            format!(
                r#"/bootstrap/dcs/synchronous_mode true
                /bootstrap/dcs/synchronous_mode_strict true
                /bootstrap/dcs/synchronous_node_count 1
                /bootstrap/dcs/failsafe_mode false
                /bootstrap/method "mios_never"
                /bootstrap/mios_never/command "false"
                /etcd3/hosts ["a:{vote}","b:{vote}","c:{vote}"]
                /restapi/listen "127.0.0.2:{api}"
                /restapi/verify_client "required"
                /postgresql/data_dir "/login/server/data"
                /postgresql/custom_conf "/login/postgresql.conf"
                /postgresql/listen "127.0.0.2:{database}"
                /tags/nofailover true
                /watchdog/mode "{watchdog}""#
            ),
        ),
        (
            parse(&votes)?,
            format!(
                r#"/initial-cluster "a=https://a:{peer},b=https://b:{peer},c=https://c:{peer}"
                /listen-client-urls "https://127.0.0.2:{vote},https://127.0.0.1:{vote}"
                /client-transport-security/client-cert-auth true
                /peer-transport-security/trusted-ca-file "/login/machines""#
            ),
        ),
    ] {
        for line in wanted.lines() {
            let (path, value) = line.trim().split_once(' ').unwrap();
            assert_eq!(file.pointer(path), Some(&parse(value)?), "{path}");
        }
    }
    has(&hosts, &["127.0.0.1 localhost\n", "127.0.0.3 b\n"])
}

fn containers() -> Check {
    let password = regex::Regex::new(r"POSTGRES\w*_PASSWORD=")?;
    let all = setting(&["containers"]).to_string();
    assert!(!password.is_match(&all), "a unit has a database password");
    let unit = |name: &str| setting(&["containers", name]).to_string();
    has(
        &unit("mios-pgvector"),
        &[
            "hba_file=/run/mios-pgvector/pg_hba.conf",
            "ident_file=/run/mios-pgvector/pg_ident.conf",
        ],
    )?;
    let start = setting(&["containers", "mios-pgvector", "Service", "ExecStartPre"]).to_string();
    has(
        &start,
        &["/usr/libexec/mios/db/mios-db-signin.py /run/mios-pgvector"],
    )?;
    // Both containers share one folder, and so its SELinux level.
    let level = regex::Regex::new(r"--security-opt=label=level:[\w:,]+")?;
    let database = unit("mios-login-db");
    let level = level.find(&database).ok_or("no SELinux level")?.as_str();
    for (name, sidecar) in [("mios-login-db", "login_db"), ("mios-login-vote", "etcd")] {
        has(
            &unit(name),
            &["/var/lib/mios/login/hosts:/etc/hosts:ro", level],
        )?;
        let value = |key| {
            setting(&["containers", name, "Container", key])
                .as_str()
                .unwrap()
        };
        let image = setting(&["image", "sidecars", sidecar]).as_str().unwrap();
        has(value("Image"), &[&format!(":-{image}}}")])?;
        assert_eq!(value("Network"), "host");
        assert_eq!(value("User"), "${MIOS_SERVICES_PGVECTOR_UID:-826}");
    }
    let vote = |table, key| setting(&["containers", "mios-login-vote", table, key]).as_str();
    let runs = "/usr/local/bin/etcd --config-file /login/vote.yml";
    assert_eq!(vote("Container", "Exec"), Some(runs));
    let only = "/usr/libexec/mios/db/mios-login-db.py vote";
    assert_eq!(vote("Service", "ExecCondition"), Some(only));
    let own = setting(&["image", "sidecars", "login_db"]).as_str();
    assert!(own.is_some_and(|image| image.starts_with("localhost/mios-login-db")));
    Ok(())
}
