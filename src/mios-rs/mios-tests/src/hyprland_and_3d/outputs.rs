// AI-hint: Tests of the compositor patches for screens and sizes: colour depth, an unplugged HDR screen, the filter for windows drawn at another size, the text size of X11 apps, and the pixels of a nested session.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/hyprland/patches, usr/share/mios/hyprland/resampler/resample.glsl, usr/share/mios/hyprland/hyprland.lua, tools/native/mios-displays/src/model.rs
use super::{
    glass::patch,
    live::{needs, Fallible},
    part,
};
use crate::support::*;
use regex::Regex;

/// The lines a patch adds to all its files.
fn added(name: &str) -> String {
    let lines = patch(name)
        .lines()
        .filter(|line| !line.starts_with("+++"))
        .filter_map(|line| line.strip_prefix('+'));
    lines.map(|line| format!("{line}\n")).collect()
}
/// What `pattern` matches in the code: its group if it has one.
fn piece<'a>(pattern: &str, code: &'a str) -> Fallible<&'a str> {
    let found = Regex::new(&format!("(?ms){pattern}"))?.captures(code);
    let found = found.ok_or_else(|| format!("nothing matches {pattern}"))?;
    Ok(found.get(1).or(found.get(0)).unwrap().as_str())
}
/// The exit code of a C++ program.
fn exit_of(code: &str) -> Fallible<i32> {
    needs(&["g++"])?;
    let dir = tempfile::tempdir()?;
    write(&dir.path().join("t.cpp"), code);
    let compile = run("g++").args("-std=c++20 -O0 -o t t.cpp".split(' '));
    compile.dir(dir.path()).ok()?;
    Ok(run(dir.path().join("t")).done()?.code)
}
/// The program's assertions hold.
fn holds(code: &str) -> Check {
    assert_eq!(exit_of(code)?, 0, "{code}");
    Ok(())
}

const MAIN_OF_DEPTH: &str = r#"
int main() {
    for (int64_t d : {10, 12, 16}) { setBitdepth(d); assert(m_maxBpc == d && m_enable10bit); }
    for (int64_t d : {-1, 0, 8, 11, 14, 268}) { setBitdepth(d); assert(m_maxBpc == 8 && !m_enable10bit); }
}
"#;

const MAIN_OF_UNPLUGGED: &str = r#"
int main() {
    m_output = std::make_shared<Output>(Output{{true, Meta{true}}});
    if (!wide() || !hdr()) return 1;
    m_output->parsedEDID.hdrMetadata.reset();
    if (hdr()) return 2;
    m_output.reset();
    return wide() || hdr() ? 3 : 0;
}
"#;

const MAIN_OF_COVERING: &str = r#"
int main() {
    for (double px : {224, 240, 320, 480, 576, 640, 720, 768, 1024, 1080, 1200, 1440, 1920, 2160, 2560, 3440, 3840, 4320, 7680})
        for (int k = 40; k <= 480; ++k) {
            const float scale = k / 120.0; // as CMonitor::m_scale
            const double n = coveringSize({px / scale, 1}).x;
            assert(n == std::floor(n) && n * scale > px - 0.05 && (n - 1) * scale < px);
            if (int(px) * 120 % k == 0)
                assert(n == px * 120 / k); // a whole logical size stays what it was
        }
}
"#;

const MAIN_OF_REACH: &str = r#"
int main() {
    assert(!differs({2560, 1440}, {2560, 1440}));
    assert(!differs({1706.6, 960}, {1707, 960}));
    assert(differs({1707, 960}, {2560, 1440}));
    assert(differs({3840, 2160}, {2560, 1440}));
    assert(!differs({0, 0}, {100, 100}));
    assert(!differs({1, 400}, {1, 200}));
    // four texels across, and the whole area once the picture shrinks
    assert(reach({1, 1}) == 2 && reach({1.5, 1.5}) == 3 && reach({0.5, 0.5}) == 2);
    assert(reach({1, 3}) == 4 && reach({400, 1}) == 16);
}
"#;

