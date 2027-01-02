// AI-hint: Tests of PostgreSQL, Ceph and what MiOS stores in them: one table over the topic files in database_and_storage/.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;

mod login;
mod settings_rows;
mod storage;
mod tools;
mod upkeep;

#[test]
fn database_and_storage() {
    table(
        &[
            login::CASES,
            settings_rows::CASES,
            storage::CASES,
            upkeep::CASES,
            tools::CASES,
        ]
        .concat(),
    );
}
