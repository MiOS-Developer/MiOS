// AI-hint: Integration tests for mios-gate's rust-categories check -- the binary's exit-code and diagnostic contract over throwaway git repos, per the tests/<check>.rs convention.
// AI-related: src/mios-rs/mios-gate/src/rust_categories.rs, usr/share/mios/mios.toml, src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs

use std::fs;
use std::process::Command;

const VALID: &str = "[rust.categories]\nbinaries = [\"mios-serve\"]\nmax_unowned = 0\nuniverse = [\"usr/libexec/mios/\"]\n[rust.categories.owners]\nport-lane = [\"serve\"]\n[rust.categories.roles]\nservices = [\"serve\"]\n[rust.categories.serve]\nbinary = \"mios-serve\"\nscope = [\"usr/libexec/mios/db/*.py\"]\n[build.native.categories.services]\ninstall_dir = \"/usr/libexec/mios\"\n";

/// What the program exits with and prints. A deleted registry is a violation,
/// not could-not-run: the gate must not pass over an SSOT that lost its plan.
#[test]
fn exit_codes_and_diagnostics() {
    // serve keeps its owner; a second porting category arrives without one.
    let ownerless = format!("{VALID}\n[rust.categories.orphan]\nbinary = \"mios-serve\"\n");
    let phantom = VALID.replace(
        "db/*.py\"]",
        "db/*.py\"]\nreplaces = [\"usr/libexec/mios/db/backup.py\"]",
    );
    let rows: [(&str, &str, i32, &[&str]); 5] = [
        (
            "a valid registry",
            VALID,
            0,
            &[
                "1 crate(s) cataloged across 1 categories",
                "1 porting-owned",
            ],
        ),
        (
            "a category without an owner",
            &ownerless,
            1,
            &["'orphan' has no owner"],
        ),
        (
            "a replaced script still there",
            &phantom,
            1,
            &["backup.py", "still exists on disk"],
        ),
        ("a deleted registry", "meta = 1\n", 1, &["table is missing"]),
        (
            "an SSOT that does not parse",
            "[rust",
            2,
            &["did not parse"],
        ),
    ];
    let mut failed = Vec::new();
    for (name, toml, code, says) in rows {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in [
            ("tools/native/mios-serve/Cargo.toml", "[package]\n"),
            ("usr/libexec/mios/db/backup.py", "#!/bin/sh\n"),
            ("usr/share/mios/mios.toml", toml),
        ] {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        for args in [["init", "-q"], ["add", "-A"]] {
            let git = Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .status();
            assert!(git.unwrap().success(), "git {args:?}");
        }
        let out = Command::new(env!("CARGO_BIN_EXE_mios-gate"))
            .args(["rust-categories", "--root"])
            .arg(dir.path())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
        if out.status.code() != Some(code) || !says.iter().all(|s| text.contains(s)) {
            failed.push(format!("{name}: {:?} {text}", out.status.code()));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
