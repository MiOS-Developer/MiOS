// AI-hint: The sockets agent-pipe listens on: the ones systemd hands over, or its own TCP address and unix socket.
// AI-related: usr/lib/systemd/system/mios-agent-pipe.socket, src/mios-rs/mios-agent-pipe/src/server/run.rs, src/mios-rs/mios-agent-pipe/src/server/run/wire.rs
use super::wire::Stream;
use crate::auth::Scope;
use std::{
    collections::BTreeSet,
    io,
    net::SocketAddr,
    os::{
        fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        unix::fs::{MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};
use tokio::net::{TcpListener, TcpSocket, UnixListener};

/// Connections the kernel holds until they are accepted, as the Python server asked for.
const BACKLOG: u32 = 2048;

/// Removes the unix socket this process made, unless another has put its own there since.
pub(super) struct OwnSocket(PathBuf, u64);

impl Drop for OwnSocket {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(&self.0).is_ok_and(|found| found.ino() == self.1) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

/// The listeners of a start without systemd: `host:port`, and the unix socket for programs of this machine.
pub(super) async fn listen(
    host: &str,
    port: u16,
    socket: &Path,
) -> Result<(Vec<Listener>, Option<OwnSocket>), String> {
    let failed = |what: String| move |e: io::Error| format!("cannot listen on {what}: {e}");
    let mut listeners = Vec::new();
    let addresses = tokio::net::lookup_host((host, port))
        .await
        .map_err(failed(format!("{host}:{port}")))?;
    // The hosts file may name an address twice, or one of a family this machine does not have.
    let addresses: BTreeSet<SocketAddr> = addresses.collect();
    let mut unavailable = None;
    for address in addresses {
        match bind(address) {
            Ok(listener) => listeners.push(Listener::Tcp(listener)),
            Err(why)
                if matches!(
                    why.raw_os_error(),
                    Some(libc::EADDRNOTAVAIL | libc::EAFNOSUPPORT)
                ) =>
            {
                unavailable = Some((address, why));
            }
            Err(why) => return Err(failed(address.to_string())(why)),
        }
    }
    if let (true, Some((address, why))) = (listeners.is_empty(), unavailable) {
        return Err(failed(address.to_string())(why));
    }
    if let Some(parent) = socket.parent().filter(|p| !p.as_os_str().is_empty()) {
        if let Err(why) = tokio::fs::create_dir_all(parent).await {
            crate::warning!(
                "could not initialize UNIX domain socket on {}: {why}",
                socket.display()
            );
            return Ok((listeners, None));
        }
    }
    let _ = tokio::fs::remove_file(socket).await;
    let unix = failed(socket.display().to_string());
    let bound = UnixListener::bind(socket).and_then(|listener| {
        // Its directory and the peer's uid decide who gets in, not the mode.
        std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o666))?;
        let made = std::fs::symlink_metadata(socket)?;
        Ok((listener, OwnSocket(socket.to_owned(), made.ino())))
    });
    let (listener, own) = bound.map_err(unix)?;
    listeners.push(Listener::Unix(listener));
    Ok((listeners, Some(own)))
}

fn bind(address: SocketAddr) -> io::Result<TcpListener> {
    let socket = if address.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        let socket = TcpSocket::new_v6()?;
        // "::" does not take IPv4 callers in as well.
        let on: libc::c_int = 1;
        // SAFETY: `on` outlives the call and its size is the one given.
        let done = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::IPPROTO_IPV6,
                libc::IPV6_V6ONLY,
                (&raw const on).cast(),
                size_of_val(&on) as libc::socklen_t,
            )
        };
        if done != 0 {
            return Err(io::Error::last_os_error());
        }
        socket
    };
    socket.set_reuseaddr(true)?;
    socket.bind(address)?;
    socket.listen(BACKLOG)
}

pub(super) enum Listener {
    Tcp(TcpListener),
    Unix(UnixListener),
}

impl Listener {
    pub(super) fn adopt(fd: OwnedFd) -> io::Result<Listener> {
        if is_unix(&fd) {
            let listener = std::os::unix::net::UnixListener::from(fd);
            listener.set_nonblocking(true)?;
            UnixListener::from_std(listener).map(Listener::Unix)
        } else {
            let listener = std::net::TcpListener::from(fd);
            listener.set_nonblocking(true)?;
            TcpListener::from_std(listener).map(Listener::Tcp)
        }
    }

