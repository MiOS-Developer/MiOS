// AI-hint: Two-sided integration tests for [k3s].node_ip projected into the mios-k3s Quadlet's k3s server --node-ip by mios-gen pod-quadlets (ADR-0031).
// AI-doc: usr/share/doc/mios/manual/tools.md
// AI-related: tools/native/mios-gen/src/pod_quadlets.rs, usr/share/mios/mios.toml, tests/fixtures/k3s/node-ip-flag.go
// Exercise the real compiled generator, not a mocked projector or a live host.
use std::process::Command;

#[test]
fn k3s_node_ip_cli_controls() {
    let output = Command::new("python3")
        .args([
            "-I",
            "-c",
            include_str!("../../../../tests/fixtures/k3s/node_ip_check.py"),
            "--generator",
            env!("CARGO_BIN_EXE_mios-gen"),
        ])
        .output()
        .expect("the native test SDK requires python3 for the CLI fixture");
    assert!(
        output.status.success(),
        "K3s CLI controls failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
