// AI-hint: Joins the front door to runtime modules other tools share: the TUI translation service.
// AI-related: usr/lib/mios/mios_translate.py, src/mios-rs/mios-runtime/src/port/mios_translate.rs
pub use mios_runtime::port::mios_translate::translate;
