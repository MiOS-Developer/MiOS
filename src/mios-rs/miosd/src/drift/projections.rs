// AI-hint: Heavy regen-and-diff projection checks for miosd drift runner.
// AI-related: tools/native/mios-gen/src/pod_quadlets.rs, tools/native/mios-gen/src/main.rs, automation/98-drift-checks.sh

use super::regen::{regen_and_diff_phase, regen_and_diff_shell};
use super::{Check, DriftCtx, Verdict};

pub struct PodQuadletsCheck;
impl Check for PodQuadletsCheck {
    fn id(&self) -> &'static str {
        "check_pod_quadlets"
    }
    fn describe(&self) -> &'static str {
        "Assert generated pod quadlets match committed quadlet files"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        // Quadlets are emitted into usr/share/containers/systemd (29 units), the
        // path automation/98-drift-checks.sh has always checked. The old
        // usr/share/mios/quadlets has never existed, so this check hard-failed
        // the in-image `miosd drift-check` on every build.
        let output = crate::native_generator::command(&ctx.root, "pod-quadlets", true)
            .and_then(|mut command| command.output().map_err(|e| e.to_string()));
        match output {
            Ok(out) if out.status.success() => {
                Verdict::Pass("Native Quadlet projection matches SSOT".into())
            }
            Ok(out) => Verdict::Fail(format!(
                "Native Quadlet check failed ({}): {} {}",
                out.status,
                String::from_utf8_lossy(&out.stdout).trim(),
                String::from_utf8_lossy(&out.stderr).trim()
            )),
            Err(error) => Verdict::Fail(error),
        }
    }
}

pub struct EgressFirewallCheck;
impl Check for EgressFirewallCheck {
    fn id(&self) -> &'static str {
        "check_egress_firewall"
    }
    fn describe(&self) -> &'static str {
        "Assert generated egress firewall rules match committed egress.nft"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        match crate::native_generator::command(&ctx.root, "egress-firewall", true)
            .and_then(|mut command| command.output().map_err(|e| e.to_string()))
        {
            Ok(out) if out.status.success() => {
                Verdict::Pass("Native egress firewall matches SSOT".into())
            }
            Ok(out) => Verdict::Fail(format!(
                "Native egress firewall check failed ({}): {} {}",
                out.status,
                String::from_utf8_lossy(&out.stdout).trim(),
                String::from_utf8_lossy(&out.stderr).trim()
            )),
            Err(error) => Verdict::Fail(error),
        }
    }
}

pub struct BladeDropinsCheck;
impl Check for BladeDropinsCheck {
    fn id(&self) -> &'static str {
        "check_blade_dropins"
    }
    fn describe(&self) -> &'static str {
        "Assert generated blade systemd dropins match committed files"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        deployment_check(ctx, mios_unit_gen::DeploymentKind::BladeDropins)
    }
}

pub struct KargsProjectionCheck;
impl Check for KargsProjectionCheck {
    fn id(&self) -> &'static str {
        "check_kargs_projection"
    }
    fn describe(&self) -> &'static str {
        "Assert kernel args projection matches committed kargs"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        regen_and_diff_shell(
            ctx,
            "automation/75-kargs-render.sh",
            "KARGS_DIR",
            "usr/lib/bootc/kargs.d",
        )
    }
}

pub struct ChronyProjectionCheck;
impl Check for ChronyProjectionCheck {
    fn id(&self) -> &'static str {
        "check_chrony_projection"
    }
    fn describe(&self) -> &'static str {
        "Assert chrony config projection matches committed file"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        regen_and_diff_phase(ctx, "42-chrony-render.sh", "CHRONY_CONF", "etc/chrony.conf")
    }
}

pub struct NutProjectionCheck;
impl Check for NutProjectionCheck {
    fn id(&self) -> &'static str {
        "check_nut_projection"
    }
    fn describe(&self) -> &'static str {
        "Assert NUT config projection matches committed file"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        regen_and_diff_phase(ctx, "43-nut-render.sh", "UPS_CONF_DIR", "etc/ups")
    }
}

pub struct IPAEnrollProjectionCheck;
impl Check for IPAEnrollProjectionCheck {
    fn id(&self) -> &'static str {
        "check_ipa_enroll_projection"
    }
    fn describe(&self) -> &'static str {
        "Assert IPA enroll projection matches committed script"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        deployment_check(ctx, mios_unit_gen::DeploymentKind::IpaEnroll)
    }
}

