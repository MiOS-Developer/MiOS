// AI-hint: Tests of the native programs' linkage, sync and settings.
// AI-related: src/mios-rs/mios-tests/src/repo_checks.rs, src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use std::{
    collections::BTreeSet,
    error::Error,
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

pub const CASES: &[Case] = &[
    ("mios-toml-get answers alike in Python and in Rust", || {
        let dir = tempfile::tempdir()?;
        let vendor = dir.path().join("usr/share/mios/mios.toml");
        let ask = |rust: bool, args: &[&str]| {
            let run = match rust {
                true => native("mios-toml-get"),
                false => run("python3")
                    .args(["usr/libexec/mios/mios-toml-get"])
                    .env("MIOS_NATIVE_BIN_DIR", ""),
            };
            run.args(args)
                .env("MIOS_TOML_ROOT", dir.path())
                .env("MIOS_VENDOR_TOML", &vendor)
                .env("MIOS_HOST_TOML", dir.path().join("no-host"))
                .env("MIOS_USER_TOML", dir.path().join("no-user"))
                .done()
        };
        for rust in [false, true] {
            write(
                &vendor,
                "[a]\ns = \"Say \\\"hi\\\" 🚀 \\n \\t \\u2764\"\nn = 8085\nyes = true\n",
            );
            for (args, wanted) in [
                (["a", "s"], "Say \"hi\" 🚀 \n \t \u{2764}"),
                (["a", "n"], "8085"),
                (["a", "yes"], "true"),
                (["a", "gone"], ""),
                (["a", ""], ""),
                (["a.b.c.d", "leaf"], ""),
                (["a", "--no-such-flag"], ""),
            ] {
                let got = ask(rust, &args)?;
                let got = (got.code, got.out.as_str(), got.err.as_str());
                assert_eq!(got, (0, &*format!("{wanted}\n"), ""), "{rust} {args:?}");
            }
            for args in [&["--help"][..], &["--no-such-flag"]] {
                let got = ask(rust, args)?;
                assert!((0..=2).contains(&got.code), "{rust} {args:?} {got:?}");
                lacks(&got.err, &["Traceback", "panicked"])?;
                if args == ["--help"] {
                    assert_ne!(got.code, 1, "{rust}");
                    has(&(got.out + &got.err).to_lowercase(), &["usage"])?;
                }
            }
            write(&vendor, "");
            let empty = ask(rust, &["a", "n"])?;
            assert_eq!((empty.code, &*empty.out), (0, "\n"), "{rust}");
            write(&vendor, "n = [1\n");
            let broken = ask(rust, &["a", "n"])?;
            // The Python reader skips a file it cannot parse without a word.
            assert!(broken.out.trim().is_empty(), "{rust}: {broken:?}");
            assert!(!rust || !broken.err.is_empty(), "{broken:?}");
        }
        Ok(())
    }),
    ("shipped settings the native programs read", || {
        assert_eq!(setting(&["ports", "headscale"]).as_integer(), Some(8085));
        assert!(setting(&["ports", "llm_light"]).as_integer() > Some(1024));
        for key in ["name", "base", "sidecars"] {
            setting(&["image", key]);
        }
        assert!(setting(&["ci", "tiers"]).is_table());
        let mirrored = setting(&["bootstrap", "sync", "mirror_files"]).as_array();
        let mirrored = mirrored.ok_or("mirror_files is not a list")?;
        assert!(!mirrored.is_empty());
        for file in mirrored {
            let file = file.as_str().ok_or("not a path")?;
            assert!(repo().join(file).is_file(), "mirrored, but gone: {file}");
        }
        Ok(())
    }),
    ("every verb says what it does", || {
        let verbs = setting(&["verbs"]).as_table().unwrap();
        assert!(verbs.len() > 1 && silent_verbs(verbs).is_empty());
        let bad = "[_defaults]\n[ok]\ndesc=''\n[cli]\ndescription=''\nsurface=''\n[no_surface]\ndescription=''\n[none]\ncmd=''";
        assert_eq!(silent_verbs(&bad.parse()?), ["no_surface", "none"]);
        Ok(())
    }),
    (
        "automation scripts start with a shebang and have no space in their name",
        || {
            let scripts = files(r"^automation/[^/]+\.sh$");
            for phase in ["automation/20-hardware.sh", "automation/76-uki-render.sh"] {
                assert!(scripts.contains(&phase), "{phase} is gone");
            }
            let good = |path: &str, text: &str| text.starts_with("#!") && !path.contains(' ');
            let bad: Vec<_> = scripts.iter().filter(|p| !good(p, text(p))).collect();
            assert!(bad.is_empty(), "{bad:?}");
            assert!(!good("a b.sh", "#!/bin/sh\n") && !good("a.sh", "# x\n#!/bin/sh\n"));
            Ok(())
        },
    ),
    (
        "every tool in libexec is there and every link leads to a program",
        || {
            let dir = repo().join("usr/libexec/mios");
            for tool in ["mios-doctor", "mios-sync-toml", "mios-toml-get"] {
                assert!(dir.join(tool).symlink_metadata().is_ok(), "{tool} is gone");
            }
            let tools = native("miosd").args(["run"]).done()?.out;
            let mut programs = BTreeSet::new();
            for group in setting(&["build", "native", "categories"])
                .as_table()
                .unwrap()
                .values()
            {
                let names = group["binaries"].as_array().unwrap();
                programs.extend(names.iter().filter_map(|name| name.as_str()));
            }
            let bad = dead_tools(&dir, &tools.lines().collect(), &programs)?;
            assert!(bad.is_empty(), "{bad:?}");

            let planted = tempfile::tempdir()?;
            let dir = planted.path().join("usr/libexec/mios");
            write(&dir.join("fine"), "x");
            write(&dir.join("empty"), "");
            for (name, target) in [
                ("ported", "../../bin/miosd"),
                ("not-ported", "../../bin/miosd"),
                ("alias", "fine"),
                ("built", "mios-gen"),
                ("itself", "itself"),
                ("to-empty", "empty"),
                ("gone", "nothing"),
                ("home", "/home/mios/tool"),
                ("windows", "C:\\tool"),
            ] {
                symlink(target, dir.join(name))?;
            }
            let bad = dead_tools(&dir, &["ported"].into(), &["mios-gen"].into())?;
            assert_eq!(
                bad,
                [
                    "empty",
                    "gone",
                    "home",
                    "itself",
                    "not-ported",
                    "to-empty",
                    "windows"
                ]
            );
            Ok(())
        },
    ),
    (
        "the native daemons hold no cloud address and no port",
        || {
            for daemon in ["mios-agent-relay", "mios-wallpaperd", "mios-launch"] {
                let sources = files(&format!(r"^tools/native/{daemon}/src/.*\.rs$"));
                assert!(!sources.is_empty(), "{daemon} has no source");
                for path in sources {
                    lacks(text(path), HARDCODED).map_err(|e| format!("{path}: {e}"))?;
                }
            }
            assert!(lacks("let port = \":8085\";", HARDCODED).is_err());
            Ok(())
        },
    ),
    ("miosd starts without any host tool", || {
        let shown = run(miosd_program()?)
            .args(["--help"])
            .env("PATH", "")
            .ok()?;
        assert!(!shown.trim().is_empty());
        Ok(())
    }),
    (
        "mios-gen sync plans without writing, then copies and registers",
        || {
            let dir = tempfile::tempdir()?;
            let (root, output) = (dir.path(), dir.path().join("output"));
            write(
            &root.join("usr/share/mios/mios.toml"),
            "[generation.sync]\nunit_projections = []\n[[generation.sync.steps]]\nid = 'copy'\ncopy = ['input', 'output']\n[[generation.sync.steps]]\nid = 'census'\nregister = true\n",
        );
            write(&root.join("input"), "new\n");
            write(&output, "old\n");
            let git = |args: &[&str]| run("git").dir(root).args(args).ok();
            git(&["init", "-q"])?;
            git(&["add", "."])?;
            write(&root.join("new tool.sh"), "x\n");
            let index = || fs::read(root.join(".git/index"));
            let sync = || native("mios-gen").args(["sync", "--root"]).args([root]);
            let before = index()?;

            let plan: serde_json::Value = serde_json::from_str(&sync().args(["--plan"]).ok()?)?;
            assert_eq!(plan["steps"].as_array().map(Vec::len), Some(2));
            assert_eq!(
                (fs::read_to_string(&output)?, index()?),
                ("old\n".into(), before)
            );

            has(&sync().ok()?, &["registered intent-to-add: new tool.sh"])?;
            assert_eq!(fs::read_to_string(&output)?, "new\n");
            has(&git(&["ls-files"])?, &["new tool.sh"])?;
            assert_eq!(git(&["diff", "--cached", "--", "new tool.sh"])?, "");
            let unknown = native("mios-gen").args(["bootstrap-sync", "--no-such-flag"]);
            unknown.refused("unexpected argument")?;
            Ok(())
        },
    ),
    (
        "the native catalog prints its paths, or nothing if one is wrong",
        || {
            let (source, image) = (tempfile::tempdir()?, tempfile::tempdir()?);
            let vendor = source.path().join("usr/share/mios/mios.toml");
            write(&vendor, NATIVE_CATALOG);
            let paths = || {
                let run = run(miosd_program()?)
                    .args(["native-overlay-paths", "--arch", "aarch64", "--root"])
                    .args([source.path(), Path::new("--installed-root"), image.path()])
                    .env("PATH", "")
                    .env("MIOS_TOML_ROOT", source.path())
                    .env("MIOS_VENDOR_TOML", &vendor)
                    .env("MIOS_HOST_TOML", source.path().join("no-host"))
                    .env("MIOS_USER_TOML", source.path().join("no-user"));
                run.done()
            };
            fs::create_dir_all(image.path().join("usr/libexec/mios"))?;
            for name in ["a", "b"] {
                fs::write(
                    stand_in(&image.path().join("usr/bin"), name, ""),
                    static_program(),
                )?;
                symlink(
                    format!("/usr/bin/{name}"),
                    image.path().join("usr/libexec/mios").join(name),
                )?;
            }
            let good = paths()?;
            let wanted = "./bin/a\n./bin/b\n./libexec/mios/a\n./libexec/mios/b\n";
            assert_eq!((good.code, &*good.out, &*good.err), (0, wanted, ""));
            for replaced in [Some("#!/bin/sh\nexit 0\n"), None] {
                fs::remove_file(image.path().join("usr/bin/b"))?;
                if let Some(text) = replaced {
                    stand_in(&image.path().join("usr/bin"), "b", text);
                }
                let bad = paths()?;
                assert!(bad.code != 0 && bad.out.is_empty(), "{bad:?}");
                has(
                    &bad.err,
                    &["Native overlay prerequisites: installed native b"],
                )?;
            }
            Ok(())
        },
    ),
    (
        "the image overlay keeps the native programs and replaces the rest",
        || {
            let script = text("automation/01-system-files-overlay.sh");
            let (start, tail) = script.split_once("_miosd=\"\"\n").ok_or("no preflight")?;
            let (preflight, writes) = tail.split_once("mios_step ").ok_or("no first step")?;
            for before in [start, preflight] {
                lacks(before, &["install -", "tar -", "cp -"])?;
            }
            let tar = writes
                .lines()
                .find(|line| line.contains("tar -C \"${CTX}/usr\" "));
            let tar = tar
                .ok_or("no usr overlay")?
                .replace("-C /usr ", "-C \"$IMAGE\" ");

            let dir = tempfile::tempdir()?;
            let (source, image) = (dir.path().join("source"), dir.path().join("image"));
            for name in ["bin/tool", "bin/alias", "libexec/mios/fallback"] {
                write(&source.join("usr").join(name), "source");
            }
            let overlay = |miosd: &str| -> Result<Run, Box<dyn Error>> {
                fs::remove_dir_all(&image).ok();
                write(&image.join("bin/tool"), "built");
                write(&image.join("libexec/mios/fallback"), "old");
                symlink("/usr/bin/tool", image.join("bin/alias"))?;
                let steps = format!("set -euo pipefail\nmios_err() {{ echo \"$*\" >&2; }}\n_miosd=\n{preflight}\n{tar}\n");
                Ok(run(stand_in(
                    dir.path(),
                    "overlay",
                    &format!("#!/bin/bash\n{steps}"),
                ))
                .env("MIOS_MIOSD_BIN", stand_in(dir.path(), "miosd", miosd))
                .env("CTX", &source)
                .env("IMAGE", &image))
            };
            let read = |name: &str| fs::read_to_string(image.join(name));
            overlay("#!/bin/sh\nprintf './bin/tool\\n./bin/alias\\n'\n")?.ok()?;
            assert_eq!(read("bin/tool")?, "built");
            assert_eq!(
                fs::read_link(image.join("bin/alias"))?,
                Path::new("/usr/bin/tool")
            );
            assert_eq!(read("libexec/mios/fallback")?, "source");

            overlay("#!/bin/sh\nexit 1\n")?.refused("Native catalog must be installed")?;
            assert_eq!(read("libexec/mios/fallback")?, "old");
            Ok(())
        },
    ),
];

