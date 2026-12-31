// AI-hint: Live tests of game placement and the window frame rate in a private session.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/live/games/x11.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/live/games/rates.rs, src/mios-rs/miosd/src/placement.rs
//! `MIOS_LIVE_WINEPREFIX` names a ready Wine prefix.
use super::*;

mod rates;
mod x11;
use x11::{Game, Pair, SMALL};

/// x, y, width and height.
type Place = [f64; 4];

// What the cases decide from.
fn centred(one: Place, on: Place) -> bool {
    [0, 1].iter().all(|&i| {
        let middle = |place: Place| place[i] + place[i + 2] / 2.0;
        (middle(one) - middle(on)).abs() <= 3.0
    })
}
fn inside(one: Place, output: Place) -> bool {
    [0, 1].iter().all(|&i| {
        one[i] >= output[i] - 1.0 && one[i] + one[i + 2] <= output[i] + output[i + 2] + 1.0
    })
}
fn near(one: Place, other: Place) -> bool {
    one.iter().zip(other).all(|(a, b)| (a - b).abs() <= 2.0)
}
/// The share of a window nobody painted: it is near-black through the glass tint.
fn black(picture: &Picture, place: Place, scale: f64) -> f64 {
    let [x, y, w, h] = place.map(|n| (n * scale).round());
    let (left, top) = ((x + 2.0).max(0.0), (y + 2.0).max(0.0));
    let (w, h) = (x + w - 2.0 - left, y + h - 2.0 - top);
    let part = picture.part(left as usize, top as usize, w as usize, h as usize);
    if part.width == 0 || part.height == 0 {
        return 1.0;
    }
    part.share(|pixel| pixel.iter().all(|c| *c < 24))
}
/// Fails with what was seen unless this holds.
fn right(holds: bool, what: &str, seen: impl std::fmt::Debug) -> Check {
    match holds {
        true => Ok(()),
        false => Err(format!("{what}: {seen:?}").into()),
    }
}

/// The answer once it has stayed the same this long.
fn still<T: PartialEq>(seconds: f64, ask: impl Fn() -> Option<T>) -> Option<T> {
    let (mut last, mut since) = (ask(), Instant::now());
    wait(30.0, || {
        let now = ask();
        if now != last {
            (last, since) = (now, Instant::now());
        }
        let long = since.elapsed().as_secs_f64() >= seconds;
        last.take_if(|_| long)
    })
}
/// The session's size settles a while after it opened.
fn settle(session: &Session) -> Check {
    let output = || {
        let one = session.monitor();
        let parts = ["width", "height", "scale", "reserved"].map(|key| one[key].clone());
        parts[0].is_number().then_some(parts)
    };
    let output = still(3.0, output);
    right(
        output.is_some(),
        "the output never settled",
        session.monitor(),
    )
}
/// The shipped window rules whose name starts so.
fn rules(name: &str) -> Vec<&'static str> {
    let start = format!("hl.window_rule({{[\"name\"] = \"{name}");
    let lines = text("usr/share/mios/hyprland/hyprland.lua").lines();
    let lines = lines.map(str::trim);
    lines.filter(|line| line.starts_with(&start)).collect()
}

