// AI-hint: Tests of the 3D room: the Hypr3D patch stack and its order, window opening at its flat size, stills, the dock capture glow.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/hyprland/patches, tools/native/mios-gen/src/hypr3d_spawn.rs
use super::live::{needs, Fallible};
use crate::support::*;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeSet;

const SSOT: &str = "usr/share/mios/mios.toml";

/// A setting of the room by its path below desktop.hyprland.hypr3d.
pub fn hypr3d(path: &[&str]) -> &'static toml::Value {
    setting(&[&["desktop", "hyprland", "hypr3d"], path].concat())
}
/// The room's patches in the order they are applied.
pub fn patches() -> Vec<&'static str> {
    let all = hypr3d(&["patches"]).as_array().unwrap().iter();
    all.map(|patch| patch.as_str().unwrap()).collect()
}
pub fn path(name: &str) -> String {
    format!("usr/share/mios/hyprland/patches/hypr3d-mios-{name}.patch")
}
/// The source files a patch changes, each name followed by its part of the patch.
fn parts(name: &str) -> impl Iterator<Item = &'static str> {
    text(&path(name)).split("diff --git a/").skip(1)
}
/// The names of the source files a patch changes.
pub fn changed(name: &str) -> Vec<&'static str> {
    let names = parts(name).map(|part| part.split(' ').next().unwrap());
    names.collect()
}
/// The lines a patch adds ('+') or removes ('-') in one source file, or in all of them for "".
pub fn lines(name: &str, file: &str, sign: char) -> String {
    let parts = parts(name).filter(|part| part.starts_with(file));
    let lines = parts.flat_map(|part| part.lines().filter_map(|line| line.strip_prefix(sign)));
    let header = format!("{sign}{sign}");
    let lines = lines.filter(|line| !line.starts_with(&header));
    let found: String = lines.map(|line| format!("{line}\n")).collect();
    assert!(!found.is_empty(), "{name}: nothing for {sign} {file}");
    found
}

