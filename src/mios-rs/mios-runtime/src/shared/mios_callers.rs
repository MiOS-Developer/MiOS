// AI-hint: Which account on this machine holds a caller's socket, by the kernel's word alone, and whether it may use the MiOS tools.
// AI-related: usr/lib/mios/mios_callers.py, usr/share/mios/mios.toml [security.local_callers], usr/libexec/mios/mios-pg-query
//! A tool runs with the operator's rights, so a loopback port is no sign-in. The answer comes from the kernel, never
//! from a header. Whoever is not allowed signs in to the Portal and uses the signed-in addresses.
use crate::{
    port::mios_pg_query,
    shared::mios_db_login::Login,
    support::{at, run, Outcome},
};
use hmac::{Hmac, Mac};
use mios_resolver::{layers, merge, ports};
use std::{
    fs,
    io::{BufRead, Read},
    net::{IpAddr, SocketAddr, UdpSocket},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    path::PathBuf,
    sync::{
        mpsc::{Receiver, RecvTimeoutError},
        OnceLock,
    },
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[];

/// A request header: what this one caller may not do ("desktop"). It only ever takes away.
pub const WITHOUT: &str = "mios-without";
/// The owner's login on every machine.
pub const OWNER_UID: u32 = 1000;
/// An open request is checked again this often.
pub const RECHECK: Duration = Duration::from_secs(2);
/// How long an answer may take.
pub const ANSWER: Duration = Duration::from_secs(2);
/// [security.local_callers].portal_wait_s when unset.
const PORTAL_WAIT: Duration = Duration::from_secs(6);
const PORTAL_PAUSE: Duration = Duration::from_millis(500);

/// The account and the control group (0: unknown) that hold a socket.
pub type Caller = (u32, u64);

const NETLINK_HEADER: usize = 16;
const DIAG_ANSWER: usize = NETLINK_HEADER + 72;
const SOCK_DIAG_BY_FAMILY: u16 = 20;
const INET_DIAG_CGROUP_ID: u16 = 21;

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let word = bytes.get(at..at + 4)?;
    Some(u32::from_ne_bytes(word.try_into().ok()?))
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let word = bytes.get(at..at + 2)?;
    Some(u16::from_ne_bytes(word.try_into().ok()?))
}

fn octets(point: SocketAddr) -> Vec<u8> {
    match point.ip() {
        IpAddr::V4(ip) => ip.octets().to_vec(),
        IpAddr::V6(ip) => ip.octets().to_vec(),
    }
}

/// Ports, addresses, any interface and no cookie: how sock_diag names one socket.
fn socket_id(peer: SocketAddr, here: SocketAddr) -> Vec<u8> {
    let mut id = [peer.port().to_be_bytes(), here.port().to_be_bytes()].concat();
    for point in [peer, here] {
        let mut address = octets(point);
        address.resize(16, 0);
        id.extend(address);
    }
    id.extend([0; 4]);
    id.extend([0xff; 8]);
    id
}

/// Ask sock_diag for one socket.
fn diag_owner(family: i32, wanted: &[u8]) -> Option<Caller> {
    let kind = libc::SOCK_DGRAM | libc::SOCK_CLOEXEC;
    // SAFETY: socket() takes no pointers.
    let fd = unsafe { libc::socket(libc::AF_NETLINK, kind, libc::NETLINK_SOCK_DIAG) };
    if fd < 0 {
        return None;
    }
    // SAFETY: fd is open and nothing else owns it. UdpSocket only lends its timeout and send, which work on any socket.
    let diag = UdpSocket::from(unsafe { OwnedFd::from_raw_fd(fd) });
    diag.set_read_timeout(Some(ANSWER)).ok()?;
    let length = (NETLINK_HEADER + 8 + wanted.len()) as u32;
    let mut request = length.to_ne_bytes().to_vec();
    request.extend(SOCK_DIAG_BY_FAMILY.to_ne_bytes());
    request.extend((libc::NLM_F_REQUEST as u16).to_ne_bytes());
    request.extend(1u32.to_ne_bytes()); // sequence
    request.extend(0u32.to_ne_bytes());
    request.extend([family as u8, libc::IPPROTO_TCP as u8, 0xff, 0]);
    request.extend(u32::MAX.to_ne_bytes()); // every TCP state
    request.extend(wanted);
    diag.send(&request).ok()?;
    let mut answer = [0u8; 8192];
    // SAFETY: an all-zero sockaddr_nl is valid.
    let mut sender: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of_val(&sender) as libc::socklen_t;
    // SAFETY: both buffers outlive the call and their true sizes are passed.
    let got = unsafe {
        libc::recvfrom(
            diag.as_raw_fd(),
            answer.as_mut_ptr().cast(),
            answer.len(),
            0,
            (&raw mut sender).cast(),
            &mut size,
        )
    };
    let answer = answer.get(..usize::try_from(got).ok()?)?;
    (sender.nl_pid == 0).then(|| read_diag(answer, family as u8, wanted))?
}

