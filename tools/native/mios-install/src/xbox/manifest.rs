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

fn act(command: &str, given: &Options) -> Outcome<()> {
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
    let out = check_out(need("--out"), SSOT_OUTPUT_ROOTS)?;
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
    let cfg = load_config(&data, one("--profile").unwrap_or("mios-xbox"))?;
    let manifest = resolve_all(&cfg, &Curl)?;
    write_manifest(&out, &manifest).map_err(at(&out))?;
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
    match act(command, &given) {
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
    use std::os::unix::fs::symlink;

    fn why<T>(got: Outcome<T>) -> String {
        let error = got.err().unwrap();
        error.downcast_ref::<ResolveError>().unwrap().0.clone()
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
        for out in ["", "/", "/etc/mios/mios.toml"] {
            assert!(why(check_out(out, SSOT_OUTPUT_ROOTS)).starts_with("--out "));
        }
        for tree in SSOT_OUTPUT_ROOTS {
            assert_eq!(
                run(&[
                    "resolve",
                    "--replace",
                    "--out",
                    &format!("{tree}/x/{MANIFEST_NAME}")
                ]),
                2
            );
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
            let art = dict! {"integrity" => integrity, "fod_files" => vec![row.clone()]};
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
        assert_eq!(check(per_file(), Some("up.cab")).unwrap(), "sha256");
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
        assert_eq!(
            why(check(per_file(), Some("up.cab"))),
            "a.msi: sha256/size mismatch against the resolved UUP file list"
        );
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
