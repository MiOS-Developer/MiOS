// AI-hint: Tests of what the image ships as: the declared formats, the disk layout, the ISO and WSL recipes, deltas, the smoke checks and the Justfile recipes that build them.
// AI-related: usr/share/mios/mios.toml, usr/libexec/mios/mios-wsl-export, tests/bake-smoke.sh, tools/audit-image-provisioning.py, Justfile
use crate::support::*;
use regex::Regex;
use std::{fs, path::Path};
use toml::Value;

const TOML: &str = "usr/share/mios/mios.toml";
const OS_RELEASE: &str = "usr/lib/os-release";
const DRIFT: &str = "automation/98-drift-checks.sh";
const DISK: &str = "usr/lib/image-builder/bootc/disk.yaml";
const WSL_CONF: &str = "etc/wsl-distribution.conf";
const USERS: &str = "org.fedoraproject.Anaconda.Modules.Users";

/// A copy of a setting with the value at `path` replaced, or removed for `None`.
fn with(base: &Value, path: &[&str], new: Option<Value>) -> Value {
    let mut copy = base.clone();
    let (last, above) = path.split_last().unwrap();
    let mut here = &mut copy;
    for key in above {
        here = here.get_mut(*key).unwrap();
    }
    let table = here.as_table_mut().unwrap();
    match new {
        Some(value) => table.insert((*last).into(), value),
        None => table.remove(*last),
    };
    copy
}

/// The shipped setting has no problem, and each planted change has the named one.
fn both_ways(
    shipped: &Value,
    problems: fn(&Value) -> Vec<String>,
    planted: &[(&[&str], Option<Value>, &str)],
) -> Check {
    let found = problems(shipped);
    if !found.is_empty() {
        return Err(found.join("; ").into());
    }
    for (path, value, want) in planted {
        has(
            &problems(&with(shipped, path, value.clone())).join("; "),
            &[want],
        )
        .map_err(|e| format!("{path:?} = {value:?}: {e}"))?;
    }
    Ok(())
}

fn strings(list: &Value) -> Vec<&str> {
    let list = list.as_array().unwrap().iter();
    list.map(|item| item.as_str().unwrap()).collect()
}

fn unproven_formats(formats: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for (name, spec) in formats.as_table().unwrap() {
        if !spec.is_table() {
            continue;
        }
        let get = |key| spec.get(key).and_then(Value::as_str).unwrap_or("").trim();
        let reason = !get("boot_unexercised_reason").is_empty();
        match get("boot_proof") {
            "unexercised" if !reason => out.push(format!("{name}: unexercised with no reason")),
            "unexercised" => {}
            "booted" => {
                if reason {
                    out.push(format!("{name}: booted, with a reason why not"));
                }
                if get("status") != "shipping" {
                    out.push(format!("{name}: booted yet not shipping"));
                }
                // A build that succeeded is no proof: CI has to boot the format.
                let ci = setting(&["ci", "artifacts"]).get(name);
                if ci.and_then(Value::as_bool) != Some(true) {
                    out.push(format!("{name}: booted, but CI does not run it"));
                }
            }
            other => out.push(format!("{name}: boot_proof is {other:?}")),
        }
    }
    out
}

fn rechunk_problems(build: &Value) -> Vec<String> {
    let Some(recipe) = build.get("rechunk") else {
        return vec!["no recipe".into()];
    };
    let get = |key| recipe.get(key).and_then(Value::as_str).unwrap_or("");
    let on_push = |v: &Value| v.as_array().is_some_and(|l| l.contains(&"push".into()));
    let some = |v: &Value| v.as_table().is_some_and(|t| !t.is_empty());
    let checks = [
        (
            recipe.get("reuse_previous") == Some(&true.into())
                && get("previous_ref").ends_with(":latest"),
            "must reuse the previous :latest",
        ),
        (get("output_name") == "same", "must keep the name"),
        (
            get("xattr_stage") == "bake"
                && get("xattr_key") == "user.component"
                && recipe.get("xattr_components").is_some_and(some),
            "user.component must be set in the bake",
        ),
        (
            recipe.get("fail_closed_events").is_some_and(on_push),
            "a failure on main must fail the job",
        ),
        (
            recipe.get("rechunk_max_layers").is_none(),
            "restates rechunk_max_layers",
        ),
    ];
    let bad = checks.iter().filter(|(ok, _)| !ok);
    bad.map(|(_, why)| (*why).to_owned()).collect()
}

