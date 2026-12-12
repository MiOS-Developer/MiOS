# AI-hint: A small RFB 3.8 client for tests: VeNCrypt X509Plain sign-in, asks for a desktop size, sends pointer and keys, and reads the server's size changes.
# AI-related: tests/test-remote-own-desktop.py, tools/native/mios-gen/src/remote_desktop.rs
"""Client(host, port, ca, user, password): everything the checks of the MiOS VNC service need, and no more."""
import socket
import ssl
import struct
import time

EDS = -308  # ExtendedDesktopSize


class Client:
    def __init__(self, host, port, ca, user, password, server_name='mios'):
        s = socket.create_connection((host, port), timeout=10)
        self.s = s
        assert self.read(12).startswith(b'RFB 003.008'), 'not RFB 3.8'
        s.sendall(b'RFB 003.008\n')
        self.offered = list(self.read(self.read(1)[0]))
        assert 19 in self.offered, f'no VeNCrypt: {self.offered}'
        s.sendall(b'\x13')
        assert self.read(2) == b'\x00\x02'
        s.sendall(b'\x00\x02')
        assert self.read(1) == b'\x00'
        self.subtypes = struct.unpack(f'>{(n := self.read(1)[0])}I', self.read(4 * n))
        assert 262 in self.subtypes, f'no X509Plain: {self.subtypes}'
        s.sendall(struct.pack('>I', 262))
        assert self.read(1) == b'\x01'
        ctx = ssl.create_default_context(cafile=ca)
        ctx.check_hostname = False  # the test dials 127.0.0.1; the certificate itself is checked
        self.s = ctx.wrap_socket(s, server_hostname=server_name)
        u, p = user.encode(), password.encode()
        self.s.sendall(struct.pack('>II', len(u), len(p)) + u + p)
        if struct.unpack('>I', self.read(4))[0]:
            raise PermissionError('sign-in refused')
        self.s.sendall(b'\x01')
        w, h = struct.unpack('>HH', self.read(4))
        self.read(16)
        self.read(struct.unpack('>I', self.read(4))[0])
        self.size, self.layout = (w, h), None
        # 32 bit true colour; raw plus the size events
        self.s.sendall(struct.pack('>B3x', 0) + struct.pack('>BBBBHHHBBB3x', 32, 24, 0, 1, 255, 255, 255, 16, 8, 0))
        self.s.sendall(struct.pack('>BxH3i', 2, 3, 0, -223, EDS))
        self.refresh(False)

    def read(self, n):
        b = b''
        while len(b) < n:
            c = self.s.recv(n - len(b))
            if not c:
                raise ConnectionError('the server closed the connection')
            b += c
        return b

    def refresh(self, incremental=True):
        self.s.sendall(struct.pack('>BBHHHH', 3, int(incremental), 0, 0, *self.size))

    def want(self, w, h):
        """SetDesktopSize, as noVNC and Guacamole send it."""
        self.s.sendall(struct.pack('>BxHHBx', 251, w, h, 1) + struct.pack('>IHHHHI', self.layout or 0, 0, 0, w, h, 0))

    def pointer(self, x, y, buttons=0):
        self.s.sendall(struct.pack('>BBHH', 5, buttons, x, y))

    def type(self, text):
        for c in text:
            k = 0xff0d if c == '\n' else ord(c)
            for down in (1, 0):
                self.s.sendall(struct.pack('>BBxxI', 4, down, k))
                time.sleep(0.02)

    def pump(self, seconds, on_layout=None):
        """Read updates for a while; self.size follows the server. Returns the last raw frame seen, if any."""
        end, frame = time.monotonic() + seconds, None
        while (left := end - time.monotonic()) > 0:
            self.s.settimeout(left)
            try:
                t = self.read(1)[0]
            except (TimeoutError, socket.timeout):
                break
            self.s.settimeout(10)
            if t == 0:
                for _ in range(struct.unpack('>xH', self.read(3))[0]):
                    x, y, w, h, enc = struct.unpack('>HHHHi', self.read(12))
                    if enc == 0:
                        frame = self.read(w * h * 4)
                    elif enc == EDS:
                        n = self.read(4)[0]
                        for i in range(n):
                            screen = struct.unpack('>IHHHHI', self.read(16))
                            self.layout = screen[0] if i == 0 else self.layout
                        if y == 0:  # no error
                            self.size = (w, h)
                        if on_layout:
                            on_layout(self)
                            on_layout = None
                    elif enc == -223:
                        self.size = (w, h)
                    else:
                        raise ValueError(f'encoding {enc}')
                self.refresh()
            elif t == 1:
                self.read(5 + 6 * 0)
                raise ValueError('colour map')
            elif t == 3:
                self.read(3)
                self.read(abs(struct.unpack('>i', self.read(4))[0]))
            elif t != 2:
                raise ValueError(f'message {t}')
        return frame

    def close(self):
        self.s.close()