/// An output: name, width, height, scale, transform, mobile.
type Output = (&'static str, u32, u32, f64, u8, bool);
const LANDSCAPE: Output = ("landscape", 1920, 1080, 1.0, 0, false);

/// `mios-gen hyprland-3d-spawn` on these outputs with these settings.
fn plan(settings: &str, outputs: &[Output], args: &[&str]) -> Fallible<Done> {
    let dir = tempfile::tempdir()?;
    let at = |name: &str| dir.path().join(name);
    let (mut monitors, mut mobile) = (Vec::new(), json!({}));
    for (name, width, height, scale, transform, phone) in outputs {
        monitors.push(
            json!({"name": name, "width": width, "height": height, "scale": scale,
            "transform": transform, "reserved": [0, 44, 0, 72], "physicalWidth": 0,
            "physicalHeight": 0, "focused": false}),
        );
        mobile[*name] = json!({ "mobile": phone });
    }
    write(&at("mios.toml"), settings);
    write(&at("monitors.json"), &json!(monitors).to_string());
    write(
        &at("mobile.json"),
        &json!({ "outputs": mobile }).to_string(),
    );
    let gen = native("mios-gen").args(["hyprland-3d-spawn", "--monitors"]);
    let gen = gen.args([at("monitors.json")]);
    let gen = gen.args(["--mobile".into(), at("mobile.json")]).args(args);
    gen.env("MIOS_VENDOR_TOML", at("mios.toml"))
        .env("MIOS_HOST_TOML", at("no-host.toml"))
        .env("MIOS_USER_TOML", at("no-user.toml"))
        .env("XDG_RUNTIME_DIR", dir.path())
        .done()
}
fn planned(outputs: &[Output], args: &[&str]) -> Fallible<Vec<Value>> {
    let done = plan(text(SSOT), outputs, args)?;
    assert_eq!(done.code, 0, "{done:?}");
    let mut plan: Value = serde_json::from_str(&done.out)?;
    Ok(serde_json::from_value(plan["outputs"].take())?)
}

pub const CASES: &[Case] = &[
    ("room patches apply in the order they were made", || {
        let patches = patches();
        let at = |name: &str| {
            let found = patches.iter().position(|patch| *patch == path(name));
            found.unwrap_or_else(|| panic!("{name} is not applied"))
        };
        patches
            .iter()
            .for_each(|patch| assert!(!text(patch).is_empty()));
        let once: BTreeSet<_> = patches.iter().collect();
        assert_eq!(once.len(), patches.len(), "a patch is listed twice");
        assert_eq!(at("glass"), 0);
        assert!(at("render-quality") < at("ssaa") && at("ssaa") < at("stills"));
        // Each of these is made on top of the one before it.
        for run in [
            "stills edge-quality frame-rate retina-spawn transform crt hud-cursor",
            // The scope wraps the captures every earlier patch built; the filter only changes the final draw.
            "pip-theatre glass-snapshot-scope resample",
        ] {
            let run: Vec<&str> = run.split(' ').collect();
            for pair in run.windows(2) {
                assert_eq!(at(pair[0]) + 1, at(pair[1]), "{pair:?}");
            }
        }
        assert_eq!(at("resample"), patches.len() - 1);
        // The held upstream revision is reviewed for the compositor the image builds.
        let hold = |key: &str| hypr3d(&["compatibility", key]).as_str().unwrap();
        let built = setting(&["desktop", "hyprland", "hyprglass", "hyprland_version"]);
        assert_eq!(built.as_str(), Some(hold("hyprland_version")));
        let revision = hold("revision");
        assert!(revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(!hold("reason").trim().is_empty());
        Ok(())
    }),
    ("the room opens windows at their flat size", || {
        // Each output with its window scale at a reading distance of 0.65 m, the box a window opens in and the
        // box a large one is resized to.
        type Row = (Output, f64, [i64; 2], [f64; 2], &'static str);
        let outputs = r#"[
            [["landscape", 1920, 1080, 1.0, 0, false], 0.076684, [960, 692], [1904, 948], "landscape"],
            [["portrait", 1920, 1080, 1.0, 1, false], 0.043135, [680, 932], [1064, 1788], "portrait"],
            [["qhd", 2560, 1440, 1.25, 0, false], 0.071892, [960, 692], [2032, 1020], "landscape"],
            [["phone", 1170, 2532, 3.0, 0, true], 0.098127, [374, 712], [374, 712], "portrait"]]"#;
        let outputs: Vec<Row> = serde_json::from_str(outputs)?;
        let args = "--render-scale 2 --window 160x120 --window 2400x1900";
        let args: Vec<&str> = args.split(' ').collect();
        let rows = planned(&outputs.iter().map(|row| row.0).collect::<Vec<_>>(), &args)?;
        let distance = hypr3d(&["spawn", "reading_distance_m"]).as_float().unwrap();
        assert_eq!(rows.len(), outputs.len());
        for (row, (output, scale, spawn, fit, orientation)) in rows.iter().zip(outputs) {
            let near = |value: &Value, want: f64, by: f64| {
                let value = value.as_f64().unwrap();
                let name = output.0;
                assert!((value - want).abs() <= by, "{name}: {value}, not {want}");
            };
            near(&row["window_scale"], scale * distance / 0.65, 2e-6);
            near(&row["magnification"], 1.0, 1e-6);
            near(&row["min_magnification"], 10.0 / 12.0, 1e-4);
            assert_eq!(row["spawn_box"], json!(spawn));
            assert_eq!(row["fit_box"], json!(fit));
            assert_eq!(row["orientation"], orientation);
            assert_eq!(row["mobile"], output.5);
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
            let size = &row["plugin_keys"]["spawn_size"];
            assert_eq!(*size, json!({"x": spawn[0], "y": spawn[1]}));
        }
        // The published mobile verdict alone changes the box.
        let mut phone = LANDSCAPE;
        phone.5 = true;
        let phone = planned(&[phone], &["--output", phone.0])?;
        assert_eq!(phone[0]["spawn_box"], json!([1904, 948]));
        Ok(())
    }),
    ("the room refuses bad settings and arguments", || {
        let refused = |settings: &str, outputs: &[Output], args: &[&str], why: &str| {
            let done = plan(settings, outputs, args).unwrap();
            assert!(done.code == 2 && done.err.contains(why), "{why}: {done:?}");
        };
        for (args, why) in [
            (["--window", "12"], "--window"),
            (["--render-scale", "9"], "--render-scale"),
            (["--output", "NOPE"], "NOPE"),
        ] {
            refused(text(SSOT), &[LANDSCAPE], &args, why);
        }
        refused(text(SSOT), &[], &[], "no outputs");
        let shipped = "criterion = \"retina\"";
        assert_eq!(text(SSOT).matches(shipped).count(), 1);
        for (criterion, why) in [("fixed", "off"), ("crisp", "spawn.criterion")] {
            let changed = format!("criterion = \"{criterion}\"");
            let changed = text(SSOT).replace(shipped, &changed);
            refused(&changed, &[LANDSCAPE], &[], why);
        }
        Ok(())
    }),
    ("the plugin reads every room setting MiOS sends", || {
        let rows = planned(&[LANDSCAPE], &[])?;
        let sent = rows[0]["plugin_keys"].as_object().unwrap();
        let margin = setting(&["theme", "shell", "edge_margin_px"]).as_integer();
        for (key, value) in [
            ("pixel_exact", json!(true)),
            ("fit", json!("resize")),
            ("fit_margin", json!(margin.unwrap())),
            ("eyeline_offset", json!(0.04)),
            ("tilt_angle_deg", json!(12.0)),
            ("open_effect_3d", json!("magic-lamp")),
            ("close_effect_3d", json!("glass-dissolve")),
        ] {
            let same_number = value.is_number() && sent[key].as_f64() == value.as_f64();
            assert!(sent[key] == value || same_number, "{key}: {}", sent[key]);
        }
        let patches = files(r"/patches/hypr3d-mios-.*\.patch$").into_iter();
        let patches: String = patches.map(text).collect();
        let reads = |key: &str| {
            let read = format!(r#"(?m)^\+.*SET_[A-Z]+\(\w+,\s*"{key}""#);
            Regex::new(&read).unwrap().is_match(&patches)
        };
        let config = ["render", "windows"].map(|t| hypr3d(&["config", t]).as_table().unwrap());
        // Unpatched Hypr3D reads these three itself.
        let upstream = ["window_scale", "spawn_distance", "spawn_size"];
        for key in sent
            .keys()
            .chain(config.iter().flat_map(|table| table.keys()))
        {
            let read = upstream.contains(&key.as_str()) || reads(key);
            assert!(read, "nothing reads {key}");
        }
        assert!(!reads("no_such_key"));
        // The plan sets the scale per output, so a fixed one must not come back.
        assert!(!config[1].contains_key("window_scale"));
        assert_eq!(config[0]["texel_sharp"].as_bool(), Some(true));
        // Normal use keeps the crosshair and bars.
        assert_eq!(config[0]["stills"].as_bool(), Some(false));
        Ok(())
    }),
    ("the opening and rotation patches stay apart", || {
        let scene = [
            "src/Render/GLScene.cpp",
            "src/Render/GLScene.hpp",
            "src/main.cpp",
        ];
        assert_eq!(changed("retina-spawn"), scene);
        let capture = "src/HyprlandCompat/WindowCapture.cpp";
        assert_eq!(changed("transform"), [&[capture], &scene[..]].concat());
        // One glass look, and the frame rates belong to the frame-rate patch.
        let theirs = "hgEdgePass hgMaterial frostGlassCopy uGlassBackground max_fps glass_fps live_fps glassDue";
        let theirs: Vec<&str> = theirs.split(' ').collect();
        for name in ["retina-spawn", "transform"] {
            lacks(&lines(name, "", '-'), &theirs).map_err(|e| format!("{name}: {e}"))?;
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
    }),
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
    ("windows enter the room as one flat group", || {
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
    }),
    ("windows keep their size when the room opens", || {
        // The last word on the group's scale: no window shrinks to the box a new one opens in, and a size the room
        // remembers does not replace the one the window has now, tiled or floating.
        let added = lines("glass-snapshot-scope", "src/main.cpp", '+');
        has(
            &added,
            &[
                "constexpr float groupS = 1.0f;",
                "MW.roomPose.box = MW.boxRoom;",
                "const float m      = (D1 + delta) / reference;",
            ],
        )?;
        let live = super::part(&added, "const bool liveClient =", ";");
        has(live, &["!info.isLayer && !info.attached"])?;
        lacks(live, &["floating"])
    }),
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
        let depth = Regex::new(r"g_cfgWindowDepth\s+= 0\.008f;")?;
        assert!(depth.is_match(&lines("crt", "src/main.cpp", '+')));
        Ok(())
    }),
    ("the dock capture glow keeps its own rules", || {
        needs(&["g++", "git"])?;
        let dir = tempfile::tempdir()?;
        let header = "src/Input/DockCaptureFeedback.hpp";
        let test = "tests/mios-dock-capture-feedback.cpp";
        let git = run("git")
            .dir(dir.path())
            .args(["apply", "--include", header]);
        let git = git.args(["--include", test]);
        git.args([repo().join(path("glass-snapshot-scope"))]).ok()?;
        let shipped = std::fs::read_to_string(dir.path().join(header))?;
        // As shipped, then with each of two rules broken: the lease and the orbit's output.
        for (rule, broken, why) in [
            ("", "", ""),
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
            if !rule.is_empty() {
                assert_eq!(shipped.matches(rule).count(), 1, "{rule}");
            }
            write(&dir.path().join(header), &shipped.replacen(rule, broken, 1));
            let build = run("g++").dir(dir.path());
            build.args(["-std=c++20", "-o", "check", test]).ok()?;
            let done = run(dir.path().join("check")).done()?;
            let right = (done.code == 0) == rule.is_empty() && done.err.contains(why);
            assert!(right, "{why}: {done:?}");
        }
        Ok(())
    }),
    ("the dock capture glow is drawn by the room", || {
        let main = lines("glass-snapshot-scope", "src/main.cpp", '+');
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
        let cleared = Regex::new(
            r"g_dockCaptureFeedback\.clear\(\);\n\s*if \(g_dockCapturePainted\) damageCurrentMonitor",
        )?;
        assert!(cleared.is_match(&main));
        // A plain "off" is accepted before the style is checked.
        assert!(main.find("if (!active)").unwrap() < main.find("field(\"width_px\")").unwrap());
        has(
            &lines(
                "glass-snapshot-scope",
                "src/HyprlandCompat/WindowsCompat.cpp",
                '+',
            ),
            &["LS->m_namespace==\"mios-dock-capture-glow\""],
        )?;

        let scene = lines("glass-snapshot-scope", "src/Render/GLScene.cpp", '+');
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
        // Or it leaks into other draws.
        let off = "glUniform2f(m_dockCaptureGlow,0.f,0.f)";
        assert!(scene.matches(off).count() >= 5);

        // The build runs the shader's own source and the rules above.
        has(
            &lines("glass-snapshot-scope", "CMakeLists.txt", '+'),
            &[
                "add_test(NAME mios-dock-capture-feedback",
                "TIMEOUT 5",
                "MIOS_GL_SCENE_SOURCE=",
            ],
        )?;
        has(
            &lines("glass-snapshot-scope", "tests/mios-bsp-regression.cpp", '+'),
            &[
                "materialText.find(marker)",
                "compileShader(GL_FRAGMENT_SHADER,materialShader.c_str())",
                "require(capturePixel(-25.f/640.f,.5f)[3]==0);",
                "require(capturePixel(.5f,.5f)[3]==0);",
            ],
        )
    }),
];
