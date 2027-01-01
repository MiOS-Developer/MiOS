// AI-hint: Developer proof of a bounded channel that hands an app container connected Waypipe transport sockets, never a compositor socket or path.
// AI-doc: usr/share/doc/mios/guides/agent-apps.md
//! The host side is a private Waypipe client transport. This is no Wayland proxy and no launcher: real Waypipe
//! packages need their own admission.
use super::{broker, err, image_ok, sha256, storage, uid, usage, Fail, Temp, OWNER};
use mios_runtime::support;
use std::{
    fs, io,
    io::{Read, Write},
    mem::{size_of, zeroed},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, MetadataExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

const MAX_CHANNELS: usize = 8;
const OPEN: &[u8] = b"OPEN";
const OK: &[u8] = b"OK";
const DENY: &[u8] = b"DENY";
const CREDENTIALS: usize = size_of::<libc::ucred>();

fn checked(rc: libc::c_int) -> io::Result<libc::c_int> {
    match rc {
        -1 => Err(io::Error::last_os_error()),
        rc => Ok(rc),
    }
}

/// A connected pair of `kind`, each end with a time limit on every read and write.
fn pair(kind: libc::c_int, limit: Duration) -> io::Result<[UnixStream; 2]> {
    let mut fds = [0; 2];
    // SAFETY: `fds` holds the two descriptors the call writes.
    checked(unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            kind | libc::SOCK_CLOEXEC,
            0,
            fds.as_mut_ptr(),
        )
    })?;
    // SAFETY: both descriptors are new and nothing else owns them.
    let ends = fds.map(|fd| UnixStream::from(unsafe { OwnedFd::from_raw_fd(fd) }));
    for end in &ends {
        end.set_read_timeout(Some(limit))?;
        end.set_write_timeout(Some(limit))?;
    }
    Ok(ends)
}

/// Reads one socket option whose C type is `T`.
fn option<T: Copy>(fd: RawFd, name: libc::c_int) -> io::Result<T> {
    // SAFETY: every option read here is a plain C integer or struct, for which zeros are valid.
    let mut value: T = unsafe { zeroed() };
    let mut size = size_of::<T>() as libc::socklen_t;
    // SAFETY: `value` is writable for `size` bytes.
    checked(unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            name,
            (&raw mut value).cast(),
            &mut size,
        )
    })?;
    Ok(value)
}

/// One message. Descriptors that came with it are owned here, so a refused one closes by itself.
struct Message {
    data: Vec<u8>,
    rights: Vec<OwnedFd>,
    senders: Vec<libc::ucred>,
    truncated: bool,
}

/// Receives up to `limit` bytes and `space` bytes of ancillary data.
fn receive(socket: &UnixStream, limit: usize, space: usize) -> io::Result<Message> {
    let mut data = vec![0u8; limit];
    // u64 keeps the control buffer aligned for its headers.
    let mut control = vec![0u64; space.div_ceil(8)];
    let mut iov = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: limit,
    };
    // SAFETY: an all-zero msghdr is valid, and its private padding fields can be set in no other way.
    let mut message: libc::msghdr = unsafe { zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = space as _;
    // SAFETY: the message points at buffers that outlive the call.
    let size = unsafe { libc::recvmsg(socket.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC) };
    if size < 0 {
        return Err(io::Error::last_os_error());
    }
    data.truncate(size as usize);
    let mut got = Message {
        data,
        rights: Vec::new(),
        senders: Vec::new(),
        truncated: message.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) != 0,
    };
    // SAFETY: the kernel filled the control buffer; the CMSG macros walk only the length it reported, and each
    // descriptor in it is new to this process.
    unsafe {
        let mut head = libc::CMSG_FIRSTHDR(&message);
        while !head.is_null() {
            let size = (*head).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
            let body = libc::CMSG_DATA(head);
            match ((*head).cmsg_level, (*head).cmsg_type) {
                (libc::SOL_SOCKET, libc::SCM_RIGHTS) => {
                    for index in 0..size / size_of::<RawFd>() {
                        let fd = body.cast::<RawFd>().add(index).read_unaligned();
                        got.rights.push(OwnedFd::from_raw_fd(fd));
                    }
                }
                (libc::SOL_SOCKET, libc::SCM_CREDENTIALS) if size == CREDENTIALS => {
                    got.senders
                        .push(body.cast::<libc::ucred>().read_unaligned());
                }
                _ => got.truncated = true,
            }
            head = libc::CMSG_NXTHDR(&message, head);
        }
    }
    Ok(got)
}

