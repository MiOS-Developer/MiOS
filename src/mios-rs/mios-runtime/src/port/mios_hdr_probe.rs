// AI-hint: The checks behind the transparent HDR proof: a Wayland trace, the captured alpha ramp, and the receipts of the private Qt canary package.
// AI-related: tests/fixtures/qs-hdr/README.md, src/quickshell/hdr/packaging/package-qt-private.sh, src/quickshell/hdr/packaging/verified-receipt.json
use crate::support::{float_repr, quiet_pipe, run, Outcome};
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::Write,
    path::Path,
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-hdr-probe", main)];

const USAGE: &str = "usage: mios-hdr-probe trace FILE | capture FILE | ramp FILE | canary RECEIPTS STAGE MANIFEST

trace    a WAYLAND_DEBUG=client log of the FP16 fixture shows an alpha-bearing linear surface presented
capture  save the two test-owned layer rectangles of the alpha ramp as PPM, or do not capture
ramp     the captured rectangle has more than 4 effective alpha levels over both known backdrops
canary   the receipts and binaries of the private Qt build are exactly the reviewed ones (no HDR release)";

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let verdict = match args[..] {
        ["-h" | "--help"] => {
            println!("{USAGE}");
            return 0;
        }
        ["trace", file] => trace(file),
        ["capture", file] => capture(Path::new(file)),
        ["ramp", file] => ramp(file),
        ["canary", receipts, stage, manifest] => canary(receipts, stage, manifest),
        _ => {
            eprintln!("{USAGE}");
            return 2;
        }
    };
    match verdict {
        Ok(accepted) => i32::from(!accepted),
        Err(error) => {
            eprintln!("mios-hdr-probe: {error}");
            1
        }
    }
}

// ---- trace -----------------------------------------------------------------------------------------------------------

fn trace(file: &str) -> Outcome<bool> {
    let text = fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
    let accepted = presented(&text)?;
    println!(
        "{}",
        if accepted {
            "FP16 alpha-bearing linear surface presented"
        } else {
            "FP16 evidence not established; retain SDR"
        }
    );
    Ok(accepted)
}

