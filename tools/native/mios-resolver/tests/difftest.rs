// AI-hint: Differential proptest harness -- random valid mios.toml documents run through the bash/Python userenv.sh oracle and the native mios-resolver; key set and every value must match, and proptest shrinks a divergence to a minimal document.
// AI-doc: usr/share/doc/mios/manual/root.md
// AI-related: tools/drift-checks.py, the example-based sibling), tools/lib/userenv.sh, usr/lib/mios/mios_toml.py, usr/share/mios/mios.toml
//
// Run: cargo test -p mios-resolver --features difftest --test difftest
// Needs bash + python3 (Linux only; a SOFT step: it skips, loudly, when either is absent).
// Negative control: MIOS_DIFFTEST_MUTATE=1 corrupts the native side's ssh port value; the
// harness must then FAIL and shrink to a document with only a minimal [ports] ssh.
#![cfg(feature = "difftest")]

use proptest::prelude::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Per-process names the harness itself sets or that legitimately differ between tiers.
const IGNORE: &[&str] = &[
    "MIOS_VENDOR_TOML",
    "MIOS_HOST_TOML",
    "MIOS_USER_TOML",
    "MIOS_VENDOR_TOML_D",
    "MIOS_HOST_TOML_D",
    "MIOS_USER_TOML_D",
    "MIOS_ROOT",
    "MIOS_CONFIG_DIR",
    "MIOS_MIGRATION_USE_RUST_RESOLVER_SHELL",
    "MIOS_RESOLVER_NATIVE",
    "MIOS_ROOT_LIB",
    "MIOS_ENV_MIOS_MIGRATION_USE_RUST_RESOLVER_SHELL",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap()
}

fn tool(name: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {name}")])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// `source tools/lib/userenv.sh; env -0` under a scrubbed environment, MIOS_* only.
fn run_tier(
    root: &Path,
    scratch: &Path,
    user_toml: &Path,
    native: bool,
) -> BTreeMap<String, String> {
    let bindir = scratch.join(if native { "bin-native" } else { "bin-none" });
    std::fs::create_dir_all(&bindir).unwrap();
    if native {
        let _ = std::os::unix::fs::symlink(
            env!("CARGO_BIN_EXE_mios-resolver"),
            bindir.join("mios-resolver"),
        );
    }
    let path = format!("{}:/usr/bin:/bin", bindir.display());
    let absent = scratch.join("absent");
    let mut cmd = Command::new("bash");
    cmd.current_dir(root)
        .env_clear()
        .env("PATH", path)
        .env("HOME", scratch)
        .env("MIOS_ROOT", root)
        .env("MIOS_VENDOR_TOML", root.join("usr/share/mios/mios.toml"))
        .env("MIOS_HOST_TOML", &absent)
        .env("MIOS_USER_TOML", user_toml)
        .env("MIOS_VENDOR_TOML_D", absent.join("v.d"))
        .env("MIOS_HOST_TOML_D", absent.join("h.d"))
        .env("MIOS_USER_TOML_D", absent.join("u.d"));
    if !native {
        // Oracle tier: no native binary on PATH, Rust cutover off, Python resolver pinned.
        cmd.env("MIOS_MIGRATION_USE_RUST_RESOLVER_SHELL", "false")
            .env("MIOS_RESOLVER_NATIVE", "0");
    }
    cmd.args(["-c", "source tools/lib/userenv.sh && env -0"]);
    let out = cmd.output().expect("spawn bash");
    assert!(
        out.status.success(),
        "tier native={native} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut map = BTreeMap::new();
    for rec in out.stdout.split(|b| *b == 0) {
        let s = String::from_utf8_lossy(rec);
        if let Some((k, v)) = s.split_once('=') {
            if k.starts_with("MIOS_") && !IGNORE.contains(&k) {
                map.insert(k.to_owned(), v.to_owned());
            }
        }
    }
    map
}

fn word() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9-]{0,11}"
}

fn doc() -> impl Strategy<Value = String> {
    (
        1024u32..9000,           // ports.ssh
        1024u32..9000,           // ports.cockpit
        word(),                  // identity.hostname
        word(),                  // identity.username
        prop::sample::select(vec!["UTC", "Europe/Paris", "America/New_York", "Asia/Tokyo"]),
        prop::sample::select(vec!["us", "de", "fr", "dvorak"]),
        any::<bool>(),           // ai.vllm.enable
        any::<bool>(),           // ai.sglang.enable
        (word(), word()),        // image.sidecars refs
        prop::collection::vec(0u32..=0xFF_FFFF, 3), // colors
    )
        .prop_map(|(ssh, cockpit, host, user, tz, kb, vllm, sg, (sys, k3s), cols)| {
            format!(
                "[ports]\nssh = {ssh}\ncockpit = {cockpit}\n\n[identity]\nhostname = \"{host}\"\nusername = \"{user}\"\n\n\
                 [locale]\ntimezone = \"{tz}\"\nkeyboard_layout = \"{kb}\"\n\n[ai.vllm]\nenable = {vllm}\n\n\
                 [ai.sglang]\nenable = {sg}\n\n[image.sidecars]\nsys = \"localhost/{sys}:latest\"\nk3s = \"docker.io/{k3s}:v1\"\n\n\
                 [colors]\ncanvas = \"#{:06X}\"\nink = \"#{:06X}\"\nbg = \"#{:06X}\"\n",
                cols[0], cols[1], cols[2]
            )
        })
}

fn cases(root: &Path) -> u32 {
    let vendor: toml::Value =
        toml::from_str(&std::fs::read_to_string(root.join("usr/share/mios/mios.toml")).unwrap())
            .unwrap();
    vendor["tests"]["difftest"]["cases"]
        .as_integer()
        .unwrap_or(256) as u32
}

#[test]
fn resolver_matches_userenv_oracle_on_random_documents() {
    if !tool("bash") || !tool("python3") {
        eprintln!("difftest: SKIP -- bash and python3 are required");
        return;
    }
    let root = repo_root();
    let mutate = std::env::var("MIOS_DIFFTEST_MUTATE").is_ok();
    let scratch = tempfile::tempdir().unwrap();
    let user = scratch.path().join("user.toml");
    let config = ProptestConfig {
        cases: cases(&root),
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    proptest!(config, |(text in doc())| {
        std::fs::write(&user, &text).unwrap();
        let oracle = run_tier(&root, scratch.path(), &user, false);
        let mut native = run_tier(&root, scratch.path(), &user, true);
        if mutate {
            // Injected resolver bug: the native side mis-emits the ssh port.
            if let Some(v) = native.get_mut("MIOS_PORTS_SSH") { v.push('0'); }
        }
        let keys_o: Vec<_> = oracle.keys().collect();
        let keys_n: Vec<_> = native.keys().collect();
        prop_assert_eq!(keys_o, keys_n, "emitted key sets diverge");
        for (k, v) in &oracle {
            prop_assert_eq!(Some(v), native.get(k), "value diverges for {}", k);
        }
    });
}
