// AI-hint: Voice typing for the on-screen keyboard: records one chosen microphone, has the local speech service write it down and hands over agreed words.
// AI-related: usr/lib/mios/agent-pipe/mios_audio_stream.py, tools/native/mios-inputd/src/osk.rs, src/mios-rs/mios-agent-pipe/src/cli.rs
//! `mios-audio-stream dictate`, a child of the keyboard bridge: one command a line on stdin (`keep` at least once a
//! second, `stop`, `insert`), one JSON event a line on stdout. Whatever fails ends the session and its recording.
use crate::{app::App, auth::unquote, http, kernel::config::toml_section, py};
use futures_util::StreamExt;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    fs::File,
    io::{ErrorKind, IsTerminal, Read, Write},
    mem::ManuallyDrop,
    net::IpAddr,
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::net::UnixStream,
    },
    process::{Child, ChildStdout, Command, Stdio},
    sync::{
        mpsc::{channel, Receiver, Sender, TryRecvError},
        LazyLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// 16 kHz, one channel, signed 16 bits.
const RATE: u32 = 16000;
const SAMPLE: usize = 2;
const FRAME_MS: u32 = 20;
const FRAME: usize = (RATE * FRAME_MS / 1000) as usize * SAMPLE;
const SECOND: usize = RATE as usize * SAMPLE;
/// The longest piece recognised at once, and the most sound kept while the recogniser is behind.
const WINDOW_LIMIT: usize = 9 * SECOND;
const BACKLOG_LIMIT: usize = 24 * SECOND;
/// The loudness that counts as speech, and how many quieter frames still belong to it.
const THRESHOLD: f64 = 0.015;
const HANGOVER: u32 = 15;
/// A Wayland commit takes no more bytes.
const COMMIT_LIMIT: usize = 256;

/// Finds where a phrase ends, on the grid of whole frames.
#[derive(Default)]
struct Window {
    hangover: u32,
    active: bool,
    speech: usize,
    cursor: usize,
    /// Where to cut, once known. What follows belongs to the next window.
    boundary: usize,
}

impl Window {
    fn evaluate(&mut self, frame: &[u8]) {
        if self.boundary > 0 {
            return;
        }
        let samples = frame.as_chunks::<SAMPLE>().0.iter();
        let count = samples.len().max(1) as f64;
        let squares: i64 = samples
            .map(|s| i64::from(i16::from_le_bytes(*s)).pow(2))
            .sum();
        let energy = (squares as f64 / count).sqrt() / 32768.0;
        let mut ended = false;
        if energy >= THRESHOLD {
            self.speech += 1;
            self.hangover = HANGOVER;
            self.active = true;
        } else if self.hangover > 0 {
            self.hangover -= 1;
            self.speech += 1;
        } else {
            ended = std::mem::take(&mut self.active);
        }
        self.cursor += frame.len();
        // Natural pauses first, then a quiet moment in continuous speech.
        let quiet = self.cursor >= 7 * SECOND && energy < THRESHOLD;
        if self.speech > 0 && (ended || self.cursor >= WINDOW_LIMIT || quiet) {
            self.boundary = self.cursor;
        }
    }

    fn append(&mut self, pcm: &mut Vec<u8>, chunk: &[u8]) {
        let start = pcm.len() / FRAME * FRAME;
        pcm.extend_from_slice(chunk);
        for frame in pcm[start..].as_chunks::<FRAME>().0 {
            self.evaluate(frame);
        }
    }

    /// Score the last short frame as if silence followed; the silence is not kept.
    fn finish(&mut self, pcm: &[u8]) {
        let tail = &pcm[pcm.len() / FRAME * FRAME..];
        if !tail.is_empty() {
            let mut frame = tail.to_vec();
            frame.resize(FRAME, 0);
            self.evaluate(&frame);
        }
    }

    fn trim_silence(&mut self, pcm: &mut Vec<u8>) {
        if self.speech == 0 && self.cursor > 10 * FRAME {
            let drop = self.cursor - 10 * FRAME;
            pcm.drain(..drop.min(pcm.len()));
            self.cursor -= drop;
        }
    }

    /// The window over what follows the first `consumed` bytes, which are let go.
    fn advance(pcm: &mut Vec<u8>, consumed: usize) -> Window {
        let backlog = pcm.split_off(consumed.min(pcm.len()));
        pcm.clear();
        let mut next = Window::default();
        for chunk in backlog.chunks(8192) {
            next.append(pcm, chunk);
            next.trim_silence(pcm);
        }
        next
    }
}

/// `casefold()`
fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect()
}

/// A word without its case and the punctuation at its end, or the word itself when nothing is left.
fn key(word: &str) -> String {
    match fold(word).trim_end_matches(['.', ',', '!', '?', ';', ':']) {
        "" => word.into(),
        bare => bare.into(),
    }
}

/// The words two readings of one window agree on. Words already typed are never replaced.
#[derive(Default)]
struct Transcript {
    /// A space stands before the first word: something was typed earlier.
    separate: bool,
    previous: Vec<String>,
    committed: Vec<String>,
    ready: Vec<String>,
    last: bool,
}

