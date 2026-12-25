// AI-hint: Planted faults for the checks of the drift gate on versions and pins.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const VERSIONS: &str = "[meta]\nmios_version = \"0.3.0\"\n[versions]\nfedora = \"45\"\n";
const OS_RELEASE: &str = "usr/lib/os-release";
const PIN: &str = "rust-toolchain.toml";
const GRANDFATHERED: &str = "usr/share/mios/templates/conformance-grandfathered.list";
const EXEMPTIONS: &str = "[drift.generated_ceilings]\n";
const RAISED: Do = Swap(SSOT, "max_unreachable = 0\n", "max_unreachable = 99\n");
const RESOLVER: &str = "usr/libexec/mios/mios-resolve-latest";
const SYS_BUILD: &str = "usr/libexec/mios/57-mios-sys-build.sh";
const DOWNLOAD: &str = "usr/share/mios/windows/negative-probe-fetch.ps1";
const CARGO_DENY: &str = "bin/cargo";

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_version_ssot",
        base: Files(&[]),
        setup: &[
            Write(SSOT, VERSIONS),
            Write("VERSION", "0.3.0\n"),
            Write("tools/version.sh", "echo 0.3.0\n"),
            Write(OS_RELEASE, "VERSION=\"0.3.0\"\nVERSION_ID=\"45\"\nPLATFORM_ID=\"platform:f45\"\n"),
        ],
        rows: &[
            (
                "the VERSION file is ahead",
                &[Write("VERSION", "9.9.9\n")],
                &["VERSION file = [9.9.9], expected [0.3.0]"],
            ),
            (
                "VERSION_ID is the MiOS release",
                &[Swap(OS_RELEASE, "VERSION_ID=\"45\"", "VERSION_ID=\"0.3.0\"")],
                &["os-release VERSION_ID = [0.3.0], expected [45]"],
            ),
            (
                "PLATFORM_ID names another Fedora",
                &[Swap(OS_RELEASE, "platform:f45", "platform:f1")],
                &["os-release PLATFORM_ID = [platform:f1], expected [platform:f45]"],
            ),
            (
                "a script names another version",
                &[Write("tools/version.sh", "echo 0.987.654\n")],
                &["tools/version.sh:1 hardcodes different version literal [0.987.654]"],
            ),
            (
                "a dependency has its own version",
                &[Write("tools/a/Cargo.toml", "[package]\nversion = \"0.3.0\"\n[dependencies]\nb = \"0.987.654\"\n")],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_no_hardcode_version",
        base: Files(&["usr/libexec/mios/mios-version-lint", "tools/lib/miosd.sh"]),
        setup: &[Write(SSOT, "[build.float]\npinned_refs = []\n")],
        rows: &[
            (
                "a download URL with a version",
                &[Program(
                    "usr/libexec/mios/probe.sh",
                    "curl -LO https://example.com/releases/download/v1.2.3/x\n",
                )],
                &["usr/libexec/mios/probe.sh:1: URL version literal: curl -LO https://example.com/"],
            ),
            (
                "a digest in a unit",
                &[Write("usr/a.container", DIGEST)],
                &["usr/a.container:1: Hardcoded @sha256 image digest"],
            ),
            (
                "a digest in a test fixture",
                &[Write("tools/a/tests/fixtures/a.container", DIGEST)],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_toolchain_pin",
        base: Files(&[SSOT, PIN]),
        setup: &[],
        rows: &[
            (
                "the pin is edited by hand",
                &[Swap(PIN, "channel = \"stable\"", "channel = \"1.0.0\"")],
                &["rust-toolchain.toml differs from its projection"],
            ),
            (
                "the setting moved on",
                &[Swap(SSOT, "channel = \"stable\"", "channel = \"9.9.9\"")],
                &["rust-toolchain.toml differs from its projection"],
            ),
            (
                "there is no pin",
                &[Gone(PIN)],
                &["rust-toolchain.toml is missing or unreadable"],
            ),
            (
                "no component is declared",
                &[Swap(
                    SSOT,
                    "components = [\"clippy\", \"rustfmt\", \"llvm-tools-preview\"]",
                    "components = []",
                )],
                &["[build.toolchain].components is empty"],
            ),
        ],
    },
    // The task list is there for its size, some 14 MiB.
    Fault {
        check: "check_size_ceiling",
        base: Files(&["tasks.jsonl"]),
        setup: &[Write(SSOT, "[legibility]\nmax_tracked_mb = 100\ntracked_mb_headroom = 100\n")],
        rows: &[
            (
                "the tree is larger than its ceiling",
                &[Swap(SSOT, "max_tracked_mb = 100", "max_tracked_mb = 1")],
                &["max_tracked_mb = 1 is BELOW the measured floor of"],
            ),
            (
                "the ceiling is far above the headroom",
                &[Swap(SSOT, "max_tracked_mb = 100", "max_tracked_mb = 99999")],
                &["max_tracked_mb = 99999 exceeds"],
            ),
            (
                "no headroom is declared",
                &[Swap(SSOT, "tracked_mb_headroom = 100\n", "")],
                &["[legibility].tracked_mb_headroom is absent"],
            ),
        ],
    },
    Fault {
        check: "check_grandfather_ceiling",
        base: Files(&[SSOT, GRANDFATHERED]),
        setup: &[],
        rows: &[
            (
                "one more entry",
                &[Append(GRANDFATHERED, "usr/share/mios/negative-test-appended-entry.txt\n")],
                &["conform the new file instead of appending it"],
            ),
            (
                "one entry less",
                &[Swap(GRANDFATHERED, "automation/lib/globals.ps1\n", "")],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_ratchet_direction",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a raised ceiling",
                &[RAISED],
                &["ratchet ceiling 'build.tool_dispatch.max_unreachable' INCREASED from 0 to 99"],
            ),
            (
                "an exemption without a reason",
                &[RAISED, Swap(SSOT, EXEMPTIONS, "[drift.generated_ceilings]\n\"build.tool_dispatch.max_unreachable\" = \"\"\n")],
                &["'build.tool_dispatch.max_unreachable' carries no `reason`"],
            ),
            (
                "an exemption with its reason",
                &[RAISED, Swap(SSOT, EXEMPTIONS, "[drift.generated_ceilings]\n\"build.tool_dispatch.max_unreachable\" = \"a planted budget\"\n")],
                &[],
            ),
            (
                "an exemption for no ceiling",
                &[Swap(SSOT, EXEMPTIONS, "[drift.generated_ceilings]\n\"no.such.ceiling\" = \"stale\"\n")],
                &["'no.such.ceiling' is not a ceiling in"],
            ),
        ],
    },
    Fault {
        check: "check_resolver_ssot_refs",
        base: Files(&[SSOT, RESOLVER]),
        setup: &[],
        rows: &[(
            "an image named in the script",
            &[Append(RESOLVER, "    local drifted_ref=\"docker.io/pgvector/pgvector:pg16\"\n")],
            &["\"docker.io/pgvector/pgvector:pg16\"", "carries a hardcoded registry image ref"],
        )],
    },
    Fault {
        check: "check_curl_retry",
        base: Files(&[SYS_BUILD]),
        setup: &[],
        rows: &[
            (
                "a download without a retry",
                &[Append(SYS_BUILD, "\ncurl https://example.com/unretried_probe.tar.gz -o /tmp/probe.tar.gz\n")],
                &["unretried network fetch: usr/libexec/mios/57-mios-sys-build.sh:"],
            ),
            (
                "a download with one",
                &[Append(SYS_BUILD, "\ncurl --retry 3 https://example.com/probe.tar.gz -o /tmp/probe.tar.gz\n")],
                &[],
            ),
        ],
    },
    // The control server only names curl, in the programs it refuses to start.
    Fault {
        check: "check_unpinned_runtime_fetches",
        base: Files(&["usr/share/mios/windows/mios-oscontrol-server.ps1"]),
        setup: &[],
        rows: &[
            (
                "a download that is not verified",
                &[Write(DOWNLOAD, "Invoke-WebRequest -Uri \"https://example.com/x.zip\" -OutFile x.zip\n")],
                &["Runtime download in negative-probe-fetch.ps1 lacks SHA-256"],
            ),
            (
                "one with curl, beside a list that names it",
                &[Write(DOWNLOAD, "$denied = @('net', 'curl', 'ssh')\n& 'curl' -o x.zip https://example.com/x.zip\n")],
                &["Runtime download in negative-probe-fetch.ps1 lacks SHA-256"],
            ),
        ],
    },
    // A stand-in for cargo, so that the verdict does not depend on the advisories of the day.
    Fault {
        check: "check_cargo_deny",
        base: Files(&["tools/native/deny.toml"]),
        setup: &[
            Program(CARGO_DENY, "#!/bin/sh\nexit 0\n"),
            Program("bin/cargo-deny", "#!/bin/sh\nexit 0\n"),
            Env("PATH", "<root>/bin:/usr/bin:/bin"),
        ],
        rows: &[
            (
                "there is no policy",
                &[Gone("tools/native/deny.toml")],
                &["tools/native/deny.toml missing"],
            ),
            (
                "a dependency breaks the policy",
                &[Program(CARGO_DENY, "#!/bin/sh\necho \"refused: $*\"\nexit 3\n")],
                &["refused: deny --manifest-path", "cargo deny check failed (exit 3)"],
            ),
        ],
    },
    Fault {
        check: "check_cargo_manifest_generated",
        base: Whole,
        setup: &[],
        rows: &[(
            "a crate is not in the workspace",
            &[Swap("tools/native/Cargo.toml", "    \"xtask\",\n", "")],
            &["tools/native/Cargo.toml differs from its projection"],
        )],
    },
    Fault {
        check: "check_bash_phase_ratchet",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[legibility]\nmax_automation_phases = 2\n"),
            Write("automation/01-a.sh", ""),
            Write("automation/02-b.sh", ""),
        ],
        rows: &[
            (
                "one more phase script",
                &[Write("automation/99-dummy-test-phase.sh", "")],
                &["3 phase script(s) exceed [legibility].max_automation_phases = 2 -- fold a phase"],
            ),
            (
                "a ceiling above the count",
                &[Swap(SSOT, "= 2", "= 92")],
                &["max_automation_phases is 92 but only 2 phase script(s) exist"],
            ),
            (
                "no ceiling",
                &[Write(SSOT, "[legibility]\n")],
                &["[legibility].max_automation_phases is absent"],
            ),
        ],
    },
    Fault {
        check: "check_module_length",
        base: Files(&[]),
        setup: &[
            Write(
                SSOT,
                "[refactor]\nmax_lines = 3\nsubmodule_roots = [\"mios_pipe/\"]\n[debt.module_ceiling_grandfathered]\n\"tools/old.py\" = 4\n",
            ),
            Write("tools/old.py", "1\n2\n3\n4\n"),
            Write("usr/lib/mios/agent-pipe/mios_pipe/routing/short.py", "1\n2\n3\n"),
        ],
        rows: &[
            (
                "a long module two folders deep",
                &[Write("usr/lib/mios/agent-pipe/mios_pipe/routing/long.py", "1\n2\n3\n4\n")],
                &["mios_pipe/routing/long.py is 4 lines, above the 3-line limit"],
            ),
            (
                "a long script without an ending",
                &[Write("usr/libexec/mios/long", "#!/usr/bin/env python3\n2\n3\n4\n")],
                &["usr/libexec/mios/long is 4 lines, above the 3-line ceiling"],
            ),
            (
                "a recorded module grew",
                &[Append("tools/old.py", "5\n")],
                &["tools/old.py grew to 5 lines, above its grandfathered 4"],
            ),
            (
                "a recorded module is gone",
                &[Gone("tools/old.py")],
                &["names a file that no longer exists: tools/old.py"],
            ),
        ],
    },
];
const DIGEST: &str = "Image=example.invalid/a@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";

pub const CASES: &[Case] = &[
    ("check_names_registry: git does not list the files", || {
        let names = "usr/share/mios/referenced_names.txt";
        let tree = Tree::new(
            &Files(&[]),
            &[&[
                Write(SSOT, "[ports]\nhttp = 80\n"),
                Write(names, "EXTERNAL_NAME\n"),
                Write("consumer.sh", concat!("echo ${MIOS_", "PORTS_HTTP}\n")),
            ]],
        )?;
        let registry = || {
            let run = run(programs().join("mios-gen")).args(["names-registry", "--root"]);
            run.args([tree.root()]).env("MIOS_TOML_ROOT", tree.root())
        };
        registry().ok()?;
        registry().args(["--check"]).ok()?;
        let before = tree.text(names);
        let dead = dead_git(&tree);
        registry()
            .args(["--check"])
            .path_first(&dead)
            .refused("git ls-files failed")?;
        registry()
            .path_first(&dead)
            .refused("git ls-files failed")?;
        assert_eq!(tree.text(names), before, "written without a list of files");
        Ok(())
    }),
    ("check_version_ssot: git does not list the files", || {
        let files: &[Do] = &[Write(SSOT, VERSIONS), Write("tools/a.sh", "echo 0.3.0\n")];
        let tree = Tree::new(&Files(&[]), &[files])?;
        let scan = || {
            let run = run(programs().join("mios-gate")).args(["version-literals-ssot", "--root"]);
            run.args([tree.root()])
        };
        scan().ok()?;
        scan()
            .path_first(&dead_git(&tree))
            .refused("git ls-files failed, so no file was scanned")?;
        Ok(())
    }),
];

/// A folder with a git that refuses everything.
fn dead_git(tree: &Tree) -> PathBuf {
    let dir = tree.root().join(".git/dead");
    let refuse = "#!/bin/sh\necho 'fatal: refusing to list' >&2\nexit 128\n";
    stand_in(&dir, "git", refuse);
    dir
}
