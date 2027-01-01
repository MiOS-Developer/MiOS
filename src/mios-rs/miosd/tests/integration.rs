// AI-hint: Integration tests for miosd: build progress CLI and adapter, drift-check registry, render-kargs unmanaged-karg preservation, and the resolver inline-table twin (Law 13).
// AI-related: /usr/share/mios/templates/rust, automation/build.sh, src/mios-rs/mios-build/src/progress.rs, src/mios-rs/miosd/src/drift/mod.rs, src/mios-rs/miosd/src/main.rs, automation/75-kargs-render.sh, usr/lib/bootc/kargs.d, usr/share/mios/mios.toml, tools/native/mios-resolver/src/walk.rs, usr/lib/mios/mios_toml.py, tools/drift-checks.py

use std::sync::{Mutex, MutexGuard};

/// One test at a time: several modules edit real-tree files under a restore guard.
fn tree_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

mod build_progress {
    use std::io::Write;
    use std::path::Path;
    use std::process::{Command, Stdio};

    fn cli(
        root: &Path,
        state: &Path,
        event: &str,
        extra: &[&str],
        input: Option<&str>,
    ) -> Result<std::process::Output, Box<dyn std::error::Error>> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_miosd"))
            .args(["build-progress", "--root"])
            .arg(root)
            .arg("--state")
            .arg(state)
            .args(["--event", event])
            .args(extra)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(input) = input {
            child
                .stdin
                .take()
                .ok_or("missing CLI stdin")?
                .write_all(input.as_bytes())?;
        }
        drop(child.stdin.take());
        Ok(child.wait_with_output()?)
    }

    fn fixture(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(root.join("usr/share/mios"))?;
        std::fs::write(
            root.join("usr/share/mios/mios.toml"),
            "[pipeline.console]\nwidth=100\nbar_width=24\n",
        )?;
        Ok(())
    }

    #[test]
    fn actual_cli_is_atomic_rejects_duplicates_and_refuses_incomplete_success(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let _tree = super::tree_lock();
        let temp = tempfile::tempdir()?;
        fixture(temp.path())?;
        let state = temp.path().join("state.json");
        assert!(
            cli(temp.path(), &state, "init", &[], Some("first\nsecond\n"))?
                .status
                .success()
        );
        assert!(!cli(temp.path(), &state, "init", &[], Some("overwrite\n"))?
            .status
            .success());
        assert!(!state.with_extension("lock").exists());
        let before = std::fs::read(&state)?;
        assert!(!cli(
            temp.path(),
            &state,
            "result",
            &["--name", "first", "--status", "pass"],
            None
        )?
        .status
        .success());
        assert_eq!(before, std::fs::read(&state)?);
        assert!(!cli(temp.path(), &state, "finish", &[], None)?
            .status
            .success());
        for name in ["first", "second"] {
            assert!(cli(temp.path(), &state, "start", &["--name", name], None)?
                .status
                .success());
            assert!(cli(
                temp.path(),
                &state,
                "result",
                &["--name", name, "--status", "pass"],
                None
            )?
            .status
            .success());
        }
        let result = cli(temp.path(), &state, "finish", &[], None)?;
        assert!(result.status.success());
        assert!(String::from_utf8(result.stdout)?.contains("2/2 100%"));
        assert!(!state.with_extension("lock").exists());
        Ok(())
    }

    #[test]
    fn actual_ssot_post_plan_preserves_operator_names_and_rejects_missing_or_injected_gates(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let _tree = super::tree_lock();
        let temp = tempfile::tempdir()?;
        fixture(temp.path())?;
        let path = temp.path().join("usr/share/mios/mios.toml");
        let source = include_str!("../../../../usr/share/mios/mios.toml");
        let invoke = || {
            Command::new(env!("CARGO_BIN_EXE_miosd"))
                .args(["build", "--post-list"])
                .env("MIOS_ROOT", temp.path())
                .output()
        };
        std::fs::write(&path, source)?;
        let baseline = invoke()?;
        assert!(
            baseline.status.success(),
            "{}",
            String::from_utf8_lossy(&baseline.stderr)
        );
        assert_eq!(String::from_utf8(baseline.stdout)?.lines().count(), 6);
        std::fs::write(
            &path,
            source.replace(
                "name = \"post-package-health\"",
                "name = \"operator-package-health\"",
            ),
        )?;
        let changed = invoke()?;
        assert!(changed.status.success());
        assert!(
            String::from_utf8(changed.stdout)?.contains("operator-package-health:package_health")
        );
        for modified in [
            source.replace(
                "{ name = \"99-postcheck.sh\", action = \"invariants\" },",
                "",
            ),
            source.replace(
                "action = \"invariants\"",
                "action = \"invariants; touch injected\"",
            ),
            source.replace("name = \"post-package-health\"", "name = \"bad:identity\""),
            source.replace("action = \"image_digests\"", "action = \"invariants\""),
        ] {
            assert_ne!(
                modified, source,
                "a mutation that changes nothing proves nothing"
            );
            std::fs::write(&path, modified)?;
            assert!(!invoke()?.status.success());
        }
        // Ruling Q8: a source-tree gate put back into the bake fails the plan.
        let anchor = "{ name = \"99-postcheck.sh\", action = \"invariants\" },";
        for (name, action) in [
            ("97-ssot-lint.sh", "ssot"),
            ("98-drift-checks.sh", "drift"),
            ("post-agent-tests", "agent_tests"),
            ("post-libexec-tests", "libexec_tests"),
        ] {
            let readded = source.replace(
                anchor,
                &format!("{anchor}\n    {{ name = \"{name}\", action = \"{action}\" }},"),
            );
            assert_ne!(readded, source, "the Q8 plant must land");
            std::fs::write(&path, readded)?;
            let refused = invoke()?;
            assert!(
                !refused.status.success(),
                "{action} re-added to the bake was accepted"
            );
            assert!(String::from_utf8_lossy(&refused.stderr).contains("ruling Q8"));
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn real_shell_adapter_cannot_swallow_gate_failures_or_missing_dependencies(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let _tree = super::tree_lock();
        let temp = tempfile::tempdir()?;
        fixture(temp.path())?;
        let source = include_str!("../../../../automation/build.sh");
        let start = source
            .find("_finding() {")
            .ok_or("missing native adapter")?;
        let end = source[start..]
            .find("\n[[ -n \"$_miosd\"")
            .ok_or("missing adapter boundary")?
            + start;
        let adapter = &source[start..end];
        let script = format!(
            r#"set -euo pipefail
_miosd=$1
_mios_root=$2
PROGRESS_DIR=$2
PROGRESS_STATE="$2/state.json"
SCRIPT_COUNT=0
FAIL_LOG=()
WARN_LOG=()
WARNED_JSON=()
declare -A PHASE_FATAL=([warn]=false)
{adapter}
bad_gate() {{ false; echo 'SWALLOWED_FAILURE'; return 0; }}
warn_gate() {{ return 7; }}
missing_gate() {{ _finding missing 'required test interpreter absent'; return 125; }}
printf '%s\n' good bad warn missing | "$_miosd" build-progress --root "$_mios_root" --state "$PROGRESS_STATE" --event init
_run_stage good true
_run_stage bad bad_gate
_run_stage warn warn_gate
_run_stage missing missing_gate
"$_miosd" build-progress --root "$_mios_root" --state "$PROGRESS_STATE" --event finish
"#
        );
        let output = Command::new("bash")
            .args([
                "-c",
                &script,
                "mios-build-control",
                env!("CARGO_BIN_EXE_miosd"),
            ])
            .arg(temp.path())
            .output()?;
        let stdout = String::from_utf8(output.stdout)?;
        assert!(!output.status.success(), "{stdout}");
        assert!(!stdout.contains("SWALLOWED_FAILURE"));
        assert!(
            !stdout.contains("4/4 100%"),
            "a stopped build must not report complete"
        );
        let state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(temp.path().join("state.json"))?)?;
        assert_eq!(
            state["completed"]
                .as_array()
                .ok_or("outcomes omitted")?
                .len(),
            2
        );
        assert_eq!(state["notes"].as_array().unwrap().len(), 0);
        assert_eq!(state["completed"][0]["status"], "pass");
        assert_eq!(state["completed"][1]["status"], "fail");
        Ok(())
    }
}

