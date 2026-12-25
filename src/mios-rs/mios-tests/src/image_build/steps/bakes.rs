// AI-hint: Tests of what the scripts do for Hyprland, wayvnc, models, the kernel image, removing the compilers and the terminal's build tools.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_build_step/bakes.rs, src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/image_build/versions.rs
use super::super::versions::program;
use crate::support::*;
use serde_json::{json, Value};
use std::{fs, path::Path};

/// A script's text from the first `from` to the end of the next `to`.
fn cut(path: &str, from: &str, to: &str) -> &'static str {
    let whole = text(path);
    let start = whole
        .find(from)
        .unwrap_or_else(|| panic!("{path} lacks {from}"));
    let end = whole[start..]
        .find(to)
        .unwrap_or_else(|| panic!("{path} lacks {to}"));
    &whole[start..start + end + to.len()]
}

/// The script gets this checkout's programs, made in `dir`, where an image phase calls the installed ones.
pub fn with_programs(mut run: Run, dir: &Path) -> Run {
    let of = |name: &str| std::env::var(name).unwrap_or_default();
    let keep = ["PATH", "MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR"];
    let keep = keep.map(|name| format!("export {name}='{}'\n", of(name)));
    let lib = repo().join("tools/lib");
    let miosd = "shift; exec bash \"$lib/miosd.sh\"";
    let getter = "exec bash \"$lib/native.sh\" mios-toml-get";
    for (name, call) in [("MIOS_MIOSD_BIN", miosd), ("MIOS_TOML_GET", getter)] {
        let (path, lib) = (dir.join(name), lib.display());
        let script = format!("#!/bin/bash\n{}lib='{lib}'\n{call} \"$@\"\n", keep.concat());
        program(&path, &script);
        run = run.env(name, path);
    }
    run
}

/// Part of a script, run in `dir` with the programs above and those in `dir`/bin.
fn script(dir: &Path, body: &str) -> Run {
    let log = "mios_log(){ echo \"$*\"; }; mios_err(){ echo \"$*\" >&2; }; mios_warn(){ mios_err \"$@\"; }";
    let bin = dir.join("bin");
    let bash = run("bash").args(["-euo", "pipefail", "-c", &format!("{log}\n{body}")]);
    with_programs(bash.dir(dir).path_first(&bin), &bin)
}

