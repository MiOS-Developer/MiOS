// AI-hint: Tests: signed boot, kernel arguments and crash records, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/lib/greenboot/check/required.d/52-mios-composefs.sh, usr/lib/systemd/system-generators/mios-wsl-journald, usr/libexec/mios/mios-kdump
use crate::support::*;
use serde_json::{json, Value};
use std::{collections::BTreeMap, error::Error, fs, os::unix::fs::PermissionsExt, path::Path};

type Fallible<T> = Result<T, Box<dyn Error>>;
/// Drop-ins by file name, in the order they are read.
type DropIns = BTreeMap<String, String>;

const GREENBOOT: &str = "usr/lib/greenboot/check/required.d/52-mios-composefs.sh";
const CMDLINE: &str = "usr/lib/kernel/cmdline";

fn drop_ins(dir: &str) -> DropIns {
    let named = |path: &&str| (path[dir.len() + 1..].into(), text(path).into());
    let found = files(&format!(r"^{dir}/[^/]+\.(toml|conf)$"));
    found.iter().map(named).collect()
}

fn strings(value: &toml::Value) -> Vec<&str> {
    let list = value.as_array().unwrap();
    list.iter().map(|item| item.as_str().unwrap()).collect()
}

/// mios-boot-chain-verify's exit code and JSON answer.
fn verify(args: &[&str]) -> Fallible<(i32, Value)> {
    let done = miosd("mios-boot-chain-verify")
        .args(args)
        .args(["--json"])
        .done()?;
    let answer = serde_json::from_str(&done.out).map_err(|e| format!("{e}: {done:?}"))?;
    Ok((done.code, answer))
}

/// Runs the greenboot check on every kind of host; the first wrong outcome is the error.
fn greenboot(script: &str) -> Check {
    for (booted, verifier, code, says) in [
        (false, None, 0, "substrate-only"),
        (false, Some(0), 0, "substrate-only"),
        (false, Some(1), 0, "substrate-only"),
        (false, Some(3), 0, "substrate-only"),
        (true, None, 1, "verifier missing"),
        (true, Some(0), 0, "SUCCESS"),
        (true, Some(1), 1, "FAILURE"),
        (true, Some(3), 0, "could not measure"),
    ] {
        let dir = tempfile::tempdir()?;
        let mut script = script.to_owned();
        for (real, name) in [
            ("/run/ostree-booted", "booted"),
            ("/usr/libexec/mios/mios-boot-chain-verify", "verify"),
        ] {
            has(&script, &[real])?;
            script = script.replace(real, dir.path().join(name).to_str().unwrap());
        }
        if booted {
            write(&dir.path().join("booted"), "");
        }
        if let Some(code) = verifier {
            let body = format!("#!/bin/sh\necho \"probed $*\"\nexit {code}\n");
            stand_in(dir.path(), "verify", &body);
        }
        let done = run("bash").args(["-c", &script]).done()?;
        let asked = !booted || verifier.is_none() || done.out.contains("probed report --enforce");
        if done.code != code || !done.out.contains(says) || !asked {
            return Err(format!("booted={booted} verifier={verifier:?}: {done:?}").into());
        }
    }
    Ok(())
}

/// What is wrong with a [boot_trust] table.
fn trust_problems(trust: &toml::Value) -> Vec<String> {
    let list = |key| trust.get(key).map(strings).unwrap_or_default();
    let gate = trust.get("gate").and_then(|gate| gate.as_str());
    let (chain, modes) = (list("uki_chain"), list("composefs_modes"));
    let mut wrong = Vec::new();
    for (ok, why) in [
        (
            chain.contains(&"shim") && chain.last() == Some(&"signed-uki"),
            "uki_chain",
        ),
        (
            trust.get("mok_is_uki_evidence") == Some(&false.into()),
            "a module key is not UKI evidence",
        ),
        (
            modes.contains(&"verity") && modes.contains(&"signed"),
            "composefs_modes",
        ),
        (gate.is_some_and(|gate| repo().join(gate).is_file()), "gate"),
    ] {
        wrong.extend((!ok).then(|| why.to_owned()));
    }
    for change in ["upgrade", "rollback"] {
        for (tree, fates) in [
            ("usr", &["survives", "merged", "replaced", "lost"][..]),
            ("etc", &["survives", "merged", "replaced", "lost"]),
            ("var", &["survives"]),
        ] {
            let fate = trust
                .get("transitions")
                .and_then(|t| t.get(change)?.get(tree)?.as_str());
            if !fate.is_some_and(|fate| fates.contains(&fate)) {
                wrong.push(format!("{change}.{tree}"));
            }
        }
    }
    wrong
}

