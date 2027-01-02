// AI-hint: The Dock: pins, popups, drawer and keys, as rows of the dock_and_shell_qml table.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml.rs, src/mios-rs/mios-tests/src/support.rs
mod live;

use crate::support::*;

use serde_json::{json, Value};
use std::{error::Error, fs, os::unix::net::UnixListener, path::Path};

type Res<T> = Result<T, Box<dyn Error>>;
const QML: &str = "usr/share/mios/quickshell";
const FIXTURES: &str = "src/mios-rs/mios-tests/fixtures/dock_and_shell_qml";

#[rustfmt::skip]
pub const CASES: &[Case] = &[
    ("the dock's own code gives these tiles, popups, keys and glow", dock_logic),
    ("a break in the dock's code is noticed", broken_logic),
    ("the compositor answers the glow request in every plugin state", glow_lua),
    ("the Dock's row names every device and the session binds its chords", dock_devices),
    ("shell, gate and compositor mean the same bottom-edge swipe", edge_swipe_name),
    ("the shell's sources keep their contracts", sources),
    ("popups leave the icon they grow out of the pointer", popup_masks),
    ("a hovered dock icon grows, its tile does not", hover_grows_the_icon),
    ("the dock's fallback values are the shipped ones", fallbacks),
    ("every dock setting is on the Settings page", settings_page),
    ("app folders come from categories, with one fallback and one mesh folder", folder_groups),
    ("system apps go to their category's folder and a person's own apps stay loose", inventory),
    ("RetroArch ships with the full system, not with the core one", retroarch),
    ("the dock's files pass qmllint", qmllint),
    ("the session starts one packaged shell", shell_service),
    ("fifty questions at once leave the shell small", live::many_questions),
    ("pins and favourites keep their order and refuse nonsense", live::pins_and_stars),
    ("a broken preference file is survived and replaced", live::broken_prefs),
    ("a launch waits ten seconds for its window", live::pending_launches),
    ("the dock publishes its places at most 30 times a second", live::publish_rate),
    ("a restored window stays listed for 0.8 seconds, once", live::restoring),
    ("pins reach the other machine in order and both can change them", live::pins_shared),
    ("the shared pins win the first time and the old ones are kept", live::pins_first_time),
    ("an offline pin survives a restart and is sent later", live::pins_offline),
    ("an offline pin never replaces a newer list", live::pins_conflict),
    ("an empty list is not shared", live::pins_empty),
    ("switched off, the dock asks nobody for pins", live::pins_off),
    ("cluster services show their state in the dock and the services view", live::catalog),
    ("app folders open, close, search and refuse unadmitted apps", live::folders),
    ("keys move through the open dock, one sign-in serves both screens", live::keys_and_login),
    ("the screen share service is restarted only when it has no source", portal_backend),
    ("both installed miosd files are the same program", installed_miosd),
];

fn need(program: &str) -> Check {
    if installed(program) {
        return Ok(());
    }
    skip(format!("{program} is not installed"))
}
/// The file without comments.
fn code(file: &str) -> String {
    let block = regex::Regex::new(r"(?s)/\*.*?\*/").unwrap();
    let line = regex::Regex::new(r"(?m)(^|[^:])//.*$").unwrap();
    let text = block.replace_all(text(&format!("{QML}/{file}.qml")), "");
    line.replace_all(&text, "$1").into_owned()
}
/// From the first `from` to the next `to` after it; an empty one is the file's start or end.
fn part<'a>(text: &'a str, from: &str, to: &str) -> Res<&'a str> {
    let start = text.find(from).ok_or(format!("no {from}"))?;
    let rest = &text[start..];
    let after = from.len();
    let end = rest[after..].find(to).filter(|_| !to.is_empty());
    if end.is_none() && !to.is_empty() {
        return Err(format!("no {to} after {from}").into());
    }
    let end = end.map_or(rest.len(), |n| after + n);
    Ok(&rest[..end])
}
/// What the last group of the pattern matched, every time.
fn find(pattern: &str, text: &str) -> Vec<String> {
    let found = regex::Regex::new(pattern).unwrap();
    let found = found.captures_iter(text);
    found.map(|c| c[c.len() - 1].into()).collect()
}

// ---- The dock's JavaScript in node -------------------------------------------------------------------------------

