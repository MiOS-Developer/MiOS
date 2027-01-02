// AI-hint: Root helper for sign-ins that run as the person (hyprlock, wayvnc): one question per connection, answered only for the account the kernel names and only with its right password; checks a code or relays an approval to the Portal.
// AI-related: usr/lib/mios/pam/pam_mios_approve.c, src/mios-rs/mios-runtime/src/shared/mios_sign_in.rs, usr/lib/systemd/system/mios-sign-in-helper.socket, usr/lib/systemd/system/mios-sign-in-helper@.service
//! A lock screen or VNC server running as the person can read neither PAM's root-only code file nor reach the Portal's
//! root-only socket; pam_mios_approve.so asks this helper instead, as pam_unix asks unix_chkpwd:
//!
//! - `POST /code` (service, password, code): "ok" or "no <why>";
//! - `POST /portal/approvals/open` (service, password, rhost, tty, numbers): the Portal's answer;
//! - `POST /portal/approvals/wait` (id): the Portal's answer.
//!
//! A user name the caller writes is ignored. Only `wait` is answered without the password, so nobody else learns whether
//! a code is right or opens a prompt on the owner's screens. Nothing that holds a password or a code is ever logged.
use crate::{
    shared::{mios_credentials, mios_sign_in as sign_in},
    support::{run, Outcome},
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read, Seek, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{
            fs::{DirBuilderExt, OpenOptionsExt},
            net::UnixStream,
        },
    },
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-sign-in-helper", main)];

const MAX_BODY: usize = 8192;
const MAX_HEAD: usize = 16384;
/// For the whole question to arrive, and for the Portal to answer.
const ASK: Duration = Duration::from_secs(10);

type Form = HashMap<String, String>;

struct Helper {
    /// None when they cannot be read: then every sign-in is refused.
    settings: Option<sign_in::Settings>,
    totp_dir: PathBuf,
    /// Root 0700: the last code used and the recent attempts, one file per account.
    state_dir: PathBuf,
    shadow: PathBuf,
    portal: PathBuf,
    /// What a wrong password costs, as pam_faildelay.
    delay: Duration,
}

/// One account's state file, locked while this lives.
struct State {
    file: File,
    boot: String,
    /// Time step of the last code that opened.
    last: i64,
    /// Codes and approvals are counted apart, on the boot clock.
    tries: Vec<f64>,
    asks: Vec<f64>,
}

impl State {
    fn save(&mut self) -> io::Result<()> {
        let text =
            json!({"last": self.last, "boot": self.boot, "tries": self.tries, "asks": self.asks})
                .to_string();
        self.file.rewind()?;
        self.file.set_len(0)?;
        self.file.write_all(text.as_bytes())?;
        self.file.sync_all()
    }
}

/// Whether this attempt is one too many; it counts either way.
fn limited(attempts: &mut Vec<f64>, (most, per_s): (usize, f64)) -> bool {
    // SAFETY: an all-zero timespec is valid, and the call fills in the one it is given.
    let now = unsafe {
        let mut now: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now);
        now.tv_sec as f64 + now.tv_nsec as f64 / 1e9
    };
    attempts.retain(|then| now - per_s < *then && *then <= now);
    attempts.push(now);
    attempts.len() > most
}

struct CodeFile {
    key: Vec<u8>,
    step_s: u64,
    window: i64,
    limit: (usize, f64),
}

