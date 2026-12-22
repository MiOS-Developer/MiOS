// AI-hint: Loopback policy arbiter: allows or refuses a verb for the agent pipe, and hands the dGPU between the heavy AI lane and the gaming guest.
// AI-related: usr/lib/systemd/system/mios-policy-arbiter.service, usr/lib/mios/agent-pipe/mios_pipe/access/policy.py, usr/lib/mios/agent-pipe/mios_pipe/routing/lanes_resolver.py, usr/share/doc/mios/manual/gpu-arbiter.md
use crate::support::{self, Json, Outcome};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::{
        fd::FromRawFd,
        unix::{ffi::OsStrExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, MutexGuard, OnceLock, PoisonError},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-policy-arbiter", main)];

const AI_EXCLUSIVE: &str = "AI_EXCLUSIVE";
const DRAINING_SLEEP: &str = "DRAINING_SLEEP";
const VM_ATTACHED: &str = "VM_ATTACHED";
const RESTORING_AI: &str = "RESTORING_AI";

const DOMAIN: &str = "mios-xbox";
const CONTAINER: &str = "mios-llm-heavy";
const TIERS: [&str; 3] = ["read", "write", "interactive"];
const QMP_WAIT: Duration = Duration::from_secs(2);
const QMP_LIMIT: u64 = 64 << 10;
const HEAD_LIMIT: u64 = 64 << 10;
const BODY_LIMIT: i64 = 16 << 20;
const ACCEPT_PAUSE: Duration = Duration::from_millis(50);

fn env(name: &str) -> Option<String> {
    std::env::var_os(name).map(|value| value.to_string_lossy().into_owned())
}

/// Unlike eprintln!, a closed stderr must not end a handover halfway.
fn warn(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.into(), value)).into())
}

fn refusal(error: &str) -> Json {
    dict([("ok", Json::Bool(false)), ("error", text(error))])
}

/// Deny-list, then exclusive allow-list, then risk-tier ceiling. An unknown tier ranks above all known ones.
fn decide(verb: &str, tier: &str, deny: &str, allow: &str, ceiling: &str) -> Json {
    let verdict = |allow, reason: String, rule| {
        dict([
            ("allow", Json::Bool(allow)),
            ("reason", Json::Str(reason)),
            ("rule", text(rule)),
        ])
    };
    let listed = |csv: &str| {
        csv.split(',')
            .map(str::trim)
            .any(|name| !name.is_empty() && name == verb)
    };
    let rank = |tier: &str| {
        let tier = tier.trim().to_lowercase();
        TIERS
            .iter()
            .position(|known| *known == tier)
            .unwrap_or(TIERS.len())
    };
    if listed(deny) {
        let reason = format!("'{verb}' is on the arbiter deny-list");
        return verdict(false, reason, "deny_list");
    }
    if !matches!(allow.trim(), "" | "__none__") {
        let reason = match listed(allow) {
            true => String::new(),
            false => format!("'{verb}' is not on the arbiter allow-list"),
        };
        return verdict(reason.is_empty(), reason, "allow_list");
    }
    let ceiling = ceiling.trim().to_lowercase();
    if !ceiling.is_empty() && rank(tier) >= rank(&ceiling) {
        let reason =
            format!("'{verb}' ({tier}-tier) is at/above the arbiter block tier '{ceiling}'");
        return verdict(false, reason, "block_tier");
    }
    verdict(true, String::new(), "ok")
}

struct Held {
    state: &'static str,
    sleeping: bool,
    paused: bool,
}

impl Held {
    fn by(&self) -> &'static str {
        match self.state {
            AI_EXCLUSIVE | DRAINING_SLEEP => "ai",
            _ => "gaming",
        }
    }
}

struct Gpu {
    /// The VGA function, then its audio function.
    devices: [String; 2],
    state_files: [PathBuf; 2],
    /// None simulates every hotplug.
    qmp_socket: Option<PathBuf>,
    vllm_port: u16,
    held: Mutex<Held>,
}