fn logic(dir: &Path, case: &str) -> Run {
    let script = repo().join(FIXTURES).join("dock_logic.js");
    let folders = json!(setting(&["desktop", "dock", "app_inventory", "groups"]));
    run("node")
        .args([script.as_os_str(), dir.as_os_str(), case.as_ref()])
        .input(&folders.to_string())
}
fn inventory() -> Check {
    need("node")?;
    logic(&repo().join(QML), "folders").ok().map(drop)
}
fn dock_logic() -> Check {
    need("node")?;
    for case in [
        "tiles", "popups", "motion", "layout", "input", "capture", "edge",
    ] {
        logic(&repo().join(QML), case)
            .ok()
            .map_err(|e| format!("{case}: {e}"))?;
    }
    Ok(())
}
/// (case, file, text to break, the break, what must be said about it)
#[rustfmt::skip]
const BREAKS: &[(&str, &str, &str, &str, &str)] = &[
    ("tiles", "Sidebar", ".filter(m => !dock.dockApps", ".filter(m => true || !dock.dockApps", "stacks on its icon when"),
    ("tiles", "Sidebar", "property var allMinimizedTiles:", "property var allMinTiles:", "no binding readonly property var allMinimizedTiles:"),
    ("tiles", "Sidebar", "return DockLamp.minimizedForOutput(outName, monId, primary)", "return []", "stacks on its icon when"),
    ("tiles", "Sidebar", "minimizedForOutput(outName, monId, primary)", "minimizedForOutput(outName, monId, true)", "a minimized window is on its own screen's dock"),
    ("tiles", "Sidebar", "descriptors[key])\n", "descriptors[key]).concat({ kind: \"phone\" })\n", "the published places are the drawn tiles"),
    ("tiles", "Sidebar", "if (looked) add(looked)\n                    // Only", "if (looked) {}\n                    // Only", "an open app that is not pinned"),
    ("popups", "DockPopup", "previewEntry === opts.entry", "false", "the same app keeps its open preview"),
    ("popups", "DockPopup", "if (menuOpen && !opts.pinned) return", "", "a hover takes no focus from the menu"),
    ("popups", "DockPopup", "(previewOpen || previewWin.shown) && same", "previewOpen && same", "a preview that melts away comes back"),
    ("popups", "DockPopup", "            nextPreview = opts\n            previewOpen = false", "", "does not jump to another icon"),
    ("popups", "DockPopup", "next.pinned || dockRoot.tilePreviewHold", "true", "the latest app that is still wanted"),
    ("popups", "DockPopup", "Math.min(screenW - mw - edge, ", "Math.min(screenW, ", "the menu stays on the screen"),
    ("popups", "DockPopup", "if (right > left && bottom > top) ", "", "grows from a place on its screen"),
    ("motion", "Emerge", ", covered + step)", ")", "a late frame jumps"),
    ("motion", "Emerge", "return cubic((lo + hi) / 2, c[1], c[3])", "return u * u", "the curve is uneven"),
    ("motion", "Emerge", " || elapsed > span * 2", "", "does not replay lost time"),
    ("layout", "DockLamp", "return remaining.size === 0 ? result : null", "return result", "no layout"),
    ("layout", "DockLamp", "!next || !samePins(live, trialLayout.seed)", "!next", "pins that changed meanwhile are kept"),
    ("layout", "DockLamp", "if (ranks) parts.pins.sort((a, b) => ranks[a] - ranks[b])", "", "below the others"),
    ("layout", "DockLamp", "measured.x[measured.order[i]]", "i * tileBaseW", "a published place is the drawn one"),
    ("layout", "Sidebar", "if (move && move.pin)", "if (false)", "the moved pin passes below the others"),
    ("folders", "DockLamp", "meta && meta.bundled === true", "meta", "a person's own app stays loose"),
    ("folders", "DockLamp", "roles.includes(r))) || fallback", "roles.includes(r)))", "in the folder for the rest"),
    ("folders", "DockLamp", "row.roles.some(r => roles.includes(r))", "false", "by the package that brings it"),
    ("folders", "DockLamp", "if (!group || starredIds.has(id))", "if (!group)", "a favourite is not hidden in a folder"),
    ("popups", "DockPreview", " && info.monitor >= 0", "", "no capture of a window without a screen"),
    ("popups", "Sidebar", "tilePreviewHold = appTile.allWindows.length > 0", "tilePreviewHold = true", "only an icon with windows"),
    ("popups", "SysmonDetails", "for (const r of rows)", "for (const r of [])", "the label column fits"),
    ("input", "DockExpanded", "if (open && visible)", "if (open)", "a hidden dock takes no focus"),
    ("input", "AppMenu", "reveal && reveal.screen ? reveal.screen : screen", "screen", "screen is not defined"),
    ("capture", "Config", "w.hidden === true || ", "", "only visible windows glow"),
    ("edge", "Sidebar", "t.trim() === touchEdgeGesture", "t.trim() !== ''", "listens wrongly with: only none, another gesture"),
    ("edge", "DockHotZone", "onCanceled: (points) => reset()", "onCanceled: (points) => zone.edgeSwipe()", "counted wrongly: a cancelled one"),
    ("edge", "DockHotZone", "onCanceled: (points) => reset()", "onCanceled: (points) => undefined", "counted wrongly: one after a cancelled one"),
    ("edge", "DockHotZone", "if (!one) return", "", "counted wrongly: two fingers"),
    ("edge", "DockHotZone", "up >= zone.swipeDistance && ", "", "counted wrongly: a short one"),
    ("edge", "DockHotZone", " && up > across", "", "counted wrongly: a sideways one"),
    ("feedback", "Config", "feedbackConfirmed = !captureFeedback.expired && ", "feedbackConfirmed = ", "a late answer changes nothing"),
];
fn broken_logic() -> Check {
    need("node")?;
    for &(case, file, from, to, why) in BREAKS {
        let dir = tempfile::tempdir()?;
        let files = "AppMenu Config DockConfig DockExpanded DockHotZone DockLamp DockPopup DockPreview Emerge Sidebar SysmonDetails";
        for name in files.split(' ') {
            let whole = text(&format!("{QML}/{name}.qml"));
            assert!(name != file || whole.contains(from), "{file} has no {from}");
            let to = if name == file { to } else { from };
            write(
                &dir.path().join(format!("{name}.qml")),
                &whole.replace(from, to),
            );
        }
        logic(dir.path(), case).refused(why)?;
    }
    Ok(())
}