/// Sends `data` as one message, with `fd` attached.
fn send_right(socket: &UnixStream, data: &[u8], fd: RawFd) -> io::Result<()> {
    let mut control = [0u64; 4];
    let mut iov = libc::iovec {
        iov_base: data.as_ptr().cast_mut().cast(),
        iov_len: data.len(),
    };
    // SAFETY: as in `receive`; the buffer holds one header with one descriptor.
    unsafe {
        let mut message: libc::msghdr = zeroed();
        message.msg_iov = &mut iov;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = libc::CMSG_SPACE(size_of::<RawFd>() as u32) as _;
        let head = libc::CMSG_FIRSTHDR(&message);
        (*head).cmsg_level = libc::SOL_SOCKET;
        (*head).cmsg_type = libc::SCM_RIGHTS;
        (*head).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32) as _;
        libc::CMSG_DATA(head).cast::<RawFd>().write_unaligned(fd);
        if libc::sendmsg(socket.as_raw_fd(), &message, libc::MSG_NOSIGNAL) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Connects without waiting: a listener whose queue is full counts as refused.
fn connect(path: &Path) -> io::Result<UnixStream> {
    // SAFETY: an all-zero address is valid.
    let mut address: libc::sockaddr_un = unsafe { zeroed() };
    address.sun_family = libc::AF_UNIX as _;
    let bytes = path.as_os_str().as_bytes();
    if bytes.len() >= address.sun_path.len() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = *from as libc::c_char;
    }
    let kind = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
    // SAFETY: socket returns a new descriptor, owned here at once, and `address` is valid for its whole size.
    let stream = unsafe {
        let socket = OwnedFd::from_raw_fd(checked(libc::socket(libc::AF_UNIX, kind, 0))?);
        checked(libc::connect(
            socket.as_raw_fd(),
            (&raw const address).cast(),
            size_of::<libc::sockaddr_un>() as libc::socklen_t,
        ))?;
        UnixStream::from(socket)
    };
    // The peer gets this very descriptor and expects a blocking one.
    stream.set_nonblocking(false)?;
    Ok(stream)
}

/// Whose requests are served, and who must be listening at the endpoint.
struct Peers {
    sender_uid: u32,
    listener_pid: i32,
    listener_uid: u32,
}

/// One preconnected seqpacket control channel to one fixed endpoint, with a quota of connections.
struct TransportBroker<'a> {
    control: &'a UnixStream,
    endpoint: PathBuf,
    peers: Peers,
    quota: usize,
    opened: usize,
    identity: (u64, u64),
}

