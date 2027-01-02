// AI-hint: Runs one ported tool without building miosd: `tool run NAME [ARGS]`.
// AI-related: src/mios-rs/mios-runtime/src/lib.rs
fn main() {
    let args: Vec<String> = mios_runtime::arguments();
    std::process::exit(mios_runtime::dispatch(&args).unwrap_or(2));
}
