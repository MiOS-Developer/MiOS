// AI-hint: Tests of the image build, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;

mod ported_tools;
mod versions;

#[test]
fn image_build() {
    table(&[ported_tools::CASES, versions::CASES].concat());
}
