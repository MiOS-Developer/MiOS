// AI-hint: insta structured golden masters: the committed container policy and the MIOS_SECURITY_* env projection. A deliberate change fails the snapshot; accept it with `cargo insta review`.
// AI-related: usr/lib/containers/policy.json, automation/lib/globals.sh

use mios_golden::{env_projection, repo_root};

#[test]
fn policy_json() {
    let body = std::fs::read_to_string(repo_root().join("usr/lib/containers/policy.json")).unwrap();
    insta::assert_snapshot!("policy_json", body);
}

#[test]
fn env_projection_security() {
    let g = std::fs::read_to_string(repo_root().join("automation/lib/globals.sh")).unwrap();
    insta::assert_snapshot!(
        "env_projection_security",
        env_projection(&g, "MIOS_SECURITY_").join("\n")
    );
}
