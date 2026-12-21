// AI-hint: Verifies built disk and archive artifacts against [deploy.formats], and proves that verifier rejects empty, partial and corrupt build trees.
use super::support::{at, repr_str, ssot, text_lossy, Check, Ctx};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

pub const CHECKS: &[super::Named] = &[("verify-images", verify_images)];
pub const TOOLS: &[super::Tool] = &[("verify-images.py", verify_images_tool)];

/// Bytes at an offset; a negative offset counts back from the end of the file.
type Signature = (i64, &'static [u8]);

/// What each suffix is, in bytes; any one signature is enough. A whole-disk image has no magic of
/// its own, only a GPT header or an MBR boot signature.
const MAGIC: &[(&str, &[Signature])] = &[
    (".iso", &[(32769, b"CD001")]),
    (".qcow2", &[(0, b"QFI\xfb")]),
    (".vhdx", &[(0, b"vhdxfile")]),
    (".vhd", &[(-512, b"conectix"), (0, b"conectix")]),
    (".gz", &[(0, b"\x1f\x8b")]),
    (".tar", &[(257, b"ustar")]),
    (".wsl2", &[(0, b"\x1f\x8b"), (257, b"ustar")]),
    (".raw", &[(512, b"EFI PART"), (510, b"\x55\xaa")]),
];

fn has_bytes(path: &Path, (offset, expected): Signature) -> io::Result<bool> {
    let mut file = File::open(path)?;
    file.seek(match u64::try_from(offset) {
        Ok(start) => SeekFrom::Start(start),
        Err(_) => SeekFrom::End(offset),
    })?;
    let mut got = Vec::new();
    file.take(expected.len() as u64).read_to_end(&mut got)?;
    Ok(got == expected)
}

/// The signature found, or why the file is not what its suffix says.
fn magic(path: &Path) -> Result<String, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // Leading dots never start a suffix, however many there are.
    let suffix = name
        .trim_start_matches('.')
        .rsplit_once('.')
        .map_or(String::new(), |(_, ext)| format!(".{}", ext.to_lowercase()));
    let Some((_, signatures)) = MAGIC.iter().find(|m| m.0 == suffix) else {
        let what = if suffix.is_empty() {
            "a suffix-less file"
        } else {
            &suffix
        };
        return Err(format!("no magic is defined for {what}"));
    };
    for &(offset, expected) in *signatures {
        if has_bytes(path, (offset, expected)).map_err(|e| format!("unreadable ({e})"))? {
            let hex: String = expected.iter().map(|b| format!("{b:02x}")).collect();
            return Ok(format!("{hex} at {offset}"));
        }
    }
    Err(format!("none of the {suffix} signatures are present"))
}

/// Output globs of every format that writes a file, by format name.
fn required_formats(ssot: &toml::Value) -> Result<BTreeMap<&str, Vec<&str>>, String> {
    let mut required = BTreeMap::new();
    let formats = at(ssot, "deploy.formats").and_then(toml::Value::as_table);
    for (name, spec) in formats.into_iter().flatten() {
        let Some(artifacts) = spec.get("artifacts") else {
            continue;
        };
        let globs: Option<Vec<_>> = artifacts
            .as_array()
            .and_then(|list| list.iter().map(toml::Value::as_str).collect());
        let globs = globs.ok_or_else(|| {
            format!("[deploy.formats.{name}].artifacts is not an array of strings")
        })?;
        if !globs.is_empty() {
            required.insert(name.as_str(), globs);
        }
    }
    Ok(required)
}

fn min_bytes(ssot: &toml::Value, default: i64) -> Result<i64, String> {
    let Some(verify) = at(ssot, "deploy.verify") else {
        return Ok(default);
    };
    let verify = verify
        .as_table()
        .ok_or("[deploy].verify is not a table")?
        .get("min_bytes");
    verify.map_or(Ok(default), |v| {
        v.as_integer()
            .ok_or_else(|| "[deploy.verify].min_bytes is not an integer".to_owned())
    })
}

