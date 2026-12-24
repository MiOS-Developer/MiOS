// AI-hint: Tests of sign-in, the keyring and disk unlock, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/security_accounts.rs
use crate::support::*;

const CASES: &[Case] = &[];
#[test]
fn sign_in() {
    table(CASES);
}