/// Only a complete reply about the very socket that was asked for names an owner.
fn read_diag(answer: &[u8], family: u8, wanted: &[u8]) -> Option<Caller> {
    let length = u32_at(answer, 0)? as usize;
    let answer = answer.get(..length).filter(|a| a.len() >= DIAG_ANSWER)?;
    if u16_at(answer, 4)? != SOCK_DIAG_BY_FAMILY
        || u32_at(answer, 8)? != 1
        || answer[16] != family
        || answer[20..56] != wanted[..36]
    {
        return None;
    }
    let (uid, inode) = (u32_at(answer, 80)?, u32_at(answer, 84)?);
    let (mut group, mut rest) = (0, &answer[DIAG_ANSWER..]);
    while rest.len() >= 4 {
        let size = u16_at(rest, 0)? as usize;
        let value = rest.get(4..size)?;
        if u16_at(rest, 2)? == INET_DIAG_CGROUP_ID {
            group = u64::from_ne_bytes(value.try_into().ok()?);
        }
        rest = rest.get(size.next_multiple_of(4)..).unwrap_or_default();
    }
    (inode != 0).then_some((uid, group)) // no inode: the program closed it, so nobody answers for it
}

/// An endpoint as /proc prints it: native-endian 32-bit words, then the port.
fn proc_endpoint(point: SocketAddr) -> String {
    let octets = octets(point);
    let words = octets
        .chunks(4)
        .filter_map(|word| u32_at(word, 0))
        .map(|word| format!("{word:08X}"));
    format!("{}:{:04X}", words.collect::<String>(), point.port())
}

/// The kernel's TCP table, for a runtime where sock_diag cannot answer. It has no control group, so it never names root,
/// which may be a forwarder. An ambiguous or malformed table names nobody.
fn proc_owner(table: impl BufRead, peer: SocketAddr, here: SocketAddr) -> Option<Caller> {
    let wanted = [peer, here].map(proc_endpoint);
    let well_formed = |text: &str| {
        let shape = |text: &str| text.replace(|c: char| c.is_ascii_hexdigit(), "0");
        shape(text) == shape(&wanted[0])
    };
    let (mut found, deadline) = (None, Instant::now() + ANSWER);
    let mut rows = table.lines();
    let header = rows.next()?.ok()?;
    let mut names = header.split_whitespace();
    if !names.any(|name| name == "local_address") || !names.any(|name| name == "inode") {
        return None;
    }
    for row in rows {
        let row = row.ok()?;
        let fields: Vec<_> = row.split_whitespace().collect();
        if Instant::now() >= deadline
            || fields.len() < 10
            || !well_formed(fields[1])
            || !well_formed(fields[2])
        {
            return None;
        }
        if fields[1..3] != wanted {
            continue;
        }
        let (uid, inode): (u32, u64) = (fields[7].parse().ok()?, fields[9].parse().ok()?);
        if uid == 0 || inode == 0 || found.is_some() {
            return None;
        }
        found = Some((uid, 0));
    }
    found
}

/// Who holds the other end (`peer`) of the connection accepted at `here`, or None when that is unproved.
pub fn owner(peer: SocketAddr, here: SocketAddr) -> Option<Caller> {
    if peer.is_ipv6() != here.is_ipv6() || peer.port() == 0 || here.port() == 0 {
        return None;
    }
    let (family, table) = if peer.is_ipv6() {
        (libc::AF_INET6, "/proc/thread-self/net/tcp6")
    } else {
        (libc::AF_INET, "/proc/thread-self/net/tcp")
    };
    diag_owner(family, &socket_id(peer, here)).or_else(|| {
        let scoped = |point| matches!(point, SocketAddr::V6(point) if point.scope_id() != 0);
        if scoped(peer) || scoped(here) {
            return None; // the table does not say which interface
        }
        // The network namespace of this thread, as sock_diag uses.
        let table = std::io::BufReader::new(fs::File::open(table).ok()?);
        proc_owner(table, peer, here)
    })
}

/// Whom a wrong password counts against: the address a forwarder of root's names, else the caller's own account.
pub fn counted_as(peer: Option<SocketAddr>, here: SocketAddr, client: &str) -> String {
    let Some(peer) = peer else {
        return "unknown".into();
    };
    match owner(peer, here) {
        Some((0, _)) => client.into(),
        Some((uid, _)) => format!("uid {uid}"),
        None => peer.ip().to_string(),
    }
}

struct Policy {
    accounts: Vec<String>,
    front_ends: Vec<String>,
    forwarders: Vec<String>,
    keep: Vec<String>,
    group: String,
    /// The Portal to ask, once the machines share one login database.
    portal: Option<String>,
    portal_wait: Duration,
}