const MAIN_OF_TEXT: &str = r#"
    return resources;
}
int main() {
    assert(rewrite("", 144) == "Xft.dpi:\t144\n");
    assert(rewrite("", 0) == "");
    assert(rewrite("Xft.dpi:\t96\nXTerm*faceSize:\t11\n", 192) == "XTerm*faceSize:\t11\nXft.dpi:\t192\n");
    assert(rewrite("Xft.antialias:\t1\nXft.dpi: 120", 128) == "Xft.antialias:\t1\nXft.dpi:\t128\n");
    assert(rewrite("Xcursor.size: 24", 97) == "Xcursor.size: 24\nXft.dpi:\t97\n");
    assert(rewrite("Xft.dpi:\t144\na: b\n", 0) == "a: b\n");
}
"#;

const STATE_OF_NESTED: &str = r#"
#include <algorithm>
#include <cassert>
#include <cmath>
#include <cstdint>
#include <initializer_list>
struct Vector2D {
    double x = 0, y = 0;
    bool operator==(const Vector2D& o) const = default;
    Vector2D operator*(double f) const { return {x * f, y * f}; }
    Vector2D operator/(double f) const { return {x / f, y / f}; }
    Vector2D round() const { return {std::round(x), std::round(y)}; }
};
struct Mode { Vector2D pixelSize; };
struct Modes { Mode m; Mode* front() { return &m; } } modes;
Vector2D physicalSize;
struct {
    bool viewport = false;
    Vector2D pendingSize;
    uint32_t scale120 = 120;
    struct { Vector2D pixels, logical; } mode, lastMode;
} waylandState;
"#;
const MAIN_OF_NESTED: &str = r#"
int main() {
    // without the protocols a pixel is a logical pixel, whatever the host's scale
    waylandState.pendingSize = {1281, 801};
    waylandState.scale120    = 180;
    updateMode();
    assert((modes.m.pixelSize == Vector2D{1281, 801}) && physicalSize == Vector2D{});
    assert((logicalSize({1281, 801}) == Vector2D{1281, 801}) && (logicalSize({640, 480}) == Vector2D{640, 480}));

    waylandState.viewport = true;
    for (uint32_t k : {40, 80, 120, 121, 150, 181, 240, 360, 480}) {
        for (Vector2D window : {Vector2D{1281, 801}, Vector2D{640, 480}, Vector2D{2559, 1439}, Vector2D{1, 1}}) {
            const Vector2D before = modes.m.pixelSize, place = waylandState.mode.logical;
            waylandState.scale120 = k, waylandState.pendingSize = window;
            updateMode();
            const Vector2D now = modes.m.pixelSize;
            assert(now.x >= 1 && now.y >= 1 && std::abs(now.x - std::max(1.0, window.x * k / 120)) <= 0.5);
            assert(logicalSize(now) == window); // the window exactly, never a pixel less
            if (!(before == now))
                assert(logicalSize(before) == place); // a frame drawn before the change keeps its place
        }
    }
    // a mode the session chose itself
    waylandState.scale120 = 180, waylandState.pendingSize = {1280, 800};
    updateMode();
    assert((logicalSize({960, 600}) == Vector2D{640, 400}));
    assert(std::abs(physicalSize.x - 338.67) < 0.01);
}
"#;

