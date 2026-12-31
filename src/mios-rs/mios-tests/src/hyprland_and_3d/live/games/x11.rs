// AI-hint: A stand-in for an X11 game in the live game tests: the size hints, requests and painting of Wine and SDL games, spoken to the X server directly.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/games.rs, src/mios-rs/miosd/src/placement.rs
use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::Arc,
};

const PIXEL: u32 = 0xe04040;

/// An X11 window that behaves as game windows do. `how` it does: "fixed" declares its size as the only one, "wine"
/// every size it is given, "bare" wants no border, and "stiff" never paints more than its first size.
pub struct Game {
    x: UnixStream,
    pub id: u32,
    pub root: Pair,
    at: Option<Pair>,
    how: &'static str,
    /// Every place and size the X server told it.
    told: Arc<Mutex<Vec<[i32; 4]>>>,
    /// Its address in the compositor.
    pub address: String,
}
pub type Pair = (i32, i32);
pub const SMALL: Pair = (480, 320);
fn both((low, high): Pair) -> u32 {
    low as u32 & 0xffff | (high as u32) << 16
}
fn words(bytes: &[u8]) -> Vec<u32> {
    let word = |part: &[u8]| part.iter().rfold(0, |all, b| all << 8 | u32::from(*b));
    bytes.chunks(4).map(word).collect()
}
/// Sends one X11 request, by its number.
fn ask_x(mut x: &UnixStream, code: u32, body: &[u32]) -> std::io::Result<()> {
    let head = code | (body.len() as u32 + 1) << 16;
    let all = std::iter::once(&head).chain(body);
    x.write_all(&all.flat_map(|word| word.to_le_bytes()).collect::<Vec<u8>>())
}
fn read_x(mut x: &UnixStream, size: u32) -> std::io::Result<Vec<u32>> {
    let mut bytes = vec![0; size as usize * 4];
    x.read_exact(&mut bytes)?;
    Ok(words(&bytes))
}
/// The answer to the last request.
fn answer_x(x: &UnixStream) -> Fallible<Vec<u32>> {
    let head = read_x(x, 8)?;
    right(head[0] & 0xff == 1, "the X server refused", &head)?;
    Ok([&head[..], &read_x(x, head[1])?].concat())
}
fn connect_x(display: &str) -> Fallible<(UnixStream, Vec<u32>)> {
    let socket = display.strip_prefix("unix:").ok_or("no X11 socket")?;
    let x = UnixStream::connect(socket).map_err(|e| format!("{socket}: {e}"))?;
    x.set_read_timeout(Some(Duration::from_secs(10)))?;
    (&x).write_all(b"l\0\x0b\0\0\0\0\0\0\0\0\0")?;
    let head = read_x(&x, 2)?;
    right(head[0] & 0xff == 1, "no X11", &head)?;
    let about = read_x(&x, head[1] >> 16)?;
    Ok((x, about))
}
/// WM_NORMAL_HINTS: the place it wants and, if it is pinned, its only size.
fn hints(x: &UnixStream, id: u32, at: Option<Pair>, pin: Option<Pair>) -> std::io::Result<()> {
    let mut all = [0; 23];
    all[..5].copy_from_slice(&[id, 40, 41, 32, 18]);
    if let Some((left, top)) = at {
        all[5..8].copy_from_slice(&[1 | 4, left as u32, top as u32]);
    }
    if let Some((w, h)) = pin {
        all[5] |= 16 | 32;
        all[10..14].copy_from_slice(&[w, h, w, h].map(|n| n as u32));
    }
    ask_x(x, 18, &all)
}
impl Game {
    pub fn open(
        display: &str,
        (class, title): (&str, &str),
        size: Pair,
        at: Option<Pair>,
        how: &'static str,
        over: Option<u32>,
    ) -> Fallible<Game> {
        let (x, about) = connect_x(display)?;
        // The first screen follows 8 words, the vendor's name and the pixel formats.
        let screen = 8 + (about[4] & 0xffff).div_ceil(4) + (about[5] >> 8 & 0xff) * 2;
        let screen = &about[screen as usize..];
        let (id, brush) = (about[1], about[1] + 1);
        let property = |name: u32, kind: u32, bits: u32, count: usize, value: &[u32]| {
            let head = [id, name, kind, bits, count as u32];
            ask_x(&x, 18, &[&head, value].concat())
        };
        let atom = |name: &str| -> Fallible<u32> {
            let name = [&[name.len() as u32], &words(name.as_bytes())[..]].concat();
            ask_x(&x, 16, &name)?;
            Ok(answer_x(&x)?[2])
        };
        let (pid, border) = (atom("_NET_WM_PID")?, atom("_MOTIF_WM_HINTS")?);
        // Without a background, what it does not paint stays black.
        let (mask, listen) = (1 << 11, 1 << 15 | 1 << 17);
        let place = [both(at.unwrap_or_default()), both(size), 1 << 16, 0];
        let look: &[u32] = match how.contains("stiff") {
            true => &[mask, listen],
            false => &[mask | 2, PIXEL, listen],
        };
        ask_x(&x, 1, &[&[id, screen[0]], &place[..], look].concat())?;
        ask_x(&x, 55, &[brush, id, 1 << 2, PIXEL])?;
        for (name, text) in [(39, title.into()), (67, format!("{class}\0{class}\0"))] {
            property(name, 31, 8, text.len(), &words(text.as_bytes()))?;
        }
        property(pid, 6, 32, 1, &[std::process::id()])?;
        if how.contains("bare") {
            property(border, border, 32, 5, &[2, 0, 0, 0, 0])?;
        }
        if let Some(parent) = over {
            property(68, 33, 32, 1, &[parent])?;
        }
        let pinned = how.contains("fixed") || how.contains("wine");
        hints(&x, id, at, pinned.then_some(size))?;
        // An answer means the window is there for everybody.
        atom("WM_STATE")?;
        ask_x(&x, 8, &[id])?;
        x.set_read_timeout(None)?;
        let told: Arc<Mutex<Vec<[i32; 4]>>> = Arc::default();
        let (events, tell) = (x.try_clone()?, told.clone());
        thread::spawn(move || -> std::io::Result<()> {
            let mut now = size;
            loop {
                let event = read_x(&events, 8)?;
                let half = |word: usize| [event[word] as i16, (event[word] >> 16) as i16];
                match event[0] & 0x7f {
                    22 => {
                        let ([x, y], [w, h]) = (half(4), half(5));
                        let new = [x, y, w, h].map(i32::from);
                        tell.lock().unwrap().push(new);
                        if how.contains("wine") && (new[2], new[3]) != now {
                            hints(&events, id, at, Some((new[2], new[3])))?;
                        }
                        now = (new[2], new[3]);
                    }
                    12 | 19 => {}
                    _ => continue,
                }
                let paint = if how.contains("stiff") { size } else { now };
                ask_x(&events, 70, &[id, brush, 0, both(paint)])?;
            }
        });
        Ok(Game {
            root: ((screen[5] & 0xffff) as i32, (screen[5] >> 16) as i32),
            address: String::new(),
            x,
            id,
            at,
            how,
            told,
        })
    }
    /// The game changes its own size, and its place if one is given.
    pub fn ask(&self, at: Option<Pair>, size: Pair) -> Check {
        if self.how.contains("fixed") || self.how.contains("wine") {
            hints(&self.x, self.id, self.at, Some(size))?;
        }
        let place = at.map_or(vec![], |at| vec![at.0 as u32, at.1 as u32]);
        let mask = if at.is_some() { 15 } else { 12 };
        let size = [size.0 as u32, size.1 as u32];
        ask_x(&self.x, 12, &[&[self.id, mask], &place[..], &size].concat())?;
        Ok(())
    }
    /// Fails unless this is the size it was last told.
    pub fn knows(&self, place: Place) -> Check {
        let size = [place[2], place[3]].map(|n| n as i32);
        let last = || self.told.lock().unwrap().last().copied();
        let there = || (last()?[2..] == size).then_some(());
        right(
            wait(0.5, there).is_some(),
            "the game was not told its size",
            last(),
        )
    }
}
impl Drop for Game {
    /// The X server removes its window.
    fn drop(&mut self) {
        self.x.shutdown(Shutdown::Both).ok();
    }
}