mod registry_integration {
    use miosd::drift::{Check, DriftCtx, Registry, SSOTParseCheck, Verdict};
    use std::path::PathBuf;

    #[test]
    fn test_full_registry_instantiation() {
        let _tree = super::tree_lock();
        let reg = Registry::new();
        assert!(
            !reg.checks.is_empty(),
            "Registry must contain registered checks"
        );
        // Duplicate ids silently break `miosd drift --only <id>` (the filter would
        // select several checks) and make the run summary ambiguous.
        let mut seen = std::collections::BTreeSet::new();
        for c in &reg.checks {
            assert!(
                !c.id().is_empty(),
                "every registered check needs a non-empty id"
            );
            assert!(
                seen.insert(c.id()),
                "duplicate check id registered: {}",
                c.id()
            );
        }
    }

    #[test]
    fn test_ssot_parse_check_live_repo() {
        let _tree = super::tree_lock();
        // CARGO_MANIFEST_DIR is <repo>/src/mios-rs/miosd, so the repo root is three
        // levels up. It was two, which pointed at <repo>/src -- where mios.toml does
        // not exist, so the guard below skipped the whole assertion and this test
        // could never fail.
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let root = manifest_dir.join("../../../");
        let mios_toml = root.join("usr/share/mios/mios.toml");
        assert!(
            mios_toml.exists(),
            "Live SSOT not found at {} -- this test must exercise the real repo, not skip",
            mios_toml.display()
        );
        let ctx = DriftCtx::new(root, false);
        let check = SSOTParseCheck;
        let verdict = check.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Pass(_)),
            "Live SSOT parse check failed: {:?}",
            verdict
        );
    }

    #[test]
    fn test_drift_check_nonexistent_root_reports_zero_pass() {
        let _tree = super::tree_lock();
        let temp = tempfile::tempdir().expect("tempdir");
        let nonexistent = temp.path().join("definitely_nonexistent_root");

        let output = std::process::Command::new(env!("CARGO_BIN_EXE_miosd"))
            .args(["drift-check", "--root"])
            .arg(&nonexistent)
            .output()
            .expect("execute miosd drift-check on nonexistent root");

        // The process exits non-zero (exit code 1)
        assert!(
            !output.status.success(),
            "drift-check on nonexistent root must not succeed"
        );
        assert_eq!(
            output.status.code(),
            Some(1),
            "drift-check on nonexistent root must exit with code 1"
        );

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let combined = format!("{stdout}\n{stderr}");

        // Exactly 0 checks report PASS (no hollow constant-pass stubs)
        assert!(
            stdout.contains("PASS 0 "),
            "Summary must explicitly report PASS 0 on nonexistent root: {stdout}"
        );
        assert!(
            !stdout.contains(" PASS +"),
            "No individual check may report PASS on a nonexistent root: {stdout}"
        );

        // Fails with explicit error diagnostic
        assert!(
            combined.contains("INCOMPLETE/FAILED"),
            "Summary status must be INCOMPLETE/FAILED: {combined}"
        );
        assert!(
            stderr.contains("No such file or directory")
                || stderr.contains("missing")
                || stderr.contains("absent"),
            "Must contain explicit error diagnostics for missing targets: {stderr}"
        );

        // Also verify on an existing empty directory to guarantee existence alone does not trigger passes
        let empty_dir = temp.path().join("empty_dir");
        std::fs::create_dir_all(&empty_dir).expect("create empty dir");
        let output_empty = std::process::Command::new(env!("CARGO_BIN_EXE_miosd"))
            .args(["drift-check", "--root"])
            .arg(&empty_dir)
            .output()
            .expect("execute miosd drift-check on empty dir");

        assert_eq!(
            output_empty.status.code(),
            Some(1),
            "empty dir must exit with code 1"
        );
        let stdout_empty = String::from_utf8_lossy(&output_empty.stdout);
        assert!(
            stdout_empty.contains("PASS 0 "),
            "Summary on empty dir must report PASS 0: {stdout_empty}"
        );
        assert!(
            !stdout_empty.contains(" PASS +"),
            "No check may report PASS on empty root: {stdout_empty}"
        );

        // In-process verification: running registry directly against nonexistent root must also fail
        let ctx = DriftCtx::new(nonexistent, false);
        let reg = Registry::new();
        assert!(
            !reg.run_all(&ctx, None),
            "Registry::run_all must return false on nonexistent root"
        );
    }

    #[test]
    fn test_drift_check_template_conformance_and_version_literals_fail_closed() {
        let _tree = super::tree_lock();
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();

        // T2 negative: with [templates.*] renamed to [xtemplates.*]
        let ssot_dir = root.join("usr/share/mios");
        std::fs::create_dir_all(&ssot_dir).expect("create ssot dir");
        std::fs::write(
            ssot_dir.join("mios.toml"),
            "[meta]\nmios_version = \"0.3.0\"\n[xtemplates.test]\nmatch = '.*\\.sh'\n",
        )
        .expect("write mios.toml");

        let output_t2 = std::process::Command::new(env!("CARGO_BIN_EXE_miosd"))
            .args([
                "drift-check",
                "--only",
                "check_template_conformance",
                "--root",
            ])
            .arg(root)
            .output()
            .expect("execute miosd drift-check check_template_conformance");

        assert!(
            !output_t2.status.success(),
            "check_template_conformance must fail when [templates] is renamed to [xtemplates]"
        );
        let out_t2 = format!(
            "{}{}",
            String::from_utf8_lossy(&output_t2.stdout),
            String::from_utf8_lossy(&output_t2.stderr)
        );
        assert!(
            !out_t2.contains(" PASS +"),
            "check_template_conformance must not report PASS when [templates] is missing: {out_t2}"
        );

        // T5 negative: with .git absent, check_no_hardcode_version must fail (cannot_run, not pass)
        let output_t5 = std::process::Command::new(env!("CARGO_BIN_EXE_miosd"))
            .args([
                "drift-check",
                "--only",
                "check_no_hardcode_version",
                "--root",
            ])
            .arg(root)
            .output()
            .expect("execute miosd drift-check check_no_hardcode_version");

        assert!(
            !output_t5.status.success(),
            "check_no_hardcode_version must fail when .git is absent"
        );
        let out_t5 = format!(
            "{}{}",
            String::from_utf8_lossy(&output_t5.stdout),
            String::from_utf8_lossy(&output_t5.stderr)
        );
        assert!(
            !out_t5.contains(" PASS +"),
            "check_no_hardcode_version must not report PASS when .git is absent: {out_t5}"
        );
    }
}

