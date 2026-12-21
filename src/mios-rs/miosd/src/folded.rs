// AI-hint: The programs built into miosd; each still answers to its own name through an installed link.
// AI-related: usr/share/mios/mios.toml [build.native.folded], tools/native/mios-resolver/src/folded.rs, src/mios-rs/mios-build/src/lib.rs
use mios_resolver::folded::Program;
use std::process::Termination;

#[path = "bin/mios-compositor-exec.rs"]
mod compositor_exec;
#[path = "../../../../tools/native/mios-open-terminal-shell.rs"]
mod open_terminal_shell;
#[path = "bin/mios-security-enroll.rs"]
mod security_enroll;

pub const PROGRAMS: &[Program] = &[
    ("mios-browser", || mios_browser::main().report()),
    ("mios-compositor-exec", || compositor_exec::main().report()),
    ("mios-diagnostics", || mios_diagnostics::cli::main().report()),
    ("mios-displays", || mios_displays::main().report()),
    ("mios-edge-status", || mios_edge_status::main().report()),
    ("mios-fanctl", || mios_fanctl::main().report()),
    ("mios-flatpak", || mios_flatpak::main().report()),
    ("mios-flatpaks", || mios_flatpaks::main().report()),
    ("mios-mcp-runner", || mios_mcp_runner::main().report()),
    ("mios-mok", || mios_probe::mok::main().report()),
    ("mios-open-terminal-shell", || open_terminal_shell::main().report()),
    ("mios-pip-gravity", || mios_pip_gravity::main().report()),
    ("mios-probe", || mios_probe::probe::main().report()),
    ("mios-resolver", || mios_resolver::cli::main().report()),
    ("mios-security-enroll", || security_enroll::main().report()),
    ("mios-shot", || mios_shot::main().report()),
    ("mios-ssh-ca", || mios_ssh_ca::cli::main().report()),
    ("mios-task", || mios_task::main().report()),
    ("mios-toml-get", || mios_toml_get::main().report()),
];

#[cfg(test)]
mod tests {
    #[test]
    fn every_folded_name_is_answered() {
        let ssot: toml::Value = include_str!("../../../../usr/share/mios/mios.toml").parse().unwrap();
        let mut declared: Vec<&str> = ssot["build"]["native"]["folded"]["miosd"]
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