/// Files under `outdir` matching any of `globs`, where `*` spans neither `/` nor a leading dot.
/// Walked here because `glob::glob` panics on a file name that is not UTF-8.
fn matching(outdir: &Path, globs: &[&str]) -> Result<BTreeSet<PathBuf>, String> {
    let mut found = BTreeSet::new();
    for glob in globs {
        let mut paths = vec![outdir.to_owned()];
        for part in glob.split('/') {
            if !part.contains(['*', '?', '[']) {
                paths.iter_mut().for_each(|p| p.push(part));
                continue;
            }
            // `**` is an ordinary `*` here, not a recursive match.
            let mut single = part.to_owned();
            while single.contains("**") {
                single = single.replace("**", "*");
            }
            let pattern =
                glob::Pattern::new(&single).map_err(|e| format!("artifact glob {glob}: {e}"))?;
            let entries = paths.iter().filter_map(|dir| fs::read_dir(dir).ok());
            paths = entries
                .flat_map(Iterator::flatten)
                .filter(|entry| {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    (part.starts_with('.') || !name.starts_with('.')) && pattern.matches(&name)
                })
                .map(|entry| entry.path())
                .collect();
        }
        found.extend(paths.into_iter().filter(|p| p.is_file()));
    }
    Ok(found)
}

/// Whether every declared format produced a real artifact under `outdir`, and the report saying so.
fn verify(ssot: &toml::Value, outdir: &Path) -> Result<(bool, String), String> {
    let required = required_formats(ssot)?;
    let floor = min_bytes(ssot, 0)?;
    let mut out = format!(
        "[verify] Walking {} against the {} file format(s) [deploy.formats] declares\n",
        outdir.display(),
        required.len()
    );
    if required.is_empty() {
        out.push_str(
            "  [FAIL] [deploy.formats] declares no file-producing format, so this gate would pass over anything at all\n",
        );
        return Ok((false, out));
    }
    let outdir = if outdir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        outdir
    };
    let mut missing = Vec::new();
    let (mut bad, mut ok) = (0, 0);
    for (name, globs) in required {
        let found = matching(outdir, &globs)?;
        if found.is_empty() {
            let globs = globs.join(", ");
            let _ = writeln!(out, "  [MISSING] {name:<14} nothing matched {globs}");
            missing.push(name);
        }
        for path in found {
            let rel = path.strip_prefix(outdir).unwrap_or(&path).to_string_lossy();
            let size = fs::metadata(&path)
                .map_err(|e| format!("{}: {e}", path.display()))?
                .len();
            let verdict = if i128::from(size) < i128::from(floor) {
                Err(format!("{size} bytes, under the {floor}-byte floor"))
            } else {
                magic(&path)
            };
            let _ = match verdict {
                Ok(why) => {
                    ok += 1;
                    writeln!(
                        out,
                        "  [OK]   {name:<14} {rel:<44} {size:>15} bytes  magic={why}"
                    )
                }
                Err(why) => {
                    bad += 1;
                    writeln!(out, "  [FAIL] {name:<14} {rel}: {why}")
                }
            };
        }
    }
    let _ = writeln!(
        out,
        "\n[verify] {ok} artifact(s) passed, {bad} failed, {} declared format(s) produced nothing",
        missing.len()
    );
    if !missing.is_empty() {
        let _ = writeln!(out, "[verify] FAIL: no artifact for {}", missing.join(", "));
    }
    if ok == 0 && bad == 0 {
        out.push_str(
            "[verify] FAIL: nothing was verified. An empty build tree is not a pass -- run 'just all' before publishing.\n",
        );
    }
    let clean = missing.is_empty() && bad == 0;
    if clean {
        out.push_str("[verify] PASS: every declared format produced a real artifact\n");
    }
    Ok((clean, out))
}

fn run_tool(root: Option<PathBuf>, outdir: Option<PathBuf>) -> Result<(bool, String), String> {
    // Not MIOS_ROOT: on an installed system that is the running image, whose build tree is not the
    // one being published.
    let from_env = std::env::var_os("MIOS_DRIFT_ROOT").filter(|v| !v.is_empty());
    let root = match root.or(from_env.map(PathBuf::from)) {
        Some(root) => root,
        None => std::env::current_dir().map_err(|e| format!("current directory: {e}"))?,
    };
    let ssot = ssot(&root)?;
    let outdir = match (outdir, at(&ssot, "build.artifacts.output_dir")) {
        (Some(dir), _) => dir,
        (None, None) => root.join("build"),
        (None, Some(dir)) => root.join(
            dir.as_str()
                .ok_or("[build.artifacts].output_dir is not a string")?,
        ),
    };
    verify(&ssot, &outdir)
}

