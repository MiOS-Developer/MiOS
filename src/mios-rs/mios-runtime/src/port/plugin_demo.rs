// AI-hint: Sample dynamic plugin demonstrating plugin loader discovery and execution.
// AI-related: usr/libexec/mios/plugins/plugin-demo.py, tools/native/mios-agent-relay/src/front/verbs.rs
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
    use super::answer;

    #[test]
    fn greets_or_answers_in_json() {
        let hello = "Hello from MiOS dynamic plugin system!\n";
        for (args, expected) in [
            (vec![], hello),
            // Only the exact flag asks for JSON.
            (vec!["--json=1", "--help"], hello),
            (
                vec!["a", "--json", "é\"\t😀"],
                concat!(
                    r#"{"plugin": "plugin-demo", "status": "active", "args": ["a", "--json", "\u00e9\"\t\ud83d\ude00"]}"#,
                    "\n"
                ),
            ),
        ] {
            let args: Vec<_> = args.into_iter().map(str::to_owned).collect();
            let mut out = Vec::new();
            assert_eq!(answer(&mut out, &args), 0, "{args:?}");
            assert_eq!(String::from_utf8(out).unwrap(), expected, "{args:?}");
        }
        // Output that cannot be written fails.
        assert_eq!(answer(&mut [0u8; 4][..], &[]), 1);
    }
}