impl<'a> TransportBroker<'a> {
    fn new(
        control: &'a UnixStream,
        endpoint: &Path,
        peers: Peers,
        quota: usize,
    ) -> Result<Self, String> {
        let fd = control.as_raw_fd();
        if option::<libc::c_int>(fd, libc::SO_TYPE).map_err(err)? != libc::SOCK_SEQPACKET {
            return Err("control must be seqpacket".into());
        }
        if !(1..=MAX_CHANNELS).contains(&quota) {
            return Err("invalid channel quota".into());
        }
        let parent = endpoint.parent().ok_or("transport parent absent")?;
        storage::private_dir(parent, peers.listener_uid, 0o077)?;
        let on: libc::c_int = 1;
        // SAFETY: `on` is readable for its whole size.
        checked(unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                (&raw const on).cast(),
                size_of::<libc::c_int>() as libc::socklen_t,
            )
        })
        .map_err(err)?;
        Ok(Self {
            identity: identity(endpoint, peers.listener_uid).map_err(err)?,
            control,
            endpoint: endpoint.into(),
            peers,
            quota,
            opened: 0,
        })
    }

    fn open(&self) -> io::Result<UnixStream> {
        let same = || {
            identity(&self.endpoint, self.peers.listener_uid).is_ok_and(|now| now == self.identity)
        };
        if !same() {
            return Err(io::Error::other("transport identity changed"));
        }
        let stream = connect(&self.endpoint)?;
        let peer: libc::ucred = option(stream.as_raw_fd(), libc::SO_PEERCRED)?;
        if (peer.pid, peer.uid) != (self.peers.listener_pid, self.peers.listener_uid) || !same() {
            return Err(io::Error::other("transport peer/identity changed"));
        }
        Ok(stream)
    }

    /// Answers one request; false once the other side is gone. A request never names a path or brings a descriptor.
    fn serve_one(&mut self) -> io::Result<bool> {
        // SAFETY: CMSG_SPACE only computes a size.
        let space = unsafe { libc::CMSG_SPACE(CREDENTIALS as u32) } as usize;
        let request = receive(self.control, OPEN.len(), space)?;
        if request.data.is_empty() {
            return Ok(false);
        }
        let mut answered = false;
        if !request.truncated
            && request.data == OPEN
            && request.rights.is_empty()
            && matches!(&request.senders[..], [one] if one.uid == self.peers.sender_uid)
            && self.opened < self.quota
        {
            self.opened += 1;
            answered = self
                .open()
                .and_then(|stream| send_right(self.control, OK, stream.as_raw_fd()))
                .is_ok();
        }
        if !answered {
            self.control.write_all(DENY)?;
        }
        Ok(true)
    }
}

fn identity(endpoint: &Path, owner: u32) -> io::Result<(u64, u64)> {
    let st = fs::symlink_metadata(endpoint)?;
    if !st.file_type().is_socket() || st.uid() != owner {
        return Err(io::Error::other(
            "not the expected private transport socket",
        ));
    }
    Ok((st.dev(), st.ino()))
}

/// Accepts one connection and answers its ping.
fn answer_ping(listener: &UnixListener, limit: Duration) -> Result<(), String> {
    let mut ready = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd is passed.
    if unsafe { libc::poll(&mut ready, 1, limit.as_millis() as libc::c_int) } != 1 {
        return Err("no connection at the synthetic endpoint".into());
    }
    let (mut stream, _) = listener.accept().map_err(err)?;
    stream.set_read_timeout(Some(limit)).map_err(err)?;
    let mut data = [0; 4];
    stream.read_exact(&mut data).map_err(err)?;
    if &data != b"ping" {
        return Err("synthetic endpoint payload mismatch".into());
    }
    stream.write_all(b"pong").map_err(err)
}

/// Runs `program` with one end of a control channel as descriptor 3, serves it one connection to a private endpoint
/// in `runtime`, and returns what it printed.
fn prove(program: Command, runtime: &Path, sender_uid: u32) -> Result<String, String> {
    let limit = Duration::from_secs(5);
    let temp = Temp::new(runtime, "transport-proof-")?;
    let endpoint = temp.0.join("synthetic-waypipe-transport");
    let listener = UnixListener::bind(&endpoint).map_err(err)?;
    let [child, host] = pair(libc::SOCK_SEQPACKET, limit).map_err(err)?;
    let peers = Peers {
        sender_uid,
        listener_pid: std::process::id() as i32,
        listener_uid: uid(),
    };
    let mut broker = TransportBroker::new(&host, &endpoint, peers, 1)?;
    let mut program = program;
    program.stdin(Stdio::null());
    broker::pass_as_three(&mut program, child.as_raw_fd());
    let started = std::thread::spawn(move || {
        let done = support::run_command(program, None, Some(limit + Duration::from_secs(8)));
        drop(child);
        done
    });
    let served = match broker.serve_one() {
        Ok(true) if broker.opened == 1 => answer_ping(&listener, limit),
        Ok(_) => Err("no admitted control request".into()),
        Err(error) => Err(err(error)),
    };
    let done = started.join().map_err(|_| "fixture thread failed")?;
    let done = done.map_err(err)?;
    let output = [done.stdout, done.stderr].concat();
    let output = String::from_utf8_lossy(&output).into_owned();
    let ended = match (done.timed_out, done.code) {
        (true, _) => Err("fixture timed out".into()),
        (_, 0) => Ok(()),
        (_, code) => Err(code.to_string()),
    };
    match served.and(ended) {
        Ok(()) => Ok(output),
        Err(why) => Err(format!("{output}transport proof failed: {why}")),
    }
}

