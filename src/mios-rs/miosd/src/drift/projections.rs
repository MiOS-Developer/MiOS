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
    // Not every projector reads the SSOT it is named after, so its absence is
    // reported here rather than left to each of them.
    if let Err(error) = super::audit::read(&ctx.root, "usr/share/mios/mios.toml") {
        return Verdict::Fail(error);
    }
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

#[cfg(all(test, unix))]
mod tests {
    // Test code: unwrap() is the intended failure mode -- a panic here IS the
    // assertion. Scoped to this module so production unwraps stay lint errors.
    #![allow(clippy::unwrap_used)]

    use super::super::regen::{
        copy_dir,
        testkit::{put, text, tree, Edit, Misses, Row},
    };
    use super::*;
    use mios_unit_gen::DeploymentKind::{self, *};
    use std::path::Path;

    const SSOT: &str = "usr/share/mios/mios.toml";

    enum Plant<'a> {
        /// A hand edit at the end of a file.
        Append(&'a str, &'a str),
        /// Replace the first occurrence of a text the file must hold.
        Swap(&'a str, &'a str, &'a str),
        Write(&'a str, &'a str),
        Remove(&'a str),
    }
    use Plant::*;

    impl Plant<'_> {
        fn apply(&self, root: &Path) {
            let read = |rel: &str| std::fs::read_to_string(root.join(rel)).unwrap();
            match *self {
                Append(rel, tail) => put(root, (rel, Some(&(read(rel) + tail)))),
                Swap(rel, from, to) => {
                    let body = read(rel);
                    assert!(body.contains(from), "{rel} holds no {from:?} to replace");
                    put(root, (rel, Some(&body.replacen(from, to, 1))));
                }
                Write(rel, body) => put(root, (rel, Some(body))),
                Remove(rel) => put(root, (rel, None)),
            }
        }
    }