fn composefs_problems(composefs: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if composefs.get("backend") != Some(&"ostree".into()) {
        out.push("backend is not ostree".into());
    }
    let blockers = strings(&composefs["blockers"]).join(" ");
    for wanted in ["2540", "boot counting"] {
        if !blockers.contains(wanted) {
            out.push(format!("blockers omit {wanted}"));
        }
    }
    out
}

/// Lines that set a variable a later line of the same recipe reads: every line is a shell of its own.
fn lost_variables(justfile: &str) -> Vec<usize> {
    let set = Regex::new(r"^\s+@?([A-Za-z_]\w*)=").unwrap();
    let (mut lost, mut body, mut in_text) = (Vec::new(), Vec::new(), false);
    let mut finish = |body: &mut Vec<(usize, &str)>| {
        let script = body
            .first()
            .is_some_and(|(_, l)| l.trim().starts_with("#!"));
        for (i, (number, line)) in body.iter().enumerate().filter(|_| !script) {
            let Some(hit) = set
                .captures(line)
                .filter(|_| !line.trim_end().ends_with('\\'))
            else {
                continue;
            };
            let read = Regex::new(&format!(r"\$\{{?{}\b", &hit[1])).unwrap();
            if body[i + 1..].iter().any(|(_, later)| read.is_match(later)) {
                lost.push(*number);
            }
        }
        body.clear();
    };
    for (i, line) in justfile.lines().enumerate() {
        let turns = line.matches("'''").count() % 2 == 1;
        if in_text || turns {
            finish(&mut body);
            in_text ^= turns;
        } else if line.starts_with([' ', '\t']) {
            body.push((i + 1, line));
        } else if !line.trim().is_empty() {
            finish(&mut body);
        }
    }
    finish(&mut body);
    lost
}

/// `just` on the shipped Justfile in a scratch tree, with a podman that logs its calls and keeps the Containerfile.
fn just(files: &[(&str, &str)]) -> Result<(tempfile::TempDir, Run), Box<dyn std::error::Error>> {
    if !installed("just") {
        skip("just is not installed")?;
    }
    let dir = tempfile::tempdir()?;
    let at = dir.path();
    for link in ["usr", "tools", "VERSION"] {
        std::os::unix::fs::symlink(repo().canonicalize()?.join(link), at.join(link))?;
    }
    for (name, content) in files {
        write(&at.join(name), content);
    }
    stand_in(
        &at.join("bin"),
        "podman",
        "#!/bin/sh\necho \"$@\" >> \"$TMPDIR/calls\"\nwhile [ $# -gt 0 ]; do [ \"$1\" = -f ] && cp \"$2\" \"$TMPDIR/built\"; shift; done\nexit 0\n",
    );
    let run = run("just")
        .args(["--justfile", "Justfile", "--working-directory"])
        .args([at])
        .path_first(&at.join("bin"))
        .env("TMPDIR", at)
        .env("XDG_RUNTIME_DIR", at);
    Ok((dir, run))
}

/// Packs these files with `flags` into `dir`/`name`.
fn tar(dir: &Path, name: &str, flags: &str, files: &[(&str, &str)]) -> Check {
    let from = tempfile::tempdir_in(dir)?;
    for (path, content) in files {
        write(&from.path().join(path), content);
    }
    let names = files.iter().map(|(path, _)| *path);
    run("tar")
        .args([flags.as_ref(), dir.join(name).as_os_str()])
        .args(names)
        .dir(from.path())
        .ok()?;
    Ok(())
}

fn wsl_export(dir: &Path, verb: &str, files: &[&str]) -> Run {
    run("python3")
        .args(["usr/libexec/mios/mios-wsl-export", verb])
        .args(files.iter().map(|name| dir.join(name)))
        .args(["--toml", TOML])
}

/// `tests/bake-smoke.sh` against an image that has everything but `missing`.
fn smoke(profile: &str, missing: &str) -> Run {
    let dir = tempfile::tempdir().unwrap().keep();
    stand_in(
        &dir,
        "podman",
        "#!/bin/sh\n[ \"$1\" = image ] && exit 0\nfor last; do :; done\ncase \"$last\" in *SMOKE_RUN_PASS*) echo SMOKE_RUN_PASS; exit 0;; esac\n[ -z \"$LACKS\" ] || [ \"$last\" != \"$LACKS\" ]\n",
    );
    stand_in(&dir, "sudo", "#!/bin/sh\nexec \"$@\"\n");
    let clean = r#"bash tests/bake-smoke.sh img "$0"; code=$?; rm -r "$1"; exit $code"#;
    run("bash")
        .args(["-c", clean, profile])
        .args([&dir])
        .path_first(&dir)
        .env("LACKS", missing)
}

