// AI-hint: The programs this crate stands in for; mios-agent-relay answers to each one's name.
// AI-related: tools/native/mios-agent-relay/src/main.rs, src/mios-rs/mios-runtime/src/lib.rs
//! `mios-agent-relay run NAME [ARGS]`, or a link to it named after the program, as miosd does for mios-runtime.
use std::{future::Future, sync::Arc};

use crate::{
    app::{process_env, App},
    audio_stream,
    memory::embed_backfill,
    observability::audit,
    opencode_gateway,
    routing::{portal_assets, portal_edge, router, toolcatalogue},
    scheduler::stress,
    server,
    transport::grammar_check,
};

/// A program's name and entry point; the entry point gets the arguments after the name.
type Tool = (&'static str, fn(&[String]) -> i32);

const TOOLS: &[Tool] = &[
    ("mios-agent-pipe", |args| match args {
        [flag] if flag == grammar_check::CHILD_FLAG => grammar_check::child(),
        _ => server::run::main(args.to_vec()),
    }),
    ("mios-opencode-gateway", |_| {
        on_runtime(|app| async move { opencode_gateway::main(&app).await })
    }),
    ("mios-embed-backfill", |_| {
        on_runtime(|app| async move {
            embed_backfill::main(&app).await;
            Ok(())
        })
    }),
    ("mios-portal-edge", |args| {
        let (app, tree) = tool();
        portal_edge::main(&app, &tree, args)
    }),
    ("mios-portal-icons", |args| {
        let (app, tree) = tool();
        portal_assets::icons_main(&app, &tree, args)
    }),
    ("mios-chain-verify", audit::main),
    ("mios-audio-stream", audio_stream::main),
    ("mios-stresstest", stress::main),
    ("mios-router-parity", router::parity_main),
    ("mios-tool-catalogue", |args| {
        toolcatalogue::main(&tool().0, args)
    }),
];

/// The settings of a tool that is no part of the server, and the tree it works on.
/// Such a tool counts an empty MIOS_* variable as set.
fn tool() -> (Arc<App>, String) {
    let app = App::with_env(process_env());
    let tree = app
        .env()
        .get("MIOS_TOML_ROOT")
        .filter(|tree| !tree.is_empty());
    let tree = tree.map_or("/", String::as_str).to_owned();
    (app, tree)
}

fn on_runtime<F: Future<Output = Result<(), String>>>(work: impl FnOnce(Arc<App>) -> F) -> i32 {
    let app = App::from_process();
    let done = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
        .and_then(|runtime| runtime.block_on(work(app)));
    match done {
        Ok(()) => 0,
        Err(why) => {
            crate::error!("{why}");
            1
        }
    }
}

/// Run the program `args` names, or return None when it is none of ours.
/// Call it before the process starts any thread: the server takes systemd's variables out of the environment.
pub fn dispatch(args: &[String]) -> Option<i32> {
    let find = |name: &str| TOOLS.iter().find(|tool| tool.0 == name);
    let program = args.first()?.rsplit('/').next().unwrap_or_default();
    if let Some(tool) = find(program) {
        return Some(tool.1(&args[1..]));
    }
    if args.get(1).map(String::as_str) != Some("run") {
        return None;
    }
    // A name this crate does not know belongs to the relay's other programs, which print the usage.
    let tool = find(args.get(2)?)?;
    Some(tool.1(&args[3..]))
}

#[cfg(test)]
mod tests {
    use super::dispatch;

    #[test]
    fn only_a_named_program_is_taken_from_the_relay() {
        for (args, want) in [
            (
                &["/usr/libexec/mios/mios-agent-relay", "--state", "run"][..],
                None,
            ),
            (&["mios-agent-relay"], None),
            (&["mios-agent-relay", "run"], None),
            (&["mios-agent-relay", "run", "mios-mcp-server"], None),
            (&["/usr/libexec/mios/mios-tool-catalogue"], Some(2)),
            (&["mios-agent-relay", "run", "mios-audio-stream"], Some(2)),
            (&["usr/libexec/mios/mios-stresstest", "--nope"], Some(2)),
            (
                &["mios-agent-relay", "run", "mios-chain-verify", "--table=x"],
                Some(2),
            ),
        ] {
            let args: Vec<_> = args.iter().map(|arg| arg.to_string()).collect();
            assert_eq!(dispatch(&args), want, "{args:?}");
        }
    }
}