/// A session where windows are placed as on the real desktop; the launcher itself leaves that out.
struct Desk {
    session: Session,
    service: u32,
}
/// A window's place, whether it floats, and its tags.
type Seen = (Place, bool, Vec<String>);
impl Desk {
    fn open() -> Fallible<Desk> {
        needs_path(Host::here()?.launcher.with_file_name("miosd"))?;
        let mut session = Session::open()?;
        let display = session.about["x11_display"].as_str();
        let display = display.ok_or("the session has no X11")?.into();
        session.host.env.insert("DISPLAY".into(), display);
        settle(&session)?;
        let service = 0;
        let mut desk = Desk { session, service };
        desk.add_rules("mios-placement")?;
        desk.serve("placement")?;
        Ok(desk)
    }
    fn add_rules(&self, name: &str) -> Check {
        let rules = rules(name);
        right(!rules.is_empty(), "no window rules", name)?;
        for rule in rules {
            let told = self.session.eval(rule)?;
            right(told == "ok", rule, told)?;
        }
        Ok(())
    }
    /// Starts the placement service, or starts it again, when it adopts what is open.
    fn serve(&mut self, log: &str) -> Check {
        self.session.stop(self.service);
        let miosd = self.session.host.launcher.with_file_name("miosd");
        let mut command = self.session.command(miosd);
        command.args(["placement", "serve"]);
        self.service = self.session.start(log, &mut command)?;
        let serving = || self.session.log(log).contains("serving on").then_some(());
        wait(10.0, serving).ok_or("the placement service did not start")?;
        // It does not say when it has adopted the open windows.
        pause(2.0);
        Ok(())
    }
    fn placement(&self, args: &[&str]) -> Fallible<String> {
        let miosd = self.session.host.launcher.with_file_name("miosd");
        self.session.run(miosd).args(["placement"]).args(args).ok()
    }
    /// Where a window opens.
    fn opening(&self) -> Fallible<Place> {
        let told: Value = serde_json::from_str(&self.placement(&["geometry"])?)?;
        let of = |key| told[0]["geometry"][key].as_f64().ok_or("no geometry");
        Ok([of("x")?, of("y")?, of("w")?, of("h")?])
    }
    fn output(&self) -> Place {
        let (one, (width, height)) = (self.session.monitor(), self.session.size());
        let of = |key: &str| one[key].as_f64().unwrap();
        [of("x"), of("y"), width, height]
    }
    /// A new game, once it has come to rest, and its place.
    fn game(
        &self,
        class: &str,
        size: Pair,
        at: Option<Pair>,
        how: &'static str,
    ) -> Fallible<(Game, Place)> {
        let game = self.show((class, class), size, at, how, None)?;
        let place = self.place(&game)?;
        Ok((game, place))
    }
    fn show(
        &self,
        names: (&str, &str),
        size: Pair,
        at: Option<Pair>,
        how: &'static str,
        over: Option<u32>,
    ) -> Fallible<Game> {
        let display = &self.session.host.env["DISPLAY"];
        let mut game = Game::open(display, names, size, at, how, over)?;
        let ours = |w: &Value| {
            w["class"] == names.0 && w["title"] == names.1 && w["size"][0].as_f64() > Some(1.0)
        };
        let window = wait(15.0, || self.session.windows().into_iter().find(ours));
        let window = window.ok_or(format!("{names:?} never showed"))?;
        game.address = window["address"].as_str().unwrap().into();
        Ok(game)
    }
    fn seen(&self, address: &str) -> Option<Seen> {
        let window = self.session.window(address)?;
        let tags = window["tags"].as_array()?.iter().filter_map(Value::as_str);
        let tags = tags.map(|tag| tag.trim_end_matches('*').into()).collect();
        let place = self.session.place(address)?;
        Some((place, window["floating"] == true, tags))
    }
    /// The window once nothing has changed it for a while.
    fn rest(&self, address: &str) -> Fallible<Seen> {
        Ok(still(1.6, || self.seen(address)).ok_or("a window never came to rest")?)
    }
    fn place(&self, game: &Game) -> Fallible<Place> {
        Ok(self.rest(&game.address)?.0)
    }
    /// The window again and again, from half a second on.
    fn watch(&self, game: &Game, seconds: f64) -> Fallible<Vec<Seen>> {
        pause(0.5);
        let (from, mut all) = (Instant::now(), Vec::new());
        while from.elapsed().as_secs_f64() < seconds {
            all.push(self.seen(&game.address).ok_or("the window closed")?);
            pause(0.2);
        }
        Ok(all)
    }
    /// Somebody else than the game changes its window.
    fn change(&self, address: &str, call: &str, what: &str) -> Check {
        let call = format!("window.{call}({{{what}, window='address:{address}'}})");
        self.session.dispatch(&call)?;
        Ok(())
    }
    fn resize(&self, address: &str, (w, h): Pair) -> Check {
        self.change(address, "resize", &format!("x={w}, y={h}"))
    }
    fn shift(&self, address: &str, (x, y): Pair) -> Check {
        self.change(address, "move", &format!("x={x}, y={y}"))
    }
    /// What the service logged about refusing this window anything, from this length of the log on.
    fn refused(&self, log: &str, from: usize, game: &Game) -> Vec<String> {
        let log = self.session.log(log);
        let lines = log.get(from..).unwrap_or(&log).lines();
        let ours = |l: &&str| l.contains(&game.address) && l.contains("refused");
        lines.filter(ours).map(String::from).collect()
    }
    /// Fails if part of the window shows black.
    fn painted(&self, name: &str, place: Place) -> Check {
        let scale = self.session.monitor()["scale"].as_f64().unwrap();
        let black = black(&self.session.picture(name)?, place, scale);
        right(black < 0.05, &format!("{name}: the black share"), black)
    }
    /// The person moves a new window there; gives its first place and what became of it.
    fn moved(
        &self,
        class: &str,
        size: Pair,
        how: &'static str,
        to: Pair,
    ) -> Fallible<(Place, Vec<Seen>)> {
        let from = self.session.log("placement").len();
        let (game, first) = self.game(class, size, None, how)?;
        self.shift(&game.address, to)?;
        let seen = self.watch(&game, 2.5)?;
        let refused = self.refused("placement", from, &game);
        right(refused.is_empty(), class, refused)?;
        Ok((first, seen))
    }
}
fn whole(at: Pair, size: Pair) -> Place {
    [at.0, at.1, size.0, size.1].map(f64::from)
}
fn sized(place: Place, size: Pair) -> bool {
    place[2..] == whole((0, 0), size)[2..]
}