const HARDCODED: &[&str] = &[
    "generativelanguage.googleapis.com",
    "api.openai.com",
    "api.anthropic.com",
    "\":8085\"",
    "\":11450\"",
];

const NATIVE_CATALOG: &str = r#"[build.native]
workspaces = ["x"]
windows_only = []
[build.native.linux]
jobs = 1
targets = { aarch64 = "aarch64-unknown-linux-musl" }
linker = "rust-lld"
rustflags = ["-C", "target-feature=+crt-static"]
pie = { aarch64 = false }
[build.native.categories]
cli = { binaries = ["a", "b"], install_dir = "/usr/bin", expose_bin = false, compat_dirs = ["/usr/libexec/mios"] }
apps = { binaries = [], install_dir = "/usr/bin", expose_bin = false, compat_dirs = [] }
services = { binaries = [], install_dir = "/usr/bin", expose_bin = false, compat_dirs = [] }
daemons = { binaries = [], install_dir = "/usr/bin", expose_bin = false, compat_dirs = [] }
"#;

/// A static aarch64 program as small as the check accepts: one executable segment that holds the entry point.
fn static_program() -> Vec<u8> {
    let mut elf = vec![0u8; 120];
    elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    // Type, machine, version, program headers' offset, header size, entry size, count; then load, executable, sizes.
    let fields = [
        (16, 2),
        (18, 183),
        (20, 1),
        (32, 64),
        (52, 64),
        (54, 56),
        (56, 1),
    ];
    for (at, value) in fields
        .into_iter()
        .chain([(64, 1), (68, 5), (96, 120), (104, 120)])
    {
        elf[at] = value;
    }
    elf
}

