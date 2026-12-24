// AI-hint: Tests of sound, cameras, wallpapers and GPU set-up, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;

const CASES: &[Case] = &[];
#[test]
fn audio_video_gpu() {
    table(CASES);
}
