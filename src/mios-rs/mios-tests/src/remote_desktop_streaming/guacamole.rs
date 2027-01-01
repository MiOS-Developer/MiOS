// AI-hint: Opt-in checks of the patched Guacamole server (guacd) against a stand-in for MiOS's private VNC desktop: sign-in inside a verified TLS connection, resizing, and what a browser gets when the picture stops.
// AI-related: tools/patches/guacamole/README.md, tools/patches/guacamole/guacamole-vnc-x509.patch, tools/patches/guacamole/mios-libvnc-x509-plain.patch
use super::stage::*;
use rustls::{
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
    ServerConfig, ServerConnection, StreamOwned,
};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    os::fd::AsRawFd,
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const SECONDS: fn(u64) -> Option<Duration> = |n| Some(Duration::from_secs(n));
const SCREEN: u32 = 37;
const DESKTOP: [u16; 2] = [440, 832];
const VIEWPORT: [u16; 2] = [800, 600];
const RESIZED: i32 = -308;

/// What the desktop does once the browser asks for its first picture.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Resize,
    RefuseResize,
    /// The browser scales the picture, whose encoding may have to be raw, and the pointer is moved so many times, seconds apart.
    Fit {
        raw: bool,
        moves: usize,
        apart: u64,
    },
    UnknownEncoding,
    Reset,
    Close,
}
use Way::*;
/// What the desktop saw.
#[derive(Debug, Default, PartialEq)]
struct Seen {
    sign_in: Option<[String; 2]>,
    sizes: Vec<[u16; 2]>,
    pointer: usize,
    /// Asked for the desktop's own size after a picture.
    asked_again: bool,
}

/// The 16-bit numbers in network order.
fn shorts(numbers: &[u16]) -> Vec<u8> {
    numbers.iter().flat_map(|n| n.to_be_bytes()).collect()
}
/// A rectangle that tells the desktop's size, and why.
fn size([w, h]: [u16; 2], reason: u16, status: u16) -> Vec<u8> {
    let screen = [
        &[1, 0, 0, 0][..],
        &SCREEN.to_be_bytes(),
        &shorts(&[0, 0, w, h, 0, 0]),
    ]
    .concat();
    [
        shorts(&[reason, status, w, h]),
        RESIZED.to_be_bytes().into(),
        screen,
    ]
    .concat()
}
/// The whole desktop as a raw picture; two colours, so that it is not sent on as a plain fill.
fn picture(bytes: usize, change: u8) -> Vec<u8> {
    let pair = [
        &[0x2a, 0x60, 0x9c, 0][..bytes],
        &[0x3c, 0x89, 0x2e, 0][..bytes],
    ]
    .concat();
    let row: Vec<u8> = pair.iter().map(|part| part ^ change).collect();
    let pixels = row.repeat(usize::from(DESKTOP[0]) / 2 * usize::from(DESKTOP[1]));
    [shorts(&[0, 0, DESKTOP[0], DESKTOP[1], 0, 0]), pixels].concat()
}
/// An update of so many rectangles.
fn update(rectangles: &[Vec<u8>]) -> Vec<u8> {
    [shorts(&[0, rectangles.len() as u16]), rectangles.concat()].concat()
}
fn read<const N: usize>(from: &mut impl Read) -> Res<[u8; N]> {
    let mut bytes = [0; N];
    from.read_exact(&mut bytes)?;
    Ok(bytes)
}
fn short(bytes: &[u8]) -> u16 {
    u16::from_be_bytes([bytes[0], bytes[1]])
}

