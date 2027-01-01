// AI-hint: Tests of the native HDR source stage: off unless allowed, each surface back to SDR without full evidence, and the private Qt canary package behind its receipts.
// AI-related: src/quickshell/hdr/README.md, tests/fixtures/qs-hdr/surface-admission.cpp, src/mios-rs/mios-runtime/src/port/mios_hdr_probe.rs
use crate::support::*;

const HDR: &str = "src/quickshell/hdr";
const PACKAGE: &str = "src/quickshell/hdr/packaging/package-qt-private.sh";

fn hdr(file: &str) -> &'static str {
    text(&format!("{HDR}/{file}"))
}

pub const CASES: &[Case] = &[
    (
        "native HDR is off, and the shell asks for it only by its own setting",
        || {
            let enabled = setting(&["desktop", "hyprland", "native_hdr", "enabled"]);
            assert_eq!(enabled.as_bool(), Some(false));
            has(
                text("usr/share/mios/quickshell/Glass.qml"),
                &[
                    r#"nativeHdrOptIn: loaded && table("desktop.hyprland.native_hdr").enabled === true"#,
                ],
            )?;
            let glow = hdr("mios-glow-linear-authoring-501b.patch");
            has(
                glow,
                &["nativeHdrLinearAuthored: true", "if (halo.hdrLinearActive)"],
            )
        },
    ),
    (
        "a surface turns linear only on full evidence of its own, else it is made again in SDR",
        || {
            if !installed("g++") {
                return skip("g++ is not installed");
            }
            let (contract, program) = (
                format!("{HDR}/surface-admission.hpp"),
                "tests/fixtures/qs-hdr/surface-admission.cpp",
            );
            let assertions = |from: &str, to: &str| -> Result<Done, Box<dyn std::error::Error>> {
                let dir = tree(&[&contract, program]);
                has(text(&contract), &[from])?;
                write(
                    &dir.path().join(&contract),
                    &text(&contract).replacen(from, to, 1),
                );
                run("g++")
                    .args(["-std=c++20", program, "-o", "check"])
                    .dir(dir.path())
                    .ok()?;
                run(dir.path().join("check")).done()
            };
            let shipped = assertions("", "")?;
            assert_eq!(shipped.code, 0, "{shipped:?}");
            for (from, to) in [
                ("evidence.fp16Swapchain && ", ""),
                ("Presented && luminance", "Presented"),
                ("!(evidence.token == mToken) || ", ""),
                ("c[i]=srgbToLinear(c[i])", "c[i]=c[i]"),
                ("paint == Paint::TransparentProbe || ", ""),
            ] {
                let broken = assertions(from, to)?;
                assert!(
                    broken.err.contains("Assertion"),
                    "without {from}: {broken:?}"
                );
            }
            // The program leaves this one out.
            has(
                text(&contract),
                &["evidence.alphaBearingImagePresented && luminance"],
            )
        },
    ),
    (
        "the native adapter watches its own window and gives up in time",
        || {
            let observer = hdr("wayland-surface-observer.hpp");
            has(
                observer,
                &[
                    "get_surface_feedback(colors.manager,platform->wlSurface())",
                    "output==self->mExpectedOutput",
                ],
            )?;
            // A second colour object on Qt's own surface is a protocol error.
            lacks(observer, &["wp_color_manager_v1_get_surface("])?;
            has(
                hdr("quickshell-window-candidate.hpp"),
                &[
                    "mDeadline.start(5000)",
                    "QPointer<QuickshellWindowCandidate> guiGuard",
                    "QObject::disconnect(mRenderConnection)",
                    "afterRendering,window,[window,token,guiGuard]",
                ],
            )
        },
    ),
    (
        "both Quickshell patches leave the bridge off and the usual build alone",
        || {
            // The generated C protocol code cannot take the C++ precompiled header, so it is a library of its own.
            let build = [
                "adapter\" OFF",
                "add_library(mios-hdr-wayland-protocols STATIC",
                "if (NOT MIOS_NATIVE_HDR_BRIDGE)",
            ];
            let installed = hdr("quickshell-dacfa9d-native-hdr.patch");
            has(installed, &build)?;
            has(
                installed,
                &[
                    "Build the MiOS per-surface FP16 admission adapter",
                    "POSITION_INDEPENDENT_CODE ON",
                    "emit hdrLinearActiveChanged(); // color-space dependent bindings first",
                ],
            )?;
            lacks(
                installed,
                &[r#"target_sources(quickshell-window PRIVATE "${header}" "${code}")"#],
            )?;

            let release = hdr("quickshell-4f508be-native-hdr.patch");
            has(release, &build)?;
            has(
                release,
                &[
                    "Q_PROPERTY(bool hdrLinearActive",
                    "bool nativeHdrPermitted = false;",
                    "bool nativeHdrLinearAuthored = false;",
                    "&& mColor.alpha()==0 && mUpdatesEnabled",
                    "mHdrState->epoch!=epoch",
                    "Retire the old native surface before painting encoded SDR",
                ],
            )?;
            let upstream = "setGraphicsConfiguration(graphicsConfig)";
            assert!(release.find(upstream).unwrap() < release.find("candidate->prepare").unwrap());
            lacks(release, &[&format!("-\tthis->window->{upstream}")])?;
            has(
                hdr("README.md"),
                &["4f508be500dea6e5732cc3d50382a0048b17e7b1"],
            )
        },
    ),
    (
        "the private Qt package needs its receipts and offers no Qt to the system",
        || {
            let script = text(PACKAGE);
            let gate = script
                .lines()
                .position(|l| l.contains("mios-hdr-probe canary"))
                .ok_or("no gate")?;
            assert!(script
                .lines()
                .take(gate)
                .all(|l| !l.contains("mktemp") && !l.contains("rpmbuild")));
            assert!(script.starts_with("#!/bin/bash\n") && script.contains("set -euo pipefail"));
            has(script, &["/receipts \"$stage\" ", "SDR_ABI_ONLY"])?;
            lacks(script, &["/receipts/qt-nested.log"])?;
            // The line as it stands finds miosd and the reviewed list, and refuses a folder without receipts.
            let recipe = repo().join(PACKAGE).parent().unwrap().display().to_string();
            let line = script
                .lines()
                .nth(gate)
                .unwrap()
                .replace("/receipts", "/nonexistent");
            let gate = run("bash").args([
                "-c",
                &format!("recipe='{recipe}' stage=/nonexistent\n{line}"),
            ]);
            gate.refused("private canary denied: not an ordinary confined file")?;
            let spec = hdr("packaging/mios-qtwayland-hdr-private.spec");
            has(
                spec,
                &[
                    "%global __provides_exclude_from ^%{_libdir}/mios-qtwayland-hdr-private/",
                    "CANARY-SCOPE.json",
                ],
            )
        },
    ),
];
