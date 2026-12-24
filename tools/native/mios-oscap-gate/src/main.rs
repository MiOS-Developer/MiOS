// AI-hint: CLI for mios-oscap-gate: `mios-oscap-gate <results.(arf|xml)> [severity_gate]`; prints the gating-fail count on stdout; exit 0 clean, 1 when count>0, 2 on usage/unreadable/unparseable report (fail-closed).
// AI-related: lib.rs, ../../../usr/libexec/mios/mios-oscap-gate, ../../../automation/86-oscap-compliance.sh
use mios_oscap_gate::{evaluate, normalize_gate};
use std::process::ExitCode;

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: mios-oscap-gate <results.(arf|xml)> [severity_gate]");
        return ExitCode::from(2);
    }
    let path = &args[1];
    let gate = normalize_gate(args.get(2).map(String::as_str));
    let result = std::fs::read(path)
        .map_err(|e| e.to_string())
        .and_then(|b| String::from_utf8(b).map_err(|e| e.to_string()))
        .and_then(|x| evaluate(&x, &gate));
    match result {
        Ok(v) => {
            println!("{}", v.count);
            eprintln!(
                "[mios-oscap-gate] {} failed rule(s) at/above '{gate}' (of {} total fail(s)) in {path}",
                v.count, v.total_fails
            );
            ExitCode::from(u8::from(v.count > 0))
        }
        Err(e) => {
            eprintln!("[mios-oscap-gate] ERROR: cannot parse {path}: {e}");
            ExitCode::from(2)
        }
    }
}