pub const CASES: &[Case] = &[
    (
        "a screen gets 12 or 16 bits per colour, else 10 or 8",
        || {
            let code = added("hyprland-deep-color");
            let steps = [
                "trySetFormat(formats16bit)",
                "setMaxBpc(10)",
                "trySetFormat(formats10bit)",
                "setMaxBpc(8)",
            ];
            let at: Vec<_> = steps.iter().map(|step| code.find(step)).collect();
            assert!(at.iter().all(Option::is_some) && at.is_sorted(), "{at:?}");
            // Plugins are built against this struct: the field uses padding and moves nothing.
            let patch = patch("hyprland-deep-color");
            let rule = part(patch, "MonitorRule.hpp\n", "diff --git");
            piece(r"m_sdrEotf[^\n]*\n\+\s+uint8_t\s+m_maxBpc", rule)?;
            // A format without a name prints as "Invalid", which reads as 8 bits and undoes the choice.
            let names = "diff --git a/src/ipc/s1/Commands.cpp";
            let names = patch.split_once(names).unwrap().1;
            let names = names.split("diff --git").next().unwrap();
            for name in ["XBGR16161616", "XRGB16161616"] {
                let case = format!("+        case DRM_FORMAT_{name}: return \"{name}\";");
                has(names, &[&case])?;
                let reader = text("tools/native/mios-displays/src/model.rs");
                has(reader, &[&format!("\"{name}\"")])?;
            }
            let set = piece(r"void CMonitorRule::setBitdepth.*?\n\}", &code)?;
            let set = set.replace("CMonitorRule::", "");
            holds(&format!(
                "#include <cassert>\n#include <cstdint>\n#include <initializer_list>\n\
             int m_maxBpc; bool m_enable10bit;\n{set}{MAIN_OF_DEPTH}"
            ))
        },
    ),
    (
        "an unplugged screen has no HDR, and asking it is safe",
        || {
            let patch = patch("hyprland-auto-hdr-disconnect");
            let first = "\n+    if (!m_output || !*PAUTOHDR || !supportsHDR()";
            has(patch, &[first])?;
            // The two answers after the patch, and before it.
            let code = |sign: char| -> Fallible<String> {
                let lines = patch.lines().filter_map(|line| line.strip_prefix(sign));
                let answers = lines.filter_map(|line| line.split_once("default: return "));
                let answers: Vec<_> = answers.map(|(_, answer)| answer).collect();
                let [wide, hdr] = answers[..] else {
                    return Err(format!("{sign}: {answers:?}").into());
                };
                Ok(format!(
                    "#include <memory>\n#include <optional>\n\
                 struct Meta {{ bool supportsPQ; }};\n\
                 struct Edid {{ bool supportsBT2020; std::optional<Meta> hdrMetadata; }};\n\
                 struct Output {{ Edid parsedEDID; }};\n\
                 std::shared_ptr<Output> m_output;\n\
                 __attribute__((noinline)) bool wide() {{ return {wide} }}\n\
                 __attribute__((noinline)) bool hdr() {{ return {hdr} }}\n{MAIN_OF_UNPLUGGED}"
                ))
            };
            holds(&code('+')?)?;
            assert_ne!(exit_of(&code('-')?)?, 0, "the old code did not crash");
            Ok(())
        },
    ),
    ("one shader filters windows drawn at another size", || {
        let code = added("hyprland-mios-resample");
        let shader = text(piece(r#"ASSET\s*= "/([^"]+)""#, &code)?);
        has(shader, &[piece(r#"contains\("([^"]+)"\)"#, &code)?])?;
        let limit = piece(r"resampleStat\.st_size <= (\d+)", &code)?;
        assert!(shader.len() < limit.parse()?);
        let include = piece(r#"INCLUDE\s*= "([^"]+)""#, &code)?;
        has(&code, &[&format!("#include \"{include}\"")])?;
        let uniforms = super::found(r"(?m)^uniform \w+\s+(\w+);", &code);
        assert_eq!(uniforms.len(), 2, "{uniforms:?}");
        for name in uniforms {
            has(&code, &[&format!("uniform(\"{name}\")")])?;
        }
        has(
            &code,
            &[
                // The sixteen bits of the original type are all taken.
                "SH_FEAT_MIOS_RESAMPLE     = (1u << 16)",
                "using ShaderFeatureFlags = uint32_t;",
                "enum ePreparedFragmentShaderFeature : uint32_t {",
                "\"render:mios_resample\"",
                "registerEffect(\"render_scale\")",
            ],
        )?;
        // It builds on the patch for the glass shaders.
        let listed = setting(&["desktop", "hyprland", "compositor", "patches"]);
        let listed = listed.as_array().unwrap();
        let at = |name: &str| {
            let path = format!("{}/hyprland-{name}.patch", super::glass::PATCHES);
            listed.iter().position(|one| one.as_str() == Some(&path))
        };
        assert!(at("mios-resample") > at("shaderglass") && at("shaderglass").is_some());
        Ok(())
    }),
    (
        "an older compositor gets no setting and no rule for it",
        || {
            let lua = text("usr/share/mios/hyprland/hyprland.lua");
            let block = r"mios_state\.resample = pcall\(hl\.config, [^\n]*\nif mios_state\.resample then\n.*?\nend\n";
            let block = piece(block, lua)?;
            has(block, &[r#"["render"] = {["mios_resample"] = 2}"#])?;
            let canvases = setting(&["desktop", "hyprland", "resample", "canvases"]);
            let canvases = canvases.as_array().unwrap();
            assert_eq!(block.matches("render_scale").count(), canvases.len());
            assert_eq!(lua.matches("render_scale").count(), canvases.len());
            for canvas in canvases {
                // A full-screen window keeps the screen's own resolution.
                let full = canvas["match"].get("fullscreen");
                assert_eq!(full.and_then(|on| on.as_bool()), Some(false), "{canvas}");
            }
            Ok(())
        },
    ),
    ("the desktop covers the screen at every scale", || {
        let code = added("hyprland-mios-resample");
        let used = "m_size            = coveringSize(xfmd / m_scale);";
        assert_eq!(code.matches(used).count(), 2);
        let rule = piece(r"^static Vector2D coveringSize\(.*?^\}", &code)?;
        holds(&format!(
            "#include <cassert>\n#include <initializer_list>\n#include <cmath>\n\
             struct Vector2D {{ double x, y; }};\n{rule}{MAIN_OF_COVERING}"
        ))
    }),
    ("only a window of another size is filtered", || {
        let code = added("hyprland-mios-resample");
        let function = |name| piece(&format!(r"^    inline \S+ +{name}\(.*?^    \}}"), &code);
        let (differs, reach) = (function("differs")?, function("reach")?);
        holds(&format!(
            "#include <algorithm>\n#include <cassert>\n#include <cmath>\n\
             struct Vector2D {{ double x, y; }};\n{differs}\n{reach}{MAIN_OF_REACH}"
        ))
    }),
    ("X11 apps learn the text size, other resources stay", || {
        let code = added("hyprland-xwayland-text-size");
        // Declared once; called when Xwayland starts and when the screens change.
        assert_eq!(code.matches("updateTextSize();").count(), 3);
        has(&code, &["g_pXWayland->m_wm->updateTextSize();"])?;
        let native = [
            "desktop",
            "hyprland",
            "config",
            "xwayland",
            "force_zero_scaling",
        ];
        assert!(setting(&native).is_bool());
        let body =
            r"^    std::string      resources;\n.*?^        resources \+= std::format\([^\n]*\n";
        let body = piece(body, &code)?;
        holds(&format!(
            "#include <algorithm>\n#include <cassert>\n#include <format>\n#include <string>\n\
             #include <string_view>\n\
             std::string rewrite(std::string_view old, int DPI) {{\n{body}{MAIN_OF_TEXT}"
        ))
    }),
    (
        "a nested session draws the pixels its host asks for",
        || {
            let (name, code) = ("aquamarine-mios-density", added("aquamarine-mios-density"));
            for protocol in [
                r#""stable/viewporter" "viewporter""#,
                r#""staging/fractional-scale" "fractional-scale-v1""#,
            ] {
                has(&code, &[&format!("protocolnew({protocol} false)")])?;
            }
            let both =
                "if (backend->waylandState.viewporter && backend->waylandState.fractionalScale) {";
            has(&code, &[both])?;
            // Programs that use the library need no new generated header.
            let header = "diff --git a/include/aquamarine/backend/Wayland.hpp";
            let header = patch(name).split_once(header).unwrap().1;
            let header = header.split("diff --git").next().unwrap();
            lacks(header, &["+#include"])?;
            has(header, &["+class CCWpViewport;"])?;
            // A stored build does not outlive a changed patch.
            let from = setting(&["build", "bake_cache", "units", "hyprland", "inputs_from"]);
            let library = "desktop.hyprland.compositor.library_patches.aquamarine";
            assert!(from.as_array().unwrap().contains(&library.into()), "{from}");
            let canvases = setting(&["desktop", "hyprland", "resample", "canvases"]);
            let mut canvases = canvases.as_array().unwrap().iter();
            let nested =
                |canvas: &&toml::Value| canvas["match"]["class"].as_str() == Some("^aquamarine$");
            let scale = &canvases.find(nested).unwrap()["scale"];
            assert!(scale.as_float().unwrap() > 1.0, "{scale}");

            let mut program = STATE_OF_NESTED.to_string();
            for name in ["density", "logicalSize", "updateMode"] {
                let class = "Aquamarine::CWaylandOutput::";
                let function = piece(&format!(r"^\S+ {class}{name}\(.*?^\}}"), &code)?;
                let free = function.replace(class, "").replace(") const {", ") {");
                program += &format!("{free}\n");
            }
            holds(&(program + MAIN_OF_NESTED))
        },
    ),
];
