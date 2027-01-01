// AI-hint: The agent front door: what mios-mcp-server, mios and @ run, one module per part.
// AI-related: usr/libexec/mios/mios-mcp-server, usr/lib/mios/mios_worker_launch.py, usr/bin/mios, usr/bin/@, tools/native/mios-agent-relay/src/main.rs
//! `mios-agent-relay run NAME [ARGS]`, or a link to mios-agent-relay with that name, runs the program.
pub mod adopt;
pub mod agents;
pub mod agy;
pub mod ancestry;
pub mod argv;
pub mod at;
pub mod boot;
pub mod bridge;
pub mod catalog;
pub mod chat;
pub mod client;
pub mod clients;
pub mod common;
pub mod delivery;
pub mod desk;
pub mod dispatch;
pub mod entry;
pub mod evidence;
pub mod ext;
pub mod federation;
pub mod fleet;
pub mod headctx;
pub mod http;
pub mod install;
pub mod ledger;
pub mod mail;
pub mod names;
pub mod nested;
pub mod observe;
pub mod panes;
pub mod proto;
pub mod recover;
pub mod relay;
pub mod release;
pub mod server;
pub mod trust;
pub mod verbs;
pub mod worker;
pub mod wsd;

type Program = fn(&[String]) -> i32;

fn find(name: &str) -> Option<Program> {
    match name {
        "mios-mcp-server" => Some(|args| entry::main(&args[1..])),
        "mios" => Some(verbs::main),
        "mios-workspace-dispatch" => Some(wsd::main),
        "@" => Some(at::main),
        _ => None,
    }
}

/// Run the program ARGS names, or return None when this is an ordinary relay call.
pub fn dispatch(args: &[String]) -> Option<i32> {
    let base = args.first()?.rsplit('/').next()?;
    if let Some(program) = find(base) {
        return Some(program(args));
    }
    if args.get(1).map(String::as_str) != Some("run") {
        return None;
    }
    match args.get(2).and_then(|name| find(name)) {
        Some(program) => Some(program(&args[2..])),
        None => {
            eprintln!(
                "usage: mios-agent-relay run mios-mcp-server|mios|mios-workspace-dispatch|@|mios-agent-pipe|mios-opencode-gateway|mios-embed-backfill|mios-portal-edge [ARGS]"
            );
            Some(2)
        }
    }
}