impl Gpu {
    fn from_env() -> Gpu {
        let mocked = env("ARBITER_QMP_MOCK")
            .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "yes"));
        let socket = env("ARBITER_QMP_SOCKET")
            .unwrap_or_else(|| "/var/run/libvirt/qemu/mios-xbox.qmp".into());
        let state_file = env("MIOS_GPU_STATE_FILE").unwrap_or_else(|| "/run/mios/gpu-state".into());
        Gpu::new(
            ["0000:01:00.0", "0000:01:00.1"].map(String::from),
            [state_file.into(), "/run/mios-gpu-state".into()],
            (!mocked).then(|| socket.into()),
            env("MIOS_PORTS_VLLM")
                .and_then(|port| port.trim().parse().ok())
                .unwrap_or(8520),
        )
    }

    fn new(
        devices: [String; 2],
        state_files: [PathBuf; 2],
        qmp_socket: Option<PathBuf>,
        vllm_port: u16,
    ) -> Gpu {
        let gpu = Gpu {
            devices,
            state_files,
            qmp_socket,
            vllm_port,
            held: Mutex::new(Held {
                state: AI_EXCLUSIVE,
                sleeping: false,
                paused: false,
            }),
        };
        gpu.publish(&mut gpu.held(), AI_EXCLUSIVE);
        gpu
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The agent pipe reads these files on its routing path; an unwritable one is not an error.
    fn publish(&self, held: &mut Held, state: &'static str) {
        held.state = state;
        for path in &self.state_files {
            let _ = path.parent().map(std::fs::create_dir_all);
            let _ = std::fs::write(path, format!("{state}\n"));
        }
    }

    fn status(&self) -> Json {
        let held = self.held();
        dict([
            ("state", text(held.state)),
            ("held_by", text(held.by())),
            ("vllm_sleeping", Json::Bool(held.sleeping)),
            ("container_paused", Json::Bool(held.paused)),
            (
                "pci_devices",
                Json::List(self.devices.iter().map(|device| text(device)).collect()),
            ),
            ("domain", text(DOMAIN)),
        ])
    }

    fn claim(&self) -> Result<Json, String> {
        if let Some(done) = self.begin("claim", AI_EXCLUSIVE, DRAINING_SLEEP, VM_ATTACHED)? {
            return Ok(done);
        }
        let asleep = self.vllm("sleep", Duration::from_secs(2));
        if !asleep {
            podman("pause");
        }
        {
            let mut held = self.held();
            held.sleeping = asleep;
            held.paused = !asleep;
        }
        for device in &self.devices {
            bind_driver(Path::new("/sys/bus/pci"), device, "vfio-pci");
        }
        for (device, id) in self.devices.iter().zip(["gpu_vga", "gpu_audio"]) {
            let host = device.strip_prefix("0000:").unwrap_or(device);
            self.qmp(
                "device_add",
                dict([
                    ("driver", text("vfio-pci")),
                    ("host", text(host)),
                    ("id", text(id)),
                    ("bus", text("pcie.1")),
                ]),
            );
        }
        Ok(self.finish(AI_EXCLUSIVE, VM_ATTACHED))
    }

    fn release(&self) -> Result<Json, String> {
        if let Some(done) = self.begin("release", VM_ATTACHED, RESTORING_AI, AI_EXCLUSIVE)? {
            return Ok(done);
        }
        for id in ["gpu_vga", "gpu_audio"] {
            self.qmp("device_del", dict([("id", text(id))]));
        }
        for (device, driver) in self.devices.iter().zip(["nvidia", "snd_hda_intel"]) {
            bind_driver(Path::new("/sys/bus/pci"), device, driver);
        }
        let (sleeping, paused) = {
            let held = self.held();
            (held.sleeping, held.paused)
        };
        if paused {
            podman("unpause");
            self.held().paused = false;
        }
        if sleeping {
            self.vllm("wake_up", Duration::from_secs(5));
            self.held().sleeping = false;
        }
        Ok(self.finish(VM_ATTACHED, AI_EXCLUSIVE))
    }

    /// Enter the transitional state `via`, or answer at once when the GPU is already where it should be.
    fn begin(
        &self,
        verb: &str,
        from: &'static str,
        via: &'static str,
        to: &'static str,
    ) -> Result<Option<Json>, String> {
        let mut held = self.held();
        if held.state == to {
            let message = match to {
                VM_ATTACHED => "Already claimed for gaming",
                _ => "Already released to AI",
            };
            return Ok(Some(dict([
                ("ok", Json::Bool(true)),
                ("state", text(to)),
                ("message", text(message)),
                ("held_by", text(held.by())),
            ])));
        }
        if held.state != from {
            return Err(format!(
                "Cannot {verb} gaming from state '{}'. Must be in '{from}'.",
                held.state
            ));
        }
        self.publish(&mut held, via);
        Ok(None)
    }

    fn finish(&self, from: &str, to: &'static str) -> Json {
        let mut held = self.held();
        self.publish(&mut held, to);
        dict([
            ("ok", Json::Bool(true)),
            ("state", text(to)),
            ("previous_state", text(from)),
            ("held_by", text(held.by())),
            ("vllm_sleeping", Json::Bool(held.sleeping)),
            ("container_paused", Json::Bool(held.paused)),
        ])
    }

    fn vllm(&self, call: &str, timeout: Duration) -> bool {
        let url = format!("http://127.0.0.1:{}/{call}", self.vllm_port);
        let headers = [("Content-Type", "application/json")];
        support::http("POST", &url, &headers, Some(b"{}"), timeout)
            .is_ok_and(|reply| reply.status == 200)
    }

    /// One command on its own connection. A failure is only reported: the handover goes on.
    fn qmp(&self, execute: &str, arguments: Json) {
        let Some(path) = self.qmp_socket.as_ref().filter(|path| path.exists()) else {
            return;
        };
        let command = dict([("execute", text(execute)), ("arguments", arguments)]);
        let exchange = || -> Outcome<Json> {
            let stream = connect(path)?;
            let mut lines = BufReader::new((&stream).take(QMP_LIMIT)).lines();
            let mut reply = || -> Outcome<Json> {
                loop {
                    let line = lines.next().ok_or("the connection closed")??;
                    let message = Json::parse(&line)?;
                    if message.get("event").is_none() {
                        return Ok(message);
                    }
                }
            };
            reply()?;
            (&stream).write_all(b"{\"execute\": \"qmp_capabilities\"}\n")?;
            reply()?;
            (&stream).write_all((command.dumps(false, true) + "\n").as_bytes())?;
            reply()
        };
        match exchange() {
            Ok(reply) if reply.get("error").is_some() => {
                warn(&format!("QMP error response: {}", reply.dumps(false, true)));
            }
            Ok(_) => {}
            Err(error) => warn(&format!(
                "Failed executing QMP command on {}: {error}",
                path.display()
            )),
        }
    }
}

