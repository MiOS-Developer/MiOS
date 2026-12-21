// AI-hint: CLI entry point for mios-resolver -- selects an --emit target (shell, powershell, json, install-env) over the merged SSOT.
// AI-related: usr/lib/mios/userenv.sh, automation/lib/globals.ps1, /etc/mios/install.env
use clap::{Parser, Subcommand};
use miette::Result;
use mios_resolver::atomic_write::{self, History};
use mios_resolver::emit_install_env::emit_install_env;
use mios_resolver::emit_json::emit_json;
use mios_resolver::emit_ps::emit_powershell;
use mios_resolver::emit_shell::emit_shell;
use mios_resolver::load_model;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "mios-resolver")]
#[command(about = "Native compiled SSOT resolver for MiOS")]
struct Args {
    #[arg(long, help = "Validate that mios.toml layers parse cleanly")]
    check_parse: bool,

    #[arg(
        long,
        help = "Emit format (e.g. 'shell', 'powershell', 'ps', 'json', 'install-env')"
    )]
    emit: Option<String>,

    #[arg(long, global = true, help = "Repository or root directory path")]
    root: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,

    #[arg(long, help = "Include DB authoritative overlay if enabled")]
    db_overlay: bool,

    // Capability negotiation for a newly installed Python reader while an
    // older resolver may still be on disk. Every resolution path in this
    // binary already normalizes raw layers; older binaries reject this flag.
    #[arg(long = "require-mons-layer-normalization", hide = true)]
    _require_mons_layer_normalization: bool,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Restore a kept version of a tier file ([resolver].config_history_dir)
    Rollback {
        #[arg(
            long,
            default_value = "user",
            help = "Tier to restore: 'user' or 'host'"
        )]
        tier: String,

        #[arg(long, help = "Tier file to restore instead of --tier")]
        file: Option<PathBuf>,

        #[arg(long, help = "Version id to restore (default: the newest kept)")]
        to: Option<String>,

        #[arg(
            long,
            help = "List the kept versions, oldest first, and restore nothing"
        )]
        list: bool,
    },
}

fn rollback(
    root: Option<&std::path::Path>,
    tier: &str,
    file: Option<PathBuf>,
    to: Option<&str>,
    list: bool,
) -> Result<()> {
    let path = match (file, tier) {
        (Some(file), _) => file,
        (None, "user") => mios_resolver::user_toml_path(root),
        (None, "host") => mios_resolver::layers::resolve_tier_dirs(root).2,
        (None, other) => {
            return Err(miette::miette!(
                "unknown tier '{other}': use 'user' or 'host'"
            ))
        }
    };
    // A tier that no longer parses is the case a rollback exists for: the store then comes from the defaults.
    let merged = mios_resolver::resolve_merged(root, false).ok();
    let history = History::from_merged(merged.as_ref(), root);
    if list {
        for version in atomic_write::versions(&path, &history) {
            println!("{}\t{}", version.id, version.path.display());
        }
        return Ok(());
    }
    let _lock = atomic_write::lock_tier(&path).map_err(|e| miette::miette!("{e}"))?;
    let restored =
        atomic_write::rollback(&path, &history, to).map_err(|e| miette::miette!("{e}"))?;
    println!(
        "[mios-resolver] restored {} to version {restored}",
        path.display()
    );
    Ok(())
}