fn verify_images_tool(args: &[String]) -> i32 {
    let (mut root, mut outdir) = (None, None);
    for pair in args.chunks(2) {
        match pair {
            [flag, dir] if flag == "--root" => root = Some(PathBuf::from(dir)),
            [flag, dir] if flag == "--output-dir" => outdir = Some(PathBuf::from(dir)),
            _ => {
                eprintln!("usage: verify-images.py [--root DIR] [--output-dir DIR]");
                return 2;
            }
        }
    }
    match run_tool(root, outdir) {
        Ok((clean, out)) => {
            print!("{out}");
            i32::from(!clean)
        }
        Err(why) => {
            eprintln!("[verify] could not run: {why}");
            2
        }
    }
}

/// One acceptable artifact per format: name, path in the build tree, and the bytes that make it so.
/// Written out rather than taken from MAGIC, which is what they test.
type Fixture = (&'static str, &'static str, &'static [(u64, &'static [u8])]);
const FIXTURES: [Fixture; 7] = [
    (
        "oci-archive",
        "oci-archive/mios-test.tar",
        &[(257, b"ustar")],
    ),
    (
        "raw",
        "raw/image/disk.raw",
        &[(510, b"\x55\xaa"), (512, b"EFI PART")],
    ),
    ("iso", "iso/bootiso/install.iso", &[(32769, b"CD001")]),
    (
        "usb-installer",
        "usb-installer/install-usb.iso",
        &[(32769, b"CD001")],
    ),
    ("qcow2", "qcow2/qcow2/disk.qcow2", &[(0, b"QFI\xfb")]),
    ("vhdx", "vhdx/disk.vhdx", &[(0, b"vhdxfile")]),
    ("wsl2", "wsl2/mios-rootfs.tar.gz", &[(0, b"\x1f\x8b")]),
];

/// `size` zero bytes with `placed` written over them; one placed past the end lands at the end.
fn write_fixture(path: &Path, size: u64, placed: &[(u64, &[u8])]) -> Result<(), String> {
    let write = || {
        fs::create_dir_all(path.parent().unwrap_or(path))?;
        let mut file = File::create(path)?;
        file.set_len(size)?;
        for (offset, bytes) in placed {
            file.seek(SeekFrom::Start(size.min(*offset)))?;
            file.write_all(bytes)?;
        }
        Ok(())
    };
    write().map_err(|e: io::Error| format!("{}: {e}", path.display()))
}

/// The Justfile still runs the verifier, `publish` waits for it, and every format `all` builds
/// says where its output lands.
fn wiring(root: &Path, ssot: &toml::Value) -> Result<Vec<String>, String> {
    let path = root.join("Justfile");
    if !path.is_file() {
        return Ok(vec![
            "Justfile is missing, so nothing verifies anything".into()
        ]);
    }
    let just = text_lossy(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let first = |pattern: &str| -> Result<Option<&str>, String> {
        let re = Regex::new(pattern).map_err(|e| e.to_string())?;
        Ok(re
            .captures(&just)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str()))
    };
    let mut findings = Vec::new();
    match first(r"(?m)^verify-images:\n((?:[ \t]+[^\n]*\n|\n)*)")? {
        None => findings.push("the Justfile defines no verify-images recipe".to_owned()),
        Some(recipe) if !recipe.contains("tools/verify-images.py") => findings.push(
            "the verify-images recipe no longer runs tools/verify-images.py -- an inline glob loop is how this gate came to pass over an empty tree".to_owned(),
        ),
        Some(_) => {}
    }
    match first(r"(?m)^publish:([^\n]*)")? {
        None => findings.push("the Justfile defines no publish recipe".to_owned()),
        Some(needs) if !needs.split_whitespace().any(|n| n == "verify-images") => findings.push(
            "publish no longer depends on verify-images, so the push is guarded by nothing"
                .to_owned(),
        ),
        Some(_) => {}
    }
    let required = required_formats(ssot)?;
    let formats = at(ssot, "deploy.formats").and_then(toml::Value::as_table);
    let by_target: HashMap<_, _> = formats
        .into_iter()
        .flatten()
        .filter_map(|(name, spec)| Some((spec.get("target")?.as_str()?, name.as_str())))
        .collect();
    let built = first(r"(?m)^all:([^\n]*)")?.unwrap_or_default();
    for target in built.split_whitespace().filter(|t| *t != "build") {
        match by_target.get(target) {
            None => findings.push(format!(
                "the all target builds {}, which no [deploy.formats] entry claims",
                repr_str(target)
            )),
            Some(name) if !required.contains_key(name) => findings.push(format!(
                "[deploy.formats.{name}] declares no artifacts globs, so the format the all target builds is one the verifier does not require"
            )),
            Some(_) => {}
        }
    }
    Ok(findings)
}

