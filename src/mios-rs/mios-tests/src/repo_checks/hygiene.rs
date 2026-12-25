// AI-hint: Tests of test, task-list and tracked-file hygiene.
// AI-related: src/mios-rs/mios-tests/src/repo_checks.rs, src/mios-rs/mios-tests/src/support.rs
use crate::support::*;

/// Prose about an upstream program, whose version is not MiOS's.
const THIRD_PARTY: &str = "tools/patches/guacamole/README.md";

pub const CASES: &[Case] = &[
    ("the shipped tree passes its standing gates", || {
        let root = repo().to_str().unwrap();
        for check in [
            "ratchet-direction",
            "credential-literals",
            "signature-policy",
        ] {
            native("mios-gate").args([check, "--root", root]).ok()?;
        }
        Ok(())
    }),
    (
        "the files shared with the bootstrap repo are the same",
        || {
            let sync = native("mios-gen").args(["bootstrap-sync", "--root"]);
            let mut sync = sync.args([repo().to_str().unwrap(), "--check"]);
            if let Some(tree) = std::env::var_os("MIOS_BOOTSTRAP_ROOT") {
                sync = sync.env("MIOS_BOOTSTRAP_ROOT", tree);
            }
            let sync = sync.done()?;
            let all = sync.out + &sync.err;
            if all.contains("bootstrap repo absent") {
                return skip("no mios-bootstrap checkout: set MIOS_BOOTSTRAP_ROOT");
            }
            assert_eq!(sync.code, 0, "{all}");
            Ok(())
        },
    ),
];

/// Standing gates that the shipped tree does not pass yet.
const BROKEN: &[Case] = &[
    ("no version literal beside the shipped one", || {
        let root = repo().to_str().unwrap();
        let gate = native("mios-gate").args(["version-literals-ssot", "--root", root]);
        let done = gate.done()?;
        let all = done.out + &done.err;
        let own = |line: &str| !line.trim().is_empty() && !line.contains(THIRD_PARTY);
        if done.code == 0 || (done.code == 1 && !all.lines().any(own)) {
            return Ok(());
        }
        Err(format!("exit {}\n{all}", done.code).into())
    }),
    ("every test file is registered once", || {
        let gate = native("mios-gate").args(["ci-suites.py", "--check"]);
        gate.env("MIOS_DRIFT_ROOT", repo()).ok().map(drop)
    }),
];
#[test]
#[ignore = "third-party versions in five lines, and [ci.tiers] still lists removed test files"]
fn broken_gates() {
    table(BROKEN);
}