/// The private desktop: VNC with X.509 and a user name, as `rfbproto` describes it.
fn desktop(mut peer: TcpStream, tls: Arc<ServerConfig>, way: Way, seen: &Mutex<Seen>) -> Res<()> {
    peer.set_read_timeout(SECONDS(
        8 + if let Fit { apart, .. } = way {
            apart
        } else {
            0
        },
    ))?;
    peer.write_all(b"RFB 003.008\n")?;
    assert_eq!(&read::<12>(&mut peer)?, b"RFB 003.008\n");
    peer.write_all(&[1, 19])?;
    assert_eq!(read(&mut peer)?, [19]);
    peer.write_all(&[0, 2])?;
    assert_eq!(read(&mut peer)?, [0, 2]);
    peer.write_all(&[&[0, 2][..], &259u32.to_be_bytes(), &262u32.to_be_bytes()].concat())?;
    assert_eq!(read(&mut peer)?, 262u32.to_be_bytes());
    peer.write_all(&[1])?;
    let mut peer = StreamOwned::new(ServerConnection::new(tls)?, peer);
    let lengths: [u8; 8] = read(&mut peer)?;
    let mut word = |length: &[u8]| -> Res<String> {
        let mut word = vec![0; u32::from_be_bytes(length.try_into()?) as usize];
        peer.read_exact(&mut word)?;
        Ok(String::from_utf8(word)?)
    };
    lock(seen).sign_in = Some([word(&lengths[..4])?, word(&lengths[4..])?]);
    peer.write_all(&[0; 4])?;
    read::<1>(&mut peer)?;
    let name = b"Private MiOS integration fixture";
    let pixel = [
        &[32, 24, 0, 1][..],
        &shorts(&[255, 255, 255]),
        &[16, 8, 0, 0, 0, 0],
    ]
    .concat();
    peer.write_all(
        &[
            &shorts(&DESKTOP)[..],
            &pixel,
            &(name.len() as u32).to_be_bytes(),
            name,
        ]
        .concat(),
    )?;
    let (mut bytes, mut started, mut pictured) = (4, false, false);
    loop {
        let mut kind = [0];
        if pictured && !matches!(peer.read(&mut kind), Ok(1)) {
            return Ok(()); // The browser left.
        } else if !pictured {
            kind = read(&mut peer)?;
        }
        match kind[0] {
            0 => bytes = usize::from(read::<19>(&mut peer)?[3] / 8),
            2 => {
                let count = short(&read::<3>(&mut peer)?[1..]);
                let kinds = (0..count).map(|_| Ok(i32::from_be_bytes(read(&mut peer)?)));
                // The negative ones are no encodings of a picture.
                let kinds: Vec<i32> = kinds
                    .collect::<Res<Vec<_>>>()?
                    .into_iter()
                    .filter(|kind| *kind >= 0)
                    .collect();
                assert!(
                    !matches!(way, Fit { raw: true, .. }) || kinds == [0],
                    "{kinds:?}"
                );
            }
            3 => {
                let asked: [u8; 9] = read(&mut peer)?;
                if pictured
                    && asked[..] == [&[1][..], &shorts(&[0, 0, DESKTOP[0], DESKTOP[1]])].concat()
                {
                    lock(seen).asked_again = true;
                }
                if std::mem::replace(&mut started, true) {
                    continue;
                }
                match way {
                    Resize | RefuseResize => peer.write_all(&update(&[size(DESKTOP, 0, 0)]))?,
                    Fit { .. } => {
                        peer.write_all(&update(&[size(DESKTOP, 0, 0), picture(bytes, 0)]))?;
                        pictured = true;
                    }
                    UnknownEncoding => {
                        let rectangle =
                            [shorts(&[0, 0, 1, 1]), 12345i32.to_be_bytes().into()].concat();
                        peer.write_all(&update(&[rectangle]))?;
                        // It ends the connection itself.
                        let _ = peer.read(&mut [0; 64]);
                        return Ok(());
                    }
                    // In the middle of an update.
                    Reset | Close => {
                        peer.write_all(&[0])?;
                        if way == Close {
                            peer.conn.send_close_notify();
                            peer.flush()?;
                            peer.sock.shutdown(Shutdown::Write)?;
                            let _ = peer.sock.read(&mut [0; 64]);
                            return Ok(());
                        }
                        thread::sleep(Duration::from_millis(100));
                        let now = libc::linger {
                            l_onoff: 1,
                            l_linger: 0,
                        };
                        let (of, size) = ((&raw const now).cast(), size_of_val(&now) as _);
                        // SAFETY: the option and its size are those of a `linger`.
                        let set = unsafe {
                            libc::setsockopt(
                                peer.sock.as_raw_fd(),
                                libc::SOL_SOCKET,
                                libc::SO_LINGER,
                                of,
                                size,
                            )
                        };
                        assert_eq!(set, 0);
                        return Ok(());
                    }
                }
            }
            5 => {
                let at: [u8; 5] = read(&mut peer)?;
                let Fit { moves, .. } = way else {
                    panic!("nobody moved the pointer")
                };
                let next = lock(seen).pointer + 1;
                if next <= moves && at[..] == [&[1][..], &shorts(&[72 + next as u16, 137])].concat()
                {
                    peer.write_all(&update(&[picture(bytes, (next * 21 % 127 + 1) as u8)]))?;
                    lock(seen).pointer = next;
                }
            }
            251 => {
                assert!(!matches!(way, Fit { .. }), "it asked for another size");
                let asked: [u8; 23] = read(&mut peer)?;
                let new = [short(&asked[1..]), short(&asked[3..])];
                let whole = [
                    &SCREEN.to_be_bytes()[..],
                    &shorts(&[0, 0, new[0], new[1], 0, 0]),
                ]
                .concat();
                assert_eq!(
                    (asked[5], &asked[7..]),
                    (1, &whole[..]),
                    "one screen, the desktop's own"
                );
                lock(seen).sizes.push(new);
                if way == Resize {
                    peer.write_all(&update(&[size(new, 1, 0)]))?;
                    return Ok(());
                }
                // A refusal tells the size that was asked for; the picture keeps its own.
                peer.write_all(&update(&[size(new, 1, 3), picture(bytes, 0)]))?;
                pictured = true;
            }
            other => panic!("unexpected message {other}"),
        }
    }
}