mod render_kargs {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    const SHIPPED_VFIO: &str = concat!(
    "# AI-hint: Configures kernel arguments for IOMMU, VFIO-PCI, and nested virtualization to enable hardware passthrough and virtualization features in the MiOS boot process.\n",
    "# Generated from mios.toml [kargs] SSOT\n",
    "kargs = [\n",
    "    \"rd.driver.pre=vfio-pci\",\n",
    "    \"kvm-intel.nested=1\",\n",
    "    \"intel_iommu=on\",\n",
    "    \"amd_iommu=on\",\n",
    "    \"iommu=pt\"\n",
    "]\n",
);

    struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new(kargs_table: &str) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            fs::write(dir.path().join("01-mios-vfio.toml"), SHIPPED_VFIO).expect("seed vfio");
            fs::write(dir.path().join("mios.toml"), kargs_table).expect("seed toml");
            Fixture { dir }
        }
        fn toml(&self) -> PathBuf {
            self.dir.path().join("mios.toml")
        }
        fn run(&self) -> std::process::Output {
            Command::new(env!("CARGO_BIN_EXE_miosd"))
                .args(["render-kargs", "--toml"])
                .arg(self.toml())
                .arg("--kargs-dir")
                .arg(self.dir.path())
                .output()
                .expect("run miosd")
        }
        fn vfio(&self) -> String {
            fs::read_to_string(self.dir.path().join("01-mios-vfio.toml")).expect("read vfio")
        }
        fn custom_exists(&self) -> bool {
            self.dir.path().join("99-mios-kargs.toml").exists()
        }
    }

    const DEFAULTS: &str = "[kargs]\niommu = \"on\"\nvfio_ids = \"\"\nhugepages = \"\"\nisolcpus = \"\"\nnohz_full = \"\"\nrcu_nocbs = \"\"\nTHP = \"\"\n";

    /// The regression this file exists for. The shipped drop-in,
    /// usr/lib/bootc/kargs.d/01-mios-vfio.toml, is NOT wholly generated:
    /// rd.driver.pre=vfio-pci binds vfio-pci in the initramfs before a
    /// GPU driver can claim the card, and kvm-intel.nested=1 enables nested KVM.
    /// Neither comes from any [kargs] key. A renderer that rebuilds the list from
    /// scratch deletes both from the kernel command line, exits 0, and leaves a
    /// header claiming the file came from SSOT.
    #[test]
    fn unmanaged_kargs_survive_a_render() {
        let _tree = super::tree_lock();
        let f = Fixture::new(DEFAULTS);
        assert!(f.run().status.success());
        let out = f.vfio();
        assert!(
            out.contains("\"rd.driver.pre=vfio-pci\""),
            "rd.driver.pre=vfio-pci was dropped from the kernel command line:\n{out}"
        );
        assert!(
            out.contains("\"kvm-intel.nested=1\""),
            "kvm-intel.nested=1 was dropped from the kernel command line:\n{out}"
        );
        assert_eq!(
            out, SHIPPED_VFIO,
            "the shipped file must round-trip exactly"
        );
    }

    #[test]
    fn iommu_mode_swaps_only_the_managed_trio() {
        let _tree = super::tree_lock();
        let f = Fixture::new(&DEFAULTS.replace("iommu = \"on\"", "iommu = \"amd\""));
        assert!(f.run().status.success());
        let out = f.vfio();
        assert!(out.contains("\"amd_iommu=on\"") && out.contains("\"iommu=pt\""));
        assert!(
            !out.contains("\"intel_iommu=on\""),
            "intel entry not removed:\n{out}"
        );
        assert!(
            out.contains("\"rd.driver.pre=vfio-pci\""),
            "unmanaged karg lost:\n{out}"
        );
    }

    #[test]
    fn vfio_ids_is_replaced_not_accumulated() {
        let _tree = super::tree_lock();
        let f = Fixture::new(&DEFAULTS.replace("vfio_ids = \"\"", "vfio_ids = \"10de:1db6\""));
        assert!(f.run().status.success());
        let first = f.vfio();
        assert!(first.contains("\"vfio-pci.ids=10de:1db6\""));
        assert!(f.run().status.success());
        assert_eq!(first, f.vfio(), "a second render must be a no-op");
    }

    #[test]
    fn custom_kargs_file_is_written_then_removed() {
        let _tree = super::tree_lock();
        let f = Fixture::new(&DEFAULTS.replace("isolcpus = \"\"", "isolcpus = \"2-7\""));
        assert!(f.run().status.success());
        assert!(
            f.custom_exists(),
            "99-mios-kargs.toml should exist when a custom karg is set"
        );
        fs::write(f.toml(), DEFAULTS).expect("rewrite toml");
        assert!(f.run().status.success());
        assert!(
            !f.custom_exists(),
            "stale 99-mios-kargs.toml must be removed"
        );
    }

    /// unwrap_or_default() on the read turned "the SSOT is unreadable" into
    /// "render the defaults anyway". A renderer that invents a kernel command line
    /// for a manifest it could not read is Skip-as-Pass with boot consequences.
    #[test]
    fn an_unreadable_ssot_fails_and_writes_nothing() {
        let _tree = super::tree_lock();
        let f = Fixture::new(DEFAULTS);
        fs::remove_file(f.toml()).expect("remove toml");
        assert!(!f.run().status.success(), "a missing SSOT must not exit 0");
        assert_eq!(f.vfio(), SHIPPED_VFIO, "nothing may be written on failure");
    }

    #[test]
    fn a_malformed_ssot_fails_and_writes_nothing() {
        let _tree = super::tree_lock();
        let f = Fixture::new("[kargs\niommu = \"on\"\n");
        assert!(!f.run().status.success(), "malformed TOML must not exit 0");
        assert_eq!(f.vfio(), SHIPPED_VFIO, "nothing may be written on failure");
    }
}

