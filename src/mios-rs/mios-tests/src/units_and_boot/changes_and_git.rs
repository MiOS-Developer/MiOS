// AI-hint: Tests: change audits, snapshots and the git tree at /, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use serde_json::{json, Value};
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
};

const SSOT: &str = "usr/share/mios/mios.toml";
const HOOK: &str = "usr/libexec/mios/mios-diff-snapshot";
const ROOT_GATE: &str = "usr/lib/greenboot/check/wanted.d/15-mios-root-git.sh";
const REVIEW_QML: &str = "usr/share/mios/shell/components/DiffReview.qml";

fn git(dir: &Path, args: &[&str]) -> Run {
    let me = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"];
    run("git").args(["-C"]).args([dir]).args(me).args(args)
}
/// A repository on `main` with these files committed.
fn committed(dir: PathBuf, files: &[(&str, &str)]) -> Result<PathBuf, Box<dyn std::error::Error>> {
    for (path, content) in files {
        write(&dir.join(path), content);
    }
    git(&dir, &["init", "-q", "-b", "main"]).ok()?;
    git(&dir, &["add", "-f", "."]).ok()?;
    git(&dir, &["commit", "-qm", "first"]).ok()?;
    Ok(dir)
}
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}
fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}
fn names(dir: &Path) -> Vec<String> {
    let list = fs::read_dir(dir).unwrap();
    let mut names: Vec<String> = list
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The shutdown hook over `base`/{etc,vendor,repo}, writing to `base`/snaps. File modes bind it even when root runs the tests.
fn hook(base: &Path, stamp: &str) -> Run {
    let bound = r#"[ "$(id -u)" = 0 ] || exec "$@"
        exec setpriv --bounding-set=-all --inh-caps=-all -- "$@""#;
    let mut run = run("sh")
        .args(["-c", bound, "sh"])
        .args([repo().join(HOOK)])
        .env("MIOS_DIFF_SNAPSHOT_SKIP_SYSTEM", "1")
        .env("MIOS_DIFF_SNAPSHOT_STAMP", stamp);
    for (name, dir) in [
        ("DIR", "snaps"),
        ("ETC_DIR", "etc"),
        ("VENDOR_ETC_DIR", "vendor"),
        ("GIT_ROOT", "repo"),
    ] {
        run = run.env(&format!("MIOS_DIFF_SNAPSHOT_{name}"), base.join(dir));
    }
    run
}
fn snapshot(base: &Path, stamp: &str) -> String {
    fs::read_to_string(base.join(format!("snaps/boot-diff-{stamp}.txt"))).unwrap()
}

/// A scratch system root with four accrued changes, and the auditor over it.
fn accrued() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let row = |path: &str, risk: &str| json!({"path": path, "status": "M ", "size_bytes": 4, "risk": risk, "last_observed": "t1"});
    let entries = json!({"entries": [row("etc/skel/.bashrc", "safe"), row(".config/mios/theme.toml", "safe"),
        row("etc/pam.d/system-auth", "high-risk"), row("srv/x.conf", "review")]});
    write(&dir.path().join("ledger.json"), &entries.to_string());
    write(
        &dir.path().join("etc/skel/.bashrc"),
        "alias ll=\"ls -l\"\npassword = hunter2\n",
    );
    dir
}
fn audit(root: &Path, args: &[&str]) -> Run {
    // `mios diff audit` passes its subcommand first.
    let (sub, rest) = args.split_at(usize::from(args.first() == Some(&"audit")));
    let mut run = miosd("mios-diff-audit").args(sub);
    for (flag, name) in [
        ("--ledger", "ledger.json"),
        ("--staged-out", "staged.json"),
        ("--root", ""),
    ] {
        run = run.args([flag]).args([root.join(name)]);
    }
    run.args(rest)
}
fn answer(root: &Path, args: &[&str], code: i32) -> Result<Value, Box<dyn std::error::Error>> {
    let done = audit(root, args).done()?;
    assert_eq!(done.code, code, "{args:?}: {done:?}");
    Ok(serde_json::from_str(&done.out)?)
}

