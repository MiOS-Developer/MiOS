// AI-hint: The Portal's terminal card rules from [theme.edge] and the web terminal page baked from [ttyd].
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_edge.py, automation/41-services.sh, automation/98-drift-checks.sh
use std::{path::Path, sync::Arc};

use crate::app::App;

/// The terminal card rules in their style element; a bad [theme.edge] is logged and gives an empty text.
pub fn style_block(app: &Arc<App>) -> String {
    todo!("port")
}

/// The command line the image build and the drift checks use; returns the exit status.
/// `tree` is the root of the checkout or image that holds the vendor configuration and the goldens.
pub fn main(app: &Arc<App>, tree: &Path, args: &[String]) -> i32 {
    todo!("port")
}
