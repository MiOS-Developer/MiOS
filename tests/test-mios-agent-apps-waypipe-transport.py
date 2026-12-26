#!/usr/bin/env python3
"""Synthetic Unix transport proof; no apps or host compositor opened."""
import array
import os
from pathlib import Path
import runpy
import socket
import tempfile
import threading
import unittest

MODULE = runpy.run_path(str(Path(__file__).resolve().parents[1] / "tools/mios-agent-apps-waypipe-transport.py"))
Broker = MODULE["TransportBroker"]
request = MODULE["request_transport"]
relay = MODULE["relay_bytes"]

class TransportTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.path = Path(self.temp.name) / "transport"
        self.server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.server.bind(str(self.path))
        self.server.listen(8)
        self.server.settimeout(2)
        self.host, self.child = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
        self.host.settimeout(2)
        self.child.settimeout(2)

    def tearDown(self):
        self.host.close(); self.child.close(); self.server.close(); self.temp.cleanup()

    def broker(self, uid=None, pid=None, quota=2):
        return Broker(self.host, self.path, os.getuid() if uid is None else uid,
                      os.getpid() if pid is None else pid, os.getuid(), quota)

    def one(self, broker):
        t = threading.Thread(target=broker.serve_one)
        t.start()
        try:
            return request(self.child)
        finally:
            t.join(3)

    def test_successive_channels_are_distinct_and_bounded(self):
        b = self.broker()
        for value in (b"first", b"second"):
            with self.one(b) as conn, self.server.accept()[0] as endpoint:
                self.assertTrue(os.get_blocking(conn.fileno()))
                conn.sendall(value)
                self.assertEqual(endpoint.recv(32), value)
        with self.assertRaises(PermissionError):
            self.one(b)

    def test_wrong_sender_and_listener_refuse(self):
        with self.assertRaises(PermissionError):
            self.one(self.broker(uid=os.getuid()+1))
        with self.assertRaises(PermissionError):
            self.one(self.broker(pid=os.getpid()+1))

    def test_wrong_message_and_path_are_not_interpreted(self):
        b = self.broker()
        self.child.send(b"/run/user/1000/wayland-1")
        self.assertTrue(b.serve_one())
        self.assertEqual(self.child.recv(16), b"DENY")
        self.assertEqual(b.opened, 0)

    def test_injected_rights_are_denied(self):
        b = self.broker()
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as unwanted:
            self.child.sendmsg([b"OPEN"], [(socket.SOL_SOCKET,socket.SCM_RIGHTS,
                array.array("i",[unwanted.fileno()]))])
            self.assertTrue(b.serve_one())
            self.assertEqual(self.child.recv(16),b"DENY")
            self.assertEqual(b.opened,0)

    def test_replaced_listener_refused(self):
        b = self.broker()
        self.path.unlink()
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as replacement:
            replacement.bind(str(self.path)); replacement.listen()
            with self.assertRaises(PermissionError):
                self.one(b)

    def test_bidirectional_transport_half_close(self):
        a,left = socket.socketpair()
        right,b = socket.socketpair()
        with a,left,right,b:
            t = threading.Thread(target=relay,args=(left,right))
            t.start()
            a.sendall(b"hello"); b.sendall(b"world")
            self.assertEqual(b.recv(16),b"hello")
            self.assertEqual(a.recv(16),b"world")
            a.shutdown(socket.SHUT_WR); b.shutdown(socket.SHUT_WR)
            t.join(3)
            self.assertFalse(t.is_alive())

if __name__ == "__main__":
    unittest.main()
