// AI-hint: Resolves the newest version of every Xbox image input into build-manifest.json, all or nothing and never inside the SSOT trees, and checks downloaded files and source trees against it.
// AI-related: usr/libexec/mios/win/xbox/resolve_latest.py, tools/native/mios-install/src/xbox/resolve.rs, tools/native/mios-install/src/xbox/resolve_uup.rs, tools/native/mios-install/src/xbox/resolve_vendor.rs
use super::{
    base::load_merged,
    resolve::{load_config, Curl, Http, ResolveError, MANIFEST_NAME, SCHEMA, SSOT_OUTPUT_ROOTS},
    resolve_uup::resolve_uup,
    resolve_vendor::RESOLVERS,
    value::{repr, Value},
    wt::write_public,
};
use crate::dict;
use md5::Md5;
use mios_runtime::support::{self, Outcome};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

pub const TOOLS: &[mios_runtime::Tool] = &[("resolve_latest.py", main)];

fn refuse<T>(why: String) -> Outcome<T> {
    Err(ResolveError(why).into())
}

/// Every artefact or nothing: the first failure ends it.
pub fn resolve_all(cfg: &Value, http: &dyn Http) -> Result<Value, ResolveError> {
    let named = |name: &str, e| ResolveError(format!("[{name}] {e}"));
    let uup = resolve_uup(cfg, http).map_err(|e| named("windows_uup", e))?;
    let mut done = dict! {"windows_uup" => uup};
    for (name, resolver) in RESOLVERS {
        let artifact = resolver(cfg, http, &done).map_err(|e| named(name, e))?;
        if let Value::Dict(rows) = &mut done {
            rows.insert(*name, artifact);
        }
    }
    let inputs = [
        "uup_channel",
        "uup_ring",
        "uup_arch",
        "uup_edition",
        "uup_lang",
    ];
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    Ok(dict! {
        "schema" => SCHEMA,
        "generated_at" => now.to_string(),
        "profile" => &cfg["profile"],
        "inputs" => inputs.map(|key| (key, &cfg[key])).into_iter().collect::<Value>(),
        "policy" => "latest-at-build; no pins; resolver failure aborts; versions recorded only here",
        "artifacts" => done,
    })
}

/// `path` absolute with every ".." applied, following at most `links` symlinks. Missing parts are kept.
fn absolute(path: &Path, mut links: u32) -> io::Result<PathBuf> {
    let parts = |path: &Path| -> Vec<_> {
        let parts = path.components().rev();
        parts.map(|part| part.as_os_str().to_owned()).collect()
    };
    let mut todo = parts(&std::path::absolute(path)?);
    let mut out = PathBuf::from("/");
    while let Some(part) = todo.pop() {
        if part == ".." {
            out.pop();
            continue;
        }
        out.push(part);
        if links > 0 {
            if let Ok(target) = fs::read_link(&out) {
                links -= 1;
                out.pop();
                todo.extend(parts(&target));
            }
        }
    }
    Ok(out)
}

/// The kernel's own limit on symlinks in one path.
const LINKS: u32 = 40;

/// The manifest path to write: never another file name, and never below one of `reserved`, as spelled or once links
/// on either side are followed.
fn check_out(out: &str, reserved: &[&str]) -> Outcome<PathBuf> {
    let bad = |e: io::Error| ResolveError(format!("--out {out}: {e}"));
    let path = absolute(Path::new(out), 0).map_err(bad)?;
    if path.file_name().is_none_or(|name| name != MANIFEST_NAME) {
        return refuse(format!(
            "--out must name {MANIFEST_NAME} (the resolver writes nothing else)"
        ));
    }
    let parent = path.parent().unwrap_or(&path);
    let real = absolute(parent, LINKS).map_err(bad)?;
    for root in reserved {
        let protected = absolute(Path::new(root), LINKS).map_err(bad)?;
        if parent.starts_with(root) || real.starts_with(root) || real.starts_with(protected) {
            return refuse(format!(
                "--out {} is inside the SSOT tree ({root}); resolved versions belong in build output",
                path.display()
            ));
        }
    }
    Ok(path)
}

/// Replace the manifest at `path`; its directory is made when missing.
pub fn write_manifest(path: &Path, manifest: &Value) -> io::Result<()> {
    write_public(path, &(manifest.json().pretty(2, true, true) + "\n"))
}

fn at(path: &Path) -> impl Fn(io::Error) -> io::Error + '_ {
    move |e| io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}

/// The hex digest of `lead` and then the file's content.
fn digest<D: Digest + io::Write>(path: &Path, lead: &str) -> io::Result<String> {
    let mut hash = D::new_with_prefix(lead);
    let mut file = File::open(path).map_err(at(path))?;
    io::copy(&mut file, &mut hash).map_err(at(path))?;
    let bytes = hash.finalize();
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn size_of(path: &Path) -> io::Result<u64> {
    Ok(fs::metadata(path).map_err(at(path))?.len())
}

fn is_size(recorded: &Value, size: u64) -> bool {
    recorded.to_string().parse() == Ok(size)
}

/// git's object id of a file.
fn git_blob_sha1(path: &Path) -> io::Result<String> {
    digest::<Sha1>(path, &format!("blob {}\0", size_of(path)?))
}

/// Every file of the resolved git tree is under `root` with its recorded blob id, and nothing else is.
pub fn verify_tree(manifest: &Value, artifact: &str, root: &Path) -> Outcome<usize> {
    let art = &manifest["artifacts"][artifact];
    if art["integrity"]["kind"].text() != "git-tree" {
        return refuse(format!(
            "artifact {} is not git-tree anchored",
            repr(artifact)
        ));
    }
    let files = art["files"].rows().iter();
    let want: BTreeMap<_, _> = files
        .map(|file| (file["path"].text(), &file["git_sha1"]))
        .collect();
    let mut missing: BTreeSet<_> = want.keys().copied().collect();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        let entries = match fs::read_dir(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue, // its files count as missing
            entries => entries.map_err(at(&dir))?,
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                dirs.push(path);
                continue;
            }
            let rel = path.strip_prefix(root)?.to_string_lossy();
            let Some(sha1) = want.get(&*rel) else {
                return refuse(format!(
                    "{artifact}: unexpected file {rel} (not in the resolved commit)"
                ));
            };
            if git_blob_sha1(&path)? != sha1.text() {
                return refuse(format!(
                    "{artifact}: {rel} does not match the resolved commit's blob"
                ));
            }
            missing.remove(&*rel);
        }
    }
    if let Some(first) = missing.first() {
        return refuse(format!(
            "{artifact}: {} file(s) of the resolved commit missing (e.g. {first})",
            missing.len()
        ));
    }
    Ok(want.len())
}