impl Transcript {
    /// Take a new reading and give back what is still open. None: the last reading contradicts what was typed.
    fn update(&mut self, text: &str, stopped: bool) -> Option<String> {
        let words: Vec<&str> = text.split(py::is_space).filter(|w| !w.is_empty()).collect();
        let keys: Vec<String> = words.iter().map(|word| key(word)).collect();
        let mut sent = self.committed.len();
        if !keys.starts_with(&self.committed) {
            // Go on only from the one place where the last typed words stand: never type them again.
            let anchor = &self.committed[sent.saturating_sub(3)..];
            let mut ends = (anchor.len()..=keys.len()).filter(|end| keys[..*end].ends_with(anchor));
            match (ends.next(), ends.next()) {
                (Some(end), None) if anchor.len() >= 2 => sent = end,
                _ => return (!stopped).then(String::new),
            }
            self.committed = keys[..sent].to_vec();
        }
        let agreed = self.previous.iter().zip(&keys);
        let common = agreed.take_while(|(old, new)| old == new).count();
        // The last word may still grow.
        let end = match stopped {
            true => words.len(),
            false => common.min(words.len().saturating_sub(1)).max(sent),
        };
        self.previous = keys;
        self.ready = words[sent..end].iter().map(|w| w.to_string()).collect();
        self.last = stopped;
        Some(words[end..].join(" "))
    }

    fn spaced(&self) -> bool {
        self.separate || !self.committed.is_empty()
    }

    /// The next words to type and whether more follow. None: one word alone is too long.
    fn chunk(&mut self) -> Option<(String, bool)> {
        let (mut text, mut count) = (String::new(), 0);
        for word in &self.ready {
            let space = usize::from(!text.is_empty() || self.spaced());
            if text.len() + space + word.len() > COMMIT_LIMIT {
                break;
            }
            text.push_str(&" "[..space]);
            text.push_str(word);
            count += 1;
        }
        if count == 0 {
            return None;
        }
        self.committed
            .extend(self.ready.drain(..count).map(|w| key(&w)));
        Some((text, !self.last || !self.ready.is_empty()))
    }
}

/// A D-Bus message body, read as its signature says. Every length is checked.
struct Wire<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Wire<'_> {
    fn take(&mut self, size: usize, align: usize) -> Option<&[u8]> {
        let start = self.at.next_multiple_of(align);
        let found = self.bytes.get(start..start.checked_add(size)?)?;
        self.at = start + size;
        Some(found)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4, 4)?.try_into().ok()?))
    }

    fn text(&mut self, size: usize) -> Option<String> {
        let text = std::str::from_utf8(self.take(size, 1)?).ok()?.to_owned();
        self.take(1, 1)?;
        Some(text)
    }

    /// One value of the type at the start of `kind`, which moves behind it. Dictionaries need text for keys.
    fn value(&mut self, kind: &mut &[u8], depth: u8) -> Option<Value> {
        let depth = depth.checked_sub(1)?;
        let (code, rest) = kind.split_first()?;
        *kind = rest;
        Some(match code {
            b'y' => self.take(1, 1)?[0].into(),
            b'b' => (self.u32()? != 0).into(),
            b'n' => i16::from_le_bytes(self.take(2, 2)?.try_into().ok()?).into(),
            b'q' => u16::from_le_bytes(self.take(2, 2)?.try_into().ok()?).into(),
            b'i' => (self.u32()? as i32).into(),
            b'u' | b'h' => self.u32()?.into(),
            b'x' => i64::from_le_bytes(self.take(8, 8)?.try_into().ok()?).into(),
            b't' => u64::from_le_bytes(self.take(8, 8)?.try_into().ok()?).into(),
            b'd' => f64::from_le_bytes(self.take(8, 8)?.try_into().ok()?).into(),
            b's' | b'o' => {
                let size = self.u32()? as usize;
                self.text(size)?.into()
            }
            b'g' => {
                let size = self.take(1, 1)?[0];
                self.text(size.into())?.into()
            }
            b'v' => {
                let size = self.take(1, 1)?[0];
                let inner = self.text(size.into())?;
                self.value(&mut inner.as_bytes(), depth)?
            }
            b'(' => {
                self.take(0, 8)?;
                // An empty one is no type; in a list it would never end.
                let mut fields = vec![self.value(kind, depth)?];
                while *kind.first()? != b')' {
                    fields.push(self.value(kind, depth)?);
                }
                *kind = &kind[1..];
                fields.into()
            }
            b'a' => {
                let size = self.u32()? as usize;
                let pair = *kind.first()? == b'{';
                let align = match kind.first()? {
                    b'{' | b'(' | b'x' | b't' | b'd' => 8,
                    b'y' | b'g' | b'v' => 1,
                    b'n' | b'q' => 2,
                    _ => 4,
                };
                self.take(0, align)?;
                let end = self.at.checked_add(size)?;
                let (mut rows, mut dict) = (vec![], Map::new());
                let item = *kind;
                *kind = skip(item)?;
                while self.at < end {
                    let mut item = item;
                    if pair {
                        self.take(0, 8)?;
                        item = &item[1..];
                        let name = self.value(&mut item, depth)?;
                        dict.insert(name.as_str()?.into(), self.value(&mut item, depth)?);
                    } else {
                        rows.push(self.value(&mut item, depth)?);
                    }
                }
                match pair {
                    true => dict.into(),
                    false => rows.into(),
                }
            }
            _ => return None,
        })
    }
}