/// Answers a URL with the file named like its path; logs its arguments and the headers it was given in a file.
const HUB: &str = r#"#!/bin/bash
echo "$*" >>args.log
while (($#)); do case $1 in -o) out=$2; shift ;; -H) cat "${2#@}" >>headers.log; shift ;; http*) url=$1 ;; esac; shift; done
cat "hub/${url#https://huggingface.co/}" >"${out:-/dev/stdout}" 2>/dev/null || exit 22
"#;

pub const CASES: &[Case] = &[
    ("the key bindings are rendered from the merged settings into the root, or the phase stops", || {
        let step = cut("automation/65-bake-hyprland.sh", "\"${MIOS_TOML_GET", "write-files /\n");
        let step = step.replace("/usr/libexec/mios/", "").replace("write-files /", "write-files root");
        let good = r#"{"etc/a/b.conf":"one\n","usr/c":"é"}"#;
        for (answer, says) in [
            (good, None),
            (r#"{"etc/a/b.conf":"one\n","usr/c":5}"#, Some("invalid type")),
            ("", Some("EOF")),
        ] {
            let dir = tempfile::tempdir()?;
            let render = format!("#!/bin/sh\ngrep -q '\"tmux_prefix\"' \"$3\" && printf %s '{answer}'\n");
            program(&dir.path().join("bin/mios-unit-gen"), &render);
            let run = script(dir.path(), &step).env("MIOS_TOML_ROOT", repo());
            let root = dir.path().join("root");
            if let Some(says) = says {
                run.refused(says)?;
                assert!(!root.exists(), "{answer} left files");
            } else {
                run.ok()?;
                assert_eq!(fs::read_to_string(root.join("etc/a/b.conf"))?, "one\n");
                assert_eq!(fs::read_to_string(root.join("usr/c"))?, "é");
            }
        }
        Ok(())
    }),
    ("the wayvnc receipt names the build, whatever text its version is", || {
        let file = "automation/70-bake-wayvnc-upstream.sh";
        let from = "https://git.invalid/x.git";
        let body = format!(
            "OUT_DIR=. digest=d PATCH_SHA=p; declare -A REPO SHA\n\
             for p in wayvnc neatvnc aml; do REPO[$p]={from} SHA[$p]=sha-$p; done\n\
             VERSION='wayvnc: \"1=2\"\nneatvnc'\n{}\n{}",
            cut(file, "_step() {", "}\n"),
            cut(file, "_step write-json", "patch=$PATCH_SHA\""),
        );
        let dir = tempfile::tempdir()?;
        script(dir.path(), &body).ok()?;
        let mut receipt: Value = serde_json::from_str(&fs::read_to_string(dir.path().join("build.json"))?)?;
        let built = receipt["built_at"].take();
        assert!(built.as_str().is_some_and(|at| at.len() == 20 && at.ends_with('Z')), "{built}");
        let part = |name: &str| json!({"repo": from, "commit": format!("sha-{name}")});
        let wanted = json!({
            "version": "wayvnc: \"1=2\"\nneatvnc", "arch": std::env::consts::ARCH, "sha256": "d", "built_at": null,
            "wayvnc": part("wayvnc"), "neatvnc": part("neatvnc"), "aml": part("aml"), "patch": "p",
        });
        assert_eq!(receipt, wanted);
        Ok(())
    }),
    ("a model snapshot is one whole commit with the hub's checksums, or nothing is left of it", || {
        let step = cut("automation/73-model-prep.sh", "# HF_TOKEN reaches", "    exit 1\nfi\n");
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let file = |name: &str, sha: &str| match sha {
            "" => json!({"rfilename": name}),
            sha => json!({"rfilename": name, "lfs": {"sha256": sha}}),
        };
        let good = [file("a b/w.safetensors", abc), file("config.json", "")];
        let skipped = [file("x/y.pth", ""), file("original/w", ""), file("m.gguf", abc)];
        let list = |more: &[Value]| json!({"sha": "c0", "siblings": ([&good[..], more].concat())}).to_string();
        for (what, reply, fits) in [
            ("good", list(&skipped), true),
            ("a wrong checksum", list(&[file("config.json", &"0".repeat(64))]), false),
            ("a missing file", list(&[file("gone.json", "")]), false),
            ("a path out of the folder", list(&[file("../config.json", "")]), false),
            ("no files", r#"{"sha":"c0","siblings":[]}"#.into(), false),
            ("no commit", r#"{"siblings":[]}"#.into(), false),
            ("not JSON", "<html>".into(), false),
        ] {
            let dir = tempfile::tempdir()?;
            let at = |path: &str| dir.path().join(path);
            program(&at("bin/curl"), HUB);
            write(&at("hub/api/models/o/r/revision/main?blobs=true"), &reply);
            write(&at("hub/o/r/resolve/c0/a%20b/w.safetensors"), "abc");
            write(&at("hub/o/r/resolve/c0/config.json"), "{}");
            write(&at("hub/o/r/resolve/c0/../config.json"), "{}");
            fs::create_dir(at("seed"))?;
            let done = script(dir.path(), &format!("MODEL=o/r SEED_DIR=seed\n{step}"));
            let done = done.env("HF_TOKEN", "hf_private").done()?;
            let left = run("find").args(["seed", "-type", "f"]).dir(dir.path()).ok()?;
            let mut left: Vec<_> = left.lines().collect();
            left.sort_unstable();
            if fits {
                assert_eq!((done.code, done.out.as_str()), (0, "baked o/r -> seed\n"), "{}", done.err);
                assert_eq!(left, ["seed/a b/w.safetensors", "seed/config.json"]);
                has(&fs::read_to_string(at("headers.log"))?, &["Authorization: Bearer hf_private"])?;
            } else {
                assert_eq!(done.code, 1, "{what}");
                has(&done.err, &["Download failed"])?;
                assert!(left.is_empty(), "{what} left {left:?}");
            }
            lacks(&(done.out + &done.err + &fs::read_to_string(at("args.log"))?), &["hf_private"])?;
        }
        Ok(())
    }),
    ("the kernel command line holds what the settings demand, or what stands in when they demand nothing", || {
        let file = "automation/76-uki-render.sh";
        let dir = tree(&[file, "usr/lib/mios/log.sh"]);
        let native = repo().join("tools/lib/native.sh");
        let native = format!("#!/bin/bash\nexec bash '{}' \"$@\"\n", native.display());
        program(&dir.path().join("tools/lib/native.sh"), &native);
        for (settings, line, fits) in [
            ("[security.kargs]\nrequired = [\"a=\", \"b\"]", "x a=1 b", true),
            ("[security.kargs]\nrequired = [\"a=\", \"b\"]", "a=1 bb enforcing=1 lockdown=integrity", false),
            ("[security.kargs]\nrequired = []", "enforcing=1 lockdown=integrity", true),
            ("[security.kargs]\nrequired = []", "enforcing=1", false),
            ("[security]\nx = 1", "lockdown=integrity", false),
            ("broken", "enforcing=1 lockdown=integrity", false),
        ] {
            write(&dir.path().join("usr/share/mios/mios.toml"), settings);
            write(&dir.path().join("cmdline"), line);
            let check = run("bash").args([dir.path().join(file)]);
            let check = check.env("MIOS_UKI_VERIFY_ONLY", dir.path().join("cmdline"));
            if fits {
                check.ok()?;
            } else {
                let broken = settings == "broken";
                check.refused(if broken { "cannot read" } else { "required security kargs missing" })?;
            }
        }
        Ok(())
    }),
    ("removing the compilers takes their two homes below /usr and nothing else", || {
        let step = cut("automation/91-strip-build-toolchain.sh", "    for _home in", "    done\n");
        let step = format!("rm() {{ printf '%s\\n' \"$@\" >>removed; }}\nTOML_FILE=x.toml\n{step}");
        for (settings, removed) in [
            ("rustup_home = '/usr/r'\ncargo_home = '/usr/c d'", "-rf\n/usr/r\n-rf\n/usr/c d\n"),
            ("rustup_home = '/usr/'\ncargo_home = '/home/c'", ""),
            ("cargo_home = '/usr/c'", "-rf\n/usr/c\n"),
            ("", ""),
        ] {
            let dir = tempfile::tempdir()?;
            write(&dir.path().join("x.toml"), &format!("[build.toolchain]\n{settings}"));
            script(dir.path(), &step).ok()?;
            let log = fs::read_to_string(dir.path().join("removed")).unwrap_or_default();
            assert_eq!(log, removed, "{settings}");
        }
        Ok(())
    }),
    ("the terminal's build tools are installed only from their own index and by sha256", || {
        let step = cut("automation/59-tools.sh", "    local name=", "    fi\n");
        let step = format!("convert() {{ temporary=out tools_lock=lock.json\n{step}\n}}\nconvert");
        let shipped = text("usr/share/mios/open-terminal/build-tools.json");
        let rows: Vec<Value> = serde_json::from_str(shipped)?;
        let of = |row: &Value, key: &str| row[key].as_str().unwrap().to_string();
        let lines: String = rows
            .iter()
            .map(|r| format!("{} @ {} --hash=sha256:{}\n", of(r, "name"), of(r, "url"), of(r, "sha256")))
            .collect();
        let mut locks = vec![shipped.to_string(), "[]".into(), "{".into(), "[{}]".into()];
        let url = of(&rows[0], "url");
        for (key, bad) in [
            ("sha256", "0".repeat(63)),
            ("sha256", "A".repeat(64)),
            ("name", "a b".into()),
            ("name", String::new()),
            ("url", url.replace("https:", "http:")),
            ("url", url.replace("files.", "evil.")),
            ("url", url.replace(".org/", ".org.evil/")),
            ("url", format!("{url}?x")),
            ("url", format!("{url}#x")),
            ("url", format!("{url} x")),
            ("url", format!("{url}\tx")),
        ] {
            let mut rows = rows.clone();
            rows.last_mut().unwrap()[key] = bad.into();
            locks.push(json!(rows).to_string());
        }
        for (at, lock) in locks.iter().enumerate() {
            let dir = tempfile::tempdir()?;
            write(&dir.path().join("lock.json"), lock);
            let convert = script(dir.path(), &step);
            if at == 0 {
                convert.ok()?;
                assert_eq!(fs::read_to_string(dir.path().join("out"))?, lines);
            } else {
                convert.refused("Open Terminal build tool lock")?;
                assert!(!dir.path().join("out").exists(), "{lock}");
            }
        }
        Ok(())
    }),
];
