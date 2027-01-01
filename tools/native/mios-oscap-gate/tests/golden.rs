// AI-hint: Golden parity test: the Rust gate must reproduce the retired python gate's count and exit code over tests/fixtures/*.xml (tests/golden.txt rows: fixture gate count rc; empty count = unparseable, rc 2).
// AI-related: golden.txt, fixtures/, ../src/lib.rs
use mios_oscap_gate::{evaluate, normalize_gate};

#[test]
fn matches_python_golden() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests");
    let golden = std::fs::read_to_string(format!("{dir}/golden.txt")).unwrap();
    let mut rows = 0;
    for line in golden.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let xml = std::fs::read_to_string(format!("{dir}/fixtures/{}", f[0])).unwrap();
        let (count, rc) = match evaluate(&xml, f[1]) {
            Ok(v) => (v.count.to_string(), u8::from(v.count > 0)),
            Err(_) => (String::new(), 2),
        };
        let (want_count, want_rc) = if f.len() == 3 {
            ("", f[2])
        } else {
            (f[2], f[3])
        };
        assert_eq!(
            (count.as_str(), rc.to_string()),
            (want_count, want_rc.to_string()),
            "{line}"
        );
        rows += 1;
    }
    assert!(rows >= 28);
}

#[test]
fn unknown_gate_falls_back_to_high() {
    assert_eq!(normalize_gate(Some(" BOGUS ")), "high");
    assert_eq!(normalize_gate(Some(" ANY ")), "any");
    assert_eq!(normalize_gate(None), "high");
}

#[test]
fn the_program_prints_the_count_and_never_passes_a_report_it_cannot_read() {
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/");
    for (args, want) in [
        (&["xccdf-clean.xml"][..], (0, "0\n")),
        (&["arf-mixed.xml", "medium"], (1, "3\n")),
        (&["malformed.xml", "high"], (2, "")),
        (&["missing.xml", "high"], (2, "")),
        (&[], (2, "")),
    ] {
        let done = std::process::Command::new(env!("CARGO_BIN_EXE_mios-oscap-gate"))
            .current_dir(fixtures)
            .args(args)
            .output()
            .unwrap();
        let out = String::from_utf8(done.stdout).unwrap();
        assert_eq!(
            (done.status.code().unwrap(), out.as_str()),
            want,
            "{args:?}"
        );
    }
}
