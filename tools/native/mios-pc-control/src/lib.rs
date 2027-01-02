// AI-hint: mios-pc-control library: pure subcommand logic over a Host trait; the Windows host lives in win.rs.
pub mod dump;
pub mod host;
pub mod json;
pub mod png;
pub mod run;
pub mod sendkeys;
pub mod verify;
#[cfg(windows)]
pub mod win;

/// `mios-pc-control <action> [args]`; `dump` replaces mios-uia-dump.ps1.
#[cfg(windows)]
pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut host = win::WinHost::new();
    let o = run::run(&mut host, &args);
    print!("{}", o.out);
    eprint!("{}", o.err);
    std::process::exit(o.code);
}

#[cfg(not(windows))]
pub fn main() {
    eprintln!("mios-pc-control drives the Windows desktop; run it on a Windows node");
    std::process::exit(2);
}