pub struct BootcInstallProjectionCheck;
impl Check for BootcInstallProjectionCheck {
    fn id(&self) -> &'static str {
        "check_bootc_install_projection"
    }
    fn describe(&self) -> &'static str {
        "Assert the bootc install config projection matches mios.toml [bootc_install]"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        deployment_check(ctx, mios_unit_gen::DeploymentKind::BootcInstall)
    }
}

pub struct UKICmdlineProjectionCheck;
impl Check for UKICmdlineProjectionCheck {
    fn id(&self) -> &'static str {
        "check_uki_cmdline_projection"
    }
    fn describe(&self) -> &'static str {
        "Assert UKI kernel cmdline projection matches committed file"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        deployment_check(ctx, mios_unit_gen::DeploymentKind::UkiCmdline)
    }
}

fn deployment_check(ctx: &DriftCtx, kind: mios_unit_gen::DeploymentKind) -> Verdict {
    match mios_unit_gen::project_deployment(&ctx.root, kind, true, None) {
        Ok(count) => Verdict::Pass(format!("{kind:?}: {count} projection(s) match SSOT")),
        Err(error) => Verdict::Fail(error.to_string()),
    }
}

pub struct CockpitProjectionCheck;
impl Check for CockpitProjectionCheck {
    fn id(&self) -> &'static str {
        "check_cockpit_projection"
    }
    fn describe(&self) -> &'static str {
        "Assert Cockpit configuration and HA backend preset match SSOT"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        for kind in [
            mios_unit_gen::DeploymentKind::Cockpit,
            mios_unit_gen::DeploymentKind::HaBackendPreset,
        ] {
            if let Verdict::Fail(error) = deployment_check(ctx, kind) {
                return Verdict::Fail(error);
            }
        }
        Verdict::Pass("Cockpit configuration and HA backend preset match SSOT".into())
    }
}

#[cfg(test)]
mod tests {
    // Test code: unwrap() is the intended failure mode -- a panic here IS the
    // assertion. Scoped to this module so production unwraps stay lint errors.
    #![allow(clippy::unwrap_used)]

    use super::*;
    use std::path::{Path, PathBuf};

    fn put(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn run(check: &dyn Check, root: &Path) -> Verdict {
        check.run(&DriftCtx::new(root.into(), false))
    }

    fn passes(check: &dyn Check, root: &Path) -> bool {
        matches!(run(check, root), Verdict::Pass(_))
    }

    fn fails_with(check: &dyn Check, root: &Path, needle: &str) -> bool {
        matches!(run(check, root), Verdict::Fail(ref text) if text.contains(needle))
    }

    /// The checkout this crate was built from: the deployment projections are
    /// rendered from the real SSOT so the fixture exercises the real schema.
    fn repo() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
    }