/// The vendor and host files, which only root writes: every program can write to the database, and a service to its own
/// user's files. A file that does not parse is left out. `layers::merge_layer_files` would also leave out one with a blank
/// colour or an odd port in it, and with that the owner's rules in the same file.
fn load_policy(files: &[PathBuf]) -> Outcome<Policy> {
    let mut data = toml::Value::Table(toml::Table::new());
    let read = |file: &PathBuf| fs::read_to_string(file).ok()?.parse().ok();
    for layer in files.iter().filter_map(read) {
        merge::deep_merge(&mut data, toml::Value::Table(layer));
    }
    ports::derive_ports(&mut data);
    read_policy(&data)
}

fn read_policy(data: &toml::Value) -> Outcome<Policy> {
    let get = |key: &str| at(data, key).ok_or_else(|| format!("mios.toml has no {key}"));
    let names = |key: &str| -> Outcome<Vec<String>> { Ok(get(key)?.clone().try_into()?) };
    let text = |key: &str| -> Outcome<String> { Ok(get(key)?.clone().try_into()?) };
    let machines = get("shared_login.machines")?;
    let shared = machines.as_table().is_none_or(|table| !table.is_empty());
    let (host, port) = (text("network.loopback")?, get("ports.agent_pipe")?);
    Ok(Policy {
        accounts: names("security.local_callers.accounts")?,
        front_ends: match at(data, "security.local_callers.front_ends") {
            Some(_) => names("security.local_callers.front_ends")?,
            None => Vec::new(),
        },
        forwarders: names("security.local_callers.forwarders")?,
        keep: names("accounts.keep")?,
        group: text("security.local_callers.group")?,
        portal: shared.then(|| format!("http://{host}:{port}")),
        portal_wait: match at(data, "security.local_callers.portal_wait_s") {
            Some(set) => seconds(set)?,
            None => PORTAL_WAIT,
        },
    })
}

/// Read once; a failure is not kept.
fn policy() -> Option<&'static Policy> {
    static POLICY: OnceLock<Policy> = OnceLock::new();
    if POLICY.get().is_none() {
        match load_policy(&layers::resolve_layer_paths_below_user(None)) {
            Ok(policy) => drop(POLICY.set(policy)),
            Err(error) => eprintln!("mios_callers: {error}"),
        }
    }
    POLICY.get()
}

/// The first record of passwd or group that `pick` takes. A static binary sees only the file; getent also knows the
/// accounts that other sources of nsswitch.conf have.
fn lookup<T>(table: &str, key: &str, pick: impl Fn(&[&str]) -> Option<T>) -> Option<T> {
    let find = |text: &[u8]| {
        String::from_utf8_lossy(text)
            .lines()
            .filter(|line| !line.starts_with(['#', '+', '-'])) // no records, as in the C library
            .map(|line| line.split(':').collect::<Vec<_>>())
            .filter(|record| record.len() >= 4)
            .find_map(|record| pick(&record))
    };
    let file = fs::read(format!("/etc/{table}")).unwrap_or_default();
    find(&file).or_else(|| {
        let done = run(&["getent", table, "--", key], None, Some(ANSWER)).ok()?;
        find(&done.stdout)
    })
}

/// The name and the main group of an account.
fn account(uid: u32) -> Option<(String, String)> {
    let uid = uid.to_string();
    lookup("passwd", &uid, |record| {
        (record[2] == uid).then(|| (record[0].to_owned(), record[3].to_owned()))
    })
}

fn in_group(name: &str, main_group: &str, group: &str) -> bool {
    lookup("group", group, |record| {
        let member = record[2] == main_group || record[3].split(',').any(|one| one == name);
        (record[0] == group && member).then_some(())
    })
    .is_some()
}

fn seconds(value: &toml::Value) -> Outcome<Duration> {
    let number = value
        .as_float()
        .or_else(|| value.as_integer().map(|whole| whole as f64));
    let wait = number.and_then(|number| Duration::try_from_secs_f64(number.max(0.0)).ok());
    Ok(wait.ok_or("mios.toml has no valid security.local_callers.portal_wait_s")?)
}

