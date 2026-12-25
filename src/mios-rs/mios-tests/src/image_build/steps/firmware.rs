// AI-hint: Tests of what the scripts do for the firmware finder and the CI helpers.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_build_step/firmware.rs, tools/find-ovmf-firmware.sh, src/mios-rs/mios-tests/src/support.rs
// The volumes, varstores and key lists themselves are tested in audio_video_gpu/virtual_machines.rs.
use crate::support::*;
use std::{fs, path::Path};

/// One function of the firmware finder, with `folder` as its descriptor folder and first on PATH.
fn finder(folder: &Path, call: &str) -> Run {
    let script = format!("source tools/find-ovmf-firmware.sh; {call}");
    let run = run("bash").args(["-c", &script, "ovmf"]).args([folder]);
    run.env("OVMF_FWDESC_DIR", folder).path_first(folder)
}

/// A split-flash descriptor with one text replaced.
fn descriptor(from: &str, to: &str) -> String {
    r#"{"description": "both", "features": ["secure-boot", "acpi-s3"], "mapping": {"device": "flash", "mode": "split",
        "executable": {"filename": "/fw/CODE.fd", "format": "raw"}, "nvram-template": {"filename": "/fw/VARS.fd", "format": "qcow2"}}}"#
        .replacen(from, to, 1)
}

/// A 1 MiB qcow2 image as `qemu-img info` describes it, with one text replaced.
fn image_info(from: &str, to: &str) -> String {
    r#"{"virtual-size": 1048576, "format": "qcow2", "format-specific": {"type": "qcow2"}}"#
        .replacen(from, to, 1)
}

pub const CASES: &[Case] = &[
    (
        "the firmware finder lists whole split-flash descriptors only",
        || {
            let dir = tempfile::tempdir()?;
            let write = |name: &str, text: &str| write(&dir.path().join(name), text);
            let names = r#""filename": "/fw/CODE.fd""#;
            for (row, (from, to)) in [
                ("{", ""),
                ("{", "[] {"),
                (r#""flash""#, r#""memory""#),
                (r#""split""#, r#""combined""#),
                (r#""split""#, "null"),
                (names, r#""filename": """#),
                (names, r#""filename": 5"#),
                (names, r#""filename": "/fw/CODE\t.fd""#),
                (r#""raw""#, r#""vmdk""#),
                (r#""nvram-template""#, r#""other""#),
                (r#"["secure-boot", "#, r#"["secure boot", "#),
                (r#"["secure-boot", "acpi-s3"]"#, r#""secure-boot""#),
                (r#""both""#, "null"),
                (r#""both""#, r#""two\nlines""#),
            ]
            .iter()
            .enumerate()
            {
                write(&format!("{row:02}.json"), &descriptor(from, to));
            }
            write(".hidden.json", &descriptor("", ""));
            write("90.txt", &descriptor("", ""));
            write("60.json", &descriptor(r#""both""#, r#""""#));
            write(
                "50.json",
                &descriptor(r#"["secure-boot", "acpi-s3"]"#, "[]")
                    .replace(r#""mode": "split","#, ""),
            );
            let path = dir.path().display();
            let rest = "/fw/CODE.fd\t/fw/VARS.fd";
            assert_eq!(
                finder(dir.path(), "ovmf_descriptor_pairs").ok()?,
                format!("{path}/50.json\t{rest}\t-\traw:qcow2\tboth\n{path}/60.json\t{rest}\tacpi-s3,secure-boot\traw:qcow2\t-\n")
            );
            assert_eq!(
                finder(&dir.path().join("none"), "ovmf_descriptor_pairs").ok()?,
                ""
            );
            Ok(())
        },
    ),
    (
        "the firmware finder takes only a small qcow2 image without a backing file",
        || {
            let dir = tempfile::tempdir()?;
            let check = |info: &str| {
                finder(dir.path(), "ovmf_plain_qcow2 \"$2\"")
                    .args([info])
                    .done()
            };
            for (from, to) in [
                ("", ""),
                ("1048576", "67108864"),
                ("{", r#"{"backing-filename": null, "#),
            ] {
                assert_eq!(check(&image_info(from, to))?.code, 0, "{from} -> {to}");
            }
            for (from, to) in [
                ("{", ""),
                ("1048576", "0"),
                ("1048576", "67108865"),
                ("1048576", "18446744073709551616"),
                (r#""virtual-size""#, r#""size""#),
                (r#""format": "qcow2""#, r#""format": "raw""#),
                (r#""qcow2""#, r#""qcow2\n""#),
                ("{", r#"{"backing-filename": "\n", "#),
                ("{", r#"{"backing-filename": "/etc/hostname", "#),
                ("{", r#"{"backing-filename": "\n/etc/hostname", "#),
            ] {
                assert_eq!(check(&image_info(from, to))?.code, 1, "{from} -> {to}");
            }
            Ok(())
        },
    ),
    (
        "the firmware finder reads a qcow2 image through its raw copy and removes that",
        || {
            let dir = tempfile::tempdir()?;
            // Answers `info` and `check`; `convert` writes its target, the last argument, and says where.
            let qemu = "#!/bin/bash\ncase $1 in info) cat \"$0.info\" ;; convert) echo raw >\"${!#}\"; echo \"${!#}\" >\"$0.raw\" ;; esac\n";
            stand_in(dir.path(), "qemu-img", qemu);
            let image = dir.path().join("VARS.qcow2");
            fs::write(&image, b"QFI\xfb rest")?;
            let check = |info: String, why: &str| {
                fs::write(dir.path().join("qemu-img.info"), info)?;
                finder(dir.path(), "ovmf_validate_image \"$1/VARS.qcow2\" qcow2").refused(why)
            };
            check(image_info("1048576", "0"), "REJECT QCOW2_BACKING_OR_FORMAT")?;
            assert!(!dir.path().join("qemu-img.raw").exists());
            check(
                image_info("", ""),
                "REJECT INVALID_FIRMWARE invalid firmware-volume signature/size",
            )?;
            let copy = fs::read_to_string(dir.path().join("qemu-img.raw"))?;
            assert!(!Path::new(copy.trim()).exists(), "{copy} stays behind");
            Ok(())
        },
    ),
    ("without miosd the firmware finder proves nothing", || {
        let dir = tree(&["tools/find-ovmf-firmware.sh", "tools/lib/miosd.sh"]);
        // An installed miosd would stand in for the missing one, so the launcher itself fails here.
        stand_in(
            &dir.path().join("tools/lib"),
            "miosd.sh",
            "#!/bin/sh\nexit 127\n",
        );
        fs::write(dir.path().join("VARS.fd"), "x")?;
        for (call, why) in [
            (
                "ovmf_vars_enrollment VARS.fd",
                "UNKNOWN varstore parser not available",
            ),
            (
                "ovmf_validate_image VARS.fd raw",
                "REJECT IMAGE_UNVERIFIABLE",
            ),
        ] {
            finder(dir.path(), call).dir(dir.path()).refused(why)?;
        }
        Ok(())
    }),
];
