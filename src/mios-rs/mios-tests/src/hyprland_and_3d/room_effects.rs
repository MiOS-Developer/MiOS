// AI-hint: Tests of the 3D room's effects: the plugin's patch series, its rendering settings and fixes, its shaders and keyboard focus on leaving the room.
// AI-related: src/mios-rs/mios-tests/src/support.rs, tests/fixtures/hypr3d-shader.js, usr/share/mios/shaderglass/crt/crt-geom.frag, usr/share/mios/hyprland/patches, automation/65-bake-hyprland.sh
use super::{
    live::needs,
    part,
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
/// Reads a patch as git does, and wants every git header to name one file.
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
        } else if !name.is_empty()
            && ["--- a/", "+++ b/"].iter().any(|s| line.starts_with(s))
            && &line[6..] != name
        {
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
    ("every shipped patch is a well formed git patch", || {
        let shipped = files(r"^usr/.*\.patch$");
        assert!(patches().iter().all(|patch| shipped.contains(patch)));
        for patch in shipped {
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
            // Only adaptive quality draws the scene below the screen's size; the resampler then rebuilds it.
            ("allow_subnative_scene", true),
        ] {
            assert_eq!(render[key].as_bool(), Some(on), "{key}");
        }
        assert_eq!(render["resample"].as_str(), Some("learned"));
        // It needs multisampled edges.
        assert!(render["subnative_msaa"].as_integer().unwrap() >= 2);
        Ok(())
    }),
    (
        "a scene drawn smaller is rebuilt by the shared filter",
        || {
            let patch = lines("resample", "", '+');
            let filter = super::part(&patch, "RESAMPLER = \"/", "\"");
            let call = "vec4 miosResample(sampler2D source, vec2 uv, vec4 clip, float learned)";
            has(text(filter), &[call])?;
            has(
                &patch,
                &[
                    "miosResample(uTexture, uv, vec4(0.0, 0.0, 1.0, 1.0),",
                    // Only a file that nobody but root can write is used.
                    "st.st_uid == 0",
                    "S_IWGRP | S_IWOTH",
                    "sceneSubnative() && m_msaaSamples >= 2 ? m_rq.resample : 0",
                    "std::max(m_rq.msaa, m_rq.subnativeMsaa)",
                    "glGetUniformLocation(m_blitProgram, \"uResample\")",
                    "glUniform1i(m_blitResample, sceneResampler())",
                    r#"{"off", "spatial", "learned"}"#,
                ],
            )
        },
    ),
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
        let patch = text(&path("glass-snapshot-scope"));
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
                "const bool LOCKED = g_pSessionLockManager && g_pSessionLockManager->isSessionLocked()",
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
    ("each room window has one CRT look of its own", || {
        for (file, wanted) in CRT {
            let added = lines(SCOPE, file, '+');
            has(&added, wanted).map_err(|e| format!("{file}: {e}"))?;
        }
        let main = lines(SCOPE, "src/main.cpp", '+');
        lacks(
            &main,
            &["invokeHyprctlCommand(\"keyword\", \"decoration:screen_shader"],
        )?;
        // Scanlines never brighten, and follow neither the screen nor the render scale.
        lacks(
            &lines(SCOPE, "src/Render/GLScene.cpp", '+'),
            &[
                "1.0+0.35*uCrtDotmask",
                "clamp(C.rgb * scan",
                "gl_FragCoord.y / uSceneScale",
            ],
        )?;
        // Switching one window leaves the others and the whole screen alone.
        let owner = part(
            &main,
            "static SCrtOwnerResult changeCrtOwner(",
            "static void notifyCrtOwner(",
        );
        has(owner, OWNER)?;
        lacks(
            owner,
            &["g_crtWindows.clear()", "g_crtGlobalOn =", "screen_shader"],
        )?;
        let shader = text(CRT_SHADER).split_whitespace().collect::<Vec<_>>();
        has(&shader.join(" "), CRT_IN_ROOM)?;
        has(text(FLAT_PATCH), CRT_ON_DESKTOP)
    }),
    (
        "the glass of a CRT window follows the shader's curve",
        || {
            needs(&["g++", "git"])?;
            let dir = tempfile::tempdir()?;
            let header = "src/Render/CRTContour.hpp";
            let git = run("git")
                .dir(dir.path())
                .args(["apply", "--include", header]);
            git.args([repo().join(path(SCOPE))]).ok()?;
            let shipped = std::fs::read_to_string(dir.path().join(header))?;
            // The plugin's own regression, which the build runs, and then the shader MiOS ships.
            let test = lines(SCOPE, "tests/mios-bsp-regression.cpp", '+');
            let start = "static void crtContourRegression() {";
            let program = format!(
                "#include \"{header}\"\n#include <fstream>\n#include <iterator>\n\
            static void require(bool good) {{ if (!good) std::exit(1); }}\n\
            {start}{}\n}}\nint main(int, char** shader) {{\n\
            crtContourRegression();\n std::ifstream file(shader[1]);\n\
            const std::string body{{std::istreambuf_iterator<char>(file), {{}}}};\n\
            H3D::CRTContour::Native n;\n return n.load(body) && n.curved ? 0 : 2;\n}}\n",
                part(&test, start, "\n}\n")
            );
            write(&dir.path().join("check.cpp"), &program);
            let registers = "MiosCRTRegisters(0u, 2.2,";
            let cut = text(CRT_SHADER).replace(registers, "MiosCRTRegisters(0u,");
            assert_ne!(cut, text(CRT_SHADER));
            write(&dir.path().join("cut.frag"), &cut);
            let whole = repo().join(CRT_SHADER);
            let judged = |shader: &std::path::Path| -> Result<i32, Box<dyn std::error::Error>> {
                Ok(run(dir.path().join("check")).args([shader]).done()?.code)
            };
            // As shipped, then without the steps that fit the curve to the shader's.
            for (steps, code) in [("i<5", 0), ("i<0", 1)] {
                assert_eq!(shipped.matches("i<5").count(), 1);
                write(&dir.path().join(header), &shipped.replace("i<5", steps));
                let build = run("g++").dir(dir.path());
                build
                    .args(["-std=c++20", "-o", "check", "check.cpp"])
                    .ok()?;
                assert_eq!(judged(&whole)?, code, "{steps}");
                if code == 0 {
                    assert_eq!(judged(&dir.path().join("cut.frag"))?, 2, "a register short");
                }
            }
            Ok(())
        },
    ),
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
/// The last patch: input, focus, dock glow, scene size, and one CRT look for the room and the flat desktop.
const SCOPE: &str = "glass-snapshot-scope";
const CRT_SHADER: &str = "usr/share/mios/shaderglass/crt/crt-geom.frag";
/// What the last patch adds to each file for the CRT look of single windows.
const CRT: &[(&str, &[&str])] = &[
    (
        "src/main.cpp",
        &[
            // A window has either the desktop's own shader or the room's scanlines, and neither over a pane.
            "Compat::findWindowById(entity.id)",
            "render.nativeGlass = !paneAttached && nativeRoomCrt(nativeOwner)",
            "render.crtEnabled = !render.nativeGlass && !paneAttached",
            // The next look goes to the window in view, if it is still there.
            "targetCrtWindow(false)",
            "!owner->mapped()",
            "::Render::MiosShaderGlass::erase(owner)",
            "g_roomCrtPresets[id]={PHLWINDOWREF(owner),next}",
            "it->second.first.lock()!=owner",
            // A window switched off stays off while the default is on.
            "!crtOwnerExcluded(id,owner)",
            "g_crtPeerDefaultSet?g_crtPeerDefault:g_crtWindows.empty()",
            "g_crtOffOwners[id]=owner",
            "g_crtWindows.erase(id)",
            "fileOff.emplace(id,owner)",
            "owner->backend().pid()==pid",
            // The room and the flat desktop name a window's look alike.
            "if(hasSharedCrtSelection(owner))",
            "return sharedCrtPreset(owner)>=SharedCrtPreset::RoomCRTGeom",
            "return sharedCrtPreset(owner)==SharedCrtPreset::NativeCRTGeom",
            "sharedRoomCrtIndex(selected)%kCrtPresets.size()",
            "::Render::MiosShaderGlass::hasSelection(owner)",
            "::Render::MiosShaderGlass::selectedPreset(owner)",
            // What miosd asks and is told.
            "\"hypr3d\", \"crt_owner\"",
            "lua_setfield(L,-2,\"result\")",
            "lua_setfield(L,-2,\"enabled\")",
            "lua_setfield(L,-2,\"preset\")",
            "lua_setfield(L,-2,\"mode\")",
            "lua_setfield(L,-2,\"error\")",
        ],
    ),
    (
        "src/Render/GLScene.cpp",
        &[
            // The look goes with every piece of a window, and pieces that differ are not drawn together.
            "slab.front.nativeGlass = window.nativeGlass",
            "slab.back.nativeGlass = slab.front.nativeGlass",
            "front.nativeGlass = back.nativeGlass = poly.nativeGlass",
            "ordered[j].nativeGlass == ordered[i].nativeGlass",
            "slab.back.crtAppearance = slab.front.crtAppearance",
            "front.crtAppearance = back.crtAppearance = poly.crtAppearance",
            "ordered[j].crtAppearance == ordered[i].crtAppearance",
            "glUniform1i(m_nativeGlass, ordered[i].nativeGlass ? 1 : 0)",
            "glUniform1i(m_nativeGlass, feedback.nativeGlass ? 1 : 0)",
            "ordered[i].crtEnabled && !ordered[i].nativeGlass",
            // The installed shader; the room still opens without it.
            "/usr/share/mios/shaderglass/crt/crt-geom.frag",
            "native.find(\"uniform vec4 uGlassMetrics;\")",
            "if (!sceneFS)\n        sceneFS = compileShader(GL_FRAGMENT_SHADER, sceneFragmentShader)",
            // Picture, alpha and glass edge are bent alike.
            "uNativeGlass && !tex_outside",
            "miosCRTGeom(sample_coord, miosRoomSourceSize())",
            "crtGeom_transform(crtGeom_vTexCoord)",
            "crtCoverage = crtGeom_corner(edge_coord)",
            "content.a = miosCRTNearest(edge_coord).a",
            "coverage=min(coverage,crtCoverage)",
            "C.rgb = corrected * C.a",
            "hgMaterial(edge_coord)",
            "miosCRTCoverageSDF(uv)",
            "miosCRTGeometry(coord)",
            "m_nativeContour.load(body)",
            "m_nativeContour.clip(q)",
            "m_nativeContour.inverse(q)",
            "CRTContour::legacyInverse(q,M[0]/std::max(M[1],1.f),appearance.selected?appearance.radius:m_rq.crtRadius)",
            // Scanlines lie on the window's own pixels.
            "round(abs(uGlassUV.zw*uGlassSurface.zw)*vec2(textureSize(uTexture,0)))",
            "crtPixel = edge_coord * crtSourceSize",
            "crtFootprint=fwidth(crtPixel)",
            "miosSVGScan(crtPixel.y,crtFootprint.y)",
            "miosLegacyStripe(crtPixel.y,crtFootprint.y)",
            "miosLegacyStripe(crtPixel.x,crtFootprint.x)",
            "miosSVGMask(crtPixel,crtFootprint,25,brightFraction)",
            "C.rgb *= miosLegacyCRTTransmission(row,col,uCrtScanlineWeight,uCrtDotmask)",
            "(1.0 - 0.6 * depth) / (1.0 + 0.35 * depth)",
        ],
    ),
];
/// How one window is switched, and what is refused.
const OWNER: &[&str] = &[
    "before.enabled?\"off\":\"on\"",
    "nativeRoomCrt(owner)&&(action==\"off\"||action==\"cycle\")",
    "::Render::MiosShaderGlass::erase(owner)",
    "::Render::MiosShaderGlass::set(owner,true)",
    "MIOS_SHADERGLASS_PRESET_API",
    "::Render::MiosShaderGlass::setPreset(owner,next)",
    "SharedCrtPreset::RoomScanlinesClean ? SharedCrtPreset::NativeCRTGeom",
    "attachedShaderPane(owner)",
    "owner->backend().pid()!=pid",
    "\"inactive\"",
    "\"rejected\"",
];
/// The shared shader, with single spaces: only in the room is a window a part of a larger picture with soft edges.
const CRT_IN_ROOM: &[&str] = &[
    "#ifdef MIOS_NATIVE_GLASS vec2 miosRoomSourceSize(",
    "round(abs(uGlassUV.zw * uGlassSurface.zw) * vec2(textureSize(tex, 0)))",
    "uGlassUV.xy + vec2(uGlassSurface.x, 1.0 - uGlassSurface.y) * uGlassUV.zw",
    "uGlassSurface.zw * vec2(uGlassUV.z, -uGlassUV.w)",
    "0.5 / miosRoomSourceSize()",
    "lo + span * clamp(uv, inset, vec2(1.0) - inset)",
    "#ifdef MIOS_NATIVE_GLASS c.rgb = clamp(c.rgb / max(c.a, 0.0001), 0.0, miosCRTLimit()); #endif",
    "#ifdef MIOS_NATIVE_GLASS vec2 source = miosRoomSourceSize(); #else",
    "miosViewport = max(vec2(1.0), round(miosViewport))",
    "vec2 source = miosViewport;",
    "miosCRTGeometry(miosInputUV)",
];
const FLAT_PATCH: &str = "usr/share/mios/hyprland/patches/hyprland-shaderglass.patch";
/// The same lines on the flat desktop: they lie on the window's own pixels, as large as the screen shows them.
const CRT_ON_DESKTOP: &[&str] = &[
    "round(abs(miosFlatCrop.zw) * vec2(textureSize(tex, 0)))",
    "miosCRTGeom(uv, raster)",
    "uv = curved;",
    "vec2 pixel = uv * raster;",
    "abs(dFdx(pixel)) + abs(dFdy(pixel))",
];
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
    (
        // A scene smaller than the screen is scaled up once, without smoothing or sharpening on top. Choosing a
        // window's look no longer clears the whole screen's shader.
        SCOPE,
        &[
            "sceneSubnative()",
            "q.allowSubnativeScene ? 0.5f : 1.0f",
            "s < floorScale",
            "m_msaaDirtyCfg = true",
            "ensureSceneFramebuffer(m_outputWidth, m_outputHeight, true)",
            "!reconstruct && m_rq.fxaa",
            "reconstruct ? 0.0f",
        ],
        &["decoration:screen_shader [[EMPTY]]"],
    ),
];