    /// The next connection and what is known about its other end.
    pub(super) async fn accept(&self) -> io::Result<(Stream, Scope)> {
        let mut scope = Scope {
            scheme: "http".into(),
            ..Scope::default()
        };
        match self {
            Listener::Tcp(listener) => {
                let (stream, peer) = listener.accept().await?;
                let _ = stream.set_nodelay(true);
                scope.server = Some(stream.local_addr()?);
                scope.peer = Some(peer);
                scope.client = peer.ip().to_string();
                Ok((Stream::Tcp(stream), scope))
            }
            Listener::Unix(listener) => {
                let (stream, _) = listener.accept().await?;
                scope.is_unix_socket = true;
                scope.peercred = stream
                    .peer_cred()
                    .ok()
                    .map(|peer| (peer.pid().unwrap_or(0), peer.uid(), peer.gid()));
                Ok((Stream::Unix(stream), scope))
            }
        }
    }
}

// ---- systemd's sockets -----------------------------------------------------------------------

/// The first descriptor systemd passes.
const LISTEN_FDS_START: RawFd = 3;

#[derive(Debug, Default)]
pub(super) struct Inherited {
    pub(super) listeners: Vec<OwnedFd>,
    /// This machine's key for the shared login database (`OpenFile=`), which is no listener.
    pub(super) login_key: Option<OwnedFd>,
}

/// Takes over the listeners systemd opened, and removes its variables so that no child takes them for its own.
/// Without them there are none, and the server opens its own.
pub(super) fn systemd_sockets() -> Result<Inherited, String> {
    let taken = |name: &str| {
        let value = std::env::var(name).ok();
        std::env::remove_var(name);
        value
    };
    let (pid, fds, pidfd_id, names) = (
        taken("LISTEN_PID"),
        taken("LISTEN_FDS"),
        taken("LISTEN_PIDFDID"),
        taken("LISTEN_FDNAMES").unwrap_or_default(),
    );
    let count = listen_fds(pid.as_deref(), fds.as_deref(), pidfd_id.as_deref())
        .map_err(|why| format!("invalid systemd socket activation: {why}"))?;
    adopt(LISTEN_FDS_START, count, &names).map_err(|e| format!("invalid systemd listener: {e}"))
}

/// `sd_listen_fds`: how many descriptors are meant for this process, 0 when they are another's.
fn listen_fds(
    pid: Option<&str>,
    fds: Option<&str>,
    pidfd_id: Option<&str>,
) -> Result<RawFd, String> {
    let Some(pid) = pid else { return Ok(0) };
    let pid: u32 = pid.parse().map_err(|_| "bad LISTEN_PID")?;
    if pid == 0 {
        return Err("bad LISTEN_PID".into());
    }
    if pid != std::process::id() {
        return Ok(0);
    }
    if let Some(id) = pidfd_id {
        let id: u64 = id.parse().map_err(|_| "bad LISTEN_PIDFDID")?;
        if own_pidfd_id().is_some_and(|own| own != id) {
            return Ok(0);
        }
    }
    let Some(fds) = fds else { return Ok(0) };
    fds.parse()
        .ok()
        .filter(|count| *count > 0 && *count <= RawFd::MAX - LISTEN_FDS_START)
        .ok_or_else(|| "bad LISTEN_FDS".into())
}

/// What tells this process from an earlier one with the same number.
fn own_pidfd_id() -> Option<u64> {
    // SAFETY: the call takes no pointers and returns a new descriptor or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, std::process::id(), 0) };
    let fd = RawFd::try_from(fd).ok().filter(|fd| *fd >= 0)?;
    // SAFETY: the kernel just gave this process the descriptor and nothing else owns it.
    let file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    Some(file.metadata().ok()?.ino())
}

