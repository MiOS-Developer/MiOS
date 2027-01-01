// AI-hint: Planted faults for the checks of the drift gate on verbs, their programs, desktop launchers, themes, test suites and tree hygiene.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh, tools/drift-checks.py
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const FLATPAK: &str = "var/lib/flatpak/overrides/global";
const DEVCONTAINER: &str = ".devcontainer/devcontainer.json";
const BTOP: &str = "etc/btop/themes/mios.theme";
const TMUX: &str = "usr/share/mios/tmux/mios-theme.tmux.conf";
const FASTFETCH: &str = "tests/golden/fastfetch/mock.jsonc";
/// Exempt from the size limit, so that the folder may start with it alone.
const VENDORED: &[Do] = &[Write("usr/share/mios/vendored/VERSIONS.txt", "")];
const FORGEJO: &str = ".forgejo/workflows/build-mios.yml";
const NAMES: &str = "usr/share/mios/names.generated.txt";
const TRACKED: &str = "tools/mios_tracked.py";
const PROBE: &str = "tests/test-planted.py";

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_verb_templates",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[(
            // The other shapes are covered by the template rows of miosd drift/templates.rs.
            "a verb command with an open brace",
            &[Append(
                SSOT,
                "\n[verbs.bogus_broken]\ncmd = \"echo {invalid_placeholder\"\n",
            )],
            &["verbs.bogus_broken.cmd: mismatched braces"],
        )],
    },
    Fault {
        check: "check_verb_stub_backends",
        base: Whole,
        setup: &[],
        rows: &[(
            "a backend script without a body",
            &[Program(
                "usr/libexec/mios/mios-planted-stub.sh",
                "#!/usr/bin/env bash\n# AI-hint: probe stub\n\n",
            )],
            &["usr/libexec/mios/mios-planted-stub.sh: Script body is a stub"],
        )],
    },
    Fault {
        check: "check_verb_backends",
        base: Files(&["usr/libexec/mios/mios-sync-to-root"]),
        // The lookup of programs from the native build needs cargo and its registry; miosd's own table has it.
        setup: &[Write(
            SSOT,
            "[verbs.sync_to_root]\ncmd = \"mios-sync-to-root {path}\"\n",
        )],
        rows: &[
            (
                "a verb that dispatches to a program nothing ships",
                &[Append(
                    SSOT,
                    "\n[verbs.negprobe]\ncmd = \"mios-negprobe-absent --x\"\n",
                )],
                &["verbs.negprobe: backend mios-negprobe-absent missing"],
            ),
            (
                "a backend deleted while its verb still dispatches to it",
                &[Gone("usr/libexec/mios/mios-sync-to-root")],
                &["verbs.sync_to_root: backend mios-sync-to-root missing"],
            ),
        ],
    },
    Fault {
        check: "check_desktop_launchers",
        base: Rendered,
        setup: &[],
        rows: &[
            (
                "a hand-edited launcher",
                &[Swap(
                    "usr/share/applications/mios-svc-cockpit.desktop",
                    "\nName=",
                    "\nName=DRIFTED",
                )],
                &["DRIFT: mios-svc-cockpit.desktop content drifted"],
            ),
            (
                "another browser as the hand-edited https default",
                &[Swap(
                    "etc/xdg/mimeapps.list",
                    "\nx-scheme-handler/https=mios-portal.desktop;",
                    "\nx-scheme-handler/https=app.zen_browser.zen.desktop;",
                )],
                &["DRIFT: etc/xdg/mimeapps.list content drifted"],
            ),
            (
                "an undeclared launcher hides no other drift",
                &[
                    Write("usr/share/applications/mios-planted.desktop", ""),
                    Gone("usr/share/applications/mios-shot.desktop"),
                ],
                &[
                    "DRIFT: mios-planted.desktop ships but no [desktop.launchers.mios-planted] declares it",
                    "DRIFT: mios-shot.desktop missing",
                ],
            ),
        ],
    },
    Fault {
        check: "check_flatpak_overrides",
        base: Files(&[SSOT, FLATPAK]),
        setup: &[],
        rows: &[
            (
                "a hand edit to the override",
                &[Append(FLATPAK, "# hand-edit\n")],
                &["[render-flatpak-overrides] DRIFT: var/lib/flatpak/overrides/global"],
            ),
            (
                "a new cursor size that was not rendered",
                &[Swap(SSOT, "\ncursor_size      = 24", "\ncursor_size      = 97")],
                &["DRIFT: var/lib/flatpak/overrides/global"],
            ),
            (
                "a variable taken from a setting that does not exist",
                &[Swap(
                    SSOT,
                    "\nXCURSOR_SIZE = \"appearance.cursor_size\"",
                    "\nXCURSOR_SIZE = \"appearance.negprobe_unset\"",
                )],
                &["environment_from.XCURSOR_SIZE: SSOT key appearance.negprobe_unset is not set"],
            ),
        ],
    },
    Fault {
        check: "check_dotfiles_projection",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a hand-edited btop theme",
                &[Append(BTOP, "theme[title]=\"#000001\"\n")],
                &["btop: etc/btop/themes/mios.theme drifted from SSOT projection"],
            ),
            (
                "a desktop-only key in the devcontainer settings",
                &[Swap(
                    DEVCONTAINER,
                    "\n      \"settings\": {",
                    "\n      \"settings\": {\n        \"window.customTitleBarVisibility\": \"never\",",
                )],
                &[
                    "/.devcontainer/devcontainer.json: desktop-only key window.customTitleBarVisibility",
                ],
            ),
            (
                // Every settings block lacks the key, so a scan for listed keys alone would pass.
                "a desktop-only key that left the list",
                &[Swap(
                    SSOT,
                    "\n    \"window.customTitleBarVisibility\",",
                    "\n",
                )],
                &["/.devcontainer/devcontainer.json: SSOT key window.customTitleBarVisibility is missing"],
            ),
        ],
    },
    Fault {
        check: "check_tmux_theme",
        base: Files(&[SSOT, TMUX]),
        setup: &[],
        rows: &[(
            "a hand-edited tmux theme",
            &[Append(TMUX, "\n# planted\nset -g status off\n")],
            &["usr/share/mios/tmux/mios-theme.tmux.conf: out of sync with mios.toml [theme.tmux] projection"],
        )],
    },
    Fault {
        check: "check_btop_theme",
        base: Files(&[SSOT, BTOP, "usr/share/mios/theme/templates/btop-mios.theme.tmpl"]),
        setup: &[],
        rows: &[(
            "a btop theme edited by hand",
            &[Append(BTOP, "\n# planted\ntheme[main_bg]=\"#000000\"\n")],
            &["duplicate theme key 'main_bg'"],
        )],
    },
    Fault {
        check: "check_fastfetch",
        base: Files(&[SSOT, FASTFETCH]),
        setup: &[],
        rows: &[
            (
                "a colour that is not one",
                &[Swap(
                    SSOT,
                    "\nbg          = \"#363450\"",
                    "\nbg          = \"INVALID_HEX\"",
                )],
                &["malformed hex colour for [colors].bg"],
            ),
            (
                "a hand-edited golden file",
                &[Append(FASTFETCH, "\n// planted\n")],
                &["fastfetch config drifted from SSOT projection at <root>/tests/golden/fastfetch/mock.jsonc"],
            ),
        ],
    },
    Fault {
        check: "check_vendored_assets_non_stub",
        base: Files(&[]),
        setup: VENDORED,
        rows: &[(
            "a stub among the vendored files",
            &[Write("usr/share/mios/vendored/fake_stub.tmp", "Stub\n")],
            &["vendored/fake_stub.tmp (5 bytes - stub file)"],
        )],
    },
    Fault {
        check: "check_no_pending_snapshots",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[(
            "a snapshot nobody accepted, not even tracked",
            &[Loose("tools/native/planted/tests/snapshots/x.snap.new", "")],
            &["pending snapshot artifact: tools/native/planted/tests/snapshots/x.snap.new"],
        )],
    },
    Fault {
        check: "check_impossible_eol_regressions",
        base: Files(&[SSOT]),
        setup: &[Write("usr/share/doc/mios/concepts/planted.md", "")],
        rows: &[(
            "an on-host Tang package",
            &[Append(SSOT, "eol_test_pkg = [\"tang\"]\n")],
            &["Found tang package in mios.toml (on-host Tang is prohibited)"],
        )],
    },
    Fault {
        check: "check_ci_suite_coverage",
        base: Whole,
        setup: &[],
        rows: &[(
            "a suite taken out of its tier",
            &[Swap(SSOT, "\n    \"tests/test-directory-dispatch.sh\",", "")],
            &["tests/test-directory-dispatch.sh is tracked but runs in no tier and is not exempt"],
        )],
    },
    Fault {
        check: "check_ci_workflow_parity",
        base: Files(&[SSOT, FORGEJO, ".github/workflows/mios-ci.yml"]),
        setup: &[],
        rows: &[(
            "a gate step renamed in one workflow",
            &[Swap(
                FORGEJO,
                "\n      - name: Rust format, lint and tests\n",
                "\n      - name: Rust gate renamed\n",
            )],
            &[".forgejo/workflows/build-mios.yml: gate step missing: Rust format, lint and tests"],
        )],
    },
    Fault {
        check: "check_tracked_readable",
        base: Files(&["tools/README.md", TRACKED]),
        setup: &[],
        rows: &[(
            "a tracked file missing from the worktree",
            &[Lost("tools/README.md")],
            &["tracked but absent from the worktree: tools/README.md"],
        )],
    },
    Fault {
        check: "check_leaked_fixtures",
        base: Files(&[SSOT, "VERSION"]),
        setup: &[],
        rows: &[(
            "a planted marker left in a tracked file",
            // Assembled, so that this file is no finding.
            &[Append(
                "VERSION",
                concat!("# mios-", "neg", "test-leak-probe\n"),
            )],
            &[concat!(
                "VERSION:2: carries an injected test fixture: # mios-",
                "neg",
                "test-leak-probe"
            )],
        )],
    },
    Fault {
        check: "check_test_hermeticity",
        base: Files(&["tools/drift-checks.py", TRACKED]),
        setup: &[],
        rows: &[
            (
                // In a subdirectory: the check once listed only the top level.
                "a live database in a nested suite",
                &[Write(
                    "usr/lib/mios/agent-pipe/tests/test_fake_live_resource.py",
                    "import psycopg\ndef test_live():\n    conn = psycopg.connect(\"dbname=mios user=mios\")\n",
                )],
                &["agent-pipe/tests/test_fake_live_resource.py:3 calls live network/DB resource (psycopg.connect)"],
            ),
            (
                "a skip in another test, and a server elsewhere",
                &[
                    Write(
                        PROBE,
                        "import urllib.request\ndef test_a(self):\n    self.skipTest('no server')\n\
                         def test_b(self):\n    urllib.request.build_opener()\n",
                    ),
                    Write(
                        "tests/test-nested.py",
                        "import urllib.request\ndef section():\n    class T:\n        def test_a(self):\n            \
                         self.skipTest('no server')\n        def test_b(self):\n            \
                         urllib.request.build_opener()\n",
                    ),
                    Write(
                        "tests/test-remote.py",
                        "import http.client\nhttp.client.HTTPConnection('example.org', 80)\n",
                    ),
                ],
                &[
                    "tests/test-nested.py:7 calls live network/DB resource (urllib.request.build_opener)",
                    "tests/test-planted.py:5 calls live network/DB resource (urllib.request.build_opener)",
                    "tests/test-remote.py:2 calls live network/DB resource (http.client.HTTPConnection)",
                ],
            ),
            (
                "a test that skips itself, and its own loopback server",
                &[Write(
                    PROBE,
                    "import urllib.request\nfrom http.client import HTTPConnection\n\
                     def test_a(self):\n    self.skipTest('no server')\n    urllib.request.build_opener()\n\
                     def test_b(self):\n    HTTPConnection('127.0.0.1', self.port)\n",
                )],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_failure_path_cleanup",
        base: Files(&["tools/drift-checks.py", TRACKED]),
        setup: &[
            Write("usr/share/mios/mios.toml", "[tests]\nmax_failure_path_leaks = 0\n"),
            Write(PROBE, "import shutil, tempfile\nd = tempfile.mkdtemp()\ntry:\n    pass\nfinally:\n    shutil.rmtree(d)\n"),
        ],
        rows: &[(
            "a directory removed on the passing path alone",
            &[Write(
                PROBE,
                "import shutil, tempfile\ndef test():\n    d = tempfile.mkdtemp()\n    assert d\n    shutil.rmtree(d)\n",
            )],
            &["tests/test-planted.py:3 makes a temporary", "failure-path leaks 1 > ceiling 0"],
        )],
    },
    Fault {
        check: "check_temp_fixture_cleanup",
        base: Files(&["tools/drift-checks.py", TRACKED]),
        setup: &[Write("tests/test-no-directory.py", "")],
        rows: &[
            (
                "a test that never removes its directory",
                &[Write(
                    "tools/test_mios-leaky-fixture-probe.py",
                    "import tempfile\nd = tempfile.mkdtemp()\n",
                )],
                &["tools/test_mios-leaky-fixture-probe.py makes a temporary directory and never removes it"],
            ),
            (
                "directories another one of the same name does not cover",
                &[
                    Write(
                        PROBE,
                        "import shutil, tempfile\n\
                         TMP = tempfile.mkdtemp()\n\
                         def make():\n    return tempfile.mkdtemp(dir=TMP)\n\
                         def other():\n    TMP = tempfile.mkdtemp()\n    shutil.rmtree(TMP)\n",
                    ),
                    Write(
                        "tests/test-scopes.py",
                        "import tempfile\n\
                         def one():\n    with tempfile.TemporaryDirectory() as d:\n        pass\n\
                         def two(d):\n    tempfile.mkdtemp(dir=d)\n\
                         def make():\n    return tempfile.mkdtemp()\n\
                         def three():\n    make()\n",
                    ),
                ],
                &[
                    "tests/test-planted.py:4 makes a temporary directory nothing removes",
                    "tests/test-scopes.py:6 makes a temporary directory nothing removes",
                    "tests/test-scopes.py:8 makes a temporary directory nothing removes",
                ],
            ),
            (
                "directories inside one that is removed, and a maker called where another has its name",
                &[Write(
                    PROBE,
                    "import atexit, shutil, tempfile\n\
                     TMP = tempfile.mkdtemp()\natexit.register(shutil.rmtree, TMP)\n\
                     def make():\n    return tempfile.mkdtemp(dir=TMP)\n\
                     def inside():\n    with tempfile.TemporaryDirectory() as d:\n        tempfile.mkdtemp(dir=d)\n\
                     class T:\n    def setUp(self):\n        t = tempfile.TemporaryDirectory()\n        self.tmp = t.name\n\
                     \x20   def test(self):\n        tempfile.mkdtemp(dir=self.tmp)\n\
                     def one():\n    def scratch():\n        d = tempfile.mkdtemp()\n        return d\n\
                     \x20   d = scratch()\n    shutil.rmtree(d)\n\
                     def two():\n    def scratch():\n        return 1\n    scratch()\n",
                )],
                &[],
            ),
        ],
    },
];

pub const CASES: &[Case] = &[
    (
        "check_vendored_assets_non_stub: a stub inside a bundle",
        stub_in_bundle,
    ),
    ("the gate refuses a check that writes", read_only_gate),
];

fn stub_in_bundle() -> Check {
    let member = "usr/share/mios/vendored/k3s/k3s";
    for (size, stub) in [(200, false), (5, true)] {
        let tree = Tree::new(&Files(&[]), &[VENDORED])?;
        let there = tree.root().join("usr/share/mios/vendored");
        write(&tree.root().join(member), &"x".repeat(size));
        let tar = run("tar").args(["--remove-files", "-cf", "planted.tar", "k3s/k3s"]);
        tar.dir(&there).ok()?;
        let done = tree.gate("check_vendored_assets_non_stub")?;
        assert_eq!(done.code != 0, stub, "{}", done.out);
        if stub {
            has(&done.out, &["planted.tar:k3s/k3s (5 bytes - stub file)"])?;
        }
    }
    Ok(())
}

/// A copy of the gate with one check that reads the tree and one that writes to it.
fn read_only_gate() -> Check {
    let tree = Tree::new(&Files(&[NAMES]), &[])?;
    let last = "main \"$@\"\n";
    let checks = text(GATE).strip_suffix(last);
    let checks = checks.ok_or("the gate no longer ends in main, so the copy would not run")?;
    let gate = tree.root().join("gate.sh");
    let planted = format!(
        "check_zz_reads() {{ cat \"$ROOT/{NAMES}\" >/dev/null; }}\n\
         check_zz_writes() {{ echo planted >> \"$ROOT/{NAMES}\"; }}\n"
    );
    write(&gate, &[checks, &planted, last].concat());
    let gate = |check: &str| {
        let run = run("bash").args([gate.as_os_str(), check.as_ref()]);
        run.env("MIOS_DRIFT_CHECK_ROOT", tree.root())
    };
    gate("check_zz_reads").ok()?;
    gate("check_zz_writes").refused(&format!("must be read-only: {NAMES}"))?;
    Ok(())
}
