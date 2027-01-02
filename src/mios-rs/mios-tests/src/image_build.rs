// AI-hint: Tests of the image build: one topic per file, each a table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
mod build_steps;
mod core_image;
mod formats;
mod machines;
mod packages;
mod ported_tools;
mod steps;
mod supply_chain;
mod versions;

#[test]
fn core_image() {
    crate::support::table(core_image::CASES);
}

#[test]
fn ported_tools() {
    crate::support::table(ported_tools::CASES);
}

#[test]
fn versions() {
    crate::support::table(versions::CASES);
}

#[test]
fn steps() {
    use steps::*;
    let cases = [
        bakes::CASES,
        checks::CASES,
        devcontainer::CASES,
        early::CASES,
        firmware::CASES,
        hermes::CASES,
        tools::CASES,
    ];
    crate::support::table(&cases.concat());
}
