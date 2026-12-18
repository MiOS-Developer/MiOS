// AI-hint: Dispatch for `miosd phase-rt`: log / mask / root-merge verbs the bash shims (common.sh, masking.sh, root-merge.sh) call.
// AI-related: automation/lib/common.sh, automation/lib/masking.sh, automation/lib/root-merge.sh
use crate::{masking::Masker, phase_log, root_merge};
use std::io::{Read, Write};

/// Returns the process exit code. Verbs: `log|ok|step|skip|warn|err|die|diag <msg...>`,
/// `mask <secret>...` (filters stdin to stdout), `root-merge <root> <repo> <branch>`.
pub fn run(args: &[String]) -> i32 {
    let Some((verb, rest)) = args.split_first() else {
        eprintln!("phase-rt: verb required (log|ok|step|skip|warn|err|die|diag|mask|root-merge)");
        return 2;
    };
    let msg = rest.join(" ");
    let ts = phase_log::timestamp();
    match verb.as_str() {
        "log" => phase_log::emit_out(&phase_log::mios_log(&ts, &msg)),
        "ok" => phase_log::emit_out(&phase_log::mios_ok(&ts, &msg)),
        "step" => phase_log::emit_out(&phase_log::mios_step(&ts, &msg)),
        "skip" => phase_log::emit_out(&phase_log::mios_skip(&ts, &msg)),
        "warn" => phase_log::emit_err(&phase_log::mios_warn(&ts, &msg)),
        "err" => phase_log::emit_err(&phase_log::mios_err(&ts, &msg)),
        "diag" => phase_log::emit_out(&phase_log::line(phase_log::Level::Diag, &ts, &msg)),
        "die" => {
            phase_log::emit_err(&phase_log::line(phase_log::Level::Die, &ts, &msg));
            return 1;
        }
        "mask" => {
            let mut m = Masker::new();
            for s in rest {
                m.add(s);
            }
            let mut buf = Vec::new();
            if std::io::stdin().read_to_end(&mut buf).is_err() {
                return 1;
            }
            let _ = std::io::stdout().write_all(&m.filter(&buf));
        }
        "root-merge" => {
            if rest.len() != 3 {
                eprintln!("phase-rt root-merge: <root> <repo> <branch>");
                return 2;
            }
            if let Err(e) = root_merge::root_merge(&rest[0], &rest[1], &rest[2]) {
                eprintln!("{e}");
                return 1;
            }
        }
        other => {
            eprintln!("phase-rt: unknown verb: {other}");
            return 2;
        }
    }
    0
}