/// UnixStream::connect has no timeout, and waits forever once unanswered connections fill QEMU's backlog.
fn connect(path: &Path) -> std::io::Result<UnixStream> {
    let name = path.as_os_str().as_bytes();
    // SAFETY: all-zero bytes are a valid sockaddr_un.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if name.len() >= address.sun_path.len() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (to, from) in address.sun_path.iter_mut().zip(name) {
        *to = *from as libc::c_char;
    }
    // SAFETY: no pointers; the result is checked before use.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fd is a fresh socket that nothing else owns.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    stream.set_read_timeout(Some(QMP_WAIT))?;
    // The kernel applies the send timeout to connect() as well.
    stream.set_write_timeout(Some(QMP_WAIT))?;
    // SAFETY: address is an initialised, NUL-terminated sockaddr_un of the size given.
    let failed = unsafe {
        libc::connect(
            fd,
            (&raw const address).cast(),
            std::mem::size_of_val(&address) as libc::socklen_t,
        )
    };
    match failed {
        0 => Ok(stream),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// The handover goes on when this fails: a host without the podman lane has nothing to pause.
fn podman(action: &str) {
    let _ = Command::new("podman").args([action, CONTAINER]).output();
}

/// Move `device` to `driver`; an absent device or driver is skipped.
fn bind_driver(pci: &Path, device: &str, driver: &str) {
    let current = pci.join("devices").join(device).join("driver");
    let bind = pci.join("drivers").join(driver).join("bind");
    let moved = || {
        if current.exists() {
            std::fs::write(current.join("unbind"), device)?;
        }
        if bind.exists() {
            std::fs::write(&bind, device)?;
        }
        std::io::Result::Ok(())
    };
    if !pci.join("devices").join(device).exists() {
        return;
    }
    if let Err(error) = moved() {
        warn(&format!(
            "Sysfs PCI driver binding failed for {device} -> {driver}: {error}"
        ));
    }
}

struct Service {
    host: String,
    port: u16,
    /// Made on first use, because making it publishes the starting state.
    gpu: OnceLock<Gpu>,
}

impl Service {
    fn gpu(&self) -> &Gpu {
        self.gpu.get_or_init(Gpu::from_env)
    }

    fn answer(&self, head: &Head, input: impl Read) -> (u16, Json) {
        match head.method.as_str() {
            "GET" => (200, self.get(&head.path)),
            "POST" => match body(&head.length, input) {
                Ok(asked) => self.post(&head.path, &asked),
                Err((status, error)) => (status, refusal(error)),
            },
            _ => (501, refusal("Unsupported method")),
        }
    }

    fn get(&self, path: &str) -> Json {
        if matches!(path, "/gpu/state" | "/gpu/status" | "/v1/gpu/state") {
            return self.gpu().status();
        }
        dict([
            ("object", text("mios.policy.arbiter")),
            ("ok", Json::Bool(true)),
            ("host", text(&self.host)),
            ("port", Json::Int(self.port.into())),
            ("gpu_state", text(self.gpu().held().state)),
        ])
    }

    fn post(&self, path: &str, asked: &Json) -> (u16, Json) {
        let moved = match path {
            "/gpu/claim" | "/v1/gpu/claim" => self.gpu().claim(),
            "/gpu/release" | "/v1/gpu/release" => self.gpu().release(),
            _ => {
                let field = |key| spelled(asked.get(key));
                let policy = |name| env(name).unwrap_or_default();
                Ok(decide(
                    &field("verb"),
                    &field("tier"),
                    &policy("MIOS_ARBITER_DENY"),
                    &policy("MIOS_ARBITER_ALLOW"),
                    &policy("MIOS_ARBITER_BLOCK_TIER"),
                ))
            }
        };
        match moved {
            Ok(done) => (200, done),
            Err(error) => {
                warn(&error);
                (409, refusal(&error))
            }
        }
    }
}

/// A verb or tier as the policy lists name it: Python's str() of the value.
fn spelled(value: Option<&Json>) -> String {
    match value {
        None => String::new(),
        Some(Json::Str(value)) => value.clone(),
        Some(Json::Null) => "None".into(),
        Some(Json::Bool(true)) => "True".into(),
        Some(Json::Bool(false)) => "False".into(),
        Some(other) => other.dumps(false, true),
    }
}

type Refused = (u16, &'static str);

struct Head {
    method: String,
    path: String,
    /// The Content-Length as sent; empty without one.
    length: String,
}

/// The request line and headers. None when the client sent nothing to answer.
fn head(input: impl BufRead) -> std::io::Result<Result<Option<Head>, Refused>> {
    let mut input = input.take(HEAD_LIMIT);
    let mut lines = Vec::new();
    loop {
        let mut line = Vec::new();
        input.read_until(b'\n', &mut line)?;
        let line = String::from_utf8_lossy(&line)
            .trim_end_matches(['\r', '\n'])
            .to_owned();
        if line.is_empty() {
            break;
        }
        lines.push(line);
    }
    if input.limit() == 0 {
        return Ok(Err((431, "Request head too large")));
    }
    let Some((first, headers)) = lines.split_first() else {
        return Ok(Ok(None));
    };
    let words: Vec<_> = first.split_whitespace().collect();
    let (method, path) = match words[..] {
        [method, path, version] if version.starts_with("HTTP/1.") => (method, path),
        _ => return Ok(Err((400, "Malformed HTTP request"))),
    };
    let length = headers
        .iter()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map_or("", |(_, value)| value.trim());
    Ok(Ok(Some(Head {
        method: method.into(),
        path: match path.starts_with("//") {
            true => format!("/{}", path.trim_start_matches('/')),
            false => path.into(),
        },
        length: length.into(),
    })))
}

/// The JSON object of a POST; a request without one counts as `{}`.
fn body(length: &str, input: impl Read) -> Result<Json, Refused> {
    let malformed = (400, "Malformed JSON payload");
    let length = match length {
        "" => 0,
        sent => sent.parse::<i64>().map_err(|_| malformed)?,
    };
    if length > BODY_LIMIT {
        return Err((413, "Request body too large"));
    }
    let length = u64::try_from(length).map_err(|_| malformed)?;
    let mut bytes = Vec::new();
    input
        .take(length)
        .read_to_end(&mut bytes)
        .map_err(|_| malformed)?;
    if bytes.is_empty() {
        return Ok(Json::Dict(Vec::new()));
    }
    match serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)) {
        Ok(asked @ Json::Dict(_)) => Ok(asked),
        Ok(_) => Err((400, "Request body must be a JSON object")),
        Err(_) => Err(malformed),
    }
}

