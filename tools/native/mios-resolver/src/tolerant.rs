// AI-hint: The one layered-SSOT loader for readers that must survive a broken host or user overlay (mios-gen runtime render, the desktop projections).
// AI-related: tools/native/mios-resolver/src/layers.rs, tools/native/mios-gen/src/terminal.rs
//! Vendor tier mandatory; a host or user layer that is unreadable or does not parse is
//! skipped, so a broken overlay never crashes a reader. Layer discovery, ordering, the
//! empty-string overlay rule and the named palette all come from `layers`.

use crate::{layers, ResolverError};
use std::path::{Path, PathBuf};

/// Every layer file that parses, lowest first. Errors only when the vendor file is missing or broken.
pub fn readable_layers(root: Option<&Path>) -> Result<Vec<PathBuf>, ResolverError> {
    let (vendor, ..) = layers::resolve_tier_dirs(root);
    if !vendor.is_file() {
        return Err(ResolverError::TypeShape {
            msg: format!("Missing SSOT toml file: {}", vendor.display()),
        });
    }
    let mut kept = Vec::new();
    for path in layers::resolve_layer_paths(root) {
        match layers::merge_layer_files(std::slice::from_ref(&path)) {
            Ok(_) => kept.push(path),
            Err(e) if path == vendor => {
                return Err(ResolverError::TypeShape {
                    msg: format!("Failed to load vendor SSOT {}: {e}", path.display()),
                })
            }
            Err(_) => {}
        }
    }
    Ok(kept)
}

/// The merged SSOT under `root`. Errors only when the vendor layer is missing or broken.
pub fn resolve_tolerant(root: &Path) -> Result<toml::Value, String> {
    let _reuse = layers::Reuse::start();
    let kept = readable_layers(Some(root)).map_err(|e| e.to_string())?;
    layers::merge_layer_files(&kept).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_wrong_value_in_an_overlay_leaves_its_other_settings_in_force() {
        let root = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            "usr/share/mios/mios.toml",
            "[ports]\nssh = 22\n[colors]\nbg = '#000000'\n[a]\nx = 1\n",
        );
        for (host, x) in [
            ("[colors]\nbg = 'red'\n[a]\nx = 2\n", 2),
            ("[ports]\nssh = 'x'\n[a]\nx = 2\n", 2),
            ("[a\nx = 2\n", 1),
        ] {
            write("etc/mios/mios.toml", host);
            let merged = crate::resolve_merged_tolerant(Some(root.path())).unwrap();
            assert_eq!(merged["a"]["x"].as_integer(), Some(x), "{host}");
        }
        // Programs that render files from the settings still name such a value.
        write("etc/mios/mios.toml", "[colors]\nbg = 'red'\n");
        assert!(crate::resolve_merged(Some(root.path()), false).is_err());
    }
}