    fn copy_tree(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                copy_tree(&entry.path(), &to.join(entry.file_name()));
            } else {
                std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
            }
        }
    }

    /// A temp root holding the real SSOT plus the inputs the deployment
    /// renderers read, with every projection of `kinds` freshly rendered.
    fn deployment_fixture(kinds: &[mios_unit_gen::DeploymentKind]) -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        let repo = repo();
        for file in ["usr/share/mios/mios.toml", mios_unit_gen::HA_BACKEND_PRESET] {
            let to = temp.path().join(file);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(repo.join(file), to).unwrap();
        }
        copy_tree(
            &repo.join("usr/lib/bootc/kargs.d"),
            &temp.path().join("usr/lib/bootc/kargs.d"),
        );
        for kind in kinds {
            let count = mios_unit_gen::project_deployment(temp.path(), *kind, false, None).unwrap();
            assert!(count > 0, "{kind:?} rendered no projection to compare");
        }
        temp
    }

    /// Plant drift in one rendered projection: an operator hand-edit. A file
    /// the generator owns only a marked block of is edited inside that block,
    /// since text outside it is the operator's and is not drift.
    fn plant(root: &Path, rel: &str) {
        const BLOCK: &str = "# MIOS-GEN: HA-BACKEND-PRESET BEGIN\n";
        let path = root.join(rel);
        let body = std::fs::read_to_string(&path).unwrap();
        let body = match body.find(BLOCK) {
            Some(at) => {
                let at = at + BLOCK.len();
                format!(
                    "{}enable planted-hand-edit.service\n{}",
                    &body[..at],
                    &body[at..]
                )
            }
            None => format!("{body}\n# planted hand edit\n"),
        };
        std::fs::write(path, body).unwrap();
    }

    fn deployment_both_ways(
        check: &dyn Check,
        kinds: &[mios_unit_gen::DeploymentKind],
        planted: &[&str],
    ) {
        for rel in planted {
            let temp = deployment_fixture(kinds);
            assert!(
                passes(check, temp.path()),
                "{}: fresh projection must pass: {:?}",
                check.id(),
                run(check, temp.path())
            );
            plant(temp.path(), rel);
            assert!(
                fails_with(check, temp.path(), rel),
                "{}: planted drift in {rel} must fail: {:?}",
                check.id(),
                run(check, temp.path())
            );
        }
        // No SSOT at all is could-not-run, never a pass.
        let empty = tempfile::tempdir().unwrap();
        assert!(
            !passes(check, empty.path()),
            "{}: empty root passed",
            check.id()
        );
    }

    #[test]
    fn blade_dropins_pass_fresh_and_fail_planted_drift() {
        use mios_unit_gen::DeploymentKind::BladeDropins;
        // Plant drift in the first dropin the real SSOT renders.
        let ssot = std::fs::read_to_string(repo().join("usr/share/mios/mios.toml")).unwrap();
        let rendered = mios_unit_gen::render_blade_dropins(&ssot).unwrap();
        let dropin = rendered
            .keys()
            .next()
            .expect("SSOT renders at least one blade dropin");
        deployment_both_ways(&BladeDropinsCheck, &[BladeDropins], &[dropin.as_str()]);
    }

    #[test]
    fn ipa_enroll_passes_fresh_and_fails_planted_drift() {
        deployment_both_ways(
            &IPAEnrollProjectionCheck,
            &[mios_unit_gen::DeploymentKind::IpaEnroll],
            &[mios_unit_gen::IPA_ENROLL_ENV],
        );
    }

    #[test]
    fn bootc_install_passes_fresh_and_fails_planted_drift_in_either_file() {
        deployment_both_ways(
            &BootcInstallProjectionCheck,
            &[mios_unit_gen::DeploymentKind::BootcInstall],
            &[
                mios_unit_gen::BOOTC_INSTALL_CONF,
                mios_unit_gen::REPART_ROOT_CONF,
            ],
        );
    }

    #[test]
    fn uki_cmdline_passes_fresh_and_fails_planted_drift() {
        deployment_both_ways(
            &UKICmdlineProjectionCheck,
            &[mios_unit_gen::DeploymentKind::UkiCmdline],
            &[mios_unit_gen::UKI_CMDLINE],
        );
    }

    #[test]
    fn cockpit_passes_fresh_and_fails_drift_in_either_projection() {
        deployment_both_ways(
            &CockpitProjectionCheck,
            &[
                mios_unit_gen::DeploymentKind::Cockpit,
                mios_unit_gen::DeploymentKind::HaBackendPreset,
            ],
            &[
                mios_unit_gen::COCKPIT_CONF,
                mios_unit_gen::HA_BACKEND_PRESET,
            ],
        );
    }

    /// A stand-in for the native `mios-gen` at the checkout path the resolver
    /// prefers for a non-system root. It refuses any call that is not
    /// `<verb> --root <root> --check`, records that it ran, and reports drift
    /// when `committed` differs from `rendered` -- the generator's contract.
    #[cfg(unix)]
    fn fake_mios_gen(root: &Path, verb: &str) {
        use std::os::unix::fs::PermissionsExt;
        let rel = "tools/native/target/release/mios-gen";
        put(
            root,
            rel,
            &format!(
                "#!/bin/sh\n\
                 if [ \"$#\" -ne 4 ] || [ \"$1\" != '{verb}' ] || [ \"$2\" != --root ] || [ \"$4\" != --check ]; then\n\
                   echo \"unexpected arguments: $*\" >&2; exit 64\n\
                 fi\n\
                 : > \"$3/.fake-mios-gen-ran\"\n\
                 cmp -s \"$3/rendered\" \"$3/committed\" || {{ echo \"$3/committed drifted\"; exit 1; }}\n"
            ),
        );
        std::fs::set_permissions(root.join(rel), std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    fn native_generator_both_ways(check: &dyn Check, verb: &str) {
        // Without any generator the check cannot run: fail, never pass. (Only
        // meaningful when no host install shadows the fixture root.)
        let bare = tempfile::tempdir().unwrap();
        if !Path::new("/usr/bin/mios-gen").exists()
            && std::env::var_os("MIOS_GEN_BIN").is_none()
            && std::env::var_os("MIOS_NATIVE_BIN_DIR").is_none()
        {
            assert!(
                !passes(check, bare.path()),
                "{}: no generator passed",
                check.id()
            );
        }

        let temp = tempfile::tempdir().unwrap();
        fake_mios_gen(temp.path(), verb);
        put(temp.path(), "rendered", "unit = 1\n");
        put(temp.path(), "committed", "unit = 1\n");
        let verdict = run(check, temp.path());
        assert!(
            temp.path().join(".fake-mios-gen-ran").exists(),
            "{}: the fixture generator was shadowed (MIOS_GEN_BIN / MIOS_NATIVE_BIN_DIR set?): {verdict:?}",
            check.id()
        );
        assert!(
            matches!(verdict, Verdict::Pass(_)),
            "{}: {verdict:?}",
            check.id()
        );
        put(temp.path(), "committed", "unit = 2\n");
        assert!(
            fails_with(check, temp.path(), "committed drifted"),
            "{}: planted drift must fail: {:?}",
            check.id(),
            run(check, temp.path())
        );
    }

    #[cfg(unix)]
    #[test]
    fn pod_quadlets_maps_generator_check_exit_both_ways() {
        native_generator_both_ways(&PodQuadletsCheck, "pod-quadlets");
    }

    #[cfg(unix)]
    #[test]
    fn egress_firewall_maps_generator_check_exit_both_ways() {
        native_generator_both_ways(&EgressFirewallCheck, "egress-firewall");
    }

    /// `regen_and_diff_shell` runs the committed renderer under bash with its
    /// output pointed at a scratch copy of the committed artifact. The fixture
    /// renderer emits the kargs SSOT would produce; drift is a hand edit.
    #[test]
    fn kargs_projection_passes_fresh_and_fails_planted_drift() {
        let temp = tempfile::tempdir().unwrap();
        put(
            temp.path(),
            "automation/75-kargs-render.sh",
            "#!/bin/bash\nset -eu\n[ -f \"$MIOS_TOML\" ]\nprintf 'kargs = [\"quiet\"]\\n' > \"$KARGS_DIR/00-mios.toml\"\n",
        );
        put(temp.path(), "usr/share/mios/mios.toml", "[kargs]\n");
        // No committed artifact: could-not-run.
        assert!(fails_with(
            &KargsProjectionCheck,
            temp.path(),
            "Target artifact missing"
        ));
        put(
            temp.path(),
            "usr/lib/bootc/kargs.d/00-mios.toml",
            "kargs = [\"quiet\"]\n",
        );
        let verdict = run(&KargsProjectionCheck, temp.path());
        assert!(matches!(verdict, Verdict::Pass(_)), "{verdict:?}");
        put(
            temp.path(),
            "usr/lib/bootc/kargs.d/00-mios.toml",
            "kargs = [\"quiet\", \"planted=1\"]\n",
        );
        assert!(
            fails_with(&KargsProjectionCheck, temp.path(), "00-mios.toml"),
            "{:?}",
            run(&KargsProjectionCheck, temp.path())
        );
    }

    /// The chrony and NUT renderers are registered build phases dispatched
    /// through the running miosd (`current_exe() build-phase`). Under the test
    /// harness current_exe is the test binary, so a clean-render positive
    /// cannot be fixtured here; the could-not-run negatives can.
    #[test]
    fn chrony_and_nut_fail_when_nothing_committed_can_be_compared() {
        for (check, target) in [
            (&ChronyProjectionCheck as &dyn Check, "etc/chrony.conf"),
            (&NutProjectionCheck, "etc/ups/ups.conf"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            put(temp.path(), "usr/share/mios/mios.toml", "");
            assert!(
                fails_with(check, temp.path(), "Target artifact missing"),
                "{}: {:?}",
                check.id(),
                run(check, temp.path())
            );
            put(temp.path(), target, "  \n");
            assert!(
                fails_with(check, temp.path(), "no non-empty committed projection"),
                "{}: {:?}",
                check.id(),
                run(check, temp.path())
            );
        }
    }
}