/// What is wrong between the Dock's row of the key registry and the keys the session binds to the drawer.
fn device_errors(row: &toml::Table, lua: &str) -> String {
    let mut wrong = Vec::new();
    for device in ["mouse", "touch", "touchpad", "controller", "console"] {
        if !row.contains_key(device) {
            wrong.push(format!("no {device} column"));
        }
    }
    let named =
        |value: Option<&toml::Value>| value.and_then(|v| v.as_str()).unwrap_or("").to_owned();
    if let Some(console) = row.get("console").filter(|v| v.as_str() != Some("none")) {
        for kind in ["tmux", "native", "plain"] {
            if named(console.get(kind)).is_empty() {
                wrong.push(format!("no console.{kind}"));
            }
        }
    }
    let chord = |device: &str| {
        let value = row.get(device)?;
        Some(named(value.get("chord").or(Some(value))))
    };
    for device in ["mouse", "touch", "touchpad"] {
        if chord(device).is_some_and(|c| c.is_empty()) {
            wrong.push(format!("{device} names no chord"));
        }
    }
    let action = row["action"].as_str().unwrap();
    let action = setting(&["keybindings", "global", "action_argv", action]);
    let command: Vec<_> = action
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let command = regex::escape(&command.join(" "));
    let bind = format!(r#"(?m)^\s*hl\.bind\("([^"]+)", hl\.dsp\.exec_cmd\("{command}"\)"#);
    let key = |chord: &str| chord.replace(' ', "").to_lowercase();
    let bound: Vec<_> = find(&bind, lua).iter().map(|k| key(k)).collect();
    let mut wanted = vec![named(row.get("chord"))];
    wanted.extend(
        row.get("also")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .map(|v| named(Some(v))),
    );
    match chord("mouse").filter(|c| !c.is_empty() && c != "none") {
        Some(mouse) => wanted.push(mouse),
        None => wrong.extend(
            bound
                .iter()
                .filter(|k| k.contains("mouse"))
                .map(|k| format!("{k} is bound, the row has no mouse chord")),
        ),
    }
    wrong.extend(
        wanted
            .iter()
            .filter(|c| !bound.contains(&key(c)))
            .map(|c| format!("{c} is not bound")),
    );
    wrong.join("; ")
}
fn dock_devices() -> Check {
    let rows = setting(&["keybindings", "global", "bindings"])
        .as_array()
        .unwrap();
    let row = rows
        .iter()
        .find(|r| r["id"].as_str() == Some("app-drawer"))
        .unwrap()
        .as_table()
        .unwrap();
    let lua = text("usr/share/mios/hyprland/hyprland.lua");
    assert_eq!(device_errors(row, lua), "");
    let shipped: toml::Table = r#"
        mouse = { chord = "SUPER+mouse:274", passthrough = ["vm-passthrough"] }
        touch = { chord = "touch:edge:bottom:up", passthrough = ["vm-passthrough"] }
        touchpad = { chord = "touchpad:swipe:4:up", passthrough = ["vm-passthrough"] }
        controller = "guide:tap"
    "#
    .parse()?;
    for (device, value) in &shipped {
        assert_eq!(row[device], *value, "{device}");
    }
    assert_eq!(
        row["console"]["plain"].as_str(),
        Some("none"),
        "a console without tmux has no Dock"
    );

    let line = lua
        .lines()
        .find(|l| l.starts_with("hl.bind(\"SUPER + mouse:274\", hl.dsp.exec_cmd("))
        .unwrap();
    let without = lua.replacen(&format!("{line}\n"), "", 1);
    let moved = lua.replacen(line, &line.replace("mouse:274", "mouse:275"), 1);
    let other = r#"{ chord = "SUPER+mouse:275" }"#;
    // (column, its new value or "" for none, the session's keys, what is wrong then)
    for (column, value, lua, want) in [
        ("mouse", "", &*without, "no mouse column"),
        ("touch", "", lua, "no touch column"),
        ("touchpad", "", lua, "no touchpad column"),
        ("controller", "", lua, "no controller column"),
        ("console", "", lua, "no console column"),
        (
            "console",
            r#"{ tmux = "M-Space", native = "tmux:menu" }"#,
            lua,
            "no console.plain",
        ),
        (
            "console",
            "1",
            lua,
            "no console.tmux; no console.native; no console.plain",
        ),
        ("console", "\"none\"", lua, ""),
        ("touch", "\"\"", lua, "touch names no chord"),
        ("touch", "\"none\"", lua, ""),
        (
            "also",
            r#"["SUPER+r", "SUPER+F9"]"#,
            lua,
            "SUPER+F9 is not bound",
        ),
        ("mouse", other, lua, "SUPER+mouse:275 is not bound"),
        ("mouse", other, &*moved, ""),
        (
            "mouse",
            r#""SUPER+mouse:274""#,
            &without,
            "SUPER+mouse:274 is not bound",
        ),
        (
            "mouse",
            "\"none\"",
            lua,
            "super+mouse:274 is bound, the row has no mouse chord",
        ),
        ("mouse", "\"none\"", &*without, ""),
    ] {
        let mut row = row.clone();
        row.remove(column);
        if !value.is_empty() {
            row.extend(format!("{column} = {value}").parse::<toml::Table>()?);
        }
        assert_eq!(device_errors(&row, lua), want, "{column} = {value}");
    }
    Ok(())
}

fn edge_swipe_name() -> Check {
    let swipe = "touch:edge:bottom:up";
    has(
        text(&format!("{QML}/Sidebar.qml")),
        &[&format!("string touchEdgeGesture: \"{swipe}\"")],
    )?;
    let gate = text("src/mios-rs/mios-gate/src/keybinds.rs");
    has(
        gate,
        &[&format!("const SHELL_TOUCH_GESTURE: &str = \"{swipe}\";")],
    )?;
    let lua = text("usr/share/mios/hyprland/hyprland.lua");
    assert_eq!(find(r#"(?m)^ gestures\["(touch:[^"]+)"\]="#, lua), [swipe]);
    has(lua, &["gesture=gesture"])?;
    // hl.gesture is for touchpads; the shell senses the touchscreen.
    let sensed = find(r#"hl\.gesture\(.*gesture\("([^"]+)"\)"#, lua);
    assert!(
        !sensed.is_empty() && sensed.iter().all(|g| g.starts_with("touchpad:")),
        "{sensed:?}"
    );
    Ok(())
}

/// (what the plugin is, its Lua, the request, the answer; "" for none)
#[rustfmt::skip]
const PLUGINS: &[(&str, &str, &str, &str)] = &[
    ("in the room", "dock_capture_feedback=function(c) assert(c.active and c.output==OUTPUT and c.width_px==4 and c.period_ms==2400 and c.lease_ms==1000 \
        and c.palette[1]=='#F35C15' and c.bloom_px==24 and c.shadow_alpha_pct==28) return true end", "query", "7:room"),
    ("on the flat desktop", "dock_capture_feedback=function() return false end", "query", "7:flat"),
    ("not there", "", "query", "7:flat"),
    ("old, flat", "active=function() return false end", "query", "7:flat"),
    ("old, in the room", "active=function() return true end", "query", "7:room"),
    ("without either question", "other=1", "query", ""),
    ("failing", "active=function() return false end, dock_capture_feedback=function() error('refused') end", "query", ""),
    ("answering a text", "dock_capture_feedback=function() return 'false' end", "query", ""),
    ("told to stop", "dock_capture_feedback=function(c) assert(c.active==false and c.output==nil and c.color==nil) return true end", "off", "8:room"),
];
fn glow_lua() -> Check {
    need("node")?;
    let lua = if installed("luajit") { "luajit" } else { "lua" };
    need(lua)?;
    let sent: Value = serde_json::from_str(&logic(&repo().join(QML), "feedback").ok()?)?;
    for (state, plugin, query, answer) in PLUGINS {
        let plugin = match *plugin {
            "" => String::new(),
            p => format!(
                "hypr3d={{{}}}",
                p.replace("OUTPUT", &sent["output"].to_string())
            ),
        };
        let expected = match *answer {
            "" => "not tostring(reply):find('MIOS_DOCK_CAPTURE_FEEDBACK:',1,true)".into(),
            a => format!("reply=='MIOS_DOCK_CAPTURE_FEEDBACK:{a}'"),
        };
        let query = sent[query].as_str().unwrap();
        let script = format!("hl={{plugin={{{plugin}}}}}\nlocal ok,reply=pcall(function() {query} end)\nassert(not ok)\nassert({expected}, reply)\n");
        let done = run(lua).args(["-"]).input(&script).ok();
        done.map_err(|e| format!("the plugin is {state}: {e}"))?;
    }
    Ok(())
}

// ---- Source contracts ----------------------------------------------------------------------------------------------

/// (file, the part from .. to .., texts it must have, texts it must not have)
type Contract = (
    &'static str,
    &'static str,
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
);
#[rustfmt::skip]
const SOURCES: &[Contract] = &[
    // The dock grows upward at the bar's own width, and one tile restores its window from where it is drawn.
    ("Sidebar", "", "", &["DockConfig.expandedHeight(", "DockConfig.expandMs", "anchors.bottom: true", "hoverMagScale: DockConfig.hoverScale",
        r#"DockLamp.restore(appTile.minimizedWin.address, "icon", dock.rectForEntry(modelData))"#, "DockLamp.reorderMode",
        "dockPopups.openContextMenu", "dockPopups.showPreview", "onPressAndHold:", "!modelData.runtimeOnly && DockLamp.isPinned",
        "phoneRect: dock.lampGeometry.phone_rect || dock.lampGeometry.minimized_slot"], &["drawerWidth", "id: phoneTile", "MIOS_DOCK_SYNTH_UNPINNED"]),
    ("Sidebar", "id: minimizedRepeater", "Connections {", &[r#"DockLamp.restore(addr, "minimized", rect)"#], &[r#""icon""#]),
    ("Sidebar", "function buildTileDescriptors", "property var lampGeometry", &[], &["hoverMagScale"]),
    // One clock moves the drawn tiles to a new order; the input region and the published places stay with the row.
    ("Sidebar", "", "", &["rowPlan: dock.rowPlan", "DockLamp.arrangeTiles(DockLamp.activeLayout.dock", "enabled: !dock.reordering",
        "mask: QS.Region { item: visualRect }"], &[]),
    ("Sidebar", "function tileX(", "readonly property real tileWidth:", &[r#"property: "rowProgress""#, "const start = tileX(key)",
        "dock.longSlide ? Easing.InOutSine : Easing.BezierSpline", "depths[key] = tileDepth(key)",
        "DockConfig.motionDuration(DockConfig.expandMs)"], &["Process", "implicitWidth:"]),
    // The app model reads no native window property, which would be updated in the same batch.
    ("Sidebar", "property var dockApps:", "readonly property var minimizedTiles:", &["ToplevelManager.toplevels.values"],
        &["Hyprland.toplevels", "windowInfo(", "execute: function"]),
    // The keyboard of a text field is the dock's own, keeps its choice per person and reserves its height.
    ("Sidebar", "", "", &["mios/dock-state.json", "XDG_STATE_HOME", "imBridge: root.oskBridge", "zoneFor(reserveNone, compactHeight",
        "keyboardSeat: ((root.mobile && !root.fullscreen) || root.fieldKeyboard)", "(root.autohide && !keyboardOpen)"],
        &[r#""dock", "osk""#, "sm.puri.OSK0"]),
    ("OskBridge", "", "", &[r#""osk", "serve""#, "commit:"], &[]),
    ("Config", "", "", &["oskBridge: shellRoot.fieldBridge", "alias fieldBridge: oskBridge", r#"target: "osk""#, "fieldKeyboard: shellRoot.oskShown"],
        &["MiOS.Osk "]),
    ("Config", "", "", &["input_state_file", "input_state_interval_ms", "Math.min(250", "atomicWrites: true", "onDrawerOpenChanged:",
        "Component.onDestruction: shellRoot.publishInputState(true)", "onSearchOpenChanged:", "onPathChanged:", "queueNativeFeedback(snapshot)",
        "id: feedbackExpiry", "running: shellRoot.feedbackBusy", "onTriggered: shellRoot.timeoutNativeFeedback()"], &["on_state"]),
    // The glow takes no input and goes by the output's name, not by its own window's screen.
    ("Config", "id: outputScope", "", &["id: captureGlow", "mask: QS.Region { width: 0; height: 0 }", "exclusionMode: QS.ExclusionMode.Ignore",
        "WlrLayershell.keyboardFocus: WlrKeyboardFocus.None", "WlrLayershell.layer: WlrLayer.Top", "MiOS.CaptureGlow {", "/^HEADLESS[-_]/i",
        "phase: captureGlow.phase / 360", "paletteStops: captureGlow.glowPalette", "x: modelData.x - bloomWidth", "y: modelData.y - bloomWidth",
        "running: captureGlow.visible", "border_glow", "settings.width_px", "settings.period_ms", "screen: outputScope.modelData",
        "Hyprland.monitorFor(outputScope.modelData)", "workspaceState.isRemoteOutput(outputScope.outputName)",
        "shellRoot.flatFeedbackAllowed(shellRoot.feedbackNow)"], &[]),
    ("Config", "readonly property bool capturedHere:", "visible:", &["outputScope.outputName"], &["screen.name"]),
    ("AppMenu", "\n    visible:", "\n", &["outputScreen"], &["screen.name"]),
    ("PanelWindow", "", "", &[r#"shown("remote")"#], &[]),
    // Window previews are flat and show the app's icon until there is a frame.
    ("DockPreview", "", "", &["captureSource: preview.capturable ? preview.win.toplevel : null", "visible: preview.hasFrame", "visible: !preview.hasFrame"],
        &["border.", "anchors.margins"]),
    ("DockPopup", "id: winCard", "id: cardMouse", &["DockPreview {", "win: winCard.modelData"], &["border.width", "anchors.margins: 6"]),
    ("DockPopup", "ScreencopyView {", "}", &["popups.phonePreview"], &[]),
    ("DockPopup", "", "", &["Pin to dock", "Unpin from dock", r#"label: popups.menuIsStarred ? "Remove from favourites" : "Add to favourites""#,
        "onTriggered: DockLamp.toggleStar(popups.menuAppId)", "touch: Glass.touchTarget", "height: visibleItem ? popups.touch : 0",
        "cardWidth: Math.max(3 * touch + 4 * Glass.inset, Math.min(DockConfig.previewCardWidth, availableWidth - 2 * Glass.panelPad))",
        "interval: DockConfig.previewDismissMs"], &["width: Glass.control; height: Glass.control"]),
    ("DockPopup", "component CardButton", "component SectionLabel", &["width: popups.touch", "height: popups.touch"], &[]),
    ("DockPopup", "component PreviewAction", "Text {", &["height: popups.touch"], &[]),
    ("DockExpanded", "", "", &["maximumLineCount: DockConfig.labelLines", "fontSizeMode: Text.Fit", "minimumPixelSize: DockConfig.labelMinFont",
        "wrapMode: Text.WrapAtWordBoundaryOrAnywhere", "tip.show(tile)", "tile.focused", "Qt.callLater(ex.focusSection)"], &[]),
    // The pane chips are in the Tab order between windows and apps, and leave Escape to the dock.
    ("DockExpanded", "", "", &["sectionOrder: [0, 1, 2, 4, 3]", "portalData: PortalSession.portal", "paneRow.activeFocus && paneRow.currentIndex === index"],
        &["PortalData {"]),
    ("DockExpanded", "id: paneRow", " Row {", &["Keys.onReturnPressed: activate", "Keys.onSpacePressed: activate", "Keys.onDownPressed: ex.section = 3"],
        &["Keys.onEscapePressed"]),
    ("Search", "", "", &["            Keys.onEscapePressed: searchWindow.shellState.searchOpen = false",
        "radius: Glass.capsule(width, Math.min(height, searchWindow.theme.searchRowHeight + 2 * Glass.panelPad))"], &["\n    Keys.onEscapePressed:"]),
    ("SysmonDetails", "", "", &["rightPadding: Glass.inset"], &["labelCell"]),
    // The pending launch is on disk before the app starts.
    ("DockLamp", "property FileView launchWriter: FileView {", "}", &["atomicWrites: true", "blockWrites: true"], &["Process"]),
];
fn sources() -> Check {
    for (file, from, to, wanted, unwanted) in SOURCES {
        let at = |e: Box<dyn Error>| format!("{file} {from}: {e}");
        let whole = code(file);
        let here = part(&whole, from, to).map_err(at)?;
        has(here, wanted).map_err(at)?;
        lacks(here, unwanted).map_err(at)?;
        for text in *unwanted {
            let planted = whole.replacen(from, &format!("{from} {text} "), 1);
            assert!(
                lacks(part(&planted, from, to)?, &[text]).is_err(),
                "{file}: a planted {text} goes unseen"
            );
        }
    }
    // Windows are drawn by DockPreview, all screens share one Portal client, and one clock moves all five kinds of tile.
    for (file, text, count) in [
        ("DockPopup", "ScreencopyView {", 1),
        ("PortalSession", "PortalData {", 1),
        ("Sidebar", r#"property: "rowProgress""#, 1),
        ("Sidebar", "x: dock.tileX(slotKey)", 5),
        ("Sidebar", "z: depth > 0 ? -1 : 0", 5),
    ] {
        assert_eq!(code(file).matches(text).count(), count, "{file}: {text}");
    }
    for label in ["Window", "Effects", "Device", "Dock", "Windows"] {
        let label = format!(r#"SectionLabel\s*\{{[^}}]*text:\s*"{label}""#);
        assert!(!find(&label, &code("DockPopup")).is_empty(), "no {label}");
    }
    Ok(())
}

fn popup_masks() -> Check {
    let leaves = |mask: &str| {
        mask.contains("item:")
            && !find(r"intersection:\s*QS\.Intersection\.Subtract", mask).is_empty()
    };
    let masks = |file| {
        find(
            r"mask:\s*QS\.Region\s*\{((?:[^{}]|\{[^{}]*\})*)\}",
            &code(file),
        )
    };
    let shared = masks("MeltPopup");
    assert!(shared.len() == 1 && leaves(&shared[0]), "{shared:?}");
    let sides = ["x", "y", "width", "height"].map(|side| format!("mp.sourceRect.{side}"));
    has(&shared[0], &sides.each_ref().map(String::as_str))?;
    has(&shared[0], &["item: mp.passive ? null : emerge.glass"])?;
    // Both popups of the dock are that one, grown from and placed by the same two functions.
    let dock = code("DockPopup");
    assert_eq!(masks("DockPopup"), [""; 0]);
    let popups = find(r"MeltPopup\s*\{\s*id:\s*(\w+)", &dock);
    assert_eq!(popups, ["previewWin", "menuWin"]);
    for shared in [
        "sourceRect: popups.originFor(",
        "toScreenRect: popups.place(",
        "motionSpline: popups.tileSpline",
        "maxStepMs: popups.popupStepMs",
    ] {
        assert_eq!(dock.matches(shared).count(), 2, "{shared}");
    }
    has(
        &code("MeltPopup"),
        &["duration: DockConfig.motionDuration(mp.duration)"],
    )?;
    assert!(
        !leaves("item: emerge.glass"),
        "the whole glass covers the icon"
    );
    Ok(())
}

fn hover_grows_the_icon() -> Check {
    let text = code("Sidebar");
    let still = |head: &str| find(r"\bscale:", head).is_empty();
    for (tile, mouse) in [("id: appTile", "tileMouse"), ("id: minTile", "minMouse")] {
        let head = part(&text, tile, "GlassSurface")?;
        assert!(still(head), "{tile} scales itself");
        assert!(!still(&format!("{head} scale: 1.15")));
        let grows = format!(r"Image \{{[^}}]*scale:\s*{mouse}\.containsMouse");
        let grows = find(&grows, part(&text, tile, "MouseArea")?);
        assert!(!grows.is_empty(), "the icon of {tile} does not grow");
    }
    Ok(())
}

/// The dock settings whose fallback in the QML is not the shipped value.
fn wrong_fallbacks(qml: &str) -> Vec<String> {
    let mut wrong = Vec::new();
    for (table, keys) in [
        ("table", "expand_height_fraction expand_min_height_px expand_max_height_px expand_min_width_px expand_ms label_lines label_min_font_px tooltip_delay_ms hover_scale hover_ms pins_sync_ms reorder_idle_ms"),
        ("previews", "enabled include height_px live max card_width_px dismiss_ms"),
        ("osk", "enabled show height_px auto"),
        ("targets", "enabled poll_ms"),
    ] {
        for key in keys.split(' ') {
            let path = ["desktop", "dock", table, key];
            let shipped = match table {
                "table" => setting(&["desktop", "dock", key]),
                _ => setting(&path),
            };
            let read = find(&format!(r#"(?:num|bool|str)\({table}, "{key}", ([^)]*)\)"#), qml);
            if read != [shipped.to_string()] {
                wrong.push(format!("{table}.{key}: {read:?}, shipped {shipped}"));
            }
        }
    }
    wrong
}
/// The same for the curve of the popups and the order of the tiles and the HUD.
fn wrong_list_fallbacks(popup: &str, lamp: &str) -> Res<Vec<String>> {
    let mut wrong = Vec::new();
    let dock = json!(setting(&["desktop", "dock"]));
    let step = find(
        r#"DockConfig\.num\(DockConfig\.table, "popup_max_step_ms", (\d+)\)"#,
        popup,
    );
    if step != [dock["popup_max_step_ms"].to_string()] {
        wrong.push(format!("popup_max_step_ms: {step:?}"));
    }
    let curve = find(
        r#"DockConfig\.spline\(DockConfig\.table, "popup_curve", (\[.*?\])\)"#,
        popup,
    );
    let points = dock["popup_curve"].as_array().ok_or("no popup_curve")?;
    let points = points.iter().flat_map(|point| point.as_array().unwrap());
    let points = points.map(|n| n.as_f64().unwrap()).chain([1.0, 1.0]);
    let curve: Vec<f64> = serde_json::from_str(curve.first().ok_or("no curve")?)?;
    if curve != points.collect::<Vec<_>>() {
        wrong.push(format!("popup_curve: {curve:?}"));
    }
    let schema = part(lamp, "readonly property var layoutSchema: ({", "})")?;
    for name in ["hud", "dock"] {
        let rows = find(&format!(r"(?s)\b{name}:\s*(\[\[.*?\]\])"), schema);
        let rows: Value = serde_json::from_str(rows.first().ok_or("no layout")?)?;
        if rows != dock["layout"][name] {
            wrong.push(format!("layout.{name}: {rows}"));
        }
    }
    Ok(wrong)
}
fn fallbacks() -> Check {
    let qml = code("DockConfig");
    assert_eq!(wrong_fallbacks(&qml), [""; 0]);
    let wrong = wrong_fallbacks(&qml.replace(r#""expand_ms", 260"#, r#""expand_ms", 261"#));
    assert_eq!(wrong, [r#"table.expand_ms: ["261"], shipped 260"#]);
    let (popup, lamp) = (code("DockPopup"), code("DockLamp"));
    assert_eq!(wrong_list_fallbacks(&popup, &lamp)?, [""; 0]);
    let popup = popup.replace("[0.37, ", "[0.38, ");
    let popup = popup.replace(r#""popup_max_step_ms", "#, r#""popup_max_step_ms", 1"#);
    let lamp = lamp.replace(r#"["clock", "date"]"#, r#"["date", "clock"]"#);
    let wrong = wrong_list_fallbacks(&popup, &lamp)?.join("; ");
    has(&wrong, &["popup_max_step_ms", "popup_curve", "layout.hud"])?;
    Ok(())
}

fn settings_page() -> Check {
    need("node")?;
    fn walk(value: &toml::Value, path: &str, keys: &mut Vec<String>) {
        match value.as_table() {
            Some(table) => table
                .iter()
                .for_each(|(k, v)| walk(v, &format!("{path}.{k}"), keys)),
            None => keys.push(path.into()),
        }
    }
    let mut keys = vec!["desktop.dock.no_such_setting".into()];
    walk(setting(&["desktop", "dock"]), "desktop.dock", &mut keys);
    let script = format!("{FIXTURES}/settings_fields.mjs");
    let page = run("node").args(["--no-warnings", &script]);
    let page = page.input(&json!(keys).to_string());
    let shown: Value = serde_json::from_str(&page.ok()?)?;
    let missing: Vec<_> = keys.iter().filter(|k| shown.get(k).is_none()).collect();
    assert_eq!(missing, ["desktop.dock.no_such_setting"]);
    let lease = ["desktop", "dock", "capture", "border_glow", "lease_ms"];
    assert_eq!(shown[lease.join(".")], json!(["whole", 100, 10000]));
    assert!((100..=10000).contains(&setting(&lease).as_integer().unwrap()));
    Ok(())
}

fn folder_groups() -> Check {
    let groups = setting(&["desktop", "dock", "app_inventory", "groups"]);
    let groups = groups.as_array().unwrap();
    let mut ids: Vec<_> = groups.iter().map(|g| g["id"].as_str().unwrap()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), groups.len());
    for flag in ["mesh_services", "fallback"] {
        let on = |g: &&toml::Value| g.get(flag).and_then(toml::Value::as_bool) == Some(true);
        let set = groups.iter().filter(on);
        assert_eq!(set.count(), 1, "{flag}");
    }
    let named = |g: &toml::Value| g.get("ids").is_some();
    assert!(!groups.iter().any(named), "a folder names its apps");
    let categories = |g: &toml::Value| g["categories"].to_string();
    assert!(groups
        .iter()
        .any(|g| categories(g).contains("\"Development\"")));
    Ok(())
}

fn retroarch() -> Check {
    let lists = |path: &[&str], name| {
        let list = setting(path).as_array().unwrap();
        list.iter().any(|one| one.as_str() == Some(name))
    };
    assert!(lists(&["packages", "gaming", "pkgs"], "retroarch"));
    let on = setting(&["packages", "gaming", "enable"]);
    assert_eq!(on.as_bool(), Some(true));
    assert_eq!(setting(&["profiles", "default"]).as_str(), Some("full"));
    assert!(!lists(&["profiles", "extras_sections"], "gaming"));
    // Of all profiles only the full system has the games.
    let profiles = setting(&["profiles"]).as_table().unwrap();
    let names = profiles.iter().filter(|(_, profile)| profile.is_table());
    let gaming = names.filter(|(name, _)| lists(&["profiles", name, "package_sections"], "gaming"));
    let gaming: Vec<_> = gaming.map(|(name, _)| name).collect();
    assert_eq!(gaming, ["full"]);
    Ok(())
}

fn qmllint() -> Check {
    need("qmllint")?;
    let files =
        "DockLamp.qml DockPopup.qml Sidebar.qml Config.qml NotificationCenter.qml NotifModel.qml";
    let lint = run("qmllint").args(["-I", "/usr/lib64/qt6/qml"]);
    lint.args(files.split(' ')).dir(&repo().join(QML)).ok()?;
    Ok(())
}

fn shell_service() -> Check {
    let unit = text("usr/lib/systemd/user/mios-shell.service");
    assert_eq!(unit_values(unit, "Service", "Type"), ["exec"]);
    let start = "/usr/bin/quickshell --no-duplicate --path /usr/share/mios/quickshell/Config.qml";
    assert_eq!(unit_values(unit, "Service", "ExecStart"), [start]);
    Ok(())
}

// ---- Programs around the dock --------------------------------------------------------------------------------------

/// `miosd shaderglass resume` in a sandbox whose /run is private, with stand-ins for the service manager and the bus.
fn portal_backend() -> Check {
    need("bwrap")?;
    let find = "for b in \"${MIOS_MIOSD_BIN:-}\" src/mios-rs/target/{release,debug}/miosd /usr/bin/miosd; do [ -x \"$b\" ] && exec realpath \"$b\"; done; exit 1";
    let Ok(miosd) = run("bash").args(["-c", find]).ok() else {
        return skip("miosd is not installed");
    };
    let miosd = miosd.trim();
    has(
        &run(miosd)
            .args(["shaderglass", "--help"])
            .ok()?
            .to_lowercase(),
        &["shaderglass"],
    )?;
    let user = run("id").args(["-u"]).ok()?;
    let runtime = format!("/run/user/{}", user.trim());
    // What the screen share service and its Hyprland backend answer; a running service; whether it is restarted.
    for (front, backend, running, restarted) in [
        ("u 7", "u 7", true, false),
        ("AvailableSourceTypes u 7", "fail", true, false),
        ("u 0", "u 7", true, false),
        ("fail", "   7   ", true, false),
        ("u 0", "u 0", true, true),
        ("fail", "fail", true, true),
        ("u", "u", true, true),
        ("u 7", "u 7", false, true),
    ] {
        let dir = tempfile::tempdir()?;
        let at = |name: &str| dir.path().join(name);
        let (log, home) = (
            at("log").display().to_string(),
            dir.path().display().to_string(),
        );
        let shipped = text("usr/share/mios/mios.toml");
        let install = "install_dir = \"/usr/lib/mios/shaderglass\"";
        assert!(shipped.contains(install));
        write(
            &at("root/usr/share/mios/mios.toml"),
            &shipped.replace(install, &format!("install_dir = \"{home}/glass\"")),
        );
        write(&at("glass/ShaderGlass.exe"), "");
        write(&at("glass/WineCap.dll"), "");
        let pane =
            json!({"address": "0x1", "pid": 3, "stable_id": "", "class": "kitty", "setup": false});
        write(&at("state/mios/shaderglass/state.json"), &json!({"version": 1, "classes": {}, "sessions": {"overlay": {"runtime": "", "attached": [pane]}}}).to_string());
        write(&at("run/wayland-1"), "");
        fs::create_dir_all(at("run/hypr/SIG"))?;
        let _compositor = UnixListener::bind(at("run/hypr/SIG/.socket.sock"))?;
        let state = if running { 0 } else { 3 };
        stand_in(&at("bin"), "systemctl", &format!(
            "#!/bin/sh\necho \"$* [$HYPRLAND_INSTANCE_SIGNATURE $WAYLAND_DISPLAY $XDG_CURRENT_DESKTOP]\" >>{log}\ncase \"$*\" in *is-active*) exit {state};; esac\n"));
        stand_in(&at("bin"), "busctl", &format!(
            "#!/bin/sh\ngrep -q restart {log} && {{ echo u 7; exit; }}\ncase \"$*\" in\n\
             '--user get-property org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop org.freedesktop.portal.ScreenCast AvailableSourceTypes') a='{front}';;\n\
             '--user get-property org.freedesktop.impl.portal.desktop.hyprland /org/freedesktop/portal/desktop org.freedesktop.impl.portal.ScreenCast AvailableSourceTypes') a='{backend}';;\n\
             *) echo \"unexpected $*\" >>{log}; exit 1;; esac\n[ \"$a\" = fail ] && {{ echo 'Failed to get property 7'; exit 1; }}\necho \"$a\"\n"));
        stand_in(&at("bin"), "systemd-run", "#!/bin/sh\nexit 1\n");
        // No Wine here, so the command itself ends with an error after the screen share check.
        let ended = run("bwrap")
            .args([
                "--dev-bind",
                "/",
                "/",
                "--tmpfs",
                "/run",
                "--bind",
                &format!("{home}/run"),
                &runtime,
                miosd,
                "shaderglass",
                "resume",
            ])
            .path_first(&at("bin"))
            .env("HOME", &home)
            .env("XDG_STATE_HOME", at("state"))
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("MIOS_ROOT", at("root"))
            .done()?;
        let log = fs::read_to_string(&log).map_err(|e| format!("{e}: {ended:?}"))?;
        has(&log, &["--user import-environment WAYLAND_DISPLAY HYPRLAND_INSTANCE_SIGNATURE XDG_CURRENT_DESKTOP [SIG wayland-1 Hyprland]"])?;
        lacks(&log, &["unexpected"])?;
        let restarts = log
            .matches("--user restart xdg-desktop-portal-hyprland.service")
            .count();
        assert_eq!(
            restarts,
            usize::from(restarted),
            "{front:?} {backend:?} running={running}\n{log}{ended:?}"
        );
    }
    Ok(())
}

fn installed_miosd() -> Check {
    let programs = ["/usr/bin/miosd", "/usr/libexec/mios/miosd"];
    if !programs.iter().any(|p| Path::new(p).exists()) {
        return skip("/usr/bin/miosd is not installed");
    }
    run("cmp").args(programs).ok()?;
    has(
        &run(programs[0])
            .args(["shaderglass", "--help"])
            .ok()?
            .to_lowercase(),
        &["shaderglass"],
    )
}
