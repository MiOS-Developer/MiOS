// AI-hint: The game in a real terminal: floods of resizes and wheel steps lose no input and leave a paused save alone.
// AI-related: src/ui.rs, src/save.rs, tests/cli.rs
#![cfg(target_os = "linux")]
use std::{
    fs,
    path::PathBuf,
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};

const SEED: &str = "513";
const DOWN: &str = "\x1b[<65;5;5M";
const UP: &str = "\x1b[<64;5;5M";

/// The game in a private tmux server, which is its terminal. Needs tmux.
struct Terminal(tempfile::TempDir);
impl Terminal {
    fn save(&self) -> PathBuf {
        self.0.path().join("save.json")
    }
    fn tmux(&self, args: &[&str]) -> String {
        let out = Command::new("tmux")
            .arg("-S")
            .arg(self.0.path().join("tmux"))
            .args(["-f", "/dev/null"])
            .args(args)
            .env("HOME", self.0.path())
            .env("LC_ALL", "C.UTF-8")
            .env_remove("TMUX")
            .output()
            .expect("tmux must be installed to run this test");
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "tmux {args:?}: {error}");
        String::from_utf8(out.stdout).unwrap()
    }
    /// Starts the game on this save, or on a new one.
    fn play(save: Option<&[u8]>, (width, height): (&str, &str)) -> Terminal {
        let terminal = Terminal(tempfile::tempdir().unwrap());
        if let Some(save) = save {
            fs::write(terminal.save(), save).unwrap();
        }
        let game = format!(
            "{} --sample --seed {SEED} --save {} --renderer half-block --color rgb --dialogs inline \
            --camera room --zoom 100; echo exit $?; sleep 60",
            env!("CARGO_BIN_EXE_mios-mons"),
            terminal.save().display()
        );
        let size = ["-x", width, "-y", height];
        let start = ["new-session", "-d", "-s", "game"];
        terminal.tmux(&[&start[..], &size, &[&game]].concat());
        terminal.sees("the first frame", |screen| screen.contains('▀'));
        terminal
    }
    fn size(&self, width: &str, height: &str) {
        self.tmux(&["resize-window", "-t", "game", "-x", width, "-y", height]);
    }
    fn send(&self, keys: &str) {
        self.tmux(&["send-keys", "-t", "game", "-l", keys]);
    }
    fn screen(&self) -> String {
        self.tmux(&["capture-pane", "-p", "-t", "game"])
    }
    fn sees(&self, what: &str, ready: impl Fn(&str) -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        while !ready(&self.screen()) {
            assert!(Instant::now() < end, "never saw {what}:\n{}", self.screen());
            sleep(Duration::from_millis(50));
        }
    }
    /// Quits the game, which must end well; gives what it saved.
    fn quit(&self) -> Vec<u8> {
        self.send("q");
        self.sees("a clean end", |screen| screen.contains("exit 0"));
        fs::read(self.save()).unwrap()
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        let socket = self.0.path().join("tmux");
        let end = Command::new("tmux")
            .arg("-S")
            .arg(socket)
            .arg("kill-server")
            .output();
        end.ok();
    }
}
fn pause() {
    sleep(Duration::from_millis(400));
}

#[test]
fn floods_of_resizes_and_wheel_steps_lose_no_input_and_leave_a_paused_save_alone() {
    let first = Terminal::play(None, ("120", "40"));
    first.send("p");
    pause();
    let paused = first.quit();
    let game: serde_json::Value = serde_json::from_slice(&paused).unwrap();
    assert_eq!(game["game"]["paused"], true);
    assert_eq!(game["game"]["genesis_seed"].to_string(), SEED);

    let storm = Terminal::play(Some(&paused), ("120", "40"));
    // tmux merges fast resizes, so these go straight to the terminal the game runs in.
    let tty = storm.tmux(&["display-message", "-p", "-t", "game", "#{pane_tty}"]);
    for step in 0..150 {
        let (width, height) = [("160", "50"), ("120", "40")][step % 2];
        let resized = Command::new("stty")
            .args(["-F", tty.trim(), "cols", width, "rows", height])
            .status();
        assert!(resized.unwrap().success());
        sleep(Duration::from_millis(8));
    }
    pause();
    assert!(storm.quit() == paused, "resizes changed the save");

    // Six steps down the main menu, one by one or out of a burst around a resize, reach the same entry.
    for burst in [false, true] {
        let menu = Terminal::play(Some(&paused), ("100", "34"));
        menu.send("o");
        menu.sees("the main menu", |screen| screen.contains("MAIN MENU"));
        if burst {
            menu.send(&format!(
                "{}{}{UP}",
                format!("{DOWN}{UP}").repeat(120),
                DOWN.repeat(7)
            ));
            pause();
            menu.size("64", "22");
            pause();
            menu.size("100", "34");
            pause();
        } else {
            for _ in 0..6 {
                menu.send(DOWN);
                sleep(Duration::from_millis(70));
            }
        }
        menu.send("\r");
        menu.sees("the sixth entry", |screen| screen.contains("SPRITE STUDIO"));
        assert!(menu.quit() == paused, "the menu changed the save");
    }

    let help = Terminal::play(Some(&paused), ("80", "18"));
    let top = "Global detail:";
    help.send("?");
    help.sees("the top of the help", |screen| screen.contains(top));
    help.send(&DOWN.repeat(6));
    help.sees("the help further down", |screen| !screen.contains(top));
    let still = |when: &str| {
        pause();
        let screen = help.screen();
        assert!(
            screen.contains("HELP") && !screen.contains(top),
            "{when}:\n{screen}"
        );
    };
    still("after waiting");
    help.size("64", "14");
    pause();
    help.size("80", "18");
    still("after resizing");
    help.send(&UP.repeat(20));
    help.sees("the top of the help again", |screen| screen.contains(top));
    assert!(help.quit() == paused, "the help changed the save");
}