/// A signature without its first complete type.
fn skip(kind: &[u8]) -> Option<&[u8]> {
    let (code, mut rest) = kind.split_first()?;
    match code {
        b'a' => skip(rest),
        b'(' | b'{' => {
            while !matches!(rest.first()?, b')' | b'}') {
                rest = skip(rest)?;
            }
            Some(&rest[1..])
        }
        _ => Some(rest),
    }
}

#[derive(Debug, PartialEq)]
struct Message {
    /// 2 is an answer, 3 an error, 4 a signal.
    kind: u8,
    path: String,
    name: String,
    answers: u64,
    /// Sent to this connection alone. The match rules, which name the sender, do not apply to such a message.
    direct: bool,
    body: Vec<Value>,
}

/// The first whole message of `input`. Err: this is no message of a little-endian bus.
fn message(input: &mut Vec<u8>) -> Result<Option<Message>, ()> {
    const LARGEST: usize = 1 << 20;
    const DEEPEST: u8 = 64;
    let Some(head) = input.first_chunk::<16>() else {
        return Ok(None);
    };
    let number = |at| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    let (kind, body, fields) = (head[1], number(4) as usize, number(12) as usize);
    if head[0] != b'l' || body.max(fields) > LARGEST {
        return Err(());
    }
    let start = (16 + fields).next_multiple_of(8);
    if input.len() < start + body {
        return Ok(None);
    }
    let bytes: Vec<u8> = input.drain(..start + body).collect();
    let read = || {
        let mut wire = Wire {
            bytes: &bytes[..start],
            at: 12,
        };
        let rows = wire.value(&mut b"a(yv)".as_slice(), DEEPEST)?;
        let field = |code: u8| {
            let mut rows = rows.as_array().into_iter().flatten();
            rows.find(|row| row[0] == code)
                .map_or(Value::Null, |row| row[1].clone())
        };
        let text = |code| py::str_or_empty(&field(code));
        let (signature, direct) = (text(8), !text(6).is_empty());
        let contents = || {
            let mut wire = Wire {
                bytes: &bytes[start..],
                at: 0,
            };
            let (mut types, mut body) = (signature.as_bytes(), vec![]);
            while !types.is_empty() {
                body.push(wire.value(&mut types, DEEPEST)?);
            }
            Some(body)
        };
        // Any program may send something here that nobody asked for.
        let unasked = direct && !matches!(kind, 2 | 3);
        let body = contents().or_else(|| unasked.then(Vec::new))?;
        Some(Message {
            kind,
            path: text(1),
            name: format!("{}.{}", text(2), text(3)),
            answers: field(5).as_u64().unwrap_or(0),
            direct,
            body,
        })
    };
    read().map(Some).ok_or(())
}

/// Arguments of a call: all that is asked here.
enum Arg<'a> {
    Text(&'a str),
    Number(u32),
}

/// A method call as it goes over the wire.
fn call_bytes(serial: u32, [to, path, interface, method]: [&str; 4], args: &[Arg]) -> Vec<u8> {
    fn pad(out: &mut Vec<u8>, align: usize) {
        out.resize(out.len().next_multiple_of(align), 0);
    }
    fn text(out: &mut Vec<u8>, text: &str) {
        pad(out, 4);
        out.extend((text.len() as u32).to_le_bytes());
        out.extend(text.as_bytes());
        out.push(0);
    }
    let (mut body, mut signature) = (vec![], String::new());
    for arg in args {
        match arg {
            Arg::Text(value) => {
                signature.push('s');
                text(&mut body, value);
            }
            Arg::Number(value) => {
                signature.push('u');
                pad(&mut body, 4);
                body.extend(value.to_le_bytes());
            }
        }
    }
    let mut out = vec![b'l', 1, 0, 1];
    for number in [body.len() as u32, serial, 0] {
        out.extend(number.to_le_bytes());
    }
    for (code, kind, value) in [
        (1, b'o', path),
        (2, b's', interface),
        (3, b's', method),
        (6, b's', to),
    ] {
        pad(&mut out, 8);
        out.extend([code, 1, kind, 0]);
        text(&mut out, value);
    }
    if !signature.is_empty() {
        pad(&mut out, 8);
        out.extend([8, 1, b'g', 0, signature.len() as u8]);
        out.extend(signature.as_bytes());
        out.push(0);
    }
    let fields = (out.len() - 16) as u32;
    out[12..16].copy_from_slice(&fields.to_le_bytes());
    pad(&mut out, 8);
    out.extend(body);
    out
}

/// Which of `fds` have something to read or are closed, after at most `wait`.
fn readable<const N: usize>(fds: [RawFd; N], wait: Duration) -> [bool; N] {
    let mut fds = fds.map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    let wait = wait.as_micros().div_ceil(1000).try_into();
    // SAFETY: the array is valid for its length. A failed poll leaves every `revents` zero.
    unsafe { libc::poll(fds.as_mut_ptr(), N as _, wait.unwrap_or(i32::MAX)) };
    fds.map(|fd| fd.revents != 0)
}

