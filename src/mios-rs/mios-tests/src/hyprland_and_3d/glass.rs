// AI-hint: Tests of the window glass: the Hyprland, hyprglass, hyprbars and Hypr3D patches, their settings, touch routing and shaders.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/hyprland/patches, usr/share/mios/hyprland/shaders, tests/fixtures/touch_routes.cpp
use super::{live::needs, part};
use crate::support::*;
use regex::Regex;
use std::fs;
use toml::Value;

pub(super) const PATCHES: &str = "usr/share/mios/hyprland/patches";
pub(super) fn patch(name: &str) -> &'static str {
    text(&format!("{PATCHES}/{name}.patch"))
}
/// The code a patch leaves behind in one file: its added and context lines.
fn patched(patch: &str, file: &str) -> String {
    let (mut wanted, mut body, mut out) = (false, false, String::new());
    for line in patch.lines() {
        if let Some(path) = line.strip_prefix("+++ b/") {
            (wanted, body) = (path.split('\t').next() == Some(file), false);
        } else if line.starts_with("@@") {
            body = wanted;
        } else if let Some(code) = line.strip_prefix(['+', ' ']).filter(|_| body) {
            out += code;
            out.push('\n');
        }
    }
    out
}
/// The same with single spaces, and a line break only before a `}` that ends a function.
fn flat(code: &str) -> String {
    let lines = code.lines().filter(|line| !line.trim().is_empty());
    lines.fold(String::new(), |out, line| {
        let words = line.split_whitespace().collect::<Vec<_>>().join(" ");
        out + if line.starts_with('}') { "\n" } else { " " } + &words
    })
}
/// Checks a patch against lines of code that must follow each other. `== file` turns to a file, `@ text` to the
/// function that starts so, `! text` is code the rest of that function must not have.
fn follows(patch: &str, code: &str) -> Check {
    let (mut file, mut at) = (String::new(), 0..0);
    for line in code.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if let Some(path) = line.strip_prefix("== ") {
            file = flat(&patched(patch, path));
            at = 0..file.len();
        } else if let Some(start) = line.strip_prefix("@ ") {
            let from = file.find(start).ok_or(format!("no {start}"))? + start.len();
            at = from..file[from..].find("\n}").map_or(file.len(), |n| from + n);
        } else if let Some(text) = line.strip_prefix("! ") {
            lacks(&file[at.clone()], &[text])?;
        } else {
            let found = file[at.clone()].find(line);
            at.start += found.ok_or(format!("missing or out of order: {line}"))? + line.len();
        }
    }
    Ok(())
}
/// The rules accept the patch and refuse each copy with one replacement made.
pub(super) fn two_sided(good: &str, rules: &str, broken: &[(&str, &str)]) -> Check {
    follows(good, rules)?;
    for (from, to) in broken {
        let copy = good.replace(from, to);
        assert_ne!(copy, good, "nothing to break: {from}");
        assert!(follows(&copy, rules).is_err(), "accepted: {from} -> {to}");
    }
    Ok(())
}

/// Compiles a header that a patch adds together with a test program, which must pass.
pub(super) fn header_passes(patch: &str, header: &str, test: &str) -> Check {
    needs(&["c++"])?;
    let dir = tempfile::tempdir()?;
    let name = header.rsplit('/').next().unwrap();
    write(&dir.path().join(name), &patched(patch, header));
    let flags = "-std=c++23 -Wall -Wextra -Werror -o test -I .".split(' ');
    let compile = run("c++").args(flags).args([repo().join(test)]);
    compile.dir(dir.path()).ok()?;
    run(dir.path().join("test")).ok().map(drop)
}

