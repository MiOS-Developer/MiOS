// AI-hint: Dedicated system-identity input broker. It validates physical gamepads and passes opened event descriptors
//          only to the active mios-inputd user service; the session router never needs direct device-node access.
// AI-related: tools/native/mios-inputd/src/linux.rs, usr/lib/systemd/system/mios-inputd-broker.service,
//             usr/lib/systemd/user/mios-inputd.service, usr/lib/udev/rules.d/70-mios-input.rules
//! Broker only approved physical event descriptors into the per-user controller service.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

const SOCKET_ENV: &str = "MIOS_INPUTD_BROKER_SOCKET";
const DEFAULT_SOCKET: &str = "/run/mios-inputd-broker/broker.sock";
const MAX_REQUEST: usize = 4096;

#[derive(serde::Deserialize)]
struct Request {
    path: String,
    owner: String,
    write: bool,
}

pub fn client_enabled() -> bool {
    std::env::var_os(SOCKET_ENV).is_some()
}

pub fn open_event(path: &Path, owner: &Path, write: bool) -> io::Result<File> {
    let socket = std::env::var_os(SOCKET_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET));
    let mut stream = UnixStream::connect(socket)?;
    let request = serde_json::json!({
        "path": path.to_string_lossy(),
        "owner": owner.to_string_lossy(),
        "write": write,
    });
    stream.write_all(request.to_string().as_bytes())?;
    stream.write_all(b"\n")?;
    let mut response = Vec::with_capacity(64);
    loop {
        let mut byte = [0u8; 1];
        stream.read_exact(&mut byte)?;
        if byte[0] == b'\n' {
            break;
        }
        if response.len() >= 512 {
            return Err(io::Error::other("input broker reply is too long"));
        }
        response.push(byte[0]);
    }
    if response != b"OK" {
        return Err(io::Error::other(
            String::from_utf8_lossy(&response).into_owned(),
        ));
    }
    receive_fd(&stream)
}

pub fn serve() -> Result<(), String> {
    let path = std::env::var_os(SOCKET_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET));
    let parent = path
        .parent()
        .ok_or("broker socket needs a parent directory")?;
    fs::create_dir_all(parent).map_err(|e| format!("create broker runtime directory: {e}"))?;
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_socket() => {
            fs::remove_file(&path).map_err(|e| format!("remove stale broker socket: {e}"))?;
        }
        Ok(_) => {
            return Err(format!(
                "refusing non-socket broker path {}",
                path.display()
            ))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("inspect broker socket path: {e}")),
    }
    let listener =
        UnixListener::bind(&path).map_err(|e| format!("bind input broker socket: {e}"))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666))
        .map_err(|e| format!("set broker socket mode: {e}"))?;
    for accepted in listener.incoming() {
        match accepted {
            Ok(stream) => {
                thread::spawn(move || {
                    if let Err(error) = handle(stream) {
                        eprintln!("mios-inputd-broker: {error}");
                    }
                });
            }
            Err(error) => eprintln!("mios-inputd-broker: accept: {error}"),
        }
    }
    Ok(())
}

fn handle(mut stream: UnixStream) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    if !approved_peer(stream.as_raw_fd())? {
        stream.write_all(b"ERR unapproved input service peer\n")?;
        return Ok(());
    }
    let Some(request) = read_request(&mut stream)? else {
        stream.write_all(b"ERR invalid request\n")?;
        return Ok(());
    };
    let result = open_approved(&request);
    let file = match result {
        Ok(file) => file,
        Err(error) => {
            let message = error.to_string().replace(['\n', '\r'], " ");
            stream.write_all(format!("ERR {message}\n").as_bytes())?;
            return Ok(());
        }
    };
    stream.write_all(b"OK\n")?;
    send_fd(&stream, file.as_raw_fd())
}

fn read_request(stream: &mut UnixStream) -> io::Result<Option<Request>> {
    let mut bytes = Vec::with_capacity(256);
    while bytes.len() < MAX_REQUEST {
        let mut chunk = [0u8; 256];
        let count = stream.read(&mut chunk)?;
        if count == 0 {
            return Ok(None);
        }
        if let Some(end) = chunk[..count].iter().position(|byte| *byte == b'\n') {
            bytes.extend_from_slice(&chunk[..end]);
            return Ok(serde_json::from_slice(&bytes).ok());
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    Ok(None)
}

fn approved_peer(fd: RawFd) -> io::Result<bool> {
    let mut credential = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the credential buffer and length are valid for SO_PEERCRED.
    let status = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut credential as *mut _ as *mut libc::c_void,
            &mut length,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    if credential.pid <= 1 || credential.uid < 1000 {
        return Ok(false);
    }
    let pid = credential.pid;
    let cgroup = fs::read_to_string(format!("/proc/{pid}/cgroup"))?;
    let user_slice = format!(
        "/user-{}.slice/user@{}.service/",
        credential.uid, credential.uid
    );
    let input_service = cgroup.lines().any(|line| {
        line.split_once("::").is_some_and(|(_, path)| {
            path.contains(&user_slice) && path.ends_with("/mios-inputd.service")
        })
    });
    if !input_service {
        return Ok(false);
    }
    Ok(active_seat0_uid()? == credential.uid)
}

fn logind_field<'a>(contents: &'a str, key: &str) -> Option<&'a str> {
    contents.lines().find_map(|line| {
        line.split_once('=')
            .filter(|(name, _)| *name == key)
            .map(|(_, value)| value.trim())
    })
}