/// Whether the renderer really used FP16, and one surface committed an alpha-FP16 buffer with a ready linear
/// description and had that frame presented.
fn presented(trace: &str) -> Outcome<bool> {
    if !trace.contains("MIOS_FP16_RHI actual=1 supported=1 premul=1") {
        return Ok(false);
    }
    let alpha_fp16 = [b"AB4H", b"AR4H"].map(|name| u32::from_le_bytes(*name));
    let call = Regex::new(r"(\w+#[0-9]+)\.(\w+)\((.*?)\)").map_err(|e| e.to_string())?;
    let object = Regex::new(r"\w+#[0-9]+").map_err(|e| e.to_string())?;
    // Primaries and transfer function of each description being made; whether each made description is ready.
    let mut params: HashMap<&str, [&str; 2]> = HashMap::new();
    let mut descriptions: HashMap<&str, bool> = HashMap::new();
    // Colour object to surface; what the surface has set, and what its last commit made current.
    let mut colour_surfaces: HashMap<&str, &str> = HashMap::new();
    let (mut set, mut active) = (HashMap::new(), HashMap::new());
    let (mut attached, mut current) = (HashMap::new(), HashMap::new());
    let mut buffers: HashMap<&str, bool> = HashMap::new();
    let mut asked: HashMap<&str, &str> = HashMap::new();
    let mut committed: HashMap<&str, bool> = HashMap::new();
    for line in trace.lines() {
        let Some(found) = call.captures(line) else {
            continue;
        };
        let before = &line[..found.get(0).map_or(0, |all| all.start())];
        let (_, [on, event, args]) = found.extract();
        let ids: Vec<&str> = object.find_iter(args).map(|id| id.as_str()).collect();
        let kind = on.split('#').next().unwrap_or_default();
        match (before.contains("-> "), kind, event, &ids[..]) {
            (true, "wp_color_manager_v1", "create_parametric_creator", [new, ..]) => {
                params.insert(new, [""; 2]);
            }
            (true, "wp_color_manager_v1", "create_windows_scrgb", [new, ..]) => {
                descriptions.insert(new, false);
            }
            (true, "wp_color_manager_v1", "get_surface", [new, surface]) => {
                colour_surfaces.insert(new, surface);
            }
            (true, "wp_image_description_creator_params_v1", "set_primaries_named", _) => {
                params.entry(on).and_modify(|p| p[0] = args);
            }
            (true, "wp_image_description_creator_params_v1", "set_tf_named", _) => {
                params.entry(on).and_modify(|p| p[1] = args);
            }
            (true, "wp_image_description_creator_params_v1", "create", [new, ..]) => {
                // sRGB primaries, linear transfer.
                match params.remove(on) {
                    Some(["1", "5"]) => descriptions.insert(new, false),
                    Some(_) => descriptions.remove(new),
                    None => None,
                };
            }
            (false, "wp_image_description_v1", "ready", _) => {
                descriptions.entry(on).and_modify(|ready| *ready = true);
            }
            (false, "wp_image_description_v1", "failed", _) => {
                descriptions.remove(on);
            }
            (true, "wp_color_management_surface_v1", ..) => {
                let Some(surface) = colour_surfaces.get(on).copied() else {
                    continue;
                };
                match (event, &ids[..]) {
                    ("set_image_description", [description, ..]) => {
                        let ready = descriptions.get(description) == Some(&true);
                        set.insert(surface, ready);
                    }
                    ("unset_image_description", _) => {
                        set.insert(surface, false);
                    }
                    ("destroy", _) => {
                        // The surface goes back to the default colours.
                        set.insert(surface, false);
                        colour_surfaces.remove(on);
                    }
                    _ => {}
                }
            }
            (true, "zwp_linux_buffer_params_v1", "create_immed", [new, ..]) => {
                // New buffer, width, height, DRM format, flags.
                if let [_, _, _, format, _] = args.split(',').collect::<Vec<_>>()[..] {
                    let format = format.trim().parse::<u32>();
                    buffers.insert(new, format.is_ok_and(|f| alpha_fp16.contains(&f)));
                }
            }
            (true, "wl_buffer", "destroy", _) => {
                buffers.remove(on);
            }
            (true, "wp_presentation", "feedback", [surface, token]) => {
                asked.insert(token, surface);
                committed.remove(token);
            }
            (true, "wl_surface", "attach", _) => {
                let alpha = ids.first().and_then(|buffer| buffers.get(buffer));
                attached.insert(on, alpha == Some(&true));
            }
            (true, "wl_surface", "commit", _) => {
                active.extend(set.remove_entry(on));
                current.extend(attached.remove_entry(on));
                let good = active.get(on) == Some(&true) && current.get(on) == Some(&true);
                asked.retain(|token, surface| {
                    let ours = *surface == on;
                    if ours {
                        committed.insert(token, good);
                    }
                    !ours
                });
            }
            (true, "wl_surface", "destroy", _) => {
                for state in [&mut active, &mut set, &mut current, &mut attached] {
                    state.remove(on);
                }
            }
            (false, "wp_presentation_feedback", "presented", _) => {
                if committed.remove(on) == Some(true) {
                    return Ok(true);
                }
            }
            (false, "wp_presentation_feedback", "discarded", _) => {
                committed.remove(on);
                asked.remove(on);
            }
            _ => {}
        }
    }
    Ok(false)
}

// ---- capture ---------------------------------------------------------------------------------------------------------

/// x, y, width, height.
type Rect = [i64; 4];

/// The output and rectangle the two test layers share, unless another top layer touches it.
fn proof_area(layers: &Value) -> Option<(&str, Rect)> {
    const OURS: [(&str, i64); 2] = [
        ("mios-fp16-ramp-backdrop", 2),
        ("mios-fp16-ramp-overlay", 3),
    ];
    let mut found: [Option<(&str, Rect)>; 2] = [None; 2];
    let mut others = Vec::new();
    for (output, monitor) in layers.as_object()? {
        let levels = monitor.get("levels").and_then(Value::as_object);
        for (level, surfaces) in levels.into_iter().flatten() {
            let level: i64 = level.trim().parse().ok()?;
            for surface in surfaces.as_array()? {
                let side = |key| surface.get(key).and_then(Value::as_i64);
                let (Some(x), Some(y), Some(w), Some(h)) =
                    (side("x"), side("y"), side("w"), side("h"))
                else {
                    continue;
                };
                let here = (output.as_str(), [x, y, w, h]);
                let name = surface.get("namespace").and_then(Value::as_str);
                match OURS.iter().position(|ours| Some(ours.0) == name) {
                    Some(at) if found[at].is_some() || level != OURS[at].1 => return None,
                    Some(at) => found[at] = Some(here),
                    None if level >= 2 => others.push(here),
                    None => {}
                }
            }
        }
    }
    let [Some(area), Some(overlay)] = found else {
        return None;
    };
    let (output, [x, y, w, h]) = area;
    let touches = |(other, [ox, oy, ow, oh]): &(&str, Rect)| {
        *other == output && x < ox + ow && *ox < x + w && y < oy + oh && *oy < y + h
    };
    (overlay == area && (w, h) == (32, 16) && !others.iter().any(touches)).then_some(area)
}