/// Whether the login database that all machines share has this person as an administrator. Only the Portal can ask it.
/// A Portal that restarts does not listen for a few seconds, so silence is asked again until `wait` has passed. Its
/// answer, even an error, is final.
fn ask_portal(portal: &str, uid: u32, wait: Duration) -> Result<bool, Refusal> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(ANSWER))
        .proxy(None) // a proxy from the environment has no say in this
        .build()
        .into();
    let url = format!("{portal}/portal/administrator?uid={uid}");
    let deadline = Instant::now() + wait;
    loop {
        let sent = agent.get(&url).call();
        match sent.and_then(|mut answer| answer.body_mut().read_to_vec()) {
            Ok(text) => {
                let answer: Option<serde_json::Value> = serde_json::from_slice(&text).ok();
                let admin = answer.and_then(|answer| answer.get("admin")?.as_bool());
                return admin.ok_or(Refusal::Database);
            }
            Err(ureq::Error::StatusCode(_)) => return Err(Refusal::Database),
            Err(_) if Instant::now() + PORTAL_PAUSE >= deadline => return Err(Refusal::Portal),
            Err(_) => std::thread::sleep(PORTAL_PAUSE),
        }
    }
}

/// Whether PostgreSQL has this person as an enabled administrator; None while it does not answer. Asked by this process
/// itself: starting a program for each request takes longer than an answer may, once several arrive together.
fn ask_database(login: &Login, uid: u32, limit: Duration) -> Option<bool> {
    let sql = format!(
        "SELECT 1 FROM account WHERE uid = {uid} AND kind = 'user' AND enabled AND is_admin"
    );
    mios_pg_query::any_row(login, &sql, limit).ok()
}

fn is_front_end(policy: &Policy, uid: u32) -> bool {
    let number = uid.to_string();
    let name = account(uid).map_or_else(|| number.clone(), |found| found.0);
    let front_ends = &policy.front_ends;
    front_ends.contains(&name) || front_ends.contains(&number)
}

/// Whether this account is a service people sign in to, so that its tool calls must name the person they are for: the
/// kernel only knows the service. None when the settings cannot be read.
pub fn acts_for_people(uid: u32) -> Option<bool> {
    Some(is_front_end(policy()?, uid))
}

/// How long `owner()` and `admit()` may take together, for a caller that runs them on another thread.
pub fn patience() -> Duration {
    2 * ANSWER + policy().map_or(PORTAL_WAIT, |policy| policy.portal_wait)
}

/// None while whoever has to be asked does not answer.
pub fn may_use_tools(caller: Caller) -> Option<bool> {
    verdict(caller, policy, Some(ANSWER)).ok()
}

/// `wait` bounds how long a restarting Portal gets; None is the time the settings give it.
fn verdict<'a>(
    (uid, group): Caller,
    policy: impl FnOnce() -> Option<&'a Policy>,
    wait: Option<Duration>,
) -> Result<bool, Refusal> {
    // SAFETY: geteuid has no failure mode.
    let own = unsafe { libc::geteuid() };
    if uid == own && uid != 0 {
        return Ok(true); // it can already do everything this process can
    }
    let policy = policy().ok_or(Refusal::Database)?;
    judge(
        policy,
        (uid, group),
        own,
        wait.unwrap_or(policy.portal_wait),
    )
}

fn judge(policy: &Policy, (uid, group): Caller, own: u32, wait: Duration) -> Result<bool, Refusal> {
    let forwarded = |unit: &String| {
        let slice = ["system.slice/", ""][usize::from(unit.contains('/'))];
        fs::metadata(format!("/sys/fs/cgroup/{slice}{unit}")).is_ok_and(|unit| unit.ino() == group)
    };
    // A forwarder runs as root for anyone who connects to it.
    if uid == 0 && policy.forwarders.iter().any(forwarded) {
        return Ok(false);
    }
    let person = account(uid);
    let number = uid.to_string();
    let name = person.as_ref().map_or(&number, |found| &found.0);
    if uid == own || policy.accounts.contains(name) {
        return Ok(true);
    }
    // PostgreSQL does not decide about the logins in `keep`. Every program here can write to it, so its word alone makes
    // nobody an administrator, nor does it lock the owner out.
    if policy.keep.contains(name)
        || !person.is_some_and(|(name, main_group)| in_group(&name, &main_group, &policy.group))
    {
        return Ok(false);
    }
    match &policy.portal {
        _ if uid == OWNER_UID => Ok(true),
        Some(portal) => ask_portal(portal, uid, wait),
        None => {
            let login = mios_pg_query::login().map_err(|_| Refusal::Database)?;
            ask_database(&login, uid, wait.max(ANSWER)).ok_or(Refusal::Database)
        }
    }
}

/// Session ids that are worth something only to the one they were given to, and only in this process.
pub struct Seal([u8; 64]);

impl Seal {
    pub fn new() -> std::io::Result<Seal> {
        let mut key = [0; 64];
        fs::File::open("/dev/urandom")?.read_exact(&mut key)?;
        Ok(Seal(key))
    }

    pub fn close(&self, session: &str, whose: &[&str]) -> String {
        let mut mac = Hmac::<sha2::Sha256>::new(&self.0.into());
        for part in std::iter::once(&session).chain(whose) {
            mac.update(&part.len().to_ne_bytes());
            mac.update(part.as_bytes());
        }
        format!("{session}.{:x}", mac.finalize().into_bytes())
    }

