// AI-hint: Sample dynamic plugin demonstrating plugin loader discovery and execution.
// AI-related: usr/libexec/mios/plugins/plugin-demo.py, usr/lib/mios/cli/plugin_loader.py
use crate::support::Json;
use std::io::Write;

pub const TOOLS: &[crate::Tool] = &[("plugin-demo.py", main)];

fn reply(args: &[String]) -> String {
    if !args.iter().any(|arg| arg == "--json") {
        return "Hello from MiOS dynamic plugin system!".into();
    }
    let text = |value: &str| Json::Str(value.into());
    Json::Dict(vec![
        ("plugin".into(), text("plugin-demo")),
        ("status".into(), text("active")),
        (
            "args".into(),
            Json::List(args.iter().map(|arg| text(arg)).collect()),
        ),
    ])
    .dumps(false, true)
}

fn main(args: &[String]) -> i32 {
    answer(std::io::stdout(), args)
}

fn answer(mut out: impl Write, args: &[String]) -> i32 {
    match writeln!(out, "{}", reply(args)) {
        Ok(()) => 0,
        Err(error) => {
            // Standard error may be closed as well; the status still reports the failure.
            let _ = writeln!(std::io::stderr(), "plugin-demo: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{answer, reply};

    #[test]
    fn replies_match_the_python() {
        let ask = |args: &[&str]| reply(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        assert_eq!(ask(&[]), "Hello from MiOS dynamic plugin system!");
        // Only the exact flag asks for JSON.
        assert_eq!(ask(&["--json=1", "--help"]), ask(&[]));
        assert_eq!(
            ask(&["a", "--json", "é\"\t😀"]),
            r#"{"plugin": "plugin-demo", "status": "active", "args": ["a", "--json", "\u00e9\"\t\ud83d\ude00"]}"#
        );
    }

    #[test]
    fn output_that_cannot_be_written_fails() {
        assert_eq!(answer(Vec::new(), &[]), 0);
        assert_eq!(answer(&mut [0u8; 4][..], &[]), 1);
    }
}
