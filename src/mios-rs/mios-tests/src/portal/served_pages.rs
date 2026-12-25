// AI-hint: The pages the Portal serves and the browser that shows them, as rows of the portal table.
// AI-related: src/mios-rs/mios-tests/src/portal.rs, src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/fixtures/portal/terminal-page.js, src/mios-rs/mios-tests/fixtures/portal/phone-viewer.js, src/mios-rs/mios-tests/fixtures/portal/stand-in-browser.js
use crate::support::*;
use regex::{Captures, Regex};
use serde_json::{json, Value};
use std::{error::Error, fs, path::PathBuf, thread};

type Res<T> = Result<T, Box<dyn Error>>;

fn fixture(name: &str) -> PathBuf {
    repo()
        .join("src/mios-rs/mios-tests/fixtures/portal")
        .join(name)
}

fn node() -> Run {
    run("node").args(["--experimental-strip-types", "--no-warnings"])
}

/// Runs some cases of a fixture that checks by itself.
fn page_cases(script: &str, cases: &[&str]) -> Check {
    if !installed("node") {
        return skip("node is not installed");
    }
    for case in cases {
        let run = node().args([&fixture(script), repo()]).args([case]).ok();
        run.map_err(|e| format!("{case}: {e}"))?;
    }
    Ok(())
}

/// A shipped number by its dotted path, or by one of the short names below.
fn number(path: &str) -> f64 {
    let preset = "desktop.hyprland.hyprglass.presets.mios";
    let path = match path {
        "radius" => "desktop.hyprland.config.decoration.rounding",
        "inset" => "theme.shell.inset_px",
        "fill" => "theme.shell.glass_states.focused_pct",
        "outline" => "theme.shell.outline_opacity_pct",
        "inner radius" => return (number("radius") - number("inset")).max(0.0),
        // The desktop's blur in device pixels, as its glass shader spreads it.
        "frost" => {
            let passes = number("glass.blur_iterations").clamp(1.0, 5.0);
            let sigma = 4.0 * number("glass.blur_strength").max(0.0) * passes.sqrt();
            return (sigma * 1e4).round() / 1e4;
        }
        path => path,
    };
    let path = path.replacen(
        "glass.",
        &format!("{preset}."),
        usize::from(path.starts_with("glass.")),
    );
    let value = setting(&path.split('.').collect::<Vec<_>>());
    let whole = value.as_integer().map(|n| n as f64);
    value
        .as_float()
        .or(whole)
        .unwrap_or_else(|| panic!("{path} is not a number"))
}

/// Every line of `wanted` must be in `whole`; `<setting>` in it stands for the shipped number.
fn shows(whole: &str, wanted: &str) -> Check {
    let named = Regex::new("<([a-z][^<>]*)>")?;
    for line in wanted
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        has(
            whole,
            &[&named.replace_all(line, |c: &Captures| number(&c[1]).to_string())],
        )?;
    }
    Ok(())
}

/// Fails unless every pattern matches, and none of the unwanted ones does.
fn matches(text: &str, wanted: &[&str], unwanted: &[&str]) -> Check {
    for (patterns, there) in [(wanted, true), (unwanted, false)] {
        for pattern in patterns {
            if Regex::new(pattern)?.is_match(text) != there {
                let what = if there { "missing" } else { "must not match" };
                return Err(format!("{what}: {pattern}").into());
            }
        }
    }
    Ok(())
}

const CLEAN_CONSOLE: &[&str] = &[
    "*** You are running in headless mode.",
    r#"console.error: AboutHomeStartupCache: "requestCache called with no _procManager!""#,
    "Missing chrome or resource URL: resource://gre/modules/UpdateServiceStub.sys.mjs",
];
const REFUSED_CONSOLE: &[&str] = &[
    "console.error: Policies:",
    "  Unable to set preference services.settings.server. Preference not allowed for stability reasons.",
    "console.warn: services.settings: Ignoring preference override of remote settings server",
];

