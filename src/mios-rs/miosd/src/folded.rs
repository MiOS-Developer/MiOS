// AI-hint: The programs built into miosd; each still answers to its own name through an installed link.
// AI-related: usr/share/mios/mios.toml [build.native.folded], tools/native/mios-resolver/src/folded.rs, src/mios-rs/mios-build/src/lib.rs
use mios_resolver::folded::Program;
use std::process::Termination;

#[cfg(target_os = "linux")]
#[path = "bin/mios-compositor-exec.rs"]
mod compositor_exec;
#[cfg(target_os = "linux")]
#[path = "../../../../tools/native/mios-open-terminal-shell.rs"]
mod open_terminal_shell;
#[cfg(target_os = "linux")]
#[path = "bin/mios-security-enroll.rs"]
mod security_enroll;

#[allow(clippy::unit_arg)] // some of them return nothing
pub const PROGRAMS: &[Program] = &[
    ("mios-browser", || mios_browser::main().report()),
    #[cfg(target_os = "linux")]
    ("mios-compositor-exec", || compositor_exec::main().report()),
    #[cfg(target_os = "linux")]
    ("mios-diagnostics", || {
        mios_diagnostics::cli::main().report()
    }),
    #[cfg(target_os = "linux")]
    ("mios-displays", || mios_displays::main().report()),
    ("mios-edge-status", || mios_edge_status::main().report()),
    #[cfg(target_os = "linux")]
    ("mios-fanctl", || mios_fanctl::main().report()),
    #[cfg(target_os = "linux")]
    ("mios-flatpak", || mios_flatpak::main().report()),
    #[cfg(target_os = "linux")]
    ("mios-flatpaks", || mios_flatpaks::main().report()),
    #[cfg(target_os = "linux")]
    ("mios-mcp-runner", || mios_mcp_runner::main().report()),
    #[cfg(target_os = "linux")]
    ("mios-mok", || mios_probe::mok::main().report()),
    ("mios-mon", || mios_mon::main().report()),
    #[cfg(target_os = "linux")]
    ("mios-open-terminal-shell", || {
        open_terminal_shell::main().report()
    }),
    #[cfg(windows)]
    ("mios-pc-control", || mios_pc_control::main().report()),
    #[cfg(target_os = "linux")]
    ("mios-pip-gravity", || mios_pip_gravity::main().report()),
    ("mios-probe", || mios_probe::probe::main().report()),
    ("mios-resolver", || mios_resolver::cli::main().report()),
    #[cfg(target_os = "linux")]
    ("mios-security-enroll", || security_enroll::main().report()),
    #[cfg(target_os = "linux")]
    ("mios-shot", || mios_shot::main().report()),
    #[cfg(target_os = "linux")]
    ("mios-ssh-ca", || mios_ssh_ca::cli::main().report()),
    ("mios-task", || mios_task::main().report()),
    ("mios-toml-get", || mios_toml_get::main().report()),
    #[cfg(target_os = "linux")]
    ("mios-wallpaperd", || mios_wallpaperd::main().report()),
];

#[cfg(test)]
mod tests {
    #[test]
    fn every_folded_name_is_answered() {
        let ssot: toml::Value = include_str!("../../../../usr/share/mios/mios.toml")
            .parse()
            .unwrap();
        let native = &ssot["build"]["native"];
        let names = |value: &toml::Value| -> Vec<String> {
            let names = value.as_array().unwrap().iter();
            names
                .map(|name| name.as_str().unwrap().to_owned())
                .collect()
        };
        let mut declared = names(&native["folded"]["miosd"]);
        if cfg!(windows) {
            let elsewhere = names(&native["folded_windows"]["mios-launch"]);
            let shared = names(&native["windows_shared"]);
            declared.retain(|name| shared.contains(name) && !elsewhere.contains(name));
            declared.extend(names(&native["folded_windows"]["miosd"]));
        }
        declared.sort_unstable();
        let answered: Vec<&str> = super::PROGRAMS.iter().map(|(name, _)| *name).collect();
        assert_eq!(answered, declared);
    }
}
