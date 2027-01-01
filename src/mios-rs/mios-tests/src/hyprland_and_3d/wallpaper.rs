// AI-hint: Tests of the living wallpaper: it rests on screens that show nothing new, keeps settled windows when screens come and go, and shows its gradient in HDR without bands or changed hues.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/wallpaper/Host.qml, usr/share/mios/wallpaper/shaders/ocean-present-hdr.frag, tests/fixtures/wallpaper/idle-screens.mjs, tests/fixtures/wallpaper/same-screen-twice.qml
use super::{
    compositor::pq,
    lamp::qml_parses,
    live::{ensure, needs, needs_path, Fallible, Host, QML},
    part,
};
use crate::support::*;
use regex::Regex;

const FOLDER: &str = "usr/share/mios/wallpaper";
fn host() -> &'static str {
    text("usr/share/mios/wallpaper/Host.qml")
}

/// What the played screens in `idle-screens.mjs` cannot see: which changes QML reacts to, and what must never be there.
fn rest_faults(qml: &str) -> Vec<&'static str> {
    let wired = [
        "onNeedsRateChanged: win.syncOutputActive()",
        "onRunningChanged: reschedule()",
        "onTriggered: win.warming = false",
        "onWidthChanged: settle()",
        "onHeightChanged: settle()",
        "onDevicePixelRatioChanged: settle()",
    ];
    let mut faults: Vec<_> = wired.into_iter().filter(|w| !qml.contains(w)).collect();
    for (never, fault) in [
        (
            "Qt.ApplicationInactive",
            "rests when another program is used",
        ),
        (r"\bwin\.active\b", "rests without the focus"),
        (r"win\.visible\s*=\s*false", "hides itself"),
    ] {
        if Regex::new(never).unwrap().is_match(qml) {
            faults.push(fault);
        }
    }
    // Only a picture taken for a test ends the program.
    if !qml.contains("host.quitAfter") || qml.matches("Qt.quit()").count() != 1 {
        faults.push("ends itself");
    }
    faults
}

/// The times at which the real wallpaper showed a frame in six seconds on a private software screen.
fn frames(speed: f64, twice: bool) -> Fallible<Vec<f64>> {
    if std::env::var("MIOS_WALLPAPER_SOFTWARE_TEST").as_deref() != Ok("1") {
        // A desktop has all it needs; elsewhere the variable says so.
        Host::here()?;
    }
    needs(&["dbus-run-session", "xvfb-run", "timeout"])?;
    needs_path(QML)?;
    let entry = match twice {
        true => "tests/fixtures/wallpaper/same-screen-twice.qml",
        false => "usr/share/mios/wallpaper/Host.qml",
    };
    let own = tempfile::tempdir()?;
    let screen = "-screen 0 192x108x24 -nolisten tcp -noreset";
    let mut show = run("dbus-run-session")
        .args(["--", "xvfb-run", "-a", "-s", screen])
        .args(["timeout", "-k", "2", "6", QML])
        .args([repo().join(entry).canonicalize()?])
        .args([
            "--",
            &format!("file:///wallpaper?fps=30&speed={speed}&intro=0&hdrExposure=1"),
        ])
        .dir(own.path())
        .env("XDG_RUNTIME_DIR", own.path());
    for (name, value) in [
        ("PATH", "/usr/bin:/bin"),
        ("QT_QPA_PLATFORM", "xcb"),
        ("QT_NO_XDG_DESKTOP_PORTAL", "1"),
        ("QML_DISABLE_DISK_CACHE", "1"),
        ("QT_FORCE_STDERR_LOGGING", "1"),
        ("QT_LOGGING_TO_CONSOLE", "1"),
        ("QSG_RENDER_TIMING", "1"),
        ("QT_LOGGING_RULES", "qt.scenegraph.time.*=true"),
        (
            "QT_MESSAGE_PATTERN",
            "[%{time process}] %{category} %{message}",
        ),
        ("LIBGL_ALWAYS_SOFTWARE", "1"),
        ("QSG_RHI_BACKEND", "opengl"),
        ("LP_NUM_THREADS", "1"),
    ] {
        show = show.env(name, value);
    }
    let done = show.limit(25).done()?;
    let told = done.out + &done.err;
    // The plain wallpaper runs until `timeout` ends it.
    ensure(
        done.code == if twice { 0 } else { 124 },
        "the right end",
        (done.code, &told),
    )?;
    if twice {
        has(&told, &["settled wallpaper retained"])?;
    }
    let broken = Regex::new("ReferenceError|TypeError|Cannot assign|[Ff]ailed to load")?;
    ensure(!broken.is_match(&told), "no QML errors", &told)?;
    let shown = Regex::new(r"(?m)^\[\s*([\d.]+)\] .*frame rendered in")?;
    let times = shown.captures_iter(&told).map(|c| c[1].parse());
    let times: Vec<f64> = times.collect::<Result<_, _>>()?;
    ensure(times.len() > 1, "frames were shown", &told)?;
    Ok(times)
}