/// Checks the descriptors and replaces them with private ones. It never shuts a socket down: systemd keeps it for the
/// next start.
fn adopt(start: RawFd, count: RawFd, names: &str) -> io::Result<Inherited> {
    let names: Vec<&str> = names.split(':').collect();
    let mut found = Inherited::default();
    // All of them first: a copy takes the next free number, and would pass for a descriptor that is missing.
    for index in 0..count {
        // SAFETY: only reads the descriptor's flags.
        if unsafe { libc::fcntl(start + index, libc::F_GETFD) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    for index in 0..count {
        // SAFETY: borrowed only for this call, and open.
        let mine =
            unsafe { BorrowedFd::borrow_raw(start.saturating_add(index)) }.try_clone_to_owned()?;
        if names.get(index as usize) == Some(&"login-key") {
            found.login_key = Some(mine);
            continue;
        }
        check_listener(&mine)?;
        found.listeners.push(mine);
    }
    for index in 0..count {
        // SAFETY: systemd passed the descriptor to this process, which has not taken it over anywhere else.
        drop(unsafe { OwnedFd::from_raw_fd(start + index) });
    }
    Ok(found)
}

fn check_listener(fd: &OwnedFd) -> io::Result<()> {
    let bad = |why| Err(io::Error::new(io::ErrorKind::InvalidInput, why));
    if !matches!(
        socket_option(fd, libc::SO_DOMAIN)?,
        libc::AF_INET | libc::AF_INET6 | libc::AF_UNIX
    ) {
        return bad("unsupported socket family");
    }
    if socket_option(fd, libc::SO_TYPE)? != libc::SOCK_STREAM {
        return bad("listener is not a stream socket");
    }
    if socket_option(fd, libc::SO_ACCEPTCONN)? == 0 {
        return bad("socket is not listening");
    }
    Ok(())
}

pub(super) fn is_unix(fd: &OwnedFd) -> bool {
    socket_option(fd, libc::SO_DOMAIN).is_ok_and(|family| family == libc::AF_UNIX)
}

fn socket_option(fd: &OwnedFd, option: libc::c_int) -> io::Result<libc::c_int> {
    let mut value: libc::c_int = 0;
    let mut size = size_of_val(&value) as libc::socklen_t;
    // SAFETY: `value` and `size` outlive the call, and `size` is the room `value` has.
    let done = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            option,
            (&raw mut value).cast(),
            &raw mut size,
        )
    };
    if done == 0 {
        Ok(value)
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptors_count_only_for_this_process() {
        let (me, other) = (std::process::id(), std::process::id() + 1);
        let (me, other) = (&*me.to_string(), &*other.to_string());
        let own = own_pidfd_id().map(|id| id.to_string());
        for (pid, fds, id, want) in [
            (Some(me), Some("2"), None, Ok(2)),
            (Some(me), Some("2"), own.as_deref(), Ok(2)),
            (None, None, None, Ok(0)),
            (None, Some("1"), None, Ok(0)),
            (Some(other), Some("1"), None, Ok(0)),
            (Some(me), None, None, Ok(0)),
            (Some(me), Some("1"), Some("1"), Ok(0)),
            (Some("invalid"), Some("1"), None, Err("bad LISTEN_PID")),
            (Some("0"), Some("1"), None, Err("bad LISTEN_PID")),
            (Some(me), Some("1"), Some("x"), Err("bad LISTEN_PIDFDID")),
            (Some(me), Some("0"), None, Err("bad LISTEN_FDS")),
            (Some(me), Some("-1"), None, Err("bad LISTEN_FDS")),
            (Some(me), Some("invalid"), None, Err("bad LISTEN_FDS")),
            (Some(me), Some("2147483645"), None, Err("bad LISTEN_FDS")),
        ] {
            let got = listen_fds(pid, fds, id);
            assert_eq!(got, want.map_err(str::to_owned), "{pid:?} {fds:?} {id:?}");
        }
    }

    /// In a process of its own, because it changes the environment.
    #[test]
    fn the_variables_are_taken_also_when_they_are_refused() {
        if std::env::var_os("MIOS_TEST_LISTEN").is_none() {
            let name =
                "server::run::sockets::tests::the_variables_are_taken_also_when_they_are_refused";
            let done = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env("MIOS_TEST_LISTEN", "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&done.stdout);
            assert!(done.status.success() && said.contains("1 passed"), "{said}");
            return;
        }
        let me = std::process::id();
        for (row, pid, fds, id, refused) in [
            ("another process", me + 1, "1", "1", false),
            ("no such pid", 0, "1", "1", true),
            ("no count", me, "invalid", "", true),
            ("a bad pidfd id", me, "1", "x", true),
        ] {
            std::env::set_var("LISTEN_PID", pid.to_string());
            std::env::set_var("LISTEN_FDS", fds);
            std::env::set_var("LISTEN_FDNAMES", "a:b");
            match id {
                "" => std::env::remove_var("LISTEN_PIDFDID"),
                id => std::env::set_var("LISTEN_PIDFDID", id),
            }
            let taken = systemd_sockets();
            assert_eq!(taken.is_err(), refused, "{row}: {taken:?}");
            assert!(
                taken.map_or(true, |taken| taken.listeners.is_empty()),
                "{row}"
            );
            for name in [
                "LISTEN_PID",
                "LISTEN_FDS",
                "LISTEN_PIDFDID",
                "LISTEN_FDNAMES",
            ] {
                assert_eq!(std::env::var_os(name), None, "{row}: {name}");
            }
        }
    }

    /// Puts copies of these at consecutive high numbers, as systemd does from 3 on.
    fn passed(start: RawFd, given: &[&dyn AsRawFd]) {
        for (at, fd) in given.iter().enumerate() {
            // SAFETY: the target numbers are far above any descriptor the tests open.
            assert!(unsafe { libc::dup2(fd.as_raw_fd(), start + at as RawFd) } > 0);
        }
    }

    fn is_open(fd: RawFd) -> bool {
        // SAFETY: only reads the descriptor's flags.
        unsafe { libc::fcntl(fd, libc::F_GETFD) != -1 }
    }

    #[test]
    fn only_listening_stream_sockets_are_adopted() {
        let dir = tempfile::tempdir().unwrap();
        let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let unix = std::os::unix::net::UnixListener::bind(dir.path().join("s")).unwrap();
        let mut key = tempfile::tempfile().unwrap();
        io::Write::write_all(&mut key, b"the key").unwrap();
        io::Seek::rewind(&mut key).unwrap();

        passed(700, &[&tcp, &unix, &key]);
        let found = adopt(
            700,
            3,
            "mios-agent-pipe.socket:mios-agent-pipe.socket:login-key",
        )
        .unwrap();
        assert_eq!(found.listeners.len(), 2);
        let [first, second] = [0, 1].map(|at| found.listeners[at].try_clone().unwrap());
        assert!(!is_unix(&first) && is_unix(&second));
        let (first, second) = (
            std::net::TcpListener::from(first).local_addr().unwrap(),
            std::os::unix::net::UnixListener::from(second),
        );
        assert_eq!(first, tcp.local_addr().unwrap(), "the first passed");
        let path = second
            .local_addr()
            .unwrap()
            .as_pathname()
            .map(Path::to_owned);
        assert_eq!(path, Some(dir.path().join("s")), "the second passed");
        assert!((700..703).all(|fd| !is_open(fd)));
        for fd in &found.listeners {
            // SAFETY: only reads the descriptor's flags.
            assert_eq!(
                unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) },
                libc::FD_CLOEXEC
            );
        }
        let mut text = String::new();
        let mut taken = std::fs::File::from(found.login_key.unwrap());
        io::Read::read_to_string(&mut taken, &mut text).unwrap();
        assert_eq!(text, "the key");

        let datagram = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = std::net::TcpStream::connect(tcp.local_addr().unwrap()).unwrap();
        let missing = io::Error::from_raw_os_error(libc::EBADF).to_string();
        let file = io::Error::from_raw_os_error(libc::ENOTSOCK).to_string();
        // What is passed from 700 on, how many are announced, and why the start is refused.
        for (given, count, why) in [
            (&[&tcp as &dyn AsRawFd, &key][..], 2, &*file),
            (&[&tcp, &datagram], 2, "listener is not a stream socket"),
            (&[&tcp, &client], 2, "socket is not listening"),
            (&[&tcp], 3, &missing),
            (&[], 1, &missing),
        ] {
            passed(700, given);
            let refused = adopt(700, count, "a:b").err().map(|e| e.to_string());
            assert_eq!(
                refused.as_deref(),
                Some(why),
                "{} given, {count} announced",
                given.len()
            );
            let left = (700..703).filter(|fd| is_open(*fd)).count();
            assert_eq!(
                left,
                given.len(),
                "{why}: systemd's descriptors are left alone"
            );
            for fd in 700..700 + given.len() as RawFd {
                // SAFETY: `passed` opened it, and nothing else uses its number.
                unsafe { libc::close(fd) };
            }
        }
    }
}