// No filter by class, title, opacity or state may stand before the edge pass.
const EDGE: &str = r#"
    == src/main.cpp
    // MiOS: the edge pass, drawn over the window's content (MiosGlass.hpp) if (std::ranges::none_of(window->presentation().decorations(), [](const auto& decoration) { return decoration->getDisplayName() == "HyprGlassEdge"; })) { auto edge = makeShared<CGlassEdgeDecoration>(window);
    == src/MiosGlass.cpp
    DECORATION_LAYER_OVER
    @ void CGlassEdgeDecoration::draw(
    ! opaque()
    ! m_class
    ! isGlassEnabled()
    ! m_isFloating
    ! m_isX11
    if (!glass || !glass->edgeEnabled()) return;
    == src/GlassDecoration.hpp
    resolveEnabled() != EEnabledResolution::Disabled
    == src/Shaders.hpp
    if (shapeMode == 0 && hasMask)
    == src/Shaders.hpp
    if (shapeMode == 0 && cornerSdf > 0.0) discard;
    == src/Shaders.hpp
    edgePass == 1
    == src/Shaders.hpp
    fragColor = vec4(rgb, a) * k;
"#;

// The scope counts its depth, and every glass path but Hyprland's own snapshots heeds it.
const SCOPE: &str = r#"
    == src/MiosGlass.hpp
    void mios_hyprglass_snapshot_scope_v1(int enter);
    == src/MiosGlass.cpp
    @ extern "C" __attribute__((visibility("default"))) void mios_hyprglass_snapshot_scope_v1(int enter) {
    if (enter) ++RenderGuards::g_miosPluginSnapshotDepth;
    else if (RenderGuards::g_miosPluginSnapshotDepth > 0) --RenderGuards::g_miosPluginSnapshotDepth;
    @ void CGlassEdgeDecoration::draw(
    || RenderGuards::isPluginSnapshot(ctx)) return;
    @ int mios_hyprglass_draw_shape_v1(
    if (!ctx.active() || RenderGuards::isForeignRender(ctx) || RenderGuards::isPluginSnapshot(ctx)) return 0;
    == src/RenderGuards.hpp
    return ctx.m_renderingSnapshot && g_miosPluginSnapshotDepth > 0;
    == src/GlassDecoration.cpp
    if (RenderGuards::isForeignRender(ctx) || RenderGuards::isPluginSnapshot(ctx)) return;
    if (ctx.m_renderingCapture || RenderGuards::isPluginSnapshot(ctx) || (!cachedOnly && RenderGuards::isForeignRender(ctx))) return;
"#;
const SCOPE_USE: &str = r#"
    == src/HyprlandCompat/WindowCapture.cpp
    RTLD_NOLOAD
    dlsym(handle, "mios_hyprglass_snapshot_scope_v1")
    explicit CForeignSnapshotScope(
    : m_window(window) { hyprglassSnapshotScope(1);
    ~CForeignSnapshotScope() { hyprglassSnapshotScope(0);
"#;

// Rotated and oversized copies have the format of the window's snapshot, and a change of it replaces the texture.
const HDR_COPIES: &str = r#"
    == src/HyprlandCompat/WindowCapture.cpp
    out->alloc(W, H, isFp16(fb) ? DRM_FORMAT_ABGR16161616F : DRM_FORMAT_ABGR8888)
    == src/HyprlandCompat/WindowCapture.cpp
    bigFp16 != isFp16(fb)
    == src/HyprlandCompat/WindowCapture.cpp
    (fp16 ? GL_RGBA16F : GL_RGBA8)
    == src/HyprlandCompat/WindowCapture.cpp
    * (fp16 ? 8 : 4)
"#;

// A fullscreen window's tab takes input, also under MiOS' own bars; + and a drag leave fullscreen first; a click beside
// the tab is the client's; and a Hypr3D snapshot is left alone before anything is drawn.
const TAB: &str = r#"
    == hyprbars/barDeco.cpp
    @ bool CHyprBar::computeInset() {
    internal == Fullscreen::FSMODE_FULLSCREEN) return true;
    @ void CHyprBar::updateReveal(
    const bool INPUT = g_pGlobalState->config.barOverlay->value() && target > 0.F;
    m_bInputExtents = INPUT;
    @ uint64_t CHyprBar::getDecorationFlags() {
    return m_bInputExtents ? DECORATION_ALLOWS_MOUSE_INPUT : 0;
    == hyprbars/barDeco.cpp
    if (foundSurface && !(g_pGlobalState->config.barOverlay->value() && (foundSurface->m_namespace == "mios-appmenu" || foundSurface->m_namespace == "mios-topbar"))) return false;
    COORDS.y < -8.0 || COORDS.y > HEIGHT + 8.0) return;
    doButtonPress(BARPADDING, BARBUTTONPADDING, HEIGHT, COORDS, BUTTONSRIGHT, button)) {
    inPill = COORDS.x >= X0 - 8.0 && COORDS.x <= X1 + 8.0;
    if (!inPill) return;
    m_bDragPending = true;
    @ static void restoreWindowFloatBox(
    std::max(48.0, std::round((PMON->m_size.y - 532.0) * 0.5)), 960.0, 532.0};
    if (preMaxBox && preMaxBox->w >= 240.0 && preMaxBox->h >= 160.0
    target = *preMaxBox;
    Actions::resize(
    Actions::move(
    @ void CHyprBar::handleMovement() {
    if (fsMode != Fullscreen::FSMODE_NONE) { (void)Config::Actions::fullscreenWindow(fsMode, true, PWINDOW); restoreWindowFloatBox(PWINDOW, m_preMaxBox);
    beginDragTarget(PWINDOW->layoutTarget(), MBIND_MOVE);
    m_bDraggingThis = true;
    == hyprbars/barDeco.cpp
    b.icon == "+") {
    fsMode == Fullscreen::FSMODE_NONE && !isLargeFloat) m_preMaxBox = CBox{curPos, curSize};
    if (fsMode != Fullscreen::FSMODE_NONE) { (void)Config::Actions::fullscreenWindow(fsMode, true, PWINDOW); restoreWindowFloatBox(PWINDOW, m_preMaxBox); Desktop::windowState()->raise(PWINDOW);
    fullWindowFocus(PWINDOW
    } else if (button == BTN_RIGHT) { (void)Config::Actions::fullscreenWindow(Fullscreen::FSMODE_FULLSCREEN
    fullscreenWindow(Fullscreen::FSMODE_MAXIMIZED
    == hyprbars/barDeco.cpp
    void CHyprBar::renderPass(Render::CRenderContext& ctx, PHLMONITOR pMonitor, const float& a) {
    if (isForeignModifRender(ctx.m_data.renderModif)) return; const auto PWINDOW = m_pWindow.lock();
"#;
// hyprbars draws its tab and buttons through hyprglass.
const TAB_GLASS: &str = r#"
    == hyprbars/barDeco.cpp
    RTLD_NOLOAD
    == hyprbars/barDeco.cpp
    mios_hyprglass_draw_shape_v1
    == hyprbars/barDeco.cpp
    s.shape = 1
    == hyprbars/barDeco.cpp
    drawGlassButton(
    == hyprbars/barDeco.cpp
    hyprglassRelease(
"#;

const EVENTS: &str = "
    == src/render/Renderer.cpp
    surfaceDecorations().submitLayer
    == src/render/pass/Pass.cpp
    el->type() == EK_SURFACE
    surfaceDecorations().submitSurface
";
const EVENT_USE: &str = "
    == src/Globals.hpp
    ! createFunctionHook
    ! m_original
    ! findFunctionsByName
    == src/Diagnostics.cpp
    ! createFunctionHook
    ! m_original
    ! findFunctionsByName
    == src/main.cpp
    ! createFunctionHook
    ! m_original
    ! findFunctionsByName
    request.append(makeUnique<CGlassLayerPassElement>
    request.append(std::move(el))
    request.append(makeUnique<CGlassLayerCompositeElement>
    == src/main.cpp
    request.append(makeUnique<CGlassSubsurfacePassElement>
    request.append(std::move(el))
    request.append(makeUnique<CGlassSubsurfaceCompositeElement>
    == src/main.cpp
    events.layer.listen(decorateLayer)
    events.surface.listen(decorateSurface)
    == src/main.cpp
    layerDecoration.reset()
    == src/main.cpp
    surfaceDecoration.reset()
";

fn at<'a>(data: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(data, |here, key| here.get(key))
}
/// Every window, the controls tab and its buttons share one glass and the shell's own sizes.
fn one_glass(data: &Value) -> Check {
    for (path, want) in [
        ("desktop.hyprland.hyprglass.config.edge_pass", ">0"),
        ("desktop.hyprland.hyprglass.config.edge_pass_width", ">=0"),
        (
            "desktop.hyprland.hyprglass.config.skip_opaque_windows",
            "false",
        ),
        ("desktop.mobile.remote_effects.enabled", "false"),
        ("desktop.hyprland.hyprbars.config.button_glass", ">0"),
        (
            "desktop.hyprland.hyprbars.config.pill_alpha",
            "\"theme.shell.fill_opacity_pct\"",
        ),
        (
            "desktop.hyprland.hyprbars.config.bar_height",
            "\"theme.shell.top_height_px\"",
        ),
        ("theme.shell.top_height_px", "28"),
    ] {
        let found = at(data, path).map_or("nothing".into(), Value::to_string);
        let number: Option<f64> = found.parse().ok();
        let right = match want {
            ">0" => number.is_some_and(|n| n > 0.0),
            ">=0" => number.is_some_and(|n| n >= 0.0),
            _ => found == want,
        };
        if !right {
            return Err(format!("{path} is {found}, not {want}").into());
        }
    }
    let preset = at(data, "desktop.hyprland.hyprglass.config.default_preset");
    assert!(
        preset.is_some() && at(data, "desktop.hyprland.hyprbars.config.glass_preset") == preset
    );
    let other = Regex::new("hyprglass_(preset_|theme_|disabled)")?;
    match other.find(&data.to_string()) {
        Some(tag) => Err(format!("other glass for some windows: {}", tag.as_str()).into()),
        None => Ok(()),
    }
}

/// The rules windowshade's loader sets: a duration, and no line that closes a block before main ends.
fn shader(code: &str) -> Check {
    let main = Regex::new(r"\bvoid\s+main\s*\([^)]*\)\s*\{")?;
    let seconds = Regex::new(r"(?m)^\s*//\s*@duration\s+([0-9]+(?:\.[0-9]+)?)\s*$")?;
    let seconds = seconds.captures(code).ok_or("no @duration")?;
    if seconds[1].parse::<f64>()? <= 0.0 {
        return Err("@duration is zero".into());
    }
    let (mut depth, mut inside) = (0, false);
    for line in code.lines() {
        let (opened, closed) = (line.matches('{').count(), line.matches('}').count());
        if !inside && main.is_match(line) {
            assert_eq!(depth, 0, "a block is open before main");
            inside = true;
        } else if line.trim_start().starts_with('}') && (inside && depth > 1 || depth < closed) {
            return Err("early closing brace".into());
        }
        depth = (depth + opened).saturating_sub(closed);
        if inside && depth == 0 {
            return Ok(());
        }
    }
    Err("main is not closed".into())
}

pub const CASES: &[Case] = &[
    ("every window gets the glass edge, unfiltered", || {
        let hook = "+    if (std::ranges::none_of(window->presentation().decorations(),\n";
        let filtered = format!("+    if (window->m_class == \"spotify\") return;\n{hook}");
        let broken = [
            (hook, filtered.as_str()),
            ("!glass->edgeEnabled())", "window->opaque())"),
            ("glass->edgeEnabled()", "glass->isGlassEnabled()"),
            ("shapeMode == 0 && hasMask", "hasMask"),
            ("shapeMode == 0 && cornerSdf", "cornerSdf"),
        ];
        two_sided(patch("hyprglass-mios-glass"), EDGE, &broken)
    }),
    ("the settings give every window and tab one glass", || {
        let good = Value::Table(settings().clone());
        one_glass(&good)?;
        let rule = r#"[{ match = { class = "^(spotify)$" }, tag = "+hyprglass_preset_flat" }]"#;
        for (path, value) in [
            ("desktop.hyprland.hyprglass.config.edge_pass", "0"),
            ("desktop.mobile.remote_effects.enabled", "true"),
            ("desktop.hyprland.hyprbars.config.button_glass", "0"),
            ("desktop.hyprland.hyprbars.config.pill_alpha", "'x'"),
            ("desktop.hyprland.window_rules", rule),
        ] {
            let (mut data, mut keys) = (good.clone(), path.split('.'));
            let place = keys.try_fold(&mut data, |here, key| here.get_mut(key));
            *place.ok_or(path)? = toml::from_str::<Value>(&format!("v = {value}"))?["v"].clone();
            let why = one_glass(&data).expect_err(path).to_string();
            assert!(why.contains(path) || value == rule && why.contains("other glass"));
        }
        Ok(())
    }),
    ("hyprbars draws its tab through hyprglass", || {
        let glass = patch("hyprglass-mios-glass");
        let bars = patch("hyprbars-mios-overlay-tab");
        follows(bars, TAB_GLASS)?;
        let field = Regex::new(r"(?m)^\s+([\w*]+)\s+(\w+(?:\[\d\])?);")?;
        let fields = |code: String| -> Vec<String> {
            let body = part(&code, "struct SMiosGlassShapeV1 {", "};");
            let found = field.captures_iter(body);
            found.map(|f| format!("{} {}", &f[1], &f[2])).collect()
        };
        let ours = fields(patched(glass, "src/MiosGlass.hpp"));
        assert!(ours.contains(&"float radii[4]".into()), "{ours:?}");
        assert_eq!(fields(patched(bars, "hyprbars/barDeco.cpp")), ours);
        // Hyprland has per-corner radii itself now.
        lacks(glass, &["CornerRadii"])?;
        has(
            glass,
            &["{s->radii[0], s->radii[1], s->radii[2], s->radii[3]}"],
        )
    }),
    ("the controls tab works on a fullscreen window", || {
        let bars = patch("hyprbars-mios-overlay-tab");
        // `enabled` alone is true for every normal frame.
        has(bars, &["return modif.enabled && !modif.modifs.empty();"])?;
        let broken = [
            ("&& target > 0.F;", "&& target > 0.F && !m_bInset;"),
            (r#" || foundSurface->m_namespace == "mios-topbar""#, ""),
            ("if (fsMode != Fullscreen::FSMODE_NONE) {", "if (false) {"),
            ("m_bDragPending  = true;", ""),
            ("if (isForeignModifRender(ctx", "if (false && (ctx"),
        ];
        two_sided(bars, TAB, &broken)
    }),
    ("patches are listed once, in the order they need", || {
        for (part, order) in [
            (
                "compositor",
                "hyprland-screenshare-no-monitor hyprland-surface-decorations hyprland-touch-routing",
            ),
            ("hyprglass", "hyprglass-mios-glass hyprglass-surface-decorations"),
            ("hypr3d", "hypr3d-mios-pip-theatre hypr3d-mios-glass-snapshot-scope hypr3d-mios-resample"),
        ] {
            let listed = setting(&["desktop", "hyprland", part, "patches"]).as_array().unwrap();
            let listed: Vec<&str> = listed.iter().filter_map(Value::as_str).collect();
            let order: Vec<_> = order.split(' ').map(|p| format!("{PATCHES}/{p}.patch")).collect();
            let found: Vec<_> = listed.iter().filter(|p| order.iter().any(|o| o == *p)).collect();
            assert_eq!(found, order.iter().collect::<Vec<_>>());
            assert!(listed.iter().all(|p| repo().join(p).is_file()), "{listed:?}");
            // The scope wraps the captures every earlier patch built; the resampler only changes the final draw.
            let last = part != "hypr3d" || listed.iter().rev().take(3).eq(order.iter().rev());
            assert!(last, "{listed:?}");
        }
        Ok(())
    }),
    ("layer and popup glass uses the compositor's events", || {
        follows(patch("hyprland-surface-decorations"), EVENTS)?;
        follows(patch("hyprglass-surface-decorations"), EVENT_USE)
    }),
    ("only Hypr3D's window snapshots leave the glass out", || {
        follows(patch("hyprglass-mios-glass"), SCOPE)?;
        follows(patch("hypr3d-mios-glass-snapshot-scope"), SCOPE_USE)
    }),
    ("a copy of an HDR window keeps its light", || {
        // Measured on b550: 8 bits turn 3.0 into 1.0.
        follows(patch("hypr3d-mios-glass-snapshot-scope"), HDR_COPIES)
    }),
    (
        "light is bounded by the screen's peak, where 1.0 is 80 nits",
        || {
            // Colours outside sRGB are negative there, so the lower bound follows the peak.
            let of = |name: &str, file: &str| {
                let of_file = |part: &&str| part.starts_with(file);
                let part = patch(name).split("diff --git a/").find(of_file).unwrap();
                let added = part.lines().filter_map(|line| line.strip_prefix('+'));
                added.map(|line| format!("{line}\n")).collect::<String>()
            };
            let room = of("hypr3d-mios-glass-snapshot-scope", "src/main.cpp");
            has(&room, &["v.luminances.max) / v.getTFMaxLuminance()"])?;
            lacks(&room, &["/ v.luminances.reference"])?;
            let glass = of("hyprglass-adaptive-budget", "src/GlassRenderer.cpp");
            has(&glass, &["value.getTFMaxLuminance()"])?;
            // The blur and the glass program both get the limit.
            assert_eq!(glass.matches("hdrCeilingOf(ctx)").count(), 2);
            let shader = of("hyprglass-adaptive-budget", "src/Shaders.hpp");
            has(
                &shader,
                &[
                    "color = clamp(color, backdropFloor, backdropPeak);",
                    "hdrCeiling > 1.0 ? -hdrCeiling : 0.0",
                ],
            )?;
            assert_eq!(shader.matches("bounded(texture(").count(), 3);
            Ok(())
        },
    ),
    ("each finger's touch goes to the window it began on", || {
        let routing = patch("hyprland-touch-routing");
        for event in "target->m_events.unmap target->m_events.destroy e.device->m_events.destroy \
             PMONITOR->m_events.disconnect g_pSessionLockManager->m_events.lock \
             g_pSessionLockManager->m_events.unlock"
            .split(' ')
        {
            has(routing, &[&format!("{event}.listen(cancel)")])?;
        }
        let kept = [
            "seat->client() != route->client",
            "route->origin",
            "route->monitor.lock()",
            "sendTouchMotion(e.timeMs, route->id, local)",
        ];
        has(routing, &kept)?;
        header_passes(
            routing,
            "src/managers/input/TouchRoutes.hpp",
            "tests/fixtures/touch_routes.cpp",
        )
    }),
    ("the greeter's glass preview is off and only prints", || {
        assert_eq!(
            setting(&["desktop", "greeter", "compositor"]).as_str(),
            Some("cage")
        );
        let toml = "usr/share/mios/mios.toml";
        let top = tree(&[toml]);
        let preview = || {
            let print = native("mios-gen").args(["render-greeter-native-glass", "--root"]);
            print.args([top.path()])
        };
        preview().refused("not opted in")?;
        let on = "[desktop.greeter.native_hyprland]
enabled = true
card_namespace = \"mios-greeter-card\"
dock_namespace = \"mios-greeter-dock\"
background_namespace = \"mios-greeter-backdrop\"
";
        let whole = format!("{}\n{on}", text(toml));
        write(&top.path().join(toml), &whole);
        let told = preview().ok()?;
        has(
            &told,
            &[
                "REVIEW ONLY",
                "greeter_glass_config_calls_completed = false",
                "hg.layer(\"mios-greeter-card\")",
            ],
        )?;
        lacks(
            &told,
            &[
                "hl.exec_cmd",
                "hl.bind",
                "io.open",
                "systemctl",
                "GREETD_SOCK",
            ],
        )?;
        assert_eq!(fs::read_to_string(top.path().join(toml))?, whole);
        assert_eq!(fs::read_dir(top.path())?.count(), 1, "it wrote something");
        // It needs the patches that give layers their glass.
        let without = whole.replace("hyprglass-surface-decorations.patch", "x.patch");
        write(&top.path().join(toml), &without);
        preview().refused("paired compositor and Hyprglass surface-decoration source patches")?;
        let print = text("tools/native/mios-gen/src/greeter.rs");
        let print = part(print, "pub fn native_glass_review", "pub fn run");
        has(print, &["resolve_projection(root)"])?;
        lacks(print, &["exec_greeter", "write_atomic"])?;
        // The desktop's own glass stays as it was.
        let desktop = "hyprglass_lua(data, h, rate_policy.is_some(), GlassScope::Desktop)";
        has(text("tools/native/mios-gen/src/render.rs"), &[desktop])
    }),
    ("window animation shaders load", || {
        let shipped = files(r"^usr/share/mios/hyprland/shaders/.*\.glsl$");
        assert!(shipped.len() >= 8, "{shipped:?}");
        for path in shipped {
            shader(text(path)).map_err(|e| format!("{path}: {e}"))?;
        }
        shader("// @duration 0.3\nvoid main() {\n    c;\n}\n")?;
        for (bad, why) in [
            ("void main() {\n    c;\n}\n", "no @duration"),
            ("// @duration 0.0\nvoid main() {\n}\n", "zero"),
            ("// @duration -0.5\nvoid main() {\n}\n", "no @duration"),
            (
                "// @duration 1\nvoid main() {\n  if (a) {\n  }\n}\n",
                "early",
            ),
            ("// @duration 1\nvoid main() {\n  if (a) {\n}\n}\n", "early"),
            ("// @duration 1\nvoid main() {\n    c;\n", "not closed"),
            ("}\n// @duration 1\nvoid main() {\n}\n", "early"),
            ("// @duration 1\n}\nvoid main() {\n}\n", "early"),
        ] {
            has(&shader(bad).expect_err(bad).to_string(), &[why])?;
        }
        Ok(())
    }),
    ("the desktop session starts through MiOS' launcher", || {
        let conf = text("usr/share/mios/hyprland/hyprland.conf");
        for line in [
            r"render\s*\{[^}]*direct_scanout\s*=\s*1",
            r"(?m)^exec-once.*quickshell",
            r"(?m)^env = GTK_THEME,.*dark",
        ] {
            assert!(Regex::new(line)?.is_match(conf), "{line}");
        }
        let entry = text("usr/share/wayland-sessions/hyprland.desktop");
        // The greeter's setting names this unit's ExecStart setting.
        let unit = ["user_units", "mios-wsl-desktop.service", "Service"];
        let greeter = setting(&["desktop", "greeter", "session_cmd"]).to_string();
        has(
            &greeter,
            &["\"${MIOS_USER_UNITS_MIOS_WSL_DESKTOP_SERVICE_SERVICE_EXECSTART}\""],
        )?;
        let launcher = setting(&unit)["ExecStart"].as_str().ok_or("no ExecStart")?;
        let start = unit_values(entry, "Desktop Entry", "Exec")[0];
        assert!(
            format!("{start} ").starts_with(&format!("{launcher} ")),
            "{start}"
        );
        has(entry, &["\nDesktopNames=Hyprland\n"])
    }),
];
