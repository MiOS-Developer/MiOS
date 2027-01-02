// AI-hint: Tests of two MiOS patches to Hyprland: a window gets the keyboard once the pointer rests on it, and ordinary content has one white level on an HDR screen.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/hyprland/patches/hyprland-focus-dwell.patch, usr/share/mios/hyprland/patches/hyprland-sdr-white-level.patch, tests/fixtures/sdr_white_level.cpp
use super::glass::{header_passes, patch, two_sided, PATCHES};
use crate::support::*;

// The pointer rests: one timer, started by motion only, ended by every other event, and checked again when it fires.
const DWELL: &str = r#"
    == src/managers/input/InputManager.cpp
    g_pSeatManager->m_state.pointerFocus != m_focusDwellSurface.lock()) cancelFocusDwell();
    m_events.input.keyboard.focus.listen([this](const auto&) { cancelFocusDwell(); });
    m_events.window.active.listen([this](const auto&, const auto&) { cancelFocusDwell(); });
    CInputManager::~CInputManager() { cancelFocusDwell();
    m_focusDwellTimer->cancel();
    @ void CInputManager::cancelFocusDwell() {
    m_focusDwellPending = false;
    m_focusDwellTimer->updateTimeout(std::nullopt);
    @ bool CInputManager::focusDwellEligible() {
    return *FOLLOW == 1 && *DWELL > 0 &&
    && !g_pSessionLockManager->isSessionLocked() && !PROTO::inputCapture->isCaptured()
    && !PROTO::data->dndActive() && !g_layoutManager->dragController()->target()
    && !g_pSeatManager->m_seatGrab && !isConstrained()
    && m_currentlyHeldButtons.empty() &&
    @ bool CInputManager::focusDwellWithinAnchor(
    return position.distance(m_focusDwellPosition) <= m_focusDwellDeadband;
    @ void CInputManager::armFocusDwell(
    if (!focusDwellEligible() || !window || !surface || window->shouldntFocus() ||
    window->m_ruleApplicator->noFollowMouse().valueOrDefault()) { cancelFocusDwell(); return; }
    if (m_focusDwellPending && window == m_focusDwellWindow.lock() &&
    surface == m_focusDwellSurface.lock() && durationMs == m_focusDwellDurationMs &&
    *DEADBAND == m_focusDwellDeadband && focusDwellWithinAnchor(position)) return;
    makeShared<CEventLoopTimer>(std::nullopt,
    if (m_focusDwellPending && window && surface && window->mapped() && !window->isHidden() &&
    !window->shouldntFocus() && !window->m_ruleApplicator->noFollowMouse().valueOrDefault() &&
    focusDwellEligible() && focusDwellWithinAnchor(getMouseCoordsInternal()) &&
    *DWELL == m_focusDwellDurationMs && *DEADBAND == m_focusDwellDeadband &&
    g_pSeatManager->m_state.pointerFocus == surface) {
    mouseMoveUnified(0, false, false, std::nullopt, true, false, true);
    g_pEventLoopManager->addTimer(m_focusDwellTimer);
    m_focusDwellPosition = position;
    m_focusDwellTimer->updateTimeout(std::chrono::milliseconds(durationMs));
    @ void CInputManager::mouseMoveUnified(
    if (!dwellCommit && !pointerOnly && !pointerMotion) cancelFocusDwell();
    const bool dwellHover = *PFOLLOWMOUSE == 1 && *PFOCUSMOUSEDWELL > 0 && !refocus;
    if (pointerMotion && m_focusDwellPending && (!dwellHover ||
    !focusDwellEligible() || !focusDwellWithinAnchor(mouseCoords))) cancelFocusDwell();
    && !pFoundLayerSurface && pFoundWindow == m_focusDwellWindow.lock() &&
    foundSurface == m_focusDwellSurface.lock() && focusDwellEligible()) {
    != ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_EXCLUSIVE) {
    (pFoundWindow != m_focusDwellWindow.lock() || foundSurface != m_focusDwellSurface.lock())) cancelFocusDwell();
    if (!dwellHover) Desktop::focusState()->rawWindowFocus(
    else if (pointerMotion) armFocusDwell(
    } else if (!dwellHover || focusDwellEligible())
    if (g_pSeatManager->m_state.keyboardFocus == nullptr && !dwellHover)
    (!dwellHover || pFoundLayerSurface->m_layerSurface->m_current.keyboardInteractivity == ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_EXCLUSIVE) &&
"#;
// Clicks, the wheel and keys act at once. A panel that wants the keyboard gets it by a click, not by the pointer.
const CLICK: &str = r#"
    == src/managers/input/InputManager.cpp
    void CInputManager::onMouseButton(IPointer::SButtonEvent e, SP<IPointer> mouse) { cancelFocusDwell();
    const bool hybridEnabled = *PFOLLOWMOUSE == 1 && *PFOCUSMOUSEDWELL > 0;
    const bool clickLayer = pointerLayer &&
    pointerLayer->m_layerSurface->m_current.keyboardInteractivity == ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_ON_DEMAND;
    (clickLayer || (w && Desktop::focusState()->window() != w))
    && !clickLayer && Desktop::focusState()->window() == w)
    void CInputManager::onMouseWheel(IPointer::SAxisEvent e, SP<IPointer> pointer) { cancelFocusDwell();
    void CInputManager::onKeyboardKey(const IKeyboard::SKeyEvent& event, SP<IKeyboard> pKeyboard) { cancelFocusDwell();
    == src/config/values/ConfigValues.cpp
    "input:follow_mouse_dwell_ms",
    0, {.min = 0, .max = 2000}),
    "input:follow_mouse_dwell_deadband_px",
    0, {.min = 0, .max = 12}),
"#;

// A client is told the white level that older content is shown with, and is told again when it changes. What the screen
// itself reports stays, HDR content is never brightened, and the gain comes before the HDR curve.
const WHITE: &str = r#"
    == src/output/Monitor.cpp
    oldBrightness != m_sdrBrightness
    PROTO::colorManagement->recheckFeedbacks();
    value.transferFunction != CM_TRANSFER_FUNCTION_ST2084_PQ &&
    effectiveHDRSDRWhite(sdrWhite, m_sdrBrightness, value.luminances.max, value.masteringLuminances.max);
    @ CMonitor::preferredHDRDescription(
    luminances.reference = *white;
    return description->with(luminances);
    == src/protocols/ColorManagement.cpp
    m_currentPreferredId = RESOURCE->m_settings->id();
    if (!m_surface->m_enteredOutputs.empty()) {
    == src/protocols/core/Compositor.cpp
    return monitor->preferredHDRDescription(monitor->getAutoHDRImageDescription(
    == src/render/Renderer.cpp
    const auto white = needsSDRmod && sdrMaxLuminance > 0 ?
    .srcTFRange = {.min = adjustedMin, .max = adjustedMax},
    .sdrBrightnessMultiplier = 1.0f,
    settings.srcTFRange.min, settings.srcTFRange.max, settings.sdrSaturation};
"#;

const M: [f64; 2] = [2610.0 / 16384.0, 2523.0 / 32.0];
const C: [f64; 3] = [3424.0 / 4096.0, 2413.0 / 128.0, 2392.0 / 128.0];
/// The HDR10 curve (SMPTE ST 2084): the code from 0 to 1 of a brightness in nits.
pub(super) fn pq(nits: f64) -> f64 {
    let p = (nits.max(0.0) / 10_000.0).powf(M[0]);
    ((C[0] + C[1] * p) / (1.0 + C[2] * p)).powf(M[1])
}
fn nits(code: f64) -> f64 {
    let p = code.powf(1.0 / M[1]);
    10_000.0 * ((p - C[0]).max(0.0) / (C[1] - C[2] * p)).powf(1.0 / M[0])
}

pub const CASES: &[Case] = &[
    (
        "every change of the compositor's patches has its own release",
        || {
            let of = setting(&["desktop", "hyprland", "compositor"]);
            let paths = of["patches"].as_array().unwrap().iter();
            let paths = paths.map(|path| path.as_str().unwrap());
            let wanted = "screenshare-no-monitor surface-decorations touch-routing focus-dwell sdr-white-level shaderglass \
                          deep-color auto-hdr-disconnect mios-resample xwayland-text-size";
            let wanted = wanted
                .split(' ')
                .map(|name| format!("{PATCHES}/hyprland-{name}.patch"));
            assert!(paths.eq(wanted), "{of}");
            let library = format!("{PATCHES}/aquamarine-mios-density.patch");
            let libraries = toml::Table::from_iter([("aquamarine".into(), vec![library].into())]);
            assert_eq!(of["library_patches"].as_table(), Some(&libraries));
            assert_eq!(of["release_tag"].as_str(), Some("mios18"));
            Ok(())
        },
    ),
    (
        "the keyboard follows a pointer that rests for a moment",
        || {
            let input = setting(&["desktop", "hyprland", "config", "input"]);
            for (key, value) in [
                ("follow_mouse", "1"),
                ("follow_mouse_dwell_ms", "250"),
                ("follow_mouse_dwell_deadband_px", "2.0"),
            ] {
                assert_eq!(input[key].to_string(), value, "{key}");
            }
            for (file, lines) in [
                (
                    "hyprland.conf",
                    [
                        "follow_mouse_dwell_ms = 250",
                        "follow_mouse_dwell_deadband_px = 2",
                    ],
                ),
                (
                    "hyprland.lua",
                    [
                        r#"["follow_mouse_dwell_ms"] = 250"#,
                        r#"["follow_mouse_dwell_deadband_px"] = 2"#,
                    ],
                ),
            ] {
                has(text(&format!("usr/share/mios/hyprland/{file}")), &lines)?;
            }
            Ok(())
        },
    ),
    ("resting focuses the window that is still there", || {
        let dwell = patch("hyprland-focus-dwell");
        two_sided(
            dwell,
            DWELL,
            &[
                ("!isConstrained() && ", ""),
                (
                    "*DEADBAND == m_focusDwellDeadband && focusDwellWithinAnchor(position)",
                    "true",
                ),
                ("window->mapped() && ", ""),
                (" && *PFOCUSMOUSEDWELL > 0 && !refocus;", " && !refocus;"),
                ("nullptr && !dwellHover)", "nullptr)"),
            ],
        )?;
        // Trembling must not move the place the pointer is measured from.
        assert_eq!(dwell.matches("m_focusDwellPosition = position;").count(), 1);
        // Both kinds of motion say that they are one, and do not end the wait by themselves.
        let motion = "mouseMoveUnified(e.timeMs, false, e.mouse, std::nullopt, false, true);";
        assert_eq!(dwell.matches(motion).count(), 2);
        let ends = r"onMouse(Moved|Warp)\([^\n]+\{\n\+    cancelFocusDwell\(\);";
        assert!(!regex::Regex::new(ends)?.is_match(dwell));
        Ok(())
    }),
    ("clicks, the wheel and keys do not wait", || {
        two_sided(
            patch("hyprland-focus-dwell"),
            CLICK,
            &[
                (
                    "SP<IPointer> pointer) {\n+    cancelFocusDwell();",
                    "SP<IPointer> pointer) {",
                ),
                ("(clickLayer || (w", "((w"),
                (".max = 2000", ".max = 9000"),
            ],
        )
    }),
    (
        "the white level on an HDR screen is calculated right",
        || {
            header_passes(
                patch("hyprland-sdr-white-level"),
                "src/helpers/cm/SDRWhiteLevel.hpp",
                "tests/fixtures/sdr_white_level.cpp",
            )
        },
    ),
    ("old and new programs share one white level", || {
        let white = patch("hyprland-sdr-white-level");
        two_sided(
            white,
            WHITE,
            &[
                ("oldBrightness != m_sdrBrightness", "false"),
                ("luminances.reference = *white;", ""),
                ("= 1.0f, // folded", "= 2.0f, // folded"),
                ("monitor->preferredHDRDescription(", "("),
            ],
        )?;
        lacks(
            white,
            &[
                "m_imageDescription = description->with",
                ".reference = sc<uint32_t>",
            ],
        )
    }),
    ("brightness doubles before the HDR curve, not after", || {
        assert!(2.0 * pq(200.0) > 1.0);
        assert!(pq(203.0) < pq(400.0) && pq(400.0) < pq(603.0));
        for bright in [400.0, 500.0] {
            assert!((nits(pq(bright)) - bright).abs() < 5e-5, "{bright}");
        }
        Ok(())
    }),
];
