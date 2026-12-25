// AI-hint: Golden scenario tests pinning the mios-resolver CLI output (stdout and exit code) for the four layer scenarios -- vendor only, vendor+host, vendor+host+user, vendor+mios.d fragment -- against files in tests/golden/.
// AI-related: tools/native/mios-resolver/tests/fixtures/golden/, tools/native/mios-resolver/tests/golden/
//
// Review flow: a deviation fails with a diff; accept an intended one with
// `MIOS_GOLDEN_ACCEPT=1 cargo test -p mios-resolver --test golden_scenarios` and review the git diff.

use std::path::{Path, PathBuf};
use std::process::Command;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Run the CLI with every tier pinned explicitly; `None` leaves a tier absent.
fn run(
    format: &str,
    vendor: &Path,
    vendor_d: Option<&Path>,
    host: Option<&Path>,
    user: Option<&Path>,
) -> (i32, String) {
    let scratch = tempfile::tempdir().unwrap();
    let absent = scratch.path().join("absent");
    let out = Command::new(env!("CARGO_BIN_EXE_mios-resolver"))
        .env_clear()
        .env("LC_ALL", "C")
        .env("MIOS_VENDOR_TOML", vendor)
        .env("MIOS_VENDOR_TOML_D", vendor_d.unwrap_or(&absent))
        .env("MIOS_HOST_TOML", host.unwrap_or(&absent))
        .env("MIOS_HOST_TOML_D", &absent)
        .env("MIOS_USER_TOML", user.unwrap_or(&absent))
        .env("MIOS_USER_TOML_D", &absent)
        .arg(format!("--emit={format}"))
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
    )
}

fn check(name: &str, code: i32, stdout: &str) {
    assert_eq!(code, 0, "{name}: resolver exited {code}");
    let golden = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(format!("{name}.txt"));
    if std::env::var_os("MIOS_GOLDEN_ACCEPT").is_some() {
        std::fs::write(&golden, stdout).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&golden).unwrap_or_else(|_| {
        panic!(
            "missing golden {}; accept with MIOS_GOLDEN_ACCEPT=1",
            golden.display()
        )
    });
    // Key order depends on which crates are built together.
    let read = |text: &str| match name.ends_with("_json") {
        true => serde_json::from_str(text).unwrap(),
        false => serde_json::Value::from(text),
    };
    assert_eq!(
        read(stdout),
        read(&want),
        "{name}: output deviates from {}",
        golden.display()
    );
}

fn scenarios() -> Vec<(&'static str, (i32, String))> {
    let f = fixtures();
    let g = f.join("golden");
    let vendor = f.join("vendor_only.toml");
    let (host, user) = (g.join("host.toml"), g.join("user.toml"));
    let vendor_d = g.join("vendor.d");
    let mut all = Vec::new();
    for fmt in ["install-env", "json"] {
        let tag = fmt.replace('-', "_");
        all.push((
            leak(format!("s1_vendor_only_{tag}")),
            run(fmt, &vendor, None, None, None),
        ));
        all.push((
            leak(format!("s2_host_{tag}")),
            run(fmt, &vendor, None, Some(&host), None),
        ));
        all.push((
            leak(format!("s3_host_user_{tag}")),
            run(fmt, &vendor, None, Some(&host), Some(&user)),
        ));
        all.push((
            leak(format!("s4_fragment_{tag}")),
            run(fmt, &vendor, Some(&vendor_d), None, None),
        ));
    }
    all
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

#[test]
fn four_layer_scenarios_match_their_goldens() {
    for (name, (code, stdout)) in scenarios() {
        check(name, code, &stdout);
    }
}

#[test]
fn overlay_tiers_change_the_result_in_precedence_order() {
    let all = scenarios();
    let get = |n: String| &all.iter().find(|(k, _)| *k == n).unwrap().1 .1;
    // User wins over host, host over vendor, a fragment over the vendor file.
    let mut json = Vec::new();
    for (scenario, present, absent) in [
        ("s1_vendor_only", "8080", "8081"),
        ("s2_host", "8081", "8080"),
        ("s3_host_user", "8082", "8081"),
        ("s4_fragment", "8090", "8080"),
    ] {
        let env = get(format!("{scenario}_install_env"));
        assert!(
            env.contains(present) && !env.contains(absent),
            "{scenario}: {env}"
        );
        json.push(get(format!("{scenario}_json")));
    }
    json.sort();
    json.dedup();
    assert_eq!(json.len(), 4, "two scenarios resolve alike");
}
