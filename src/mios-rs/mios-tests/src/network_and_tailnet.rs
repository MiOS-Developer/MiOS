// AI-hint: Tests of the firewall, DNS and the tailnet: one table over the topic files in network_and_tailnet/.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;

mod firewall;
mod mesh;
mod tailnet;
mod tools;

#[test]
fn network_and_tailnet() {
    table(&[firewall::CASES, mesh::CASES, tailnet::CASES, tools::CASES].concat());
}
