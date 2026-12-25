// AI-hint: Tests of what the scripts do for the last checks, lint and the build libraries: good input passes, broken input is refused by name.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_build_step/checks.rs, src/mios-rs/mios-tests/src/support.rs, automation/99-postcheck.sh, automation/lint-json.sh, automation/lint-python.sh, automation/build/rechunk.sh, automation/lib/packages.sh, automation/lib/module-sign.sh
use crate::support::*;
use std::{fs, path::Path};
use tempfile::TempDir;

const POSTCHECK: &str = "automation/99-postcheck.sh";
const MAGIC: &[u8] = b"~Module signature appended~\n";

/// These scripts in a tree of their own, whose launcher starts this checkout's programs.
fn scripts(paths: &[&str]) -> TempDir {
    let dir = tree(paths);
    let real = repo().join("tools/lib/native.sh");
    let native = format!("#!/bin/bash\nexec bash '{}' \"$@\"\n", real.display());
    stand_in(&dir.path().join("tools/lib"), "native.sh", &native);
    dir
}

/// The code and whole output of a script in such a tree.
fn seen(run: Run) -> Result<(i32, String), Box<dyn std::error::Error>> {
    let done = run.done()?;
    Ok((done.code, done.out + &done.err))
}

/// Writes bytes where a program that is not text is needed.
fn bytes(path: &Path, parts: &[&[u8]]) -> std::io::Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(path, parts.concat())
}