const FORMATS: &[Case] = &[
    ("every format says whether it was booted", || {
        let formats = setting(&["deploy", "formats"]);
        let tables = formats.as_table().unwrap().values();
        assert!(tables.filter(|v| v.is_table()).count() >= 8);
        both_ways(
            formats,
            unproven_formats,
            &[
                (&["wsl2", "boot_proof"], None, "wsl2: boot_proof is"),
                (
                    &["iso", "boot_unexercised_reason"],
                    Some(" ".into()),
                    "iso: unexercised with no reason",
                ),
                (
                    &["wsl2", "boot_proof"],
                    Some("booted".into()),
                    "wsl2: booted yet not shipping",
                ),
                (
                    &["wsl2", "boot_proof"],
                    Some("booted".into()),
                    "wsl2: booted, with a reason",
                ),
                (
                    &["oci", "boot_proof"],
                    Some("booted".into()),
                    "oci: booted, but CI does not run it",
                ),
            ],
        )
    }),
    ("the disk layout is rendered from the settings", || {
        let layout = text(DISK);
        has(layout, &["label: EFI-SYSTEM", "label: boot", "type: ext4\n        mountpoint: /\n        label: root\n        features: [verity]\n"])?;
        // bootc-image-builder cannot parse mkfs_options.
        lacks(layout, &["mkfs_options", "agcount", "xfs"])?;

        let mut paths = files(r"^usr/lib/(image-builder|bootc|repart\.d)/");
        assert!(paths.contains(&DISK));
        paths.push(TOML);
        let copy = tree(&paths);
        let check = |root: &Path| {
            native("mios-unit-gen")
                .args(["bootc-install", "--check", "--root"])
                .args([root])
        };
        check(repo()).ok()?;
        check(copy.path()).ok()?;
        let broken = layout.replace(
            "label: root\n",
            "label: root\n        mkfs_options:\n          agcount: 2\n",
        );
        assert_ne!(broken, layout);
        write(&copy.path().join(DISK), &broken);
        check(copy.path()).refused("disk.yaml")?;
        write(&copy.path().join(DISK), layout);
        check(copy.path()).ok()?;

        let install = setting(&["bootc_install"]);
        assert_eq!(
            (&install["root_verity"], &install["root_label"]),
            (&true.into(), &"root".into())
        );
        let ext4 = Regex::new(r#"(?m)^root_fs_type\s*=\s*"ext4""#)?;
        assert_eq!(ext4.find_iter(text(TOML)).count(), 1);
        write(
            &copy.path().join(TOML),
            &ext4.replace(text(TOML), "root_fs_type = \"xfs\""),
        );
        let said = check(copy.path()).refused("root_verity")?.replace('│', " ");
        let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
        has(
            &said,
            &["[bootc_install].root_verity needs root_fs_type = \"ext4\", not \"xfs\""],
        )
    }),
    (
        "the ISO recipe has a kickstart and leaves the Users module on",
        || {
            // Anaconda drops the rendered account lines without it.
            const KICKSTART: &[&str] = &["customizations", "installer", "kickstart", "contents"];
            fn problems(recipe: &Value) -> Vec<String> {
                let installer = &recipe["customizations"]["installer"];
                let off = installer.get("modules").and_then(|m| m.get("disable"));
                let off = off.map(strings).unwrap_or_default();
                let users_off = off.into_iter().filter(|m| *m == USERS);
                let mut out: Vec<String> = users_off.map(str::to_owned).collect();
                let kickstart = installer.get("kickstart").and_then(|k| k.get("contents"));
                let kickstart = kickstart.and_then(Value::as_str).unwrap_or_default();
                if kickstart.trim().is_empty() {
                    out.push("no kickstart contents".into());
                }
                let commands = kickstart
                    .lines()
                    .filter_map(|l| l.split_whitespace().next());
                let accounts = commands.filter(|c| ["user", "sshkey", "rootpw"].contains(c));
                out.extend(accounts.map(|c| format!("committed credential command {c}")));
                out
            }
            let recipe: Value = toml::from_str(text("config/artifacts/iso.toml"))?;
            let mut disable = toml::Table::new();
            disable.insert("disable".into(), Value::Array(vec![USERS.into()]));
            both_ways(
                &recipe,
                problems,
                &[
                    (
                        &["customizations", "installer", "modules"],
                        Some(disable.into()),
                        USERS,
                    ),
                    (KICKSTART, Some("".into()), "no kickstart contents"),
                    (KICKSTART, Some(" \n".into()), "no kickstart contents"),
                    (KICKSTART, None, "no kickstart contents"),
                    (
                        KICKSTART,
                        Some("text\nsshkey --username=x \"k\"\n".into()),
                        "committed credential command sshkey",
                    ),
                ],
            )
        },
    ),
    ("the raw disk goes through the shared renderer", || {
        fn problems(justfile: &str) -> Vec<&'static str> {
            let recipe = justfile.split_once("\nraw:").expect("no raw recipe").1;
            let body: String = recipe
                .lines()
                .skip(1)
                .take_while(|l| l.is_empty() || l.starts_with([' ', '\t']))
                .collect();
            let mut out = Vec::new();
            if !body.contains("artifact-build raw") {
                out.push("no artifact-build raw");
            }
            if body.contains("bib.toml") || body.contains("podman run") {
                out.push("runs the builder itself, with no credential");
            }
            out
        }
        assert_eq!(problems(text("Justfile")), [""; 0]);
        let bare = "\nraw: build\n    sudo podman run --rm -v ./config/artifacts/bib.toml:/config.toml:ro X\n";
        assert_eq!(problems(bare).len(), 2);
        // The root floor is [bootc_install].root_min_gb alone.
        let raw = setting(&["deploy", "artifacts"]).get("raw");
        assert!(raw.is_none_or(|raw| raw.get("size").is_none()));
        Ok(())
    }),
    ("one rechunk recipe and one layer budget", || {
        let budget = Regex::new(r"(?m)^\s*rechunk_max_layers\s*=")?;
        assert_eq!(budget.find_iter(text(TOML)).count(), 1);
        let build = setting(&["build"]);
        assert!(build["rechunk_max_layers"].is_integer());
        both_ways(
            build,
            rechunk_problems,
            &[
                (&["rechunk"], None, "no recipe"),
                (
                    &["rechunk", "reuse_previous"],
                    Some(false.into()),
                    "previous :latest",
                ),
                (
                    &["rechunk", "output_name"],
                    Some("new".into()),
                    "keep the name",
                ),
                (
                    &["rechunk", "fail_closed_events"],
                    Some(Value::Array(vec!["pull_request".into()])),
                    "failure on main",
                ),
                (
                    &["rechunk", "xattr_stage"],
                    Some("post-rechunk".into()),
                    "set in the bake",
                ),
                (
                    &["rechunk", "rechunk_max_layers"],
                    Some(40.into()),
                    "restates",
                ),
            ],
        )
    }),
    (
        "the image stays on the ostree backend and nothing seals composefs",
        || {
            both_ways(
                setting(&["security", "composefs"]),
                composefs_problems,
                &[
                    (
                        &["backend"],
                        Some("composefs".into()),
                        "backend is not ostree",
                    ),
                    (
                        &["blockers"],
                        Some(Value::Array(Vec::new())),
                        "blockers omit 2540; blockers omit boot counting",
                    ),
                ],
            )?;
            assert!(files(r"^automation/.*composefs-seal").is_empty());
            assert_eq!(files(r"^automation/77-composefs-verity\.sh$").len(), 1);
            let phases = setting(&["build", "phases", "list"]).as_array().unwrap();
            assert!(!phases.is_empty());
            lacks(
                &setting(&["build", "phases", "list"]).to_string(),
                &["composefs-seal"],
            )
        },
    ),
    ("the WSL boot test", || {
        let test = setting(&["testing", "boot_wsl"]);
        assert!(setting(&["deploy", "formats"])
            .get(test["format"].as_str().unwrap())
            .is_some());
        assert_eq!(test["format"], "wsl2".into());
        let line = |command: &Value| strings(command).join(" ");
        let installs: Vec<_> = test["install"]
            .as_array()
            .unwrap()
            .iter()
            .map(line)
            .collect();
        for way in ["--install --from-file {artifact}", "--import {distro}"] {
            assert!(installs.iter().any(|i| i.contains(way)), "no {way}");
        }
        has(&line(&test["run"]), &["{probe}"])?;
        let all = [
            installs.join(" "),
            line(&test["run"]),
            line(&test["cleanup"]),
        ]
        .join(" ");
        for hit in Regex::new(r"\{[^}]*\}")?.find_iter(&all) {
            assert!(
                ["{artifact}", "{distro}", "{install_dir}", "{probe}"].contains(&hit.as_str()),
                "{hit:?}"
            );
        }
        // A WSL guest has no bootc deployment and no greenboot.
        let probes = strings(&test["probes"]);
        lacks(&probes.join("\n"), &["bootc", "greenboot"])?;

        let dir = tempfile::tempdir()?;
        stand_in(dir.path(), "systemctl", "#!/bin/sh\n[ \"$1\" = is-system-running ] || exit 9\necho \"$STATE\"\n[ \"$STATE\" = running ]\n");
        for (state, code) in [
            ("running", 0),
            ("degraded", 0),
            ("maintenance", 1),
            ("offline", 1),
            ("", 1),
        ] {
            let done = run("sh")
                .args(["-c", probes[0]])
                .path_first(dir.path())
                .env("STATE", state)
                .done()?;
            assert_eq!(done.code, code, "{state}: {done:?}");
        }
        Ok(())
    }),
    (
        "the WSL exporter writes an archive its gate accepts",
        || {
            let distribution = setting(&["wsl2", "distribution"]);
            assert_eq!(distribution["archive"], "mios.wsl".into());
            assert!(distribution["shortcut"].get("enabled").is_some());
            let first_run = distribution["oobe"]["command"].as_str().unwrap();
            assert_eq!(first_run, "/usr/libexec/mios/wsl-setup");
            let mode = fs::metadata(repo().join(first_run.trim_start_matches('/')))?.permissions();
            assert_ne!(
                std::os::unix::fs::PermissionsExt::mode(&mode) & 0o111,
                0,
                "{first_run} is not executable"
            );

            let dir = tempfile::tempdir()?;
            let at = dir.path();
            let plain = [("etc/os-release", "x"), ("usr/bin/true", "x")];
            let extra = [("etc/resolv.conf", "n"), ("boot/vmlinuz-6.1", "k")];
            for files in [&plain[..], &[plain, extra].concat()] {
                tar(at, "rootfs.tar", "-cf", files)?;
                wsl_export(at, "export", &["rootfs.tar", "mios.wsl"]).ok()?;
                wsl_export(at, "gate", &["mios.wsl"]).ok()?;
                let archive = at.join("mios.wsl");
                let names = run("tar").args(["-tzf"]).args([&archive]).ok()?;
                has(&names, &["etc/os-release", "usr/bin/true"])?;
                lacks(&names, &["resolv.conf", "vmlinuz"])?;
                let conf = run("tar")
                    .args(["-xzOf"])
                    .args([&archive])
                    .args([WSL_CONF])
                    .ok()?;
                has(&conf, &["[oobe]", "[shortcut]", first_run])?;
            }

            let good = (WSL_CONF, "[oobe]\n");
            for (flags, files, why) in [
                ("-czf", &[good, extra[0]][..], "etc/resolv.conf"),
                ("-czf", &[good, extra[1]], "boot/vmlinuz-6.1"),
                ("-czf", &[(WSL_CONF, "[shortcut]\n")], "lacks [oobe]"),
                ("-czf", &plain[..1], "missing etc/wsl-distribution.conf"),
                ("-cf", &[good], "gzip"),
            ] {
                tar(at, "bad.wsl", flags, files)?;
                wsl_export(at, "gate", &["bad.wsl"]).refused(why)?;
            }
            tar(at, "good.wsl", "-czf", &[good])?;
            wsl_export(at, "gate", &["good.wsl"]).ok()?;
            Ok(())
        },
    ),
    ("a delta is rebuilt by the tool that applies it", || {
        if !installed("openssl") {
            return skip("openssl is not installed");
        }
        let dir = tempfile::tempdir()?;
        let at = |name: &str| dir.path().join(name);
        for name in ["signer", "other"] {
            run("openssl")
                .args(["genpkey", "-algorithm", "ed25519", "-out"])
                .args([at(name)])
                .ok()?;
            run("openssl")
                .args(["pkey", "-pubout", "-in"])
                .args([at(name)])
                .args(["-out"])
                .args([at(&format!("{name}.pub"))])
                .ok()?;
        }
        let big = "A".repeat(2_000_000);
        write(&at("old/file1"), &big);
        write(&at("old/file2"), &"B".repeat(100_000));
        // Unchanged, cut short, new, and empty.
        let new = [
            ("file1", big),
            ("file2", "B".repeat(50_000)),
            ("sub/file3", "C".repeat(50_000)),
            ("empty", String::new()),
        ];
        for (name, content) in &new {
            write(&at("new").join(name), content);
        }
        let build = || miosd("mios-rechunk").args(["old", "new", "delta.tar"].map(at));
        let apply = |key| {
            miosd("mios-oci-delta-apply")
                .args(["old", "out", "delta.tar"].map(at))
                .args(["--key"])
                .args([at(key)])
        };
        build().refused("--key")?;
        assert!(!at("delta.tar").exists(), "a bundle without a key");
        build().args(["--key"]).args([at("signer")]).ok()?;
        // Without zstd the new blocks are stored as they are.
        let most = if installed("zstd") { 20_000 } else { 200_000 };
        assert!(fs::metadata(at("delta.tar"))?.len() < most);

        apply("other.pub").refused("does not match")?;
        let good = fs::read(at("delta.tar"))?;
        let place = good.windows(5).position(|w| w == b"file1").unwrap();
        let mut changed = good.clone();
        changed[place + 4] = b'9';
        fs::write(at("delta.tar"), changed)?;
        apply("signer.pub").refused("does not match")?;
        assert!(!at("out").join("file1").exists() && !at("out").join("file9").exists());
        fs::write(at("delta.tar"), good)?;
        apply("signer.pub").ok()?;
        run("diff").args(["-r"]).args(["new", "out"].map(at)).ok()?;
        Ok(())
    }),
    (
        "os-release carries the base's release and MiOS's own",
        || {
            let field = |file: &str, key: &str| {
                let line = file
                    .lines()
                    .find_map(|l| l.strip_prefix(key)?.strip_prefix('='));
                line.unwrap().trim_matches('"').to_owned()
            };
            let shipped = text(OS_RELEASE);
            let base = setting(&["versions", "fedora"]).as_str().unwrap();
            assert_eq!(field(shipped, "VERSION_ID"), base);
            assert!(
                base.matches('.').count() <= 1,
                "bootc-image-builder rejects {base}"
            );
            assert_eq!(
                Value::from(field(shipped, "IMAGE_VERSION")),
                *setting(&["meta", "mios_version"])
            );

            let dir = tree(&[OS_RELEASE, "VERSION", TOML, DRIFT]);
            let file = dir.path().join(OS_RELEASE);
            let gate = || {
                run("bash")
                    .args([DRIFT, "check_version_ssot"])
                    .dir(dir.path())
                    .env("MIOS_DRIFT_ROOT", dir.path())
                    .env("MIOS_DRIFT_CHECK_ROOT", dir.path())
            };
            let done = gate().done()?;
            lacks(&(done.out + &done.err), &["    os-release "])?;
            for (key, bad) in [("VERSION_ID", "0.3.0"), ("IMAGE_VERSION", "9.9.9")] {
                let line = Regex::new(&format!("(?m)^{key}=.*"))?;
                write(&file, &line.replace(shipped, format!("{key}=\"{bad}\"")));
                gate().refused(&format!("os-release {key} = [{bad}]"))?;
            }

            write(&file, shipped);
            native("miosd")
                .args(["finalize-osrelease", "--version", "9.8.7", "--path"])
                .args([&file])
                .ok()?;
            let built = fs::read_to_string(&file)?;
            assert_eq!(field(&built, "IMAGE_VERSION"), "9.8.7");
            assert_eq!(field(&built, "VERSION_ID"), base);
            Ok(())
        },
    ),
    ("the provisioning audit names what is wrong", || {
        let audit = "tools/audit-image-provisioning.py";
        let dir = tree(&[audit, TOML]);
        let audit = || run("python3").args([audit]).dir(dir.path());
        lacks(&audit().ok()?.to_lowercase(), &["taskbar"])?;
        // [windows.xbox.settings.display] has a living_wallpaper of its own.
        let wallpaper = r"(?m)(^\[branding\]\n(?:[^\[\n].*\n|\n)*?)living_wallpaper\s*=.*\n";
        for (pattern, new, item) in [
            (
                r#"(?m)^(mios_version\s*=\s*)"[^"]*""#,
                "${1}\"not-a-version\"",
                "[meta].mios_version",
            ),
            (
                wallpaper,
                "${1}living_wallpaper = \"yes\"\n",
                "[branding].living_wallpaper",
            ),
            (wallpaper, "${1}", "[branding].living_wallpaper"),
            (
                r"(?m)^(runner_disk_budget_gb\s*=\s*)\d+",
                "${1}0",
                "[build.bake].runner_disk_budget_gb",
            ),
        ] {
            let pattern = Regex::new(pattern)?;
            assert_eq!(pattern.find_iter(text(TOML)).count(), 1, "{item}");
            write(&dir.path().join(TOML), &pattern.replace(text(TOML), new));
            audit().refused(item)?;
        }
        Ok(())
    }),
    ("the shipped files satisfy the image manifest", || {
        let dir = tree(&[TOML, "VERSION"]);
        let root = dir.path();
        let manifest = setting(&["testing", "smoke_components"]);
        let stub = "#!/bin/sh\nexit 0\n";
        for kind in ["shims", "units", "python_entries"] {
            run("cp")
                .args(["-a", "--parents", "-t"])
                .args([root])
                .args(strings(&manifest[kind]))
                .ok()?;
        }
        // What only a build puts there: the two programs the shims link to, the commands, the manual pages.
        stand_in(root, "usr/bin/miosd", stub);
        stand_in(root, "usr/libexec/mios/mios-agent-relay", stub);
        native("mios-gen")
            .args(["render-manpages", "--root"])
            .args([root])
            .ok()?;
        let groups = ["sections", "phases", "profiles"]
            .iter()
            .filter_map(|g| manifest.get(g)?.as_table());
        for table in groups.flat_map(|g| g.values()).chain([manifest]) {
            for command in table.get("commands").map(strings).unwrap_or_default() {
                stand_in(root, &format!("usr/bin/{command}"), stub);
            }
            for path in table.get("paths").map(strings).unwrap_or_default() {
                stand_in(root, path, stub);
            }
        }
        let bare = |profile: &str| {
            native("mios-gate")
                .args(["image-equivalence", "--root"])
                .args([root])
                .args(["--profile", profile])
        };
        let gate = |profile: &str| bare(profile).args(["--allow-tree-only"]);

        let core = gate("core").ok()?;
        assert!(core.starts_with("[image-equivalence] clean"), "{core}");
        lacks(&core, &["section:devcontainer"])?;
        let floor = Regex::new(r"floor (\d+) probe")?;
        let floor: u32 = floor.captures(&core).ok_or("no floor")?[1].parse()?;
        assert!(floor >= 24, "{core}");
        has(&gate("full").ok()?, &["section:devcontainer "])?;
        let json: serde_json::Value =
            serde_json::from_str(&gate("core").args(["--format", "json"]).ok()?)?;
        assert_eq!(json["status"], "clean");

        bare("core").refused("allow-tree-only")?;
        let code = |run: Run, code: i32, why: &str| {
            let done = run.done()?;
            assert_eq!(done.code, code, "{done:?}");
            has(&(done.out + &done.err), &[why])
        };
        code(
            gate("zz-planted"),
            2,
            "profile \"zz-planted\" is not declared in [profiles]",
        )?;
        let mut settings = settings().clone();
        let mut refused = |key: &str, value: Value, why: &str| {
            let before = settings["testing"]
                .as_table_mut()
                .unwrap()
                .insert(key.into(), value);
            write(&root.join("other.toml"), &settings.to_string());
            settings["testing"][key] = before.unwrap();
            code(
                gate("core")
                    .args(["--ssot"])
                    .args([root.join("other.toml")]),
                2,
                why,
            )
        };
        refused(
            "smoke_components",
            toml::Table::new().into(),
            "no assertions in [testing.smoke_components]",
        )?;
        refused(
            "min_smoke_components",
            23.into(),
            "min_smoke_components 23 is below the floor 24 (grow-only)",
        )?;
        fs::remove_file(root.join("usr/libexec/mios/mios-doctor"))?;
        code(
            gate("core"),
            1,
            "floor: usr/libexec/mios/mios-doctor missing",
        )
    }),
    ("the smoke test asserts a profile's components", || {
        let dev = setting(&["profiles", "dev", "extends"]);
        assert_eq!(strings(dev), ["core"]);
        for (asked, profile) in [("full", "full"), ("dev", "dev"), ("cloud", "core")] {
            let said = smoke(asked, "").ok()?;
            has(&said, &[&format!("profile {profile} components present")])?;
        }
        for program in ["just", "gh"] {
            let done = smoke("dev", &format!("command -v {program}")).done()?;
            assert_eq!(done.code, 1, "{done:?}");
            has(
                &done.err,
                &[&format!("MISSING (profile dev) commands: {program}")],
            )?;
        }
        let done = smoke("zz-planted", "").done()?;
        assert_eq!(done.code, 2, "{done:?}");
        has(&done.err, &["zz-planted"])
    }),
    ("Nix keeps its store on /var", || {
        // The builder's accounts and the read-only root need these exact lines.
        let entries: Vec<Vec<_>> = text("usr/lib/tmpfiles.d/50-mios.conf")
            .lines()
            .map(|l| l.split_whitespace().collect())
            .collect();
        let entry = |kind: &str, path: &str| {
            entries
                .iter()
                .find(|e| e.starts_with(&[kind, path]))
                .ok_or(format!("no {kind} {path}"))
        };
        assert_eq!(entry("L+", "/nix")?.last(), Some(&"/var/nix"));
        assert_eq!(entry("d", "/var/nix/store")?[4], "nixbld");
        let conf = text("usr/share/mios/nix/nix.conf");
        for (key, value) in [
            ("experimental-features", "nix-command flakes"),
            ("build-users-group", "nixbld"),
            ("sandbox", "true"),
            ("substituters", "https://cache.nixos.org/"),
        ] {
            assert_eq!(
                unit_values(&format!("[nix]\n{conf}"), "nix", key),
                [value],
                "{key}"
            );
        }
        let step = text("automation/59-tools.sh");
        has(
            step,
            &[
                "set -euo pipefail",
                "cp /usr/share/mios/nix/nix.conf /etc/nix/nix.conf",
                "nix-daemon.socket",
            ],
        )?;
        lacks(step, &["mkdir -p /var/nix"])
    }),
    ("Justfile recipes keep their variables", || {
        // sh reads `$$` as its own process number; just passes it on.
        let doubled = |text: &str| -> Vec<usize> {
            let lines = text.lines().enumerate().filter(|(_, l)| l.contains("$$"));
            lines.map(|(i, _)| i + 1).collect()
        };
        assert_eq!(doubled("a\nLOG=$$(ls)\n"), [2]);
        assert_eq!(doubled("LOG=\"$(ls)\"; echo \"${LOG}\"\n"), [0; 0]);
        assert_eq!(doubled(text("Justfile")), [0; 0]);
        for (recipe, lost) in [
            ("r:\n    @A=1\n    @echo $A\n", &[2][..]),
            (
                "r:\n    @A=1\n    @echo ${A}\ns:\n    B=1\n    echo $BB\n",
                &[2],
            ),
            ("r:\n    #!/bin/sh\n    A=1\n    echo $A\n", &[]),
            ("r:\n    @A=1; \\\n    echo $A\n", &[]),
            ("t := '''\n    A=1\n    echo $A\n'''\n", &[]),
            (text("Justfile"), &[]),
        ] {
            assert_eq!(lost_variables(recipe), lost);
        }
        let line = text("Justfile")
            .lines()
            .find(|l| l.contains("Runtime:"))
            .ok_or("no Runtime: line")?;
        let dir = tempfile::tempdir()?;
        stand_in(dir.path(), "id", "#!/bin/sh\necho 4242\n");
        for (runtime, want) in [
            ("", "/run/user/4242/mios/"),
            ("/run/user/5150", "/run/user/5150/mios/"),
        ] {
            let said = run("sh")
                .args(["-c", line.trim().trim_start_matches('@')])
                .path_first(dir.path())
                .env("XDG_RUNTIME_DIR", runtime)
                .ok()?;
            assert_eq!(said.trim(), format!("Runtime: {want}"));
        }
        Ok(())
    }),
    ("just reads the Justfile", || {
        let (_dir, just) = just(&[])?;
        just.args(["--dump"]).ok()?;
        Ok(())
    }),
    ("just embed-log needs a log and builds with it", || {
        let (dir, none) = just(&[])?;
        none.args(["embed-log"]).refused("No build logs found")?;
        assert!(!dir.path().join("calls").exists());
        let (dir, one) = just(&[("logs/build-1.log", "")])?;
        has(&one.args(["embed-log"]).ok()?, &["Found: logs/build-1.log"])?;
        let built = fs::read_to_string(dir.path().join("built"))?;
        has(
            &built,
            &["COPY logs/build-1.log /usr/share/mios/build-logs/latest-build.log"],
        )
    }),
    ("just usb-installer needs an ISO and copies it", || {
        let args = ["--no-deps", "usb-installer"];
        just(&[])?.1.args(args).refused("no .iso")?;
        let (dir, one) = just(&[("build/iso/x.iso", "iso")])?;
        one.args(args).ok()?;
        assert_eq!(
            fs::read(dir.path().join("build/usb-installer/x-usb.iso"))?,
            b"iso"
        );
        Ok(())
    }),
];
#[test]
fn formats() {
    table(FORMATS);
}