/// An agent verb has `desc`; a command of `mios` has `description` and `surface`.
fn silent_verbs(verbs: &toml::Table) -> Vec<&str> {
    let silent = |name: &str| {
        let has = |key| verbs[name].get(key).is_some();
        name != "_defaults" && !has("desc") && !(has("description") && has("surface"))
    };
    let names = verbs.keys().map(String::as_str);
    let mut names: Vec<_> = names.filter(|name| silent(name)).collect();
    names.sort_unstable();
    names
}

/// The empty files in `dir`, and the links to nothing or to an empty file. A link to usr/bin/miosd needs its name in
/// `tools`; one to a program that only the image build makes needs that program in `programs`.
fn dead_tools(
    dir: &Path,
    tools: &BTreeSet<&str>,
    programs: &BTreeSet<&str>,
) -> Result<Vec<String>, Box<dyn Error>> {
    let full = |path: &Path| path.metadata().is_ok_and(|m| m.is_dir() || m.len() > 0);
    let mut dead = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let alive = match fs::read_link(&path) {
            Ok(to) if to == Path::new("../../bin/miosd") => tools.contains(&*name),
            Ok(to) => {
                let built = to.to_str().is_some_and(|to| programs.contains(to));
                to.is_relative() && (built || full(&path))
            }
            Err(_) => full(&path),
        };
        if !alive {
            dead.push(name);
        }
    }
    dead.sort();
    Ok(dead)
}

/// The miosd that tools/lib/native.sh would start.
fn miosd_program() -> Result<PathBuf, Box<dyn Error>> {
    let find = "exec() { printf %s \"$1\"; builtin exit; }; . tools/lib/native.sh miosd";
    let found = run("bash").args(["-c", find]).ok()?;
    Ok(found.into())
}
