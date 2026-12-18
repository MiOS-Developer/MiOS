// AI-hint: The one layered-SSOT loader for readers that must survive a broken host or user overlay (mios-gen runtime render, the desktop projections).
// AI-related: tools/native/mios-resolver/src/layers.rs, tools/native/mios-gen/src/terminal.rs
//! Vendor tier mandatory; a host or user layer that is unreadable or does not parse is
//! skipped, so a broken overlay never crashes a reader. Layer discovery, ordering, the
//! empty-string overlay rule and the named palette all come from `layers`.

use crate::layers;
use std::path::Path;

/// The merged SSOT under `root`. Errors only when the vendor layer is missing or broken.
pub fn resolve_tolerant(root: &Path) -> Result<toml::Value, String> {
    let (vendor, ..) = layers::resolve_tier_dirs(Some(root));
    if !vendor.is_file() {
        return Err(format!("Missing SSOT toml file: {}", vendor.display()));
    }
    let mut kept = Vec::new();
    for path in layers::resolve_layer_paths(Some(root)) {
        match layers::merge_layer_files(std::slice::from_ref(&path)) {
            Ok(_) => kept.push(path),
            Err(e) if path == vendor => {
                return Err(format!("Failed to load vendor SSOT {}: {e}", path.display()))
            }
            Err(_) => {}
        }
    }
    layers::merge_layer_files(&kept).map_err(|e| e.to_string())
}