fn active_seat0_uid() -> io::Result<u32> {
    let seats = fs::read_to_string("/run/systemd/seats/seat0")?;
    let active = logind_field(&seats, "ACTIVE")
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 64
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        })
        .ok_or_else(|| io::Error::other("seat0 has no valid active logind session"))?;
    let session = fs::read_to_string(Path::new("/run/systemd/sessions").join(active))?;
    if logind_field(&session, "SEAT") != Some("seat0")
        || !matches!(logind_field(&session, "CLASS"), Some("user" | "user-early"))
    {
        return Err(io::Error::other(
            "seat0 active logind session is not a user session",
        ));
    }
    logind_field(&session, "UID")
        .and_then(|uid| uid.parse::<u32>().ok())
        .ok_or_else(|| io::Error::other("seat0 active logind session has no valid UID"))
}

fn event_path(path: &str) -> io::Result<(PathBuf, String)> {
    let path = Path::new(path);
    let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
        return Err(io::Error::other("input event path has no event node"));
    };
    if path.parent() != Some(Path::new("/dev/input"))
        || !name
            .strip_prefix("event")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Err(io::Error::other("broker only opens /dev/input/event nodes"));
    }
    Ok((path.to_owned(), name.to_owned()))
}

fn input_parent(event: &str) -> io::Result<PathBuf> {
    let node = fs::canonicalize(Path::new("/sys/class/input").join(event))?;
    node.parent()
        .and_then(Path::parent)
        .map(Path::to_owned)
        .ok_or_else(|| io::Error::other("input node has no controller parent"))
}

fn open_approved(request: &Request) -> io::Result<File> {
    let (path, event) = event_path(&request.path)?;
    let (owner_path, owner_event) = event_path(&request.owner)?;
    let _validated_pad = crate::linux::Device::open(&owner_path, false)?;
    if input_parent(&event)? != input_parent(&owner_event)? {
        return Err(io::Error::other(
            "requested node is not a sibling of the approved controller",
        ));
    }
    let flags = libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW;
    if request.write {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(flags)
            .open(&path)
        {
            Ok(file) => return Ok(file),
            Err(error)
                if !matches!(
                    error.raw_os_error(),
                    Some(libc::EACCES | libc::EPERM | libc::EROFS)
                ) =>
            {
                return Err(error);
            }
            Err(_) => {}
        }
    }
    OpenOptions::new().read(true).custom_flags(flags).open(path)
}

fn send_fd(stream: &UnixStream, fd: RawFd) -> io::Result<()> {
    let mut marker = [1u8];
    let mut vector = libc::iovec {
        iov_base: marker.as_mut_ptr().cast(),
        iov_len: marker.len(),
    };
    let mut control =
        vec![0u8; unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as _) as usize }];
    // SAFETY: all pointers refer to live initialized buffers for the duration of sendmsg.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut vector;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = control.len() as _;
    // SAFETY: the control buffer is sized by CMSG_SPACE and has one valid descriptor payload.
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        if header.is_null() {
            return Err(io::Error::other("cannot prepare input descriptor transfer"));
        }
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as _) as _;
        std::ptr::write(libc::CMSG_DATA(header).cast::<RawFd>(), fd);
        message.msg_controllen = (*header).cmsg_len as _;
        if libc::sendmsg(stream.as_raw_fd(), &message, libc::MSG_NOSIGNAL) != 1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn receive_fd(stream: &UnixStream) -> io::Result<File> {
    let mut marker = [0u8];
    let mut vector = libc::iovec {
        iov_base: marker.as_mut_ptr().cast(),
        iov_len: marker.len(),
    };
    let mut control =
        vec![0u8; unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as _) as usize }];
    // SAFETY: an all-zero msghdr is a valid base for assigning each used field below.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut vector;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = control.len() as _;
    // SAFETY: the receive buffers are writable and sized for one descriptor.
    let count = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC) };
    if count != 1 || marker[0] != 1 {
        return Err(io::Error::other(
            "input broker did not pass an event descriptor",
        ));
    }
    // SAFETY: CMSG_FIRSTHDR reads the initialized ancillary buffer returned by recvmsg.
    let header = unsafe { libc::CMSG_FIRSTHDR(&message) };
    if header.is_null()
        || unsafe {
            (*header).cmsg_level != libc::SOL_SOCKET || (*header).cmsg_type != libc::SCM_RIGHTS
        }
    {
        return Err(io::Error::other("input broker reply lacks SCM_RIGHTS"));
    }
    // SAFETY: SCM_RIGHTS payload contains the single RawFd sent by send_fd.
    let fd = unsafe { std::ptr::read(libc::CMSG_DATA(header).cast::<RawFd>()) };
    if fd < 0 {
        return Err(io::Error::other(
            "input broker returned an invalid descriptor",
        ));
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}