/// Runs the verifier over an empty tree, a complete one, and the complete one with each artifact
/// missing or one corrupt.
fn behaviour(ssot: &toml::Value) -> Result<Vec<String>, String> {
    let size = min_bytes(ssot, 1_048_576)?.saturating_add(4096);
    let size =
        u64::try_from(size).map_err(|_| "[deploy.verify].min_bytes is negative".to_owned())?;
    let tmp = tempfile::Builder::new()
        .prefix("mios-verify-images-")
        .tempdir()
        .map_err(|e| format!("temporary directory: {e}"))?;
    let mut findings = Vec::new();

    let (clean, out) = verify(ssot, &tmp.path().join("empty"))?;
    if clean {
        findings.push(
            "verify-images returned success over an empty build tree -- this is the defect the gate exists to catch".to_owned(),
        );
    }
    for (name, ..) in FIXTURES.iter().filter(|f| !out.contains(f.0)) {
        findings.push(format!(
            "verify-images did not name the missing format {} when nothing was built",
            repr_str(name)
        ));
    }

    let full = tmp.path().join("full");
    for (_, rel, placed) in FIXTURES {
        write_fixture(&full.join(rel), size, placed)?;
    }
    let (clean, out) = verify(ssot, &full)?;
    if !clean {
        findings.push(format!(
            "verify-images rejected a complete set of valid artifacts (exit 1):\n{}",
            out.trim()
        ));
    }

    let mut by_name = FIXTURES;
    by_name.sort_unstable_by_key(|f| f.0);
    for (name, rel, placed) in by_name {
        let path = full.join(rel);
        fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let (clean, out) = verify(ssot, &full)?;
        if clean {
            findings.push(format!(
                "verify-images passed with the {name} artifact deleted"
            ));
        } else if !out.contains(name) {
            findings.push(format!(
                "verify-images failed with the {name} artifact deleted but did not name it"
            ));
        }
        write_fixture(&path, size, placed)?;
    }

    for (_, rel, _) in FIXTURES.iter().filter(|f| f.0 == "qcow2") {
        write_fixture(&full.join(rel), size, &[])?;
    }
    if verify(ssot, &full)?.0 {
        findings.push(format!(
            "verify-images passed a {size}-byte run of zeroes named as a qcow2 -- the header it prints is being compared against nothing"
        ));
    }
    Ok(findings)
}

