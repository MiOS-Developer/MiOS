// AI-hint: Tests of the image build, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;

mod ported_tools;
mod steps;
mod versions;

#[test]
fn image_build() {
    use steps::*;
    let steps = [
        bakes::CASES,
        checks::CASES,
        devcontainer::CASES,
        early::CASES,
        firmware::CASES,
        hermes::CASES,
        tools::CASES,
    ];
    table(&[ported_tools::CASES, versions::CASES, &steps.concat()].concat());
}