/// One request, one HTTP/1.0 reply; returning closes the connection.
fn reply(service: &Service, mut stream: &TcpStream) -> std::io::Result<()> {
    let mut input = BufReader::new(stream);
    let (status, answer) = match head(&mut input)? {
        Ok(None) => return Ok(()),
        Ok(Some(head)) => service.answer(&head, input),
        Err((status, error)) => (status, refusal(error)),
    };
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        409 => "Conflict",
        413 => "Content Too Large",
        431 => "Request Header Fields Too Large",
        _ => "Not Implemented",
    };
    let answer = answer.dumps(false, true);
    let length = answer.len();
    let head = format!(
        "HTTP/1.0 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n"
    );
    stream.write_all((head + &answer).as_bytes())
}

/// A thread for each connection, so neither an idle client nor a handover of many seconds delays a verdict.
/// Never returns: leaving would forget who holds the GPU.
fn serve(service: &'static Service, listener: &TcpListener) -> ! {
    loop {
        let Ok((stream, _)) = listener.accept() else {
            // Out of descriptors, most likely: some come back as connections close.
            std::thread::sleep(ACCEPT_PAUSE);
            continue;
        };
        // When no thread can start, the connection closes unanswered.
        let _ = std::thread::Builder::new().spawn(move || reply(service, &stream));
    }
}

