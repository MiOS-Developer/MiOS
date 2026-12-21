// AI-hint: Computer use: POST /v1/computer-use looks at the desktop with the vision model, takes one step, and checks the screen again until the goal is reached, the step budget is spent or nothing changes.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/cua.py, src/mios-rs/mios-agent-pipe/src/dispatch.rs, usr/libexec/mios/mios-smart-resize
use crate::{
    app::{App, Part},
    kernel::config::{cfg_num, toml_section},
};
use axum::Router;
use std::sync::{Arc, Mutex};

/// Width and height in pixels, of the picture the model saw and of the real screen.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Geometry {
    tensor: (f64, f64),
    original: (f64, f64),
}

/// What click coordinates are scaled by.
pub struct Screen {
    /// `[computer_use].hidpi_scale_factor`
    hidpi_scale: f64,
    /// Of the last screenshot.
    geometry: Mutex<Geometry>,
}

impl Part for Screen {
    fn build(app: &App) -> Self {
        Screen {
            hidpi_scale: cfg_num(
                app,
                &toml_section(app, "computer_use"),
                "MIOS_HIDPI_SCALE_FACTOR",
                "hidpi_scale_factor",
                1.0,
            ),
            geometry: Mutex::new(Geometry {
                tensor: (1000.0, 1000.0),
                original: (1920.0, 1080.0),
            }),
        }
    }
}

/// POST /v1/computer-use
pub fn router() -> Router<Arc<App>> {
    todo!("port")
}
