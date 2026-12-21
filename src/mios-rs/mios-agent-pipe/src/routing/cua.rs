// AI-hint: Computer use: POST /v1/computer-use looks at the desktop with the vision model, takes one step, and checks the screen again until the goal is reached, the step budget is spent or nothing changes.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/cua.py, src/mios-rs/mios-agent-pipe/src/routing/dispatch.rs, usr/libexec/mios/mios-smart-resize
use crate::app::{App, Part};
use axum::Router;
use std::sync::{Arc, Mutex};

/// Width and height in pixels, of the picture the model saw and of the real screen.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Geometry {
    tensor: (f64, f64),
    original: (f64, f64),
}

/// The geometry of the last screenshot, which click coordinates are scaled by.
pub struct Screen(Mutex<Geometry>);

impl Part for Screen {
    fn build(_app: &App) -> Self {
        Screen(Mutex::new(Geometry {
            tensor: (1000.0, 1000.0),
            original: (1920.0, 1080.0),
        }))
    }
}

/// POST /v1/computer-use
pub fn router() -> Router<Arc<App>> {
    todo!("port")
}