    /// The session id, or None when it is not theirs.
    pub fn open(&self, sealed: &str, whose: &[&str]) -> Option<String> {
        let session = sealed.rsplit_once('.')?.0.to_owned();
        let right = self.close(&session, whose);
        let pairs = right.bytes().zip(sealed.bytes());
        let differ = pairs.fold(0, |differ, (a, b)| differ | (a ^ b)); // in the same time wherever they differ
        (right.len() == sealed.len() && differ == 0 && !session.is_empty()).then_some(session)
    }
}

/// The gate before every tool server. `caller` is `owner()` of a TCP connection or the peer credentials of a unix one, and
/// `session` the caller's Mcp-Session-Id, which `seal.close(id, &[uid])` gave out. The answer is the server's own session id,
/// or why it is refused. A path that is open to everyone, or a request the Portal signed in, does not come here.
pub fn admit(
    seal: &Seal,
    caller: Option<Caller>,
    session: Option<&str>,
) -> Result<Option<String>, Refusal> {
    admit_under(policy, seal, caller, session)
}

fn admit_under<'a>(
    policy: impl FnOnce() -> Option<&'a Policy>,
    seal: &Seal,
    caller: Option<Caller>,
    session: Option<&str>,
) -> Result<Option<String>, Refusal> {
    let caller = caller.ok_or(Refusal::Account)?;
    if !verdict(caller, policy, None)? {
        return Err(Refusal::Account);
    }
    let uid = caller.0.to_string();
    session
        .map(|sealed| seal.open(sealed, &[&uid]).ok_or(Refusal::Session)) // an MCP client then starts a new session
        .transpose()
}

/// Why `admit` turned a request away. A 401 also needs `WWW-Authenticate: Bearer`, and a websocket closes with 1008.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Refusal {
    Account,
    Session,
    Database,
    /// The Portal, which asks the shared login database, is silent: usually it restarts.
    Portal,
}

impl Refusal {
    pub fn status(self) -> u16 {
        match self {
            Refusal::Account => 401,
            Refusal::Session => 404,
            Refusal::Database | Refusal::Portal => 503,
        }
    }

    pub fn body(self) -> &'static str {
        match self {
            Refusal::Account => {
                r#"{"error": "this account may not use the MiOS tools here: sign in to the MiOS Portal and use its address"}"#
            }
            Refusal::Session => r#"{"error": "Session not found: start a new one"}"#,
            Refusal::Database => {
                r#"{"error": "PostgreSQL does not answer, so nobody can be checked"}"#
            }
            Refusal::Portal => {
                r#"{"error": "the MiOS Portal does not answer (it may be restarting), so nobody can be checked: try again shortly"}"#
            }
        }
    }
}

/// Holds an open request to its permission: `next` hands over what the worker sends and ends with Timeout soon after
/// `check` stops saying yes in time. A command that a tool has already started runs to its end.
pub struct WhileAllowed<F> {
    check: F,
    due: Instant,
}

impl<F: FnMut() -> bool> WhileAllowed<F> {
    pub fn new(check: F) -> Self {
        let due = Instant::now() + RECHECK;
        Self { check, due }
    }