fn verify_images(ctx: &Ctx) -> Check {
    let run = || {
        let ssot = ssot(&ctx.root)?;
        let mut findings = wiring(&ctx.root, &ssot)?;
        if ctx.root.join("tools/verify-images.py").is_file() {
            findings.extend(behaviour(&ssot)?);
        } else {
            findings.push(
                "tools/verify-images.py is absent, so the publish gate has no implementation"
                    .to_owned(),
            );
        }
        Ok(findings)
    };
    run().map_or_else(
        |why: String| Check::cannot_run(why),
        |findings| {
            Check::of(
                findings,
                "an empty tree, a missing format and a corrupt artifact are each rejected by name",
            )
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const JUST: &str = "all: build oci-archive raw iso usb-installer qcow2 vhdx wsl2\n\n\
        verify-images:\n    @python3 ./tools/verify-images.py\n\n\
        publish: all verify-images\n    @true\n";

    /// A tree declaring every fixture's format, except the globs of `without`.
    fn tree(just: &str, without: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let mut toml = "[deploy.verify]\nmin_bytes = 40000\n".to_owned();
        for (name, rel, _) in FIXTURES {
            let dir = Path::new(rel).parent().unwrap().display();
            let globs = if name == without {
                String::new()
            } else {
                format!("'{dir}/*'")
            };
            toml += &format!("[deploy.formats.{name}]\ntarget = '{name}'\nartifacts = [{globs}]\n");
        }
        for (rel, body) in [
            (super::super::support::SSOT, toml.as_str()),
            ("Justfile", just),
            ("tools/verify-images.py", ""),
        ] {
            let path = tmp.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        tmp
    }

    fn check(tree: &tempfile::TempDir) -> Check {
        verify_images(&Ctx {
            root: tree.path().to_owned(),
            args: Vec::new(),
        })
    }

    #[test]
    fn a_wired_verifier_that_rejects_bad_trees_is_clean() {
        let got = check(&tree(JUST, ""));
        assert_eq!((got.findings, got.cannot_run), (Vec::new(), None));
    }

    #[test]
    fn a_recipe_that_checks_nothing_is_found() {
        let just = JUST.replace("@python3 ./tools/verify-images.py", "@true");
        assert_eq!(
            check(&tree(&just, "")).findings,
            ["the verify-images recipe no longer runs tools/verify-images.py -- an inline glob loop is how this gate came to pass over an empty tree"]
        );
    }

    #[test]
    fn a_built_format_without_globs_is_found_by_wiring_and_by_behaviour() {
        assert_eq!(
            check(&tree(JUST, "vhdx")).findings,
            [
                "[deploy.formats.vhdx] declares no artifacts globs, so the format the all target builds is one the verifier does not require",
                "verify-images did not name the missing format 'vhdx' when nothing was built",
                "verify-images passed with the vhdx artifact deleted",
            ]
        );
    }

    #[test]
    fn an_unreadable_ssot_is_not_a_pass() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(check(&tmp).cannot_run.is_some());
    }

    #[test]
    fn the_verifier_reports_each_way_an_artifact_can_be_wrong() {
        let tmp = tempfile::tempdir().unwrap();
        let ssot = "[deploy.verify]\nmin_bytes = 600\n[deploy.formats]\n\
            a.artifacts = ['*.vhd']\nb.artifacts = ['*.qcow2']\nc.artifacts = ['c/*.iso']\nd.artifacts = ['d.*']\n"
            .parse::<toml::Table>()
            .unwrap()
            .into();
        write_fixture(&tmp.path().join("a.vhd"), 1024, &[(512, b"conectix")]).unwrap();
        write_fixture(&tmp.path().join("b.qcow2"), 1024, &[]).unwrap();
        write_fixture(&tmp.path().join(".hidden.qcow2"), 1024, &[]).unwrap();
        write_fixture(&tmp.path().join("d.img"), 1024, &[]).unwrap();
        write_fixture(&tmp.path().join("d.raw"), 100, &[]).unwrap();
        let (clean, out) = verify(&ssot, tmp.path()).unwrap();
        assert!(!clean);
        let lines: Vec<_> = out.lines().skip(1).collect();
        assert_eq!(
            lines,
            [
                "  [OK]   a              a.vhd                                                   1024 bytes  magic=636f6e6563746978 at -512",
                "  [FAIL] b              b.qcow2: none of the .qcow2 signatures are present",
                "  [MISSING] c              nothing matched c/*.iso",
                "  [FAIL] d              d.img: no magic is defined for .img",
                "  [FAIL] d              d.raw: 100 bytes, under the 600-byte floor",
                "",
                "[verify] 1 artifact(s) passed, 3 failed, 1 declared format(s) produced nothing",
                "[verify] FAIL: no artifact for c",
            ]
        );
    }

    #[test]
    fn odd_names_are_judged_rather_than_skipped_or_accepted() {
        use std::os::unix::ffi::OsStrExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("a[1]");
        let ssot = |glob: &str| {
            format!("[deploy.formats.x]\nartifacts = ['{glob}']\n")
                .parse::<toml::Table>()
                .unwrap()
                .into()
        };
        let boot: &[(u64, &[u8])] = &[(510, b"\x55\xaa")];
        write_fixture(&dir.join("good.raw"), 1024, boot).unwrap();
        write_fixture(&dir.join("..raw"), 1024, boot).unwrap();
        assert!(verify(&ssot("*.raw"), &dir).unwrap().0);
        for glob in ["*.raw/", "..raw"] {
            assert!(!verify(&ssot(glob), &dir).unwrap().0, "{glob}");
        }
        let name = std::ffi::OsStr::from_bytes(b"\xff.raw");
        write_fixture(&dir.join(name), 1024, &[]).unwrap();
        let (clean, out) = verify(&ssot("*.raw"), &dir).unwrap();
        assert!(
            !clean && out.contains("1 artifact(s) passed, 1 failed"),
            "{out}"
        );
    }
}