#[derive(clap::Args, Debug)]
pub struct CanaryArgs {
    #[arg(long)]
    storage_config: PathBuf,
    #[arg(long)]
    image_id: String,
    /// The static build of tests/agent-apps-waypipe-fd-canary.c.
    #[arg(long)]
    fixture: PathBuf,
    #[arg(long)]
    fixture_sha256: String,
}

/// Proves that a descriptor crosses the real rootless container boundary, with a synthetic fixture and no network.
pub(super) fn canary(args: &CanaryArgs) -> Result<(), Fail> {
    if uid() != OWNER || !image_ok(&args.image_id) {
        return Err(usage("exact rootless operator/image required"));
    }
    let fixture = &args.fixture;
    let st = fs::symlink_metadata(fixture).map_err(err)?;
    if !st.is_file()
        || fixture.canonicalize().map_err(err)? != *fixture
        || st.uid() != OWNER
        || st.mode() & 0o022 != 0
        || st.len() >= 1 << 20
        || sha256(&fs::read(fixture).map_err(err)?) != args.fixture_sha256
    {
        return Err(usage("fixture identity mismatch"));
    }
    broker::dock_metadata(&args.storage_config, &args.image_id)?;
    let runtime = broker::session()?;
    let podman = || broker::podman_private(&runtime, &args.storage_config);
    let mut lookup = podman();
    lookup.args(["unshare", "cat", "/proc/self/uid_map"]);
    let map = support::run_command(lookup, None, Some(Duration::from_secs(5))).map_err(err)?;
    let map = String::from_utf8_lossy(&map.stdout).into_owned();
    if map.split_whitespace().collect::<Vec<_>>() != ["0", "1000", "1", "1", "100000", "65536"] {
        return Err(usage("unexpected actual rootless UID map"));
    }
    let (sender, pid) = (100_000 + 999, std::process::id());
    let name = format!("mios-agent-apps-transport-proof-{pid}");
    let label = "io.mios.agent-apps.transport-proof";
    let mut command = podman();
    command
        .args([
            "run",
            "--rm",
            "--pull=never",
            "--network=none",
            "--read-only",
            "--userns=host",
        ])
        .args([
            "--user=1000:1000",
            "--cap-drop=all",
            "--security-opt=no-new-privileges",
        ])
        .args(["--memory=128m", "--preserve-fds=1", "--name", &name])
        .args(["--label", &format!("{label}={pid}"), "--volume"])
        .arg(format!("{}:/fd-canary:ro,Z", fixture.display()))
        .args([&args.image_id, "/fd-canary"]);
    let proof = prove(command, &runtime, sender);
    if proof.is_err() {
        // Stops only this exact labelled container, should it still live.
        let format = format!("{{{{index .Config.Labels \"{label}\"}}}}");
        let held = podman()
            .args(["inspect", "--format", &format, &name])
            .output();
        if held.is_ok_and(|x| String::from_utf8_lossy(&x.stdout).trim() == pid.to_string()) {
            let _ = podman().args(["stop", "--time", "2", &name]).status();
        }
    }
    print!("{}", proof?);
    println!("actual subordinate UID {sender}, exact private synthetic descriptor, no network or host display");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::Shutdown, thread};

    const LIMIT: Duration = Duration::from_secs(2);

    /// The app's half: asks for one connection and takes exactly one descriptor for it.
    fn request(control: &mut UnixStream) -> io::Result<UnixStream> {
        control.write_all(OPEN)?;
        // SAFETY: CMSG_SPACE only computes a size.
        let space = unsafe { libc::CMSG_SPACE(size_of::<RawFd>() as u32) } as usize;
        let mut reply = receive(control, OK.len(), space)?;
        match (reply.data == OK && !reply.truncated, reply.rights.pop()) {
            (true, Some(fd)) if reply.rights.is_empty() && reply.senders.is_empty() => {
                let kind: libc::c_int = option(fd.as_raw_fd(), libc::SO_TYPE)?;
                assert_eq!(kind, libc::SOCK_STREAM);
                Ok(fd.into())
            }
            _ => Err(io::ErrorKind::PermissionDenied.into()),
        }
    }

    /// Copies bytes both ways until each side ends; a message that brings a descriptor ends both.
    fn relay(left: &UnixStream, right: &UnixStream) -> io::Result<()> {
        let one = |from: &UnixStream, mut to: &UnixStream| -> io::Result<()> {
            loop {
                let got = receive(from, 65536, 128)?;
                if got.truncated || !got.rights.is_empty() || !got.senders.is_empty() {
                    let _ = (from.shutdown(Shutdown::Both), to.shutdown(Shutdown::Both));
                    return Err(io::Error::other("ancillary data on a byte transport"));
                }
                if got.data.is_empty() {
                    return to.shutdown(Shutdown::Write);
                }
                to.write_all(&got.data)?;
            }
        };
        thread::scope(|scope| {
            let back = scope.spawn(|| one(right, left));
            let there = one(left, right);
            there.and(back.join().unwrap())
        })
    }

    struct Bench {
        _temp: tempfile::TempDir,
        path: PathBuf,
        listener: UnixListener,
        host: UnixStream,
        app: UnixStream,
    }
    impl Bench {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            fs::set_permissions(
                temp.path(),
                std::os::unix::fs::PermissionsExt::from_mode(0o700),
            )
            .unwrap();
            let path = temp.path().canonicalize().unwrap().join("transport");
            let [host, app] = pair(libc::SOCK_SEQPACKET, LIMIT).unwrap();
            Self {
                listener: UnixListener::bind(&path).unwrap(),
                _temp: temp,
                path,
                host,
                app,
            }
        }
        fn broker(&self, sender_uid: u32, listener_pid: i32) -> TransportBroker<'_> {
            let peers = Peers {
                sender_uid,
                listener_pid,
                listener_uid: uid(),
            };
            TransportBroker::new(&self.host, &self.path, peers, 2).unwrap()
        }
        fn ask(&self, broker: &mut TransportBroker) -> io::Result<UnixStream> {
            let mut app = self.app.try_clone().unwrap();
            thread::scope(|scope| {
                let asked = scope.spawn(move || request(&mut app));
                assert!(broker.serve_one().unwrap());
                asked.join().unwrap()
            })
        }
    }

    #[test]
    fn only_the_known_app_gets_a_connection_and_only_to_the_known_listener() {
        let (me, pid) = (uid(), std::process::id() as i32);
        let bench = Bench::new();
        let mut broker = bench.broker(me, pid);
        for word in [&b"first"[..], b"second"] {
            let mut stream = bench.ask(&mut broker).unwrap();
            // SAFETY: F_GETFL only reads flags of an open descriptor.
            let flags = unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_GETFL) };
            assert_eq!(
                flags & libc::O_NONBLOCK,
                0,
                "the app expects a blocking socket"
            );
            stream.write_all(word).unwrap();
            drop(stream);
            let mut got = Vec::new();
            bench
                .listener
                .accept()
                .unwrap()
                .0
                .read_to_end(&mut got)
                .unwrap();
            assert_eq!(got, word);
        }
        assert!(bench.ask(&mut broker).is_err(), "over the quota");

        for (name, sender, listener) in [("sender", me + 1, pid), ("listener", me, pid + 1)] {
            let bench = Bench::new();
            assert!(
                bench.ask(&mut bench.broker(sender, listener)).is_err(),
                "{name}"
            );
        }

        // Nothing a request says or brings is used.
        let bench = Bench::new();
        let mut broker = bench.broker(me, pid);
        let (unwanted, _other) = UnixStream::pair().unwrap();
        for bad in [Some(&b"/run/user/1000/wayland-1"[..]), Some(b"OPE"), None] {
            let mut app = &bench.app;
            match bad {
                Some(words) => app.write_all(words).unwrap(),
                None => send_right(&bench.app, OPEN, unwanted.as_raw_fd()).unwrap(),
            }
            assert!(broker.serve_one().unwrap());
            let mut reply = [0; 16];
            let size = app.read(&mut reply).unwrap();
            assert_eq!((&reply[..size], broker.opened), (DENY, 0), "{bad:?}");
        }
        // Another socket at the same path.
        fs::remove_file(&bench.path).unwrap();
        let _other = UnixListener::bind(&bench.path).unwrap();
        assert!(bench.ask(&mut broker).is_err());

        let bench = Bench::new();
        let mut broker = bench.broker(me, pid);
        bench.app.shutdown(Shutdown::Both).unwrap();
        assert!(!broker.serve_one().unwrap(), "the app is gone");
        let peers = || Peers {
            sender_uid: me,
            listener_pid: pid,
            listener_uid: me,
        };
        let new = |control, path: &Path, quota| {
            TransportBroker::new(control, path, peers(), quota).is_err()
        };
        assert!(new(&unwanted, &bench.path, 1), "a stream socket as control");
        assert!(new(&bench.host, &bench.path, 0) && new(&bench.host, &bench.path, 9));
        assert!(
            new(&bench.host, Path::new("/etc/passwd"), 1),
            "an open directory"
        );
    }

    #[test]
    fn a_transport_carries_bytes_both_ways_and_no_descriptors() {
        let pairs = || {
            [
                pair(libc::SOCK_STREAM, LIMIT).unwrap(),
                pair(libc::SOCK_STREAM, LIMIT).unwrap(),
            ]
        };
        let [[mut a, left], [right, mut b]] = pairs();
        thread::scope(|scope| {
            let relayed = scope.spawn(|| relay(&left, &right));
            a.write_all(b"hello").unwrap();
            b.write_all(b"world").unwrap();
            let mut got = [0; 5];
            b.read_exact(&mut got).unwrap();
            assert_eq!(&got, b"hello");
            a.read_exact(&mut got).unwrap();
            assert_eq!(&got, b"world");
            a.shutdown(Shutdown::Write).unwrap();
            b.shutdown(Shutdown::Write).unwrap();
            relayed.join().unwrap().unwrap();
        });
        let [[a, left], [right, _b]] = pairs();
        send_right(&a, b"x", left.as_raw_fd()).unwrap();
        assert!(relay(&left, &right).is_err());
    }

    #[test]
    fn the_fixture_gets_its_connection_through_descriptor_three() {
        let source = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/agent-apps-waypipe-fd-canary.c"
        );
        let temp = tempfile::tempdir().unwrap();
        let runtime = temp.path().canonicalize().unwrap();
        let program = runtime.join("fd-canary");
        let built = Command::new("cc")
            .arg("-o")
            .arg(&program)
            .arg(source)
            .status();
        if !built.is_ok_and(|status| status.success()) {
            println!("skipped: no C compiler");
            return;
        }
        let proof = prove(Command::new(&program), &runtime, uid());
        assert_eq!(
            proof.unwrap(),
            "private synthetic SCM_RIGHTS transport passed\n"
        );
        for (name, sender, command) in [
            ("no admitted control request", uid(), Command::new("true")),
            ("12", uid() + 1, Command::new(&program)),
        ] {
            let why = prove(command, &runtime, sender).unwrap_err();
            assert!(why.contains("transport proof failed"), "{name}: {why}");
        }
    }
}
