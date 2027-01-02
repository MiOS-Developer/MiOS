// AI-hint: Tests of Hyprland, its plugins, the 3D view and frame rates, one topic file each, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::table;
use std::collections::BTreeSet;

mod bindings;
mod compositor;
mod framerate;
mod glass;
mod lamp;
mod live;
mod outputs;
mod pip;
mod room;
mod room_effects;
mod shaderglass;
mod wallpaper;

/// The part of `whole` from `start` up to the next `end`.
fn part<'a>(whole: &'a str, start: &str, end: &str) -> &'a str {
    let from = whole.split_once(start).expect(start).1;
    from.split_once(end).expect(end).0
}
/// Every text the group of `pattern` matches.
fn found(pattern: &str, whole: &str) -> BTreeSet<String> {
    let pattern = regex::Regex::new(pattern).unwrap();
    let all = pattern.captures_iter(whole);
    all.map(|c| c[1].to_string()).collect()
}

#[test]
fn hyprland_and_3d() {
    table(
        &[
            bindings::CASES,
            compositor::CASES,
            framerate::CASES,
            glass::CASES,
            lamp::CASES,
            outputs::CASES,
            pip::CASES,
            room::CASES,
            room_effects::CASES,
            shaderglass::CASES,
            wallpaper::CASES,
        ]
        .concat(),
    );
}

#[test]
fn hyprland_and_3d_live() {
    table(&live::CASES.concat());
}
