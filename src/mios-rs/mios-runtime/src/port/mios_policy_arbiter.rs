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

    const ALLOWED: &str = r#"{"allow": true, "reason": "", "rule": "ok"}"#;
    const STATE: &str = r#"{"state": "AI_EXCLUSIVE", "held_by": "ai", "vllm_sleeping": false, "container_paused": false, "pci_devices": ["absent:01:00.0", "absent:01:00.1"], "domain": "mios-xbox"}"#;

    fn loopback() -> TcpListener {
        TcpListener::bind("127.0.0.1:0").unwrap()
    }

    /// Serves until the test process ends.
    fn start(dir: &Path, vllm_port: u16, listener: TcpListener) -> (&'static Service, SocketAddr) {
        let address = listener.local_addr().unwrap();
        let gpu = Gpu::new(
            ["absent:01:00.0", "absent:01:00.1"].map(String::from),
            [dir.join("run/gpu-state"), dir.join("second")],
            Some(dir.join("qmp")),
            vllm_port,
        );
        let service: &'static Service = Box::leak(Box::new(Service {
            host: "127.0.0.1".into(),
            port: 1,
            gpu: OnceLock::from(gpu),
        }));
        std::thread::spawn(move || serve(service, &listener));
        (service, address)
    }

    /// The status and body for `request`: a method, a path and, after them, any body.
    fn ask(to: SocketAddr, request: &str) -> String {
        let mut words = request.splitn(3, ' ');
        let (method, path) = (words.next().unwrap(), words.next().unwrap());
        let url = format!("http://{to}{path}");
        let body = words.next().map(str::as_bytes);
        let got = support::http(method, &url, &[], body, Duration::from_secs(5)).unwrap();
        format!("{} {}", got.status, String::from_utf8(got.body).unwrap())
    }

    /// Everything the service sends back before it closes the connection.
    fn received(stream: &mut TcpStream) -> String {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut got = String::new();
        stream.read_to_string(&mut got).unwrap();
        got
    }

    #[test]
    fn verdicts_and_gpu_handovers() {
        // verb|tier|deny|allow|ceiling. The fourth: only commas is still an exclusive allow-list.
        let verdicts = r#"
x|write||__none__| => {"allow": true, "reason": "", "rule": "ok"}
rm|read| a , rm,|rm| => {"allow": false, "reason": "'rm' is on the arbiter deny-list", "rule": "deny_list"}
b|read||a,b|read => {"allow": true, "reason": "", "rule": "allow_list"}
|||,| => {"allow": false, "reason": "'' is not on the arbiter allow-list", "rule": "allow_list"}
é|Bogus||| Interactive  => {"allow": false, "reason": "'\u00e9' (Bogus-tier) is at/above the arbiter block tier 'interactive'", "rule": "block_tier"}
x|write|||interactive => {"allow": true, "reason": "", "rule": "ok"}
pc_type|interactive|||interactive => {"allow": false, "reason": "'pc_type' (interactive-tier) is at/above the arbiter block tier 'interactive'", "rule": "block_tier"}
anything|write|||write => {"allow": false, "reason": "'anything' (write-tier) is at/above the arbiter block tier 'write'", "rule": "block_tier"}
x|write|||bogus => {"allow": true, "reason": "", "rule": "ok"}
"#;
        for line in verdicts.trim().lines() {
            let (args, expected) = line.split_once(" => ").unwrap();
            let [verb, tier, deny, allow, ceiling] = args.split('|').collect::<Vec<_>>()[..] else {
                panic!("{line}");
            };
            let said = decide(verb, tier, deny, allow, ceiling).dumps(false, true);
            assert_eq!(said, expected, "{args}");
        }
        for (verb, expected) in [
            (r#""verb": "rm""#, "rm"),
            (r#""verb": true"#, "True"),
            (r#""verb": false"#, "False"),
            (r#""verb": null"#, "None"),
            (r#""verb": 12"#, "12"),
            ("", ""),
        ] {
            let asked = Json::parse(&format!("{{{verb}}}")).unwrap();
            assert_eq!(spelled(asked.get("verb")), expected, "{verb}");
        }

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for made in ["devices/d", "drivers/old", "drivers/new"] {
            std::fs::create_dir_all(root.join(made)).unwrap();
        }
        std::os::unix::fs::symlink(root.join("drivers/old"), root.join("devices/d/driver"))
            .unwrap();
        std::fs::write(root.join("drivers/new/bind"), "").unwrap();
        bind_driver(root, "d", "new");
        for wrote in ["drivers/old/unbind", "drivers/new/bind"] {
            let device = std::fs::read_to_string(root.join(wrote)).unwrap();
            assert_eq!(device, "d", "{wrote}");
        }

        let path = root.join("full");
        let listener = UnixListener::bind(&path).unwrap();
        // SAFETY: a second listen() on a listening socket only changes its backlog.
        unsafe { libc::listen(listener.as_raw_fd(), 0) };
        let _waiting = connect(&path).unwrap();
        let full = connect(&path).unwrap_err().kind();
        assert_eq!(full, std::io::ErrorKind::WouldBlock, "full QMP backlog");

        let vllm = Server::http("127.0.0.1:0").unwrap();
        let vllm_port = vllm.server_addr().to_ip().unwrap().port();
        let lane = std::thread::spawn(move || {
            [0; 2].map(|_| {
                let request = vllm.recv().unwrap();
                let url = request.url().to_owned();
                request.respond(Response::from_string("")).unwrap();
                url
            })
        });
        let listener = UnixListener::bind(root.join("qmp")).unwrap();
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
        let (service, to) = start(root, vllm_port, loopback());
        let refused = |error: &str| format!(r#"{{"ok": false, "error": "{error}"}}"#);
        let published = || {
            ["run/gpu-state", "second"]
                .map(|name| std::fs::read_to_string(root.join(name)).unwrap())
        };
        assert_eq!(published(), ["AI_EXCLUSIVE\n"; 2]);
        assert_eq!(ask(to, "GET /gpu/state"), format!("200 {STATE}"));
        // In order, each with the GPU state it leaves.
        let requests = r#"
POST / {bad => AI_EXCLUSIVE 400 {"ok": false, "error": "Malformed JSON payload"}
POST /gpu/claim [1] => AI_EXCLUSIVE 400 {"ok": false, "error": "Request body must be a JSON object"}
PUT / {} => AI_EXCLUSIVE 501 {"ok": false, "error": "Unsupported method"}
POST / {"verb": "x", "tier": null} => AI_EXCLUSIVE 200 {"allow": true, "reason": "", "rule": "ok"}
GET /status => AI_EXCLUSIVE 200 {"object": "mios.policy.arbiter", "ok": true, "host": "127.0.0.1", "port": 1, "gpu_state": "AI_EXCLUSIVE"}
POST /gpu/claim {} => VM_ATTACHED 200 {"ok": true, "state": "VM_ATTACHED", "previous_state": "AI_EXCLUSIVE", "held_by": "gaming", "vllm_sleeping": true, "container_paused": false}
POST /gpu/claim {} => VM_ATTACHED 200 {"ok": true, "state": "VM_ATTACHED", "message": "Already claimed for gaming", "held_by": "gaming"}
POST /gpu/release {} => AI_EXCLUSIVE 200 {"ok": true, "state": "AI_EXCLUSIVE", "previous_state": "VM_ATTACHED", "held_by": "ai", "vllm_sleeping": false, "container_paused": false}
"#;
        for line in requests.trim().lines() {
            let (request, expected) = line.split_once(" => ").unwrap();
            let (state, answer) = expected.split_once(' ').unwrap();
            assert_eq!(ask(to, request), answer, "{request}");
            let files = [(); 2].map(|_| format!("{state}\n"));
            assert_eq!(published(), files, "{request}");
        }
        let marked = ask(to, "POST / \u{feff}{\"verb\": \"x\"}");
        assert_eq!(marked, format!("200 {ALLOWED}"), "byte order mark");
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

        let reply = |status: &str, body: &str| {
            let length = body.len();
            format!("HTTP/1.0 {status}\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n{body}")
        };
        for (label, request, expected) in [
            (
                "the first of two lengths counts",
                "POST // HTTP/1.1\r\nCONTENT-LENGTH: 2\r\nContent-Length: 9\r\n\r\n{}",
                reply("200 OK", ALLOWED),
            ),
            (
                "bare newlines and a doubled slash",
                "GET //gpu/state HTTP/1.0\n\n",
                reply("200 OK", STATE),
            ),
            ("nothing asked", "\r\n", String::new()),
            (
                "unknown HTTP version",
                "GET / HTTP/2.0\r\n\r\n",
                reply("400 Bad Request", &refused("Malformed HTTP request")),
            ),
            (
                "endless head",
                &"x".repeat(HEAD_LIMIT as usize),
                reply(
                    "431 Request Header Fields Too Large",
                    &refused("Request head too large"),
                ),
            ),
        ] {
            let mut stream = TcpStream::connect(to).unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            assert_eq!(received(&mut stream), expected, "{label}");
        }

        let gpu = service.gpu();
        gpu.publish(&mut gpu.held(), DRAINING_SLEEP);
        for (verb, from) in [("claim", AI_EXCLUSIVE), ("release", VM_ATTACHED)] {
            let error = refused(&format!(
                "Cannot {verb} gaming from state 'DRAINING_SLEEP'. Must be in '{from}'."
            ));
            let got = ask(to, &format!("POST /gpu/{verb} {{}}"));
            assert_eq!(got, format!("409 {error}"));
        }
        assert_eq!(gpu.held().state, DRAINING_SLEEP);

        let _idle: Vec<_> = (0..20).map(|_| TcpStream::connect(to).unwrap()).collect();
        let mut burst: Vec<_> = (0..40).map(|_| TcpStream::connect(to).unwrap()).collect();
        for stream in &mut burst {
            stream
                .write_all(b"POST / HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}")
                .unwrap();
        }
        for stream in &mut burst {
            assert_eq!(received(stream), reply("200 OK", ALLOWED), "burst");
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
        start(dir.path(), 1, listener);
        std::thread::sleep(ACCEPT_PAUSE * 4);
        assert!(std::fs::File::open("/dev/null").is_err());
        drop(idle);
        std::thread::sleep(ACCEPT_PAUSE * 4);
        assert!(ask(to, "GET /status").starts_with("200 "));
    }
}
