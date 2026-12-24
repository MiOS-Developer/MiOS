// AI-hint: One accepted connection's socket: lets the server put its own ping and close frames between those of a websocket handler, and end the connection from outside.
// AI-related: src/mios-rs/mios-agent-pipe/src/server/run.rs, src/mios-rs/mios-agent-pipe/src/auth.rs
use futures_util::FutureExt;
use std::{
    convert::Infallible,
    io,
    net::Shutdown,
    os::fd::AsFd,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{ready, Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpStream, UnixStream},
    sync::{oneshot, watch},
    time::{sleep_until, timeout, Instant},
};

pub(super) enum Stream {
    Tcp(TcpStream),
    Unix(UnixStream),
}

/// The same call on either kind of socket.
macro_rules! either {
    ($stream:expr, $s:ident => $call:expr) => {
        match $stream {
            Stream::Tcp($s) => $call,
            Stream::Unix($s) => $call,
        }
    };
}

/// How far the bytes sent so far go.
#[derive(Clone, Copy, PartialEq)]
enum Sent {
    /// Ordinary HTTP answers.
    Http,
    /// Up to the blank line that ends the websocket's 101 answer.
    Handshake,
    /// Between two websocket frames.
    Frame,
    /// Inside one, with this many bytes of its payload to go.
    Payload(u64),
    /// A close frame is out: nothing may follow.
    Closed,
}

struct State {
    sent: Sent,
    /// The start of a frame's header, or the last bytes of the handshake.
    header: Vec<u8>,
    /// A control frame of the server's own that must go out before anything else.
    control: Vec<u8>,
    heard: Instant,
    /// Reading is still in the connection's first request line.
    first_line: bool,
    /// What `quoted` made longer than the reader had room for.
    unread: Vec<u8>,
}

/// The accepted socket, shared by the HTTP side that reads and writes it and the task that keeps a websocket alive.
pub(super) struct Wire {
    stream: Stream,
    state: Mutex<State>,
}

