// AI-hint: Tests of the 3D room: the Hypr3D patch stack and its order, window opening at its flat size, stills, the dock capture glow.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/hyprland/patches, tools/native/mios-gen/src/hypr3d_spawn.rs, tests/test-hypr3d-retina-spawn.py
use crate::support::*;
use serde_json::{json, Value};
use std::path::Path;

const HYPR3D: [&str; 3] = ["desktop", "hyprland", "hypr3d"];
const SSOT: &str = "usr/share/mios/mios.toml";

fn hypr3d(path: &[&str]) -> &'static toml::Value {
    setting(&[&HYPR3D[..], path].concat())
}
fn path(name: &str) -> String {
    format!("usr/share/mios/hyprland/patches/hypr3d-mios-{name}.patch")
}
/// The lines a patch adds ('+') or removes ('-') in one source file, or in all of them for "".
fn lines(name: &str, file: &str, sign: char) -> String {
    let mut inside = false;
    let mut found = String::new();
    for line in text(&path(name)).lines() {
        if let Some(files) = line.strip_prefix("diff --git a/") {
            inside = file.is_empty() || files.split(' ').next() == Some(file);
        } else if inside
            && line.starts_with(sign)
            && !line.starts_with(&format!("{sign}").repeat(3))
        {
            found += &line[1..];
            found.push('\n');
        }
    }
    assert!(!found.is_empty(), "{name}: nothing for {sign} {file}");
    found
}

/// `mios-gen hyprland-3d-spawn` on these outputs: (name, width, height, scale, transform, mobile).
type Output = (&'static str, u32, u32, f64, u8, bool);
fn plan(vendor: &Path, outputs: &[Output], args: &[&str]) -> Run {
    let dir = vendor.parent().unwrap();
    let rows: Vec<Value> = outputs
        .iter()
        .map(|(name, w, h, scale, transform, _)| {
            json!({"name": name, "width": w, "height": h, "scale": scale, "transform": transform,
                "reserved": [0, 44, 0, 72], "physicalWidth": 0, "physicalHeight": 0, "focused": false})
        })
        .collect();
    let mobile: serde_json::Map<String, Value> = outputs
        .iter()
        .map(|output| (output.0.into(), json!({"mobile": output.5})))
        .collect();
    write(&dir.join("monitors.json"), &json!(rows).to_string());
    let mobile = json!({ "outputs": mobile }).to_string();
    write(&dir.join("mobile.json"), &mobile);
    native("mios-gen")
        .args(["hyprland-3d-spawn", "--monitors"])
        .args([dir.join("monitors.json")])
        .args(["--mobile".into(), dir.join("mobile.json")])
        .args(args)
        .env("MIOS_VENDOR_TOML", vendor)
        .env("MIOS_HOST_TOML", dir.join("no-host.toml"))
        .env("MIOS_USER_TOML", dir.join("no-user.toml"))
        .env("XDG_RUNTIME_DIR", dir)
}
fn planned(outputs: &[Output], args: &[&str]) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    let dir = tree(&[SSOT]);
    let out = plan(&dir.path().join(SSOT), outputs, args).ok()?;
    let mut plan: Value = serde_json::from_str(&out)?;
    Ok(serde_json::from_value(plan["outputs"].take())?)
}
const LANDSCAPE: Output = ("landscape", 1920, 1080, 1.0, 0, false);