fn sample() -> Option<(String, Rect)> {
    let limit = Some(Duration::from_secs(1));
    let done = run(&["hyprctl", "-j", "layers"], None, limit).ok()?;
    let layers = serde_json::from_slice(&done.stdout).ok()?;
    let (output, rect) = proof_area(&layers).filter(|_| done.code == 0 && !done.timed_out)?;
    Some((output.to_owned(), rect))
}

/// Never reads the full desktop, a foreign window, or a region without both proof surfaces.
fn capture(file: &Path) -> Outcome<bool> {
    let pause = || std::thread::sleep(Duration::from_millis(100));
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        // Two equal observations come before any capture.
        let area = sample();
        pause();
        if let Some(area) = area.filter(|area| sample().as_ref() == Some(area)) {
            let (output, [x, y, w, h]) = &area;
            let region = format!("{x},{y} {w}x{h}");
            let grim = [
                "grim", "-o", output, "-s", "1", "-t", "ppm", "-g", &region, "-",
            ];
            let shot = run(&grim, None, Some(Duration::from_secs(2)));
            if let Some(shot) = shot.ok().filter(|s| s.code == 0 && !s.timed_out) {
                // A layer that left while the picture was taken may have uncovered something else.
                if sample().as_ref() != Some(&area) {
                    break;
                }
                let new = fs::File::create_new(file);
                if new.and_then(|mut f| f.write_all(&shot.stdout)).is_ok() {
                    println!("controlled proof area {output} {region}");
                    return Ok(true);
                }
            }
        }
        pause();
    }
    println!("No stable exclusively test-owned layer rectangle; not captured");
    Ok(false)
}

// ---- ramp ------------------------------------------------------------------------------------------------------------

fn ramp(file: &str) -> Outcome<bool> {
    let bytes = fs::read(file).map_err(|e| format!("{file}: {e}"))?;
    let image = image::load_from_memory(&bytes).map_err(|e| format!("{file}: {e}"))?;
    let [upper, lower] = stripes(&image.to_rgb8())?;
    for (name, values) in [("dark", &upper), ("light", &lower)] {
        let values = values.map(|v| float_repr(format!("{v:.2}").parse().unwrap_or(v)));
        println!("{name} backdrop: {}", values.join(" "));
    }
    let accepted = fine_alpha(&upper, &lower);
    println!(
        "{}",
        if accepted {
            "fine effective compositor alpha passed"
        } else {
            "fine alpha not established"
        }
    );
    Ok(accepted)
}

/// The brightness of the eight stripes over the dark and over the light backdrop.
fn stripes(image: &image::RgbImage) -> Outcome<[[f64; 8]; 2]> {
    if image.dimensions() != (32, 16) {
        return Err("expected exact controlled rectangle 32x16".into());
    }
    // Away from the stripe edges, where scaling and filtering mix two of them.
    Ok([[3, 4, 5], [11, 12, 13]].map(|rows| {
        std::array::from_fn(|i| {
            let columns = [4 * i as u32 + 1, 4 * i as u32 + 2];
            let pixels = columns.iter().flat_map(|x| rows.map(|y| (*x, y)));
            let level = |(x, y)| image.get_pixel(x, y).0.iter().map(|c| f64::from(*c)).sum();
            let mut levels: Vec<f64> = pixels.map(level).map(|sum: f64| sum / 3.0).collect();
            levels.sort_by(f64::total_cmp);
            (levels[2] + levels[3]) / 2.0
        })
    }))
}

