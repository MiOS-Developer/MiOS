// AI-hint: Checks ported from the Python gate scripts: the table mios-gate falls back to when no built-in check has the name.
// AI-related: src/mios-rs/mios-gate/src/main.rs, src/mios-rs/mios-gate/src/port/support.rs
mod artifact_tools;
mod build_catalog;
mod ci_suites;
mod comments;
mod cross_repo;
mod data_safety;
mod disk_recipes;
mod doc_ratchets;
mod docs_checks;
mod dup_report;
mod gate_meta;
mod hygiene_files;
mod hygiene_schema;
mod kargs;
mod legibility;
mod portal_product;
mod powershell_sources;
mod projections;
mod registrations;
mod registry_checks;
mod release_checks;
mod resolver_checks;
mod runtime_exec;
mod runtime_images;
mod runtime_provision;
mod runtime_resolver_twin;
mod runtime_units;
mod ssot_blades;
mod ssot_formats;
mod ssot_keys;
mod ssot_nodes;
mod ssot_ports;
mod ssot_roles;
mod ssot_units;
mod storage_tiers;
pub mod support;
mod surface_scan;
mod tasks;
mod unit_files;
mod value_keys;
mod verb_surface;

use support::{Check, Ctx};

/// A check: `mios-gate NAME [--root DIR] [--format json] [OPERANDS]`.
pub type Named = (&'static str, fn(&Ctx) -> Check);
/// A program with its own flags, output and exit status: `mios-gate NAME ARGS`.
pub type Tool = (&'static str, fn(&[String]) -> i32);

const CHECKS: &[&[Named]] = &[
    artifact_tools::CHECKS,
    build_catalog::CHECKS,
    ci_suites::CHECKS,
    comments::CHECKS,
    cross_repo::CHECKS,
    data_safety::CHECKS,
    disk_recipes::CHECKS,
    doc_ratchets::CHECKS,
    docs_checks::CHECKS,
    dup_report::CHECKS,
    gate_meta::CHECKS,
    hygiene_files::CHECKS,
    hygiene_schema::CHECKS,
    kargs::CHECKS,
    legibility::CHECKS,
    portal_product::CHECKS,
    powershell_sources::CHECKS,
    projections::CHECKS,
    registrations::CHECKS,
    registry_checks::CHECKS,
    release_checks::CHECKS,
    resolver_checks::CHECKS,
    runtime_exec::CHECKS,
    runtime_images::CHECKS,
    runtime_provision::CHECKS,
    runtime_resolver_twin::CHECKS,
    runtime_units::CHECKS,
    ssot_blades::CHECKS,
    ssot_formats::CHECKS,
    ssot_keys::CHECKS,
    ssot_nodes::CHECKS,
    ssot_ports::CHECKS,
    ssot_roles::CHECKS,
    ssot_units::CHECKS,
    storage_tiers::CHECKS,
    surface_scan::CHECKS,
    tasks::CHECKS,
    unit_files::CHECKS,
    value_keys::CHECKS,
    verb_surface::CHECKS,
];
const TOOLS: &[&[Tool]] = &[
    artifact_tools::TOOLS,
    build_catalog::TOOLS,
    ci_suites::TOOLS,
    comments::TOOLS,
    cross_repo::TOOLS,
    data_safety::TOOLS,
    disk_recipes::TOOLS,
    doc_ratchets::TOOLS,
    docs_checks::TOOLS,
    dup_report::TOOLS,
    gate_meta::TOOLS,
    hygiene_files::TOOLS,
    hygiene_schema::TOOLS,
    kargs::TOOLS,
    legibility::TOOLS,
    portal_product::TOOLS,
    powershell_sources::TOOLS,
    projections::TOOLS,
    registrations::TOOLS,
    registry_checks::TOOLS,
    release_checks::TOOLS,
    resolver_checks::TOOLS,
    runtime_exec::TOOLS,
    runtime_images::TOOLS,
    runtime_provision::TOOLS,
    runtime_resolver_twin::TOOLS,
    runtime_units::TOOLS,
    ssot_blades::TOOLS,
    ssot_formats::TOOLS,
    ssot_keys::TOOLS,
    ssot_nodes::TOOLS,
    ssot_ports::TOOLS,
    ssot_roles::TOOLS,
    ssot_units::TOOLS,
    storage_tiers::TOOLS,
    surface_scan::TOOLS,
    tasks::TOOLS,
    unit_files::TOOLS,
    value_keys::TOOLS,
    verb_surface::TOOLS,
];

pub fn check(name: &str) -> Option<Named> {
    CHECKS
        .iter()
        .flat_map(|c| c.iter())
        .copied()
        .find(|c| c.0 == name)
}

pub fn tool(name: &str) -> Option<Tool> {
    TOOLS
        .iter()
        .flat_map(|t| t.iter())
        .copied()
        .find(|t| t.0 == name)
}

/// Every ported check and program name, for the usage text.
pub fn names() -> Vec<&'static str> {
    let checks = CHECKS.iter().flat_map(|c| c.iter()).map(|c| c.0);
    let tools = TOOLS.iter().flat_map(|t| t.iter()).map(|t| t.0);
    let mut names: Vec<_> = checks.chain(tools).collect();
    names.sort_unstable();
    names
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_name_is_unique() {
        let mut names = super::names();
        let total = names.len();
        names.dedup();
        assert_eq!(names.len(), total, "two modules answer to one name");
    }
}
