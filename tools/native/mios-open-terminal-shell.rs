// AI-hint: Native executable adapter for Open Terminal's single-executable SHELL contract.
// AI-related: /usr/share/mios/templates/rust, [terminal.tuis], [open_terminal.shell], mios-bashrc
// AI-functions: main
// Scaffolded by miosd scaffold rust; configuration generated from native merged SSOT.

use std::os::unix::process::CommandExt;
use std::process::Command;

include!("mios-open-terminal-shell-config.rs");

fn main() {
    let Some(program) = NATIVE_ARGV.first() else {
        eprintln!("MiOS native shell configuration is empty");
        std::process::exit(78);
    };
    let mut child = Command::new(program);
    child.args(&NATIVE_ARGV[1..]);
    if INTERACTIVE {
        child.arg("-i");
    }
    for (key, value) in NATIVE_ENV {
        child.env(key, value);
    }
    let error = child.exec();
    eprintln!("MiOS native shell could not start ({:?})", error.kind());
    std::process::exit(126);
}