const BUS: &str = "org.freedesktop.DBus";
const LOGIN: &str = "org.freedesktop.login1";
const SESSION: &str = "org.freedesktop.login1.Session";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// The login session of the compositor: the microphone is only open while it is this person's, in front and unlocked.
struct Seat {
    stream: UnixStream,
    input: Vec<u8>,
    serial: u32,
    path: String,
    seat: String,
    invalid: bool,
}

impl Seat {
    /// The seat of the process `compositor` over a fresh connection to the system bus.
    fn open(stream: UnixStream, compositor: u32, seat: String) -> Option<Seat> {
        let mut bus = Seat {
            stream,
            input: vec![],
            serial: 0,
            path: String::new(),
            seat,
            invalid: false,
        };
        bus.stream.set_write_timeout(Some(Self::PATIENCE)).ok()?;
        bus.stream.set_read_timeout(Some(Self::OPENING)).ok()?;
        let uid: String = own_uid()
            .to_string()
            .bytes()
            .map(|digit| format!("{digit:02x}"))
            .collect();
        write!(bus.stream, "\0AUTH EXTERNAL {uid}\r\n").ok()?;
        let mut answer = vec![];
        while !answer.ends_with(b"\n") && answer.len() < 256 {
            let mut byte = [0];
            bus.stream.read_exact(&mut byte).ok()?;
            answer.push(byte[0]);
        }
        answer.starts_with(b"OK ").then_some(())?;
        bus.stream.write_all(b"BEGIN\r\n").ok()?;
        let daemon = |method| [BUS, "/org/freedesktop/DBus", BUS, method];
        bus.call_within(Self::OPENING, daemon("Hello"), &[])?;
        let asked = [
            LOGIN,
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
            "GetSessionByPID",
        ];
        let found = bus.call(asked, &[Arg::Number(compositor)])?;
        bus.path = found.first()?.as_str()?.into();
        for (interface, member) in [(SESSION, "Lock"), (PROPERTIES, "PropertiesChanged")] {
            let rule = format!(
                "type='signal',sender='{LOGIN}',interface='{interface}',member='{member}',path='{}'",
                bus.path
            );
            bus.call(daemon("AddMatch"), &[Arg::Text(&rule)])?;
        }
        bus.check(true)?;
        Some(bus)
    }

    const PATIENCE: Duration = Duration::from_millis(500);
    /// A busy bus may take its time for a new connection: as long as any D-Bus library waits for an answer.
    const OPENING: Duration = Duration::from_secs(25);

    fn call(&mut self, to: [&str; 4], args: &[Arg]) -> Option<Vec<Value>> {
        self.call_within(Self::PATIENCE, to, args)
    }

    fn call_within(&mut self, limit: Duration, to: [&str; 4], args: &[Arg]) -> Option<Vec<Value>> {
        let until = Instant::now() + limit;
        self.serial += 1;
        let call = call_bytes(self.serial, to, args);
        self.stream.write_all(&call).ok()?;
        loop {
            while let Some(answer) = self.next()? {
                if answer.answers == u64::from(self.serial) && answer.kind != 4 {
                    return (answer.kind == 2).then_some(answer.body);
                }
            }
            let left = until.checked_duration_since(Instant::now())?;
            self.receive(left)?;
        }
    }

    /// The next message that is no signal. The outer None: the bus is gone or talks nonsense.
    fn next(&mut self) -> Option<Option<Message>> {
        while let Some(message) = message(&mut self.input).ok()? {
            if message.kind != 4 {
                return Some(Some(message));
            }
            self.invalid |= !message.direct && message.path == self.path && revokes(&message);
        }
        Some(None)
    }

    /// Read what arrives within `wait`, and say whether anything did.
    fn receive(&mut self, wait: Duration) -> Option<bool> {
        if !readable([self.stream.as_raw_fd()], wait)[0] {
            return Some(false);
        }
        let mut chunk = [0; 4096];
        let count = self.stream.read(&mut chunk).ok().filter(|n| *n > 0)?;
        self.input.extend(&chunk[..count]);
        Some(true)
    }

    /// None when the session was locked, left or changed; `refresh` also asks for its present state.
    fn check(&mut self, refresh: bool) -> Option<()> {
        while self.receive(Duration::ZERO)? {}
        while self.next()?.is_some() {}
        if self.invalid {
            return None;
        }
        if refresh {
            let path = self.path.clone();
            let found = self.call([LOGIN, &path, PROPERTIES, "GetAll"], &[Arg::Text(SESSION)])?;
            allowed(found.first()?, &self.seat).then_some(())?;
        }
        Some(())
    }
}

/// Whether a signal of the session ends the permission to listen. Lock comes before the property follows.
fn revokes(signal: &Message) -> bool {
    if signal.name == format!("{SESSION}.Lock") {
        return true;
    }
    if signal.name != format!("{PROPERTIES}.PropertiesChanged") {
        return false;
    }
    let [_, changes, gone] = signal.body.as_slice() else {
        return true;
    };
    let changed = ["Seat", "User", "Remote", "Type"];
    let unknown = ["Active", "LockedHint", "Seat", "User"];
    py::truthy(&changes["LockedHint"])
        || changes["Active"] == false
        || changed.iter().any(|name| changes.get(name).is_some())
        || (gone.as_array().into_iter().flatten()).any(|name| unknown.iter().any(|u| name == u))
}