extern "C" fn interrupted(_: libc::c_int) {
    // SAFETY: _exit is async-signal-safe.
    unsafe { libc::_exit(0) }
}

fn main(_: &[String]) -> i32 {
    // SAFETY: the handler only calls _exit.
    unsafe {
        libc::signal(
            libc::SIGINT,
            interrupted as extern "C" fn(libc::c_int) as libc::sighandler_t,
        )
    };
    // Empty counts as unset; Python listened on every interface then.
    let host = env("MIOS_ARBITER_HOST")
        .filter(|host| !host.is_empty())
        .unwrap_or_else(|| "127.0.0.1".into());
    let port = [
        "MIOS_PORTS_ARBITER",
        "MIOS_PORT_ARBITER",
        "MIOS_ARBITER_PORT",
    ]
    .into_iter()
    .find_map(env)
    .filter(|port| !port.is_empty())
    .unwrap_or_else(|| "8760".into());
    let bound = || -> Outcome<_> {
        let port = port.trim().parse()?;
        Ok((port, TcpListener::bind((host.as_str(), port))?))
    };
    let (port, listener) = match bound() {
        Ok(bound) => bound,
        Err(error) => {
            warn(&format!("[mios-policy-arbiter] {host}:{port}: {error}"));
            return 1;
        }
    };
    warn(&format!("[mios-policy-arbiter] listening on {host}:{port}"));
    let service = Service {
        host,
        port,
        gpu: OnceLock::new(),
    };
    serve(Box::leak(Box::new(service)), &listener)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        net::SocketAddr,
        os::{fd::AsRawFd, unix::net::UnixListener},
    };
    use tiny_http::{Response, Server};

    fn gpu(dir: &Path, vllm_port: u16) -> Gpu {
        Gpu::new(
            ["absent:01:00.0", "absent:01:00.1"].map(String::from),
            [dir.join("run/gpu-state"), dir.join("second")],
            Some(dir.join("qmp")),
            vllm_port,
        )
    }

    #[test]
    fn verdicts_match_the_python_core() {
        let said = |verb, tier, deny, allow, ceiling| {
            decide(verb, tier, deny, allow, ceiling).dumps(false, true)
        };
        assert_eq!(
            said("x", "write", "", "__none__", ""),
            r#"{"allow": true, "reason": "", "rule": "ok"}"#
        );
        assert_eq!(
            said("rm", "read", " a , rm,", "rm", ""),
            r#"{"allow": false, "reason": "'rm' is on the arbiter deny-list", "rule": "deny_list"}"#
        );
        assert_eq!(
            said("b", "read", "", "a,b", "read"),
            r#"{"allow": true, "reason": "", "rule": "allow_list"}"#
        );
        // A list of nothing but commas is still an exclusive allow-list.
        assert_eq!(
            said("", "", "", ",", ""),
            r#"{"allow": false, "reason": "'' is not on the arbiter allow-list", "rule": "allow_list"}"#
        );
        assert_eq!(
            said("é", "Bogus", "", "", " Interactive "),
            r#"{"allow": false, "reason": "'\u00e9' (Bogus-tier) is at/above the arbiter block tier 'interactive'", "rule": "block_tier"}"#
        );
        assert!(said("x", "write", "", "", "interactive").starts_with(r#"{"allow": true"#));
        assert!(said("x", "write", "", "", "bogus").starts_with(r#"{"allow": true"#));
    }

    #[test]
    fn a_verb_that_is_not_text_is_spelled_as_python_does() {
        let of = |json| spelled(Json::parse(json).unwrap().get("verb"));
        assert_eq!(of(r#"{"verb": "rm"}"#), "rm");
        assert_eq!(of(r#"{"verb": true}"#), "True");
        assert_eq!(of(r#"{"verb": false}"#), "False");
        assert_eq!(of(r#"{"verb": null}"#), "None");
        assert_eq!(of(r#"{"verb": 12}"#), "12");
        assert_eq!(of("{}"), "");
    }

    #[test]
    fn a_handover_sleeps_the_lane_plugs_the_guest_and_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let vllm = Server::http("127.0.0.1:0").unwrap();
        let port = vllm.server_addr().to_ip().unwrap().port();
        let lane = std::thread::spawn(move || {
            [0; 2].map(|_| {
                let request = vllm.recv().unwrap();
                let url = request.url().to_owned();
                request.respond(Response::from_string("")).unwrap();
                url
            })
        });
        let listener = UnixListener::bind(dir.path().join("qmp")).unwrap();
        let guest = std::thread::spawn(move || {
            [0; 4].map(|_| {
                let (stream, _) = listener.accept().unwrap();
                let mut lines = BufReader::new(&stream).lines();
                (&stream).write_all(b"{\"QMP\": {}}\r\n").unwrap();
                lines.next().unwrap().unwrap();
                (&stream)
                    .write_all(b"{\"return\": {}}\r\n{\"event\": \"X\"}\r\n")
                    .unwrap();
                let asked = lines.next().unwrap().unwrap();
                (&stream).write_all(b"{\"return\": {}}\r\n").unwrap();
                asked
            })
        });
        let gpu = gpu(dir.path(), port);
        let published = || {
            ["run/gpu-state", "second"]
                .map(|name| std::fs::read_to_string(dir.path().join(name)).unwrap())
        };
        assert_eq!(published(), ["AI_EXCLUSIVE\n"; 2]);
        assert_eq!(
            gpu.claim().unwrap().dumps(false, true),
            r#"{"ok": true, "state": "VM_ATTACHED", "previous_state": "AI_EXCLUSIVE", "held_by": "gaming", "vllm_sleeping": true, "container_paused": false}"#
        );
        assert_eq!(published(), ["VM_ATTACHED\n"; 2]);
        assert_eq!(
            gpu.claim().unwrap().dumps(false, true),
            r#"{"ok": true, "state": "VM_ATTACHED", "message": "Already claimed for gaming", "held_by": "gaming"}"#
        );
        assert_eq!(
            gpu.release().unwrap().dumps(false, true),
            r#"{"ok": true, "state": "AI_EXCLUSIVE", "previous_state": "VM_ATTACHED", "held_by": "ai", "vllm_sleeping": false, "container_paused": false}"#
        );
        assert_eq!(published(), ["AI_EXCLUSIVE\n"; 2]);
        assert_eq!(lane.join().unwrap(), ["/sleep", "/wake_up"]);
        assert_eq!(
            guest.join().unwrap(),
            [
                r#"{"execute": "device_add", "arguments": {"driver": "vfio-pci", "host": "absent:01:00.0", "id": "gpu_vga", "bus": "pcie.1"}}"#,
                r#"{"execute": "device_add", "arguments": {"driver": "vfio-pci", "host": "absent:01:00.1", "id": "gpu_audio", "bus": "pcie.1"}}"#,
                r#"{"execute": "device_del", "arguments": {"id": "gpu_vga"}}"#,
                r#"{"execute": "device_del", "arguments": {"id": "gpu_audio"}}"#,
            ]
        );
    }

    #[test]
    fn a_second_handover_is_refused_while_one_runs() {
        let dir = tempfile::tempdir().unwrap();
        let gpu = gpu(dir.path(), 1);
        gpu.publish(&mut gpu.held(), DRAINING_SLEEP);
        assert_eq!(
            gpu.claim().unwrap_err(),
            "Cannot claim gaming from state 'DRAINING_SLEEP'. Must be in 'AI_EXCLUSIVE'."
        );
        assert_eq!(
            gpu.release().unwrap_err(),
            "Cannot release gaming from state 'DRAINING_SLEEP'. Must be in 'VM_ATTACHED'."
        );
        assert_eq!(gpu.held().state, DRAINING_SLEEP);
    }

    #[test]
    fn a_full_qmp_backlog_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qmp");
        let listener = UnixListener::bind(&path).unwrap();
        // SAFETY: a second listen() on a listening socket only changes its backlog.
        unsafe { libc::listen(listener.as_raw_fd(), 0) };
        let _waiting = connect(&path).unwrap();
        assert_eq!(
            connect(&path).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn a_device_moves_from_its_driver_to_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let pci = dir.path();
        for made in ["devices/d", "drivers/old", "drivers/new"] {
            std::fs::create_dir_all(pci.join(made)).unwrap();
        }
        std::os::unix::fs::symlink(pci.join("drivers/old"), pci.join("devices/d/driver")).unwrap();
        std::fs::write(pci.join("drivers/new/bind"), "").unwrap();
        bind_driver(pci, "d", "new");
        for wrote in ["old/unbind", "new/bind"] {
            assert_eq!(
                std::fs::read_to_string(pci.join("drivers").join(wrote)).unwrap(),
                "d"
            );
        }
    }

    /// Serves until the test process ends.
    fn start(dir: &Path, listener: TcpListener) -> SocketAddr {
        let address = listener.local_addr().unwrap();
        let service = Box::leak(Box::new(Service {
            host: "127.0.0.1".into(),
            port: 1,
            gpu: OnceLock::from(gpu(dir, 1)),
        }));
        std::thread::spawn(move || serve(service, &listener));
        address
    }

    fn loopback() -> TcpListener {
        TcpListener::bind("127.0.0.1:0").unwrap()
    }

    fn ask(to: SocketAddr, method: &str, path: &str, body: Option<&str>) -> (u16, String) {
        let url = format!("http://{to}{path}");
        let body = body.map(str::as_bytes);
        let got = support::http(method, &url, &[], body, Duration::from_secs(5)).unwrap();
        (got.status, String::from_utf8(got.body).unwrap())
    }

    /// Everything the service sends back for `request` before it closes the connection.
    fn raw(to: SocketAddr, request: &str) -> String {
        let mut stream = TcpStream::connect(to).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut got = String::new();
        stream.read_to_string(&mut got).unwrap();
        got
    }

    #[test]
    fn requests_are_checked_before_they_are_decided() {
        let dir = tempfile::tempdir().unwrap();
        let to = start(dir.path(), loopback());
        let ask = |method: &str, path: &str, body| ask(to, method, path, body);
        let refused = |status, error: &str| {
            let body = format!(r#"{{"ok": false, "error": "{error}"}}"#);
            (status, body)
        };
        assert_eq!(
            ask("POST", "/", Some("{bad")),
            refused(400, "Malformed JSON payload")
        );
        assert_eq!(
            ask("POST", "/gpu/claim", Some("[1]")),
            refused(400, "Request body must be a JSON object")
        );
        assert_eq!(ask("PUT", "/", Some("{}")).0, 501);
        assert_eq!(
            ask("POST", "/", Some(r#"{"verb": "x", "tier": null}"#)),
            (200, r#"{"allow": true, "reason": "", "rule": "ok"}"#.into())
        );
        assert_eq!(ask("POST", "/", Some("\u{feff}{\"verb\": \"x\"}")).0, 200);
        assert_eq!(
            ask("GET", "/status", None).1,
            r#"{"object": "mios.policy.arbiter", "ok": true, "host": "127.0.0.1", "port": 1, "gpu_state": "AI_EXCLUSIVE"}"#
        );
        assert_eq!(
            ask("GET", "/gpu/state", None).1,
            r#"{"state": "AI_EXCLUSIVE", "held_by": "ai", "vllm_sleeping": false, "container_paused": false, "pci_devices": ["absent:01:00.0", "absent:01:00.1"], "domain": "mios-xbox"}"#
        );
    }

    #[test]
    fn a_request_head_is_read_as_the_python_server_read_it() {
        let dir = tempfile::tempdir().unwrap();
        let to = start(dir.path(), loopback());
        assert_eq!(
            raw(
                to,
                "POST // HTTP/1.1\r\nCONTENT-LENGTH: 2\r\nContent-Length: 9\r\n\r\n{}"
            ),
            "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: 43\r\n\r\n\
             {\"allow\": true, \"reason\": \"\", \"rule\": \"ok\"}"
        );
        assert!(raw(to, "GET //gpu/state HTTP/1.0\n\n").contains("pci_devices"));
        assert_eq!(raw(to, "\r\n"), "");
        assert!(raw(to, "GET / HTTP/2.0\r\n\r\n").starts_with("HTTP/1.0 400 "));
        let endless = "x".repeat(HEAD_LIMIT as usize);
        assert!(raw(to, &endless).starts_with("HTTP/1.0 431 "));
    }

    #[test]
    fn a_burst_of_connections_that_stay_open_is_answered() {
        let dir = tempfile::tempdir().unwrap();
        let to = start(dir.path(), loopback());
        let _idle: Vec<_> = (0..20).map(|_| TcpStream::connect(to).unwrap()).collect();
        let mut burst: Vec<_> = (0..40).map(|_| TcpStream::connect(to).unwrap()).collect();
        for stream in &mut burst {
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream
                .write_all(b"POST / HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}")
                .unwrap();
        }
        for stream in &mut burst {
            let mut start = [0; 12];
            stream.read_exact(&mut start).unwrap();
            assert_eq!(&start, b"HTTP/1.0 200");
        }
    }

    #[test]
    fn running_out_of_descriptors_is_survived() {
        const ALONE: &str = "MIOS_ARBITER_TEST_ALONE";
        if env(ALONE).is_none() {
            // The limit counts for the whole process, so the other tests must not share it.
            let name = std::thread::current().name().unwrap().to_owned();
            let done = Command::new(std::env::current_exe().unwrap())
                .args([&name, "--exact", "--test-threads=1"])
                .env(ALONE, "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&done.stdout);
            assert!(done.status.success() && said.contains("1 passed"), "{said}");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let listener = loopback();
        let to = listener.local_addr().unwrap();
        let idle: Vec<_> = (0..30).map(|_| TcpStream::connect(to).unwrap()).collect();
        let next = std::fs::File::open("/dev/null").unwrap().as_raw_fd() as libc::rlim_t;
        let limit = libc::rlimit {
            rlim_cur: next + 5,
            rlim_max: next + 5,
        };
        // SAFETY: limit is an initialised rlimit.
        assert_eq!(
            unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) },
            0
        );
        start(dir.path(), listener);
        std::thread::sleep(ACCEPT_PAUSE * 4);
        assert!(std::fs::File::open("/dev/null").is_err());
        drop(idle);
        std::thread::sleep(ACCEPT_PAUSE * 4);
        assert_eq!(ask(to, "GET", "/status", None).0, 200);
    }
}