    /// The deployment projections are rendered from the SSOT of the checkout
    /// this crate was built from, so every row exercises the real schema.
    #[test]
    fn deployment_projections_pass_fresh_and_fail_every_plant() {
        const HAND: &str = "\n# planted hand edit\n";
        const PRESET_BLOCK: &str = "# MIOS-GEN: HA-BACKEND-PRESET BEGIN\n";
        const NO_SSOT: &str = "[FAIL] usr/share/mios/mios.toml: OS ERROR";
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let read = |rel: &str| std::fs::read_to_string(repo.join(rel)).unwrap();
        let stale = |rels: &[&str]| {
            let lines: Vec<_> = rels
                .iter()
                .map(|rel| format!("{rel}: drifted from SSOT"))
                .collect();
            format!(
                "[FAIL] Golden master verification error: {}",
                lines.join("\n")
            )
        };
        let gone = |rel: &str| {
            format!(
                "[FAIL] Golden master verification error: {rel}: cannot read projection: OS ERROR"
            )
        };
        let dropins = mios_unit_gen::render_blade_dropins(&read(SSOT)).unwrap();
        let rendered = |part: &str| {
            let found = dropins.keys().find(|rel| rel.contains(part));
            found
                .unwrap_or_else(|| panic!("no rendered {part}"))
                .as_str()
        };
        let dropin = rendered("/dropins/blade-");
        let role = rendered(".service.d/");
        let selectors = rendered("k3s-node-selectors.yaml");
        let rules = rendered("pcs-location-rules.pcs");
        let probe = "usr/share/mios/dropins/blade-negprobe-cap.conf";

        let planted = format!("{PRESET_BLOCK}enable planted-hand-edit.service\n");
        type Table<'a> = (
            &'a dyn Check,
            &'a [DeploymentKind],
            Vec<(&'a str, Plant<'a>, String)>,
        );
        let tables: Vec<Table> = vec![
            (&BladeDropinsCheck, &[BladeDropins], vec![
                ("hand edit", Append(dropin, HAND), stale(&[dropin])),
                ("hand edit of a unit's drop-in", Append(role, HAND), stale(&[role])),
                ("capability never projected",
                 Swap(SSOT, "\n[blade.requires]\n", "\n[blade.requires]\nmios-negprobe = [\"negprobe-cap\"]\n"),
                 format!("{}\n{selectors}: drifted from SSOT\n{rules}: drifted from SSOT", gone(probe))),
                ("capability that would escape the directory",
                 Swap(SSOT, "\n[blade.requires]\n", "\n[blade.requires]\nmios-negprobe = [\"../negprobe\"]\n"),
                 "[FAIL] Golden master verification error: blade.requires.mios-negprobe: unsafe capability \"../negprobe\"".into()),
                ("SSOT missing", Remove(SSOT), NO_SSOT.into()),
            ]),
            (&IPAEnrollProjectionCheck, &[IpaEnroll], vec![
                ("hand edit", Append(mios_unit_gen::IPA_ENROLL_ENV, "MIOS_IPA_REALM=\"MUTATED.REALM\"\n"), stale(&[mios_unit_gen::IPA_ENROLL_ENV])),
                ("value changed in place", Swap(mios_unit_gen::IPA_ENROLL_ENV, "\"admin\"", "\"root\""), stale(&[mios_unit_gen::IPA_ENROLL_ENV])),
                ("SSOT moved on", Swap(SSOT, "realm = \"MIOS.INTERNAL\"", "realm = \"LAB.EXAMPLE\""), stale(&[mios_unit_gen::IPA_ENROLL_ENV])),
                ("projection missing", Remove(mios_unit_gen::IPA_ENROLL_ENV), gone(mios_unit_gen::IPA_ENROLL_ENV)),
                ("SSOT missing", Remove(SSOT), NO_SSOT.into()),
            ]),
            (&BootcInstallProjectionCheck, &[BootcInstall], vec![
                ("root filesystem changed", Swap(mios_unit_gen::BOOTC_INSTALL_CONF, "root-fs-type = \"", "root-fs-type = \"mutated-"), stale(&[mios_unit_gen::BOOTC_INSTALL_CONF])),
                ("hand edit of the install config", Append(mios_unit_gen::BOOTC_INSTALL_CONF, HAND), stale(&[mios_unit_gen::BOOTC_INSTALL_CONF])),
                ("hand edit of the root partition", Append(mios_unit_gen::REPART_ROOT_CONF, HAND), stale(&[mios_unit_gen::REPART_ROOT_CONF])),
                ("hand edit of the disk layout", Append(mios_unit_gen::BIB_DISK_YAML, HAND), stale(&[mios_unit_gen::BIB_DISK_YAML])),
                ("SSOT missing", Remove(SSOT), NO_SSOT.into()),
            ]),
            (&UKICmdlineProjectionCheck, &[UkiCmdline], vec![
                ("hand edit", Append(mios_unit_gen::UKI_CMDLINE, "mutated_bogus_karg=1\n"), stale(&[mios_unit_gen::UKI_CMDLINE])),
                ("corrupt kargs drop-in", Write("usr/lib/bootc/kargs.d/99-test-corrupt.toml", "kargs = [ unclosed\n"), "[FAIL] Golden master verification error: ROOT/usr/lib/bootc/kargs.d/99-test-corrupt.toml: TOML parse error at line 1, column 11\n  |\n1 | kargs = [ unclosed\n  |           ^\ninvalid array\nexpected `]`\n".into()),
                ("SSOT missing", Remove(SSOT), NO_SSOT.into()),
            ]),
            (&CockpitProjectionCheck, &[Cockpit, HaBackendPreset], vec![
                ("hand edit", Append(mios_unit_gen::COCKPIT_CONF, "AllowUnencrypted = false\n"), stale(&[mios_unit_gen::COCKPIT_CONF])),
                ("SSOT moved on", Swap(SSOT, "\nlogin_to = false\n", "\nlogin_to = true\n"), stale(&[mios_unit_gen::COCKPIT_CONF])),
                ("hand edit inside the preset's generated block",
                 Swap(mios_unit_gen::HA_BACKEND_PRESET, PRESET_BLOCK, &planted),
                 stale(&[mios_unit_gen::HA_BACKEND_PRESET])),
                ("operator text outside the generated block", Append(mios_unit_gen::HA_BACKEND_PRESET, HAND),
                 "[PASS] Cockpit configuration and HA backend preset match SSOT".into()),
                ("SSOT missing", Remove(SSOT), NO_SSOT.into()),
            ]),
        ];

