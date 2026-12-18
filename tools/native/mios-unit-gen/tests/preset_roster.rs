// AI-hint: Parity test: the committed system and user 90-mios.preset equal what --emit-preset generates from mios.toml.
use std::path::Path;

#[test]
fn committed_presets_match_generated_rosters() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let ssot = std::fs::read_to_string(root.join("usr/share/mios/mios.toml")).unwrap();
    let rendered = mios_unit_gen::preset::render_presets(&ssot).expect("rosters render");
    for (scope, text) in rendered {
        let committed =
            std::fs::read_to_string(root.join(format!("usr/lib/systemd/{scope}-preset/90-mios.preset")))
                .unwrap();
        assert_eq!(committed, text, "{scope} preset drifted from [units.*].enable");
    }
}

#[test]
fn unplaced_or_misscoped_unit_is_rejected() {
    let base = "[presets.system]\norder = []\n[presets.user]\norder = []\n";
    let orphan = format!("{base}[units.\"a.service\"]\nenable = true\n");
    assert!(mios_unit_gen::preset::render_presets(&orphan).is_err());
    let bad = format!("{base}[units.\"a.service\"]\nenable = true\nscope = \"galaxy\"\n");
    assert!(mios_unit_gen::preset::render_presets(&bad).is_err());
}
