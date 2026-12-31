// AI-hint: `mios-gen archive` on a small checkout: the untouched archive of dropped files passes and restores them, every planted defect is refused (ADR-0030 Decision 7).
// AI-related: tools/native/mios-gen/src/main.rs, src/mios-rs/mios-gate/src/port/legibility.rs
#![cfg(unix)]
use std::{path::Path, process::Command};

/// gone.txt is dropped as it was at `since`, tool.sh after an edit; both are archived in .archive.
const BUILD: &str = r##"
git init -q; mkdir -p usr/share/mios
ssot() { printf '[legibility.archive]\npath = ".archive"\nref = "legacy"\nobject_format = "sha256"\nsince = "%s"\nauthor = "fixture <fixture@example.invalid>"\nexclude = []\n' "$1" > usr/share/mios/mios.toml; }
echo kept > keep.txt; echo 'its base content' > gone.txt; printf '#!/bin/sh\necho one\n' > tool.sh; chmod +x tool.sh; ssot 0; save
ssot "$(git rev-parse HEAD)"; printf '#!/bin/sh\necho two\n' > tool.sh; rm gone.txt; save
rm tool.sh; save
gen --root . >/dev/null; save"##;

/// `plant MODE PATH` puts stdin on the archive's branch and packs again, so that entry is the only defect.
const HELP: &str = r##"set -eu
save() { git add -A; git commit -qm step; }
gen() { "$GEN" archive "$@"; }
legacy() { git --git-dir .archive "$@"; }
plant() {
    export GIT_INDEX_FILE="$HOME/index"
    legacy read-tree legacy
    legacy update-index --add --cacheinfo "$1,$(legacy hash-object -w --stdin),$2"
    legacy update-ref refs/heads/legacy "$(legacy commit-tree "$(legacy write-tree)" -m planted)"
    legacy -c repack.writeBitmaps=false -c pack.writeReverseIndex=false repack -adqn
    legacy prune-packed; unset GIT_INDEX_FILE; save
}
"##;

/// Runs the script in `dir`; the caller's git settings do not reach it.
fn sh(dir: &Path, script: &str) -> (i32, String) {
    let mut run = Command::new("bash");
    run.args(["-c", &format!("{HELP}{script}")])
        .current_dir(dir)
        .env("GEN", env!("CARGO_BIN_EXE_mios-gen"))
        .env("HOME", dir.parent().unwrap())
        .env("GIT_CEILING_DIRECTORIES", dir.parent().unwrap())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    for who in ["AUTHOR", "COMMITTER"] {
        run.env(format!("GIT_{who}_NAME"), "fixture");
        run.env(format!("GIT_{who}_EMAIL"), "fixture@example.invalid");
    }
    let done = run.output().unwrap();
    let said = String::from_utf8_lossy(&done.stdout) + String::from_utf8_lossy(&done.stderr);
    (done.status.code().unwrap(), said.into_owned())
}

#[test]
fn the_archive_holds_every_dropped_file_as_it_last_was() {
    // A change to the checkout, the exit code of --check after it, and what that says.
    let rows = [
        ("", 0, "holds every dropped file: 2 dropped paths"),
        ("gen --root . | grep -q 'is already current'; test -z \"$(git status --porcelain)\"", 0, "2 dropped paths"),
        (
            "mkdir ../out; git --git-dir .archive --work-tree ../out restore --source=legacy -- .\n\
             test -x ../out/tool.sh; test \"$(sh ../out/tool.sh; cat ../out/gone.txt)\" = \"$(echo two; echo its base content)\"",
            0,
            "2 dropped paths",
        ),
        ("rm keep.txt; save", 1, "missing: keep.txt"),
        ("echo never tracked | plant 100644 planted.txt", 1, "extra: planted.txt"),
        ("echo other | plant 100644 gone.txt", 1, "content differs: gone.txt"),
        ("printf '#!/bin/sh\\necho two\\n' | plant 100644 tool.sh", 1, "mode differs: tool.sh"),
        ("git clone -q --depth 1 \"file://$PWD\" ../shallow; cd ../shallow", 1, "full history required (fetch-depth: 0)"),
        ("mkdir .archive/hooks; touch .archive/hooks/pre-commit; save", 1, ".archive/hooks/pre-commit is outside the allowed set"),
        ("echo loose | legacy hash-object -w --stdin >/dev/null; save", 1, "is outside the allowed set"),
        ("rm -rf .git", 2, "cannot_run"),
        // A dropped file that is tracked again leaves the archive only when that is rebuilt.
        ("echo back > tool.sh; save", 1, "[archive] extra: tool.sh (archived, but not in the dropped set)"),
        (
            "echo back > tool.sh; save; gen --root . | grep -q 'rebuilt at'; save\n\
             test \"$(legacy ls-tree --name-only legacy)\" = gone.txt; test \"$(ls .archive/objects/pack/*.pack | wc -l)\" = 1",
            0,
            "holds every dropped file: 1 dropped paths",
        ),
    ];
    let base = tempfile::tempdir().unwrap();
    let (code, said) = sh(base.path(), BUILD);
    assert_eq!(code, 0, "{said}");
    for (change, want, why) in rows {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("tree");
        let copy = Command::new("cp")
            .arg("-a")
            .args([base.path(), &dir])
            .status();
        assert!(copy.unwrap().success());
        let (code, said) = sh(
            &dir,
            &format!("{change}\necho changed\ngen --check --root ."),
        );
        let said = said
            .strip_prefix("changed\n")
            .unwrap_or_else(|| panic!("{change}: {said}"));
        assert_eq!((code, said.lines().count()), (want, 1), "{change}: {said}");
        assert!(said.contains(why), "{change}: {said}");
    }
}