mod resolver_inline_twin {
    use std::path::Path;
    use std::process::Command;

    /// Keys out of order, a nested table that is not last, a Windows path: every
    /// rule of the inline contract, shaped like [desktop].apps.
    const SSOT: &str = r#"apps = [
  { role = "browser", overrides = { B = 2, A = 1 }, id = "org.example.App", remote = "flathub" },
  { path = 'C:\MiOS\bin', tags = ["x", "y"] },
]
"#;

    fn rust_render() -> String {
        let v: toml::Value = toml::from_str(SSOT).expect("fixture parses");
        mios_resolver::walk::process_val("desktop.apps", v.get("apps").expect("apps"), 0)
    }

    #[test]
    fn nested_tables_render_last_and_keys_sorted() {
        let _tree = super::tree_lock();
        assert_eq!(
            rust_render(),
            concat!(
                r#"{ id = "org.example.App", remote = "flathub", role = "browser", overrides = { A = 1, B = 2 } },"#,
                r#"{ path = 'C:\MiOS\bin', tags = ["x", "y"] }"#,
            )
        );
    }

    #[test]
    fn equals_the_python_twin() {
        let _tree = super::tree_lock();
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let script = format!(
            "import sys, tomllib; sys.path.insert(0, {lib:?}); import mios_toml; \
         print(mios_toml.process_val('desktop.apps', tomllib.loads(sys.stdin.read())['apps']))",
            lib = repo.join("usr/lib/mios").display().to_string()
        );
        let out = Command::new("python3")
            .args(["-c", &script])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut c| {
                use std::io::Write;
                c.stdin.take().expect("stdin").write_all(SSOT.as_bytes())?;
                c.wait_with_output()
            })
            .expect("python3 runs");
        assert!(out.status.success(), "python twin failed");
        assert_eq!(
            rust_render(),
            String::from_utf8_lossy(&out.stdout).trim_end()
        );
    }
}