pub const CASES: &[Case] = &[
    (
        "the image check refuses an agent that loops back to the way in",
        || {
            let dir = tempfile::tempdir()?;
            let file = dir.path().join("mios.toml");
            // Only this function: sourcing the whole script exports every setting, which slows each program start.
            let from = text(POSTCHECK)
                .split_once("\nmios_postcheck_agent_loops() {")
                .ok_or("no such gate")?
                .1;
            let body = from.split_once("\n}\n").ok_or("the gate has no end")?.0;
            let reader = "_toml_get() { bash tools/lib/native.sh mios-toml-get \"$@\"; }";
            let call = format!("{reader}\ngate() {{{body}\n}}\ngate \"$0\"");
            let gate = || run("bash").args(["-euc", &call]).args([&file]);
            has(&gate().ok()?, &["SKIP: ", "not found"])?;
            let head = "[ai]\nendpoint = \"http://h:8700/v1\"\n[ports]\nhermes = 8720\n[agents]\nnote = 1\n";
            let agent = |port: &str| {
                format!("{head}[agents.a]\nendpoint = \"http://h:{port}/v1\"\n[agents.b]\n")
            };
            write(&file, &agent("8500"));
            let clean = "orchestrator=:8700 gateway=:8720 agents=3 clean\n";
            assert_eq!(gate().ok()?, clean);
            for (port, whom) in [("8700", "orchestrator"), ("8720", "thin-gateway")] {
                write(&file, &agent(port));
                gate().refused(&format!(
                    "[agents.a] endpoint http://h:{port}/v1 loops to the {whom} (:{port})"
                ))?;
            }
            for (broken, why) in [
                ("[agents", "cannot parse"),
                ("ai = 3\n", "neither a list nor a table"),
            ] {
                write(&file, broken);
                gate().refused(why)?;
            }
            Ok(())
        },
    ),
    (
        "the image check wants a sound wsl.conf with its keys",
        || {
            let dir = tempfile::tempdir()?;
            let file = dir.path().join("wsl.conf");
            let check = || {
                let step = miosd("mios-build-step").args(["ini-check"]);
                step.args([&file]).args(["boot.systemd", "user.default"])
            };
            check().refused("No such file")?;
            let good = text("etc/wsl.conf");
            let user = "[user]\ndefault=me\n";
            for sound in [
                good,
                &format!("; c\n[boot]\nSystemd : true\n  [more]\n\n{user}"),
            ] {
                write(&file, sound);
                has(
                    &check().ok()?,
                    &["parses cleanly with all required sections/keys"],
                )?;
            }
            for (broken, why) in [
                (String::new(), "missing required key boot.systemd"),
                (
                    "[boot]\nsystemd=true\n".into(),
                    "missing required key user.default",
                ),
                (format!("systemd=true\n{user}"), "line 1 is neither"),
                (format!("[boot]\nsystemd\n{user}"), "line 2 is neither"),
                (format!("[boot]\n=true\n{user}"), "line 2 is neither"),
                (format!("[boot\nsystemd=true\n{user}"), "line 1 is neither"),
                (format!("{good}{user}"), "repeats [user]"),
                (
                    format!("{user}[boot]\nsystemd=true\nSYSTEMD=no\n"),
                    "line 5 repeats boot.systemd",
                ),
            ] {
                write(&file, &broken);
                check().refused(why)?;
            }
            Ok(())
        },
    ),
    ("the build benchmark asks a stand-in chat server", || {
        let stub = |args: &[&str]| miosd("mios-build-step").args(["chat-stub"]).args(args);
        let bench = "exec bash tools/lib/miosd.sh mios-bench run usr/share/mios/bench/gaia-lite.json --k 1 --out /dev/stderr";
        let done = stub(&["42 Paris", "bash", "-c", bench]).done()?;
        assert_eq!(done.code, 0, "{done:?}");
        has(&done.err, &["\"ok\": true"])?;
        lacks(&done.err, &["\"error\": true"])?;
        assert_eq!(stub(&["x", "sh", "-c", "exit 7"]).done()?.code, 7);
        stub(&["x", "/nonexistent"]).refused("/nonexistent")?;
        stub(&["x"]).refused("needs TEXT COMMAND")?;
        Ok(())
    }),
    (
        "the JSON lint names each broken file and never passes unread",
        || {
            let dir = scripts(&["automation/lint-json.sh"]);
            let lint = || seen(run("bash").args([dir.path().join("automation/lint-json.sh")]));
            for (name, content) in [("a", "{\"a\": [1, null]}"), ("b", "\u{feff}[]"), ("c", "1")] {
                write(&dir.path().join(format!("{name}.json")), content);
            }
            assert_eq!(lint()?, (0, "[lint-json] Checking 3 JSON files...\n[lint-json] PASS: all 3 JSON files parsed cleanly\n".into()));
            for broken in ["", "{", "{\"a\": 1,}", "[1] 2", "{'a': 1}"] {
                write(&dir.path().join("d.json"), broken);
                let (code, all) = lint()?;
                assert_eq!(code, 1, "{broken:?}");
                has(
                    &all,
                    &["Invalid JSON syntax in ", "/d.json", "FAIL: 1 JSON file(s)"],
                )?;
            }
            fs::remove_file(dir.path().join("d.json"))?;
            stand_in(
                &dir.path().join("tools/lib"),
                "native.sh",
                "#!/bin/sh\nexit 127\n",
            );
            let (code, all) = lint()?;
            assert_eq!(code, 1);
            has(&all, &["mios-toml-get did not run"])
        },
    ),
    (
        "the Python lint skips zipapps and hands ruff the rules of the settings",
        || {
            if !installed("python3") {
                return skip("no python3");
            }
            const LINT: &str = "automation/lint-python.sh";
            let dir = scripts(&[LINT]);
            let root = dir.path();
            let shebang = b"#!/usr/bin/env python3\n";
            bytes(&root.join("app"), &[shebang, b"PK\x03\x04\xff\x00rest"])?;
            bytes(&root.join("tool"), &[shebang, b"x = 'PK\\3\\4'\n"])?;
            write(&root.join("a.py"), "x = 1\n");
            run("sh")
                .args(["-c", "git init -q && git add -A"])
                .dir(root)
                .ok()?;
            for name in ["ruff", "pyflakes"] {
                stand_in(
                    &root.join("bin"),
                    name,
                    "#!/bin/sh\nprintf '%s\\n' \"$@\" >\"$0.args\"\n",
                );
            }
            let lint = |list| {
                run("bash")
                    .args([root.join(LINT)])
                    .env("MIOS_LINT_PYTHON_LIST", list)
                    .path_first(&root.join("bin"))
            };
            let listed = lint("1").ok()?;
            has(&listed, &["/a.py\n", "/tool\n"])?;
            lacks(&listed, &["/app\n"])?;
            let ruff = "[ci.python.ruff]\nselect = [\"F\", \"S\"]\nignore = []\nper_file_ignores = { \"t/**\" = [\"S\"] }\n";
            for (settings, want) in [
            (ruff, "lint.ignore=[]\n--config\nlint.select=[\"F\",\"S\"]\n--config\nlint.per-file-ignores={\"t/**\"=[\"S\"]}\n"),
            ("[ci.python.ruff]\nselect = [\"B\"]\n", "lint.select=[\"B\"]\n/"),
            ("[ci]\n", "lint.ignore=[\"E501\"]\n--config\nlint.select=[\"F\",\"B\",\"S\",\"E\"]\n"),
        ] {
            write(&root.join("usr/share/mios/mios.toml"), settings);
            has(&lint("0").ok()?, &["PASS: ruff clean"])?;
            let args = fs::read_to_string(root.join("bin/ruff.args"))?;
            has(&args, &[&format!("check\n--no-cache\n--config\n{want}").replace("\n/", &format!("\n{}/", root.display()))])?;
        }
            stand_in(
                &root.join("tools/lib"),
                "native.sh",
                "#!/bin/sh\nexit 127\n",
            );
            lint("0").refused("the ruff rules are unknown")?;
            Ok(())
        },
    ),
    (
        "an authoritative package catalog answers or the build stops",
        || {
            let dir = scripts(&["automation/lib/packages.sh"]);
            write(&dir.path().join("automation/lib/common.sh"), "");
            let (toml, catalog) = (
                dir.path().join("mios.toml"),
                dir.path().join("package_sets.json"),
            );
            write(&toml, "[packages]\nbuild_catalog_authoritative = true\n[packages.a]\npkgs = [\"wrong\"]\n");
            let list = || {
                let call =
                    "source automation/lib/packages.sh; _get_package_list_from_toml a \"$0\"";
                seen(run("bash").args(["-c", call]).args([&toml]).dir(dir.path()))
            };
            let row = r#"{"name": "a", "pkgs": ["x", "@g", "y-1.0,2"]}"#;
            for (json, want) in [
                (
                    format!(
                        r#"[{{"name": "b", "pkgs": ["z"]}}, {row}, {{"name": "a", "pkgs": ["late"]}}]"#
                    ),
                    "x @g y-1.0,2\n",
                ),
                (r#"[{"name": "a", "pkgs": []}]"#.into(), "\n"),
            ] {
                write(&catalog, &json);
                assert_eq!(list()?, (0, want.into()), "{json}");
            }
            for broken in [
                "",
                "{",
                "[]",
                r#"{"a": 1}"#,
                r#"[{"name": "a"}]"#,
                r#"[{"name": "b", "pkgs": ["x"]}]"#,
            ] {
                write(&catalog, broken);
                let (code, all) = list()?;
                assert_eq!(code, 2, "{broken}: {all}");
                has(
                    &all,
                    &["package_sets.json is unreadable or lacks [packages.a]"],
                )?;
                lacks(&all, &["wrong"])?;
            }
            Ok(())
        },
    ),
    (
        "the rechunk step reads its layers and image from the settings file",
        || {
            let dir = tempfile::tempdir()?;
            let (toml, calls) = (dir.path().join("mios.toml"), dir.path().join("calls"));
            let podman =
                "#!/bin/sh\necho \"$*\" >>\"$CALLS\"\n[ \"$1\" != inspect ] || echo sha256:1\n";
            stand_in(dir.path(), "podman", podman);
            for (settings, layers, image) in [
                (
                    "[build]\nrechunk_max_layers = 9\n[image]\nlocal_tag = \"localhost/x:1\"\n",
                    "9",
                    "localhost/x:1",
                ),
                ("[build]\n", "67", "localhost/mios:latest"),
                ("[build", "67", "localhost/mios:latest"),
            ] {
                write(&toml, settings);
                fs::remove_file(&calls).ok();
                let step = run("bash")
                    .args(["automation/build/rechunk.sh"])
                    .path_first(dir.path());
                let step = step.env("MIOS_CONVERGE_IMAGE_RECHUNK_ENABLE", "true");
                let out = step.env("MIOS_TOML", &toml).env("CALLS", &calls).ok()?;
                assert_eq!(out, format!("Rechunked image created: {image}-rechunked\n"));
                let calls = fs::read_to_string(&calls)?;
                has(
                    &calls,
                    &[
                        &format!("--max-layers={layers} "),
                        &format!("containers-storage:{image}-rechunked"),
                    ],
                )?;
            }
            Ok(())
        },
    ),
    (
        "a kernel module ends with one signature, and a broken one is not signed",
        || {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let at = |path: &str| format!("{}/{path}", root.display());
            let lib = text("automation/lib/module-sign.sh")
                .replace("/usr/src/", &at("src/"))
                .replace("/run/secrets/", &at(""));
            write(&root.join("lib.sh"), &lib);
            write(&root.join("mios_module_signing_key"), "key");
            stand_in(
                &root.join("src/kernels/k/scripts"),
                "sign-file",
                "#!/bin/sh\nprintf '+new' >>\"$4\"\n",
            );
            let miosd = format!(
                "#!/bin/sh\nshift\nexec bash '{}/tools/lib/miosd.sh' \"$@\"\n",
                repo().display()
            );
            stand_in(root, "miosd", &miosd);
            // signer_len 1, key_id_len 2, sig_len 3 (big endian)
            let info = [0, 1, 2, 1, 2, 0, 0, 0, 0, 0, 0, 3];
            let ko = |name: &str| root.join("extra").join(name);
            bytes(&ko("plain.ko"), &[b"code"])?;
            bytes(&ko("signed.ko"), &[b"code", b"skksss", &info, MAGIC])?;
            bytes(&ko("lying.ko"), &[b"code", &info, MAGIC])?;
            bytes(&ko("short.ko"), &[MAGIC])?;
            let packed = installed("xz");
            if packed {
                for name in ["signed", "lying"] {
                    fs::copy(ko(&format!("{name}.ko")), ko(&format!("{name}2.ko")))?;
                    run("xz").args([ko(&format!("{name}2.ko"))]).ok()?;
                }
            }
            let call = "log() { echo \"$*\"; }; warn() { log \"$@\"; }; source \"$0/lib.sh\"; mios_sign_modules k \"$0/extra\"";
            let sign = run("bash")
                .args(["-c", call])
                .args([root])
                .env("MIOS_MIOSD_BIN", root.join("miosd"));
            let out = sign
                .env(
                    "MIOS_BUILD_MODULE_SIGNING_SIGNING_CERT",
                    root.join("lib.sh"),
                )
                .ok()?;
            has(
                &out,
                &[&format!(
                    "signed {}, FAILED {} module(s)",
                    2 + i32::from(packed),
                    2 + i32::from(packed)
                )],
            )?;
            assert_eq!(fs::read(ko("plain.ko"))?, b"code+new");
            assert_eq!(fs::read(ko("signed.ko"))?, b"code+new");
            assert_eq!(
                fs::read(ko("lying.ko"))?,
                [b"code", &info[..], MAGIC].concat()
            );
            assert_eq!(fs::read(ko("short.ko"))?, MAGIC);
            if packed {
                assert_eq!(
                    run("xz").args(["-dc"]).args([ko("signed2.ko.xz")]).ok()?,
                    "code+new"
                );
                assert!(
                    ko("lying2.ko.xz").exists() && !ko("lying2.ko").exists(),
                    "an unsigned copy stayed"
                );
            }
            Ok(())
        },
    ),
];