fn allowed(session: &Value, seat: &str) -> bool {
    session["Seat"][0] == seat
        && session["User"][0] == own_uid()
        && session["Class"] == "user"
        && session["Type"] == "wayland"
        && session["Active"] == true
        && session["LockedHint"] == false
        && session["Remote"] == false
}

fn own_uid() -> u32 {
    // SAFETY: getuid cannot fail.
    unsafe { libc::getuid() }
}

/// The system bus at the first of `named` that answers, or where the standard places it.
fn system_bus(named: &str) -> Option<UnixStream> {
    let places = match named {
        "" => "unix:path=/run/dbus/system_bus_socket",
        named => named,
    };
    places.split(';').find_map(|place| {
        let mut parts = place.strip_prefix("unix:")?.split(',');
        let path = parts.find_map(|part| part.strip_prefix("path="))?;
        UnixStream::connect(unquote(path, false)).ok()
    })
}

/// The serial and the name of the microphone chosen in the dock, `source` being "node:serial". A node number is used
/// again after a device is gone: its serial must match, and it must still be a real microphone.
fn microphone(source: &str) -> Option<(String, String)> {
    let (node, serial) = source.split_once(':')?;
    for number in [node, serial] {
        let digits = number.bytes().all(|b| b.is_ascii_digit());
        (digits && number.bytes().any(|b| b != b'0')).then_some(())?;
    }
    let mut dump = Command::new("/usr/bin/pw-dump")
        .arg(node)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let listed = output(&mut dump, Duration::from_millis(600));
    if listed.is_none() {
        let _ = dump.kill();
    }
    let good = dump.wait().ok()?.success();
    let label = described(&listed.filter(|_| good)?, node, serial)?;
    Some((serial.into(), label))
}

/// All a child writes, if it is done within `limit`.
fn output(child: &mut Child, limit: Duration) -> Option<Vec<u8>> {
    let until = Instant::now() + limit;
    let mut pipe = child.stdout.take()?;
    let (mut all, mut chunk) = (vec![], [0; 8192]);
    loop {
        let left = until.checked_duration_since(Instant::now())?;
        if readable([pipe.as_raw_fd()], left)[0] {
            match pipe.read(&mut chunk).ok()? {
                0 => return gone(child, left).then_some(all),
                count => all.extend(&chunk[..count]),
            }
        }
    }
}

/// Whether the child ends within `limit`.
fn gone(child: &mut Child, limit: Duration) -> bool {
    let until = Instant::now() + limit;
    while !matches!(child.try_wait(), Ok(Some(_))) {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

/// The name of node `node` in a list of PipeWire objects, if it is the real microphone with that serial.
fn described(listed: &[u8], node: &str, serial: &str) -> Option<String> {
    let listed = py::loads_bytes(listed).ok()?;
    for object in listed.as_array()? {
        if object.get("type")? != "PipeWire:Interface:Node" || py::str(object.get("id")?) != node {
            continue;
        }
        let props = object.get("info")?.get("props")?.as_object()?;
        let is = |name: &str, one_of: &[&str]| {
            let have = props.get(name).and_then(Value::as_str);
            have.is_some_and(|have| one_of.contains(&have))
        };
        let on = |name: &str| {
            let text = props.get(name).map_or_else(String::new, py::str);
            matches!(text.to_lowercase().as_str(), "1" | "true")
        };
        if props.get("object.serial").map(py::str).as_deref() != Some(serial)
            || !is("media.class", &["Audio/Source"])
            || !is("device.api", &["alsa", "bluez5"])
            || !props.contains_key("device.id")
            || on("node.virtual")
            || on("stream.capture.sink")
        {
            return None;
        }
        let name = ["node.description", "node.name"]
            .iter()
            .filter_map(|name| props.get(*name))
            .find(|name| py::truthy(name));
        if let Some(name) = name {
            return name.as_str().map(py::squeeze);
        }
    }
    None
}

/// The speech service on this machine: never another one, a proxy or a redirect.
struct Service {
    runtime: tokio::runtime::Runtime,
    app: std::sync::Arc<App>,
    url: Option<String>,
}

impl Service {
    fn start() -> Option<Service> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let mut service = Service {
            runtime: runtime.ok()?,
            app: App::from_process(),
            url: None,
        };
        service.url = service.find();
        Some(service)
    }

    fn find(&self) -> Option<String> {
        let port = toml_section(&self.app, "ports")["whisper"].as_i64()?;
        let host = toml_section(&self.app, "network")["loopback"].take();
        let host: IpAddr = host.as_str()?.parse().ok()?;
        let good = host.is_loopback() && (1..=65535).contains(&port);
        let at = match host {
            IpAddr::V4(host) => host.to_string(),
            IpAddr::V6(host) => format!("[{host}]"),
        };
        good.then(|| format!("http://{at}:{port}/inference"))
    }

    fn recognise(&mut self, pcm: &[u8]) -> Option<String> {
        if self.url.is_none() {
            self.url = self.find();
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
        let boundary = format!("----MiOSWhisperBoundary{:#x}", now.as_secs());
        // A read can split a sample: half of one is never sent.
        let body = form(&boundary, &pcm[..pcm.len() / SAMPLE * SAMPLE]);
        let request = http::Request::new("POST", self.url.clone()?)
            .header("Accept-Encoding", "identity")
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .header("User-Agent", "MiOS-Audio-Stream/1.0")
            .body(body)
            .timeout(12.0)
            .direct();
        let read = async {
            let reply = request.send().await.ok().filter(|r| r.status == 200)?;
            let sized = reply.header("transfer-encoding").is_none();
            let (mut body, mut pieces) = (vec![], reply.chunks());
            while body.len() < 65536 {
                match pieces.next().await {
                    Some(Ok(piece)) => body.extend(piece),
                    // Cut short: what came may still be a whole answer.
                    Some(Err(http::Error::Other(_))) if sized => break,
                    Some(Err(_)) => return None,
                    None => break,
                }
            }
            body.truncate(65536);
            Some(body)
        };
        recognised(&self.runtime.block_on(read)?)
    }
}

/// The request's form: a WAV file, and settings that make a preview and the last reading agree, in the one language of
/// the shipped model.
fn form(boundary: &str, pcm: &[u8]) -> Vec<u8> {
    let mut body = vec![];
    for (name, value) in [
        ("language", "en"),
        ("temperature", "0.0"),
        ("response_format", "json"),
    ] {
        body.extend(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
                .bytes(),
        );
    }
    body.extend(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\n\
             Content-Type: audio/wav\r\n\r\n"
        )
        .bytes(),
    );
    let size = pcm.len() as u32;
    body.extend(b"RIFF");
    body.extend((36 + size).to_le_bytes());
    body.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    body.extend(RATE.to_le_bytes());
    body.extend((SECOND as u32).to_le_bytes());
    body.extend(b"\x02\0\x10\0data");
    body.extend(size.to_le_bytes());
    body.extend(pcm);
    body.extend(format!("\r\n--{boundary}--\r\n").bytes());
    body
}

/// The words in the service's answer; None for a sound that is no speech and for text that cannot be typed.
fn recognised(body: &[u8]) -> Option<String> {
    static HIDDEN: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"[\p{C}\p{Z}--\ ]").ok());
    // A lone surrogate becomes a character that is refused.
    let answer = py::loads_with(&py::json_text(body).ok()?, '\u{ffff}', |_| Value::Null).ok()?;
    let text = py::strip(answer.get("text")?.as_str()?);
    let silent = ["", "[audio]", "[blank_audio]", "[silence]"];
    let good = !silent.contains(&fold(text).as_str()) && !HIDDEN.as_ref()?.is_match(text);
    good.then(|| text.to_owned())
}

