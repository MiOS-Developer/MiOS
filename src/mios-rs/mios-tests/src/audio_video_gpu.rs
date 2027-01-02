// AI-hint: Tests of sound, speech, cameras, wallpapers and GPU set-up, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;

mod cdi;
mod gpu;
mod hardware;
mod sound_and_camera;
mod speech_to_text;
mod virtual_machines;

#[test]
fn audio_video_gpu() {
    table(
        &[
            cdi::CASES,
            gpu::CASES,
            hardware::CASES,
            sound_and_camera::CASES,
            speech_to_text::CASES,
            virtual_machines::CASES,
        ]
        .concat(),
    );
}
