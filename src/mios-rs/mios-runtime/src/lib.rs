// AI-hint: MiOS runtime helpers and daemons ported from Python; miosd links this crate and answers to each tool's name.
// AI-related: src/mios-rs/miosd/src/main.rs, src/mios-rs/mios-runtime/src/port/mod.rs
//! `miosd run NAME [ARGS]`, or a link to miosd named after the tool, runs the ported program.
mod json_parse;
pub mod port;
pub mod shared;
pub mod support;

/// The base name a tool is installed under (`mios-foo`, `foo.py`) and its entry point.
/// The entry point gets the arguments after the program name and returns the exit status.
pub type Tool = (&'static str, fn(&[String]) -> i32);

pub fn find(name: &str) -> Option<Tool> {
    port::ALL
        .iter()
        .flat_map(|tools| tools.iter())
        .copied()
        .find(|tool| tool.0 == name)
}

/// This process's arguments. One that is not UTF-8 is read lossily, where std::env::args() panics.
pub fn arguments() -> Vec<String> {
    std::env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

/// Run the tool `args` names, or return None when this is an ordinary miosd call.
pub fn dispatch(args: &[String]) -> Option<i32> {
    let base = |path: &String| path.rsplit('/').next().unwrap_or_default().to_owned();
    if let Some(tool) = args.first().and_then(|program| find(&base(program))) {
        return Some(tool.1(&args[1..]));
    }
    if args.get(1).map(String::as_str) != Some("run") {
        return None;
    }
    let Some(name) = args.get(2) else {
        for tool in port::ALL.iter().flat_map(|tools| tools.iter()) {
            println!("{}", tool.0);
        }
        return Some(0);
    };
    match find(name) {
        Some(tool) => Some(tool.1(&args[3..])),
        None => {
            eprintln!("miosd run: no tool named {name}");
            Some(2)
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn tool_names_are_unique_and_other_calls_are_left_to_miosd() {
        let mut names: Vec<_> = crate::port::ALL
            .iter()
            .flat_map(|t| t.iter())
            .map(|t| t.0)
            .collect();
        names.sort_unstable();
        let total = names.len();
        names.dedup();
        assert_eq!(names.len(), total, "two modules answer to one name");
        for (call, code) in [
            (&["miosd", "status"][..], None),
            (&["miosd", "run", "no-such-tool"], Some(2)),
        ] {
            let args: Vec<String> = call.iter().map(|arg| arg.to_string()).collect();
            assert_eq!(crate::dispatch(&args), code, "{call:?}");
        }
    }
}
