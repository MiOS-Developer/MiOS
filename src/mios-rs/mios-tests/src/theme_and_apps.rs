// AI-hint: Tests of themes, icons and desktop apps, one topic file each, as one table of cases, and the helpers the topics share.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

mod apps;
mod flatpak;
mod game_library;
mod games;
mod mons;
mod portal;
mod session;
mod theme;
mod ux;

type Fallible<T> = Result<T, Box<dyn Error>>;

/// A temporary folder. In what it writes, `@/` is its path and `REPO` this checkout.
struct Tree(tempfile::TempDir);
impl Tree {
    fn new() -> Tree {
        Tree(tempfile::tempdir().unwrap())
    }
    fn at(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }
    fn fill(&self, text: &str) -> String {
        let root = format!("{}/", self.0.path().display());
        let text = text.replace("@/", &root);
        text.replace("REPO", repo().to_str().unwrap())
    }
    fn put(&self, path: &str, text: &str) {
        write(&self.at(path), &self.fill(text));
    }
    /// A file's text, or nothing when it is absent.
    fn get(&self, path: &str) -> String {
        fs::read_to_string(self.at(path)).unwrap_or_default()
    }
}

/// Skips the case unless these programs, or files given by their whole path, are here.
fn needs(things: &[&str]) -> Check {
    let here = |name: &str| installed(name) || name.starts_with('/') && Path::new(name).exists();
    match things.iter().find(|name| !here(name)) {
        Some(name) => skip(format!("needs {name}")),
        None => Ok(()),
    }
}

/// Asks until it holds, at most this long.
fn wait(seconds: u64, mut holds: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(seconds);
    while !holds() {
        if Instant::now() > end {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
    true
}

/// A table written as text: one row per line, its cells between bars.
fn rows<const N: usize>(table: &'static str) -> Vec<[&'static str; N]> {
    let lines = table.trim().lines();
    let cells = |line: &'static str| line.splitn(N, '|').map(str::trim).collect::<Vec<_>>();
    lines.map(|line| cells(line).try_into().unwrap()).collect()
}

/// Fails unless each line of `wanted` is a whole line of `text`.
fn has_lines(text: &str, wanted: &str) -> Check {
    match wanted
        .lines()
        .find(|line| !text.lines().any(|one| one == *line))
    {
        Some(line) => Err(format!("no line {line}: {text}").into()),
        None => Ok(()),
    }
}

#[test]
fn theme_and_apps() {
    table(
        &[
            apps::CASES,
            flatpak::CASES,
            game_library::CASES,
            game_library::ports::CASES,
            game_library::steam::CASES,
            games::CASES,
            mons::CASES,
            portal::CASES,
            session::CASES,
            theme::CASES,
            ux::CASES,
        ]
        .concat(),
    );
}
