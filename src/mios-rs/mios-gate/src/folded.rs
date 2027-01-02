// AI-hint: The programs built into mios-gate; each still answers to its own name through an installed link.
// AI-related: usr/share/mios/mios.toml [build.native.folded], tools/native/mios-resolver/src/folded.rs, src/mios-rs/mios-build/src/lib.rs
use mios_resolver::folded::Program;
use std::process::Termination;

#[allow(clippy::unit_arg)] // some of them return nothing
pub const PROGRAMS: &[Program] = &[
    ("mios-aiplane-lint", || mios_aiplane_lint::main().report()),
    ("mios-ascii-sweep", || mios_ascii_sweep::main().report()),
    ("mios-comment-lex", || mios_comment_lex::main().report()),
    ("mios-drift-runner", || mios_drift_runner::main().report()),
    ("mios-hardcode-lint", || mios_hardcode_lint::main().report()),
    ("mios-oscap-gate", || mios_oscap_gate::cli::main().report()),
    ("mios-size-ceiling", || mios_size_ceiling::main().report()),
    ("mios-ssot-lint", || mios_ssot_lint::main().report()),
    ("mios-template-conform", || {
        mios_template_conform::main().report()
    }),
    ("mios-toolchain-pin", || mios_toolchain_pin::main().report()),
    #[cfg(target_os = "linux")]
    ("mios-unit-sandbox-lint", || {
        mios_unit_sandbox_lint::main().report()
    }),
    ("mios-version-check", || mios_version_check::main().report()),
];

#[cfg(test)]
mod tests {
    #[test]
    fn every_folded_name_is_answered() {
        let ssot: toml::Value = include_str!("../../../../usr/share/mios/mios.toml")
            .parse()
            .unwrap();
        let mut declared: Vec<&str> = ssot["build"]["native"]["folded"]["mios-gate"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(toml::Value::as_str)
            .collect();
        if cfg!(windows) {
            declared.retain(|name| *name != "mios-unit-sandbox-lint");
        }
        declared.sort_unstable();
        let answered: Vec<&str> = super::PROGRAMS.iter().map(|(name, _)| *name).collect();
        assert_eq!(answered, declared);
    }
}