        let mut inputs = vec![SSOT.to_owned(), mios_unit_gen::HA_BACKEND_PRESET.to_owned()];
        for entry in std::fs::read_dir(repo.join("usr/lib/bootc/kargs.d")).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            inputs.push(format!("usr/lib/bootc/kargs.d/{name}"));
        }
        let mut misses = Misses::default();
        for (check, kinds, rows) in tables {
            // Render once per check; every row starts from a copy of the result.
            let bodies: Vec<_> = inputs.iter().map(|rel| (rel, read(rel))).collect();
            let base: Vec<Edit> = bodies
                .iter()
                .map(|(rel, body)| (rel.as_str(), Some(body.as_str())))
                .collect();
            let (rendered, ctx) = tree(&base);
            let mut fresh = String::new();
            for kind in kinds {
                let count =
                    mios_unit_gen::project_deployment(&ctx.root, *kind, false, None).unwrap();
                assert!(count > 0, "{kind:?} rendered no projection to compare");
                fresh = format!("[PASS] {kind:?}: {count} projection(s) match SSOT");
            }
            if kinds.len() > 1 {
                fresh = "[PASS] Cockpit configuration and HA backend preset match SSOT".into();
            }
            let got = text(&check.run(&ctx), rendered.path());
            misses.check(&format!("{} / fresh render", check.id()), &got, &fresh);
            for (name, plant, want) in rows {
                let (temp, ctx) = tree(&[]);
                copy_dir(rendered.path(), temp.path()).unwrap();
                plant.apply(temp.path());
                let got = text(&check.run(&ctx), temp.path());
                misses.check(&format!("{} / {name}", check.id()), &got, &want);
            }
        }
        misses.finish();
    }

    /// Stand-ins for the native generator and the phase dispatcher refuse any
    /// call but the check's own, so a passing row also proves the argv. They
    /// own the exit status; the real programs' tests own the comparison.
    #[test]
    fn rendered_projections_pass_fresh_and_fail_planted_drift() {
        const GEN: &str = "tools/native/target/release/mios-gen";
        let mut misses = Misses::default();
        // A host install or an override would answer for the missing generator.
        let shadowed = Path::new("/usr/bin/mios-gen").exists()
            || Path::new("/usr/libexec/mios/mios-gen").exists()
            || std::env::var_os("MIOS_GEN_BIN").is_some()
            || std::env::var_os("MIOS_NATIVE_BIN_DIR").is_some();
        for (check, verb, pass, fail) in [
            (
                &PodQuadletsCheck as &dyn Check,
                "pod-quadlets",
                "Native Quadlet projection matches SSOT",
                "Native Quadlet check failed",
            ),
            (
                &EgressFirewallCheck,
                "egress-firewall",
                "Native egress firewall matches SSOT",
                "Native egress firewall check failed",
            ),
        ] {
            let stub = format!(
                "#!/bin/sh\n\
                 if [ \"$#\" -ne 4 ] || [ \"$1\" != '{verb}' ] || [ \"$2\" != --root ] || [ \"$4\" != --check ]; then\n\
                   echo \"unexpected arguments: $*\" >&2; exit 64\n\
                 fi\n\
                 cmp -s \"$3/rendered\" \"$3/committed\" || {{ echo \"$3/committed drifted\"; exit 1; }}\n"
            );
            let missing = format!("[FAIL] {verb}: native mios-gen is required; build/install the SSOT release catalog");
            let pass = format!("[PASS] {pass}");
            let fail = format!("[FAIL] {fail} (exit status: 1): ROOT/committed drifted ");
            let rows: [Row; 3] = [
                ("generator agrees", &[], &pass),
                (
                    "generator reports drift",
                    &[("committed", Some("unit = 2\n"))],
                    &fail,
                ),
                ("generator missing", &[(GEN, None)], &missing),
            ];
            misses.run(
                check,
                &[
                    (GEN, Some(&stub)),
                    ("rendered", Some("unit = 1\n")),
                    ("committed", Some("unit = 1\n")),
                ],
                if shadowed { &rows[..2] } else { &rows },
            );
        }

        const KARGS: &str = "usr/lib/bootc/kargs.d/00-mios.toml";
        misses.run(
            &KargsProjectionCheck,
            &[
                ("automation/75-kargs-render.sh", Some("#!/bin/bash\nset -eu\n[ -f \"$MIOS_TOML\" ]\ncp \"$MIOS_ROOT\"/rendered/* \"$KARGS_DIR/\"\n")),
                (SSOT, Some("[kargs]\n")),
                ("rendered/00-mios.toml", Some("kargs = [\"quiet\"]\n")),
                (KARGS, Some("kargs = [\"quiet\"]\n")),
            ],
            &[
                ("fresh", &[], "[PASS] usr/lib/bootc/kargs.d matches the SSOT projection"),
                ("nothing committed", &[("usr", None), (SSOT, Some("[kargs]\n"))], "[FAIL] Target artifact missing: usr/lib/bootc/kargs.d"),
                ("hand edit", &[(KARGS, Some("kargs = [\"quiet\", \"planted=1\"]\n"))],
                 "[FAIL] usr/lib/bootc/kargs.d drifted from mios.toml -- re-run automation/75-kargs-render.sh: 00-mios.toml"),
                ("projection never committed", &[("rendered/99-mios-kargs.toml", Some("kargs = [\"hugepages=16\"]\n"))],
                 "[FAIL] usr/lib/bootc/kargs.d drifted from mios.toml -- re-run automation/75-kargs-render.sh: 99-mios-kargs.toml: the renderer produces it, but it is not committed"),
            ],
        );

        for (check, phase, out, target, file) in [
            (
                &ChronyProjectionCheck as &dyn Check,
                "42-chrony-render.sh",
                "$CHRONY_CONF",
                "etc/chrony.conf",
                "etc/chrony.conf",
            ),
            (
                &NutProjectionCheck,
                "43-nut-render.sh",
                "$UPS_CONF_DIR/ups.conf",
                "etc/ups",
                "etc/ups/ups.conf",
            ),
        ] {
            let stub = format!("#!/bin/sh\n[ \"$*\" = \"build-phase --root $MIOS_ROOT --phase {phase}\" ] || exit 64\ncp \"$MIOS_ROOT/rendered\" \"{out}\"\n");
            let leaf = file.rsplit('/').next().unwrap();
            misses.run(
                check,
                &[("stubs/miosd", Some(&stub)), (SSOT, Some("")), ("rendered", Some("server = a\n")), (file, Some("server = a\n"))],
                &[
                    ("fresh", &[], &format!("[PASS] {target} matches the SSOT projection")),
                    ("hand edit", &[(file, Some("server = a\nserver = b\n"))],
                     &format!("[FAIL] {target} drifted from mios.toml -- re-run {phase}: {leaf}")),
                    ("nothing committed", &[("etc", None)], &format!("[FAIL] Target artifact missing: {target}")),
                    ("blank projection", &[(file, Some("  \n"))],
                     &format!("[FAIL] {target}: no non-empty committed projection file to compare, so drift is unverifiable")),
                ],
            );
        }
        misses.finish();
    }
}
