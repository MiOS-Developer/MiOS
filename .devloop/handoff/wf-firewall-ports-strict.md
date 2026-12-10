# wf-firewall-ports-strict (FIREWALL-01) -- lane receipt

- Branch/worktree: claude/wf-firewall-ports-strict @ /home/user/wt/firewall-ports-strict (base origin/main 8bdb5a6). Uncommitted; coordinator adopts.
- Owned path: src/mios-rs/miosd/src/main.rs (firewall region only; no fmt drift elsewhere).
- Change: firewall_ports_plan -> Result<_, String>; Err names the key for a malformed key, a missing MIOS_PORTS_<KEY>, a non-numeric port, or an absent MIOS_FIREWALL_OPEN_PORTS (absent UDP list stays optional). run_firewall_ports -> run_firewall_ports_with(bin, env): every non-zero exit is Err; rerun handled by `--get-services` first and skipping `--new-service=mios-services` only when it is listed.
- SSOT: all 26 [firewall].open_ports/open_udp_ports keys resolve to numeric [ports] entries (none unresolved).
- Positive: cargo test -p miosd firewall_ports -> 11 passed; SSOT script prints [].
- Negative: plants (`continue`, absent->empty, `let _ =`) -> 4 failed (malformed, unresolvable, absent, failing shim); rerun skip removed -> rerun test failed. Restored, byte-identical to fix.
- Pre-existing on main, unrelated: drift::security::tests::real_compilers_detect_source_mutations... fails (lib, does not include main.rs); cargo fmt --check drift at main.rs:3094/3189 and sessions.rs:5414.
- Unverified: real firewall-offline-cmd (absent here) -- rerun behaviour of --add-port / --add-rich-rule on an existing entry (ALREADY_ENABLED exit code) not measured.
