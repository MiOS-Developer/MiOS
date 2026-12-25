// AI-hint: The two checks in front of code mode: whether the deployment turned it on, and whether the sandbox that must run the code is available.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/codemode.py, src/mios-rs/mios-agent-pipe/src/routing/toolexec.rs, usr/libexec/mios/mios-coderun-codemode
use crate::{app::App, kernel::config::is_on, py};
use serde_json::Value;
use std::{os::unix::fs::PermissionsExt, sync::Arc};

/// `[code_mode].enable`, off by default.
pub fn is_enabled(code_mode: &Value) -> bool {
    match code_mode.get("enable") {
        None => false,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(value) => is_on(&py::str(value)),
    }
}

/// Err says why model code must not run: no podman on this App's PATH. `migration` is the `[migration]` table;
/// only a false-like `codemode_require_sandbox` in it turns the check off.
pub fn sandbox_gate(app: &Arc<App>, migration: &Value) -> Result<(), String> {
    let waived = migration
        .get("codemode_require_sandbox")
        .is_some_and(|value| {
            matches!(
                py::str(value).trim().to_lowercase().as_str(),
                "false" | "0" | "no" | "off"
            )
        });
    if waived || on_path(app, "podman") {
        return Ok(());
    }
    Err("podman not on PATH -- sandbox unavailable; refusing to run model code".to_owned())
}

/// `shutil.which(program)` found something.
fn on_path(app: &App, program: &str) -> bool {
    let path = app
        .env()
        .get("PATH")
        .map_or("/bin:/usr/bin", String::as_str);
    std::env::split_paths(path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .any(|dir| {
            std::fs::metadata(dir.join(program))
                .is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn code_mode_is_off_unless_switched_on() {
        for off in [
            json!({}),
            json!(null),
            json!({"enable": false}),
            json!({"enable": "false"}),
            json!({"enable": 0}),
        ] {
            assert!(!is_enabled(&off), "{off}");
        }
        for on in [
            json!({"enable": true}),
            json!({"enable": "true"}),
            json!({"enable": 1}),
        ] {
            assert!(is_enabled(&on), "{on}");
        }
    }

    #[test]
    fn code_runs_only_with_a_sandbox_or_an_explicit_waiver() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        let app = App::for_test("", &[("PATH", path)]);
        for strict in [
            json!(null),
            json!({}),
            json!({"codemode_require_sandbox": true}),
            json!({"codemode_require_sandbox": null}),
            json!({"codemode_require_sandbox": "junk"}),
        ] {
            assert_eq!(
                sandbox_gate(&app, &strict),
                Err(
                    "podman not on PATH -- sandbox unavailable; refusing to run model code"
                        .to_owned()
                ),
                "{strict}"
            );
        }
        for waived in [json!(false), json!(0), json!(" Off ")] {
            let config = json!({"codemode_require_sandbox": waived});
            assert!(sandbox_gate(&app, &config).is_ok(), "{config}");
        }
        let podman = dir.path().join("podman");
        std::fs::write(&podman, "").unwrap();
        assert!(sandbox_gate(&app, &json!({})).is_err(), "not executable");
        std::fs::set_permissions(&podman, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(sandbox_gate(&app, &json!({})).is_ok());
    }
}
