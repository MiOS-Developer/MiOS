// AI-hint: Two-sided integration tests for [k3s].node_ip projected into the mios-k3s Quadlet's k3s server --node-ip by mios-gen pod-quadlets (ADR-0031).
// AI-doc: usr/share/doc/mios/manual/tools.md
// AI-related: tools/native/mios-gen/src/pod_quadlets.rs, usr/share/mios/mios.toml, tests/fixtures/k3s/node-ip-flag.go
use std::{fs, process::Command};

const VENDOR: &str = r#"[k3s]
node_ip = ""
[security.privileged_quadlets]
root = ["mios-k3s"]
[containers.mios-k3s.Container]
Exec = "server --disable=traefik"
Image = "example.invalid/k3s:fixture"
User = "root"
Group = "root"
Environment = ["K3S_NODE_IP=198.51.100.7"]
"#;

/// The K3s start line written for a host that sets this address, or the refusal.
fn exec_line(vendor: &str, node_ip: &str) -> Result<String, String> {
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| root.path().join(name);
    fs::write(at("vendor.toml"), vendor).unwrap();
    fs::write(at("host.toml"), format!("[k3s]\nnode_ip = {node_ip:?}\n")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_mios-gen"));
    command
        .env_clear()
        .args(["pod-quadlets", "--root"])
        .arg(root.path());
    command
        .env("MIOS_VENDOR_TOML", at("vendor.toml"))
        .env("MIOS_HOST_TOML", at("host.toml"));
    for absent in [
        "MIOS_USER_TOML",
        "MIOS_VENDOR_TOML_D",
        "MIOS_HOST_TOML_D",
        "MIOS_USER_TOML_D",
    ] {
        command.env(absent, at("absent"));
    }
    // The address of the machine that builds must never get in.
    let done = command
        .env("K3S_NODE_IP", "198.51.100.9")
        .env("MIOS_K3S_NODE_IP", "198.51.100.9")
        .output()
        .unwrap();
    if !done.status.success() {
        return Err(String::from_utf8_lossy(&done.stderr).into_owned());
    }
    let unit = fs::read_to_string(at("usr/share/containers/systemd/mios-k3s.container")).unwrap();
    Ok(unit
        .lines()
        .find(|line| line.starts_with("Exec="))
        .unwrap()
        .to_owned())
}

#[test]
fn k3s_starts_with_the_address_the_host_sets() {
    let plain = "Exec=server --disable=traefik";
    let with_address = format!("{plain} --node-ip=198.51.100.8");
    assert_eq!(exec_line(VENDOR, "198.51.100.8"), Ok(with_address));
    assert_eq!(exec_line(VENDOR, "").as_deref(), Ok(plain));
    let fixed = VENDOR.replace("=traefik", "=traefik --node-ip=198.51.100.7");
    for (vendor, address) in [(VENDOR, "not-an-ip"), (&fixed, "198.51.100.8")] {
        let refusal = exec_line(vendor, address).unwrap_err();
        assert!(refusal.contains("[k3s].node_ip"), "{refusal}");
    }
}