type Jobs = (Sender<Vec<u8>>, Receiver<Option<String>>);

/// A thread that answers one piece of sound after the other. It gets ready at once, so that slow configuration does not
/// hold up the recording.
fn worker<F>(prepare: impl FnOnce() -> Option<F> + Send + 'static) -> Option<Jobs>
where
    F: FnMut(&[u8]) -> Option<String>,
{
    let (jobs, queue) = channel::<Vec<u8>>();
    let (answer, answers) = channel();
    let work = move || {
        let mut recognise = prepare();
        for pcm in queue {
            let text = recognise.as_mut().and_then(|recognise| recognise(&pcm));
            if answer.send(text).is_err() {
                return;
            }
        }
    };
    std::thread::Builder::new().spawn(work).ok()?;
    Some((jobs, answers))
}

/// The running recorder; it never outlives its session.
struct Recorder(Child, ChildStdout);

impl Recorder {
    fn start(mut command: Command) -> Option<Recorder> {
        command.stdin(Stdio::null()).stdout(Stdio::piped());
        let mut child = command.stderr(Stdio::null()).spawn().ok()?;
        let sound = child.stdout.take()?;
        Some(Recorder(child, sound))
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Dictation<'a> {
    seat: &'a mut dyn FnMut(bool) -> Option<()>,
    out: &'a mut dyn Write,
    recorder: Option<Recorder>,
    jobs: Sender<Vec<u8>>,
    answers: Receiver<Option<String>>,
    pcm: Vec<u8>,
    window: Window,
    transcript: Transcript,
    /// A piece is being recognised, until `request_deadline`; `request_end` is its end if it is a whole span.
    pending: bool,
    request_end: usize,
    request_deadline: Instant,
    last_size: usize,
    next_preview: Instant,
    offer_deadline: Instant,
    /// A whole span that was recognised, to be let go once it is typed.
    retired: usize,
    typed: bool,
    failures: u32,
}

/// How a session ended: a reason the keyboard shows, or none when it was told to end or is done.
type Ending = Option<&'static str>;

fn event(out: &mut dyn Write, state: &str, text: &str, more: Option<bool>) -> Option<()> {
    let mut event = json!({"state": state, "text": text});
    if let Some(more) = more {
        event["more"] = more.into();
    }
    writeln!(out, "{}", py::dumps(&event)).ok()?;
    out.flush().ok()
}

impl Dictation<'_> {
    fn say(&mut self, state: &str, text: &str) -> Option<()> {
        event(self.out, state, text, None)
    }

    fn offer(&mut self) -> Option<()> {
        self.offer_deadline = Instant::now() + Duration::from_secs(2);
        // Only the last commit may be "final": the keyboard stops answering after it.
        let text = self.transcript.ready.join(" ");
        let fits = text.len() + usize::from(self.transcript.spaced()) <= COMMIT_LIMIT;
        let last = self.transcript.last && fits;
        self.say(if last { "final" } else { "stable" }, &text)
    }

    /// Have the first `end` bytes recognised, or a preview of all there is. One at a time.
    fn decode(&mut self, end: usize) -> Option<()> {
        self.request_end = end;
        self.last_size = if end > 0 { end } else { self.pcm.len() };
        self.request_deadline = Instant::now() + Duration::from_secs(15);
        self.next_preview = Instant::now() + Duration::from_millis(800);
        self.pending = true;
        self.jobs.send(self.pcm[..self.last_size].to_vec()).ok()
    }

    /// On Stop only: end the recorder, then take what is left in its pipe.
    fn stop_recording(&mut self) -> Option<()> {
        let Recorder(child, sound) = self.recorder.as_mut()?;
        // SIGTERM lets the recorder write out what it holds.
        if matches!(child.try_wait(), Ok(None)) {
            // SAFETY: the child is not reaped yet, so the number is still its own.
            unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        }
        if !gone(child, Duration::from_millis(100)) {
            child.kill().ok()?;
            gone(child, Duration::from_millis(200)).then_some(())?;
        }
        (self.seat)(true)?;
        let fd = sound.as_raw_fd();
        // SAFETY: plain calls on a descriptor that `sound` keeps open.
        let room = unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            libc::fcntl(fd, libc::F_GETPIPE_SZ)
        };
        let mut left = usize::try_from(room).ok()?;
        let mut chunk = [0; 8192];
        while left > 0 {
            (self.seat)(false)?;
            let most = left.min(chunk.len());
            match sound.read(&mut chunk[..most]) {
                Ok(0) => break,
                Ok(count) => {
                    self.window.append(&mut self.pcm, &chunk[..count]);
                    left -= count;
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => return None,
            }
        }
        self.recorder = None;
        (self.seat)(true)?;
        self.pcm.len().is_multiple_of(SAMPLE).then_some(())?;
        self.window.finish(&self.pcm);
        Some(())
    }

    /// None: something failed that has no message of its own.
    fn run(&mut self, mut input: &File, label: &str) -> Option<Ending> {
        let mut heartbeat = Instant::now();
        self.next_preview = heartbeat + Duration::from_millis(800);
        let (mut commands, mut chunk) = (vec![], [0; 8192]);
        self.say("recording", label)?;
        loop {
            (self.seat)(false)?;
            // poll passes over a negative number.
            let sound = self.recorder.as_ref().map_or(-1, |r| r.1.as_raw_fd());
            let [told, heard] = readable([input.as_raw_fd(), sound], Duration::from_millis(40));
            let now = Instant::now();
            if now - heartbeat > Duration::from_secs(1) {
                return Some(None);
            }
            if told {
                match input.read(&mut chunk[..1024]).ok()? {
                    0 => return Some(None),
                    count => commands.extend(&chunk[..count]),
                }
            }
            while let Some(end) = commands.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = commands.drain(..=end).collect();
                (self.seat)(true)?;
                match &line[..end] {
                    b"keep" => heartbeat = now,
                    b"stop" if self.recorder.is_some() => {
                        self.stop_recording()?;
                        self.say("processing", "")?;
                    }
                    b"insert" if !self.transcript.ready.is_empty() => {
                        let Some((text, more)) = self.transcript.chunk() else {
                            return Some(Some("Word too long. Earlier words kept."));
                        };
                        (self.seat)(true)?;
                        event(self.out, "commit", &text, Some(more))?;
                        self.typed = true;
                        if !more {
                            return Some(None);
                        }
                        if !self.transcript.ready.is_empty() {
                            self.offer()?;
                        }
                    }
                    _ => return Some(None),
                }
            }
            if let Some(recorder) = self.recorder.as_mut().filter(|_| heard) {
                let count = recorder.1.read(&mut chunk).ok()?;
                if count == 0 {
                    return Some(Some(
                        "Microphone disconnected. Select a microphone to resume.",
                    ));
                }
                self.window.append(&mut self.pcm, &chunk[..count]);
                self.window.trim_silence(&mut self.pcm);
            }
            if let Some(ending) = self.step(now)? {
                return Some(ending);
            }
        }
    }

    /// What the sound and the recogniser ask for now. The inner None: go on.
    fn step(&mut self, now: Instant) -> Option<Option<Ending>> {
        const GO_ON: Option<Option<Ending>> = Some(None);
        let failed = |why| Some(Some(Some(why)));
        if self.pcm.len() > BACKLOG_LIMIT {
            return failed("Local recognition fell behind. Tap Mic to resume.");
        }
        if !self.transcript.ready.is_empty() {
            return match now >= self.offer_deadline {
                true => failed("Keyboard did not respond. Tap Mic to resume."),
                false => GO_ON,
            };
        }
        if self.retired > 0 {
            // Of a typed span only the need for a space is kept.
            self.window = Window::advance(&mut self.pcm, std::mem::take(&mut self.retired));
            self.transcript = Transcript {
                separate: self.typed,
                ..Default::default()
            };
            self.last_size = 0;
            if self.recorder.is_none() {
                self.window.finish(&self.pcm);
            }
        }
        if self.pending {
            if now >= self.request_deadline {
                return failed("Local recognition timed out. Tap Mic to retry.");
            }
            let text = match self.answers.try_recv() {
                Ok(text) => text,
                Err(TryRecvError::Empty) => return GO_ON,
                Err(TryRecvError::Disconnected) => None,
            };
            (self.seat)(true)?;
            self.pending = false;
            let whole = self.request_end;
            if whole == 0 && (self.recorder.is_none() || self.window.boundary > 0) {
                return GO_ON; // A whole span takes the place of this preview.
            }
            let Some(text) = text else {
                self.failures += 1;
                if self.failures >= 2 {
                    return failed("Local recognition unavailable. Tap Mic to retry.");
                }
                if whole > 0 {
                    self.decode(whole)?;
                }
                return GO_ON;
            };
            self.failures = 0;
            let Some(preview) = self.transcript.update(&text, whole > 0) else {
                return failed("Recognition changed. Earlier words kept. Tap Mic to resume.");
            };
            if whole > 0 {
                self.retired = whole;
                self.transcript.last = self.recorder.is_none() && whole == self.pcm.len();
            }
            if !self.transcript.ready.is_empty() {
                self.offer()?;
            }
            if self.recorder.is_some() {
                self.say("partial", &preview)?;
            }
            return GO_ON;
        }
        if self.window.speech == 0 {
            return match (&self.recorder, self.typed) {
                (Some(_), _) => GO_ON,
                (None, false) => failed("No speech detected"),
                (None, true) => Some(Some(None)),
            };
        }
        if self.window.boundary > 0 || self.recorder.is_none() {
            let end = match self.window.boundary {
                0 => self.pcm.len(),
                boundary => boundary.min(self.pcm.len()),
            };
            self.decode(end)?;
        } else if now >= self.next_preview && self.pcm.len() > self.last_size {
            self.decode(0)?;
        }
        GO_ON
    }
}

