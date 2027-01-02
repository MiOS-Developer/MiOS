// AI-hint: Answers --help and --version for every ported tool, under the names the Python scaffold used.
// AI-related: usr/libexec/mios/mios_cli.py, src/mios-rs/mios-runtime/src/support.rs
pub use crate::support::version as version_string;

/// `support::standard_flags`, naming the tool in --help when it has no usage text.
pub fn standard_flags(program: &str, doc: &str, args: &[String]) -> Option<i32> {
    let unnamed = format!("{program} -- MiOS tool");
    let doc = if doc.trim().is_empty() { &unnamed } else { doc };
    crate::support::standard_flags(program, doc, args)
}

pub const TOOLS: &[crate::Tool] = &[];

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, fs, process::Command};

    /// Starts itself again with MIOS_CLI_TEST_ARGS set to see what a tool named `demo` prints.
    #[test]
    fn help_and_version_match_the_python_scaffold() {
        if let Ok(args) = env::var("MIOS_CLI_TEST_ARGS") {
            let args: Vec<_> = args.split_whitespace().map(String::from).collect();
            let doc = match args[0].as_str() {
                "undocumented" => " \n",
                _ => "\nDoes a thing.\n\nMore.\n",
            };
            println!("<<<");
            let answer = standard_flags("demo", doc, &args);
            println!(">>>{answer:?}");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("VERSION"), "\n 1.2.3 \nsecond\n").unwrap();
        fs::write(dir.path().join("empty"), " \n").unwrap();
        let demo = |args: &str, version_file: &str| {
            let done = Command::new(env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("shared::mios_cli::tests::help_and_version_match_the_python_scaffold")
                .env("MIOS_CLI_TEST_ARGS", args)
                .env("MIOS_VERSION_FILE", dir.path().join(version_file))
                .output()
                .unwrap();
            assert!(done.status.success(), "{args}");
            let text = String::from_utf8(done.stdout).unwrap();
            let (_, text) = text.split_once("<<<\n").unwrap();
            let (text, answer) = text.split_once(">>>").unwrap();
            (text.to_owned(), answer.starts_with("Some(0)"))
        };
        // Without a usable file the version is this machine's own.
        let (own, answered) = demo("--version", "missing");
        assert!(answered && own.len() > "demo \n".len(), "{own}");
        let usage = "usage: demo [--help] [--version] [args...]\n\nDoes a thing.\n\nMore.\n";
        let bare = "usage: demo [--help] [--version] [args...]\n\ndemo -- MiOS tool\n";
        for (args, version_file, text, answered) in [
            ("--version", "empty", own.as_str(), true),
            ("--help --version", "VERSION", "demo 1.2.3\n", true),
            ("x --help", "VERSION", usage, true),
            ("undocumented --help", "VERSION", bare, true),
            ("-- --help --version", "VERSION", "", false),
            ("--helpful --versions", "VERSION", "", false),
        ] {
            assert_eq!(demo(args, version_file), (text.into(), answered), "{args}");
        }
    }
}
