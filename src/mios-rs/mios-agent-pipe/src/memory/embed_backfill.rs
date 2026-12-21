// AI-hint: One-shot worker that re-embeds database rows whose vector is missing or was made under another embedding identity.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/memory/embed_backfill.py, usr/lib/systemd/system/mios-embed-backfill.service
use crate::app::App;
use futures_util::future::BoxFuture;
use std::sync::Arc;

/// `python -m mios_pipe.memory.embed_backfill`: one bounded pass over every embeddable table.
pub fn main<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}
