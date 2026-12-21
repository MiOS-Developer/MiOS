// AI-hint: mios-probe and mios-mok as a library, so miosd can run both ([build.native.folded]).
// AI-related: src/mios-rs/mios-probe/src/main.rs, src/mios-rs/mios-probe/src/mok.rs, src/mios-rs/miosd/src/folded.rs
pub mod mok;
#[path = "main.rs"]
pub mod probe;