/// $OSSLSIGNCODE, else osslsigncode on PATH.
pub fn signature_tool() -> Option<PathBuf> {
    if let Some(tool) = std::env::var_os("OSSLSIGNCODE").filter(|tool| !tool.is_empty()) {
        return Some(tool.into());
    }
    let path = std::env::var_os("PATH")?;
    let mut tools = std::env::split_paths(&path).map(|dir| dir.join("osslsigncode"));
    tools.find(|tool| {
        fs::metadata(tool).is_ok_and(|st| st.is_file() && st.permissions().mode() & 0o111 != 0)
    })
}

fn authenticode(tool: Option<&Path>, path: &Path, signer: &str) -> Outcome<()> {
    let Some(tool) = tool else {
        return refuse(
            "osslsigncode is required to verify the Authenticode signature (no unverified install)"
                .into(),
        );
    };
    let (tool, file) = (tool.to_string_lossy(), path.to_string_lossy());
    let argv = [&*tool, "verify", "-in", &*file];
    let done = support::run(&argv, None, Some(Duration::from_secs(300)))?;
    if done.timed_out {
        return Err(format!("{tool} verify {file}: no answer in 300 s").into());
    }
    let out = String::from_utf8_lossy(&[done.stdout, done.stderr].concat()).into_owned();
    if done.code != 0 || !out.contains("Signature verification: ok") {
        return refuse(format!(
            "{}: Authenticode signature does not verify",
            name(path)
        ));
    }
    let signer_is = |subject: &str| subject.to_lowercase().contains(&signer.to_lowercase());
    let mut subjects = out.lines().filter_map(|line| line.split_once("Subject:"));
    if !subjects.any(|(_, subject)| signer_is(subject)) {
        return refuse(format!(
            "{}: signed, but not by {}",
            name(path),
            repr(signer)
        ));
    }
    Ok(())
}

fn name(path: &Path) -> std::borrow::Cow<'_, str> {
    path.file_name().unwrap_or_default().to_string_lossy()
}

/// Check a downloaded file against its integrity entry; returns the kind of anchor. A file that does not match is a
/// ResolveError, one that cannot be read is not. `member` is the file's upstream name when `path` has another.
pub fn verify_file(
    manifest: &Value,
    artifact: &str,
    path: &Path,
    member: Option<&str>,
) -> Outcome<String> {
    let art = &manifest["artifacts"][artifact];
    if !art.truthy() {
        return refuse(format!("artifact {} not in manifest", repr(artifact)));
    }
    let (integrity, name) = (&art["integrity"], name(path));
    let (kind, listed) = (integrity["kind"].text(), &integrity["size"]);
    let size = |what: &str, optional: bool| {
        let got = size_of(path)?;
        // Where the size is the only anchor, a listed 0 is none.
        let anchored = optional || listed.truthy();
        if anchored && is_size(listed, got) || optional && *listed == Value::Null {
            return Ok(());
        }
        refuse(format!("{name}: size {got} != {what} {listed}"))
    };
    match kind {
        "sha256-per-file" => {
            let member = member.filter(|m| !m.is_empty()).unwrap_or(&name);
            let lists = ["files", "fod_files", "app_files"].map(|key| art[key].rows());
            let mut files = lists.into_iter().flatten().rev();
            let Some(file) = files.find(|file| file["name"].text() == member) else {
                return refuse(format!("{member} is not part of the resolved UUP file set"));
            };
            if !is_size(&file["size"], size_of(path)?)
                || digest::<Sha256>(path, "")? != file["sha256"].text()
            {
                return refuse(format!(
                    "{name}: sha256/size mismatch against the resolved UUP file list"
                ));
            }
            return Ok("sha256".into());
        }
        "sha256" | "sha1" | "md5" => {
            size("resolved", true)?;
            let got = match kind {
                "sha256" => digest::<Sha256>(path, "")?,
                "sha1" => digest::<Sha1>(path, "")?,
                _ => digest::<Md5>(path, "")?,
            };
            let want = &integrity["value"];
            if got != want.text() {
                return refuse(format!("{name}: {kind} {got} != published {want}"));
            }
        }
        "authenticode" => {
            size("published", true)?;
            let signer = integrity["signer"].text();
            authenticode(signature_tool().as_deref(), path, signer)?;
        }
        // No published digest: only the listed size can refuse the file.
        "sha256-observed" => size("the release's listed", false)?,
        _ => {
            return refuse(format!(
                "artifact {} has no usable integrity entry ({})",
                repr(artifact),
                integrity["kind"].repr()
            ))
        }
    }
    Ok(kind.into())
}

// ---- command line ----

const USAGE: &str = "usage: resolve_latest.py resolve --out OUT [--profile PROFILE] [--layers LAYERS [LAYERS ...]] [--replace]
       resolve_latest.py verify --manifest MANIFEST --artifact ARTIFACT --file FILE [--member MEMBER]";
const HELP: &str =
    "Resolve the latest upstream inputs of a MiOS-Xbox image build into build-manifest.json.

  --out OUT            the build-manifest.json to write
  --profile PROFILE    the [editions] profile (default: mios-xbox)
  --layers LAYERS ...  explicit SSOT layer files, lowest first
  --replace            replace an existing manifest (it is removed first)
  --member MEMBER      UUP file name when it differs from the local basename";

/// The values each option was given.
type Options<'a> = BTreeMap<&'a str, Vec<String>>;