fn fine_alpha(upper: &[f64; 8], lower: &[f64; 8]) -> bool {
    // Eight levels are drawn and at most two may tie, so the 2-bit alpha of HDR10 cannot pass.
    let levels = |values: &[f64; 8]| {
        let rounded = values.map(|v| v.round_ties_even() as i64);
        BTreeSet::from(rounded).len()
    };
    let rising = |v: &[f64; 8], sign: f64| v.windows(2).all(|w| sign * (w[1] - w[0]) >= -2.0);
    lower[0] - upper[0] >= 32.0
        && (lower[7] - upper[7]).abs() <= 5.0
        && upper[7] - upper[0] >= 8.0
        && lower[0] - lower[7] >= 8.0
        && levels(upper) >= 6
        && levels(lower) >= 6
        && rising(upper, 1.0)
        && rising(lower, -1.0)
}

// ---- canary ----------------------------------------------------------------------------------------------------------

/// Every receipt of the reviewed run and the lines it must have.
const RECEIPTS: [(&str, &[&str]); 9] = [
    ("qt-hdr-stage/sha256", &[]),
    (
        "qt-abi-retry.log",
        &[
            "MIOS_QT_TARGET_ABI_RETRY_COMPLETE",
            "Removed dynamic-symbol ABI count: 0",
            "Added dynamic-symbol ABI count: 0",
        ],
    ),
    (
        "qt-nested7-systemd-receipt.txt",
        &["ActiveState=inactive", "Result=success", "ExecMainStatus=0"],
    ),
    (
        "qt-nested-proof/stock.log",
        &[
            "MIOS_QT_QPA_LOADED_PATH stock plugin=0 library=0",
            "MIOS_QT_NESTED_PLAIN_WAYLAND_PASS stock abi=0 no unsolicited HDR epoch",
        ],
    ),
    (
        "qt-nested-proof/candidate.log",
        &[
            "MIOS_QT_QPA_LOADED_PATH private plugin=1 library=1",
            "MIOS_QT_NESTED_PLAIN_WAYLAND_PASS candidate abi=1 no unsolicited HDR epoch",
        ],
    ),
    (
        "qt-nested-proof/linear-receipt.log",
        &[
            "MIOS_QT_QPA_LOADED_PATH private plugin=1 library=1",
            "MIOS_FP16_RHI actual=0 supported=0 premul=1",
            "MIOS_QT_LINEAR_CAPABILITY_UNPROVEN epoch=1 assigned=0 rhi=4",
        ],
    ),
    ("qt-nested-proof/linear-exit-status", &[]),
    (
        "qt-nested-proof/isolated-candidate/qt.conf",
        &["[Paths]", "Plugins=/receipts/qt-hdr-stage/plugins"],
    ),
    (
        "qt-nested-final.log",
        &[
            "MIOS_QT_NESTED_WAYLAND_RECEIPT_ABI_SDR_ONLY_PASS",
            "MIOS_QT_NESTED_LINEAR_RESULT=21 (not a physical HDR claim)",
            "MIOS_QT_NESTED_ABI_PROOF_COMPLETE",
        ],
    ),
];
const BINARIES: [&str; 2] = [
    "lib/libQt6WaylandClient.so.6.12.1",
    "plugins/platforms/libqwayland.so",
];

fn canary(receipts: &str, stage: &str, manifest: &str) -> Outcome<bool> {
    let check = || {
        let text = fs::read_to_string(manifest).map_err(|e| format!("{manifest}: {e}"))?;
        let manifest = serde_json::from_str(&text)?;
        reviewed(Path::new(receipts), Path::new(stage), &manifest)
    };
    check().map_err(|error| format!("private canary denied: {error}"))?;
    println!("MIOS_QT_PRIVATE_SDR_ABI_PACKAGE_GATE_PASS_LINEAR_UNSUPPORTED");
    Ok(true)
}