/// Against a bare X server: every hint and request arrives as meant.
pub fn asks_right() -> Check {
    needs(&["Xvfb"])?;
    struct Server(Child);
    impl Drop for Server {
        fn drop(&mut self) {
            end(&mut self.0, 5.0);
        }
    }
    let mut server = Command::new("Xvfb");
    server.args(["-displayfd", "1", "-screen", "0", "800x600x24"]);
    server.args(["-nolisten", "tcp"]).stderr(Stdio::null());
    let mut server = Server(server.stdout(Stdio::piped()).spawn()?);
    let mut number = String::new();
    let told = server.0.stdout.take().unwrap();
    BufReader::new(told).read_line(&mut number)?;
    let display = &format!("unix:/tmp/.X11-unix/X{}", number.trim());
    let (reader, _) = connect_x(display)?;
    let property = |game: &Game, name: u32| -> Fallible<Vec<u32>> {
        ask_x(&reader, 20, &[game.id, name, 0, 0, 99])?;
        Ok(answer_x(&reader)?[8..].to_vec())
    };
    let ends = |game: &Game, want: [i32; 4], hints: [u32; 9]| {
        let last = || game.told.lock().unwrap().last().copied();
        let declared = || property(game, 40).unwrap_or_default();
        let there = || last() == Some(want) && declared().starts_with(&hints);
        let there = wait(5.0, || there().then_some(())).is_some();
        right(there, "not as asked", (want, last(), declared()))
    };
    let (name, minus) = (("steam_app_1", "a game"), -5i32 as u32);
    let game = Game::open(display, name, SMALL, Some((-5, 7)), "fixed", None)?;
    assert_eq!(game.root, (800, 600));
    game.ask(None, (640, 400))?;
    let declared = [53, minus, 7, 0, 0, 640, 400, 640, 400];
    ends(&game, [-5, 7, 640, 400], declared)?;
    game.knows([0.0, 0.0, 640.0, 400.0])?;
    assert!(game.knows([0.0, 0.0, 480.0, 320.0]).is_err());
    assert_eq!(property(&game, 67)?, words(b"steam_app_1\0steam_app_1\0"));
    game.ask(Some((0, 0)), game.root)?;
    let declared = [53, minus, 7, 0, 0, 800, 600, 800, 600];
    ends(&game, [0, 0, 800, 600], declared)?;
    // Somebody else resizes a Wine window, and it declares that size.
    let wine = Game::open(display, name, SMALL, None, "wine bare", Some(game.id))?;
    ask_x(&reader, 12, &[wine.id, 12, 300, 200])?;
    ends(
        &wine,
        [0, 0, 300, 200],
        [48, 0, 0, 0, 0, 300, 200, 300, 200],
    )?;
    assert_eq!(property(&wine, 68)?, [game.id]);
    let free = Game::open(display, name, SMALL, None, "stiff", None)?;
    free.ask(Some((9, 9)), (481, 320))?;
    ends(&free, [9, 9, 481, 320], [0; 9])?;
    // Its window goes with it.
    game.x.shutdown(Shutdown::Both)?;
    let gone = wait(5.0, || property(&game, 40).is_err().then_some(()));
    right(gone.is_some(), "the window stays", game.id)
}
