// AI-hint: A run of mios-template-conform prints its count on stdout and one spanned, explained diagnostic per bad file on stderr.
// AI-related: tools/native/mios-template-conform/src/diag.rs, tools/native/mios-template-conform/src/main.rs
use std::{fs, path::Path, process::Command};

const CONFIG: &str = "[ai_tag]
max_unconforming = 10
[templates.unit]
match = '^etc/.*\\.service$'
comment = 'hash'
required_header = true
required_markers = ['[Install]']
";

#[test]
fn a_bad_file_is_shown_with_its_line_and_the_way_to_fix_it() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("diagnostics");
    fs::remove_dir_all(&root).ok();
    fs::create_dir_all(root.join("usr/share/mios/templates")).unwrap();
    fs::create_dir_all(root.join("etc")).unwrap();
    fs::write(root.join("usr/share/mios/mios.toml"), CONFIG).unwrap();
    fs::write(
        root.join("usr/share/mios/templates/unit"),
        "unit template\n",
    )
    .unwrap();
    let no_header = [
        "etc/a.service: Missing AI-hint header (required by unit)",
        "mios::conform::missing_header",
        "[Unit]",
        "mios new unit",
    ];
    let no_install = ["mios::conform::missing_marker", "add an [Install] section"];
    for (body, wanted) in [
        ("# héllo unit\n\n[Unit]\nX=1\n[Install]\n", &no_header[..]),
        ("# AI-hint: x\n[Unit]\nX=1\n", &no_install),
        ("# AI-hint: x\n[Unit]\n[Install]\n", &[]),
    ] {
        fs::write(root.join("etc/a.service"), body).unwrap();
        let ran = Command::new(env!("CARGO_BIN_EXE_mios-template-conform"))
            .arg("--root")
            .arg(&root)
            .output()
            .unwrap();
        let out = String::from_utf8(ran.stdout).unwrap();
        let err = String::from_utf8(ran.stderr).unwrap();
        assert!(ran.status.success(), "{err}");
        let count = format!(
            "unconforming={} ceiling=10\n",
            i32::from(!wanted.is_empty())
        );
        assert!(
            out.starts_with("[conformance] checked=") && out.ends_with(&count),
            "{out}"
        );
        assert_eq!(out.lines().count(), 1, "{out}");
        assert_eq!(err.contains("mios::conform"), !wanted.is_empty(), "{err}");
        for text in wanted {
            assert!(err.contains(text), "no {text} in: {err}");
        }
    }
}
