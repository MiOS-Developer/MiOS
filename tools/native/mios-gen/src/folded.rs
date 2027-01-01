// AI-hint: The programs built into mios-gen; each still answers to its own name through an installed link.
// AI-related: usr/share/mios/mios.toml [build.native.folded], tools/native/mios-resolver/src/folded.rs, src/mios-rs/mios-build/src/lib.rs
use mios_resolver::folded::Program;
use std::process::Termination;

#[path = "../../generate-names-registry/src/main.rs"]
mod generate_names_registry;

#[allow(clippy::unit_arg)] // some of them return nothing
pub const PROGRAMS: &[Program] = &[
    ("generate-names-registry", || {
        generate_names_registry::main().report()
    }),
    ("mios-ai-config", || mios_ai_config::main().report()),
    ("mios-bake-plan", || mios_bake_plan::main().report()),
    ("mios-render-quadlets", || {
        mios_render_quadlets::main().report()
    }),
    ("mios-template-compile", || {
        mios_template_compile::main().report()
    }),
    ("mios-unit-gen", || mios_unit_gen::cli::main().report()),
];

#[cfg(test)]
mod tests {
    #[test]
    fn every_folded_name_is_answered() {
        let ssot: toml::Value = include_str!("../../../../usr/share/mios/mios.toml")
            .parse()
            .unwrap();
        let mut declared: Vec<&str> = ssot["build"]["native"]["folded"]["mios-gen"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(toml::Value::as_str)
            .collect();
        declared.sort_unstable();
        let answered: Vec<&str> = super::PROGRAMS.iter().map(|(name, _)| *name).collect();
        assert_eq!(answered, declared);
    }
}
