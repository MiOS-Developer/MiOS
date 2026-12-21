// AI-hint: Joins the front door to runtime modules other tools share: the TUI translation service.
// AI-related: usr/lib/mios/mios_translate.py, src/mios-rs/mios-runtime/src/port/mios_translate.rs
use mios_runtime::support::Json;

/// Python's mios_translate.translate. The error text is the Python exception's message.
pub fn translate(_request: &Json) -> Result<Json, String> {
    Err("translation is not linked into this program yet".into())
}
