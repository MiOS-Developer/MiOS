// AI-hint: Tests of the 3D room's effects: the plugin's patch series, its rendering settings, its shaders, the CRT look and keyboard focus on leaving the room.
// AI-related: src/mios-rs/mios-tests/src/support.rs, tests/fixtures/hypr3d-shader.js, usr/share/mios/hyprland/patches, usr/bin/mios-shaderglass, automation/65-bake-hyprland.sh
use crate::support::*;

fn path(name: &str) -> String {
    format!("usr/share/mios/hyprland/patches/hypr3d-mios-{name}.patch")
}
fn series() -> Vec<&'static str> {
    let patches = setting(&["desktop", "hyprland", "hypr3d", "patches"]);
    let patches = patches.as_array().unwrap().iter();
    patches.map(|patch| patch.as_str().unwrap()).collect()
}
fn config(table: &str, key: &str) -> &'static toml::Value {
    setting(&["desktop", "hyprland", "hypr3d", "config", table, key])
}
/// The lines a patch adds ('+') or removes ('-').
fn lines(name: &str, sign: char) -> String {
    let changed = text(&path(name)).lines();
    let changed =
        changed.filter(|l| l.starts_with(sign) && !l.starts_with(&format!("{sign}{sign}{sign}")));
    changed.map(|l| format!("{}\n", &l[1..])).collect()
}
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
    std::fs::write(file.path(), patch)?;
    run("git")
        .args(["apply", "--numstat"])
        .args([file.path()])
        .ok()?;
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
        for patch in series() {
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
    ("room patches apply in the order they were made", || {
        let series = series();
        let at = |name: &str| {
            let found = series.iter().position(|patch| *patch == path(name));
            found.unwrap_or_else(|| panic!("not in the series: {name}"))
        };
        for patch in &series {
            assert_eq!(series.iter().filter(|p| *p == patch).count(), 1, "{patch}");
        }
        assert_eq!(at("glass"), 0);
        assert!(at("render-quality") < at("ssaa"));
        for (first, next) in [
            ("stills", "edge-quality"),
            ("crt", "hud-cursor"),
            ("room-input", "input-transitions"),
            ("input-transitions", "dock-capture"),
        ] {
            assert_eq!(at(first) + 1, at(next), "{next} follows {first}");
        }
        Ok(())
    }),
    (
        "the room is drawn with the shipped quality settings",
        || {
            let room = setting(&["desktop", "hyprland", "hypr3d"]);
            assert_eq!(room["enabled"].as_bool(), Some(true));
            assert!(room.get("commit").is_none(), "follows upstream, no pin");
            let glass = setting(&["desktop", "hyprland", "hyprglass"]);
            assert_eq!(
                room["config"]["glass_preset"],
                glass["config"]["default_preset"]
            );
            let preset = room["config"]["glass_preset"].as_str().unwrap();
            assert!(glass["presets"].get(preset).is_some());
            assert!(
                room["config"].get("glass").is_none(),
                "no copy of the preset"
            );
            let wrap = config("world", "live_wrap").as_str().unwrap();
            assert!(["mirror", "repeat"].contains(&wrap));
            let number = |key| {
                let value = config("render", key);
                value
                    .as_float()
                    .unwrap_or_else(|| value.as_integer().unwrap() as f64)
            };
            assert!((1.0..=4.0).contains(&number("scale")));
            let anisotropy = config("render", "anisotropy").as_integer().unwrap();
            assert!((1..=16).contains(&anisotropy));
            for (key, value) in [
                ("crt_radius", 3.2),
                ("crt_scanline_weight", 0.5),
                ("crt_dotmask", 0.25),
            ] {
                assert_eq!(number(key), value, "{key}");
            }
            for (key, on) in [
                ("texture_supersample", true),
                ("crt_curvature", true),
                ("crt_scanlines", true),
                ("crt_default_on", false),
            ] {
                assert_eq!(config("render", key).as_bool(), Some(on), "{key}");
            }
            Ok(())
        },
    ),
    (
        "the plugin reads the settings and keeps its rendering fixes",
        || {
            let crt = lines("crt", '+');
            for (key, _) in room_render()
                .iter()
                .filter(|(key, _)| key.starts_with("crt_"))
            {
                has(&crt, &[&format!("\"{key}\"")])?;
            }
            for name in [
                "Curvature",
                "Radius",
                "Scanlines",
                "ScanlineWeight",
                "Dotmask",
            ] {
                has(
                    &crt,
                    &[&format!(
                        "GetUniformLocation(m_sceneProgram, \"uCrt{name}\")"
                    )],
                )?;
            }
            for (patch, added, removed) in FIXES {
                has(&lines(patch, '+'), added).map_err(|e| format!("{patch}: {e}"))?;
                has(&lines(patch, '-'), removed).map_err(|e| format!("{patch}, removed: {e}"))?;
            }
            lacks(&lines("edge-quality", '+'), &["transmissionWeight"])?;
            let touched = text(&path("crt")).lines();
            let touched =
                touched.filter_map(|l| l.strip_prefix("diff --git a/")?.split(' ').next());
            let mut touched: Vec<&str> = touched.collect();
            touched.sort_unstable();
            assert_eq!(touched, CRT_FILES);
            // The room and the flat desktop's supervisor keep separate state files; screen controls still hide themselves.
            lacks(
                text(&path("crt")),
                &["/tmp/mios-shaderglass.state", r#"reveal_on = \"always\""#],
            )
        },
    ),
    (
        "a pinned window is unpinned only while it is captured",
        || {
            let crt = lines("crt", '+');
            let steps = [
                "const bool WAS_PINNED",
                "window->m_state &= ~Desktop::View::WINDOW_STATE_PINNED;",
                "if (WAS_PINNED)",
                "window->m_state |= Desktop::View::WINDOW_STATE_PINNED;",
            ];
            in_order(&crt, &[steps, steps].concat())
        },
    ),
    ("the shaders wrap, sharpen and curve as intended", || {
        if !installed("node") {
            return skip("node is not installed");
        }
        run("node").args(["tests/fixtures/hypr3d-shader.js"]).ok()?;
        Ok(())
    }),
    (
        "leaving the room gives the keyboard back to a window",
        || {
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
        },
    ),
    ("the shader key acts on the room while it is open", || {
        let dir = tempfile::tempdir()?;
        let log = dir.path().join("log");
        stand_in(
            dir.path(),
            "hyprctl",
            r#"#!/bin/bash
probe=$(sed -n "s/.*io.open('\([^']*\)'.*/\1/p" <<<"$2")
if [[ -n $probe ]]; then printf %s "$ROOM" >"$probe"; exit; fi
echo "hyprctl $*" >>"$LOG"
[[ $1 != eval || -z ${NO_EVAL:-} ]]
"#,
        );
        let miosd = stand_in(
            dir.path(),
            "miosd",
            "#!/bin/bash\n[[ $* == *--help ]] || echo \"miosd $*\" >>\"$LOG\"\n",
        );
        let press =
            |verb: &str, room: &str, no_eval: &str| -> Result<String, Box<dyn std::error::Error>> {
                std::fs::write(&log, "")?;
                let press = "source usr/bin/mios-shaderglass; MIOSD=$1; trap wait EXIT; main $2";
                run("bash")
                    .args(["-c", press, "bash", miosd.to_str().unwrap(), verb])
                    .path_first(dir.path())
                    .env("XDG_RUNTIME_DIR", dir.path())
                    .env("LOG", &log)
                    .env("ROOM", room)
                    .env("NO_EVAL", no_eval)
                    .ok()?;
                Ok(std::fs::read_to_string(&log)?)
            };
        for (verb, room_verb, flat_too) in [("toggle", "toggle", true), ("setup", "select", false)]
        {
            let call = format!("hyprctl eval hl.plugin.hypr3d.crt(\"{room_verb}\")\n");
            let dispatch = format!("hyprctl dispatch hypr3d:crt {room_verb}\n");
            let flat = format!("miosd shaderglass {verb}\n");
            let after = if flat_too { flat.as_str() } else { "" };
            assert_eq!(press(verb, "1", "")?, format!("{call}{after}"));
            assert_eq!(press(verb, "1", "1")?, format!("{call}{dispatch}{after}"));
            assert_eq!(
                press(verb, "0", "")?,
                flat,
                "no room: the flat desktop's pane"
            );
        }
        Ok(())
    }),
    (
        "the image build checks the room plugin it just built",
        || {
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
        },
    ),
];

fn room_render() -> &'static toml::Table {
    let render = setting(&["desktop", "hyprland", "hypr3d", "config", "render"]);
    render.as_table().unwrap()
}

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
