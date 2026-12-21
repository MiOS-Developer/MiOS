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

    /// What a tool named `demo` prints, seen from a child process, and whether it answered.
    fn demo(args: &str, version_file: &std::path::Path) -> (String, bool) {
        let done = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "shared::mios_cli::tests::child", "--nocapture"])
            .env("MIOS_CLI_TEST_ARGS", args)
            .env("MIOS_VERSION_FILE", version_file)
            .output()
            .unwrap();
        assert!(done.status.success());
        let text = String::from_utf8(done.stdout).unwrap();
        let (_, text) = text.split_once("<<<\n").unwrap();
        let (text, answer) = text.split_once(">>>").unwrap();
        (text.into(), answer.starts_with("Some(0)"))
    }

    #[test]
    fn child() {
        if let Ok(args) = std::env::var("MIOS_CLI_TEST_ARGS") {
            let args: Vec<_> = args.split_whitespace().map(String::from).collect();
            let doc = match args[0].as_str() {
                "undocumented" => " \n",
                _ => "\nDoes a thing.\n\nMore.\n",
            };
            println!("<<<");
            let answer = standard_flags("demo", doc, &args);
            println!(">>>{answer:?}");
        }
    }

    #[test]
    fn answers_match_the_python_scaffold() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("VERSION");
        std::fs::write(&file, "\n 1.2.3 \nsecond\n").unwrap();
        let usage = "usage: demo [--help] [--version] [args...]\n\nDoes a thing.\n\nMore.\n";
        assert_eq!(
            demo("--help --version", &file),
            ("demo 1.2.3\n".into(), true)
        );
        assert_eq!(demo("x --help", &file), (usage.into(), true));
        let bare = "usage: demo [--help] [--version] [args...]\n\ndemo -- MiOS tool\n";
        assert_eq!(demo("undocumented --help", &file), (bare.into(), true));
        assert_eq!(demo("-- --help --version", &file), (String::new(), false));
        assert_eq!(demo("--helpful --versions", &file), (String::new(), false));
    }

    #[test]
    fn an_empty_or_missing_version_file_falls_through_to_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty");
        std::fs::write(&empty, " \n").unwrap();
        let (from_missing, answered) = demo("--version", &dir.path().join("missing"));
        assert!(answered && from_missing.len() > "demo \n".len());
        assert_eq!(demo("--version", &empty), (from_missing, true));
    }
}
