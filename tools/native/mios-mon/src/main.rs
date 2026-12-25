// AI-hint: mios-mon on its own; it ships inside miosd ([build.native.folded]).
// AI-related: tools/native/mios-mon/src/lib.rs, src/mios-rs/miosd/src/folded.rs
fn main() -> std::process::ExitCode {
    mios_mon::main()
}