    pub fn next<T>(&mut self, from: &Receiver<T>) -> Result<T, RecvTimeoutError> {
        loop {
            let asked = Instant::now();
            if asked >= self.due {
                if !(self.check)() || asked.elapsed() > ANSWER {
                    return Err(RecvTimeoutError::Timeout);
                }
                self.due = Instant::now() + RECHECK;
            }
            match from.recv_timeout(self.due.saturating_duration_since(Instant::now())) {
                Err(RecvTimeoutError::Timeout) => {}
                answer => return answer,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        net::{TcpListener, TcpStream},
        sync::mpsc,
    };

    /// One connection of a PostgreSQL that knows accounts 7 (an administrator) and 8, refuses 9 and is silent about others.
    fn answer_as_postgres(mut stream: TcpStream) {
        let mut heard = [0; 512];
        assert_ne!(stream.read(&mut heard).unwrap(), 0);
        stream
            .write_all(b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I")
            .unwrap();
        let size = stream.read(&mut heard).unwrap();
        let sql = String::from_utf8_lossy(&heard[..size]);
        let answer: &[u8] = if sql.contains("uid = 7 AND kind = 'user' AND enabled AND is_admin") {
            b"D\0\0\0\x0b\0\x01\0\0\0\x011Z\0\0\0\x05I"
        } else if sql.contains("uid = 8 ") {
            b"Z\0\0\0\x05I"
        } else if sql.contains("uid = 9 ") {
            b"D\0\0\0\x0b\0\x01\0\0\0\x011E\0\0\0\x09Mno\0\0Z\0\0\0\x05I"
        } else {
            b""
        };
        stream.write_all(answer).unwrap();
        let _ = stream.read(&mut heard); // until the other side ends it
    }

    fn point(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn the_kernel_names_only_the_account_that_holds_this_very_socket() {
        const V4: [&str; 2] = ["127.0.0.1:41000", "127.0.0.1:8770"];
        const V6: [&str; 2] = ["[::1]:41000", "[::1]:8770"];
        let ends = V4.map(point);

        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        let (accepted, peer) = server.accept().unwrap();
        let here = accepted.local_addr().unwrap();
        // SAFETY: geteuid has no failure mode.
        let me = unsafe { libc::geteuid() };
        assert_eq!(owner(peer, here).unwrap().0, me);
        drop(client);
        assert_eq!(owner(peer, here), None, "closed");
        for elsewhere in ["127.0.0.1:1", "100.101.102.103:40000", "[::1]:5"] {
            assert_eq!(owner(point(elsewhere), ends[1]), None, "{elsewhere}");
        }
        for (peer, counted) in [("127.0.0.1:1", "127.0.0.1"), ("", "unknown")] {
            assert_eq!(counted_as(peer.parse().ok(), here, "x"), counted);
        }

        let wanted = socket_id(ends[0], ends[1]);
        let shorts = |words: [u16; 2]| words.map(u16::to_ne_bytes).concat();
        let reply = [
            100u32.to_ne_bytes().to_vec(),
            shorts([20, 0]),
            [1u32, 0].map(u32::to_ne_bytes).concat(),
            vec![2, 1, 0, 0],
            wanted.clone(),
            [0u32, 0, 0, 1007, 12345].map(u32::to_ne_bytes).concat(),
            shorts([12, 21]),
            77u64.to_ne_bytes().to_vec(),
        ]
        .concat();
        let with = |at: usize, value: u32| {
            let mut reply = reply.clone();
            reply[at..at + 4].copy_from_slice(&value.to_ne_bytes());
            reply
        };
        for (case, reply, owner) in [
            ("whole", reply.clone(), Some((1007, 77))),
            ("cut short", reply[..20].to_vec(), None),
            ("another length", with(0, 101), None),
            ("another sequence", with(8, 2), None),
            ("another port", with(20, 9), None),
            ("no inode", with(84, 0), None),
            ("an attribute without a size", with(88, 0), None),
        ] {
            assert_eq!(read_diag(&reply, 2, &wanted), owner, "{case}");
        }

        #[cfg(target_endian = "little")]
        assert_eq!(proc_endpoint(point("127.0.0.1:42429")), "0100007F:A5BD");
        let row = |ends: [&str; 2], uid: u32, inode: u32| {
            let [peer, here] = ends.map(|end| proc_endpoint(point(end)));
            format!("0: {peer} {here} 01 0:0 00:0 0 {uid} 0 {inode}\n")
        };
        let good = row(V4, 1007, 12345);
        let [peer, here] = V4;
        let (elsewhere, next) = (["127.0.0.2:41000", here], [peer, "127.0.0.1:8771"]);
        for (case, asked, rows, owner) in [
            ("IPv4", V4, good.clone(), Some((1007, 0))),
            ("IPv6", V6, row(V6, 1007, 12345), Some((1007, 0))),
            ("root", V4, row(V4, 0, 12345), None),
            ("no inode", V4, row(V4, 1007, 0), None),
            ("the other end", V4, row([here, peer], 1007, 12345), None),
            ("another address", V4, row(elsewhere, 1007, 12345), None),
            ("another port", V4, row(next, 1007, 12345), None),
            ("twice", V4, good.repeat(2), None),
            ("not hex", V4, good.replace("0100007F", "not-hex!"), None),
            ("truncated", V4, format!("{good}truncated\n"), None),
        ] {
            let table = format!("sl local_address rem_address inode\n{rows}");
            let [peer, here] = asked.map(point);
            assert_eq!(proc_owner(table.as_bytes(), peer, here), owner, "{case}");
        }
        assert_eq!(proc_owner(good.as_bytes(), ends[0], ends[1]), None);
    }

    #[test]
    fn the_rules_the_portal_and_the_database_decide_who_may_use_the_tools() {
        let folder = tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| {
            let path = folder.path().join(name);
            fs::write(&path, text).unwrap();
            path
        };

        // A broken host file leaves the shipped rules.
        let broken = file("mios.toml", "[security.local_callers]\naccounts = [\"x\"\n");
        let own = file(
            "own.toml",
            "[security.local_callers]\ngroup = \"staff\"\n[colors]\nbg = \"\"\n[ports]\nx = 0\n",
        );
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
        let shipped = PathBuf::from(format!("{root}/usr/share/mios/mios.toml"));
        let policy = load_policy(&[shipped, broken.clone(), own]).unwrap();
        assert!(policy.accounts.contains(&"mios-ai".into()));
        assert!(policy.keep.contains(&"mios-editor".into()));
        assert_eq!(policy.group, "staff");
        assert!(load_policy(&[broken]).is_err());

        // Accounts 1 and 2 have a group of their own name; which is `bin` and which `daemon` differs per distribution.
        let [first, second] = [1, 2].map(|uid| account(uid).unwrap().0);
        let rules = |keep: &str, group: &str, extra: &str| {
            let text = format!(
                "network.loopback = \"127.0.0.1\"\n[accounts]\nkeep = [\"{keep}\"]\n[security.local_callers]\n\
                 accounts = [\"root\", \"830\"]\ngroup = \"{group}\"\nforwarders = [\"/\"]\n\
                 front_ends = [\"root\", \"830\"]\n{extra}"
            );
            read_policy(&toml::from_str(&text).unwrap()).unwrap()
        };
        let alone = "[ports]\nagent_pipe = 1\n[shared_login.machines]\n";
        assert_eq!(rules(&second, &first, alone).portal, None);
        for (setting, wait) in [
            ("", PORTAL_WAIT),
            ("portal_wait_s = 0\n", Duration::ZERO),
            ("portal_wait_s = 2.5\n", Duration::from_millis(2500)),
        ] {
            let policy = rules(&second, &first, &format!("{setting}{alone}"));
            assert_eq!(policy.portal_wait, wait, "{setting:?}");
        }
        let portal = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = portal.server_addr().to_ip().unwrap().port();
        let asking = format!("[ports]\nagent_pipe = {port}\n[shared_login.machines]\na = \"b\"\n");
        let shared = rules(&second, &first, &asking);
        let kept = rules(&first, &first, &asking);
        let outside = rules(&second, &second, &asking);
        let relay = fs::metadata("/sys/fs/cgroup").unwrap().ino();
        for (case, policy, caller, own, may) in [
            ("a forwarder", &shared, (0, relay), u32::MAX, false),
            ("root itself", &shared, (0, relay + 99), u32::MAX, true),
            ("a listed account", &shared, (830, 0), u32::MAX, true),
            ("a kept login", &shared, (2, 0), u32::MAX, false),
            ("no such account", &shared, (4242, 0), u32::MAX, false),
            ("this program's account", &shared, (4242, 0), 4242, true),
            ("kept, in the group", &kept, (1, 0), u32::MAX, false),
            ("not in the group", &outside, (1, 0), u32::MAX, false),
        ] {
            let answer = judge(policy, caller, own, Duration::ZERO);
            assert_eq!(answer, Ok(may), "{case}");
        }
        for (uid, front_end) in [(0, true), (830, true), (1, false)] {
            assert_eq!(is_front_end(&shared, uid), front_end, "{uid}");
        }

        // Account 1 has the group, so the Portal is asked: yes, no, an error, no answer.
        let worker = std::thread::spawn(move || {
            for (status, body) in [(200, "true"), (200, "false"), (503, "true")] {
                let request = portal.recv().unwrap();
                assert_eq!(request.url(), "/portal/administrator?uid=1");
                let body = format!("{{\"admin\": {body}}}");
                let answer = tiny_http::Response::from_string(body).with_status_code(status);
                request.respond(answer).unwrap();
            }
        });
        let ask = || judge(&shared, (1, 0), u32::MAX, Duration::ZERO);
        let answers = [(); 3].map(|()| ask());
        worker.join().unwrap();
        assert_eq!(answers, [Ok(true), Ok(false), Err(Refusal::Database)]);
        // The first silence is final without a wait, and it was the Portal that was silent, not PostgreSQL.
        assert_eq!(ask(), Err(Refusal::Portal));
        let body = Refusal::Portal.body();
        assert!(body.contains("the MiOS Portal does not answer"), "{body}");
        assert_eq!(Refusal::Portal.status(), 503);

        // A Portal that comes back within the wait still decides; one that stays away is given up on in time.
        let unused = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = unused.local_addr().unwrap();
        drop(unused);
        let back = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(900));
            let portal = tiny_http::Server::http(port).unwrap();
            let answer = tiny_http::Response::from_string(r#"{"admin": true}"#);
            portal.recv().unwrap().respond(answer).unwrap();
        });
        let ask = |wait| ask_portal(&format!("http://{port}"), 1, Duration::from_secs(wait));
        assert_eq!(ask(5), Ok(true), "restarted");
        back.join().unwrap();
        let began = Instant::now();
        assert_eq!(ask(1), Err(Refusal::Portal), "stays away");
        assert!((500..1500).contains(&began.elapsed().as_millis()));

        // PostgreSQL is asked over the wire: a row, none, an error, silence, nobody there.
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let login = |port| Login {
            host: "127.0.0.1".into(),
            port,
            user: "mios".into(),
            password: String::new(),
            dbname: "mios".into(),
        };
        let here = login(server.local_addr().unwrap().port());
        std::thread::spawn(move || {
            for stream in server.incoming() {
                std::thread::spawn(move || answer_as_postgres(stream.unwrap()));
            }
        });
        let nobody = login(1);
        let limit = Duration::from_millis(500);
        for (case, login, uid, answer) in [
            ("a row", &here, 7, Some(true)),
            ("no row", &here, 8, Some(false)),
            ("a failure", &here, 9, None),
            ("silence", &here, 10, None),
            ("nobody", &nobody, 7, None),
        ] {
            assert_eq!(ask_database(login, uid, limit), answer, "{case}");
        }
        // Many checks at once are no reason for a refusal.
        let ask = || ask_database(&here, 7, ANSWER);
        std::thread::scope(|threads| {
            let asked: Vec<_> = (0..32).map(|_| threads.spawn(ask)).collect();
            for one in asked {
                assert_eq!(one.join().unwrap(), Some(true));
            }
        });

        let [seal, other] = [(); 2].map(|()| Seal::new().unwrap());
        let sealed = seal.close("s.1", &["1000"]);
        for (case, seal, sealed, whose, session) in [
            ("theirs", &seal, &*sealed, &["1000"][..], Some("s.1")),
            ("another account", &seal, &sealed, &["1001"], None),
            ("one part more", &seal, &sealed, &["1000", ""], None),
            ("cut", &seal, &sealed[..sealed.len() - 1], &["1000"], None),
            ("no seal", &seal, "s.1", &["1000"], None),
            ("no dot", &seal, "s1", &["1000"], None),
            ("another process", &other, &sealed, &["1000"], None),
        ] {
            assert_eq!(seal.open(sealed, whose).as_deref(), session, "{case}");
        }
        assert_eq!(admit(&seal, None, None), Err(Refusal::Account));

        // A busy stream ends soon after the permission does.
        let (send, stream) = mpsc::channel();
        std::thread::spawn(move || {
            while send.send(()).is_ok() {
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let (began, mut asked) = (Instant::now(), 0);
        let mut open = WhileAllowed::new(|| {
            asked += 1;
            asked < 2
        });
        let end = std::iter::repeat_with(|| open.next(&stream)).find_map(Result::err);
        assert_eq!(end, Some(RecvTimeoutError::Timeout));
        assert!((RECHECK * 2..RECHECK * 2 + ANSWER).contains(&began.elapsed()));
        assert_eq!(asked, 2);
    }

    fn rules(extra: &str) -> Policy {
        let [first, second] = [1, 2].map(|uid| account(uid).unwrap().0);
        let text = format!(
            "network.loopback = \"127.0.0.1\"\n[accounts]\nkeep = [\"{second}\"]\n[security.local_callers]\n\
             accounts = [\"root\", \"830\"]\ngroup = \"{first}\"\nforwarders = [\"/\"]\n\
             front_ends = [\"root\", \"830\"]\n{extra}"
        );
        read_policy(&toml::from_str(&text).unwrap()).unwrap()
    }

    #[test]
    fn from_test_mios_callers() {
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let shared = rules(&format!(
            "portal_wait_s = 3\n[ports]\nagent_pipe = {port}\n[shared_login.machines]\na = \"b\"\n"
        ));
        let seal = Seal::new().unwrap();
        let sealed = seal.close("s1", &["830"]);
        let ask = |uid, session| admit_under(|| Some(&shared), &seal, Some((uid, 0)), session);
        assert_eq!(ask(830, None), Ok(None));
        assert_eq!(ask(830, Some(&sealed)), Ok(Some("s1".into())));
        assert_eq!(ask(830, Some("s1")), Err(Refusal::Session));
        assert_eq!(ask(0, Some(&sealed)), Err(Refusal::Session));
        for uid in [2, 4242] {
            for session in [None, Some("s1"), Some(sealed.as_str())] {
                assert_eq!(
                    ask(uid, session),
                    Err(Refusal::Account),
                    "{uid} {session:?}"
                );
            }
        }
        let began = Instant::now();
        assert_eq!(ask(1, None), Err(Refusal::Portal));
        assert!(began.elapsed() > ANSWER, "not the wait of a re-check");
        let unread = admit_under(|| None, &seal, Some((4242, 0)), None);
        assert_eq!(unread, Err(Refusal::Database));
        let refusals = [Refusal::Account, Refusal::Session, Refusal::Database];
        assert_eq!(refusals.map(Refusal::status), [401, 404, 503]);
        assert!(Refusal::Database
            .body()
            .contains("PostgreSQL does not answer"));
    }
}
