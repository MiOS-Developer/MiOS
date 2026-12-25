// AI-hint: Names the modes a routed turn can be dispatched to.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/dispatcher.py, src/mios-rs/mios-agent-pipe/src/routing/router.rs, src/mios-rs/mios-agent-pipe/src/routing/chat.rs
use super::router::Mode;

/// `_KERNEL.dispatcher.modes()`, sorted. `_KERNEL.dispatcher.run` is a `match decision.mode` in chat.rs, which owns
/// the handlers and the turn they share; `Mode` leaves no unknown mode to fall back from.
pub fn modes() -> [&'static str; 5] {
    [
        Mode::Agent,
        Mode::Chat,
        Mode::Dag,
        Mode::Dispatch,
        Mode::MultiTask,
    ]
    .map(Mode::as_str)
}

#[cfg(test)]
mod tests {
    #[test]
    fn modes_are_the_sorted_names_of_the_handlers() {
        let wired = ["agent", "chat", "dag", "dispatch", "multi_task"];
        assert_eq!(super::modes(), wired);
    }
}