/// One session from `recording` to its end; a reason to show ends it as an `error` event.
fn dictate<F: FnMut(&[u8]) -> Option<String>>(
    input: &File,
    out: &mut dyn Write,
    seat: &mut dyn FnMut(bool) -> Option<()>,
    recorder: Command,
    label: &str,
    prepare: impl FnOnce() -> Option<F> + Send + 'static,
) -> Option<()> {
    let recorder = Some(Recorder::start(recorder)?);
    let (jobs, answers) = worker(prepare)?;
    let now = Instant::now();
    let mut dictation = Dictation {
        seat,
        out,
        recorder,
        jobs,
        answers,
        pcm: vec![],
        window: Window::default(),
        transcript: Transcript::default(),
        pending: false,
        request_end: 0,
        request_deadline: now,
        last_size: 0,
        next_preview: now,
        offer_deadline: now,
        retired: 0,
        typed: false,
        failures: 0,
    };
    match dictation.run(input, label)? {
        Some(why) => dictation.say("error", why),
        None => Some(()),
    }
}

/// The session the keyboard bridge asked for, with what it put into the environment.
fn from_bridge(out: &mut dyn Write) -> Option<()> {
    let set = |name| std::env::var(name).ok();
    let compositor = py::strip(&set("MIOS_OSK_COMPOSITOR_PID")?).parse().ok()?;
    let seat = set("XDG_SEAT").unwrap_or_else(|| "seat0".into());
    let named = set("DBUS_SYSTEM_BUS_ADDRESS").unwrap_or_default();
    let mut seat = Seat::open(system_bus(&named)?, compositor, seat)?;
    let (serial, label) = microphone(&set("MIOS_OSK_SOURCE")?)?;
    seat.check(true)?;
    let mut recorder = Command::new("/usr/bin/pw-record");
    recorder.args(["--raw", "--target", &serial, "--properties"]);
    recorder.arg("node.dont-reconnect=true node.dont-fallback=true node.dont-move=true");
    recorder.args(["--rate", &RATE.to_string(), "--channels", "1"]);
    recorder.args(["--format", "s16", "--latency", &format!("{FRAME_MS}ms")]);
    recorder.args(["--quality", "10", "-"]);
    // SAFETY: descriptor 0 stays open for the life of the process and is not closed here.
    let input = ManuallyDrop::new(unsafe { File::from_raw_fd(0) });
    let mut check = |refresh| seat.check(refresh);
    let prepare = || Service::start().map(|mut s| move |pcm: &[u8]| s.recognise(pcm));
    dictate(&input, out, &mut check, recorder, &label, prepare)
}

/// `mios-audio-stream dictate`: only for a desktop user's keyboard bridge, never at a terminal.
pub fn main(args: &[String]) -> i32 {
    if !matches!(args, [only] if only == "dictate") {
        eprintln!("usage: mios-audio-stream dictate");
        return 2;
    }
    if std::io::stdin().is_terminal() || own_uid() == 0 {
        return 2;
    }
    let mut out = std::io::stdout();
    if from_bridge(&mut out).is_none() {
        let why = "Check local session and microphone permission";
        let _ = event(&mut out, "error", why, None);
        return 1;
    }
    0
}

#[cfg(test)]
mod tests;