/// Refuses anything but the reviewed Fedora 45 build with exactly its receipts.
fn reviewed(receipts: &Path, stage: &Path, manifest: &Value) -> Outcome<()> {
    let real = |dir: &Path| dir.canonicalize().unwrap_or_else(|_| dir.into());
    let (receipts, stage) = (real(receipts), real(stage));
    let target = [
        ("platform", "fedora-45-x86_64"),
        ("qt_evr", "6.12.1-1.fc45"),
        ("scope", "private-sdr-abi-canary-only"),
        ("linear", "unsupported-fail-closed"),
    ];
    if manifest["schema"] != 1 || target.iter().any(|(key, value)| manifest[*key] != *value) {
        return Err("unexpected canary scope or target".into());
    }
    let sums = |key: &str, names: &[&str]| -> Outcome<BTreeMap<String, String>> {
        let rows = manifest[key].as_object().into_iter().flatten();
        let sum = |(name, sum): (&String, &Value)| (name.clone(), sum.as_str().map(String::from));
        let rows: BTreeMap<_, _> = rows.map(sum).collect();
        let same = rows.keys().map(String::as_str).collect::<BTreeSet<_>>()
            == names.iter().copied().collect();
        let rows = rows.into_iter().map(|(name, sum)| Some((name, sum?)));
        let rows: Option<BTreeMap<_, _>> = rows.collect();
        let wrong = "incomplete or unexpected evidence set";
        Ok(rows.filter(|_| same).ok_or(wrong)?)
    };
    let files = sums("files", &RECEIPTS.map(|receipt| receipt.0))?;
    let binaries = sums("binaries", &BINARIES)?;
    let mut read = BTreeMap::new();
    for (name, sum) in &files {
        read.insert(name.as_str(), confined(&receipts, name, sum)?);
    }
    let text = |name: &str| -> Outcome<&str> {
        let bytes = read.get(name).map_or(&[][..], Vec::as_slice);
        Ok(std::str::from_utf8(bytes).map_err(|e| format!("{name}: {e}"))?)
    };
    let require = |name: &str, line: &str| -> Outcome<()> {
        if text(name)?.lines().any(|have| have == line) {
            return Ok(());
        }
        Err(format!("missing exact receipt line: {line}").into())
    };
    for (name, sum) in &binaries {
        confined(&stage, name, sum)?;
        require(
            "qt-hdr-stage/sha256",
            &format!("{sum}  /receipts/qt-hdr-stage/{name}"),
        )?;
    }
    for (name, lines) in RECEIPTS {
        lines.iter().try_for_each(|line| require(name, line))?;
    }
    // 21 says the linear probe found no support; any other result was never reviewed.
    if text("qt-nested-proof/linear-receipt.log")?.contains("MIOS_QT_REAL_ASSIGNMENT_RECEIPT")
        || text("qt-nested-proof/linear-exit-status")? != "21\n"
    {
        return Err("unexpected linear proof result".into());
    }
    if !text("qt-nested-final.log")?.ends_with("MIOS_QT_NESTED_ABI_PROOF_COMPLETE\n") {
        return Err("final nested run did not terminate successfully".into());
    }
    Ok(())
}