/// Runs mios-portal-probe on the stand-in browser: whether it passed, what it wrote down, and the problems it named.
fn probe(
    args: &[&str],
    scene: &str,
    console: &[&str],
    hosts: &str,
) -> Res<(bool, Value, Vec<String>)> {
    let dir = tempfile::tempdir()?;
    let path = |name: &str| dir.path().join(name);
    let (browser, group) = (fixture("stand-in-browser.js"), path("group"));
    fs::create_dir(&group)?;
    let (browser, group) = (browser.display(), group.display());
    for (name, script) in [
        ("app/firefox", format!("exec node '{browser}' \"$@\"")),
        ("bin/systemd-run", format!("echo $$ >'{group}/cgroup.procs'\nwhile [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"")),
        ("bin/systemctl", format!("case $2 in show) echo '/../../..{group}';; is-active) echo inactive;; esac")),
    ] {
        stand_in(dir.path(), name, &format!("#!/bin/sh\n{script}\n"));
    }
    write(&path("mios.toml"), SETTINGS);
    let done = run("python3")
        .args(["-B", "usr/libexec/mios/mios-portal-probe"])
        .args(args)
        .args([
            "--app".as_ref(),
            path("app").as_os_str(),
            "--out".as_ref(),
            path("out").as_os_str(),
        ])
        .path_first(&path("bin"))
        .env("MIOS_VENDOR_TOML", path("mios.toml"))
        .env("MIOS_HOST_TOML", "/nonexistent.toml")
        .env("MIOS_USER_TOML", "/nonexistent.toml")
        .env("SCENE", scene)
        .env("CONSOLE", console.join("\n") + "\n")
        .env("HOSTS", hosts)
        .limit(100)
        .done()?;
    let result =
        fs::read_to_string(path("out/result.json")).map_err(|_| format!("{scene}: {done:?}"))?;
    let result: Value = serde_json::from_str(&result)?;
    let problems = result["problems"].as_array().ok_or("no problems")?;
    let problems = problems
        .iter()
        .filter_map(|p| p.as_str().map(String::from))
        .collect();
    Ok((done.code == 0, result, problems))
}

/// The settings that the stand-in browser's pictures were drawn for.
const SETTINGS: &str = r#"
[ai]
endpoint = "http://localhost:8700/v1"
[desktop.portal.gecko]
install_dir = "/nonexistent"
binary = "firefox"
home_url = "http://localhost:8700/"
chat_url = "http://localhost:8200"
[desktop.portal.gecko.layout]
vertical_tabs = true
tools = ""
chat_at_end = true
tabs_min_width_px = 200
chat_min_width_px = 300
panel_min_height_px = 224
panel_reveal_px = 8
panel_reveal_delay_ms = 0
panel_transition_ms = 0
uidensity = 1
hide_window_controls = true
[theme.shell]
edge_margin_px = 8
dock_hide_delay_ms = 0
[mcp.tmux.workspace.layout]
monitor_share = 0.236
column_share = 0.382
[browser.zen]
compact_height_ratio = 0.618
[desktop.hyprland.placement]
aspect = 1.414
[desktop.hyprland.config.decoration]
rounding = 28
"#;

/// Runs the probe on several pictures at once: each must give exactly these problems, a line each, or none.
fn pictures(mode: &str, wanted: &[(&str, &str)]) -> Check {
    if !installed("node") || !installed("python3") {
        return skip("node or python3 is not installed");
    }
    let one = |scene: &str, wanted: &str| -> Result<(), String> {
        let (passed, _, problems) = probe(&[mode], scene, &[], "").map_err(|e| e.to_string())?;
        let once = |want: &str| problems.iter().filter(|p| p.contains(want)).count() == 1;
        let wanted: Vec<&str> = wanted
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if passed == wanted.is_empty()
            && problems.len() == wanted.len()
            && wanted.iter().all(|w| once(w))
        {
            return Ok(());
        }
        Err(format!("{scene}: expected {wanted:#?}, got {problems:#?}"))
    };
    thread::scope(|scope| {
        let runs: Vec<_> = wanted
            .iter()
            .map(|(scene, wanted)| scope.spawn(move || one(scene, wanted)))
            .collect();
        for run in runs {
            run.join().map_err(|_| "a run panicked")??;
        }
        Ok(())
    })
}

fn terminal_timers() -> Check {
    let s = |key: &str| number(&format!("portal.terminal.{key}"));
    let sshd = text("usr/lib/ssh/sshd_config.d/50-mios-hardened.conf");
    let alive = Regex::new(r"(?m)^ClientAliveInterval\s+(\d+)")?;
    let alive = alive.captures(sshd).ok_or("no ClientAliveInterval")?[1].parse()?;
    let logon = number("terminal.remote_login.auth_timeout_seconds");
    let first = s("ws_ping_interval_s").min(alive).min(logon);
    assert!(
        s("heartbeat_s") < first,
        "a heartbeat every {}, but {first}",
        s("heartbeat_s")
    );
    assert!(
        s("dead_after_s") > 2.0 * s("heartbeat_s"),
        "two missed heartbeats are not a dead link"
    );
    let noticed = s("dead_after_s") + s("ws_ping_interval_s") + s("ws_ping_timeout_s");
    assert!(
        s("park_s") > noticed,
        "the session is gone before both sides notice the drop"
    );
    assert!(
        s("reconnect_max_ms") <= s("park_s") * 1000.0,
        "the slowest retry comes too late"
    );
    Ok(())
}

fn browser_policies() -> Check {
    // Policies.sys.mjs allows these beginnings; it refuses every other preference.
    const ALLOWED: &str = "accessibility. alerts. app.update. browser. datareporting.policy. devtools. dom. extensions. \
        general.autoScroll general.smoothScroll geo. gfx. identity.fxaccounts.toolbar. intl. keyword.enabled layers. layout. \
        mathml.disabled media. network. pdfjs. places. pref. print. privacy. sidebar. signon. spellchecker. svg. \
        toolkit.legacyUserProfileCustomizations.stylesheets ui. webgl. widget. xpinstall.";
    let refused = |policies: &Value| -> Vec<String> {
        let names = policies["Preferences"].as_object().unwrap().keys().cloned();
        names
            .filter(|name| !ALLOWED.split_whitespace().any(|a| name.starts_with(a)))
            .collect()
    };
    for folder in ["src/mios-portal/install", "usr/lib/mios/portal"] {
        let file = text([folder, "/distribution/policies.json"].concat().leak());
        let mut policies = serde_json::from_str::<Value>(file)?["policies"].take();
        assert_eq!(refused(&policies), [""; 0], "{folder}");
        for key in [
            "DisableTelemetry",
            "DisableRemoteSettingsAndAcceptSecurityConsequences",
            "DisableFeedbackCommands",
        ] {
            assert_eq!(policies[key], true, "{folder}: {key}");
        }
        for key in ["CaptivePortal", "NetworkPrediction"] {
            assert_eq!(policies[key], false, "{folder}: {key}");
        }
        let planted = "datareporting.healthreport.uploadEnabled services.settings.server toolkit.telemetry.enabled toolkit.telemetry.server";
        let planted: Vec<&str> = planted.split(' ').collect();
        for name in &planted {
            policies["Preferences"][name] = json!({"Value": ""});
        }
        assert_eq!(refused(&policies), planted, "{folder}");
    }
    Ok(())
}

fn build_console_check() -> Check {
    let build = text("usr/share/mios/portal-build/mios-portal-build-inner");
    let pattern = Regex::new(r"(?m)^SMOKE_CONSOLE_FAILURES='([^']+)'")?;
    let pattern = &pattern
        .captures(build)
        .ok_or("the build no longer checks the console")?[1];
    for (lines, code) in [(REFUSED_CONSOLE, 0), (CLEAN_CONSOLE, 1)] {
        for line in lines {
            let done = run("grep").args(["-qE", pattern]).input(line).done()?;
            assert_eq!(done.code, code, "{line}");
        }
    }
    Ok(())
}

fn probe_egress() -> Check {
    if !installed("node") || !installed("python3") {
        return skip("node or python3 is not installed");
    }
    let egress = ["egress", "--seconds", "1"];
    let own = "127.0.0.1 ::1 [::1] app.localhost localhost";
    let (passed, result, problems) = probe(&egress, "quiet", CLEAN_CONSOLE, own)?;
    assert!(passed && problems.is_empty(), "{problems:?}");
    assert_eq!(
        result["resolved_hosts"],
        // The probe stops reading a name at its first closing bracket.
        json!(own
            .split(' ')
            .map(|h| h.trim_end_matches(']'))
            .collect::<Vec<_>>())
    );
    has(&result["tracked_processes"].to_string(), &["firefox-bin"])?;

    let outside = "192.0.2.1 aus5.mozilla.org content-signature-2.cdn.mozilla.net localhost.example.com mios-egress-probe.invalid";
    let (passed, result, problems) = probe(
        &egress,
        "leaks",
        REFUSED_CONSOLE,
        &format!("{own} {outside}"),
    )?;
    assert!(!passed && problems.len() == 3, "{problems:?}");
    assert_eq!(
        result["non_loopback_hosts"],
        json!(outside.split(' ').collect::<Vec<_>>())
    );
    assert_eq!(result["console_failures"], json!(REFUSED_CONSOLE));
    matches(
        &result["non_loopback_peers"].to_string(),
        &[r#"^\["192\.0\.2\.1:9 [^"]*"\]$"#],
        &[],
    )
}

const WRONG_LAYOUT: &str = "
    panels-hidden: #sidebar-box is shown
    tabs-shown: #sidebar-container is not in the middle
    tabs-shown: #sidebar-container is not on the left
    tabs-shown: #sidebar-container has not the edge of the desktop's windows
    tabs-shown: the address starts with
    tabs-shown: a part of the page is left out
    tabs-shown: footer button 'viewBookmarksSidebar' is a Firefox built-in tool
    tabs-shown: footer MiOS app 'mios-app-ai-chat' is clipped or off-screen
    tabs-pinned: #sidebar-container is 219x501, SSOT 219x810
    tabs-pinned: #sidebar-container is not on the left
    tabs-pinned: nothing of the page is under
    tabs-pinned: the page is not at 219, 1221x810
    chat-shown: #sidebar-box is 306x501, SSOT 354x501
    chat-shown: #sidebar-box has not the edge of the desktop's windows
    chat-shown: the glass of #sidebar-box does not see the page
    chat-shown: the page is not at 0, 1440x810
    'Summarize page' button
    contains 'Not Found'
    nested remote <browser> is still visible
    chat 'panel' is missing
    chat 'messages' is missing
    chat 'input' is missing
    chat 'send' is missing
    not running native Smart Window
    panels-hidden-again: a hidden panel takes clicks";

fn agreed_glass() -> Check {
    for line in "
        desktop.hyprland.config.decoration rounding=28 inactive_opacity=0.93 dim_strength=0.05
        desktop.hyprland.hyprglass.config edge_pass=1 edge_pass_width=8
        theme.shell corner_power=2 inset_px=6 edge_margin_px=8 dock_height_px=56 app_icon_px=32 drawer_pane_margin_px=48 drawer_fill_opacity_pct=75
        theme.shell fill_opacity_pct=22 outline_opacity_pct=14 scrim_opacity_pct=60 glass_states.focused_pct=22
        theme.portal_style radius_px=20 touch_px=44 field_px=40 control_px=38 row_px=36 compact_px=30 hero_px=48 gap_px=16
        theme.portal_style focus_px=2 shadow_y_px=14 shadow_blur_px=36
        nanokvm.ai_mode.agent_glow bloom_px=0 paused_alpha_pct=45"
        .lines()
    {
        let (table, values) = line.trim().split_once(' ').unwrap_or_default();
        for (key, value) in values.split(' ').filter_map(|pair| pair.split_once('=')) {
            assert_eq!(number(&format!("{table}.{key}")).to_string(), value, "{table}.{key}");
        }
    }
    let glow = |key| setting(&["nanokvm", "ai_mode", "agent_glow", key]).to_string();
    assert_eq!(glow("enabled"), "true");
    assert_eq!(
        glow("palette"),
        r#"["cursor", "ansi_12_bright_blue", "accent"]"#
    );
    assert_eq!(number("frost").to_string(), "1.4142");

    // The desktop's own shader: what its patch leaves in a file, context and added lines.
    let patch = text("usr/share/mios/hyprland/patches/hyprglass-mios-glass.patch");
    let after = |file: &str| {
        let part = patch
            .split("diff --git ")
            .find(|part| part.lines().next().is_some_and(|l| l.ends_with(file)));
        let kept = part
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with(['+', ' ']) && !l.starts_with("+++"));
        kept.collect::<Vec<_>>().join("\n")
    };
    has(
        &after(" b/src/Shaders.hpp"),
        &[
            "edgePass == 1",
            "edgeThickness * minDim",
            "0.15",
            "0.08",
            "0.06",
        ],
    )?;
    has(&after(" b/src/GlassRenderer.cpp"), &["mios->bezelPx"])
}

/// A frost that a page multiplies once more.
const TIMES_FOUR: &str = r"blur\(calc\([^)]*\*\s*[46](?:\.0)?\s*\*";
const INNER_RADIUS: &str = "--mh-rad-in:max(0px,calc(var(--mh-rad) - var(--mh-inset)));";

fn web_glass() -> Check {
    let shell = text("usr/share/mios/branding/mios-app-shell.css");
    let template = text("usr/share/mios/theme/templates/mios-app-shell.css.tmpl");
    lacks(&[shell, template].concat(), &["blur(18px)"])?;
    lacks(shell, &["@MIOS:"])?;
    let radius = format!(r"--mios-radius:\s*{}px\s*;", number("radius"));
    matches(shell, &[&radius], &[])?;
    shows(shell, "<outline>%")?;
    for given in Regex::new(r"--mios-inset:\s*(\d+)px\s*;")?.captures_iter(shell) {
        assert_eq!(given[1], number("inset").to_string());
    }
    let formula = Regex::new(r"blur\(\s*calc\(\s*4\s*\*\s*([\d.]+)\s*\*\s*sqrt\(\s*([\d.]+)\s*\)")?;
    let settings = ["glass.blur_strength", "glass.blur_iterations"].map(number);
    let is_frost = |blur: &str| {
        let parts = formula
            .captures(blur)
            .map(|c| [&c[1], &c[2]].map(|n| n.parse().unwrap_or(-1.0)));
        blur.contains(&number("frost").to_string()) || parts == Some(settings)
    };
    let blurs = Regex::new(r"backdrop-filter\s*:\s*([^;]*blur\([^;]*);")?;
    let blurs: Vec<_> = blurs
        .captures_iter(shell)
        .map(|c| c[1].to_string())
        .collect();
    assert!(
        !blurs.is_empty() && blurs.iter().all(|b| is_frost(b)),
        "{blurs:?}"
    );
    assert!(!is_frost("blur(18px)"));

    let (styles, python) = (
        "usr/lib/mios/ts/portal/styles.ts",
        "usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glass.py",
    );
    has(text("usr/share/mios/portal/home.js"), &[INNER_RADIUS])?;
    matches(text(python), &[r"_bounded\(rad_in,\s*0,\s*4096,"], &[])?;
    matches(
        text(styles),
        &[r"bounded\(gRad as number,\s*0,\s*4096,"],
        &[],
    )?;
    if !text("usr/share/mios/mios.toml").contains("spiral_depth") {
        lacks(
            text("usr/share/doc/mios/reference/mios-design.html"),
            &["\"spiral_depth\""],
        )?;
    }
    if !installed("node") {
        return skip("node is not installed");
    }
    let [radius, inset, fill, outline, frost] =
        ["radius", "inset", "fill", "outline", "frost"].map(number);
    let glass = json!({"radius": radius, "inset": inset, "fill": fill, "outline": outline, "dark": {"frost": frost}});
    let style = serde_json::to_string(setting(&["theme", "portal_style"]))?;
    let script = "const [file, ...tokens] = process.argv.slice(1); const { glassCss } = await import(file); console.log(glassCss(...tokens.map(JSON.parse)));";
    let run = node()
        .args(["--input-type=module", "-e", script])
        .args([repo().join(styles)]);
    let css = run.args([glass.to_string(), style]).ok()?;
    has(&css, &[INNER_RADIUS])?;
    shows(
        &css,
        "--mh-rad:<radius>px;--mh-inset:<inset>px;--mh-fill:<fill>%;--mh-outline:<outline>%;
        blur(calc(<frost> * var(--mh-device-px,1px)))
        @media (prefers-reduced-transparency:reduce)
        @media (forced-colors:active)
        @media (prefers-reduced-motion:reduce)",
    )?;
    for key in
        "radius touch field control row compact hero gap focus shadow_y shadow_blur".split(' ')
    {
        shows(
            &css,
            &format!(
                "--mh-{}:<theme.portal_style.{key}_px>px;",
                key.replace('_', "-")
            ),
        )?;
    }
    matches(&css, &[], &[TIMES_FOUR])
}

fn browser_glass() -> Check {
    let config = "src/mios-portal/install/mios-autoconfig.cfg";
    assert_eq!(
        text(config),
        text("usr/lib/mios/portal/mios-autoconfig.cfg"),
        "the installed copy"
    );
    let chrome = text("src/mios-portal/src/browser/themes/custom/shared/shared.inc.css");
    lacks(&[text(config), chrome].concat(), &["@MIOS:"])?;
    shows(
        chrome,
        "--mios-chrome-radius: <radius>px;
        --mios-chrome-inset: <inset>px;
        --mios-chrome-inner-radius: max(0px, calc(var(--mios-chrome-radius) - var(--mios-chrome-inset)));
        <fill>%
        <outline>%",
    )?;
    let light = r#"prefers-color-scheme:\s*light|data-theme\s*=\s*["']?light|color-scheme:\s*light|lwt-theme|:-moz-lwtheme-darktext"#;
    let shared = text("usr/share/mios/theme/templates/portal-shared.inc.css.tmpl");
    let auto = text("usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl");
    let needs = [
        "prefers-reduced-transparency",
        "forced-colors",
        "prefers-reduced-motion",
    ];
    has(&[shared, auto].concat(), &needs)?;
    matches(shared, &[light], &[])?;
    matches(chrome, &[light], &[])?;
    if !installed("node") {
        return skip("node is not installed");
    }
    let built = node()
        .args([fixture("panel-sheet.js"), repo().join(config)])
        .ok()?;
    let built: Value = serde_json::from_str(&built)?;
    let (sheet, edge) = (
        built["sheet"].as_str().ok_or("no sheet")?,
        built["edge"].as_str().ok_or("no edge")?,
    );
    shows(
        sheet,
        "--mios-radius: calc(<radius> * var(--mios-px));
        --mios-inset: calc(<inset> * var(--mios-px));
        --mios-gap: calc(<theme.shell.edge_margin_px> * var(--mios-px));
        --mios-inner-radius:
        <fill>%
        <outline>%",
    )?;
    let value = |pattern: &str| -> Res<f64> {
        Ok(Regex::new(pattern)?
            .captures(sheet)
            .ok_or(format!("missing: {pattern}"))?[1]
            .parse()?)
    };
    let blur = value(r"blur\(calc\(([\d.]+)\s*\*\s*var\(--mios-device-px,\s*1px\)\)\)")?;
    assert!((blur - number("frost")).abs() < 5e-5, "{blur}");
    assert_eq!(
        value(r"--mios-corner-power:\s*([\d.]+)\s*;")?,
        number("theme.shell.corner_power")
    );
    matches(sheet, &[light], &[r"blur\(18px\)", TIMES_FOUR])?;
    let lit = (1.0 + number("desktop.hyprland.hyprglass.config.edge_pass"))
        * number("glass.bevel_strength");
    has(
        edge,
        &[
            "data:image/svg+xml,",
            &format!("stop-opacity%3D%22{lit}%22"),
        ],
    )?;
    let both = [chrome, sheet].concat();
    has(&both, &needs)?;
    matches(
        &both,
        &[r"prefers-reduced-transparency[\s\S]*backdrop-filter\s*:\s*none"],
        &[],
    )
}

const ANDROID: &str = "tools/mios-portal-app/app/src/main";

/// The value of a generated Android resource; an item's type is its kind.
fn resource(file: &str, kind: &str, name: &str) -> Res<String> {
    let file = format!("{ANDROID}/res/{file}_generated.xml");
    let element = format!(r#"<(?:{kind}|item) name="{name}"([^>]*)>([^<]*)<"#);
    let found = Regex::new(&element)?.captures(text(&file));
    let found = found.ok_or(format!("{file} has no {kind} {name}"))?;
    if found[0].starts_with("<item") && !found[1].contains(&format!(r#"type="{kind}""#)) {
        return Err(format!("{file}: {name} is not a {kind}").into());
    }
    Ok(found[2].trim().into())
}

fn android_resources() -> Check {
    for (name, key) in [("app_name", "name"), ("app_short_name", "short_name")] {
        let wanted = setting(&["desktop", "portal", "gecko", key]);
        assert_eq!(
            Some(resource("values/mios_brand", "string", name)?.as_str()),
            wanted.as_str()
        );
    }
    // File, kind, unit ("-": none), settings table ("-": a short name), and pairs of resource and key.
    let table = "
        values/mios_glass dimen dp - corner_radius=radius
        values/mios_glass dimen dp theme.portal_style portal_radius=radius_px focus_width=focus_px touch_target=touch_px field_height=field_px gap=gap_px
        values/mios_glass dimen dp theme.portal_style control_height=control_px row_height=row_px compact_height=compact_px hero_size=hero_px
        values/mios_glass dimen dp theme.portal_style shadow_y=shadow_y_px shadow_blur=shadow_blur_px
        values/mios_glass dimen dp theme.shell inset=inset_px edge_margin=edge_margin_px dock_height=dock_height_px app_icon_size=app_icon_px
        values/mios_glass dimen dp theme.shell drawer_pane_margin=drawer_pane_margin_px
        values/mios_glass dimen dp nanokvm.ai_mode.agent_glow agent_glow_bloom=bloom_px
        values/mios_glass integer - nanokvm.ai_mode.agent_glow agent_glow_paused_alpha_pct=paused_alpha_pct
        values/mios_glass integer - theme.shell drawer_fill_pct=drawer_fill_opacity_pct shell_scrim_pct=scrim_opacity_pct
        values/mios_glass dimen - theme.shell corner_power=corner_power
        values/mios_glass dimen dp desktop.hyprland.hyprglass.config edge_pass_width=edge_pass_width
        values/mios_glass dimen - desktop.hyprland.hyprglass.config edge_pass=edge_pass
        values/mios_glass dimen - desktop.hyprland.config.decoration inactive_opacity=inactive_opacity dim_strength=dim_strength
        values/mios_glass dimen - desktop.hyprland.config.decoration.blur blur_noise=noise blur_contrast=contrast blur_brightness=brightness
        values/mios_glass dimen - desktop.hyprland.config.decoration.blur blur_vibrancy=vibrancy blur_vibrancy_darkness=vibrancy_darkness
        values/mios_glass dimen - glass refraction_flow=refraction_flow
        values-night/mios_glass dimen - glass.dark adaptive_dim=adaptive_dim tint_alpha=tint_alpha
        values/mios_glass dimen - - glass_frost_sigma=frost
        values/mios_glass integer - - glass_fill_pct=fill glass_outline_pct=outline
        values-night/mios_glass dimen - - glass_frost_sigma=frost
        values-night/mios_glass integer - - glass_fill_pct=fill glass_outline_pct=outline";
    for line in table.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let mut words = line.split_whitespace();
        let [file, kind, unit, table] = [(); 4].map(|()| words.next().unwrap());
        for (name, key) in words.filter_map(|pair| pair.split_once('=')) {
            let shown = resource(file, kind, &format!("mios_{name}"))?;
            let unit = unit.trim_matches('-');
            let shown = shown.strip_suffix(unit).ok_or(format!("{name}: {shown}"))?;
            let shown: f64 = shown.parse()?;
            let wanted = number(
                if table == "-" {
                    key.into()
                } else {
                    format!("{table}.{key}")
                }
                .as_str(),
            );
            assert!(
                (shown - wanted).abs() < 5e-5,
                "{file} {name} is {shown}, not {wanted}"
            );
        }
    }
    let light = |kind, name| resource("values/mios_glass", kind, name);
    assert_eq!(
        light("dimen", "mios_corner_radius_sm")?,
        format!("{}dp", number("inner radius"))
    );
    let glow = setting(&["nanokvm", "ai_mode", "agent_glow", "enabled"]);
    assert_eq!(light("bool", "mios_agent_glow_enabled")?, glow.to_string());
    light("dimen", "mios_adaptive_dim")?;
    for (folder, dark) in [("values", "false"), ("values-night", "true")] {
        assert_eq!(
            resource(
                &format!("{folder}/mios_glass"),
                "bool",
                "mios_is_dark_theme"
            )?,
            dark
        );
        for name in "page_bg glass_fill agent_glow_0 agent_glow_1 agent_glow_2".split(' ') {
            resource(
                &format!("{folder}/mios_theme"),
                "color",
                &format!("mios_{name}"),
            )?;
        }
    }
    Ok(())
}

fn android_glass() -> Check {
    let gradle = text("tools/mios-portal-app/app/build.gradle");
    let gradle = Regex::new(r"dependencies\s*\{([^}]*)\}")?
        .captures(gradle)
        .ok_or("no dependencies block")?[1]
        .to_string();
    let shipped = r"(?m)^\s*(?:implementation|api|compileOnly|runtimeOnly)\b";
    matches(&gradle, &[], &[shipped])?;
    matches(&(gradle + "\n    implementation 'x:y:1'"), &[shipped], &[])?;

    let java = |name: &str| {
        text(
            [ANDROID, "/java/io/mios/portal/", name, ".java"]
                .concat()
                .leak(),
        )
    };
    let (shader, tokens) = (java("MiOSHyprGlassShader"), java("MiOSThemeTokens"));
    let bound = "uEdgePassWidth=edgePassWidthPx uRefractionFlow=refractionFlow uAdaptiveDim=adaptiveDim uNoise=blurNoise uContrast=blurContrast \
        uBrightness=blurBrightness uVibrancy=blurVibrancy uVibrancyDarkness=blurVibrancyDarkness uTintAlpha=tintAlpha";
    for (uniform, field) in bound
        .split_whitespace()
        .filter_map(|pair| pair.split_once('='))
    {
        let set = format!(r#"setFloatUniform\(\s*"{uniform}""#);
        matches(shader, &[&format!("uniform float {uniform}"), &set], &[])?;
        has(tokens, &[field])?;
    }
    let read = "edgePass frostSigmaPx brightness contrast dockHeightPx appIconSizePx agentGlow0 agentGlow1 agentGlow2 agentGlowEnabled \
        agentGlowBloomPx agentGlowPausedAlphaPct";
    has(tokens, &read.split_whitespace().collect::<Vec<_>>())?;
    has(shader, &["0.15", "0.08", "0.06", "uEdgeGain"])?;
    lacks(shader, &["0.96f", "* 0.32", "* 0.22", "* 0.09"])?;
    let bevel = r"min\(\s*uBevelSize\s*,\s*\(\s*uBevelSize\s*/\s*(?:28\.0|max\(\s*28\.0\s*\*\s*uDensity[^)]*\))\s*\)\s*\*\s*minDim\s*\)";
    let stronger = r"frostSigmaPx\s*\*\s*(?:safeDensity|(?:tokens\.)?density)\s*\*\s*[46](?:\.0)?f";
    matches(
        shader,
        &[bevel],
        &[r"Math\.max\(\s*6f\s*,[^)]*2\.2f", stronger],
    )?;
    matches(java("MiOSBackdropView"), &[], &[stronger])
}

pub const CASES: &[Case] = &[
    (
        "the terminal page starts ttyd with plain JSON before it sends keys or a size",
        || page_cases("terminal-page.js", &["handshake"]),
    ),
    (
        "the terminal page counts its frost in the screen's own pixels",
        || page_cases("terminal-page.js", &["frost"]),
    ),
    (
        "the terminal page returns to the same session after a drop, sleep or a network change",
        || page_cases("terminal-page.js", &["reattach", "asleep"]),
    ),
    (
        "the terminal page stops when the sign-in expired or the session ended",
        || page_cases("terminal-page.js", &["expired", "ended"]),
    ),
    (
        "a terminal heartbeat comes before every idle timer on its way",
        terminal_timers,
    ),
    (
        "the phone viewer patch fits the installed viewer and no longer stretches the desktop",
        || page_cases("phone-viewer.js", &["base"]),
    ),
    (
        "the phone viewer follows the real desktop, a turned phone and a new connection",
        || page_cases("phone-viewer.js", &["frames"]),
    ),
    (
        "the phone viewer can fill the screen without stretching",
        || page_cases("phone-viewer.js", &["fill"]),
    ),
    (
        "the Portal browser's policies set only preferences that the browser accepts",
        browser_policies,
    ),
    (
        "the Portal browser build and its probe catch the same refused policies",
        build_console_check,
    ),
    (
        "the browser probe reports every name, socket and refused policy that leaves the machine",
        probe_egress,
    ),
    (
        "the browser probe reports every panel, app button and chat that is wrong",
        || {
            pictures(
                "layout",
                &[
                    ("good", ""),
                    ("scaled", ""),
                    ("wrong", WRONG_LAYOUT),
                    ("old chat", "not running native Smart Window"),
                    ("other model", "MiOS-AI model selector invalid"),
                ],
            )
        },
    ),
    (
        "the browser probe sees whether the glass shows what the page has under it",
        || {
            let none = "top: only 0 points\nscrolled: only 0 points\nsideways: only 0 points\nzoomed: only 0 points\nlist: only 0 points";
            pictures(
                "beyond",
                &[
                    ("good", ""),
                    ("shifted", "top:\nscrolled:\nsideways:\nzoomed:\nlist:"),
                    ("no panels", none),
                ],
            )
        },
    ),
    ("the shipped glass keeps its agreed shape", agreed_glass),
    ("the web pages' glass is the desktop's", web_glass),
    (
        "the Portal browser's glass is the desktop's, in light and dark and for every eye",
        browser_glass,
    ),
    (
        "the Android app's generated resources are the desktop's settings",
        android_resources,
    ),
    (
        "the Android app draws the desktop's glass and ships no foreign library",
        android_glass,
    ),
];