pub const CASES: &[Case] = &[
    (
        "the Hypr3D patches apply in their prerequisite order",
        || {
            let patches: Vec<&str> = hypr3d(&["patches"])
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p.as_str().unwrap())
                .collect();
            let at = |name: &str| {
                let all = patches.iter().enumerate();
                let found: Vec<usize> = all.filter(|p| *p.1 == path(name)).map(|p| p.0).collect();
                assert_eq!(found.len(), 1, "{name} is listed {} times", found.len());
                found[0]
            };
            patches.iter().for_each(|p| assert!(!text(p).is_empty()));
            let once: std::collections::HashSet<_> = patches.iter().collect();
            assert_eq!(once.len(), patches.len(), "a patch is listed twice");
            assert!(at("ssaa") < at("stills") && at("edge-quality") < at("frame-rate"));
            let runs: [&[&str]; 2] = [
                &[
                    "frame-rate",
                    "retina-spawn",
                    "transform",
                    "crt",
                    "hud-cursor",
                ],
                &[
                    "room-input",
                    "input-transitions",
                    "dock-capture",
                    "glass-snapshot-scope",
                ],
            ];
            for pair in runs.iter().flat_map(|run| run.windows(2)) {
                assert_eq!(at(pair[0]) + 1, at(pair[1]), "{pair:?}");
            }
            assert_eq!(at("glass-snapshot-scope"), patches.len() - 1);
            // The held upstream revision is reviewed for the compositor the image builds.
            let hold = |key: &str| hypr3d(&["compatibility", key]).as_str().unwrap();
            let built = setting(&["desktop", "hyprland", "hyprglass", "hyprland_version"]);
            assert_eq!(built.as_str(), Some(hold("hyprland_version")));
            let revision = hold("revision");
            assert!(revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()));
            assert!(!hold("reason").trim().is_empty());
            Ok(())
        },
    ),
    (
        "the room opens windows at their flat size on every output",
        || {
            // Window scales at a reading distance of 0.65 m.
            type Row = (Output, f64, [i64; 2], [f64; 2], &'static str);
            let outputs: [Row; 4] = [
                (
                    LANDSCAPE,
                    0.076684,
                    [960, 692],
                    [1904.0, 948.0],
                    "landscape",
                ),
                (
                    ("portrait", 1920, 1080, 1.0, 1, false),
                    0.043135,
                    [680, 932],
                    [1064.0, 1788.0],
                    "portrait",
                ),
                (
                    ("qhd", 2560, 1440, 1.25, 0, false),
                    0.071892,
                    [960, 692],
                    [2032.0, 1020.0],
                    "landscape",
                ),
                (
                    ("phone", 1170, 2532, 3.0, 0, true),
                    0.098127,
                    [374, 712],
                    [374.0, 712.0],
                    "portrait",
                ),
            ];
            let args = [
                "--render-scale",
                "2",
                "--window",
                "160x120",
                "--window",
                "2400x1900",
            ];
            let rows = planned(&outputs.map(|o| o.0), &args)?;
            let distance = hypr3d(&["spawn", "reading_distance_m"]).as_float().unwrap();
            assert_eq!(rows.len(), outputs.len());
            for (row, (output, scale, spawn, fit, orientation)) in rows.iter().zip(outputs) {
                let near = |value: &Value, want: f64, by: f64| {
                    let value = value.as_f64().unwrap();
                    assert!(
                        (value - want).abs() <= by,
                        "{}: {value}, not {want}",
                        output.0
                    );
                };
                near(&row["window_scale"], scale * distance / 0.65, 2e-6);
                near(&row["magnification"], 1.0, 1e-6);
                near(&row["min_magnification"], 10.0 / 12.0, 1e-4);
                assert_eq!(row["spawn_box"], json!(spawn));
                assert_eq!(row["fit_box"], json!(fit));
                assert_eq!(
                    (&row["orientation"], &row["mobile"]),
                    (&json!(orientation), &json!(output.5))
                );
                // Text is as large as on the flat desktop; the plugin's own placement is not.
                let flat = 12.0 * output.3;
                near(&row["text_px"]["flat"], flat, 1e-3);
                near(&row["text_px"]["room"], flat, 1e-3);
                let stock = row["stock_magnification"].as_f64().unwrap();
                assert!((stock - 1.0).abs() > 0.05, "{stock}");
                // A small window keeps its size, a large one is resized into the work area.
                for (window, size) in [(0, [160.0, 120.0]), (1, fit)] {
                    let window = &row["windows"][window];
                    assert_eq!(window["box"], json!(size));
                    near(&window["magnification"], 1.0, 1e-6);
                }
                let keys = &row["plugin_keys"];
                assert_eq!(keys["spawn_size"], json!({"x": spawn[0], "y": spawn[1]}));
            }
            // The published mobile verdict alone changes the box.
            let (name, w, h, scale, transform, _) = LANDSCAPE;
            let phone = planned(&[(name, w, h, scale, transform, true)], &["--output", name])?;
            assert_eq!(phone[0]["spawn_box"], json!([1904, 948]));
            Ok(())
        },
    ),
    (
        "the room's window opening refuses bad settings and arguments",
        || {
            let dir = tree(&[SSOT]);
            let vendor = dir.path().join(SSOT);
            let refused = |outputs: &[Output], args: &[&str], why: &str| -> Check {
                let done = plan(&vendor, outputs, args).done()?;
                assert!(done.code == 2 && done.err.contains(why), "{why}: {done:?}");
                Ok(())
            };
            for (args, why) in [
                (["--window", "12"], "--window"),
                (["--render-scale", "9"], "--render-scale"),
                (["--output", "NOPE"], "NOPE"),
            ] {
                refused(&[LANDSCAPE], &args, why)?;
            }
            refused(&[], &[], "no outputs")?;
            let shipped = "criterion = \"retina\"";
            assert_eq!(text(SSOT).matches(shipped).count(), 1);
            for (criterion, why) in [("fixed", "off"), ("crisp", "spawn.criterion")] {
                let changed = format!("criterion = \"{criterion}\"");
                write(&vendor, &text(SSOT).replace(shipped, &changed));
                refused(&[LANDSCAPE], &[], why)?;
            }
            Ok(())
        },
    ),
    ("the plugin reads every room setting MiOS sends", || {
        let rows = planned(&[LANDSCAPE], &[])?;
        let sent = rows[0]["plugin_keys"].as_object().unwrap();
        for (key, value) in [
            ("pixel_exact", json!(true)),
            ("fit", json!("resize")),
            (
                "fit_margin",
                setting(&["theme", "shell", "edge_margin_px"])
                    .as_integer()
                    .unwrap()
                    .into(),
            ),
            ("eyeline_offset", json!(0.04)),
            ("tilt_angle_deg", json!(12.0)),
            ("open_effect_3d", json!("magic-lamp")),
            ("close_effect_3d", json!("glass-dissolve")),
        ] {
            assert!(
                sent[key] == value || sent[key].as_f64() == value.as_f64() && value.is_number(),
                "{key}: {}",
                sent[key]
            );
        }
        let patches: String = files(r"/patches/hypr3d-mios-.*\.patch$")
            .iter()
            .map(|p| text(p))
            .collect();
        let reads = |key: &str| {
            let read = format!(r#"(?m)^\+.*SET_[A-Z]+\(\w+,\s*"{key}""#);
            regex::Regex::new(&read).unwrap().is_match(&patches)
        };
        let config = ["render", "windows"].map(|t| hypr3d(&["config", t]).as_table().unwrap());
        // Unpatched Hypr3D reads these three itself.
        let upstream = ["window_scale", "spawn_distance", "spawn_size"];
        for key in sent
            .keys()
            .chain(config.iter().flat_map(|table| table.keys()))
        {
            assert!(
                upstream.contains(&key.as_str()) || reads(key),
                "nothing reads {key}"
            );
        }
        assert!(!reads("no_such_key"));
        // The plan sets the scale per output, so a fixed one must not come back.
        assert!(!config[1].contains_key("window_scale"));
        assert_eq!(config[0]["texel_sharp"].as_bool(), Some(true));
        assert_eq!(
            config[0]["stills"].as_bool(),
            Some(false),
            "normal use keeps the crosshair and bars"
        );
        Ok(())
    }),
    (
        "the window opening and rotation patches stay in their lane",
        || {
            let scene = [
                "src/Render/GLScene.cpp",
                "src/Render/GLScene.hpp",
                "src/main.cpp",
            ];
            let capture = "src/HyprlandCompat/WindowCapture.cpp";
            for (name, wanted) in [
                ("retina-spawn", scene.to_vec()),
                ("transform", [&[capture], &scene[..]].concat()),
            ] {
                let changed: Vec<&str> = text(&path(name))
                    .lines()
                    .filter_map(|line| line.strip_prefix("diff --git a/")?.split(' ').next())
                    .collect();
                assert_eq!(changed, wanted, "{name}");
                // One glass look, and the frame rates belong to the frame-rate patch.
                lacks(
                    &lines(name, "", '-'),
                    &[
                        "hgEdgePass",
                        "hgMaterial",
                        "frostGlassCopy",
                        "uGlassBackground",
                        "max_fps",
                        "glass_fps",
                        "live_fps",
                        "glassDue",
                    ],
                )?;
            }
            // The build stops if upstream changes the two constants mios-gen's scale is computed from.
            has(
                &lines("retina-spawn", "src/main.cpp", '+'),
                &["static_assert(kFovDeg == 65.0f && World3D::LOGICAL_PX_PER_UNIT == 100.0f"],
            )?;
            has(
                text("tools/native/mios-gen/src/hypr3d_spawn.rs"),
                &["FOV_DEG: f64 = 65.0", "PX_PER_UNIT: f64 = 100.0"],
            )?;
            let turned = lines("transform", "", '+');
            has(
                &turned,
                &[
                    "inline int miosOutputMap(int wlTransform) {\n    return wlTransform & 7;\n}",
                    "uprightSnapshot",
                    "m_transformedSize",
                    "uOutTransform",
                    "int outputTransform",
                ],
            )?;
            lacks(&turned, &["getenv"])
        },
    ),
    ("stills hide the crosshair and draw over the bars", || {
        let stage = |when: &str| format!("{when} ? RENDER_POST_WINDOWS : RENDER_LAST_MOMENT");
        let added = lines("stills", "", '+');
        let ungated = added.replace("setCrosshairVisible(!g_cfgStills", "");
        lacks(&ungated, &["setCrosshairVisible("])?;
        has(
            &added,
            &[
                &stage("g_cfgUnderLayers && !g_cfgStills"),
                "setCrosshairVisible(!g_cfgStills && !pointerFree())",
                "setCrosshairVisible(!g_cfgStills)",
            ],
        )?;
        // Without the patch nothing hides them.
        has(
            &lines("stills", "", '-'),
            &[
                &stage("g_cfgUnderLayers"),
                "setCrosshairVisible(!pointerFree())",
                "setCrosshairVisible(true)",
            ],
        )
    }),
    (
        "windows enter the room as one flat group, scaled together",
        || {
            has(&lines("enter-morph-scale", "src/main.cpp", '+'), &[
            "const float D1       = baseDist / groupS;",
            "const float m      = (D1 + delta) / D1;",
            "const float S      = configWindowScale() * m;",
            "MW.roomPose.scaleMul = m;",
            "static_cast<double>(g_cfgSpawnWidth) / maxW, static_cast<double>(g_cfgSpawnHeight) / maxH), 0.2, 1.0)",
            // A window nobody moved goes back to exactly its 2D box.
            "MW.box2D = viewMorphLocalBox(MON, SAVE.box);",
        ])?;
            // Stepping every window back without scaling it broke the tiling.
            has(
                &lines("enter-morph-scale", "src/main.cpp", '-'),
                &[
                    "static_cast<float>(layerIndex) * STEP_Z",
                    "MW.roomPose.scaleMul = 1.0f;",
                ],
            )
        },
    ),
    ("windows of the room are split without slivers", || {
        has(
            &lines("crt", "src/Render/GLScene.cpp", '+'),
            &[
                "dedupeVerts(front.verts);",
                "dedupeVerts(back.verts);",
                "if (polys[index].glassWall) continue;",
                "if (p.owner == splitterOwner) {",
            ],
        )?;
        // The build runs these on the real splitter.
        has(
            &lines("crt", "tests/mios-bsp-regression.cpp", '+'),
            &[
                "bspSplitPoly(polyWithNearDupe",
                "wallQuad.glassWall = true;",
                "require(faceFragments == 1);",
            ],
        )?;
        has(
            &lines("glass", "CMakeLists.txt", '+'),
            &["add_test(NAME mios-bsp-regression"],
        )?;
        has(
            text("tools/native/mios-gen/src/render.rs"),
            &["\"ctest\"", "\"--no-tests=error\""],
        )?;
        assert!(
            regex::Regex::new(r"g_cfgWindowDepth\s+= 0\.008f;")?.is_match(&lines(
                "crt",
                "src/main.cpp",
                '+'
            ))
        );
        Ok(())
    }),
    (
        "the dock capture glow keeps its lease, orbit and layer rules",
        || {
            if !installed("g++") || !installed("git") {
                return skip("needs g++ and git");
            }
            let dir = tempfile::tempdir()?;
            let (header, test) = (
                "src/Input/DockCaptureFeedback.hpp",
                "tests/mios-dock-capture-feedback.cpp",
            );
            run("git")
                .dir(dir.path())
                .args(["apply", "--include", header, "--include", test])
                .args([repo().join(path("dock-capture"))])
                .ok()?;
            let good = std::fs::read_to_string(dir.path().join(header))?;
            let try_with = |code: &str| {
                write(&dir.path().join(header), code);
                run("g++")
                    .dir(dir.path())
                    .args(["-std=c++20", "-o", "check", test])
                    .ok()?;
                run(dir.path().join("check")).done()
            };
            let done = try_with(&good)?;
            assert_eq!(done.code, 0, "{}", done.err);
            for (rule, broken, why) in [
                (
                    "active && now<deadline",
                    "active && now<=deadline",
                    "deadline exclusive",
                ),
                (
                    "output==roomOutput && roomVisible",
                    "roomVisible",
                    "foreign output preserved",
                ),
            ] {
                assert_eq!(good.matches(rule).count(), 1, "{rule}");
                let done = try_with(&good.replace(rule, broken))?;
                assert!(done.code != 0 && done.err.contains(why), "{why}: {done:?}");
            }
            Ok(())
        },
    ),
    (
        "the dock capture glow is drawn by the room, not over it",
        || {
            let main = lines("dock-capture", "src/main.cpp", '+');
            has(
                &main,
                &[
                    "1.f+g_dockCaptureFeedback.orbitPhase(now)",
                    "g_dockCaptureFeedback.colorAt(now)",
                    "g_dockCaptureFeedback.expire",
                    "syncDockCaptureLayerFactors(mon)",
                    "MiosDockCapture::suppressFlatLayer(",
                    "layer->m_monitor.lock()!=mon",
                    "PHLLSREF layer",
                    "clearDockCaptureLayerFactors()",
                    "MiosDockCapture::removeFactor(layer->alpha().all(),item.factor)",
                    "g_dockCapturePainted || visibleWindow",
                    "lua_rawget(L,1)",
                ],
            )?;
            // Hiding the flat layer must neither fight its own fade nor hook the compositor.
            lacks(&main, &["setValueAndWarp", "createFunctionHook"])?;
            assert!(regex::Regex::new(r"g_dockCaptureFeedback\.clear\(\);\n\s*if \(g_dockCapturePainted\) damageCurrentMonitor")?.is_match(&main));
            // A plain "off" is accepted before the style is checked.
            assert!(main.find("if (!active)").unwrap() < main.find("field(\"width_px\")").unwrap());
            has(
                &lines("dock-capture", "src/HyprlandCompat/WindowsCompat.cpp", '+'),
                &["LS->m_namespace==\"mios-dock-capture-glow\""],
            )?;

            let scene = lines("dock-capture", "src/Render/GLScene.cpp", '+');
            has(
                &scene,
                &[
                    "miosDockCaptureHalo(vUV)",
                    "MiosDockCapture::exteriorQuad",
                    "WORLD(c.x-.5f,.5f-c.y,0.f)-offset",
                    "polys.push_back(std::move(S.halo))",
                    "slab.halo.glassFace=false",
                    "front.dockCaptureBloom = back.dockCaptureBloom",
                    "front.dockCaptureOpacity = back.dockCaptureOpacity",
                    "front.dockCaptureGlow = back.dockCaptureGlow = poly.dockCaptureGlow",
                    "ordered[j].dockCaptureGlow == ordered[i].dockCaptureGlow",
                    "getCornerSDF(edgeCoord)",
                    "atan(edge.x,-edge.y)",
                    "dot(edge,edge)>0.00000001",
                    "min(orbit,1.0-orbit)",
                    "smoothstep(0.0,innerFade,sd)",
                    "smoothstep(innerFade,bloom,sd)",
                    "clamp(uDockCaptureOpacity,0.0,0.35)",
                    "uDockCaptureColor.a*uColor.a",
                ],
            )?;
            lacks(&scene, &["glDisable(GL_DEPTH_TEST)", "projectedBounds"])?;
            assert!(
                scene
                    .matches("glUniform2f(m_dockCaptureGlow,0.f,0.f)")
                    .count()
                    >= 5,
                "it leaks into other draws"
            );

            // The build runs the shader's own source and the rules above.
            has(
                &lines("dock-capture", "CMakeLists.txt", '+'),
                &[
                    "add_test(NAME mios-dock-capture-feedback",
                    "TIMEOUT 5",
                    "MIOS_GL_SCENE_SOURCE=",
                ],
            )?;
            has(
                &lines("dock-capture", "tests/mios-bsp-regression.cpp", '+'),
                &[
                    "materialText.find(marker)",
                    "compileShader(GL_FRAGMENT_SHADER,materialShader.c_str())",
                    "require(capturePixel(-25.f/640.f,.5f)[3]==0);",
                    "require(capturePixel(.5f,.5f)[3]==0);",
                ],
            )
        },
    ),
];
