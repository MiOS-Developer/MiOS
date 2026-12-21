// AI-hint: The mios-mon entry: picks the workspace view its arguments ask for and runs the agent client chooser.
// AI-related: usr/libexec/mios/mios-mon.py, usr/lib/mios/mios_agent_tui.py, tools/native/mios-controls/src/feed.rs
#![allow(dead_code)]

/// Runs when called as mios-mon or mios-mon.py, or as `mios-controls run mios-mon ARGS`; None for every other call.
pub fn dispatch(argv: &[String]) -> Option<u8> {
    let base = argv.first()?.rsplit('/').next()?;
    let args = match base {
        "mios-mon" | "mios-mon.py" => &argv[1..],
        _ if argv.get(1).map(String::as_str) == Some("run")
            && matches!(
                argv.get(2).map(String::as_str),
                Some("mios-mon" | "mios-mon.py")
            ) =>
        {
            &argv[3..]
        }
        _ => return None,
    };
    Some(main(args))
}
fn main(_args: &[String]) -> u8 {
    eprintln!("mios-mon: not ported yet");
    2
}
