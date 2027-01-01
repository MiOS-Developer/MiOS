// AI-hint: insta snapshots of the rendered Quadlet set (task_2169); a stripped @sha256 pin or drifted Exec line is a reviewable .snap diff.
// AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh
//
// Review a diff with `cargo insta review`; accept with `cargo insta accept`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

const UNIT_EXTS: [&str; 4] = ["container", "pod", "network", "volume"];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap()
}

fn copy_tree(from: &Path, to: &Path) {
    for e in walkdir::WalkDir::new(from)
        .into_iter()
        .filter_map(Result::ok)
    {
        let rel = e.path().strip_prefix(from).unwrap();
        let dst = to.join(rel);
        if e.file_type().is_dir() {
            std::fs::create_dir_all(&dst).unwrap();
        } else if e.file_type().is_file() {
            std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
            std::fs::copy(e.path(), &dst).unwrap();
        }
    }
}

/// Scratch root holding the SSOT, the real Quadlet templates and the pinned fixture.
fn scratch_root(td: &Path, fixture: &str) -> PathBuf {
    let repo = repo_root();
    let root = td.join("root");
    let qdir = root.join("usr/share/containers/systemd");
    std::fs::create_dir_all(root.join("usr/share/mios")).unwrap();
    std::fs::copy(
        repo.join("usr/share/mios/mios.toml"),
        root.join("usr/share/mios/mios.toml"),
    )
    .unwrap();
    copy_tree(&repo.join("usr/share/containers/systemd"), &qdir);
    std::fs::write(qdir.join("mios-pinned-fixture.container"), fixture).unwrap();
    root
}

fn render(root: &Path) {
    // env_clear: an operator MIOS_* export must not leak into the accepted snapshots.
    let out = Command::new(env!("CARGO_BIN_EXE_mios-render-quadlets"))
        .env_clear()
        .env("HOME", root)
        .arg("--root")
        .arg(root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "render failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn snapshot_dir() -> PathBuf {
    let text = std::fs::read_to_string(repo_root().join("usr/share/mios/mios.toml")).unwrap();
    let doc: toml::Value = text.parse().unwrap();
    let rel = doc["build"]["quadlet_render"]["snapshot_dir"]
        .as_str()
        .unwrap()
        .to_string();
    repo_root().join(rel)
}

fn assert_rendered_set(fixture: &str, snaps: PathBuf) {
    let td = tempfile::tempdir().unwrap();
    let root = scratch_root(td.path(), fixture);
    render(&root);
    let qdir = root.join("usr/share/containers/systemd");
    let mut units: Vec<PathBuf> = walkdir::WalkDir::new(&qdir)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .filter(|p| {
            p.extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| UNIT_EXTS.contains(&x))
        })
        .collect();
    units.sort();
    assert!(!units.is_empty(), "no Quadlet unit rendered");
    insta::with_settings!({snapshot_path => snaps, prepend_module_to_snapshot => false}, {
        for u in &units {
            let name = u.strip_prefix(&qdir).unwrap().to_string_lossy().replace('/', "__");
            insta::assert_snapshot!(name, std::fs::read_to_string(u).unwrap());
        }
    });
}

#[test]
fn rendered_quadlet_set_matches_accepted_snapshots() {
    let fixture = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mios-pinned-fixture.container"),
    )
    .unwrap();
    assert_rendered_set(&fixture, snapshot_dir());
}

/// Negative control: the same set with the pin removed must NOT match the accepted snapshot.
#[test]
#[should_panic]
fn a_stripped_sha256_pin_fails_the_snapshot() {
    let fixture = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mios-pinned-fixture.container"),
    )
    .unwrap();
    let stripped: String = fixture
        .lines()
        .map(|l| match l.find("@sha256:") {
            Some(i) => l[..i].to_string() + ":latest",
            None => l.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    // Against a scratch copy: a mismatch must never write .snap.new into the committed dir.
    let td = tempfile::tempdir().unwrap();
    copy_tree(&snapshot_dir(), td.path());
    assert_rendered_set(&stripped, td.path().to_path_buf());
}

/// The bake turns the named addresses of host units into the shipped or the configured ones.
#[test]
fn host_units_bake_the_shipped_or_the_configured_address() {
    let system = "usr/lib/systemd/system";
    let units = [
        (
            "cockpit.socket.d/listen.conf",
            ["ListenStream=ALL:9090\n"; 2],
        ),
        (
            "mios-cockpit-link.socket",
            ["ListenStream=ALL:8110\n", "ListenStream=ALL:8120\n"],
        ),
        (
            "mios-opencode-gateway.service",
            ["Environment=MIOS_OPENCODE_HOST=LOOP\n"; 2],
        ),
    ];
    for (all, loopback) in [("0.0.0.0", "127.0.0.1"), ("10.1.2.3", "::1")] {
        let td = tempfile::tempdir().unwrap();
        let root = scratch_root(td.path(), "");
        let ssot = root.join("usr/share/mios/mios.toml");
        let mut doc: toml::Table = std::fs::read_to_string(&ssot).unwrap().parse().unwrap();
        doc["network"]["bind_all"] = all.into();
        doc["network"]["loopback"] = loopback.into();
        std::fs::write(&ssot, doc.to_string()).unwrap();
        copy_tree(&repo_root().join(system), &root.join(system));
        render(&root);
        for (unit, lines) in units {
            let baked = std::fs::read_to_string(root.join(system).join(unit)).unwrap();
            for line in lines {
                let line = line.replace("ALL", all).replace("LOOP", loopback);
                assert!(baked.contains(&line), "{unit} lacks {line}{baked}");
            }
            assert!(!baked.contains("${MIOS_NETWORK_"), "{baked}");
        }
    }
}
