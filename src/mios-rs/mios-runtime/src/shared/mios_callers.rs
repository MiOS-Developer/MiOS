// AI-hint: Which account on this machine holds a caller's socket, by the kernel's word alone, and whether it may use the MiOS tools.
// AI-related: usr/lib/mios/mios_callers.py, usr/share/mios/mios.toml [security.local_callers], usr/libexec/mios/mios-pg-query
//! A tool runs with the operator's rights, so a loopback port is no sign-in. The answer comes from the kernel, never
//! from a header. Whoever is not allowed signs in to the Portal and uses the signed-in addresses.
use crate::support::{at, run, Outcome};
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

/// Whether PostgreSQL has this person as an enabled administrator; None while it does not answer.
fn ask_database(program: &str, uid: u32) -> Option<bool> {
    let sql = format!(
        "SELECT 1 FROM account WHERE uid = {uid} AND kind = 'user' AND enabled AND is_admin"
    );
    let done = run(&[program, &sql], None, Some(ANSWER)).ok()?;
    for line in String::from_utf8_lossy(&done.stderr).lines() {
        if line.starts_with("pg") {
            eprintln!("{line}");
        }
    }
    (done.code == 0 && !done.timed_out).then_some(!done.stdout.is_empty())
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
            let program = std::env::var("MIOS_PG_QUERY_BIN");
            let shipped = "/usr/libexec/mios/mios-pg-query";
            ask_database(program.as_deref().unwrap_or(shipped), uid).ok_or(Refusal::Database)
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
        net::{TcpListener, TcpStream},
        sync::mpsc,
    };

    const PEER: &str = "127.0.0.1:41000";
    const HERE: &str = "127.0.0.1:8770";

    fn point(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn the_kernel_names_the_account_of_a_live_socket_only() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        let (accepted, peer) = server.accept().unwrap();
        let here = accepted.local_addr().unwrap();
        // SAFETY: geteuid has no failure mode.
        let me = unsafe { libc::geteuid() };
        assert_eq!(owner(peer, here).unwrap().0, me);
        drop(client);
        assert_eq!(owner(peer, here), None);
        for elsewhere in ["127.0.0.1:1", "100.101.102.103:40000", "[::1]:5"] {
            assert_eq!(owner(point(elsewhere), point(HERE)), None);
        }
        assert_eq!(
            counted_as(Some(point("127.0.0.1:1")), here, "x"),
            "127.0.0.1"
        );
        assert_eq!(counted_as(None, here, "x"), "unknown");
    }

    #[test]
    fn only_a_complete_matching_reply_names_an_owner() {
        let wanted = socket_id(point(PEER), point(HERE));
        let mut reply = Vec::new();
        reply.extend(100u32.to_ne_bytes());
        reply.extend(20u16.to_ne_bytes());
        reply.extend(0u16.to_ne_bytes());
        reply.extend([1u32, 0].map(u32::to_ne_bytes).concat());
        reply.extend([2, 1, 0, 0]);
        reply.extend(&wanted);
        reply.extend([0u32, 0, 0, 1007, 12345].map(u32::to_ne_bytes).concat());
        reply.extend([12u16, 21].map(u16::to_ne_bytes).concat());
        reply.extend(77u64.to_ne_bytes());
        assert_eq!(read_diag(&reply, 2, &wanted), Some((1007, 77)));
        assert_eq!(read_diag(&reply[..20], 2, &wanted), None);
        // another length, sequence, port, no inode, an attribute without a size
        for (at, value) in [(0, 101), (8, 2), (20, 9), (84, 0), (88, 0)] {
            let mut wrong = reply.clone();
            wrong[at..at + 4].copy_from_slice(&u32::to_ne_bytes(value));
            assert_eq!(read_diag(&wrong, 2, &wanted), None, "at {at}");
        }
    }

    #[test]
    fn the_table_names_one_exact_socket_and_never_root() {
        let row = |peer: &str, here: &str, uid: &str, inode: &str| {
            let (peer, here) = (proc_endpoint(point(peer)), proc_endpoint(point(here)));
            format!("0: {peer} {here} 01 0:0 00:0 0 {uid} 0 {inode}\n")
        };
        let ask = |peer: &str, here: &str, rows: &str| {
            let table = format!("sl local_address rem_address inode\n{rows}");
            proc_owner(table.as_bytes(), point(peer), point(here))
        };
        #[cfg(target_endian = "little")]
        assert_eq!(proc_endpoint(point("127.0.0.1:42429")), "0100007F:A5BD");
        let good = row(PEER, HERE, "1007", "12345");
        assert_eq!(ask(PEER, HERE, &good), Some((1007, 0)));
        let (peer6, here6) = ("[::1]:41000", "[::1]:8770");
        let good6 = row(peer6, here6, "1007", "12345");
        assert_eq!(ask(peer6, here6, &good6), Some((1007, 0)));
        for rows in [
            row(PEER, HERE, "0", "12345"),
            row(PEER, HERE, "1007", "0"),
            row(HERE, PEER, "1007", "12345"),
            row("127.0.0.2:41000", HERE, "1007", "12345"),
            row(PEER, "127.0.0.1:8771", "1007", "12345"),
            good.repeat(2),
            good.replace("0100007F", "not-hex!"),
            format!("{good}truncated\n"),
        ] {
            assert_eq!(ask(PEER, HERE, &rows), None, "{rows}");
        }
        assert_eq!(proc_owner(good.as_bytes(), point(PEER), point(HERE)), None);
    }

    /// Accounts 1 and 2 have a group of their own name; which is `bin` and which `daemon` differs per distribution.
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
    fn a_broken_host_file_leaves_the_shipped_rules() {
        let folder = tempfile::tempdir().unwrap();
        let [broken, own] = ["mios.toml", "own.toml"].map(|name| folder.path().join(name));
        fs::write(&broken, "[security.local_callers]\naccounts = [\"x\"\n").unwrap();
        let text =
            "[security.local_callers]\ngroup = \"staff\"\n[colors]\nbg = \"\"\n[ports]\nx = 0\n";
        fs::write(&own, text).unwrap();
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
        let shipped = PathBuf::from(format!("{root}/usr/share/mios/mios.toml"));
        let policy = load_policy(&[shipped, broken.clone(), own]).unwrap();
        assert!(policy.accounts.contains(&"mios-ai".into()));
        assert!(policy.keep.contains(&"mios-editor".into()));
        assert_eq!(policy.group, "staff");
        assert!(load_policy(&[broken]).is_err());
    }

    #[test]
    fn accounts_groups_and_the_portal_decide() {
        let portal = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = portal.server_addr().to_ip().unwrap().port();
        let alone = rules("[ports]\nagent_pipe = 1\n[shared_login.machines]\n");
        assert_eq!(alone.portal, None);
        let asking = format!("[ports]\nagent_pipe = {port}\n[shared_login.machines]\na = \"b\"\n");
        let shared = rules(&asking);
        let relay = fs::metadata("/sys/fs/cgroup").unwrap().ino();
        let ask = |caller| judge(&shared, caller, u32::MAX, Duration::ZERO);
        assert_eq!(ask((0, relay)), Ok(false));
        assert_eq!(ask((0, relay + 99)), Ok(true));
        assert_eq!(ask((830, 0)), Ok(true));
        assert_eq!(ask((2, 0)), Ok(false), "a kept login");
        assert_eq!(ask((4242, 0)), Ok(false), "no such account");
        assert_eq!(
            judge(&shared, (4242, 0), 4242, Duration::ZERO),
            Ok(true),
            "this program's own account"
        );
        // Account 1 has the group. In `keep` nobody is asked about it; without the group neither.
        let [first, second] = [1, 2].map(|uid| account(uid).unwrap().0);
        for (keep, group) in [(&first, &first), (&second, &second)] {
            let (keep, group) = (vec![keep.clone()], group.clone());
            let refused = Policy {
                keep,
                group,
                ..rules(&asking)
            };
            assert_eq!(judge(&refused, (1, 0), u32::MAX, Duration::ZERO), Ok(false));
        }
        assert!(
            is_front_end(&shared, 0) && is_front_end(&shared, 830) && !is_front_end(&shared, 1)
        );
        // So the Portal is asked: yes, no, an error, no answer.
        let worker = std::thread::spawn(move || {
            for (status, body) in [(200, "true"), (200, "false"), (503, "true")] {
                let request = portal.recv().unwrap();
                assert_eq!(request.url(), "/portal/administrator?uid=1");
                let body = format!("{{\"admin\": {body}}}");
                let answer = tiny_http::Response::from_string(body).with_status_code(status);
                request.respond(answer).unwrap();
            }
        });
        let answers = [(); 3].map(|()| ask((1, 0)));
        worker.join().unwrap();
        assert_eq!(answers, [Ok(true), Ok(false), Err(Refusal::Database)]);
        // The first silence is final without a wait, and it was the Portal that was silent, not PostgreSQL.
        assert_eq!(ask((1, 0)), Err(Refusal::Portal));
        assert!(Refusal::Portal
            .body()
            .contains("the MiOS Portal does not answer"));
        assert_eq!(Refusal::Portal.status(), 503);
    }

    #[test]
    fn a_restarting_portal_gets_portal_wait_s() {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let back = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(900));
            let portal = tiny_http::Server::http(port).unwrap();
            let answer = tiny_http::Response::from_string(r#"{"admin": true}"#);
            portal.recv().unwrap().respond(answer).unwrap();
        });
        let url = format!("http://{port}");
        assert_eq!(ask_portal(&url, 1, Duration::from_secs(5)), Ok(true));
        back.join().unwrap();
        let began = Instant::now();
        assert_eq!(
            ask_portal(&url, 1, Duration::from_secs(1)),
            Err(Refusal::Portal)
        );
        assert!((500..1500).contains(&began.elapsed().as_millis()));
        let set = |text: &str| {
            rules(&format!(
                "portal_wait_s = {text}\n[ports]\nagent_pipe = 1\n[shared_login.machines]\n"
            ))
            .portal_wait
        };
        assert_eq!(
            [set("0"), set("2.5")],
            [Duration::ZERO, Duration::from_millis(2500)]
        );
        assert_eq!(
            rules("[ports]\nagent_pipe = 1\n[shared_login.machines]\n").portal_wait,
            PORTAL_WAIT
        );
    }

    #[test]
    fn the_database_answers_by_rows_and_exit_status() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let program = folder.path().join("query");
        let path = program.to_str().unwrap();
        let script = "#!/bin/sh\ncase $1 in *' 7 AND '*) echo 1;; *' 8 AND '*) ;; *' 9 AND '*) echo 1; exit 1;; *) exec sleep 9;; esac\n";
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let says = [7, 8, 9, 10].map(|uid| ask_database(path, uid));
        assert_eq!(says, [Some(true), Some(false), None, None]);
        assert_eq!(ask_database("/none", 7), None);
    }

    #[test]
    fn a_session_stays_with_its_account() {
        let seal = Seal::new().unwrap();
        let sealed = seal.close("s.1", &["1000"]);
        assert_eq!(seal.open(&sealed, &["1000"]).as_deref(), Some("s.1"));
        for (sealed, whose) in [
            (sealed.as_str(), vec!["1001"]),
            (&sealed, vec!["1000", ""]),
            (&sealed[..sealed.len() - 1], vec!["1000"]),
            ("s.1", vec!["1000"]),
            ("s1", vec!["1000"]),
        ] {
            assert_eq!(seal.open(sealed, &whose), None);
        }
        assert_eq!(Seal::new().unwrap().open(&sealed, &["1000"]), None);
        assert_eq!(admit(&seal, None, None), Err(Refusal::Account));
    }

    #[test]
    fn a_busy_stream_ends_soon_after_the_permission_does() {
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