pub fn main() -> Result<()> {
    let args = Args::parse();
    let root = args.root.as_deref();

    if let Some(Command::Rollback {
        tier,
        file,
        to,
        list,
    }) = args.command
    {
        return rollback(root, &tier, file, to.as_deref(), list);
    }

    if args.check_parse {
        match load_model(root) {
            Ok(model) => {
                println!(
                    "[mios-resolver] Successfully parsed mios.toml layers. Identity role: {:?}",
                    model.identity.as_ref().and_then(|i| i.role.as_ref())
                );
                Ok(())
            }
            Err(e) => Err(miette::Report::new(e)),
        }
    } else if let Some(format) = args.emit {
        // A host fragment this account may not read (secrets kept root:mios-ai 0640)
        // is left out and named, so a person outside that group still gets their
        // own environment; root reads every layer, and a malformed layer still fails.
        let mut merged = match mios_resolver::resolve_merged_readable(root, args.db_overlay) {
            Ok((val, refused)) => {
                for path in refused {
                    eprintln!(
                        "[mios-resolver] skipped {} (not readable by this account)",
                        path.display()
                    );
                }
                val
            }
            Err(e) => return Err(miette::Report::new(e)),
        };

        if format != "names" {
            mios_resolver::names::overlay_inputs(&mut merged, |key| std::env::var(key).ok())
                .map_err(|error| miette::miette!("{error}"))?;
        }
        let stack_offset = mios_resolver::stack_offset_of(&merged);

        match format.as_str() {
            "names" => {
                let registry = mios_resolver::names::registry(&merged)
                    .map_err(|error| miette::miette!("{error}"))?;
                let output = serde_json::to_string_pretty(&registry)
                    .map_err(|error| miette::miette!("{error}"))?;
                println!("{output}");
                Ok(())
            }
            "repos" => match mios_resolver::emit_repos::emit_repos(&merged) {
                Ok(output) => {
                    print!("{output}");
                    Ok(())
                }
                Err(error) => {
                    eprintln!("[mios-resolver] {error}");
                    std::process::exit(1);
                }
            },
            "build-shell" => {
                match mios_resolver::emit_build::emit_build_shell(&merged, stack_offset) {
                    Ok(output) => {
                        print!("{output}");
                        Ok(())
                    }
                    Err(error) => {
                        eprintln!("[mios-resolver] {error}");
                        std::process::exit(1);
                    }
                }
            }
            "login-shell" => {
                let catalog = root
                    .unwrap_or(std::path::Path::new("/"))
                    .join("usr/share/mios/referenced_names.txt");
                let output =
                    mios_resolver::emit_shell::emit_login_shell(&merged, stack_offset, &catalog)
                        .map_err(|error| miette::miette!("{error}"))?;
                print!("{output}");
                Ok(())
            }
            "shell" => {
                let ref_names = root.map(|r| r.join("usr/share/mios/referenced_names.txt"));
                let output = emit_shell(&merged, stack_offset, ref_names.as_deref());
                print!("{}", output);
                Ok(())
            }
            "powershell" | "ps" => {
                let output = emit_powershell(&merged, stack_offset);
                print!("{}", output);
                Ok(())
            }
            "json" => {
                let output = emit_json(&merged, stack_offset);
                print!("{}", output);
                Ok(())
            }
            "install-env" => {
                let ref_names = root.map(|r| r.join("usr/share/mios/referenced_names.txt"));
                let output = emit_install_env(&merged, stack_offset, ref_names.as_deref());
                print!("{}", output);
                Ok(())
            }
            _ => {
                eprintln!("[mios-resolver] Unsupported emit format: {}", format);
                std::process::exit(1);
            }
        }
    } else {
        println!("[mios-resolver] Native compiled SSOT resolver. Use --check-parse to validate layers or --emit=shell/powershell/json/install-env.");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_layer_normalization_capability_is_accepted_without_version_guessing() {
        let args = Args::try_parse_from([
            "mios-resolver",
            "--require-mons-layer-normalization",
            "--emit=json",
        ])
        .unwrap();
        assert!(args._require_mons_layer_normalization);
        assert_eq!(args.emit.as_deref(), Some("json"));
    }

    #[test]
    fn atomic_write_rollback_command_restores_a_tier_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let tier = root.join("etc/mios/mios.toml");
        std::fs::create_dir_all(tier.parent().unwrap()).unwrap();
        std::fs::write(&tier, "a = 1\n").unwrap();
        let history = History::from_merged(None, Some(root));
        atomic_write::write_tier(&tier, b"a = [broken\n", &history).unwrap();
        let args = Args::try_parse_from([
            "mios-resolver",
            "rollback",
            "--file",
            tier.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .unwrap();
        let Some(Command::Rollback {
            tier: name,
            file,
            to,
            list,
        }) = args.command
        else {
            panic!("rollback parses as a subcommand");
        };
        // The broken tier does not resolve; the rollback still finds the default store under the root.
        rollback(args.root.as_deref(), &name, file, to.as_deref(), list).unwrap();
        assert_eq!(std::fs::read_to_string(&tier).unwrap(), "a = 1\n");
        assert!(rollback(args.root.as_deref(), "vendor", None, None, false).is_err());
    }
}
