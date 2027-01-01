// AI-hint: mios-golden library: helpers shared by the golden-master tests (repo root, MIOS_* env projection slice).
// AI-related: tools/native/mios-golden/tests/cli.rs, tools/native/mios-golden/tests/snapshots.rs, automation/lib/globals.sh
// AI-functions: repo_root, env_projection

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

/// The repository root: this crate sits at `<root>/tools/native/mios-golden`
/// (`MIOS_GOLDEN_ROOT` overrides, for building the crate outside the workspace).
pub fn repo_root() -> PathBuf {
    if let Some(r) = std::env::var_os("MIOS_GOLDEN_ROOT") {
        return PathBuf::from(r).canonicalize().expect("MIOS_GOLDEN_ROOT");
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("repo root")
}

/// Sorted `NAME=default` pairs of the committed MIOS_* projection (automation/lib/globals.sh)
/// whose NAME starts with `prefix`. Lines look like `: "${MIOS_X:=default}"`.
pub fn env_projection(globals: &str, prefix: &str) -> Vec<String> {
    let mut out: Vec<String> = globals
        .lines()
        .filter_map(|l| {
            let body = l.strip_prefix(": \"${")?.strip_suffix("}\"")?;
            let (name, default) = body.split_once(":=")?;
            name.starts_with(prefix)
                .then(|| format!("{name}={default}"))
        })
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_filters_by_prefix_and_sorts() {
        let g = ": \"${MIOS_B_X:=2}\"\n: \"${MIOS_A_Y:=1}\"\n: \"${OTHER:=3}\"\nnot a line\n";
        assert_eq!(env_projection(g, "MIOS_"), vec!["MIOS_A_Y=1", "MIOS_B_X=2"]);
        assert!(env_projection(g, "MIOS_Z").is_empty());
    }
}