fn parse<'a>(command: &str, args: &'a [String]) -> Result<Options<'a>, String> {
    let (known, required): (&[&str], &[&str]) = match command {
        "resolve" => (&["--out", "--profile", "--layers", "--replace"], &["--out"]),
        "verify" => (
            &["--manifest", "--artifact", "--file", "--member"],
            &["--manifest", "--artifact", "--file"],
        ),
        _ => {
            return Err(format!(
                "a command is required: resolve or verify, not {}",
                repr(command)
            ))
        }
    };
    let mut given = Options::new();
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let flag = name == "--replace";
        if !known.contains(&name) || flag && inline.is_some() {
            return Err(format!("unrecognized arguments: {arg}"));
        }
        let many = name == "--layers" && inline.is_none();
        let mut values = Vec::from_iter(inline);
        while !flag && (many || values.is_empty()) {
            // An option is not a value.
            match args.next_if(|next| *next == "-" || !next.starts_with('-')) {
                Some(value) => values.push(value.clone()),
                None if values.is_empty() => {
                    return Err(format!("argument {name}: expected an argument"))
                }
                None => break,
            }
        }
        given.insert(name, values);
    }
    let missing = required.iter().filter(|name| !given.contains_key(**name));
    let missing: Vec<_> = missing.copied().collect();
    if !missing.is_empty() {
        let missing = missing.join(", ");
        return Err(format!("the following arguments are required: {missing}"));
    }
    if let Some(artifact) = given.get("--artifact").and_then(|v| v.first()) {
        let mut names: Vec<_> = RESOLVERS.iter().map(|row| row.0).collect();
        names.push("windows_uup");
        names.sort();
        if !names.contains(&artifact.as_str()) {
            return Err(format!(
                "argument --artifact: {} is not one of {}",
                repr(artifact),
                names.join(", ")
            ));
        }
    }
    Ok(given)
}

/// Resolves the merged settings and writes `out`, which appears only when every artefact is resolved.
fn build(data: &Value, profile: &str, out: &Path, http: &dyn Http) -> Outcome<Value> {
    let manifest = resolve_all(&load_config(data, profile)?, http)?;
    write_manifest(out, &manifest).map_err(at(out))?;
    Ok(manifest)
}