/// Tracked shipped files, generated ones aside, that name `word`.
fn naming(word: &str) -> Vec<&'static str> {
    let generated = ["automation/lib/globals.", "automation/manifest.json"];
    let mut found = files("^(usr/lib|usr/libexec|etc|automation)/|^Containerfile$");
    found.retain(|path| !generated.iter().any(|start| path.starts_with(start)));
    found.retain(|path| {
        fs::read(repo().join(path))
            .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains(word))
    });
    found
}

/// The kernel arguments the drop-ins give one architecture, in order.
fn kargs(drop_ins: &DropIns, arch: &str) -> Fallible<Vec<String>> {
    let mut all = Vec::new();
    for body in drop_ins.values() {
        let body: toml::Table = body.parse()?;
        let here = |arches: &toml::Value| strings(arches).contains(&arch);
        if body.get("match-architectures").is_none_or(here) {
            let own = body.get("kargs").map(strings).unwrap_or_default();
            all.extend(own.into_iter().map(String::from));
        }
    }
    Ok(all)
}

/// A checksum over the arguments of both architectures and every dracut line, in order.
fn boot_settings(kernel: &DropIns, dracut: &DropIns) -> Fallible<String> {
    let mut whole = String::new();
    for arch in ["x86_64", "aarch64"] {
        whole += &format!("{arch} {}\n", kargs(kernel, arch)?.join(" "));
    }
    let lines = dracut.values().flat_map(|body| body.lines());
    let lines = lines.filter(|line| !line.trim().is_empty() && !line.trim().starts_with('#'));
    whole += &format!("DRACUT\n{}", lines.collect::<Vec<_>>().join("\n"));
    Ok(run("sha256sum").input(&whole).ok()?[..64].into())
}

/// journald's setting on a host whose kernel names itself `release`, and what the generator wrote.
fn journald(release: Option<&str>, key: &str) -> Fallible<(Option<String>, usize)> {
    let dir = tempfile::tempdir()?;
    let (osrelease, runtime) = (dir.path().join("osrelease"), dir.path().join("run"));
    fs::create_dir(&runtime)?;
    if let Some(release) = release {
        write(&osrelease, &format!("{release}\n"));
    }
    run(repo().join("usr/lib/systemd/system-generators/mios-wsl-journald"))
        .args(["/nowhere/n", "/nowhere/e", "/nowhere/l"])
        .env("OSRELEASE_FILE", &osrelease)
        .env("JOURNALD_RUNTIME_DIR", &runtime)
        .ok()?;
    // A runtime file replaces a shipped one of the same name; the last value in name order wins.
    let mut conf = drop_ins("usr/lib/systemd/journald.conf.d");
    let mut written = 0;
    for file in fs::read_dir(&runtime)? {
        let file = file?;
        let name = file.file_name().into_string().unwrap();
        conf.insert(name, fs::read_to_string(file.path())?);
        written += 1;
    }
    let values = conf.values().flat_map(|c| unit_values(c, "Journal", key));
    Ok((values.last().map(str::to_lowercase), written))
}

