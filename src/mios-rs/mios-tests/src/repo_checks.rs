// AI-hint: Tests of the drift gate, the ratchets and the lints, as one table of cases from the topic files.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::table;

mod ceilings;
mod check_tools;
mod faults;
mod gate_shell;
mod generators;
mod hardcode;
mod hygiene;
mod lints;
mod native_tools;
mod templates;

#[test]
fn repo_checks() {
    table(
        &[
            ceilings::CASES,
            check_tools::CASES,
            gate_shell::CASES,
            generators::CASES,
            hardcode::CASES,
            hygiene::CASES,
            hygiene::GATES,
            lints::CASES,
            native_tools::CASES,
            templates::CASES,
        ]
        .concat(),
    );
}