mod typed_build_phases {
    use std::{fs, path::Path, process::Command};

    fn fixture(root: &Path) {
        fs::create_dir_all(root.join("usr/share/mios")).unwrap();
        fs::create_dir_all(root.join("automation")).unwrap();
        fs::write(
            root.join("usr/share/mios/mios.toml"),
            include_str!("../../../../usr/share/mios/mios.toml"),
        )
        .unwrap();
    }

    fn cli(root: &Path, phase: &str, toml: &Path, output: &Path) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_miosd"))
            .args(["build-phase", "--root"])
            .arg(root)
            .args(["--phase", phase])
            .env("MIOS_TOML", toml)
            .env("CHRONY_CONF", output)
            .env("UPS_CONF_DIR", output)
            .output()
            .unwrap()
    }

    #[test]
    fn typed_phases_preserve_the_full_ordered_profile_registry() {
        let _tree = super::tree_lock();
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let source: toml::Value = fs::read_to_string(temp.path().join("usr/share/mios/mios.toml"))
            .unwrap()
            .parse()
            .unwrap();
        let phases = source["build"]["phases"]["list"].as_array().unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_miosd"))
            .args(["build", "--list"])
            .env("MIOS_ROOT", temp.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // Without a profile it lists the full image's: every phase but the extras.
        let extras = source["profiles"]["extras_phases"].as_array().unwrap();
        let expected = phases
            .iter()
            .filter(|p| !extras.contains(&p["name"]))
            .map(|p| {
                format!(
                    "{}:{}",
                    p["script"].as_str().unwrap(),
                    p["fatal"].as_bool().unwrap()
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            expected
        );
        assert!(phases.len() > 75, "{} phases", phases.len());
        assert!(phases.iter().any(|p| p.get("native").is_some()));
        let registry = mios_build::PhaseRegistry::load_from_toml(
            &temp.path().join("usr/share/mios/mios.toml"),
        )
        .unwrap();
        let profiles = mios_build::Profiles::from_toml_str(
            &fs::read_to_string(temp.path().join("usr/share/mios/mios.toml")).unwrap(),
        )
        .unwrap();
        for (profile, expected_native) in [("core", 4), ("full", 4)] {
            let selected = registry
                .for_profile(&profiles.resolve(profile).unwrap())
                .unwrap();
            assert_eq!(
                selected.iter().filter(|p| p.native.is_some()).count(),
                expected_native
            );
        }
    }

    #[test]
    fn native_dispatch_preserves_existing_renderer_bytes_and_explicit_overrides() {
        let _tree = super::tree_lock();
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        for (index, text) in ["", "[network.ntp]\nservers=['operator-clock','backup-clock']\n[power.ups]\nname='operator-ups'\ndriver='custom-ups'\nport='usb'\ndesc='Configured UPS'\n"].iter().enumerate() {
            let toml = temp.path().join(format!("operator-{index}.toml"));
            fs::write(&toml, text).unwrap();
            let chrony = temp.path().join(format!("chrony-{index}.conf"));
            let direct = Command::new(env!("CARGO_BIN_EXE_miosd"))
                .args(["render-chrony", "--toml"]).arg(&toml).arg("--out").arg(&chrony)
                .output().unwrap();
            assert!(direct.status.success());
            let expected = fs::read(&chrony).unwrap();
            let config = std::str::from_utf8(&expected).unwrap();
            assert!(config.lines().any(|line| line == "confdir /etc/chrony.d"));
            assert!(
                !config.lines().any(|line| line.starts_with("refclock PHC ")),
                "PHC hardware is optional; only its runtime drop-in may open the device"
            );
            fs::remove_file(&chrony).unwrap();
            let phase = cli(temp.path(), "42-chrony-render.sh", &toml, &chrony);
            assert!(phase.status.success(), "{}", String::from_utf8_lossy(&phase.stderr));
            assert_eq!(fs::read(&chrony).unwrap(), expected);
            let nut = temp.path().join(format!("ups-{index}"));
            let direct = Command::new(env!("CARGO_BIN_EXE_miosd"))
                .args(["render-nut", "--toml"]).arg(&toml).arg("--out-dir").arg(&nut)
                .output().unwrap();
            assert!(direct.status.success());
            let names = ["nut.conf", "ups.conf", "upsd.conf", "upsmon.conf"];
            let expected = names.iter().map(|n| fs::read(nut.join(n)).unwrap()).collect::<Vec<_>>();
            for name in names { fs::remove_file(nut.join(name)).unwrap(); }
            let phase = cli(temp.path(), "43-nut-render.sh", &toml, &nut);
            assert!(phase.status.success(), "{}", String::from_utf8_lossy(&phase.stderr));
            for (name, bytes) in names.iter().zip(expected) { assert_eq!(fs::read(nut.join(name)).unwrap(), bytes); }
        }
    }

    #[test]
    fn unknown_missing_or_competing_native_handlers_fail_without_writes() {
        let _tree = super::tree_lock();
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let manifest = temp.path().join("usr/share/mios/mios.toml");
        let original = fs::read_to_string(&manifest).unwrap();
        let output = temp.path().join("must-not-exist");
        for (text, phase) in [
            (
                original.replace("native = \"chrony\"", "native = \"unknown\""),
                "42-chrony-render.sh",
            ),
            (
                original.replace("native = \"chrony\"", "native = 1"),
                "42-chrony-render.sh",
            ),
            (original.clone(), "not-registered.sh"),
            (original.clone(), "41-services.sh"),
        ] {
            fs::write(&manifest, text).unwrap();
            let result = cli(temp.path(), phase, &manifest, &output);
            assert!(!result.status.success());
            assert!(!output.exists());
            if phase == "41-services.sh" {
                assert_eq!(result.status.code(), Some(125));
            }
        }
        fs::write(&manifest, &original).unwrap();
        fs::write(
            temp.path().join("automation/42-chrony-render.sh"),
            "exit 0\n",
        )
        .unwrap();
        assert!(!cli(temp.path(), "42-chrony-render.sh", &manifest, &output)
            .status
            .success());
        assert!(!output.exists());
        fs::remove_file(temp.path().join("automation/42-chrony-render.sh")).unwrap();
        let missing = temp.path().join("missing.toml");
        assert!(!cli(temp.path(), "42-chrony-render.sh", &missing, &output)
            .status
            .success());
        assert!(!output.exists());
    }

    #[test]
    fn registered_shell_handler_propagates_failure_instead_of_skipping() {
        let _tree = super::tree_lock();
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let script = temp.path().join("automation/41-services.sh");
        fs::write(script, "exit 17\n").unwrap();
        let manifest = temp.path().join("usr/share/mios/mios.toml");
        let result = cli(
            temp.path(),
            "41-services.sh",
            &manifest,
            &temp.path().join("output"),
        );
        assert_eq!(result.status.code(), Some(17));
    }
    fn adapter(root: &Path, calls: &str, plan: &str) -> std::process::Output {
        let source = include_str!("../../../../automation/build.sh");
        let start = source.find("_finding() {").unwrap();
        let end = start + source[start..].find("\n[[ -n \"$_miosd\"").unwrap();
        let body = &source[start..end];
        let script = format!(
            r#"set -euo pipefail
_miosd=$1
_mios_root=$2
PROGRESS_DIR=$2
PROGRESS_STATE="$2/progress.json"
SCRIPT_COUNT=0
FAIL_LOG=()
WARN_LOG=()
WARNED_JSON=()
declare -A PHASE_FATAL=([warn]=false)
{body}
warn_gate() {{ return 7; }}
missing_gate() {{ _finding missing 'missing dependency'; return 125; }}
printf '%s\n' {plan} | "$_miosd" build-progress --root "$_mios_root" --state "$PROGRESS_STATE" --event init
{calls}
"$_miosd" build-progress --root "$_mios_root" --state "$PROGRESS_STATE" --event finish
"#
        );
        Command::new("bash")
            .args([
                "-c",
                &script,
                "mios-native-phases",
                env!("CARGO_BIN_EXE_miosd"),
            ])
            .arg(root)
            .env("MIOS_TOML", root.join("usr/share/mios/mios.toml"))
            .env("CHRONY_CONF", root.join("chrony.conf"))
            .env("UPS_CONF_DIR", root.join("ups"))
            .output()
            .unwrap()
    }

    #[test]
    fn actual_shell_adapter_executes_and_counts_both_native_phase_identities() {
        let _tree = super::tree_lock();
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let output = adapter(
            temp.path(),
            r#"
_run_stage 42-chrony-render.sh _run_script "$2/automation/42-chrony-render.sh"
_run_stage 43-nut-render.sh _run_script "$2/automation/43-nut-render.sh"
"#,
            "42-chrony-render.sh 43-nut-render.sh",
        );
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("2/2 100%"));
        let state: serde_json::Value =
            serde_json::from_slice(&fs::read(temp.path().join("progress.json")).unwrap()).unwrap();
        assert_eq!(state["completed"][0]["name"], "42-chrony-render.sh");
        assert_eq!(state["completed"][1]["name"], "43-nut-render.sh");
        assert!(state["completed"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["status"] == "pass"));
        assert!(temp.path().join("chrony.conf").is_file());
        for name in ["nut.conf", "ups.conf", "upsd.conf", "upsmon.conf"] {
            assert!(temp.path().join("ups").join(name).is_file());
        }
    }

    #[test]
    fn actual_shell_adapter_continues_a_warning_but_stops_on_missing_dependencies() {
        let _tree = super::tree_lock();
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let output = adapter(
            temp.path(),
            r#"
_run_stage good true
_run_stage warn warn_gate
_run_stage missing missing_gate
_run_stage after true
"#,
            "good warn missing after",
        );
        assert!(!output.status.success());
        let state: serde_json::Value =
            serde_json::from_slice(&fs::read(temp.path().join("progress.json")).unwrap()).unwrap();
        assert_eq!(state["completed"].as_array().unwrap().len(), 3);
        assert_eq!(state["completed"][1]["status"], "warn");
        assert_eq!(state["completed"][2]["status"], "missing");
        assert_eq!(state["notes"][0][0], "missing");
    }
    #[test]
    fn native_phase_catalog_exports_every_logical_id_without_profile_filtering() {
        let _tree = super::tree_lock();
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let manifest = temp.path().join("usr/share/mios/mios.toml");
        let source = fs::read_to_string(&manifest).unwrap();
        fs::write(
            &manifest,
            source.replace(
                "[profiles]\ndefault = \"full\"",
                "[profiles]\ndefault = \"core\"",
            ),
        )
        .unwrap();
        let invoke = || {
            Command::new(env!("CARGO_BIN_EXE_miosd"))
                .args(["build-phase-catalog", "--toml"])
                .arg(&manifest)
                .output()
                .unwrap()
        };
        let result = invoke();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let rows: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        let rows = rows.as_array().unwrap();
        assert!(rows.len() > 75, "{} phases", rows.len());
        assert!(rows.iter().any(|row| row.get("native").is_some()));
        for (index, row) in rows.iter().enumerate() {
            let expected = if index == 0 {
                vec![]
            } else {
                vec![rows[index - 1]["script"].as_str().unwrap()]
            };
            assert_eq!(row["deps"], serde_json::json!(expected));
        }
        let positions = [
            "55-native-build.sh",
            "56-fonts.sh",
            "54-bake-coderun-sandbox.sh",
        ]
        .map(|name| rows.iter().position(|row| row["script"] == name).unwrap());
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        for plant in [
            source.replace("native = \"chrony\"", "native = \"unknown\""),
            source.replace("43-nut-render.sh", "42-chrony-render.sh"),
            source.replace("42-chrony-render.sh", "../42-chrony-render.sh"),
        ] {
            fs::write(&manifest, plant).unwrap();
            let result = invoke();
            assert!(!result.status.success());
            assert!(
                result.stdout.is_empty(),
                "failed metadata must not emit a partial catalog"
            );
        }
    }
}

#[cfg(target_os = "linux")]
mod compositor_layers {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    /// mios-compositor.service runs as a throwaway account that may not read the
    /// host tier's secrets (root:mios-ai 0640): it leaves that layer out and
    /// names it instead of stopping.
    #[test]
    fn the_service_leaves_out_a_layer_of_secrets_and_names_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("usr/share/mios")).unwrap();
        fs::create_dir_all(root.join("etc/mios/mios.d")).unwrap();
        fs::write(
            root.join("usr/share/mios/mios.toml"),
            "[desktop.compositor]\nenabled = false\n",
        )
        .unwrap();
        let secret = root.join("etc/mios/mios.d/52-secret.toml");
        fs::write(&secret, "[ai]\nkey = \"x\"\n").unwrap();
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&secret).is_ok() {
            return; // an account that reads every file cannot be refused
        }
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_miosd"));
        cmd.args(["compositor", "serve"]).env("MIOS_ROOT", root);
        for name in [
            "MIOS_TOML",
            "MIOS_TOML_ROOT",
            "MIOS_VENDOR_TOML",
            "MIOS_VENDOR_TOML_D",
            "MIOS_HOST_TOML",
            "MIOS_HOST_TOML_D",
        ] {
            cmd.env_remove(name);
        }
        cmd.env("MIOS_USER_TOML", root.join("no-user.toml"))
            .env("MIOS_USER_TOML_D", root.join("no-user.d"));
        let out = cmd.output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{err}");
        assert!(
            err.contains("left out") && err.contains("52-secret.toml"),
            "{err}"
        );
        assert!(err.contains("[desktop.compositor] is off"), "{err}");
    }
}