fn executable(path: &str) -> bool {
    fs::metadata(repo().join(path)).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

const CASES: &[Case] = &[
    (
        "a changed or missing file of a real composefs image is found",
        || {
            for tool in ["mkcomposefs", "composefs-info"] {
                if !installed(tool) {
                    return skip(tool);
                }
            }
            let dir = tempfile::tempdir()?;
            let at = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
            let (source, store, image) = (at("source"), at("objects"), at("image.cfs"));
            for fill in ["A", "B", "C"] {
                // Large enough to be stored outside the image.
                write(
                    &Path::new(&source).join("usr/bin").join(fill),
                    &fill.repeat(9000),
                );
            }
            let made = run("mkcomposefs")
                .args([
                    &format!("--digest-store={store}"),
                    "--print-digest",
                    &source,
                    &image,
                ])
                .ok()?;
            let digest = miosd("mios-boot-chain-verify")
                .args(["digest", "--userspace-digest", &image])
                .ok()?;
            assert_eq!(
                digest.split_whitespace().next(),
                made.split_whitespace().last()
            );
            let objects = || {
                let from = ["objects", "--image", &image, "--basedir", &store];
                verify(&[&from[..], &["--userspace-digest"]].concat())
            };
            let (code, good) = objects()?;
            assert_eq!((code, &good["status"]), (0, &json!("pass")), "{good}");
            assert_eq!((&good["checked"], &good["bad"]), (&json!(3), &json!([])));

            let folder = fs::read_dir(&store)?.next().unwrap()?.path();
            let object = fs::read_dir(folder)?.next().unwrap()?.path();
            let mut bytes = fs::read(&object)?;
            bytes[4500] = 0xff;
            fs::remove_file(&object)?;
            fs::write(&object, bytes)?;
            for reason in ["digest mismatch", "missing"] {
                let (code, bad) = objects()?;
                assert_eq!((code, &bad["status"]), (1, &json!("fail")), "{bad}");
                assert_eq!(bad["boundary"], "backing-objects");
                assert_eq!(bad["bad"].as_array().unwrap().len(), 1, "{bad}");
                assert_eq!(bad["bad"][0]["reason"], reason);
                if reason != "missing" {
                    assert_ne!(bad["bad"][0]["expected"], bad["bad"][0]["measured"]);
                    fs::remove_file(&object)?;
                }
            }
            Ok(())
        },
    ),
    (
        "a real signed UKI fails exactly where it was changed",
        || {
            for tool in ["ukify", "sbsign", "sbverify", "openssl"] {
                if !installed(tool) {
                    return skip(tool);
                }
            }
            let list = |dir: &str| {
                fs::read_dir(dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
            };
            let kernel = list("/usr/lib/modules")
                .map(|dir| dir.join("vmlinuz"))
                .find(|k| k.is_file());
            let stub = list("/usr/lib/systemd/boot/efi")
                .any(|f| f.to_string_lossy().ends_with(".efi.stub"));
            let Some(kernel) = kernel.filter(|_| stub) else {
                return skip("no kernel image or no systemd EFI stub");
            };
            let dir = tempfile::tempdir()?;
            let at = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
            for name in ["signer", "stranger"] {
                let subject = format!("/CN=MiOS test {name}/");
                run("openssl")
                    .args([
                        "req", "-new", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
                    ])
                    .args(["-subj", &subject, "-keyout", &at(&format!("{name}.key"))])
                    .args(["-out", &at(&format!("{name}.crt"))])
                    .ok()?;
            }
            let (initrd, right, wrong) = (at("initrd.img"), at("cmdline"), at("other-cmdline"));
            fs::write(&initrd, [0u8; 4096])?;
            fs::write(&right, "console=tty0 mios.test=1\n")?;
            fs::write(&wrong, "console=tty0 mios.test=1 init=/bin/sh\n")?;
            let (signer, stranger) = (at("signer.crt"), at("stranger.crt"));
            let (signed, unsigned, flipped) =
                (at("signed.efi"), at("unsigned.efi"), at("flipped.efi"));
            let keys = [
                format!("--secureboot-private-key={}", at("signer.key")),
                format!("--secureboot-certificate={signer}"),
            ];
            for (output, keys) in [(&signed, &keys[..]), (&unsigned, &[])] {
                run("ukify")
                    .args(["build", "--cmdline=console=tty0 mios.test=1"])
                    .args([
                        format!("--linux={}", kernel.display()),
                        format!("--initrd={initrd}"),
                    ])
                    .args([format!("--output={output}")])
                    .args(keys)
                    .ok()?;
            }
            let mut bytes = fs::read(&signed)?;
            let middle = bytes.len() / 2;
            bytes[middle] ^= 0xff;
            fs::write(&flipped, bytes)?;
            for (uki, cert, cmdline, failed) in [
                (&signed, &signer, Some(&right), None),
                (&signed, &stranger, Some(&right), Some("uki-signature")),
                (&unsigned, &signer, None, Some("uki-signature")),
                (&signed, &signer, Some(&wrong), Some("uki-cmdline")),
                (&flipped, &signer, None, Some("uki-signature")),
                (&initrd, &signer, None, Some("uki-structure")),
            ] {
                let mut args = vec!["uki-verify", "--uki", uki, "--cert", cert];
                args.extend(
                    cmdline
                        .iter()
                        .flat_map(|file| ["--expect-cmdline-file", file]),
                );
                let (code, answer) = verify(&args)?;
                let boundaries = answer["failed_boundaries"].as_array().unwrap();
                assert_eq!(code, i32::from(failed.is_some()), "{answer}");
                assert_eq!(boundaries.len(), usize::from(failed.is_some()), "{answer}");
                assert_eq!(
                    boundaries.first().and_then(Value::as_str),
                    failed,
                    "{answer}"
                );
                if failed.is_none() {
                    assert_eq!(answer["status"], "pass");
                    for check in ["uki-structure", "uki-cmdline", "uki-signature"] {
                        assert_eq!(answer["checks"][check]["status"], "pass", "{check}");
                    }
                }
            }
            Ok(())
        },
    ),
    (
        "the boot check fails a measured breach and nothing else",
        || {
            assert!(executable(GREENBOOT));
            greenboot(text(GREENBOOT))
        },
    ),
    ("the boot check's own rules are each needed", || {
        for (rule, broken) in [
            ("does not hold\"; exit 1 ;;", "does not hold\" ;;"),
            ("report --enforce || rc=$?", "report --enforce || true"),
            (
                "missing at $verify\"; exit 1; fi",
                "missing at $verify\"; exit 0; fi",
            ),
            ("report --enforce", "report"),
            (
                "boundaries unverified\" ;;",
                "boundaries unverified\"; exit 1 ;;",
            ),
        ] {
            assert_eq!(text(GREENBOOT).matches(rule).count(), 1, "{rule}");
            let script = text(GREENBOOT).replace(rule, broken);
            assert!(greenboot(&script).is_err(), "accepted without: {rule}");
        }
        Ok(())
    }),
    ("the boot check lints clean", || {
        if !installed("shellcheck") {
            return skip("shellcheck");
        }
        run("shellcheck")
            .args(["--severity=warning", GREENBOOT])
            .ok()
            .map(drop)
    }),
    (
        "boot trust says what proves a signed boot and what each change does to a tree",
        || {
            let shipped = setting(&["boot_trust"]);
            assert_eq!(trust_problems(shipped), [""; 0]);
            for (key, value, why) in [
                (
                    "mok_is_uki_evidence",
                    toml::Value::from(true),
                    "a module key is not UKI evidence",
                ),
                (
                    "uki_chain",
                    toml::Value::from(vec!["shim", "grub"]),
                    "uki_chain",
                ),
                (
                    "composefs_modes",
                    toml::Value::from(vec!["verity"]),
                    "composefs_modes",
                ),
                ("gate", "nowhere.sh".into(), "gate"),
            ] {
                let mut broken = shipped.clone();
                broken[key] = value;
                assert_eq!(trust_problems(&broken), [why]);
            }
            for (change, tree) in [("upgrade", "etc"), ("rollback", "usr"), ("rollback", "var")] {
                let mut broken = shipped.clone();
                broken["transitions"][change][tree] = "assumed".into();
                assert_eq!(trust_problems(&broken), [format!("{change}.{tree}")]);
            }
            let empty = trust_problems(&toml::Value::Table(toml::Table::new()));
            assert_eq!(empty.len(), 10, "{empty:?}");
            Ok(())
        },
    ),
    ("the unsigned UKI path stays gone", || {
        assert!(naming("mios-boot-chain-verify").contains(&GREENBOOT));
        for name in ["mios-ukify-stage", "10-uki-promote"] {
            assert_eq!(files(name), [""; 0]);
            assert_eq!(naming(name), [""; 0], "{name}");
            // [scripts] is a register of file names; it starts nothing.
            for (key, value) in settings().iter().filter(|(key, _)| *key != "scripts") {
                lacks(&value.to_string(), &[name]).map_err(|e| format!("[{key}]: {e}"))?;
            }
        }
        Ok(())
    }),
    (
        "the shipped kernel command line has every CPU mitigation and no way around one",
        || {
            let tokens: Vec<_> = text(CMDLINE).split_whitespace().collect();
            let required = strings(setting(&["kargs", "cpu_mitigations", "required"]));
            assert!(required.len() >= 10);
            for wanted in required {
                let key = &wanted[..=wanted.find('=').unwrap()];
                let last = tokens.iter().rfind(|token| token.starts_with(key));
                assert_eq!(last, Some(&wanted));
            }
            for bad in strings(setting(&["kargs", "cpu_mitigations", "forbidden"])) {
                assert!(!tokens.contains(&bad), "{bad}");
            }
            Ok(())
        },
    ),
    (
        "the kernel arguments and dracut settings keep their values and order",
        || {
            // Update this only together with a wanted change of what the machine boots with.
            let known = "53d88b9693a5e3f67d7eab6a3e24e1c5540c2a6bd58b9100ddd75e248e7e5b73";
            let kernel = drop_ins("usr/lib/bootc/kargs.d");
            let dracut = drop_ins("usr/lib/dracut/dracut.conf.d");
            assert_eq!(boot_settings(&kernel, &dracut)?, known);
            assert!(dracut.len() == 1 && kernel.len() <= 13, "one file per kind");
            let budget = ["legibility", "file_budget", "domains", "data", "max_files"];
            assert!(setting(&budget).as_integer().unwrap() <= 703);
            let budget = setting(&["legibility", "max_tracked_files"]);
            assert!(budget.as_integer().unwrap() <= 4578);

            let mut changed = kernel.clone();
            let main = changed.get_mut("00-mios.toml").unwrap();
            *main = main.replacen("console=tty0", "console=tty1", 1);
            assert_ne!(changed, kernel);
            assert_ne!(boot_settings(&changed, &dracut)?, known);
            let mut reordered = dracut.clone();
            for body in reordered.values_mut() {
                *body = body.lines().rev().collect::<Vec<_>>().join("\n");
            }
            assert_ne!(boot_settings(&kernel, &reordered)?, known);
            let mut extra = dracut.clone();
            extra.insert("99-extra.conf".into(), "add_drivers+=\" x \"\n".into());
            assert_ne!(boot_settings(&kernel, &extra)?, known);
            Ok(())
        },
    ),
    (
        "the journal keeps the kernel log and syncs fast, except under WSL2",
        || {
            for release in [Some("7.3.3-ps5"), None] {
                let (kmsg, written) = journald(release, "ReadKMsg")?;
                assert!(kmsg.as_deref() != Some("no") && written == 0, "{release:?}");
            }
            let (kmsg, _) = journald(Some("6.6.87.2-microsoft-standard-WSL2"), "ReadKMsg")?;
            assert_eq!(kmsg.as_deref(), Some("no"));
            let sync = journald(Some("7.3.3-ps5"), "SyncIntervalSec")?.0;
            let sync = sync.ok_or("no SyncIntervalSec: the default is five minutes")?;
            let seconds: u32 = sync.trim_end_matches('s').trim().parse()?;
            assert!(seconds <= 30, "{sync}");
            Ok(())
        },
    ),
    (
        "a crash is kept in reserved memory and read back at boot",
        || {
            let arguments = kargs(&drop_ins("usr/lib/bootc/kargs.d"), "x86_64")?;
            let baked: Vec<_> = text(CMDLINE).split_whitespace().collect();
            for wanted in [
                "ramoops.mem_address=0x1f0000000",
                "ramoops.mem_size=0x1000000",
                "ramoops.record_size=262144",
                "ramoops.console_size=262144",
                "crashkernel=256M",
            ] {
                assert!(arguments.iter().any(|have| have == wanted), "{wanted}");
                assert!(baked.contains(&wanted), "not baked: {wanted}");
            }
            let unit = text("usr/lib/systemd/system/mios-pstore.service");
            let start = ["/usr/libexec/mios/mios-pstore --extract --purge"];
            assert_eq!(unit_values(unit, "Service", "ExecStart"), start);
            Ok(())
        },
    ),
    (
        "a crash dump is compressed into a folder that exists, then the machine restarts",
        || {
            let conf: Vec<_> = text("etc/kdump.conf").lines().collect();
            for wanted in ["path /var/crash", "extra_modules zstd", "default reboot"] {
                assert!(conf.contains(&wanted), "{wanted}");
            }
            assert!(conf
                .iter()
                .any(|line| line.starts_with("core_collector makedumpfile ")));
            let folders = text("usr/lib/tmpfiles.d/50-mios.conf");
            assert!(folders
                .lines()
                .any(|line| line.starts_with("d /var/crash ")));
            assert!(executable("automation/28-kdump-config.sh"));
            Ok(())
        },
    ),
    (
        "mios-kdump reports the reservation and compresses a dump",
        || {
            let kdump = |args: &[&str]| -> Fallible<Value> {
                let done = run(repo().join("usr/libexec/mios/mios-kdump"))
                    .env("MIOS_ROOT", repo())
                    .args(args)
                    .args(["--json"]);
                Ok(serde_json::from_str(&done.ok()?)?)
            };
            let status = kdump(&["status"])?;
            for (key, value) in [
                ("status", json!("ready")),
                ("crashkernel_reserved", json!(true)),
                ("config_present", json!(true)),
                ("compression", json!("zstd")),
            ] {
                assert_eq!(status[key], value, "{key}");
            }
            let dir = tempfile::tempdir()?;
            let core = dir.path().join("vmcore-test");
            write(&core, &"CORE".repeat(3000));
            let packed = kdump(&["compress", core.to_str().unwrap()])?;
            assert_eq!(packed["status"], "success");
            let size = fs::metadata(packed["compressed_path"].as_str().unwrap())?.len();
            assert!((1..12000).contains(&size) && !core.exists());
            Ok(())
        },
    ),
];
#[test]
fn cases() {
    table(CASES);
}
