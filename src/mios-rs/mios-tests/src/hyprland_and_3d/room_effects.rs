// AI-hint: Tests of the 3D room's effects: the plugin's patch series, its rendering settings and fixes, its shaders and keyboard focus on leaving the room.
// AI-related: src/mios-rs/mios-tests/src/support.rs, tests/fixtures/hypr3d-shader.js, usr/share/mios/hyprland/patches, automation/65-bake-hyprland.sh
use super::{
    live::needs,
    room::{changed, hypr3d, lines, patches, path},
};
use crate::support::*;

/// Fails unless the texts follow each other in this order.
fn in_order(whole: &str, wanted: &[&str]) -> Check {
    let mut rest = whole;
    for text in wanted {
        let at = rest.find(text).ok_or(format!("missing here: {text}"))?;
        rest = &rest[at + text.len()..];
    }
    Ok(())
}
/// Reads a patch as git does, and wants every file header to name one file.
fn well_formed(patch: &str) -> Check {
    let file = tempfile::NamedTempFile::new()?;
    write(file.path(), patch);
    let git = run("git").args(["apply", "--numstat"]);
    git.args([file.path()]).ok()?;
    let mut name = "";
    for line in patch.lines() {
        if let Some(names) = line.strip_prefix("diff --git a/") {
            name = names.split_once(" b/").ok_or("bad header")?.1;
            if names != format!("{name} b/{name}") {
                return Err(format!("one file, two names: {line}").into());
            }
        } else if ["--- a/", "+++ b/"].iter().any(|s| line.starts_with(s)) && &line[6..] != name {
            return Err(format!("not the file in the header: {line}").into());
        }
    }
    Ok(())
}
/// Git writes an empty context line as one space.
fn normalized(patch: &str) -> Check {
    let diff = &patch[patch.find("diff --git").ok_or("no diff")?..];
    lacks(diff, &["\n\n", "/var/lib/mios-build"])
}