/// A browser's connection to guacd.
struct Browser(BufReader<TcpStream>);
impl Browser {
    fn send(&mut self, words: &[&str]) -> Res<()> {
        let words: Vec<String> = words
            .iter()
            .map(|word| format!("{}.{word}", word.len()))
            .collect();
        Ok(self
            .0
            .get_mut()
            .write_all(format!("{};", words.join(",")).as_bytes())?)
    }
    fn next(&mut self) -> Res<Vec<String>> {
        let mut words = vec![];
        loop {
            let mut length = vec![];
            self.0.read_until(b'.', &mut length)?;
            let length = String::from_utf8(length)?;
            let mut word = vec![0; length.strip_suffix('.').ok_or("guacd left")?.parse()?];
            self.0.read_exact(&mut word)?;
            words.push(String::from_utf8(word)?);
            if read(&mut self.0)? == *b";" {
                return Ok(words);
            }
        }
    }
    /// The words after `name`, skipping other instructions; an error is one unless it is asked for.
    fn until(&mut self, name: &str) -> Res<Vec<String>> {
        loop {
            let mut words = self.next()?;
            match words.remove(0) {
                found if found == name => return Ok(words),
                found if found == "error" => return Err(format!("{words:?}").into()),
                _ => {}
            }
        }
    }
    /// Reads whole pictures of the desktop until the pointer was moved often enough and each move changed it.
    fn watch(&mut self, moves: usize, apart: u64, seen: &Mutex<Seen>) -> Res<()> {
        let (mut parts, mut last) = (HashMap::<String, (bool, String)>::new(), None);
        let (mut sent, mut done, mut first) = (0, 0, Instant::now());
        loop {
            let words = self.next()?;
            let words: Vec<&str> = words.iter().map(String::as_str).collect();
            match words[..] {
                ["error" | "disconnect", ..] => return Err(format!("{words:?}").into()),
                ["sync", at, ..] => {
                    self.send(&["sync", at])?;
                    if last.is_some() && sent == done && done < moves {
                        thread::sleep(Duration::from_secs(apart));
                        sent += 1;
                        self.send(&["mouse", &(72 + sent).to_string(), "137", "1"])?;
                    }
                }
                ["img", stream, _, "0", kind @ ("image/png" | "image/jpeg"), ..] => {
                    if kind == "image/png" || sent > done {
                        parts.insert(stream.into(), (kind == "image/png", String::new()));
                    }
                }
                ["blob", stream, data] => {
                    if let Some((_, part)) = parts.get_mut(stream) {
                        part.push_str(data);
                    }
                }
                ["end", stream] => {
                    let Some((png, data)) = parts.remove(stream) else {
                        continue;
                    };
                    assert!(
                        data.starts_with(if png { "iVBORw0KGgo" } else { "/9j/" }),
                        "{stream}: no picture"
                    );
                    if last.is_none() {
                        first = Instant::now();
                    } else if sent == done
                        || lock(seen).pointer < sent
                        || last.as_ref() == Some(&data)
                    {
                        continue;
                    } else {
                        done += 1;
                    }
                    last = Some(data);
                    if done == moves {
                        assert!(first.elapsed().as_secs() >= apart * moves as u64);
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
    }
}

/// Signs in through guacd as a browser with an 800 by 600 view does.
fn sign_in(guacd: &str, port: u16, way: Way) -> Res<Browser> {
    let guacd = TcpStream::connect(guacd)?;
    guacd.set_read_timeout(SECONDS(30))?;
    let mut browser = Browser(BufReader::new(guacd));
    browser.send(&["select", "vnc"])?;
    let wanted = browser.until("args")?;
    let port = port.to_string();
    let mut values = HashMap::from([
        ("hostname", "127.0.0.1"),
        ("port", &port),
        ("username", "dummy-user"),
    ]);
    if let Fit { raw, .. } = way {
        values.insert("disable-display-resize", "true");
        values.extend(raw.then_some(("encodings", "raw")));
    }
    for words in [
        &["size", "800", "600", "96"][..],
        &["audio"],
        &["video"],
        &["image", "image/png"],
    ] {
        browser.send(words)?;
    }
    let own = wanted[1..]
        .iter()
        .map(|name| values.get(name.as_str()).copied().unwrap_or_default());
    browser.send(
        &["connect", &wanted[0]]
            .into_iter()
            .chain(own)
            .collect::<Vec<_>>(),
    )?;
    assert_eq!(
        browser.until("required")?,
        ["password"],
        "a password that is not set is asked for"
    );
    browser.send(&["argv", "0", "text/plain", "password"])?;
    browser.send(&["blob", "0", "ZHVtbXktcGFzc3dvcmQ="])?;
    browser.send(&["end", "0"])?;
    Ok(browser)
}
fn through_guacd(
    guacd: &str,
    listener: &TcpListener,
    tls: &Arc<ServerConfig>,
    way: Way,
) -> Res<Seen> {
    let seen = Mutex::default();
    let shown = thread::scope(|scope| -> Res<()> {
        let desktop = scope.spawn(|| {
            let peer = listener.accept().map_err(|e| e.to_string())?.0;
            desktop(peer, tls.clone(), way, &seen).map_err(|e| e.to_string())
        });
        let mut browser = sign_in(guacd, listener.local_addr()?.port(), way)?;
        match way {
            Resize => {}
            RefuseResize => browser.watch(0, 0, &seen)?,
            Fit { moves, apart, .. } => browser.watch(moves, apart, &seen)?,
            // The browser is told no more than this.
            _ => assert_eq!(browser.until("error")?, ["Aborted. See logs.", "515"]),
        }
        if matches!(way, RefuseResize | Fit { .. }) {
            until("guacd asks for the desktop's own size", || {
                lock(&seen).asked_again
            })?;
            browser.send(&["disconnect"])?;
        }
        let ended = desktop
            .join()
            .map_err(|_| "the desktop panicked, see above")?;
        match way {
            // guacd just leaves.
            RefuseResize | Fit { .. } => Ok(()),
            _ => Ok(ended?),
        }
    });
    shown.map_err(|why| format!("{way:?}: {why}, {:?}", lock(&seen)))?;
    Ok(seen.into_inner().unwrap())
}

/// Its certificate for this machine is `cert.pem` in MIOS_GUACD_CERT_DIR, with `key.pem`; the one guacd trusts signs it.
#[test]
#[ignore = "needs the patched guacd: MIOS_GUACD=127.0.0.1:34822 MIOS_GUACD_VNC_PORT=34823 MIOS_GUACD_CERT_DIR=... cargo test -p mios-tests -- --ignored patched_guacd"]
#[allow(deprecated)] // The provider with a key exchange against quantum computers needs a C library.
fn patched_guacd_shows_a_private_desktop() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let (guacd, port, dir) = (
        var("MIOS_GUACD"),
        var("MIOS_GUACD_VNC_PORT"),
        var("MIOS_GUACD_CERT_DIR"),
    );
    let listener = TcpListener::bind(("127.0.0.1", port.parse().unwrap())).unwrap();
    let own = CertificateDer::pem_file_iter(Path::new(&dir).join("cert.pem"))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let key = PrivateKeyDer::from_pem_file(Path::new(&dir).join("key.pem")).unwrap();
    let tls = ServerConfig::builder_with_provider(rustls::crypto::ring::default_provider().into());
    let tls = tls
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(own, key);
    let tls = Arc::new(tls.unwrap());
    let fit = |raw, moves, apart| Fit { raw, moves, apart };
    for way in [
        Resize,
        RefuseResize,
        fit(false, 0, 0),
        fit(true, 0, 0),
        fit(true, 1, 0),
        fit(true, 20, 2),
        UnknownEncoding,
        Reset,
        Close,
    ] {
        let seen = through_guacd(&guacd, &listener, &tls, way).unwrap();
        println!("{way:?}: {seen:?}");
        let sizes = if matches!(way, Resize | RefuseResize) {
            vec![VIEWPORT]
        } else {
            vec![]
        };
        let moves = if let Fit { moves, .. } = way {
            moves
        } else {
            0
        };
        assert_eq!(
            seen.sign_in,
            Some(["dummy-user", "dummy-password"].map(String::from)),
            "{way:?}"
        );
        assert_eq!((seen.sizes, seen.pointer), (sizes, moves), "{way:?}");
    }
}