/// Starts a program and waits for its window, whatever its class.
fn client(session: &mut Session, name: &str, command: &mut Command) -> Fallible<(u32, String)> {
    let pid = session.start(name, command)?;
    let ours = |w: &Value| w["pid"] == pid;
    let window = wait(30.0, || session.windows().into_iter().find(ours));
    let window = window.ok_or(format!("no window: {}", session.log(name)))?;
    Ok((pid, window["address"].as_str().unwrap().into()))
}

pub const CASES: &[Case] = &[
    ("places and black areas are judged right", || {
        let screen = [0.0, 0.0, 200.0, 100.0];
        for (place, middle, within, close) in [
            ([50.0, 28.0, 100.0, 50.0], true, true, false),
            ([50.0, 21.0, 100.0, 50.0], false, true, false),
            ([46.0, 25.0, 100.0, 50.0], false, true, false),
            ([-1.0, 0.0, 202.0, 100.0], true, true, true),
            ([150.0, 0.0, 60.0, 50.0], false, false, false),
            ([0.0, -5.0, 60.0, 50.0], false, false, false),
            ([3.0, 0.0, 200.0, 100.0], true, false, false),
        ] {
            let got = (
                centred(place, screen),
                inside(place, screen),
                near(place, screen),
            );
            assert_eq!(got, (middle, within, close), "{place:?}");
        }
        // Painted on its left half, black on its right half.
        let row = [[224, 64, 64].repeat(20), [6, 5, 15].repeat(20)].concat();
        let picture = Picture::read(&[b"P6\n40 20\n255\n", &row.repeat(20)[..]].concat())?;
        for (x, width, share) in [(0.0, 10.0, 0.0), (5.0, 10.0, 0.5), (30.0, 10.0, 1.0)] {
            assert_eq!(black(&picture, [x, 0.0, width, 10.0], 2.0), share);
        }
        assert_eq!(rules("mios-placement").len(), 5);
        assert_eq!(rules("mios-shaderglass\"").len(), 1);
        Ok(())
    }),
    ("a stand-in asks X11 for what games ask", x11::asks_right),
    ("live: a game opens in the middle, at its size", || {
        let desk = Desk::open()?;
        let [_, _, w, h] = desk.output().map(|n| n as i32);
        let corner = Some((w - 100, h - 80));
        let (game, place) = desk.game("steam_app_4101", SMALL, corner, "fixed")?;
        right(
            sized(place, SMALL),
            "a fixed-size game lost its size",
            place,
        )?;
        right(inside(place, desk.output()), "off the screen", place)?;
        right(centred(place, desk.opening()?), "not in the middle", place)?;
        drop(game);
        let (size, zero) = ((w + 600, h + 200), Some((0, 0)));
        let (game, place) = desk.game("steam_app_4102", size, zero, "fixed wine")?;
        let opening = desk.opening()?;
        let fits = place[2..] == opening[2..] && centred(place, opening);
        right(fits, "larger than the output", place)?;
        game.knows(place)?;
        drop(game);
        let (game, place) = desk.game("steam_app_4104", (1600, 1000), zero, "")?;
        right(place == desk.opening()?, "a resizable game", place)?;
        drop(game);
        let at = (w - 300, h - 200);
        let (other, place) = desk.game("mios-not-a-game", SMALL, Some(at), "fixed")?;
        let kept = place[..2] == whole(at, SMALL)[..2];
        right(kept, "a window that is no game was moved", place)?;
        drop(other);
        // Every Wine program's class looks like a game's; its dialogs are none.
        let class = "setup.exe";
        let (parent, _) = desk.game(class, (900, 600), None, "")?;
        let (names, at) = ((class, "app dialog"), Some((120, 90)));
        let dialog = desk.show(names, (420, 300), at, "", Some(parent.id))?;
        let first = desk.session.place(&dialog.address);
        pause(2.0);
        let (place, _, tags) = desk.seen(&dialog.address).ok_or("it closed")?;
        right(
            Some(place) == first,
            "the dialog was changed",
            (first, place),
        )?;
        let game = ["mios-place-game", "mios-place-game-fixed"];
        let marked = tags.iter().any(|tag| game.contains(&tag.as_str()));
        right(!marked, "the dialog is no game", tags)?;
        desk.resize(&dialog.address, (700, 500))?;
        let seen = desk.watch(&dialog, 3.5)?;
        let kept = seen.iter().all(|seen| sized(seen.0, (700, 500)));
        right(kept, "the dialog's new size was undone", seen)?;
        desk.session.close()
    }),
    ("live: a game may not cover every output", || {
        let desk = Desk::open()?;
        let [x, y, w, h] = desk.output().map(|n| n as i32);
        let class = "steam_app_4103";
        let game = desk.show((class, class), SMALL, None, "wine bare", None)?;
        // The recorded game did this right after it opened.
        pause(0.9);
        game.ask(Some((0, 0)), game.root)?;
        let place = desk.place(&game)?;
        let kept = sized(place, SMALL) && centred(place, desk.opening()?);
        right(kept, "a Wine game took the whole X11 screen", place)?;
        game.knows(place)?;
        drop(game);
        let (game, place) = desk.game("steam_app_4201", SMALL, None, "fixed")?;
        right(sized(place, SMALL), "it opened at another size", place)?;
        game.ask(None, (640, 400))?;
        let place = desk.place(&game)?;
        right(
            sized(place, (640, 400)),
            "it could not change its size",
            place,
        )?;
        game.knows(place)?;
        right(inside(place, desk.output()), "it left the output", place)?;
        drop(game);
        // Not only the whole X11 screen: any size no output can hold.
        let wide = Some(((40, 0), (w + 300, h - 100)));
        for (class, ask) in [("steam_app_4107", None), ("steam_app_4303", wide)] {
            let from = desk.session.log("placement").len();
            let (game, first) = desk.game(class, (1600, 1000), Some((0, 0)), "")?;
            let (at, size) = ask.unwrap_or(((0, 0), game.root));
            game.ask(Some(at), size)?;
            let place = desk.place(&game)?;
            right(place == first, "it covered too much", (class, place, first))?;
            game.knows(place)?;
            let refused = desk.refused("placement", from, &game);
            right(!refused.is_empty(), "no refusal in the log", class)?;
        }
        // A place alone is never refused, whoever chose it.
        let (game, _) = desk.game("steam_app_4302", SMALL, None, "fixed")?;
        let to = (x + w - 160, y + 40);
        game.ask(Some(to), SMALL)?;
        pause(1.5);
        let seen = desk.watch(&game, 2.0)?;
        let kept = seen.iter().all(|seen| seen.0 == whole(to, SMALL));
        right(kept, "the game's own move was undone", seen)?;
        desk.session.close()
    }),
    ("live: a fixed-size game keeps its size", || {
        needs(&["grim"])?;
        let mut desk = Desk::open()?;
        let (game, _) = desk.game("steam_app_4105", SMALL, None, "fixed stiff")?;
        desk.placement(&["toggle", "--window", &game.address])?;
        let place = desk.place(&game)?;
        right(sized(place, SMALL), "Super+V resized it", place)?;
        desk.painted("toggled", place)?;
        drop(game);
        // The service waits until every mouse button is up.
        let grow = |desk: &Desk, game: &Game| -> Fallible<Place> {
            desk.resize(&game.address, (840, 600))?;
            pause(0.1);
            let place = || desk.session.place(&game.address);
            let back = wait(4.0, || place().filter(|place| sized(*place, SMALL)));
            right(back.is_some(), "it stayed grown", place())?;
            let place = desk.place(game)?;
            right(sized(place, SMALL), "it was grown", place)?;
            Ok(place)
        };
        let (game, _) = desk.game("steam_app_4106", SMALL, None, "fixed stiff")?;
        let place = grow(&desk, &game)?;
        desk.painted("grown", place)?;
        drop(game);
        let (game, _) = desk.game("steam_app_4402", SMALL, None, "fixed stiff")?;
        for (action, floats) in [("disable", false), ("enable", true)] {
            let action = format!("action='{action}'");
            desk.change(&game.address, "float", &action)?;
            pause(1.0);
            right(desk.rest(&game.address)?.1 == floats, "not done", action)?;
        }
        desk.placement(&["toggle", "--window", &game.address])?;
        let seen = desk.rest(&game.address)?;
        let kept = seen.1 && sized(seen.0, SMALL);
        right(kept, "Super+V tiled or resized it after a tiling", seen)?;
        drop(game);
        let (game, _) = desk.game("steam_app_4401", SMALL, None, "fixed stiff")?;
        desk.serve("placement-again")?;
        grow(&desk, &game).map_err(|e| format!("after a restart: {e}"))?;
        desk.session.close()
    }),
    ("live: a window stays where it was moved", || {
        let desk = Desk::open()?;
        let [x, y, w, _] = desk.output().map(|n| n as i32);
        let to = (x + w - 300, y + 60);
        let (first, seen) = desk.moved("editor.exe", (900, 600), "", to)?;
        // A moved window may be tiled, as every placed window.
        let (place, floats, _) = seen.last().unwrap();
        let there = *place != first && place[..2] == whole(to, SMALL)[..2];
        right(!floats || there, "neither there nor tiled", (first, &seen))?;
        let to = (x + w - 200, y + 60);
        let (_, seen) = desk.moved("steam_app_4301", SMALL, "fixed", to)?;
        let kept = seen.iter().all(|seen| seen.1 && seen.0 == whole(to, SMALL));
        right(kept, "the fixed game did not stay", seen)?;
        desk.session.close()
    }),
    ("live: a window may lie across two outputs", || {
        let desk = Desk::open()?;
        let [x, _, w, _] = desk.output().map(|n| n as i32);
        let name = "MIOS-TEST-2";
        desk.session.ctl(&["output", "create", "headless", name]);
        let shown = || {
            let all = desk.session.json("monitors");
            let all = all.as_array().filter(|all| all.len() >= 2)?;
            let wide = all.iter().all(|one| one["width"].as_f64() > Some(0.0));
            let right = all.iter().filter_map(|one| one["x"].as_i64()).max()?;
            wide.then_some(right as i32)
        };
        let mut right_output = None;
        for mode in ["1280x720", "1920x1080@60", "preferred"] {
            let place = format!("position='{}x0', scale=1", x + w);
            let rule = format!("hl.monitor({{output='{name}', mode='{mode}', {place}}})");
            desk.session.eval(&rule)?;
            right_output = wait(3.0, shown);
            if right_output.is_some() {
                break;
            }
        }
        let Some(edge) = right_output else {
            return skip("needs a graphics device that can draw a second output");
        };
        let exe = ("mover.exe", (900, 600), "");
        for (class, size, how) in [("steam_app_4501", SMALL, "fixed"), exe] {
            let (first, seen) = desk.moved(class, size, how, (edge - 200, 80))?;
            let (place, floats, _) = seen.last().unwrap();
            let kept = !floats || place[..2] != first[..2];
            right(kept, "the move was undone", (class, first, &seen))?;
        }
        desk.session.close()
    }),
    ("live: ShaderGlass may cover the output", || {
        let mut desk = Desk::open()?;
        let output = desk.output().map(f64::round);
        let [x, y, w, h] = output.map(|n| n as i32);
        desk.add_rules("mios-shaderglass\"")?;
        desk.add_rules("mios-shaderglass-glass\"")?;
        let names = ("shaderglass.exe", "ShaderGlass (live)");
        let pane = desk.show(names, (800, 600), None, "", None)?;
        let tags = desk.rest(&pane.address)?.2;
        let marked = tags.iter().any(|tag| tag.starts_with("mios-place-game"));
        right(marked, "the games rule does not mark it", tags)?;
        let window = desk.session.window(&pane.address).ok_or("it closed")?;
        right(window["pinned"] == true, "its rule does not pin it", window)?;
        let cover = |desk: &Desk, log: &str| {
            desk.resize(&pane.address, (w, h))?;
            desk.shift(&pane.address, (x, y))?;
            let seen = desk.watch(&pane, 2.5)?;
            let covers = seen.iter().all(|seen| near(seen.0, output));
            right(covers, &format!("{log}: moved away"), seen)?;
            let refused = desk.refused(log, 0, &pane);
            right(refused.is_empty(), log, refused)
        };
        cover(&desk, "placement")?;
        desk.resize(&pane.address, (800, 600))?;
        desk.shift(&pane.address, (x + 100, y + 120))?;
        pause(1.0);
        let refused = desk.refused("placement", 0, &pane);
        right(refused.is_empty(), "refused a smaller box", refused)?;
        // A service that adopts the window must leave it alone too.
        desk.serve("placement-again")?;
        cover(&desk, "placement-again")?;
        desk.session.close()
    }),
    ("live: Wine programs open in the middle", || {
        needs(&["wine", "wineserver"])?;
        let mut desk = Desk::open()?;
        // Wine must not write menu entries into the person's HOME, and its server must end with the case.
        let script = r#"mkdir -p "$HOME"; trap 'wineserver -k' EXIT; trap exit TERM
[ -d "$WINEPREFIX" ] || { wine wineboot -i & wait $!; }
wine winemine & wine notepad & wait"#;
        let home = desk.session.out.join("wine-home");
        let ready = std::env::var_os("MIOS_LIVE_WINEPREFIX").map(PathBuf::from);
        let limit = if ready.is_some() { 40.0 } else { 220.0 };
        let prefix = ready.unwrap_or_else(|| home.join("prefix"));
        let mut wine = desk.session.command("sh");
        wine.env("HOME", home).env("WINEPREFIX", prefix);
        wine.env("WINEDEBUG", "-all")
            .env("WINEDLLOVERRIDES", "mscoree,mshtml=;winemenubuilder.exe=");
        desk.session.start("wine", wine.args(["-c", script]))?;
        for (program, fixed) in [("winemine", true), ("notepad", false)] {
            let class = format!("{program}.exe");
            let ours = |w: &Value| w["class"].as_str().unwrap_or("").to_lowercase() == class;
            let window = wait(limit, || desk.session.windows().into_iter().find(ours));
            let window = window.ok_or(format!("{program} never showed"))?;
            let (place, _, tags) = desk.rest(window["address"].as_str().unwrap())?;
            let marked = |tag: &str| tags.iter().any(|one| one == tag);
            let (free, pinned) = (marked("mios-place-game"), marked("mios-place-game-fixed"));
            right(if fixed { pinned && !free } else { free }, program, &tags)?;
            let opening = desk.opening()?;
            let middle = inside(place, desk.output()) && centred(place, opening);
            let there = if fixed { middle } else { place == opening };
            right(there, program, (place, opening))?;
        }
        desk.session.close()
    }),
    ("live: Vulkan windows follow every size", || {
        needs(&["vkcube", "grim"])?;
        let mut desk = Desk::open()?;
        for wsi in ["xcb", "wayland"] {
            let mut cube = desk.session.command("vkcube");
            cube.args(["--wsi", wsi]);
            let (pid, a) = client(&mut desk.session, wsi, &mut cube)?;
            desk.rest(&a)?;
            for size in [(520, 360), (760, 520), (430, 300)] {
                desk.change(&a, "float", "action='enable'")?;
                desk.resize(&a, size)?;
                pause(1.2);
                let place = desk.session.place(&a).ok_or("vkcube closed")?;
                right(sized(place, size), wsi, (size, place))?;
                desk.painted(&format!("vkcube-{wsi}-{}", size.0), place)?;
            }
            desk.session.stop(pid);
        }
        desk.session.close()
    }),
    (
        "rates and the top bar's text are judged right",
        rates::judged_right,
    ),
    ("live: the top bar shows the window's rate", rates::shown),
    ("live: the window's rate can be turned off", rates::hidden),
    (
        "live: the rate meter forgets closed surfaces",
        rates::forgotten,
    ),
];