mod desktop_tools {
    use std::io::{Read, Write};
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

    /// Killed at the end of the test, whatever its result.
    struct Server(Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn health(port: u16) -> Result<String> {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port))?;
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        let ask =
            format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
        stream.write_all(ask.as_bytes())?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer)?;
        Ok(answer)
    }

    /// Each tool is a link to miosd, and /usr/local/bin holds links to those links.
    #[test]
    fn the_desktop_tools_start_through_a_link_to_their_link() -> Result<()> {
        let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let temp = tempfile::tempdir()?;
        let (local, usr) = (temp.path().join("local/bin"), temp.path().join("usr"));
        let libexec = usr.join("libexec/mios");
        for dir in [&local, &usr.join("bin"), &libexec] {
            std::fs::create_dir_all(dir)?;
        }
        symlink(env!("CARGO_BIN_EXE_miosd"), usr.join("bin/miosd"))?;
        let command = |name: &str| -> Result<Command> {
            symlink(
                std::fs::read_link(tree.join("usr/libexec/mios").join(name))?,
                libexec.join(name),
            )?;
            symlink(libexec.join(name), local.join(name))?;
            let mut command = Command::new(local.join(name));
            command.current_dir(temp.path());
            Ok(command)
        };
        for (name, flag, shown) in [
            ("mios-computer-use", "--openai-tools", "screen_observe"),
            ("mios-pc-control", "--help", "usage: mios-pc-control"),
            ("mios-pc-vision", "--help", "usage: mios-pc-vision"),
        ] {
            let done = command(name)?.arg(flag).output()?;
            let said = String::from_utf8(done.stdout)?;
            let error = String::from_utf8_lossy(&done.stderr);
            assert!(
                done.status.success() && said.contains(shown),
                "{name}: {said}{error}"
            );
        }

        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let mut server = command("mios-computer-use-server")?;
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("MIOS_CU_") {
                server.env_remove(name);
            }
        }
        for tier in [
            "HOST_TOML",
            "USER_TOML",
            "VENDOR_TOML_D",
            "HOST_TOML_D",
            "USER_TOML_D",
        ] {
            server.env(format!("MIOS_{tier}"), "/dev/null/none");
        }
        let server = server
            .env("MIOS_VENDOR_TOML", tree.join("usr/share/mios/mios.toml"))
            .env("MIOS_CU_SERVER_PORT", port.to_string())
            .stdout(Stdio::null())
            .spawn()?;
        let mut server = Server(server);
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            match health(port) {
                Ok(answer) => {
                    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
                    assert!(
                        answer.contains(r#""prog":"mios-computer-use-server""#),
                        "{answer}"
                    );
                    return Ok(());
                }
                Err(error) => {
                    let ended = server.0.try_wait()?;
                    assert!(
                        ended.is_none(),
                        "the desktop server did not start: {ended:?}"
                    );
                    assert!(
                        Instant::now() < end,
                        "the desktop server does not answer: {error}"
                    );
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
}

mod fhs_sync {
    use std::{error::Error, fs, process::Command};

    #[test]
    fn check_names_what_is_missing_and_a_sync_restores_it() -> Result<(), Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        let sync = |args: &[&str]| -> Result<_, Box<dyn Error>> {
            let output = Command::new(env!("CARGO_BIN_EXE_miosd"))
                .args(["fhs-sync", "--root"])
                .arg(root.path())
                .args(args)
                .output()?;
            Ok((output.status.code(), output.stdout))
        };
        let check = |code: i32, finding: &[&str]| -> Result<(), Box<dyn Error>> {
            let (ended, out) = sync(&["--check"])?;
            let report: serde_json::Value = serde_json::from_slice(&out)?;
            assert_eq!(report["findings"], serde_json::json!(finding));
            assert_eq!((ended, &report["ok"]), (Some(code), &(code == 0).into()));
            assert_eq!(report["namespaces_isolated"], 14);
            let missing = finding.iter().filter(|f| f.contains("directory: /"));
            assert_eq!(report["fhs_dirs_verified"], 18 - missing.count());
            Ok(())
        };
        let names = "Windows|Program Files|Program Files (x86)|ProgramData|Users|$Recycle.Bin|Recovery|System Volume Information|Riot Games|XboxGames|TEMP|inetpub|Documents and Settings|PerfLogs";
        let dirs = "bin dev etc home lib lib64 media mnt opt proc root run sbin srv sys tmp usr var mnt/c .git .archive";
        for dir in dirs.split(' ') {
            fs::create_dir_all(root.path().join(dir))?;
        }
        fs::write(root.path().join(".archive/HEAD"), "ref: refs/heads/x\n")?;
        let ignore = format!("/*\n/{}\n", names.replace('|', "\n/"));
        fs::write(root.path().join(".gitignore"), ignore)?;
        check(0, &[])?;

        let no_proc = "missing standard Linux FHS root directory: /proc";
        fs::remove_dir(root.path().join("proc"))?;
        check(1, &[no_proc])?;
        fs::remove_dir(root.path().join(".git"))?;
        check(1, &["root .git metadata directory is absent", no_proc])?;
        fs::create_dir(root.path().join(".git"))?;
        assert_eq!(sync(&[])?.0, Some(0));
        check(0, &[])
    }
}
