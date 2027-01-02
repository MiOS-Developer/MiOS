// AI-hint: Tests of the text sweep: what it reports, what it rewrites and the files it leaves alone.
// AI-related: tools/native/mios-ascii-sweep/src/main.rs
use std::{fs, path::Path, process::Command};

const SAMPLE: &str = "x — y “q” ✅ ok ⚠️ w ⚠ \u{1F680} r → ┌─┐ ✨ z…\u{200b} €5\n";
const SWEPT: &str = "x -- y \"q\" [ok] ok [!] w [!]  r -> +-+  z... EUR5\n";

#[test]
fn only_text_files_are_reported_and_rewritten() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sweep");
    let nul = format!("\0{SAMPLE}");
    let left: [(&str, &[u8]); 3] = [
        ("bad.py", b"\xff\xfe\xe2\x80\x94"),
        ("z.md", nul.as_bytes()),
        ("pic.png", SAMPLE.as_bytes()),
    ];
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("n.md"), SAMPLE).unwrap();
    for (name, bytes) in left {
        fs::write(dir.join(name), bytes).unwrap();
    }
    let run = |line: &str| {
        let mut sweep = Command::new(env!("CARGO_BIN_EXE_mios-ascii-sweep"));
        let out = sweep.args(line.split(' ')).current_dir(&dir).output();
        let out = out.unwrap();
        (out.status.code(), String::from_utf8(out.stdout).unwrap())
    };
    let counts = "n.md: decorative_emoji=1, status_emoji=3, status_emoji_pair=1, typographic=";
    for (line, code, want, text) in [
        ("--bogus", 2, "", SAMPLE),
        ("--paths n.md", 0, "[dry-run] touched 1 files;", SAMPLE),
        ("--paths n.md", 0, counts, SAMPLE),
        (
            "--apply --paths bad.py z.md pic.png missing.md",
            0,
            "[apply] touched 0 files;",
            SAMPLE,
        ),
        ("--apply --paths n.md", 0, "[apply] touched 1 files;", SWEPT),
    ] {
        let (got, said) = run(line);
        assert_eq!(got, Some(code), "{line}");
        assert!(said.contains(want), "{line}: {said}");
        assert_eq!(
            fs::read_to_string(dir.join("n.md")).unwrap(),
            text,
            "{line}"
        );
    }
    for (name, bytes) in left {
        assert_eq!(fs::read(dir.join(name)).unwrap(), bytes, "{name}");
    }
}
