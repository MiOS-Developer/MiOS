#!/usr/bin/env python3
"""Developer-only proof of a bounded Waypipe byte-transport channel.

Not a Wayland proxy, installer, or normal launcher. Actual Waypipe packages
must be admitted and same-version tested separately. The host endpoint is a
private Waypipe client transport, never the compositor socket itself.
"""
import array
from pathlib import Path
import socket
import stat
import struct
import threading

CREDENTIALS = struct.Struct("3i")
MAX_CHANNELS = 8
MAX_FRAME = 65536
OPEN = b"OPEN"
OK = b"OK"
DENY = b"DENY"

def peer(sock):
    return CREDENTIALS.unpack(sock.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, CREDENTIALS.size))

def close_rights(anc):
    import os
    for level, kind, data in anc:
        if level == socket.SOL_SOCKET and kind == socket.SCM_RIGHTS:
            fds = array.array("i")
            fds.frombytes(data[:len(data) - len(data) % fds.itemsize])
            for fd in fds:
                os.close(fd)

class TransportBroker:
    """One preconnected seqpacket control channel, fixed endpoint and quota."""
    def __init__(self, control, endpoint, expected_sender_uid, expected_listener_pid,
                 expected_listener_uid, max_channels=MAX_CHANNELS):
        if control.getsockopt(socket.SOL_SOCKET, socket.SO_TYPE) != socket.SOCK_SEQPACKET:
            raise ValueError("control must be seqpacket")
        if not 1 <= max_channels <= MAX_CHANNELS:
            raise ValueError("invalid channel quota")
        self.control = control
        self.endpoint = Path(endpoint)
        self.sender_uid = expected_sender_uid
        self.listener_pid = expected_listener_pid
        self.listener_uid = expected_listener_uid
        self.quota = max_channels
        self.opened = 0
        parent = self.endpoint.parent
        metadata = parent.lstat()
        if (parent.resolve() != parent or not stat.S_ISDIR(metadata.st_mode)
                or metadata.st_uid != expected_listener_uid
                or metadata.st_mode & 0o077):
            raise ValueError("transport parent is not owner-private")
        self.identity = self._identity()
        self.control.setsockopt(socket.SOL_SOCKET, socket.SO_PASSCRED, 1)

    def _identity(self):
        st = self.endpoint.lstat()
        if not stat.S_ISSOCK(st.st_mode) or st.st_uid != self.listener_uid:
            raise ValueError("not the expected private transport socket")
        return st.st_dev, st.st_ino

    def serve_one(self):
        data, anc, flags, _ = self.control.recvmsg(
            len(OPEN), socket.CMSG_SPACE(CREDENTIALS.size), socket.MSG_CMSG_CLOEXEC)
        if not data:
            close_rights(anc)
            return False
        credentials = [CREDENTIALS.unpack(x) for level, kind, x in anc
                       if level == socket.SOL_SOCKET and kind == socket.SCM_CREDENTIALS
                       and len(x) == CREDENTIALS.size]
        valid = (not flags & (socket.MSG_TRUNC | socket.MSG_CTRUNC)
                 and data == OPEN and len(anc) == len(credentials) == 1
                 and credentials[0][1] == self.sender_uid
                 and self.opened < self.quota)
        if not valid:
            close_rights(anc)
            self.control.send(DENY)
            return True
        # No path or ancillary descriptor is ever supplied by the requester.
        self.opened += 1
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
            conn.settimeout(2)
            try:
                if self._identity() != self.identity:
                    raise ValueError("transport identity changed")
                conn.connect(str(self.endpoint))
                pid, uid, _ = peer(conn)
                if (pid != self.listener_pid or uid != self.listener_uid
                        or self._identity() != self.identity):
                    raise ValueError("transport peer/identity changed")
                # Timeout-based connect sets O_NONBLOCK on the shared FD;
                # restore blocking before handing it to the peer transport.
                conn.setblocking(True)
                self.control.sendmsg([OK], [(socket.SOL_SOCKET, socket.SCM_RIGHTS,
                    array.array("i", [conn.fileno()]))])
            except (OSError, ValueError):
                self.control.send(DENY)
        return True

def request_transport(control):
    """Inner trusted relay receives exactly one connected transport descriptor."""
    control.send(OPEN)
    data, anc, flags, _ = control.recvmsg(
        len(OK), socket.CMSG_SPACE(array.array("i").itemsize), socket.MSG_CMSG_CLOEXEC)
    if (data != OK or flags & (socket.MSG_TRUNC | socket.MSG_CTRUNC)
            or len(anc) != 1 or anc[0][:2] != (socket.SOL_SOCKET, socket.SCM_RIGHTS)
            or len(anc[0][2]) != array.array("i").itemsize):
        close_rights(anc)
        raise PermissionError("transport denied or malformed")
    fd = array.array("i", anc[0][2])[0]
    conn = socket.socket(fileno=fd)
    if conn.family != socket.AF_UNIX or conn.type != socket.SOCK_STREAM:
        conn.close()
        raise ValueError("unexpected transport descriptor")
    return conn

def relay_bytes(left, right, timeout=5):
    """Waypipe transport only: bounded byte streams, explicitly reject rights."""
    errors = []
    def one(src, dst):
        try:
            src.settimeout(timeout)
            dst.settimeout(timeout)
            while True:
                data, anc, flags, _ = src.recvmsg(MAX_FRAME, 128, socket.MSG_CMSG_CLOEXEC)
                if anc or flags & (socket.MSG_TRUNC | socket.MSG_CTRUNC):
                    close_rights(anc)
                    raise ValueError("ancillary data forbidden on Waypipe byte transport")
                if not data:
                    dst.shutdown(socket.SHUT_WR)
                    return
                dst.sendall(data)
        except (OSError, ValueError) as exc:
            errors.append(exc)
            for sock in (src, dst):
                try:
                    sock.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
    threads = [threading.Thread(target=one, args=(left,right)),
               threading.Thread(target=one, args=(right,left))]
    for thread in threads: thread.start()
    for thread in threads: thread.join()
    if errors:
        raise errors[0]
