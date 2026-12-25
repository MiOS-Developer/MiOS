// AI-hint: Runs mios-diagnostics on good and bad settings files: exit code, the marked line and the length of the mark.
// AI-related: tools/native/mios-diagnostics/src/lib.rs, usr/share/mios/mios.toml
use std::process::Command;

fn check(file: &str) -> (Option<i32>, String) {
    let program = env!("CARGO_BIN_EXE_mios-diagnostics");
    let done = Command::new(program)
        .args(["check", file])
        .output()
        .unwrap();
    (done.status.code(), String::from_utf8(done.stderr).unwrap())
}

fn check_text(name: &str, text: &str) -> (Option<i32>, String) {
    let file = format!("{}/{name}.toml", env!("CARGO_TARGET_TMPDIR"));
    std::fs::write(&file, text).unwrap();
    check(&file)
}

#[test]
fn a_bad_value_is_refused_and_marked_at_its_line() {
    let second_scope = "[[security.sigstore.scopes]]\ntype = \"reject\"\n[[security.sigstore.scopes]]\ntype = \"nope\"\n";
    for (text, what, line, value) in [
        (
            "# h\u{e9}llo \u{fc}n\u{ef}\n[security.sigstore]\npolicy_mode = \"insecureAcceptEverything\"\n",
            "[security.sigstore].policy_mode",
            " 3 | policy_mode = ",
            "\"insecureAcceptEverything\"",
        ),
        ("[pods.a]\nnetwork = \"host\"\nmembers = \"x\"\n", "[pods.a].members", " 3 | members = ", "\"x\""),
        (second_scope, "[security.sigstore.scopes].type", " 4 | type = ", "\"nope\""),
    ] {
        let (code, said) = check_text("bad", text);
        assert_eq!(code, Some(1), "{said}");
        for part in ["mios::ssot::invalid_value", what, &format!("{line}{value}\n"), "help:"] {
            assert!(said.contains(part), "no {part} in:\n{said}");
        }
        // One place under the value is the tick that leads to the label.
        assert_eq!(said.matches('^').count(), value.len() - 1, "{said}");
    }
}

#[test]
fn good_values_and_the_shipped_settings_pass() {
    let shipped = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../usr/share/mios/mios.toml"
    );
    let good = check_text("good", "[security.sigstore]\npolicy_mode = \"reject\"\n");
    for (code, said) in [good, check(shipped)] {
        assert_eq!(code, Some(0), "{said}");
    }
    assert_eq!(check_text("broken", "[a").0, Some(1));
}