impl Wire {
    pub(super) fn new(stream: Stream) -> Wire {
        Wire {
            stream,
            state: Mutex::new(State {
                sent: Sent::Http,
                header: Vec::new(),
                control: Vec::new(),
                heard: Instant::now(),
                first_line: true,
                unread: Vec::new(),
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The handler accepted a websocket: once this answer is out, frames follow.
    pub(super) fn upgraded(&self) {
        self.state().sent = Sent::Handshake;
    }

    pub(super) fn is_websocket(&self) -> bool {
        self.state().sent != Sent::Http
    }

    /// Ends the connection for every holder of it, also one that waits for a read.
    pub(super) fn shut(&self, how: Shutdown) {
        let copy = either!(&self.stream, s => s.as_fd().try_clone_to_owned());
        if let Ok(copy) = copy {
            // Any kind of socket is shut down this way.
            let _ = std::os::unix::net::UnixStream::from(copy).shutdown(how);
        }
    }

    /// Writes what fits of the server's own frame; true when none of it is left.
    fn flush_control(&self, state: &mut State) -> io::Result<bool> {
        while !state.control.is_empty() {
            match either!(&self.stream, s => s.try_write(&state.control)) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => drop(state.control.drain(..n)),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    /// Sends a control frame of the server's own; false when the handler is in the middle of a frame.
    async fn control(&self, frame: &[u8]) -> bool {
        {
            let mut state = self.state();
            if state.sent != Sent::Frame || !state.header.is_empty() || !state.control.is_empty() {
                return false;
            }
            state.control.extend_from_slice(frame);
            if frame[0] & 0x0f == 0x8 {
                state.sent = Sent::Closed;
            }
        }
        loop {
            let flushed = self.flush_control(&mut self.state());
            if !matches!(flushed, Ok(false))
                || either!(&self.stream, s => s.writable().await).is_err()
            {
                return true;
            }
        }
    }

    /// `reason` is at most 123 bytes long.
    pub(super) async fn close(&self, code: u16, reason: &str) {
        let mut frame = vec![0x88, 2 + reason.len() as u8];
        frame.extend(code.to_be_bytes());
        frame.extend(reason.as_bytes());
        // A browser that takes nothing more cannot be told why.
        let _ = timeout(Duration::from_secs(1), self.control(&frame)).await;
        self.shut(Shutdown::Both);
    }

    /// Whether the other end has sent anything since; also what the handler has not read yet.
    fn heard_since(&self, asked: Instant) -> bool {
        self.state().heard >= asked
            || either!(&self.stream, s => s.readable().now_or_never()).is_some()
    }

    /// Pings the browser and returns when it stops answering.
    pub(super) async fn silent(&self, (every, limit): (Duration, Duration)) {
        let mut next = Instant::now() + every;
        let mut asked: Option<Instant> = None;
        loop {
            sleep_until(asked.map_or(next, |asked| next.min(asked + limit))).await;
            let now = Instant::now();
            if let Some(since) = asked {
                if self.heard_since(since) {
                    asked = None;
                } else if now >= since + limit {
                    return;
                }
            }
            if now >= next {
                if self.control(&[0x89, 4, b'm', b'i', b'o', b's']).await {
                    asked = asked.or(Some(now));
                }
                next = now + every;
            }
        }
    }
}

impl State {
    /// The Python parser took these four characters bare in an address, as some command lines send them; hyper takes
    /// them only percent-encoded. Only the first line of a connection is certain to be an address and not a body, whose
    /// length must not change, so a later request must encode them itself.
    fn quoted(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
        let end = bytes.iter().position(|b| *b == b'\n');
        let (line, rest) = bytes.split_at(end.unwrap_or(bytes.len()));
        self.first_line = end.is_none();
        let bare = |b: &u8| matches!(b, b'"' | b'<' | b'>' | b'`');
        line.iter().any(bare).then(|| {
            let mut out = Vec::with_capacity(bytes.len() + 64);
            for b in line {
                match bare(b) {
                    true => out.extend(format!("%{b:02X}").bytes()),
                    false => out.push(*b),
                }
            }
            out.extend(rest);
            out
        })
    }

    /// Follows the frames the handler sends, to know where another may go in between.
    fn track(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            match self.sent {
                Sent::Http | Sent::Closed => return,
                Sent::Payload(left) => {
                    let taken = bytes.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                    bytes = &bytes[taken..];
                    let left = left - taken as u64;
                    self.sent = if left == 0 {
                        Sent::Frame
                    } else {
                        Sent::Payload(left)
                    };
                    continue;
                }
                Sent::Handshake => {
                    self.header.push(bytes[0]);
                    if self.header.ends_with(b"\r\n\r\n") {
                        self.header.clear();
                        self.sent = Sent::Frame;
                    }
                }
                Sent::Frame => {
                    self.header.push(bytes[0]);
                    if let Some(length) = payload_length(&self.header) {
                        self.sent = match (self.header[0] & 0x0f, length) {
                            (0x8, _) => Sent::Closed,
                            (_, 0) => Sent::Frame,
                            _ => Sent::Payload(length),
                        };
                        self.header.clear();
                    }
                }
            }
            bytes = &bytes[1..];
        }
    }
}

/// The payload length in the header of a server's frame, once the header is whole.
fn payload_length(header: &[u8]) -> Option<u64> {
    let big_endian = |bytes: &[u8]| bytes.iter().fold(0u64, |n, b| n << 8 | u64::from(*b));
    match *header.get(1)? & 0x7f {
        126 => (header.len() == 4).then(|| big_endian(&header[2..])),
        127 => (header.len() == 10).then(|| big_endian(&header[2..])),
        short => Some(short.into()),
    }
}

/// The side of the connection that HTTP and then the websocket handler hold.
pub(super) struct Io {
    pub(super) wire: Arc<Wire>,
    pub(super) cut: watch::Receiver<bool>,
    /// Tells the connection's task that nobody holds this any more.
    pub(super) _open: oneshot::Sender<Infallible>,
}

impl AsyncRead for Io {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            if *self.cut.borrow() {
                return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
            }
            {
                let unread = &mut self.wire.state().unread;
                if !unread.is_empty() {
                    let fits = unread.len().min(buf.remaining());
                    buf.put_slice(&unread[..fits]);
                    unread.drain(..fits);
                    return Poll::Ready(Ok(()));
                }
            }
            ready!(either!(&self.wire.stream, s => s.poll_read_ready(cx)))?;
            let space = buf.initialize_unfilled();
            match either!(&self.wire.stream, s => s.try_read(space)) {
                Ok(n) => {
                    let mut state = self.wire.state();
                    state.heard = Instant::now();
                    let changed = if state.first_line {
                        state.quoted(&space[..n])
                    } else {
                        None
                    };
                    match changed {
                        Some(mut text) if n > 0 => {
                            state.unread = text.split_off(text.len().min(space.len()));
                            buf.put_slice(&text);
                        }
                        _ => buf.advance(n),
                    }
                    return Poll::Ready(Ok(()));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }
}

impl AsyncWrite for Io {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        loop {
            if *self.cut.borrow() {
                return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
            }
            ready!(either!(&self.wire.stream, s => s.poll_write_ready(cx)))?;
            let mut state = self.wire.state();
            if !self.wire.flush_control(&mut state)? {
                continue;
            }
            match either!(&self.wire.stream, s => s.try_write(buf)) {
                Ok(n) => {
                    state.track(&buf[..n]);
                    return Poll::Ready(Ok(n));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.wire.shut(Shutdown::Write);
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_followed_in_pieces_of_any_size() {
        let mut bytes = b"HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\n\r\n".to_vec();
        let mut starts = vec![bytes.len()];
        for (header, length) in [
            (vec![0x81, 5], 5),
            (vec![0x8a, 0], 0),
            (vec![0x82, 126, 1, 0], 256),
            (vec![0x82, 127, 0, 0, 0, 0, 0, 1, 0, 0], 65536),
        ] {
            bytes.extend(header);
            bytes.extend(std::iter::repeat_n(0x88, length));
            starts.push(bytes.len());
        }
        for step in [1, 3, 7, 1000, bytes.len()] {
            let wire = State {
                sent: Sent::Handshake,
                header: Vec::new(),
                control: Vec::new(),
                heard: Instant::now(),
                first_line: false,
                unread: Vec::new(),
            };
            let mut wire = wire;
            let mut at = 0;
            for piece in bytes.chunks(step) {
                wire.track(piece);
                at += piece.len();
                let between = wire.sent == Sent::Frame && wire.header.is_empty();
                assert_eq!(
                    between,
                    starts.contains(&at),
                    "after {at} bytes in steps of {step}"
                );
            }
            wire.track(&[0x88, 0]);
            assert!(wire.sent == Sent::Closed);
        }
    }

    #[tokio::test]
    async fn bare_quotes_pass_in_the_first_line_only() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut client, server) = UnixStream::pair().unwrap();
        let (_cut, cut) = watch::channel(false);
        let mut io = Io {
            wire: Arc::new(Wire::new(Stream::Unix(server))),
            cut,
            _open: oneshot::channel().0,
        };
        client.write_all(b"GET /a?b=\"<").await.unwrap();
        // A small buffer: what no longer fits comes with the next read.
        let mut got = vec![0; 11];
        io.read_exact(&mut got).await.unwrap();
        client
            .write_all(b"c> HTTP/1.1\r\nx: \"\r\n\r\nGET /\"")
            .await
            .unwrap();
        drop(client);
        io.read_to_end(&mut got).await.unwrap();
        assert_eq!(
            String::from_utf8(got).unwrap(),
            "GET /a?b=%22%3Cc%3E HTTP/1.1\r\nx: \"\r\n\r\nGET /\""
        );
    }
}
