// AI-hint: `mios-diagnostics check [mios.toml]` -- validates [security.sigstore] and [pods] and prints a spanned miette diagnostic for the first bad value; exit 1 on error.
// AI-related: tools/native/mios-diagnostics/src/lib.rs, usr/share/mios/mios.toml

use miette::{IntoDiagnostic, MietteHandlerOpts, Result};

pub fn main() -> Result<()> {
    miette::set_hook(Box::new(|_| {
        Box::new(
            MietteHandlerOpts::new()
                .color(false)
                .unicode(false)
                .width(100)
                .build(),
        )
    }))?;
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some("check") {
        miette::bail!("usage: mios-diagnostics check [path/to/mios.toml]");
    }
    let path = args
        .next()
        .unwrap_or_else(|| "usr/share/mios/mios.toml".to_string());
    let src = std::fs::read_to_string(&path).into_diagnostic()?;
    mios_diagnostics::check(&src, &path)?;
    println!("ok: {path}");
    Ok(())
}