pub const CASES: &[Case] = &[
    ("every room patch is a well formed git patch", || {
        for patch in patches() {
            well_formed(text(patch)).map_err(|e| format!("{patch}: {e}"))?;
        }
        normalized(text(&path("glass")))?;
        let good = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,3 +1,3 @@\n a\n \n-b\n+c\n";
        well_formed(good)?;
        normalized(good)?;
        assert!(normalized(&good.replace("\n \n", "\n\n")).is_err());
        for (from, to, why) in [
            ("git a/f", "git a/var/lib/mios-build/x/f", "two names"),
            ("+++ b/f", "+++ b/g", "header"),
            ("-1,3 +1,3", "-1,4 +1,4", "corrupt patch"),
        ] {
            let refusal = well_formed(&good.replace(from, to)).unwrap_err();
            has(&refusal.to_string(), &[why])?;
        }
        Ok(())
    }),
    ("the room has the shipped quality settings", || {
        let room = hypr3d(&[]);
        assert_eq!(room["enabled"].as_bool(), Some(true));
        assert!(room.get("commit").is_none(), "follows upstream, no pin");
        let glass = setting(&["desktop", "hyprland", "hyprglass"]);
        let config = &room["config"];
        assert_eq!(config["glass_preset"], glass["config"]["default_preset"]);
        let preset = config["glass_preset"].as_str().unwrap();
        assert!(glass["presets"].get(preset).is_some());
        assert!(config.get("glass").is_none(), "no copy of the preset");
        let wrap = config["world"]["live_wrap"].as_str().unwrap();
        assert!(["mirror", "repeat"].contains(&wrap));
        let render = &config["render"];
        let scale = &render["scale"];
        let scale = scale.as_float().or(scale.as_integer().map(|n| n as f64));
        assert!((1.0..=4.0).contains(&scale.unwrap()));
        let anisotropy = render["anisotropy"].as_integer().unwrap();
        assert!((1..=16).contains(&anisotropy));
        for (key, value) in [
            ("crt_radius", 3.2),
            ("crt_scanline_weight", 0.5),
            ("crt_dotmask", 0.25),
        ] {
            assert_eq!(render[key].as_float(), Some(value), "{key}");
        }
        for (key, on) in [
            ("texture_supersample", true),
            ("crt_curvature", true),
            ("crt_scanlines", true),
            ("crt_default_on", false),
        ] {
            assert_eq!(render[key].as_bool(), Some(on), "{key}");
        }
        Ok(())
    }),
    ("the plugin keeps its rendering fixes", || {
        let crt = lines("crt", "", '+');
        let render = hypr3d(&["config", "render"]).as_table().unwrap();
        for key in render.keys().filter(|key| key.starts_with("crt_")) {
            has(&crt, &[&format!("\"{key}\"")])?;
        }
        for name in "Curvature Radius Scanlines ScanlineWeight Dotmask".split(' ') {
            let asked = format!("GetUniformLocation(m_sceneProgram, \"uCrt{name}\")");
            has(&crt, &[&asked])?;
        }
        for (patch, added, removed) in FIXES {
            has(&lines(patch, "", '+'), added).map_err(|e| format!("{patch}: {e}"))?;
            has(&lines(patch, "", '-'), removed).map_err(|e| format!("{patch}, removed: {e}"))?;
        }
        lacks(&lines("edge-quality", "", '+'), &["transmissionWeight"])?;
        assert_eq!(changed("crt"), CRT_FILES);
        // The room and the flat desktop's supervisor keep separate state files; screen controls still hide themselves.
        lacks(
            text(&path("crt")),
            &["/tmp/mios-shaderglass.state", r#"reveal_on = \"always\""#],
        )
    }),
    ("a pinned window is unpinned only while captured", || {
        let steps = [
            "const bool WAS_PINNED",
            "window->m_state &= ~Desktop::View::WINDOW_STATE_PINNED;",
            "if (WAS_PINNED)",
            "window->m_state |= Desktop::View::WINDOW_STATE_PINNED;",
        ];
        in_order(&lines("crt", "", '+'), &[steps, steps].concat())
    }),
    ("the shaders wrap, sharpen and curve as intended", || {
        needs(&["node"])?;
        let node = run("node").args(["tests/fixtures/hypr3d-shader.js"]);
        node.ok().map(drop)
    }),
    ("leaving the room gives a window the keyboard", || {
        let patch = text(&path("input-transitions"));
        for order in [
            // The room's window, the window used before, the newest one, then any on the monitor.
            &[
                "roomExitFocusTarget(const",
                "exitFocus.lock()",
                "g_preRoomFocus.lock()",
                "Desktop::History::windowTracker()",
                "Desktop::windowState()->windows()",
            ][..],
            &["m_workspace->visible()", "noFocus()"],
            &[
                "isSessionLocked()",
                "LOCKED ? nullptr : roomExitFocusTarget(exitFocus)",
            ],
            // Read before the room clears it, restored once the windows are back.
            &[
                "exitFocus = Compat::focusedWindow();",
                "clearAimFocus();",
                "unghostWindows();",
                "restoreFocusAfterRoom(exitFocus);",
            ],
            // Entering again while still leaving keeps the first window.
            &[
                "static void enter3D()",
                "!g_active || !g_preRoomFocus.lock()",
                "g_preRoomFocus = Compat::focusedWindow();",
                "g_active = true;",
            ],
        ] {
            in_order(patch, order)?;
        }
        assert!(in_order("b a", &["a", "b"]).is_err());
        Ok(())
    }),
    ("the image build checks the room plugin it built", || {
        let phase = text("automation/65-bake-hyprland.sh");
        in_order(
            phase,
            &[
                "build-hyprland-plugin --root / --name hypr3d",
                r#"mios-toml-get desktop.hyprland.hypr3d enabled)" == true"#,
                "mios-toml-get desktop.hyprland.hypr3d path",
                r#"MIOS_HYPR3D_SO="$_h3d_artifact" python3 "${SCRIPT_DIR}/../tests/test-hypr3d-crt.py" TestHypr3DCrtBinary"#,
            ],
        )?;
        has(
            text("tests/test-hypr3d-crt.py"),
            &["class TestHypr3DCrtBinary", "MIOS_HYPR3D_SO"],
        )?;
        has(
            text("Containerfile"),
            &["COPY tests/test-hypr3d-crt.py /ctx/tests/test-hypr3d-crt.py"],
        )
    }),
];

type Fix = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
);
const CRT_FILES: &[&str] = &[
    "src/HyprlandCompat/WindowCapture.cpp",
    "src/HyprlandCompat/WindowsCompat.cpp",
    "src/Render/GLScene.cpp",
    "src/Render/GLScene.hpp",
    "src/World/Outline.cpp",
    "src/main.cpp",
    "tests/mios-bsp-regression.cpp",
];
/// What each patch must add, and the faulty upstream lines it must take out.
const FIXES: &[Fix] = &[
    (
        // The scene is drawn larger and averaged down, within the graphics memory budget.
        "ssaa",
        &[
            "float scale              = 2.0f",
            "kSceneBudgetBytes",
            "GL_MAX_RENDERBUFFER_SIZE",
            "glViewport(0, 0, m_sceneWidth, m_sceneHeight)",
            "vec4 box(vec2 uv)",
            "vec2 uv = miosLiveWallpaperUV(",
            "uBoxTaps",
            "uSceneScale",
            "\"live_wrap\"",
            "\"scale\"",
            "m_outputWidth",
            "m_sceneWidth / 2",
        ],
        &["weights = a * a * a * a"],
    ),
    (
        // Glass is mixed in the room, not baked into the capture; no square corner shadow; filtered textures.
        "edge-quality",
        &[
            "class CForeignSnapshotScope",
            "flagged m_renderingSnapshot",
            "glGenerateMipmap(GL_TEXTURE_2D)",
            "GL_LINEAR_MIPMAP_LINEAR",
            "GL_EXT_texture_filter_anisotropic",
            "uniform int uTexMip;",
            "min(mn, 1.0 - mx)",
            "uniform vec4 uGlassDeco;",
            "uniform float uGlassWindowAlpha;",
            "vec4 hgEdgePass(vec2 uv, float cornerSdf)",
            "float sdW = max(fwidth(sd), 1e-3);",
            "vec4 D = C + (1.0 - C.a) * hgColor;",
            "unsigned int GLScene::frostGlassCopy()",
            "uniform float uSigma;",
            "\"blur_sigma\"",
            "getFullWindowReservedArea()",
            "WINDOW_ALPHA_ACTIVE",
            "{\"edge_pass\", \"edgePassGain\"",
            "\"anisotropy\"",
            "texture: mip=",
        ],
        &[
            "transmissionWeight",
            "capturedDetail",
            "min(mn, 2.0 - mx)",
            "all(lessThanEqual(v_texcoord, vec2(1.0)))) discard;",
        ],
    ),
    (
        "crt",
        &[
            "\"hypr3d:crt\", dispatchCrt",
            "\"hypr3d:camera\", dispatchCamera",
            "\"hypr3d:move\", dispatchMove",
            // One window at a time; every window only when nothing is chosen and the default is on.
            "g_crtWindows.contains(entity.id) || (g_cfgCrtDefaultOn && g_crtWindows.empty())",
            "bool crtEnabled = false;",
            "if (uCrtCurvature != 0) {",
            "crt_outside ||",
            "vec2 edge_coord = uCrtCurvature != 0 ? sample_coord : v_texcoord;",
            "getCornerSDF(edge_coord)",
            // Captures of small floating windows keep their place, shape and subsurfaces.
            "fullBox.x + shift.x,",
            "breadthfirst",
            "!info.floating && !bool(info.window->m_state & Desktop::View::WINDOW_STATE_PINNED)",
            "/tmp/mios-hypr3d-crt.state",
            "if (sawTargets)\n        g_crtWindows = std::move(fileTargets)",
        ],
        &["fullBox.x + static_cast<int>(shift.x),"],
    ),
    (
        // A controller click lands on the panel under the cursor.
        "hud-cursor",
        &[
            "Compat::interactiveLayerAt(MON, Pointer::mgr()->position()",
            "Compat::deliverClick(layer, local, button, true, nowMs)",
            "g_clientButtonLayer  = layer",
        ],
        &[],
    ),
];
