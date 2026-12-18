// AI-hint: mios-pc-control entry point: `mios-pc-control <action> [args]`; `dump` replaces mios-uia-dump.ps1.
#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut host = mios_pc_control::win::WinHost::new();
    let o = mios_pc_control::run::run(&mut host, &args);
    print!("{}", o.out);
    eprint!("{}", o.err);
    std::process::exit(o.code);
}

#[cfg(not(windows))]
fn main() {
    eprintln!("mios-pc-control drives the Windows desktop; run it on a Windows node");
    std::process::exit(2);
}