/// Runs one command against `http`; a manifest is never written below one of `reserved`.
fn act(command: &str, given: &Options, http: &dyn Http, reserved: &[&str]) -> Outcome<()> {
    let one = |name: &str| given.get(name)?.first().map(String::as_str);
    let need = |name: &str| one(name).unwrap_or_default();
    if command == "verify" {
        let (artifact, file) = (need("--artifact"), Path::new(need("--file")));
        let from = Path::new(need("--manifest"));
        let text = fs::read_to_string(from).map_err(at(from))?;
        let manifest = Value::parse_json(&text).map_err(|e| format!("{}: {e}", from.display()))?;
        let kind = verify_file(&manifest, artifact, file, one("--member"))?;
        println!("[resolve_latest] OK {artifact} {} ({kind})", name(file));
        return Ok(());
    }
    let out = check_out(need("--out"), reserved)?;
    if out.exists() {
        if !given.contains_key("--replace") {
            return refuse(format!(
                "{} exists; use a fresh build directory or --replace",
                out.display()
            ));
        }
        // Gone before anything can fail or be interrupted: an earlier run's manifest is never a fallback.
        fs::remove_file(&out).map_err(at(&out))?;
    }
    let layers = given.get("--layers");
    let layers: Option<Vec<PathBuf>> = layers.map(|rows| rows.iter().map(PathBuf::from).collect());
    let data = load_merged(layers.as_deref())?;
    let manifest = build(&data, one("--profile").unwrap_or("mios-xbox"), &out, http)?;
    for (name, artifact) in manifest["artifacts"]
        .as_dict()
        .into_iter()
        .flat_map(|a| a.items())
    {
        let kind = &artifact["integrity"]["kind"];
        println!("[resolve_latest] {name}: {} ({kind})", artifact["version"]);
    }
    println!("[resolve_latest] wrote {}", out.display());
    Ok(())
}

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{USAGE}\n\n{HELP}");
        return 0;
    }
    let (command, rest) = match args.split_first() {
        Some((command, rest)) => (command.as_str(), rest),
        None => ("", args),
    };
    let given = match parse(command, rest) {
        Ok(given) => given,
        Err(why) => {
            eprintln!("{USAGE}\nresolve_latest.py: error: {why}");
            return 2;
        }
    };
    match act(command, &given, &Curl, SSOT_OUTPUT_ROOTS) {
        Ok(()) => 0,
        Err(e) if e.is::<ResolveError>() => {
            eprintln!("[resolve_latest] ABORT: {e}");
            2
        }
        Err(e) => {
            eprintln!("[resolve_latest] ERROR: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{super::resolve::*, *};
    use crate::xbox::testing::{merged, put, repo, rpm_header, set, LAYERS};
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::{cell::RefCell, os::unix::fs::symlink};

    fn why<T>(got: Outcome<T>) -> String {
        let error = got.err().unwrap();
        error.downcast_ref::<ResolveError>().unwrap().0.clone()
    }
    fn ask(http: &dyn Http, reserved: &[&str], args: &[&str]) -> Outcome<()> {
        let args: Vec<_> = args.iter().map(|arg| arg.to_string()).collect();
        act(
            &args[0],
            &parse(&args[0], &args[1..]).unwrap(),
            http,
            reserved,
        )
    }
    fn run(args: &[&str]) -> i32 {
        main(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn a_manifest_is_never_written_into_a_reserved_tree() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let path = |rel: &str| root.join(rel).display().to_string();
        fs::create_dir_all(root.join("ssot/deep")).unwrap();
        symlink("ssot/new", root.join("dangling")).unwrap();
        symlink(root.join("ssot"), root.join("linked")).unwrap();
        // One reserved tree is itself a link; its physical tree counts as well.
        let (ssot, linked) = (path("ssot"), path("linked"));
        for (reserved, out) in [
            (&ssot, "ssot"),
            (&ssot, "a/../ssot/deep"),
            (&ssot, "dangling/x"),
            (&ssot, "linked/deep"),
            (&linked, "linked"),
            (&linked, "ssot/deep"),
        ] {
            let got = why(check_out(
                &path(&format!("{out}/{MANIFEST_NAME}")),
                &[reserved],
            ));
            assert!(
                got.contains(&format!("is inside the SSOT tree ({reserved})")),
                "{out}"
            );
        }
        for out in ["ssot-build", "b"] {
            let out = path(&format!("{out}/{MANIFEST_NAME}"));
            assert_eq!(check_out(&out, &[&ssot]).unwrap(), Path::new(&out));
        }
        assert_eq!(
            SSOT_OUTPUT_ROOTS,
            ["/usr/share/mios", "/usr/lib/mios", "/etc/mios"]
        );
        // Another name or case is another directory.
        for dir in [
            "/usr/share/mios-build",
            "/usr/lib/mios2",
            "/USR/share/mios",
            "/etc/mios-backup",
        ] {
            let out = format!("{dir}/{MANIFEST_NAME}");
            assert_eq!(check_out(&out, SSOT_OUTPUT_ROOTS).unwrap(), Path::new(&out));
        }
        // Refused before anything is asked, removed or written.
        let kept = put(&root, &format!("ssot/deep/{MANIFEST_NAME}"), "kept");
        let (http, alias) = (
            Upstream::default(),
            path(&format!("linked/deep/{MANIFEST_NAME}")),
        );
        for args in [
            &["resolve", "--replace", "--out", &alias][..],
            &["resolve", "--out", &alias],
        ] {
            assert!(why(ask(&http, &[&ssot], args)).contains("inside the SSOT tree"));
        }
        assert_eq!(
            (fs::read_to_string(kept).unwrap(), http.calls.take()),
            ("kept".into(), vec![])
        );
        assert!(why(check_out("", SSOT_OUTPUT_ROOTS)).starts_with("--out "));
        for out in ["/", &path("mios.toml")] {
            assert!(why(check_out(out, SSOT_OUTPUT_ROOTS)).starts_with("--out must name"));
        }
        // A path that is let through ends at the unreadable settings instead, with 1.
        let layer = put(&root, "bad.toml", "not toml");
        let layer = layer.to_str().unwrap();
        for tree in SSOT_OUTPUT_ROOTS {
            for dir in ["", "/x"] {
                let out = format!("{tree}{dir}/{MANIFEST_NAME}");
                assert_eq!(run(&["resolve", "--layers", layer, "--out", &out]), 2);
            }
        }
    }

    #[test]
    fn files_are_checked_against_their_anchor() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.msi");
        fs::write(&file, "abc").unwrap();
        let sha256 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let row = dict! {"name" => "up.cab", "size" => 3, "sha256" => sha256};
        let check = |integrity: Value, member: Option<&str>| {
            let mut app = row.clone();
            app.as_dict_mut().unwrap().insert("name", "IPA_g_A.msix");
            let art = dict! {"integrity" => integrity, "fod_files" => vec![row.clone()], "app_files" => vec![app]};
            let manifest = dict! {"artifacts" => dict! {"x" => art}};
            verify_file(&manifest, "x", &file, member)
        };
        let anchor = |kind: &str, value: &str, size: Option<i32>| dict! {"kind" => kind, "value" => value, "size" => size};
        for (kind, value) in [
            ("md5", "900150983cd24fb0d6963f7d28e17f72"),
            ("sha1", "a9993e364706816aba3e25717850c26c9cd0d89d"),
            ("sha256", sha256),
            ("sha256-observed", ""),
        ] {
            assert_eq!(check(anchor(kind, value, Some(3)), None).unwrap(), kind);
        }
        let per_file = || dict! {"kind" => "sha256-per-file"};
        for member in ["up.cab", "IPA_g_A.msix"] {
            assert_eq!(check(per_file(), Some(member)).unwrap(), "sha256");
        }
        for (got, want) in [
            (
                check(per_file(), None),
                "a.msi is not part of the resolved UUP file set",
            ),
            (
                check(anchor("md5", "00", None), None),
                "a.msi: md5 900150983cd24fb0d6963f7d28e17f72 != published 00",
            ),
            (
                check(anchor("sha256", sha256, Some(4)), None),
                "a.msi: size 3 != resolved 4",
            ),
            (
                check(anchor("authenticode", "", Some(4)), None),
                "a.msi: size 3 != published 4",
            ),
            (
                check(anchor("sha256-observed", "", None), None),
                "a.msi: size 3 != the release's listed None",
            ),
            (
                check(Value::Null, None),
                "artifact 'x' has no usable integrity entry (None)",
            ),
            (
                verify_file(&Value::dict(), "x", &file, None),
                "artifact 'x' not in manifest",
            ),
        ] {
            assert_eq!(why(got), want);
        }
        fs::write(&file, "abd").unwrap();
        for member in ["up.cab", "IPA_g_A.msix"] {
            assert_eq!(
                why(check(per_file(), Some(member))),
                "a.msi: sha256/size mismatch against the resolved UUP file list"
            );
        }
        fs::write(&file, "").unwrap();
        assert_eq!(
            why(check(anchor("sha256-observed", "", Some(0)), None)),
            "a.msi: size 0 != the release's listed 0"
        );
        fs::remove_file(&file).unwrap();
        assert!(!check(anchor("md5", "", None), None)
            .unwrap_err()
            .is::<ResolveError>());
    }

    #[test]
    fn a_signature_must_verify_and_name_the_signer() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("tool");
        let check = |script: &str| {
            // A child writes it: a fork in another test must not hold it open for writing while it runs.
            let make = "printf '#!/bin/sh\\n%s\\n' \"$2\" >\"$1\" && chmod 755 \"$1\"";
            let argv = ["sh", "-c", make, "sh", tool.to_str().unwrap(), script];
            assert_eq!(support::run(&argv, None, None).unwrap().code, 0);
            authenticode(Some(&tool), Path::new("/d/w.exe"), "Acme Corp")
        };
        let ok = "echo 'Signature verification: ok'; echo '  Subject: CN=ACME Corp, C=US' >&2";
        check(&format!(
            "[ \"$*\" = 'verify -in /d/w.exe' ] || exit 1; {ok}"
        ))
        .unwrap();
        let bad = "w.exe: Authenticode signature does not verify";
        assert_eq!(why(check(&format!("{ok}; exit 1"))), bad);
        assert_eq!(why(check("echo 'Signature verification: failed'")), bad);
        assert_eq!(
            why(check(
                "echo 'Signature verification: ok'; echo 'Subject: CN=Evil'"
            )),
            "w.exe: signed, but not by 'Acme Corp'"
        );
        assert!(why(authenticode(None, &tool, "x")).starts_with("osslsigncode is required"));
    }

    #[test]
    fn a_source_tree_holds_exactly_the_resolved_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("bin")).unwrap();
        fs::write(root.join("bin/a"), "hello\n").unwrap();
        let row = |path: &str| dict! {"path" => path, "git_sha1" => "ce013625030ba8dba906f756967f9e9ca394464a"};
        let check = |files: Vec<Value>| {
            let art = dict! {"integrity" => dict! {"kind" => "git-tree"}, "files" => files};
            verify_tree(&dict! {"artifacts" => dict! {"c" => art}}, "c", root)
        };
        assert_eq!(check(vec![row("bin/a")]).unwrap(), 1);
        assert_eq!(
            why(check(vec![row("z"), row("bin/a"), row("b")])),
            "c: 2 file(s) of the resolved commit missing (e.g. b)"
        );
        assert_eq!(
            why(check(vec![])),
            "c: unexpected file bin/a (not in the resolved commit)"
        );
        fs::write(root.join("bin/a"), "hullo\n").unwrap();
        assert_eq!(
            why(check(vec![row("bin/a")])),
            "c: bin/a does not match the resolved commit's blob"
        );
        fs::remove_dir_all(root).unwrap();
        assert_eq!(
            why(check(vec![row("bin/a")])),
            "c: 1 file(s) of the resolved commit missing (e.g. bin/a)"
        );
        let none = verify_tree(&Value::dict(), "c", root);
        assert_eq!(why(none), "artifact 'c' is not git-tree anchored");
    }

    const UUID: &str = "2fab9ee5-66d1-4532-8592-f48a223edf69";
    const SCAN: &str = "GET https://api.uupdump.net/fetchupd.php?arch=amd64&ring=Dev";
    const VIRTIO: &str = "https://fedorapeople.org/groups/virt/virtio-win/direct-downloads";
    const LG: &str = "https://looking-glass.io";
    const WEBVIEW: &str = "https://go.microsoft.com/fwlink/?linkid=2124701";
    const WINFSP: &str = "GET https://api.github.com/repos/winfsp/winfsp/releases/latest";
    const CONVERTER: &str = "https://api.github.com/repos/abbodi1406/BatUtil";
    const COMMIT: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
    const AGENT: &str = "usr/share/virtio-win/guest-agent/qemu-ga-x86_64.msi";

    fn hash<D: Digest>(text: &str) -> String {
        let bytes = D::digest(text);
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }
    fn answer(status: u16, body: impl Into<Vec<u8>>) -> Option<Response> {
        Some(Response::new(status, &[], body))
    }
    fn json(body: Value) -> Option<Response> {
        answer(200, body.json().compact(false, true))
    }
    fn moved(to: &str) -> Option<Response> {
        Some(Response::new(302, &[("Location", to)], ""))
    }

    /// The answers of each call in turn, the last one repeated; None is no answer at all. Any other call panics.
    #[derive(Default)]
    struct Upstream {
        answers: BTreeMap<String, Vec<Option<Response>>>,
        calls: RefCell<Vec<String>>,
    }
    impl Upstream {
        fn seen(&self, call: &str) -> usize {
            self.calls.borrow().iter().filter(|c| *c == call).count()
        }
    }
    impl Http for Upstream {
        fn request(&self, url: &str, call: &Call) -> Result<Response, Failure> {
            let call = format!("{} {url}", if call.head { "HEAD" } else { "GET" });
            let answers = self.answers.get(&call);
            let answers = answers.unwrap_or_else(|| panic!("no answer for {call}"));
            let answer = &answers[self.seen(&call).min(answers.len() - 1)];
            self.calls.borrow_mut().push(call);
            answer
                .clone()
                .ok_or(Failure::Transport("unreachable".into()))
        }
        fn sleep(&self, _: f64) {}
    }

    /// One file of the update, whose content is `text`; Microsoft's digest is that of `published`.
    fn update_file(text: &str, published: &str) -> Value {
        let theirs = STANDARD.encode(Sha1::digest(published));
        dict! {
            "sha1" => hash::<Sha1>(text), "sha256" => hash::<Sha256>(text), "size" => text.len().to_string(),
            "url" => "http://cdn.test/x?P1=1&P4=SIGNED", "debug" => format!("<FileDigest>{theirs}</FileDigest>"),
        }
    }
    fn edition(published: &str) -> Option<Response> {
        let cab = format!("{UUID}.AggregatedMetadata.cab");
        let files = dict! {"MetadataESD_professional_en-us.esd" => update_file("esd", published), cab => update_file("cab", "cab")};
        json(dict! {"response" => dict! {"files" => files}})
    }
    /// A newest release; each asset's content is its name.
    fn release(repo: &str, tag: &str, names: &[&str], digests: bool) -> Option<Response> {
        let asset = |name: &&str| {
            dict! {
                "name" => *name, "size" => 1, "digest" => digests.then(|| format!("sha256:{}", hash::<Sha256>(name))),
                "browser_download_url" => format!("https://github.com/{repo}/releases/download/{tag}/{name}"),
            }
        };
        json(dict! {"tag_name" => tag, "assets" => names.iter().map(asset).collect::<Vec<_>>()})
    }
    fn blob(path: &str, sha1: String) -> Value {
        dict! {"path" => path, "type" => "blob", "sha" => sha1, "size" => 1}
    }
    fn git_sha1(text: &str) -> String {
        hash::<Sha1>(&format!("blob {}\0{text}", text.len()))
    }

    /// Every upstream of the checkout's settings `data`, consistent, at versions no setting or source file names.
    fn upstream(data: &Value) -> Upstream {
        let update = |id: &str, title: &str| dict! {"updateId" => id, "updateTitle" => title, "foundBuild" => "29683.1000", "arch" => "amd64"};
        let updates = vec![
            update(UUID, "Windows 11 Insider Preview"),
            update(&"0".repeat(36), "Windows Server Insider"),
        ];
        let apps = data["windows"]["xbox"]["source"]["apps"].rows();
        let names = apps.iter().map(|app| {
            let group = app.text().split('_').next().unwrap();
            format!("IPA_{group}_{app}.msixbundle")
        });
        let more = [
            "cabs_OpenSSH-Client-Package-amd64.cab",
            "cabs_OpenSSH-Server-Package-amd64.cab",
            "FoDMetadata_Client.cab",
            "IPA_frameworks_Microsoft.VCLibs.x64.14.00.appx",
        ];
        let names = names.chain(more.map(String::from));
        let full: Value = names
            .map(|name| (name.clone(), update_file(&name, &name)))
            .collect();
        let listed = |rows: Value| json(dict! {"response" => rows});

        let root = "usr/share/virtio-win";
        let members = [
            format!("{root}/virtio-win-0.1.302.iso"),
            format!("{root}/installer/virtio-win-guest-tools.exe"),
            format!("{root}/installer/virtio-win-gt-x64.msi"),
            AGENT.into(),
            format!("{root}/drivers/by-driver/viostor/w11/amd64/viostor.inf"),
        ];
        let digests = members.each_ref().map(|path| hash::<Sha256>(path));
        let members: Vec<_> = members
            .iter()
            .zip(&digests)
            .map(|(path, sha)| (&**path, &**sha, 7))
            .collect();
        let virtio = format!("{VIRTIO}/archive-virtio/virtio-win-0.1.302-1");
        let agent =
            format!("{VIRTIO}/archive-qemu-ga/qemu-ga-win-110.2.3-2.el10/qemu-ga-x86_64.msi");
        let runtime = "https://msedge.sf.dl.delivery.mp.microsoft.com/MicrosoftEdgeWebView2RuntimeInstallerX64.exe";
        let sized = |size: &str| Some(Response::new(200, &[("Content-Length", size)], ""));
        let build = |platform: &str, version: &str| dict! {"Platform" => platform, "Architecture" => "x64", "ProductVersion" => version};
        let products = vec![
            dict! {"Product" => "Beta", "Releases" => vec![build("Windows", "156.0.1.1")]},
            dict! {"Product" => "Stable", "Releases" => vec![build("Windows", "154.0.4200.10"), build("Windows", "155.0.4283.62"), build("MacOS", "155.0.4283.99")]},
        ];
        let tree = vec![
            blob(
                "uup-converter-wimlib/convert-UUP.cmd",
                git_sha1("@echo off"),
            ),
            blob("uup-converter-wimlib/bin/cdimage.exe", git_sha1("MZ")),
            blob("other-tool/readme.md", git_sha1("x")),
        ];
        let page = [
            "B7/host",
            "B7-826-236efcb1/host",
            "B7-829-cdba29f2/host",
            "B7-829-cdba29f2/idd",
        ];
        let page = page
            .map(|build| format!("<a href=\"/artifact/{build}\">"))
            .concat();
        let file = |kind: &str| {
            moved(&format!(
                "/artifact/file/{kind}/{}/1/x.bin",
                hash::<Sha256>(kind)
            ))
        };
        let answers = [
            (SCAN.into(), listed(dict! {"updateArray" => updates})),
            (
                format!("GET https://api.uupdump.net/listlangs.php?id={UUID}"),
                listed(dict! {"langList" => vec!["de-de", "en-us"]}),
            ),
            (
                format!("GET https://api.uupdump.net/listeditions.php?id={UUID}&lang=en-us"),
                listed(dict! {"editionList" => vec!["CORE", "PROFESSIONAL"]}),
            ),
            (edition_call(), edition("esd")),
            (
                format!("GET https://api.uupdump.net/get.php?id={UUID}&noLinks=1"),
                listed(dict! {"files" => full}),
            ),
            (
                format!("HEAD {VIRTIO}/latest-virtio/virtio-win.iso"),
                moved(&format!(
                    "{}/virtio-win.iso",
                    virtio.replace("https:", "http:")
                )),
            ),
            (
                format!("GET {virtio}/CHECKSUM"),
                answer(
                    200,
                    "66f65c16ab3e8dfe12c2855a0d1ac303  virtio-win-0.1.302-1.noarch.rpm\n",
                ),
            ),
            (
                format!("GET {virtio}/virtio-win-0.1.302-1.noarch.rpm"),
                answer(206, rpm_header("virtio-win", "0.1.302", "1", &members)),
            ),
            (
                format!("HEAD {VIRTIO}/latest-qemu-ga/qemu-ga-x86_64.msi"),
                moved(&agent.replace("https:", "http:")),
            ),
            (format!("HEAD {agent}"), sized("7")),
            (format!("GET {LG}/downloads"), answer(200, page)),
            (
                format!("HEAD {LG}/artifact/B7-829-cdba29f2/host"),
                file("host"),
            ),
            (
                format!("HEAD {LG}/artifact/B7-829-cdba29f2/idd"),
                file("idd"),
            ),
            (
                format!("GET {CONVERTER}"),
                json(dict! {"default_branch" => "master"}),
            ),
            (
                format!("GET {CONVERTER}/commits/master"),
                json(dict! {"sha" => COMMIT}),
            ),
            (tree_call(), json(dict! {"tree" => tree})),
            (format!("HEAD {WEBVIEW}"), moved(runtime)),
            (format!("HEAD {runtime}"), sized("214156024")),
            (
                "GET https://edgeupdates.microsoft.com/api/products?view=enterprise".into(),
                json(products.into()),
            ),
            (
                WINFSP.into(),
                release(
                    "winfsp/winfsp",
                    "v2.1",
                    &["winfsp-2.1.25156.msi", "winfsp-tests-2.1.25156.zip"],
                    true,
                ),
            ),
        ];
        let releases = [
            (
                "PowerShell/PowerShell",
                "v7.99.0",
                &[
                    "PowerShell-7.99.0-win-x64.msi",
                    "PowerShell-7.99.0-win-arm64.msi",
                ][..],
            ),
            (
                "JanDeDobbeleer/oh-my-posh",
                "v99.0.0",
                &[
                    "posh-windows-amd64.exe",
                    "posh-windows-arm64.exe",
                    "checksums.txt",
                ],
            ),
            (
                "fastfetch-cli/fastfetch",
                "2.99.0",
                &["fastfetch-windows-amd64.zip", "fastfetch-windows-amd64.7z"],
            ),
            (
                "ful1e5/Bibata_Cursor",
                "v9.9.9",
                &[
                    "Bibata-Modern-Classic-Windows.zip",
                    "Bibata-Modern-Ice-Windows.zip",
                    "Bibata-Modern-Classic.tar.xz",
                ],
            ),
        ];
        let releases = releases.map(|(repo, tag, names)| {
            let call = format!("GET https://api.github.com/repos/{repo}/releases/latest");
            (call, release(repo, tag, names, true))
        });
        let answers = answers.into_iter().chain(releases);
        Upstream {
            answers: answers.map(|(call, reply)| (call, vec![reply])).collect(),
            ..Default::default()
        }
    }
    fn edition_call() -> String {
        format!("GET https://api.uupdump.net/get.php?id={UUID}&lang=en-us&edition=professional")
    }
    fn tree_call() -> String {
        format!("GET {CONVERTER}/git/trees/{COMMIT}?recursive=1")
    }
    /// A settings layer that names a record of the display client at `commit`.
    fn client(dir: &Path, commit: &str) -> String {
        let record = put(
            dir,
            "client.json",
            format!(r#"{{"commit": "{commit}", "version": "B7-829-g{commit}"}}"#),
        );
        format!(
            "[windows.xbox.resolve]\nlg_client_build_record = '{}'\n",
            record.display()
        )
    }

    #[test]
    fn the_checkouts_settings_resolve_to_one_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let top = client(dir.path(), "cdba29f2f6bcae3ded26369fc231a067cbca3752");
        let data = merged(&top);
        let cfg = load_config(&data, "mios-xbox").unwrap();
        let inputs = ["uup_ring", "uup_arch", "uup_edition", "uup_lang"].map(|key| cfg[key].text());
        assert_eq!(inputs, ["Dev", "amd64", "professional", "en-us"]);
        let record = dir.path().join("client.json");
        assert_eq!(
            cfg["lg_client_build_record"].text(),
            record.to_str().unwrap()
        );

        let mut layers = LAYERS.map(|layer| repo().join(layer)).to_vec();
        layers.push(put(dir.path(), "user.toml", &top));
        let before: Vec<_> = layers
            .iter()
            .map(|layer| fs::read(layer).unwrap())
            .collect();
        let out = dir.path().join("build").join(MANIFEST_NAME);
        let mut args = vec!["resolve", "--out", out.to_str().unwrap(), "--layers"];
        args.extend(layers.iter().map(|layer| layer.to_str().unwrap()));
        let http = upstream(&data);
        ask(&http, SSOT_OUTPUT_ROOTS, &args).unwrap();
        assert!(why(ask(&http, SSOT_OUTPUT_ROOTS, &args)).contains("exists"));

        // Nothing else is written, and no signed URL is recorded.
        let after: Vec<_> = layers
            .iter()
            .map(|layer| fs::read(layer).unwrap())
            .collect();
        assert!(before == after);
        assert_eq!(fs::read_dir(out.parent().unwrap()).unwrap().count(), 1);
        assert_eq!(
            fs::metadata(&out).unwrap().permissions().mode() & 0o777,
            0o644
        );
        let text = fs::read_to_string(&out).unwrap();
        assert!(!text.contains("P4="));
        let manifest = Value::parse_json(&text).unwrap();
        assert_eq!(manifest["schema"].text(), SCHEMA);
        let got = &manifest["artifacts"];
        let mut names: Vec<_> = got.as_dict().unwrap().keys().collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "cursor_windows",
                "fastfetch",
                "looking_glass_host",
                "looking_glass_idd",
                "oh_my_posh",
                "pwsh",
                "qemu_ga",
                "uup_converter",
                "virtio_win",
                "webview2",
                "windows_uup",
                "winfsp",
            ]
        );
        let sha256 = hash::<Sha256>;
        for (path, want) in [
            ("windows_uup.version", "29683.1000"),
            ("windows_uup.uuid", UUID),
            ("virtio_win.version", "0.1.302-1"),
            (
                "virtio_win.integrity.value",
                "66f65c16ab3e8dfe12c2855a0d1ac303",
            ),
            ("qemu_ga.version", "110.2.3-2.el10"),
            // The unsigned agent is anchored by the driver package's header.
            ("qemu_ga.integrity.kind", "sha256"),
            ("qemu_ga.integrity.value", &sha256(AGENT)),
            ("qemu_ga.integrity.size", "7"),
            ("looking_glass_host.version", "B7-829-cdba29f2"),
            ("looking_glass_host.integrity.value", &sha256("host")),
            ("looking_glass_idd.version", "B7-829-cdba29f2"),
            ("looking_glass_idd.integrity.value", &sha256("idd")),
            ("winfsp.version", "2.1.25156"),
            ("winfsp.integrity.value", &sha256("winfsp-2.1.25156.msi")),
            ("webview2.version", "155.0.4283.62"),
            ("webview2.integrity.signer", "Microsoft Corporation"),
            ("webview2.integrity.size", "214156024"),
            ("uup_converter.commit", COMMIT),
            ("uup_converter.integrity.kind", "git-tree"),
            ("pwsh.asset", "PowerShell-7.99.0-win-x64.msi"),
            ("oh_my_posh.asset", "posh-windows-amd64.exe"),
            ("fastfetch.asset", "fastfetch-windows-amd64.zip"),
            ("cursor_windows.asset", "Bibata-Modern-Classic-Windows.zip"),
            ("cursor_windows.tag", "v9.9.9"),
        ] {
            assert_eq!(got.at(path).unwrap().to_string(), want, "{path}");
            if let Some(tool) = path.strip_suffix(".asset") {
                assert_eq!(
                    got[tool]["integrity"]["value"].text(),
                    sha256(want),
                    "{tool}"
                );
            }
        }
        let agent = got["qemu_ga"].repr().to_lowercase();
        assert!(
            !agent.contains("authenticode") && got["qemu_ga"]["integrity"].get("signer").is_none()
        );
        let files = got["uup_converter"]["files"].rows().iter();
        let files: Vec<_> = files
            .map(|file| (file["path"].text(), file["git_sha1"].text()))
            .collect();
        assert_eq!(
            files,
            [
                ("convert-UUP.cmd", &*git_sha1("@echo off")),
                ("bin/cdimage.exe", &git_sha1("MZ"))
            ]
        );
        // Only the package members the build uses are pinned.
        let (members, pins) = (
            &got["virtio_win"]["members"],
            &got["virtio_win"]["member_digests"],
        );
        let roles: Vec<_> = members.as_dict().unwrap().keys().collect();
        assert_eq!(roles, ["gt_msi", "guest_tools", "iso", "qemu_ga"]);
        assert_eq!(pins.as_dict().unwrap().keys().count(), 4);
        for role in roles {
            let member = members[role].text();
            assert_eq!(
                (pins[member]["sha256"].text(), &pins[member]["size"]),
                (&*sha256(member), &Value::Int(7))
            );
        }

        for (artifact, name, good, bad) in [
            (
                "winfsp",
                "winfsp-2.1.25156.msi",
                "winfsp-2.1.25156.msi",
                "winfsp-2.1.25156.msix",
            ),
            (
                "windows_uup",
                "MetadataESD_professional_en-us.esd",
                "esd",
                "YYY",
            ),
        ] {
            let verify = |text: &str| {
                let file = put(dir.path(), name, text);
                let (manifest, file) = (out.to_str().unwrap(), file.to_str().unwrap());
                ask(
                    &http,
                    &[],
                    &[
                        "verify",
                        "--manifest",
                        manifest,
                        "--artifact",
                        artifact,
                        "--file",
                        file,
                    ],
                )
            };
            verify(good).unwrap();
            assert!(why(verify(bad)).contains("sha256"), "{artifact}");
        }
    }

    #[test]
    fn one_bad_answer_leaves_no_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let mut data = merged(&client(
            dir.path(),
            "cdba29f2f6bcae3ded26369fc231a067cbca3752",
        ));
        let out = dir.path().join(MANIFEST_NAME);
        let resolve = |data: &Value, call: &str, mut replies: Vec<Option<Response>>| {
            let mut http = upstream(data);
            if let Some(good) = http.answers.get_mut(call) {
                // Passing faults end in the good answer.
                if replies.len() > 1 {
                    *replies.last_mut().unwrap() = good[0].clone();
                }
                *good = replies;
            }
            (build(data, "mios-xbox", &out, &http), http)
        };
        let tree = |rows: Vec<Value>, cut: bool| json(dict! {"tree" => rows, "truncated" => cut});
        let entry = "uup-converter-wimlib/convert-UUP.cmd";
        let page = "/artifact/B7-829-cdba29f2/host /artifact/B7-826-236efcb1/idd";
        let installer = &["winfsp-2.1.25156.msi"][..];
        let mut stale = release("winfsp/winfsp", "v2.1", installer, true);
        stale.as_mut().unwrap().status = 404;
        for (call, reply, want) in [
            (
                SCAN,
                answer(503, ""),
                "[windows_uup] GET https://api.uupdump.net/fetchupd.php",
            ),
            (WINFSP, None, "[winfsp] "),
            (
                WINFSP,
                release("winfsp/winfsp", "v2.1", installer, false),
                "published no sha256",
            ),
            (WINFSP, stale, "HTTP 404"),
            (&edition_call(), edition("other"), "(tampered)"),
            (
                &format!("HEAD {LG}/artifact/B7-829-cdba29f2/host"),
                moved("/artifact/file/host/zz12/x/download.bin"),
                "[looking_glass_host] ",
            ),
            (
                &format!("GET {LG}/downloads"),
                answer(200, page),
                "no Looking Glass idd build for client commit",
            ),
            (
                &format!("GET {VIRTIO}/archive-virtio/virtio-win-0.1.302-1/CHECKSUM"),
                answer(200, "xyz  virtio-win-0.1.302-1.noarch.rpm\n"),
                "[virtio_win] ",
            ),
            (
                &tree_call(),
                tree(vec![blob(entry, git_sha1("x"))], true),
                "[uup_converter] ",
            ),
            (
                &tree_call(),
                tree(
                    vec![blob(
                        "uup-converter-wimlib/ConvertConfig.ini",
                        git_sha1("x"),
                    )],
                    false,
                ),
                "[uup_converter] ",
            ),
            (
                &tree_call(),
                tree(vec![blob(entry, "zz".into())], false),
                "[uup_converter] ",
            ),
            (
                &format!("HEAD {WEBVIEW}"),
                moved("https://evil.example.com/MicrosoftEdgeWebView2RuntimeInstallerX64.exe"),
                "off Microsoft",
            ),
        ] {
            let (got, http) = resolve(&data, call, vec![reply]);
            let got = why(got);
            assert!(got.contains(want), "{got}");
            assert!(http.seen(call) > 0 && !out.exists(), "{call}");
        }
        let failed = || answer(400, r#"{"response":{"error":"WU_REQUEST_FAILED"}}"#);
        for passing in [vec![answer(429, ""), None], vec![failed(), failed(), None]] {
            let count = passing.len();
            let (got, http) = resolve(&data, SCAN, passing);
            got.unwrap();
            assert_eq!(http.seen(SCAN), count);
            fs::remove_file(&out).unwrap();
        }
        client(dir.path(), "0123456789abcdef0123456789abcdef01234567");
        let got = why(resolve(&data, "", vec![]).0);
        assert!(
            got.contains("no Looking Glass host build for client commit"),
            "{got}"
        );
        // Settings that pin a version are refused before the first call.
        set(&mut data, "windows.xbox.source.build", "29683.1000");
        let (got, http) = resolve(&data, "", vec![]);
        assert!(why(got).contains("windows.xbox.source.build='29683.1000'"));
        assert!(http.calls.take().is_empty() && !out.exists());
    }

    struct Down;
    impl Http for Down {
        fn request(&self, _: &str, _: &Call) -> Result<Response, Failure> {
            Ok(Response::new(404, &[], ""))
        }
    }

    #[test]
    fn a_failed_resolve_names_its_artefact_and_leaves_no_older_manifest() {
        let cfg =
            dict! {"uupdump_api" => "https://u.test", "uup_arch" => "amd64", "uup_ring" => "Dev"};
        let error = resolve_all(&cfg, &Down).unwrap_err().0;
        assert!(
            error.starts_with("[windows_uup] GET https://u.test/fetchupd.php"),
            "{error}"
        );

        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join(MANIFEST_NAME);
        let layer = dir.path().join("mios.toml");
        fs::write(&out, "old").unwrap();
        fs::write(&layer, "[windows.xbox.source]\nprovider = 'uupdump'\n").unwrap();
        let (to, from) = (out.to_str().unwrap(), layer.to_str().unwrap());
        assert_eq!(run(&["resolve", "--out", to, "--layers", from]), 2);
        assert_eq!(fs::read_to_string(&out).unwrap(), "old");
        assert_eq!(
            run(&["resolve", "--layers", from, "--replace", "--out", to]),
            2
        );
        assert!(!out.exists());
        fs::write(&layer, "not toml").unwrap();
        assert_eq!(run(&["resolve", "--layers", from, "--out", to]), 1);
    }

    #[test]
    fn bad_command_lines_are_refused() {
        for args in [
            &[][..],
            &["bogus"],
            &["resolve"],
            &["resolve", "--out", "--replace"],
            &["resolve", "--out", "x", "y"],
            &["verify", "--manifest", "m", "--file", "f"],
            &[
                "verify",
                "--manifest",
                "m",
                "--file",
                "f",
                "--artifact",
                "zz",
            ],
        ] {
            assert_eq!(run(args), 2, "{args:?}");
        }
        assert_eq!(
            run(&[
                "verify",
                "--manifest",
                "/nonexistent/m",
                "--file=f",
                "--artifact=pwsh"
            ]),
            1
        );
        assert_eq!(run(&["resolve", "-h"]), 0);
    }
}