/// RFC 4648 base32 without padding, in whole groups of eight.
fn base32(text: &str) -> Option<Vec<u8>> {
    let (mut held, mut bits, mut out) = (0u32, 0, Vec::new());
    for c in text.bytes() {
        let digit = match c {
            b'A'..=b'Z' => c - b'A',
            b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        held = held << 5 | u32::from(digit);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((held >> bits) as u8);
        }
    }
    text.len().is_multiple_of(8).then_some(out)
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state = [
        0x67452301u32,
        0xefcdab89,
        0x98badcfe,
        0x10325476,
        0xc3d2e1f0,
    ];
    let mut padded = data.to_vec();
    padded.push(0x80);
    padded.resize((data.len() + 9).next_multiple_of(64) - 8, 0);
    padded.extend((data.len() as u64 * 8).to_be_bytes());
    for block in padded.as_chunks::<64>().0 {
        let mut words = [0u32; 80];
        for (word, bytes) in words.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..80 {
            words[i] = (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (i, word) in words.into_iter().enumerate() {
            let (mix, round) = match i / 20 {
                0 => (b & c | !b & d, 0x5a827999),
                1 => (b ^ c ^ d, 0x6ed9eba1),
                2 => (b & c | b & d | c & d, 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6u32),
            };
            let next = [a.rotate_left(5), mix, e, round, word];
            let next = next.into_iter().fold(0, u32::wrapping_add);
            (a, b, c, d, e) = (next, a, b.rotate_left(30), c, d);
        }
        for (sum, value) in state.iter_mut().zip([a, b, c, d, e]) {
            *sum = sum.wrapping_add(value);
        }
    }
    let mut out = [0; 20];
    for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *bytes = word.to_be_bytes();
    }
    out
}

/// The six digits of RFC 6238 (HMAC-SHA-1) for one time step.
fn code_at(key: &[u8], counter: i64) -> u32 {
    let mut block = [0; 64];
    if key.len() > block.len() {
        block[..20].copy_from_slice(&sha1(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let keyed = |pad: u8, text: &[u8]| sha1(&[&block.map(|b| b ^ pad), text].concat());
    let mac = keyed(0x5c, &keyed(0x36, &counter.to_be_bytes()));
    let at = usize::from(mac[19] & 15);
    let word = u32::from_be_bytes([mac[at], mac[at + 1], mac[at + 2], mac[at + 3]]);
    (word & 0x7fff_ffff) % 1_000_000
}

impl Helper {
    /// The account's state, with the attempts of an earlier boot dropped: the boot clock starts again.
    fn state(&self, name: &str) -> Outcome<State> {
        let mut dir = fs::DirBuilder::new();
        dir.recursive(true).mode(0o700).create(&self.state_dir)?;
        let mut file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.state_dir.join(format!("{name}.json")))?;
        file.lock()?;
        let mut raw = Vec::new();
        file.read_to_end(&mut raw)?;
        let data: Value = serde_json::from_slice(&raw).unwrap_or_default();
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
        let boot = boot.trim().to_owned();
        let recent = |key: &str| match data[key].as_array() {
            Some(times) if data["boot"] == *boot => {
                times.iter().filter_map(Value::as_f64).collect()
            }
            _ => Vec::new(),
        };
        let last = match &data["last"] {
            Value::Null => -1,
            last => last
                .as_i64()
                .ok_or("the last code used is not a time step")?,
        };
        let (tries, asks) = (recent("tries"), recent("asks"));
        Ok(State {
            file,
            boot,
            last,
            tries,
            asks,
        })
    }

    /// PAM's code file of the account; None when there is none this helper can use.
    fn code_file(&self, name: &str) -> Option<CodeFile> {
        let mut options = File::options();
        let options = options.read(true).custom_flags(libc::O_NOFOLLOW);
        let text = io::read_to_string(options.open(self.totp_dir.join(name)).ok()?).ok()?;
        let mut lines = text.lines();
        let secret = lines.next().filter(|s| (16..=128).contains(&s.len()))?;
        let mut found = CodeFile {
            key: base32(secret)?,
            step_s: 30,
            window: 3,
            limit: (3, 30.0),
        };
        for line in lines {
            // PAM's module writes the recent attempts after the two numbers of RATE_LIMIT.
            match line.split(' ').collect::<Vec<_>>()[..] {
                ["\"", "STEP_SIZE", step] => found.step_s = step.parse().unwrap_or(30).max(1),
                ["\"", "WINDOW_SIZE", window] => {
                    found.window = window.parse::<u32>().map_or(3, i64::from)
                }
                ["\"", "RATE_LIMIT", most, per_s, ..] => {
                    if let (Ok(most), Ok(per_s)) = (most.parse(), per_s.parse::<u32>()) {
                        found.limit = (most, per_s.into());
                    }
                }
                _ => {}
            }
        }
        Some(found)
    }

    /// The account's own password, as unix_chkpwd checks it; a wrong one costs time.
    fn password_ok(&self, name: &str, password: &str) -> bool {
        let shadow = fs::read(&self.shadow).unwrap_or_default();
        let shadow = String::from_utf8_lossy(&shadow);
        let mut rows = shadow.lines().map(|row| row.split(':').collect::<Vec<_>>());
        let row = rows.find(|row| row[0] == name && row.len() > 2);
        let ok = !password.is_empty()
            && row.is_some_and(|row| mios_credentials::crypt_accepts(password, row[1]));
        if !ok {
            std::thread::sleep(self.delay);
        }
        ok
    }

    /// The password first: without it nothing says whether a code is right. A code opens once.
    fn check_code(&self, name: &str, password: &str, code: &str) -> Outcome<&'static str> {
        let Some(found) = self.code_file(name) else {
            return Ok("no code app set up for this account here");
        };
        let mut state = self.state(name)?;
        let said = if limited(&mut state.tries, found.limit) {
            "no too many attempts; wait a little"
        } else if !self.password_ok(name, password) {
            "no wrong password"
        } else {
            let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
            let digits = code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit());
            match code.parse::<u32>() {
                Ok(code) if digits => {
                    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
                    let (step, half) = ((now / found.step_s) as i64, found.window / 2);
                    // Comparing two integers takes the same time wherever they differ.
                    match (step - half..=step + half).find(|at| code_at(&found.key, *at) == code) {
                        None => "no wrong code",
                        Some(at) if at <= state.last => "no that code was used already",
                        Some(at) => {
                            state.last = at;
                            "ok"
                        }
                    }
                }
                _ => "no not a code",
            }
        };
        state.save()?;
        Ok(said)
    }

    fn answer(&self, uid: u32, path: &str, form: &Form) -> Outcome<String> {
        let get = |key: &str| form.get(key).map_or("", String::as_str);
        let Some(name) = account(uid) else {
            return Ok("refused no account".into());
        };
        if uid < 1000 {
            return Ok("refused not a person's account".into());
        }
        let or = |said: String, none: &str| if said.is_empty() { none.into() } else { said };
        if path == "/portal/approvals/wait" {
            let id = get("id");
            let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
            if !(16..=64).contains(&id.len()) || !id.bytes().all(plain) {
                return Ok("refused not a request".into());
            }
            let timeout = self.settings.as_ref().map_or(0, |s| s.approval_timeout_s);
            let wait = ASK + Duration::from_secs(timeout.unsigned_abs());
            let said = sign_in::ask_portal(&self.portal, path, &[("id", id)], wait);
            return Ok(or(said, "unavailable"));
        }
        let service = get("service");
        let serves = |s: &&sign_in::Settings| {
            s.mode != "off" && s.pam_services().any(|x| x.as_person && x.name == service)
        };
        let Some(settings) = self.settings.as_ref().filter(serves) else {
            return Ok("refused not a sign-in of yours that the helper serves".into());
        };
        match path {
            "/code" => Ok(self.check_code(&name, get("password"), get("code"))?.into()),
            "/portal/approvals/open" => {
                let most = settings.approval_max_pending as usize * 2;
                let mut state = self.state(&name)?;
                let over = limited(&mut state.asks, (most, settings.approval_timeout_s as f64));
                state.save()?;
                drop(state);
                if over {
                    return Ok("refused too many sign-ins are waiting".into());
                }
                if !self.password_ok(&name, get("password")) {
                    return Ok("refused wrong password".into());
                }
                let asked = [
                    ("user", name.as_str()),
                    ("service", service),
                    ("rhost", get("rhost")),
                    ("tty", get("tty")),
                    ("numbers", if get("numbers") == "0" { "0" } else { "1" }),
                ];
                let said = sign_in::ask_portal(&self.portal, path, &asked, ASK);
                Ok(or(said, "refused the Portal does not answer"))
            }
            _ => Ok("refused nothing asked".into()),
        }
    }

    /// Answer the one question on this connection.
    fn serve(&self, mut conn: &UnixStream) -> Outcome<()> {
        let uid = peer(conn)?;
        let mut text = match read_request(conn, ASK) {
            Some((path, form)) => self.answer(uid, &path, &form)?,
            None => "refused not understood".into(),
        };
        text.push('\n');
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close";
        conn.set_write_timeout(Some(ASK))?;
        let reply = format!("{head}\r\nContent-Length: {}\r\n\r\n{text}", text.len());
        Ok(conn.write_all(reply.as_bytes())?)
    }
}

/// getent rather than getpwuid: a static binary has no NSS modules.
fn account(uid: u32) -> Option<String> {
    let uid = uid.to_string();
    let done = run(&["getent", "passwd", "--", &uid], Some(b""), Some(ASK)).ok()?;
    let row = String::from_utf8(done.stdout).ok()?;
    let mut fields = row.split(':');
    let name = fields.next().filter(|name| !name.is_empty())?;
    (done.code == 0 && fields.nth(1) == Some(&uid)).then(|| name.to_owned())
}

/// The uid the kernel names for the other end.
fn peer(conn: &UnixStream) -> io::Result<u32> {
    let mut size = size_of::<libc::ucred>() as libc::socklen_t;
    let mut who = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let (level, option) = (libc::SOL_SOCKET, libc::SO_PEERCRED);
    let to = (&raw mut who).cast();
    // SAFETY: `to` and `size` describe `who`, and the descriptor is open.
    if unsafe { libc::getsockopt(conn.as_raw_fd(), level, option, to, &mut size) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(who.uid)
}

/// (path, form) of one HTTP POST that arrived whole within `wait`. One deadline for all of it: a caller that sends a byte
/// now and then must not keep one of the socket's few connections (MaxConnections) from a lock screen.
fn read_request(mut conn: &UnixStream, wait: Duration) -> Option<(String, Form)> {
    let deadline = Instant::now() + wait;
    // Time limits hold on a blocking socket only, and what started this may have passed on another kind.
    conn.set_nonblocking(false).ok()?;
    let mut raw = Vec::new();
    let mut more = |raw: &mut Vec<u8>| {
        let left = deadline.checked_duration_since(Instant::now())?;
        let left = Some(left).filter(|left| !left.is_zero())?;
        conn.set_read_timeout(Some(left)).ok()?;
        let mut chunk = [0; 4096];
        let size = conn.read(&mut chunk).ok().filter(|size| *size > 0)?;
        raw.extend_from_slice(&chunk[..size]);
        Some(())
    };
    let end = loop {
        if let Some(end) = raw.windows(4).position(|four| four == b"\r\n\r\n") {
            break end;
        }
        if raw.len() > MAX_HEAD {
            return None;
        }
        more(&mut raw)?;
    };
    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let ["POST", path, _] = lines.next()?.split(' ').collect::<Vec<_>>()[..] else {
        return None;
    };
    let mut length = 0;
    for (key, value) in lines.filter_map(|line| line.split_once(':')) {
        let value = value.trim();
        let digits = !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
        if digits && key.trim().eq_ignore_ascii_case("content-length") {
            length = value.parse().unwrap_or(usize::MAX);
        }
    }
    if length > MAX_BODY {
        return None;
    }
    let body = end + 4..end + 4 + length;
    while raw.len() < body.end {
        more(&mut raw)?;
    }
    let pairs = raw[body].split(|b| *b == b'&').filter(|p| !p.is_empty());
    let form = pairs.map(|pair| {
        let mut sides = pair.splitn(2, |b| *b == b'=').map(unquote);
        let mut side = || sides.next().unwrap_or_default();
        (side(), side())
    });
    Some((path.to_owned(), form.collect()))
}

/// One name or value of an application/x-www-form-urlencoded body.
fn unquote(text: &[u8]) -> String {
    let mut out = Vec::with_capacity(text.len());
    let mut at = 0;
    while let Some(byte) = text.get(at) {
        let digit = |i: usize| char::from(*text.get(at + i)?).to_digit(16);
        let (byte, size) = match (byte, digit(1), digit(2)) {
            (b'%', Some(high), Some(low)) => ((high << 4 | low) as u8, 3),
            (b'+', ..) => (b' ', 1),
            _ => (*byte, 1),
        };
        out.push(byte);
        at += size;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn main(_args: &[String]) -> i32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        eprintln!(
            "mios-sign-in-helper: only systemd starts it, as root (mios-sign-in-helper.socket)"
        );
        return 1;
    }
    let helper = Helper {
        settings: mios_credentials::base_view()
            .and_then(|data| sign_in::settings(&data))
            .ok(),
        totp_dir: sign_in::TOTP_DIR.into(),
        state_dir: "/var/lib/mios/sign-in-helper".into(),
        shadow: "/etc/shadow".into(),
        portal: sign_in::SOCKET.into(),
        delay: Duration::from_secs(2),
    };
    let conn = io::stdin().as_fd().try_clone_to_owned();
    match conn
        .map_err(Into::into)
        .and_then(|conn| helper.serve(&conn.into()))
    {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("mios-sign-in-helper: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        net::Shutdown,
        os::unix::{fs::PermissionsExt, net::UnixListener},
    };

    const SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    /// An account every machine has, above the system accounts, so the tests also run as root.
    const NOBODY: u32 = 65534;
    /// Python's hash of "right horse".
    const HASH: &str = "$6$J73vCYf0Oafe5RET$DxAXeinFJab2aRI6OHEcNXLYyvKpFIzp0iHXDmcXkXsjL5yELnbiqRYTNRVFr7xpivKU4P3MvHSzlns/RULEt1";

    fn settings(mode: &str, services: &str) -> Option<sign_in::Settings> {
        let text = format!(
            "[security.sign_in]\nmode = '{mode}'\nservices = [{services}]\nmethods = ['totp', 'approval']\n\
             ssh_password = false\napproval_timeout_s = 60\napproval_max_pending = 1\n\
             approval_without_number = true\nnotify_connections = true\n\
             totp = {{ digits = 6, period_s = 30, window = 1 }}\n\
             fido2 = {{ origin = 'pam://mios', user_presence = true, pin = false }}"
        );
        Some(sign_in::settings(&text.parse().unwrap()).unwrap())
    }

    /// Every expected answer is what the Python gave for the same question.
    #[test]
    fn answers_only_the_kernels_account_its_own_services_and_its_password() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |name: &str| tmp.path().join(name);
        let limit = |most: u32| {
            // Long steps: the codes below stay right for the whole test.
            let text = format!(
                "{SECRET}\n\" TOTP_AUTH\n\" STEP_SIZE 3000\n\" WINDOW_SIZE 3\n\" DISALLOW_REUSE\n\" RATE_LIMIT {most} 30 1 2\n"
            );
            fs::write(at("totp/nobody"), text).unwrap();
        };
        fs::create_dir(at("totp")).unwrap();
        limit(100);
        fs::write(at("shadow"), format!("root:!:1:::\nnobody:{HASH}:1:::\n")).unwrap();
        let mut helper = Helper {
            settings: settings("on", "'login', 'hyprlock', 'wayvnc'"),
            totp_dir: at("totp"),
            state_dir: at("state"),
            shadow: at("shadow"),
            portal: at("portal"),
            delay: Duration::ZERO,
        };
        let ask = |helper: &Helper, uid: u32, path: &str, form: &str| {
            let (mut caller, conn) = UnixStream::pair().unwrap();
            let size = form.len();
            write!(
                caller,
                "POST {path} HTTP/1.1\r\nContent-Length: {size}\r\n\r\n{form}"
            )
            .unwrap();
            let (path, form) = read_request(&conn, ASK).unwrap();
            helper.answer(uid, &path, &form).unwrap()
        };
        let code = |back: i64| {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            let step = now.as_secs() as i64 / 3000 - back;
            format!("{:06}", code_at(&base32(SECRET).unwrap(), step))
        };
        let (now, before) = (code(0), code(1));
        let wrong = if now == "000000" { "111111" } else { "000000" };
        let person = "service=hyprlock&password=right+hors%65";
        let not_served = "refused not a sign-in of yours that the helper serves";
        let open = "/portal/approvals/open";
        let wait = "/portal/approvals/wait";
        for (uid, path, form, said) in [
            (
                0,
                "/code",
                format!("{person}&code={now}"),
                "refused not a person's account",
            ),
            (4_000_000_000, "/code", person.into(), "refused no account"),
            (
                NOBODY,
                "/code",
                format!("service=login&password=right+horse&code={now}"),
                not_served,
            ),
            (NOBODY, "/code", String::new(), not_served),
            (NOBODY, "/x", person.into(), "refused nothing asked"),
            (
                NOBODY,
                "/code",
                format!("service=hyprlock&password=x&code={now}"),
                "no wrong password",
            ),
            (
                NOBODY,
                "/code",
                format!("service=hyprlock&password&code={now}"),
                "no wrong password",
            ),
            (
                NOBODY,
                "/code",
                format!("{person}&code=12"),
                "no not a code",
            ),
            (
                NOBODY,
                "/code",
                format!("{person}&code=%2B12345"),
                "no not a code",
            ),
            (
                NOBODY,
                "/code",
                format!("{person}&code={wrong}"),
                "no wrong code",
            ),
            (
                NOBODY,
                "/code",
                format!("{person}&code={}+{}", &now[..3], &now[3..]),
                "ok",
            ),
            (
                NOBODY,
                "/code",
                format!("service=login&{person}&code={now}"),
                "no that code was used already",
            ),
            (
                NOBODY,
                "/code",
                format!("{person}&code={before}"),
                "no that code was used already",
            ),
            (NOBODY, wait, "id=..%2Fx".into(), "refused not a request"),
            (
                NOBODY,
                wait,
                "id=abcdefghijklmnopqrstuvwx".into(),
                "unavailable",
            ),
            (
                NOBODY,
                open,
                "service=wayvnc&password=x".into(),
                "refused wrong password",
            ),
            (
                NOBODY,
                open,
                person.into(),
                "refused the Portal does not answer",
            ),
            (
                NOBODY,
                open,
                person.into(),
                "refused too many sign-ins are waiting",
            ),
        ] {
            assert_eq!(ask(&helper, uid, path, &form), said, "{uid} {path} {form}");
        }
        let mode = |name: &str| fs::metadata(at(name)).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode("state"), mode("state/nobody.json")), (0o700, 0o600));

        // Attempts of this boot count, those of an earlier one do not; the last code used stays either way.
        limit(3);
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
        let file = at("state/nobody.json");
        let kept = i64::MAX;
        fs::write(
            &file,
            format!(r#"{{"last": {kept}, "boot": "old", "tries": [1.5, 1.5, 1.5]}}"#),
        )
        .unwrap();
        let right = format!("{person}&code={}", code(0));
        assert_eq!(
            ask(&helper, NOBODY, "/code", &right),
            "no that code was used already"
        );
        for _ in 0..2 {
            assert_eq!(
                ask(&helper, NOBODY, "/code", "service=hyprlock"),
                "no wrong password"
            );
        }
        assert_eq!(
            ask(&helper, NOBODY, "/code", &right),
            "no too many attempts; wait a little"
        );
        let state: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            (&state["last"], &state["boot"]),
            (&json!(kept), &json!(boot.trim()))
        );
        assert_eq!(state["tries"].as_array().map(Vec::len), Some(4));

        // A state file that is a link is never followed, and no code file or no settings is a no.
        fs::rename(&file, at("elsewhere")).unwrap();
        std::os::unix::fs::symlink(at("elsewhere"), &file).unwrap();
        assert!(helper.check_code("nobody", "right horse", &now).is_err());
        fs::remove_file(&file).unwrap();

        // The state is locked from reading to saving: of several askers at once, one opens.
        let right_now = code(0);
        let said = std::thread::scope(|scope| {
            let ask = || helper.check_code("nobody", "right horse", &right_now);
            let askers = [(); 3].map(|()| scope.spawn(move || ask().unwrap()));
            askers.map(|asker| asker.join().unwrap())
        });
        assert_eq!(said.iter().filter(|said| **said == "ok").count(), 1);

        let portal = UnixListener::bind(at("portal")).unwrap();
        let asked = std::thread::spawn(move || {
            let (mut conn, _) = portal.accept().unwrap();
            let (path, form) = read_request(&conn, ASK).unwrap();
            conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nok x 7")
                .unwrap();
            (path, form)
        });
        let form = format!("{person}&user=root&numbers=0&rhost=192.0.2.9");
        assert_eq!(ask(&helper, NOBODY, open, &form), "ok x 7");
        let sent = [
            ("user", "nobody"),
            ("service", "hyprlock"),
            ("rhost", "192.0.2.9"),
            ("tty", ""),
            ("numbers", "0"),
        ];
        let sent = sent.map(|(key, value)| (key.to_owned(), value.to_owned()));
        assert_eq!(asked.join().unwrap(), (open.into(), Form::from(sent)));

        fs::remove_file(at("totp/nobody")).unwrap();
        let none = "no code app set up for this account here";
        assert_eq!(ask(&helper, NOBODY, "/code", &right), none);
        for other in [
            None,
            settings("off", "'hyprlock'"),
            settings("on", "'login'"),
        ] {
            helper.settings = other;
            assert_eq!(ask(&helper, NOBODY, "/code", &right), not_served);
        }
    }

    #[test]
    fn codes_and_requests_match_python_and_a_trickle_is_cut_off() {
        // RFC 6238's vectors, then a key longer than SHA-1's block.
        let key = base32(SECRET).unwrap();
        for (at, code) in [(59, 287082), (1111111109, 81804), (20000000000, 353130)] {
            assert_eq!(code_at(&key, at / 30), code);
        }
        assert_eq!(code_at(&base32(&"A".repeat(128)).unwrap(), 1), 841654);
        assert!(base32("ABCDEFGHABCDEFGHA").is_none());

        let helper = Helper {
            settings: None,
            totp_dir: PathBuf::new(),
            state_dir: PathBuf::new(),
            shadow: PathBuf::new(),
            portal: PathBuf::new(),
            delay: Duration::ZERO,
        };
        let long = format!("POST /x HTTP/1.1\r\nX: {}", "x".repeat(21000));
        let huge = format!(
            "POST /x HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            "9".repeat(40)
        );
        for raw in [
            "",
            "GET / HTTP/1.1\r\n\r\n",
            "POST /x\r\n\r\n",
            "POST /x HTTP/1.1\r\nContent-Length: 8193\r\n\r\n",
            "POST /x HTTP/1.1\r\nContent-Length: 9\r\n\r\nab",
            &long,
            &huge,
        ] {
            let (mut caller, conn) = UnixStream::pair().unwrap();
            caller.write_all(raw.as_bytes()).unwrap();
            caller.shutdown(Shutdown::Write).unwrap();
            helper.serve(&conn).unwrap();
            let mut got = [0; 400];
            let size = caller.read(&mut got).unwrap();
            assert_eq!(
                String::from_utf8_lossy(&got[..size]),
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\
                 Content-Length: 23\r\n\r\nrefused not understood\n",
                "{raw:.60}"
            );
        }
        let (mut caller, conn) = UnixStream::pair().unwrap();
        let trickle = std::thread::spawn(move || {
            while caller.write_all(b"X").is_ok() {
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        conn.set_nonblocking(true).unwrap();
        let started = Instant::now();
        assert!(read_request(&conn, Duration::from_millis(300)).is_none());
        assert!((300..2000).contains(&started.elapsed().as_millis()));
        drop(conn);
        trickle.join().unwrap();
    }
}