/// Drives the real review window, and prints what it held after each step to probe.txt.
const REVIEW_DRIVER: &str = r#"
import QtQuick
import Quickshell
import Quickshell.Io
ShellRoot {
    id: root
    property int step: 0
    property string acc: ""
    readonly property string st: Quickshell.env("PROBE_STATE")
    DiffReview { id: r; backend: JSON.parse(Quickshell.env("PROBE_BACKEND")) }
    Process { id: out; onRunningChanged: if (!running && root.step >= 5) Qt.quit() }
    function report(key, value) {
        acc += JSON.stringify([key, value]) + "\n"
        out.command = ["sh", "-c", "printf '%s' \"$1\" > \"$2\"", "sh", acc, st + "/probe.txt"]
        out.running = true
    }
    Timer {
        interval: 1500; running: true; repeat: true
        onTriggered: {
            root.step++
            if (root.step === 1) r.open = true
            else if (root.step === 2) {
                const loaded = { entries: r.entries.map(e => e.path), failed: r.failed, status: r.status }
                r.decide("etc/pam.d/system-auth", "approved")
                const first = { armed: r.armed, decisions: r.decisions }
                r.decide("etc/pam.d/system-auth", "approved")
                r.approveSafe(); r.decide("srv/x.conf", "rejected"); r.decide("not/in/ledger", "approved")
                r.select("etc/skel/.bashrc")
                root.report("loaded", loaded); root.report("first_press", first)
                root.report("decided", { decisions: r.decisions, dirty: r.dirty })
                r.stage()
            } else if (root.step === 3) {
                root.report("staged", { failed: r.failed, dirty: r.dirty, staged: r.staged, patch: r.patch })
                r.decisions = ({}); r.stage()
            } else if (root.step === 4) {
                root.report("reset", { failed: r.failed, dirty: r.dirty, staged: r.staged })
            } else if (root.step === 5) root.report("done", true)
            else if (root.step > 6) Qt.quit()
        }
    }
}
"#;
/// What the window reported, or None when no headless desktop could start here.
fn review(root: &Path, backend: &Value) -> Result<Option<Value>, Box<dyn std::error::Error>> {
    let (shell, probe) = (root.join("qs"), root.join("probe.txt"));
    write(&shell.join("shell.qml"), REVIEW_DRIVER);
    for path in files(r"^usr/share/mios/quickshell/[^/]+\.qml$") {
        let name = path.rsplit('/').next().unwrap();
        if name != "Config.qml" {
            symlink(repo().join(path), shell.join(name))?;
        }
    }
    let runtime = root.join("runtime");
    fs::create_dir(&runtime)?;
    chmod(&runtime, 0o700);
    let done = run("cage")
        .args(["--", "quickshell", "-p"])
        .args([shell.join("shell.qml")])
        .env("XDG_RUNTIME_DIR", runtime)
        .env("WLR_BACKENDS", "headless")
        .env("WLR_LIBINPUT_NO_DEVICES", "1")
        .env("WLR_RENDERER", "pixman")
        .env("PROBE_STATE", root)
        .env("PROBE_BACKEND", backend.to_string())
        .done()?;
    let log = done.out + &done.err;
    let Ok(seen) = fs::read_to_string(probe) else {
        lacks(&log, &["DiffReview"])?;
        return Ok(None);
    };
    let broken = regex::Regex::new(r"DiffReview\.qml\[\d+:-?\d+\]: \w*Error")?;
    assert!(!broken.is_match(&log), "{log}");
    let rows = seen.lines().map(serde_json::from_str::<(String, Value)>);
    Ok(Some(Value::Object(rows.collect::<Result<_, _>>()?)))
}

fn root_merge(target: &Path, source: &Path, branch: &str) -> Run {
    // sudo hands an operator's umask on.
    let script = r#"umask 077; . automation/lib/root-merge.sh; mios_root_merge "$@""#;
    run("bash")
        .args(["-c", script, "merge"])
        .args([target, source])
        .args([branch])
}