/// The bytes of an ordinary file below `root`, reached through no link, with this checksum.
fn confined(root: &Path, name: &str, sum: &str) -> Outcome<Vec<u8>> {
    let path = root.join(name);
    if path.canonicalize().ok().as_ref() != Some(&path) || !path.is_file() {
        return Err(format!("not an ordinary confined file: {name}").into());
    }
    let bytes = fs::read(&path).map_err(|e| format!("{name}: {e}"))?;
    if format!("{:x}", Sha256::digest(&bytes)) != sum {
        return Err(format!("SHA256 mismatch: {name}").into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;
    use serde_json::json;

    const TRACE: &str = "
MIOS_FP16_RHI actual=1 supported=1 premul=1
 -> wp_color_manager_v1#25.create_parametric_creator(new id wp_image_description_creator_params_v1#38)
 -> wp_image_description_creator_params_v1#38.set_primaries_named(1)
 -> wp_image_description_creator_params_v1#38.set_tf_named(5)
 -> wp_image_description_creator_params_v1#38.create(new id wp_image_description_v1#39)
 -> wp_color_manager_v1#25.get_surface(new id wp_color_management_surface_v1#40, wl_surface#35)
wp_image_description_v1#39.ready(3)
 -> wp_color_management_surface_v1#40.set_image_description(wp_image_description_v1#39, 0)
 -> zwp_linux_buffer_params_v1#77.create_immed(new id wl_buffer#78, 8, 8, FOURCC, 0)
 -> wl_surface#35.attach(wl_buffer#78, 0, 0)
 -> wp_presentation#48.feedback(wl_surface#35, new id wp_presentation_feedback#98)
 -> wl_surface#35.commit()
wp_presentation_feedback#98.presented(0,1,2,3,4,5,6)
";

    #[test]
    fn only_a_presented_linear_alpha_fp16_surface_is_evidence() {
        let seen = |edits: &[(&str, &str)]| {
            let mut trace = TRACE.to_owned();
            for (from, to) in edits {
                assert!(trace.contains(from), "the trace has no {from}");
                trace = trace.replace(from, to);
            }
            let ab4h = u32::from_le_bytes(*b"AB4H").to_string();
            presented(&trace.replace("FOURCC", &ab4h)).unwrap()
        };
        assert!(seen(&[]));
        for (fourcc, good) in [
            (b"AR4H", true),
            (b"AB30", false),
            (b"XB4H", false),
            (b"XR30", false),
            (b"AR24", false),
        ] {
            let number = u32::from_le_bytes(*fourcc).to_string();
            assert_eq!(seen(&[("FOURCC", &number)]), good, "{fourcc:?}");
        }
        let commit = " -> wl_surface#35.commit()";
        let unset =
            format!(" -> wp_color_management_surface_v1#40.unset_image_description()\n{commit}");
        let attach = " -> wl_surface#35.attach";
        let freed = format!(" -> wl_buffer#78.destroy()\n{attach}");
        for (from, to) in [
            ("actual=1", "actual=0"),
            ("premul=1", "premul=0"),
            ("#40, wl_surface#35)", "#40, wl_surface#36)"),
            ("set_tf_named(5)", "set_tf_named(11)"),
            ("set_primaries_named(1)", "set_primaries_named(6)"),
            (".ready(3)", ".failed(0, no)"),
            (commit, ""),
            (".presented(0,1,2,3,4,5,6)", ".discarded()"),
            (commit, &unset),
            (attach, &freed),
        ] {
            assert!(!seen(&[(from, to)]), "accepted with {from} as {to:?}");
        }
        // The other factory for a linear description.
        let start = TRACE.find(" -> wp_color_manager_v1#25.create_p").unwrap();
        let end = TRACE.find(" -> wp_color_manager_v1#25.get_s").unwrap();
        let scrgb =
            " -> wp_color_manager_v1#25.create_windows_scrgb(new id wp_image_description_v1#39)\n";
        assert!(seen(&[(&TRACE[start..end], scrgb)]));
    }

    #[test]
    fn only_the_two_test_layers_are_captured() {
        let layer = |name: &str, x: i64, w: i64| json!({"namespace": name, "x": x, "y": 1424, "w": w, "h": 16});
        let area = |backdrop: Vec<Value>, overlay: Vec<Value>| {
            let layers = json!({"HDMI-A-1": {"levels": {"2": backdrop, "3": overlay}}});
            proof_area(&layers).map(|(output, rect)| (output.to_owned(), rect))
        };
        let back = layer("mios-fp16-ramp-backdrop", 2528, 32);
        let front = layer("mios-fp16-ramp-overlay", 2528, 32);
        let good = Some(("HDMI-A-1".to_owned(), [2528, 1424, 32, 16]));
        assert_eq!(area(vec![back.clone()], vec![front.clone()]), good);
        let beside = layer("mios-dock", 2496, 32);
        assert_eq!(area(vec![back.clone(), beside], vec![front.clone()]), good);
        for (backdrop, overlay) in [
            (
                vec![back.clone()],
                vec![front.clone(), layer("other", 2528, 32)],
            ),
            (
                vec![back.clone()],
                vec![front.clone(), layer("other", 2559, 9)],
            ),
            (vec![back.clone()], vec![]),
            (vec![back.clone()], vec![front.clone(), front.clone()]),
            (vec![front.clone()], vec![back.clone()]),
            (
                vec![back.clone()],
                vec![layer("mios-fp16-ramp-overlay", 2527, 32)],
            ),
        ] {
            assert_eq!(
                area(backdrop.clone(), overlay.clone()),
                None,
                "{backdrop:?} {overlay:?}"
            );
        }
    }

    #[test]
    fn a_ramp_needs_fine_steps_over_both_backdrops() {
        let upper = [0, 10, 20, 30, 40, 50, 60, 70].map(f64::from);
        let lower = [220, 199, 178, 157, 136, 115, 94, 70].map(f64::from);
        let mut back = lower;
        back.reverse();
        assert!(fine_alpha(&upper, &lower));
        assert!(!fine_alpha(
            &[0, 0, 23, 23, 47, 47, 70, 70].map(f64::from),
            &[220, 220, 170, 170, 120, 120, 70, 70].map(f64::from),
        ));
        assert!(!fine_alpha(&upper, &lower.map(|v| v + 16.0)));
        assert!(!fine_alpha(&upper, &back));

        // The same levels read back from a captured picture.
        let shot = image::RgbImage::from_fn(32, 16, |x, y| {
            let row = if y < 8 { &upper } else { &lower };
            image::Rgb([row[x as usize / 4] as u8; 3])
        });
        assert_eq!(stripes(&shot).unwrap(), [upper, lower]);
        let wide = image::RgbImage::new(33, 16);
        assert!(stripes(&wide).unwrap_err().to_string().contains("32x16"));
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ramp.ppm");
        let ppm = [b"P6\n32 16\n255\n", shot.as_raw().as_slice()].concat();
        fs::write(&file, ppm).unwrap();
        assert!(ramp(file.to_str().unwrap()).unwrap());
    }

    #[test]
    fn the_canary_package_takes_only_the_reviewed_receipts() {
        let sum = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
        // Changes one receipt, `rehashed` in the manifest too or not, and returns the verdict.
        let verdict = |file: &str, from: &str, to: &str, rehashed: bool| {
            let dir = tempfile::tempdir().unwrap();
            let stage = dir.path().join("qt-hdr-stage");
            let write = |path: &Path, text: &str| {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            };
            let shipped =
                include_str!("../../../../quickshell/hdr/packaging/verified-receipt.json");
            let mut manifest: Value = serde_json::from_str(shipped).unwrap();
            let mut list = String::new();
            for name in BINARIES {
                write(&stage.join(name), name);
                manifest["binaries"][name] = sum(name.as_bytes()).into();
                let sum = sum(name.as_bytes());
                list.push_str(&format!("{sum}  /receipts/qt-hdr-stage/{name}\n"));
            }
            for (name, lines) in RECEIPTS {
                let text = match name {
                    "qt-hdr-stage/sha256" => list.clone(),
                    "qt-nested-proof/linear-exit-status" => "21\n".into(),
                    _ => lines.join("\n") + "\n",
                };
                let path = dir.path().join(name);
                write(&path, &text);
                manifest["files"][name] = sum(text.as_bytes()).into();
                if name == file {
                    assert!(text.contains(from), "{name} has no {from}");
                    let text = text.replacen(from, to, 1);
                    write(&path, &text);
                    if rehashed {
                        manifest["files"][name] = sum(text.as_bytes()).into();
                    }
                }
            }
            match file {
                "manifest" => manifest[from] = to.into(),
                "extra" => manifest["files"]["more"] = "".into(),
                "link" => {
                    fs::rename(stage.join(BINARIES[0]), dir.path().join("real")).unwrap();
                    std::os::unix::fs::symlink("../../real", stage.join(BINARIES[0])).unwrap();
                }
                _ if file == BINARIES[1] => write(&stage.join(file), "different"),
                _ => {}
            }
            reviewed(dir.path(), &stage, &manifest).map_err(|e| e.to_string())
        };
        assert_eq!(verdict("", "", "", false), Ok(()));
        let (last, linear) = ("qt-nested-final.log", "qt-nested-proof/linear-receipt.log");
        for (file, from, to, rehashed, why) in [
            (
                "qt-nested-proof/candidate.log",
                "plugin=1",
                "plugin=0",
                true,
                "missing exact receipt line",
            ),
            (BINARIES[1], "", "", false, "SHA256 mismatch"),
            (
                last,
                "COMPLETE\n",
                "COMPLETE\nforged\n",
                false,
                "SHA256 mismatch",
            ),
            (
                last,
                "COMPLETE\n",
                "COMPLETE\nforged\n",
                true,
                "did not terminate",
            ),
            (
                "qt-nested-proof/linear-exit-status",
                "21",
                "0",
                true,
                "unexpected linear",
            ),
            (
                linear,
                "MIOS",
                "MIOS_QT_REAL_ASSIGNMENT_RECEIPT\nMIOS",
                true,
                "unexpected linear",
            ),
            (
                "manifest",
                "scope",
                "production",
                false,
                "unexpected canary scope",
            ),
            ("extra", "", "", false, "unexpected evidence set"),
            ("link", "", "", false, "not an ordinary confined file"),
        ] {
            let error = verdict(file, from, to, rehashed).unwrap_err();
            assert!(error.contains(why), "{file} {from}: {error}");
        }
    }
}
