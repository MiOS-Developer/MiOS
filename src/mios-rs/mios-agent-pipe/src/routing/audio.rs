// AI-hint: The /v1/audio routes: speech from the local text-to-speech service and transcriptions from the local speech-to-text service.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/audio.py, src/mios-rs/mios-agent-pipe/src/http.rs
use crate::app::App;
use std::sync::Arc;

/// POST /v1/audio/speech and POST /v1/audio/transcriptions.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