const CASES: &[Case] = &[
    ("the shutdown hook runs before poweroff, sandboxed", || {
        let unit = text("usr/lib/systemd/system/mios-diff-snapshot.service");
        for (section, key, wanted) in [
            ("Unit", "DefaultDependencies", "no"),
            (
                "Unit",
                "Before",
                "shutdown.target reboot.target halt.target poweroff.target",
            ),
            ("Service", "Type", "oneshot"),
            (
                "Service",
                "ExecStart",
                "/usr/libexec/mios/mios-diff-snapshot",
            ),
            (
                "Service",
                "Environment",
                "MIOS_DIFF_SNAPSHOT_DIR=/var/lib/mios/snapshots/boot-diffs",
            ),
            ("Service", "UMask", "0077"),
            ("Service", "StateDirectoryMode", "0700"),
            ("Service", "TimeoutStartSec", ""),
            ("Service", "NoNewPrivileges", "true"),
            ("Service", "ProtectSystem", "strict"),
            ("Service", "PrivateTmp", "true"),
            ("Service", "SystemCallFilter", "@system-service"),
            (
                "Install",
                "WantedBy",
                "halt.target reboot.target poweroff.target shutdown.target",
            ),
        ] {
            let values = unit_values(unit, section, key);
            assert!(
                values.iter().any(|v| v.starts_with(wanted)),
                "{key}: {values:?}"
            );
        }
        Ok(())
    }),
    (
        "the changes of the last boot are sorted once the disks are there",
        || {
            let dir = "/var/lib/mios/snapshots/boot-diffs";
            let set = |key| setting(&["diff_accrual", key]).as_str();
            assert_eq!(set("snapshot_dir"), Some(dir));
            assert_eq!(set("ledger_path"), Some("/var/run/mios/accrued-diffs.json"));
            let unit = text("usr/lib/systemd/system/mios-diff-accrue.service");
            for (section, key, wanted) in [
                ("Unit", "After", "local-fs.target"),
                ("Unit", "ConditionPathIsDirectory", dir),
                (
                    "Service",
                    "ExecStart",
                    "/usr/libexec/mios/mios-diff-accrue accrue",
                ),
                ("Install", "WantedBy", "multi-user.target"),
            ] {
                assert_eq!(unit_values(unit, section, key), [wanted], "{key}");
            }
            let preset = text("usr/lib/systemd/system-preset/90-mios.preset");
            for unit in ["mios-diff-snapshot.service", "mios-diff-accrue.service"] {
                assert!(
                    preset.lines().any(|line| line == format!("enable {unit}")),
                    "{unit}"
                );
            }

            // The unit's own command, without an option, reads and writes where the settings say.
            let dir = tempfile::tempdir()?;
            let at = |name: &str| dir.path().join(name);
            write(
                &at("snaps/1.json"),
                r#"{"changes":[{"path":"etc/pam.d/login","risk":"safe"}]}"#,
            );
            let own = format!(
                "[diff_accrual]\nsnapshot_dir = {:?}\nledger_path = {:?}\n",
                at("snaps"),
                at("ledger.json")
            );
            write(&at("user.toml"), &own);
            let run = miosd("mios-diff-accrue").args(["accrue"]);
            run.env("MIOS_USER_TOML", at("user.toml")).ok()?;
            let ledger: Value = serde_json::from_str(&fs::read_to_string(at("ledger.json"))?)?;
            assert_eq!(ledger["high_risk_count"], 1, "{ledger}");
            Ok(())
        },
    ),
    (
        "the snapshot hook and the root check pass shellcheck",
        || {
            if !installed("shellcheck") {
                return skip("shellcheck is not installed");
            }
            run("shellcheck").args([HOOK, ROOT_GATE]).ok().map(drop)
        },
    ),
    ("a snapshot shows changes and never a secret", || {
        let base = tempfile::tempdir()?;
        let base = base.path();
        let repo = [
            ("tracked.conf", "mode=old\nPASSWORD=x\n"),
            ("secrets.env", "A=x\n"),
        ];
        committed(base.join("repo"), &repo)?;
        for (path, content) in [
            ("vendor/profile.toml", "theme = \"dark\"\n"),
            ("etc/profile.toml", "theme = \"high-contrast\"\n"),
            (
                "etc/custom.conf",
                "SAFE_FLAG=enabled\nAPI_TOKEN=leak-1\nHEADER=Bearer leak-2\nDB=postgresql://mios:leak-3@127.0.0.1:5432/mios\n",
            ),
            ("etc/secrets.env", "MIOS_PORTAL_PASSWORD=leak-4\n"),
            ("etc/.git-credentials", "https://mios:leak-5@forge.local\n"),
            (
                "etc/node.key",
                "-----BEGIN PRIVATE KEY-----\nleak-6\n-----END PRIVATE KEY-----\n",
            ),
            ("repo/tracked.conf", "mode=updated\nPASSWORD=leak-7\n"),
            ("repo/secrets.env", "A=leak-8\n"),
        ] {
            write(&base.join(path), content);
        }
        let done = hook(base, "s1").done()?;
        assert_eq!(done.code, 0, "{done:?}");
        assert_eq!(names(&base.join("snaps")), ["boot-diff-s1.txt"]);
        assert_eq!(mode(&base.join("snaps")), 0o700);
        assert_eq!(mode(&base.join("snaps/boot-diff-s1.txt")), 0o600);
        let body = snapshot(base, "s1");
        has(
            &body,
            &[
                "schema=mios-boot-diff-v1",
                "+theme = \"high-contrast\"",
                "SAFE_FLAG=enabled",
                "API_TOKEN=[REDACTED]",
                "+mode=updated",
                "+PASSWORD=[REDACTED]",
                "[REDACTED-SECRET-FILE: secrets.env]",
                "[REDACTED-SECRET-FILE: .git-credentials]",
                "[REDACTED-SECRET-FILE: node.key]",
            ],
        )?;
        lacks(&(body + &done.out + &done.err), &["leak-"])
    }),
    ("snapshots stay small and only the newest are kept", || {
        let base = tempfile::tempdir()?;
        let base = base.path();
        write(
            &base.join("etc/big.conf"),
            &"line=padding-0123456789\n".repeat(400),
        );
        for stamp in ["1", "2", "3", "4", "5"] {
            let small = hook(base, stamp).env("MIOS_DIFF_SNAPSHOT_MAX_BYTES", "2048");
            small.env("MIOS_DIFF_SNAPSHOT_KEEP", "3").ok()?;
        }
        let kept = ["boot-diff-3.txt", "boot-diff-4.txt", "boot-diff-5.txt"];
        assert_eq!(names(&base.join("snaps")), kept);
        let last = snapshot(base, "5");
        assert!(last.len() <= 2048, "{}", last.len());
        has(&last, &["[TRUNCATED: exceeded MAX_BYTES=2048]"])
    }),
    (
        "a missing or unreadable source never holds up shutdown",
        || {
            let base = tempfile::tempdir()?;
            let base = base.path();
            hook(base, "absent").ok()?;
            has(
                &snapshot(base, "absent"),
                &["status=missing", "status=no-git-repo"],
            )?;
            write(&base.join("etc/readable.conf"), "ok=1\n");
            write(&base.join("etc/locked.conf"), "cannot-read\n");
            chmod(&base.join("etc/locked.conf"), 0);
            hook(base, "locked").ok()?;
            let body = snapshot(base, "locked");
            has(&body, &["ok=1", "[UNREADABLE: locked.conf]"])?;
            lacks(&body, &["cannot-read"])
        },
    ),
    (
        "a read-only snapshot folder never holds up shutdown",
        || {
            let base = tempfile::tempdir()?;
            let snaps = base.path().join("snaps");
            fs::create_dir(&snaps)?;
            chmod(&snaps, 0o500);
            let done = hook(base.path(), "s").done()?;
            chmod(&snaps, 0o700);
            assert_eq!((done.code, names(&snaps).len()), (0, 0), "{done:?}");
            has(&done.err, &["failing open"])
        },
    ),
    ("the snapshot hook can be switched off", || {
        let base = tempfile::tempdir()?;
        let off = hook(base.path(), "s").env("MIOS_DIFF_SNAPSHOT_ENABLE", "false");
        let done = off.done()?;
        assert_eq!((done.code, base.path().join("snaps").exists()), (0, false));
        has(&done.err, &["disabled"])
    }),
    ("mios diff audit answers in JSON and fails closed", || {
        let dir = accrued();
        let root = dir.path();
        let staged = root.join("staged.json");
        let states = |code: &[&str]| -> Result<Vec<String>, Box<dyn std::error::Error>> {
            let list = answer(root, code, 0)?;
            assert_eq!(list["total"], 4);
            let rows = list["entries"].as_array().unwrap().iter();
            Ok(rows
                .map(|e| {
                    format!(
                        "{} {}",
                        e["path"].as_str().unwrap(),
                        e["audit_state"].as_str().unwrap()
                    )
                })
                .collect())
        };
        let pending = [
            "etc/pam.d/system-auth pending",
            "srv/x.conf pending",
            ".config/mios/theme.toml pending",
            "etc/skel/.bashrc pending",
        ];
        assert_eq!(states(&["audit", "--list", "--json"])?, pending);

        for (args, unknown) in [
            (
                ["--approve", "etc/skel/.bashrc", "usr/bin/no"],
                "usr/bin/no",
            ),
            // The file exists, but it is no accrued change.
            (["--show", "ledger.json", "--verbose"], "ledger.json"),
            (["--show", "/etc/shadow", "--verbose"], "etc/shadow"),
        ] {
            let reply = answer(root, &[&args[..], &["--json"]].concat(), 2)?;
            assert_eq!(reply["unknown_paths"], json!([unknown]), "{reply}");
        }
        assert!(!staged.exists());
        let shown = answer(root, &["--show", "etc/skel/.bashrc", "--json"], 0)?;
        assert_eq!(shown["status"], "ok");
        has(
            shown["patch"].as_str().unwrap(),
            &["+alias ll", "+password = [REDACTED]"],
        )?;

        answer(
            root,
            &[
                "--approve",
                "etc/skel/.bashrc",
                "--reject",
                "srv/x.conf",
                "--json",
            ],
            0,
        )?;
        let decided = states(&["--list", "--json"])?;
        assert_eq!(decided[1], "srv/x.conf rejected");
        assert_eq!(decided[3], "etc/skel/.bashrc approved");
        let reset = answer(root, &["--reset", "--json"], 0)?;
        assert_eq!(reset["reset"]["removed"], true);
        assert!(!staged.exists());
        assert_eq!(states(&["--list", "--json"])?, pending);

        // Without a terminal it lists, and never waits for an answer.
        has(
            &audit(root, &["audit"]).ok()?,
            &["Accrued Modifications (4 items)"],
        )?;
        // With answers it reviews; input that ends early decides nothing.
        let play = |answers| audit(root, &["--interactive"]).input(answers);
        play("a\nyes\nr\n").refused("no decision was recorded")?;
        assert!(!staged.exists());
        play("a\nyes\nr\ns\na\ny\n").ok()?;
        assert!(staged.exists());
        miosd("mios-diff-audit")
            .args(["bake"])
            .refused("unknown subcommand")?;

        write(&root.join("ledger.json"), "{ not json");
        let broken = answer(root, &["--list", "--json"], 1)?;
        assert_eq!(broken["status"], "error");
        fs::remove_file(root.join("ledger.json"))?;
        assert_eq!(
            answer(root, &["--list", "--json"], 0)?["entries"],
            json!([])
        );
        let link = fs::read_link(repo().join("usr/libexec/mios/mios-diff-audit"))?;
        assert_eq!(link, Path::new("../../bin/miosd"));
        Ok(())
    }),
    (
        "the review window is loaded and uses only real options",
        || {
            let link = repo().join("usr/share/mios/quickshell/DiffReview.qml");
            assert_eq!(
                fs::canonicalize(link)?,
                fs::canonicalize(repo().join(REVIEW_QML))?
            );
            let shell = text("usr/share/mios/quickshell/Config.qml");
            has(shell, &["Qt.resolvedUrl(\"DiffReview.qml\")"])?;
            let qml = text(REVIEW_QML);
            // A patch is shown as it is, never as markup.
            has(qml, &["textFormat: Text.PlainText"])?;
            assert!(
                regex::Regex::new(r#"IpcHandler\s*\{\s*target:\s*"diffreview""#)?.is_match(qml)
            );
            let help = miosd("mios-diff-audit").args(["--help"]).ok()?;
            let known: Vec<&str> = regex::Regex::new(r"--[a-z][a-z-]*")?
                .find_iter(help.split("\noptions:").nth(1).unwrap())
                .map(|m| m.as_str())
                .collect();
            let used: Vec<&str> = regex::Regex::new(r#""(--[a-z][a-z-]*)""#)?
                .captures_iter(qml)
                .map(|m| m.get(1).unwrap().as_str())
                .collect();
            for flag in [
                "--list",
                "--show",
                "--approve",
                "--reject",
                "--reset",
                "--json",
            ] {
                assert!(used.contains(&flag), "never passes {flag}");
            }
            assert!(!known.contains(&"--clear-all"));
            let unknown: Vec<_> = used.iter().filter(|flag| !known.contains(flag)).collect();
            assert!(unknown.is_empty(), "{unknown:?}");
            Ok(())
        },
    ),
    (
        "the review window stages, withdraws and reports a dead back-end",
        || {
            if !installed("cage") || !installed("quickshell") {
                return skip("cage and quickshell are not installed");
            }
            let (dir, dead) = (accrued(), accrued());
            let at = |name: &str| dir.path().join(name);
            let backend = json!([
                repo().join("tools/lib/miosd.sh"),
                "mios-diff-audit",
                "--ledger",
                at("ledger.json"),
                "--staged-out",
                at("staged.json"),
                "--root",
                dir.path()
            ]);
            let Some(seen) = review(dir.path(), &backend)? else {
                return skip("no headless desktop could start here");
            };
            assert_eq!(seen["done"], true);
            assert_eq!(seen["loaded"]["entries"][0], "etc/pam.d/system-auth");
            assert_eq!(seen["loaded"]["entries"].as_array().unwrap().len(), 4);
            // The first press on a high-risk change only arms it.
            assert_eq!(
                seen["first_press"],
                json!({"armed": "etc/pam.d/system-auth", "decisions": {}})
            );
            let decisions = json!({"etc/pam.d/system-auth": "approved", "etc/skel/.bashrc": "approved",
            ".config/mios/theme.toml": "approved", "srv/x.conf": "rejected"});
            assert_eq!(
                seen["decided"],
                json!({"decisions": decisions, "dirty": true})
            );
            assert_eq!(seen["staged"]["staged"], decisions);
            assert_eq!(
                seen["reset"],
                json!({"failed": false, "dirty": false, "staged": {}})
            );
            for (step, key) in [
                ("loaded", "failed"),
                ("staged", "failed"),
                ("staged", "dirty"),
            ] {
                assert_eq!(seen[step][key], false, "{step} {key}");
            }
            let patch = seen["staged"]["patch"].as_str().unwrap();
            has(patch, &["+alias ll=\"ls -l\""])?;
            lacks(patch, &["hunter2"])?;
            assert!(!at("staged.json").exists());

            let seen = review(dead.path(), &json!(["/nonexistent/mios-diff-audit"]))?.unwrap();
            assert_eq!(seen["loaded"]["failed"], true);
            has(seen["loaded"]["status"].as_str().unwrap(), &["no answer"])?;
            assert_eq!(seen["decided"]["decisions"], json!({}));
            assert!(!dead.path().join("staged.json").exists());
            Ok(())
        },
    ),
    ("the root merge makes / a readable git tree", || {
        let base = tempfile::tempdir()?;
        let (tool, lib) = ("usr/libexec/mios/tool", "usr/lib/mios/paths.sh");
        let source = base.path().join("source");
        stand_in(&source, tool, "#!/bin/sh\n");
        let source = committed(source, &[(lib, "# library\n")])?;
        let target = base.path().join("root");
        root_merge(&target, &source, "main").ok()?;
        for (path, wanted) in [(tool, 0o755), (lib, 0o644), ("usr/lib/mios", 0o755)] {
            assert_eq!(mode(&target.join(path)), wanted, "{path}");
        }
        git(&target, &["diff", "--exit-code"]).ok()?;
        let top = git(&target, &["rev-parse", "--show-toplevel"]).ok()?;
        assert_eq!(Path::new(top.trim()), target.canonicalize()?);
        let remote = git(&target, &["config", "branch.main.remote"]).ok()?;
        assert_eq!(remote.trim(), "origin");

        root_merge(&base.path().join("other"), &source, "none").refused("fetch none")?;
        // An empty .git makes git pick the repository above; that one must stay as it is.
        let parent = base.path().join("parent");
        fs::create_dir_all(parent.join("root/.git"))?;
        git(&parent, &["init", "-q"]).ok()?;
        root_merge(&parent.join("root"), &source, "main").refused("not the Git top level")?;
        assert_eq!(git(&parent, &["remote"]).ok()?, "");
        assert!(!parent.join("usr").exists() && !parent.join("root/usr").exists());
        Ok(())
    }),
    (
        "the boot check accepts only a git tree of MiOS at /",
        || {
            let base = tempfile::tempdir()?;
            let at = |name: &str| base.path().join(name);
            let good = committed(at("good"), &[(SSOT, "# settings\n")])?;
            let other = committed(at("other"), &[("usr/config.json", "{}\n")])?;
            fs::create_dir_all(at("empty"))?;
            fs::create_dir_all(at("fake/.git"))?;
            let gate = repo().join(ROOT_GATE);
            let check = |gate: &Path, root: &Path| run(gate).args([root]);
            // This checkout has the same layout as a deployed root.
            for root in [good.as_path(), repo()] {
                has(&check(&gate, root).ok()?, &["OK: "])?;
            }
            let foreign = "does not track the vendor SSOT";
            check(&gate, &other).refused(foreign)?;
            for root in [at("empty"), at("fake"), good.join("usr/share/mios")] {
                check(&gate, &root).refused("is not the MiOS Git top level")?;
            }
            // Root checks a tree another user may own, so the check has to name it as trusted.
            let owned = |run: Run| {
                run.env("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
            };
            owned(git(&good, &["rev-parse", "HEAD"])).refused("dubious ownership")?;
            owned(check(&gate, &good)).ok()?;
            owned(check(&gate, &other)).refused(foreign)?;
            let trust = "-c safe.directory=\"$real\" ";
            has(text(ROOT_GATE), &[trust])?;
            let without = stand_in(base.path(), "gate", &text(ROOT_GATE).replace(trust, ""));
            owned(check(&without, &good)).refused("is not the MiOS Git top level")?;
            Ok(())
        },
    ),
    (
        "Windows folders beside the tree are ignored, MiOS files are not",
        || {
            let ignored = |path: &str| {
                let done = git(repo(), &["check-ignore", "-q", "--no-index", "--", path]).done()?;
                assert!(done.code < 2, "{done:?}");
                Ok::<_, Box<dyn std::error::Error>>(done.code == 0)
            };
            for path in [
                "Windows",
                "Program Files",
                "Program Files (x86)",
                "Users",
                "$Recycle.Bin",
                "Recovery",
                "System Volume Information",
            ] {
                assert!(ignored(path)? && ignored(&format!("{path}/x"))?, "{path}");
            }
            for path in [SSOT, "usr/share/mios/new-folder/new-file"] {
                assert!(!ignored(path)?, "{path}");
            }
            Ok(())
        },
    ),
    ("old files live in a bare store, not in tar bundles", || {
        let store = repo().join(".archive");
        git(&store, &["rev-parse", "--verify", "legacy^{commit}"]).ok()?;
        assert!(files(r"^\.archive/(HEAD|refs/heads/legacy)$").len() == 2);
        let published: Value = serde_json::from_str(text("SKILLS/MANIFEST.json"))?;
        let bundles = files(r"\.(tar|tar\.gz|tgz)$");
        let loose: Vec<_> = bundles
            .iter()
            .filter(|path| !path.starts_with("usr/share/mios/vendored/"))
            .collect();
        assert_eq!(
            json!(loose),
            json!([published["publication"]["archive_path"]])
        );
        assert_eq!(loose, [&"SKILLS/mios-global-skills.tar.gz"]);
        // The one published bundle is exactly what its sources pack to.
        let root = repo().to_str().unwrap();
        let check = ["skills-archive", "--root", root, "--check"];
        native("mios-gen").args(check).ok().map(drop)
    }),
    ("the version is the same everywhere", || {
        let version = setting(&["meta", "mios_version"]).as_str().unwrap();
        assert_eq!(text("VERSION").trim(), version);
        let shell = text("automation/lib/globals.sh");
        has(shell, &[&format!("${{MIOS_META_MIOS_VERSION:={version}}}")])?;
        let mut lines = text("automation/lib/globals.ps1").lines();
        let line = lines.find(|line| line.starts_with("$script:MIOS_META_MIOS_VERSION "));
        has(line.unwrap(), &[&format!("'{version}'")])
    }),
];
#[test]
fn cases() {
    table(CASES);
}