/// The sRGB curve, as in the shader.
fn linear(value: f64) -> f64 {
    match value <= 0.04045 {
        true => value / 12.92,
        false => ((value + 0.055) / 1.055).powf(2.4),
    }
}
/// The 10-bit code of a grey of the picture, with the white of ordinary content at 203 nits.
fn code(value: f64) -> f64 {
    1023.0 * pq(linear(value) * 203.0)
}
fn hdr() -> &'static str {
    text("usr/share/mios/wallpaper/shaders/ocean-present-hdr.frag")
}

pub const CASES: &[Case] = &[
    ("the wallpaper rests on idle screens", || {
        needs(&["node"])?;
        let play = |qml: &str| {
            run("node")
                .args(["tests/fixtures/wallpaper/idle-screens.mjs"])
                .input(qml)
        };
        play(host()).ok()?;
        for (from, to, why) in [
            (" && !host.appSuspended", "", "a suspended wallpaper rests"),
            ("host.hasActiveOutput &&", "", "a suspended wallpaper rests"),
            (
                "|| Qt.application.state === Qt.ApplicationHidden",
                "",
                "a suspended wallpaper rests",
            ),
            (
                "&& win.visibility !== Window.Minimized",
                "",
                "a screen minimized rests",
            ),
            ("win.width > 0 && ", "", "a screen without width rests"),
            (" && win.height > 0", "", "a screen without height rests"),
            (
                "running: ready && ",
                "running: ",
                "a screen not ready takes",
            ),
            (
                "host.fixedSteps === 0 && host.hasActiveOutput &&",
                "host.hasActiveOutput &&",
                "a screen with fixed steps takes",
            ),
            (
                "win.needsRate && !win.hdrPending",
                "win.needsRate",
                "a screen waiting for HDR takes",
            ),
            ("!win.callbacks || ", "", "without the compositor's pacing"),
            (
                "|| !win.running)",
                ")",
                "a late frame of a hidden screen brings none",
            ),
            (
                "if (win.countedActive)",
                "if (true)",
                "a removed hidden screen changes no count",
            ),
            (
                " && !settled.running",
                "",
                "its steps do not put off its rest",
            ),
            (
                "host.setOutputActive(true, false)",
                "",
                "a removed screen is not counted",
            ),
            ("if (ocean.requested)", "if (false)", "no step waits"),
            (
                "host.speed === 0",
                "false",
                "a wallpaper without speed rests",
            ),
            (
                "win.needsRate",
                "win.outputActive",
                "then it rests beside a moving screen",
            ),
            (
                r#"startsWith("HEADLESS-")"#,
                r#"startsWith("X")"#,
                "a remote still settles first",
            ),
            (
                "Qt.callLater(win.wake)",
                "null",
                "a screen that comes back asks for one frame",
            ),
        ] {
            let broken = host().replace(from, to);
            assert_ne!(broken, host(), "nothing to break: {from}");
            play(&broken)
                .refused(why)
                .map_err(|e| format!("{from}: {e}"))?;
        }
        Ok(())
    }),
    (
        "the wallpaper keeps up with its screen and never ends itself",
        || {
            assert_eq!(rest_faults(host()), [""; 0]);
            let settle = "onWidthChanged: settle()";
            for (broken, fault) in [
                (host().replace(settle, ""), settle),
                (
                    host().replace("Qt.ApplicationHidden", "Qt.ApplicationInactive"),
                    "rests when another program is used",
                ),
                (
                    format!("{}\nvisible: win.active\n", host()),
                    "rests without the focus",
                ),
                (format!("{}\nwin.visible = false\n", host()), "hides itself"),
                (format!("{}\nQt.quit()\n", host()), "ends itself"),
            ] {
                assert_eq!(rest_faults(&broken), [fault]);
            }
            Ok(())
        },
    ),
    ("the wallpaper's QML file parses", || {
        qml_parses(FOLDER, "Host.qml")
    }),
    ("a new screen leaves settled wallpapers alone", || {
        frames(0.0, true).map(drop)
    }),
    (
        "a still wallpaper stops drawing, a moving one does not",
        || {
            let lasts = |speed| frames(speed, false).map(|times| times[times.len() - 1] - times[0]);
            let (still, moving) = (lasts(0.0)?, lasts(0.4)?);
            ensure(still < 2.0, "the still one stops within 2 s", still)?;
            ensure(moving > 3.0, "the moving one goes on past 3 s", moving)
        },
    ),
    ("HDR shows the wallpaper's own colours and waves", || {
        let authored = |shader| {
            let from = part(shader, "  vec2 uv=", "  col *= 0.99;");
            assert!(from.len() > 1000, "{from}");
            from
        };
        let plain = text("usr/share/mios/wallpaper/shaders/ocean-present.frag");
        assert_eq!(authored(hdr()), authored(plain));
        lacks(hdr(), &["normalize(Ld+vec3", "headroom*highlight"])?;
        has(
            text("usr/share/mios/wallpaper/MeshGradient.qml"),
            &["ShaderEffectSource.RGBA16F"],
        )?;
        has(host(), &["hdrExposure: host.hdrExposure"])?;
        // The curves that the next rows calculate with.
        has(
            hdr(),
            &[
                "m1=2610.0/16384.0, m2=2523.0/32.0;",
                "c1=3424.0/4096.0, c2=2413.0/128.0, c3=2392.0/128.0;",
                "p=pow(clamp(nits/10000.0,0.0,1.0),vec3(m1));",
                "return pow((c1+c2*p)/(1.0+c3*p),vec3(m2));",
                "mix(c/12.92, pow((c+0.055)/1.055,vec3(2.4)), greaterThan(c,vec3(0.04045)))",
                "u_reference_nits*clamp(u_exposure,0.5,4.0)",
            ],
        )
    }),
    ("HDR gradients have no bands", || {
        for (low, high) in [(0.004, 0.02), (0.02, 0.08), (0.08, 0.3), (0.3, 0.7)] {
            let codes = (0..2560).map(|i| code(low + (high - low) * f64::from(i) / 2559.0));
            let codes: Vec<f64> = codes.collect();
            let steps: Vec<f64> = codes.windows(2).map(|two| two[1] - two[0]).collect();
            assert!(
                steps.iter().all(|step| (0.0..1.0).contains(step)),
                "{low} to {high}"
            );
            let mut shown: Vec<_> = codes.iter().map(|code| code.round_ties_even()).collect();
            shown.dedup();
            assert!(shown.len() > 40, "{low} to {high}: {} codes", shown.len());
        }
        // The noise that hides the last steps is one code of the output, and none on black.
        let encoded = part(
            hdr(),
            "vec3 encoded=pq(nits);",
            "fragColor=vec4(encoded,1.0);",
        );
        let noise = "(hash21(gl_FragCoord.xy)-hash21(gl_FragCoord.yx+vec2(127.1,311.7)))/1023.0;";
        has(encoded, &[noise, "maximum>0.0 && s>0.0"])?;
        lacks(encoded, &["/300.0"])?;
        // Extended linear sRGB keeps its range: no PQ code, so no noise, and no BT.2020 colours.
        let linear = part(hdr(), "if (u_hdr > 1.5)", "vec3 encoded=pq(nits);");
        has(linear, &["nits/scRGBUnitNits", "return;"])?;
        lacks(linear, &["dither", "hash21"])?;
        has(hdr(), &["if (u_hdr < 1.5) nits=toBt2020*nits;"])?;
        // The noise for 8-bit sRGB would be over ten codes wide in the dark.
        assert!(code(0.004 + 1.0 / 600.0) - code(0.004 - 1.0 / 600.0) > 10.0);
        Ok(())
    }),
    ("HDR brightness keeps hues and stays below the peak", || {
        assert!(pq(0.0) < 1.0 / 1023.0);
        for (nits, wanted) in [(203.0, 0.5807), (603.0, 0.6962)] {
            assert!((pq(nits) - wanted).abs() <= 0.001, "{nits}: {}", pq(nits));
        }
        has(
            hdr(),
            &[
                "float knee=u_peak_nits*0.75;",
                "float room=u_peak_nits-knee;",
                "float rolled=knee+room*(1.0-exp(-(maximum-knee)/room));",
                "nits*=rolled/maximum;",
            ],
        )?;
        let peak = 603.0;
        let knee = peak * 0.75;
        let room = peak - knee;
        let roll = |nits: f64| match nits <= knee {
            true => nits,
            false => knee + room * (1.0 - (-(nits - knee) / room).exp()),
        };
        assert!(((roll(knee + 0.001) - roll(knee)) / 0.001 - 1.0).abs() < 5e-6);
        assert_eq!(roll(203.0 * 2.0), 406.0);
        let rolled: Vec<f64> = (0..=10_000).map(|nits| roll(f64::from(nits))).collect();
        assert!(rolled
            .windows(2)
            .all(|two| two[0] <= two[1] && two[1] <= peak));
        for colour in [
            [10.0, 30.0, 100.0],
            [300.0, 400.0, 700.0],
            [1.0, 0.0, 2.0f64],
        ] {
            let most = |all: [f64; 3]| all.into_iter().fold(0.0, f64::max);
            let twice = most(colour) * 2.0;
            let out = colour.map(|value| value * 2.0 * roll(twice) / twice);
            assert!(most(out) <= peak);
            for (before, after) in colour.iter().zip(out) {
                let hue = before / most(colour) - after / most(out);
                assert!(hue.abs() < 5e-8, "{colour:?} became {out:?}");
            }
        }
        Ok(())
    }),
];
