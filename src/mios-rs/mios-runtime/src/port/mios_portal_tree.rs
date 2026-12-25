// AI-hint: Stages the MiOS-Portal product tree for a browser build (version sentinels, lane mozconfig, branding icons) and verifies that an artifact or an installed tree equals it.
// AI-related: usr/libexec/mios/mios-portal-tree, usr/share/mios/mios.toml, usr/libexec/mios/mios-dotfiles-render, usr/libexec/mios/mios-portal-build, automation/67-bake-portal.sh
use crate::support::{self, Json, Outcome};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{absolute, Component, Path, PathBuf},
    process::{Child, Command, Stdio},
};

pub const TOOLS: &[crate::Tool] = &[("mios-portal-tree", main)];

const TREE: &str = "src/mios-portal";
const STAGE_MANIFEST: &str = "mios-portal-stage.json";
/// The browser build's branding step requires these; the 512 px one also feeds the .ico files.
const LOGO_SIZES: [usize; 9] = [16, 22, 24, 32, 48, 64, 128, 256, 512];
const ICO_SIZES: [(&str, &[usize]); 2] = [
    ("firefox.ico", &[16, 24, 32, 48, 64, 128, 256]),
    ("firefox64.ico", &[16, 32, 48, 64]),
];
/// Command, required options, optional ones. `--root-owned` is the only one without a value.
const COMMANDS: [(&str, &[&str], &[&str]); 7] = [
    ("stage", &["--out", "--versions"], &["--lane"]),
    ("check-import", &["--project"], &["--engine"]),
    ("verify-stage", &["--stage"], &["--overlay"]),
    ("verify-run", &["--run"], &[]),
    ("verify-image-context", &["--run", "--phase-list"], &[]),
    ("stage-run", &["--run", "--out"], &[]),
    (
        "verify-install",
        &["--run", "--dest", "--binary"],
        &["--root-owned"],
    ),
];

pub(super) type Files = BTreeMap<String, Vec<u8>>;
type Versions = BTreeMap<String, String>;
type Options = BTreeMap<String, String>;

fn main(args: &[String]) -> i32 {
    let (command, options) = match parse(args) {
        Ok(parsed) => parsed,
        Err((code, text)) => {
            let _ = if code == 0 {
                writeln!(io::stdout(), "{text}")
            } else {
                writeln!(io::stderr(), "{text}")
            };
            return code;
        }
    };
    let root = root();
    if std::env::var_os("MIOS_TOML_ROOT").is_none() {
        std::env::set_var("MIOS_TOML_ROOT", &root);
    }
    // gzip takes default options from this variable; the icon bytes must not depend on it.
    std::env::remove_var("GZIP");
    let path = |name: &str| plain(options.get(name).map_or("", String::as_str).as_ref());
    let given = |name: &str| absolute(options.get(name).map_or("", String::as_str));
    let done = (|| match command {
        "stage" => stage(&root, &path("--out")?, &given("--versions")?, &options),
        "check-import" => check_import(
            &path("--project")?,
            options.get("--engine").filter(|e| !e.is_empty()),
        ),
        "verify-stage" => {
            let overlay = options.get("--overlay").filter(|o| !o.is_empty());
            verify_stage(&root, &given("--stage")?, overlay.map(Path::new))
        }
        "verify-run" => verify_run(&root, &path("--run")?).map(drop),
        "verify-image-context" => verify_image_context(
            &root,
            &support::config()?,
            options["--run"].as_ref(),
            options["--phase-list"].as_ref(),
        ),
        "stage-run" => stage_run(&root, &path("--run")?, &path("--out")?),
        _ => verify_install(
            &path("--run")?,
            &path("--dest")?,
            &options["--binary"],
            options.contains_key("--root-owned"),
        ),
    })();
    match done {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(io::stderr(), "[mios-portal-tree] FAIL: {error}");
            1
        }
    }
}

/// The command and its options, or the status and text to end with.
fn parse(args: &[String]) -> Result<(&'static str, Options), (i32, String)> {
    let usage = |of: &[(&str, &[&str], &[&str])]| -> String {
        let value = |option: &str| match option {
            "--root-owned" => option.to_owned(),
            _ => format!("{option} {}", option[2..].to_uppercase()),
        };
        let line = |c: &(&str, &[&str], &[&str])| {
            let required = c.1.iter().map(|o| format!(" {}", value(o)));
            let optional = c.2.iter().map(|o| format!(" [{}]", value(o)));
            let options: String = required.chain(optional).collect();
            format!("usage: mios-portal-tree {}{options}\n", c.0)
        };
        of.iter().map(line).collect()
    };
    let help = |arg: &str| arg == "-h" || arg == "--help";
    let first = args.first().map_or("", String::as_str);
    if help(first) {
        let about =
            "Stage the MiOS-Portal product tree for a build, and verify what a build produced.";
        return Err((0, format!("{}\n{about}", usage(&COMMANDS))));
    }
    let Some(command) = COMMANDS.iter().find(|c| c.0 == first) else {
        let why = format!("mios-portal-tree: error: no command '{first}'");
        return Err((2, usage(&COMMANDS) + &why));
    };
    let wrong = |why: String| {
        (
            2,
            format!("{}mios-portal-tree: error: {why}", usage(&[*command])),
        )
    };
    let mut options = BTreeMap::new();
    let mut rest = args[1..].iter();
    while let Some(arg) = rest.next() {
        if help(arg) {
            return Err((0, usage(&[*command])));
        }
        let (option, inline) = match arg.split_once('=') {
            Some((option, value)) => (option, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        if !command.1.contains(&option) && !command.2.contains(&option) {
            return Err(wrong(format!("unrecognized arguments: {arg}")));
        }
        let given = match (option, inline) {
            ("--root-owned", None) => Some(String::new()),
            ("--root-owned", _) => None,
            (_, Some(value)) => Some(value),
            _ => rest
                .next()
                .filter(|v| *v == "-" || !v.starts_with('-'))
                .cloned(),
        };
        let given =
            given.ok_or_else(|| wrong(format!("argument {option}: wrong number of arguments")))?;
        options.insert(option.to_owned(), given);
    }
    match command.1.iter().find(|o| !options.contains_key(**o)) {
        Some(missing) => Err(wrong(format!(
            "the following arguments are required: {missing}"
        ))),
        None => Ok((command.0, options)),
    }
}

/// The MiOS tree to read: MIOS_THEME_ROOT, else the one this program was started from, else `/`.
fn root() -> PathBuf {
    let named = std::env::var_os("MIOS_THEME_ROOT").filter(|r| !r.is_empty());
    let started = std::env::args_os().next().map(PathBuf::from);
    named.map(PathBuf::from).unwrap_or_else(|| {
        started
            .filter(|p| p.ends_with("usr/libexec/mios/mios-portal-tree"))
            .and_then(|p| absolute(p).ok()?.ancestors().nth(4).map(Path::to_owned))
            .unwrap_or_else(|| "/".into())
    })
}

/// The absolute path without `.`, `..` or a closing slash, by name alone as Python's abspath() does it.
fn plain(path: &Path) -> io::Result<PathBuf> {
    let mut out = PathBuf::new();
    for part in absolute(path)?.components() {
        if part == Component::ParentDir {
            out.pop();
        } else {
            out.push(part);
        }
    }
    Ok(out)
}

fn say(line: String) -> Outcome<()> {
    Ok(writeln!(io::stdout(), "[mios-portal-tree] {line}")?)
}

/// Name the path an I/O error is about.
/// `root`'s mios-dotfiles-render. In a source checkout that is a link to a miosd which is not there, or a text file
/// that holds the link's target where git makes no links (Windows): then this one.
pub(super) fn renderer(root: &Path) -> Result<Command, String> {
    let own = root.join("usr/libexec/mios/mios-dotfiles-render");
    let mut start = [0; 2];
    let read = File::open(&own).and_then(|mut file| file.read_exact(&mut start));
    if read.is_ok() && [b"#!", b"\x7fE"].contains(&&start) {
        return Ok(Command::new(own));
    }
    let mut command = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    command.args(["run", "mios-dotfiles-render"]);
    Ok(command)
}

fn on<T>(path: &Path, result: io::Result<T>) -> Outcome<T> {
    result.map_err(|error| format!("{}: {error}", path.display()).into())
}

fn hash(mut from: impl Read) -> io::Result<String> {
    let mut hasher = Sha256::new();
    io::copy(&mut from, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}

fn sha256(path: &Path) -> Outcome<String> {
    on(path, File::open(path).and_then(hash))
}

fn hashes(files: &Files) -> Outcome<Versions> {
    files
        .iter()
        .map(|(rel, data)| Ok((rel.clone(), hash(data.as_slice())?)))
        .collect()
}

fn short(sum: &str) -> &str {
    sum.get(..12).unwrap_or(sum)
}

/// Everything below `top` as (relative path, is a directory), sorted. A linked directory counts as
/// one and is not entered.
fn walk(top: &Path) -> Outcome<Vec<(String, bool)>> {
    let mut found = Vec::new();
    let mut pending = vec![top.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in on(&dir, fs::read_dir(&dir))? {
            let entry = on(&dir, entry)?;
            let path = entry.path();
            let rel = path
                .strip_prefix(top)?
                .to_str()
                .ok_or("a file name is not UTF-8")?;
            found.push((rel.to_owned(), path.is_dir()));
            if entry.file_type()?.is_dir() {
                pending.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

fn file_hashes(top: &Path) -> Outcome<Versions> {
    walk(top)?
        .into_iter()
        .filter(|entry| !entry.1)
        .map(|(rel, _)| Ok((rel.clone(), sha256(&top.join(rel))?)))
        .collect()
}

fn table<'a>(merged: &'a toml::Value, name: &str) -> Outcome<&'a toml::Table> {
    support::at(merged, name)
        .and_then(toml::Value::as_table)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| format!("mios.toml has no [{name}]").into())
}

fn text<'a>(table: &'a toml::Table, key: &str) -> Option<&'a str> {
    table
        .get(key)
        .and_then(toml::Value::as_str)
        .filter(|v| !v.is_empty())
}

fn read_versions(path: &Path) -> Outcome<Versions> {
    let mut found = Versions::new();
    for (index, line) in on(path, fs::read_to_string(path))?.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let known = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_';
        let (key, value) = line
            .split_once('=')
            .filter(|(k, v)| !k.is_empty() && k.bytes().all(known) && !v.is_empty())
            .ok_or_else(|| {
                let place = format!("{}:{}", path.display(), index + 1);
                format!("{place}: expected key=value, got '{line}'")
            })?;
        found.insert(key.into(), value.into());
    }
    if found.is_empty() {
        return Err(format!("{} holds no resolved version", path.display()).into());
    }
    Ok(found)
}

/// The build copy of one product file: @BUILD:<key>@ filled from `versions`, byte-exact otherwise.
/// Binary files (a NUL in the first 8 KiB) pass through untouched.
fn fill(
    rel: &str,
    raw: Vec<u8>,
    versions: &Versions,
    filled: &mut BTreeSet<String>,
) -> Outcome<Vec<u8>> {
    if raw.iter().take(8192).any(|b| *b == 0) {
        return Ok(raw);
    }
    let body = String::from_utf8(raw).map_err(|e| format!("{rel}: {e}"))?;
    let sentinel = Regex::new("@BUILD:([a-z0-9_]+)@")?;
    let keys: BTreeSet<_> = sentinel
        .captures_iter(&body)
        .map(|c| c[1].to_owned())
        .collect();
    if let Some(key) = keys.iter().find(|key| !versions.contains_key(*key)) {
        return Err(
            format!("{rel} needs @BUILD:{key}@ but the resolved versions do not carry it").into(),
        );
    }
    let new = sentinel.replace_all(&body, |c: &regex::Captures| versions[&c[1]].as_str());
    if Regex::new("@MIOS:[a-z0-9_.-]+@")?.is_match(&new) {
        return Err(format!("{rel} still carries an unrendered @MIOS:...@ token").into());
    }
    filled.extend(keys);
    Ok(new.into_owned().into_bytes())
}

/// The whole stage of the current tree, and the version keys it filled. `stage` writes exactly this
/// and `verify-stage` hashes it, so the builder and the verifier cannot disagree.
fn staged(
    root: &Path,
    merged: &toml::Value,
    versions: &Versions,
    lane: &str,
) -> Outcome<(Files, BTreeSet<String>)> {
    let gecko = table(merged, "desktop.portal.gecko")?;
    let (Some(brand), Some(icon)) = (text(gecko, "brand"), text(gecko, "icon_source")) else {
        return Err("[desktop.portal.gecko] needs brand and icon_source".into());
    };
    let src = root.join(TREE);
    if !src.is_dir() {
        return Err(format!(
            "{} is absent -- render it with mios-dotfiles-render render",
            src.display()
        )
        .into());
    }
    let (mut files, mut filled) = (Files::new(), BTreeSet::new());
    for (rel, _) in walk(&src)?.into_iter().filter(|entry| !entry.1) {
        let path = src.join(&rel);
        let data = fill(&rel, on(&path, fs::read(&path))?, versions, &mut filled)?;
        files.insert(rel, data);
    }
    let lane_file = format!("configs/lanes/{lane}.mozconfig");
    let chosen = files
        .get(&lane_file)
        .ok_or_else(|| format!("lane '{lane}' has no {TREE}/{lane_file}"))?;
    files.insert("mozconfig".into(), chosen.clone());
    for (name, data) in icons(&root.join(icon))? {
        files.insert(format!("configs/branding/{brand}/{name}"), data);
    }
    Ok((files, filled))
}

fn stage(root: &Path, out: &Path, versions: &Path, options: &Options) -> Outcome<()> {
    let merged = support::config()?;
    let gecko = table(&merged, "desktop.portal.gecko")?;
    let builder = table(&merged, "desktop.portal.builder")?;
    let surfaces: Vec<_> = table(&merged, "dotfiles.registry")?
        .iter()
        .filter(|(_, surface)| {
            let target = surface.get("target").and_then(toml::Value::as_str);
            target.is_some_and(|t| t.starts_with(&format!("{TREE}/")))
        })
        .map(|surface| surface.0)
        .collect();
    if surfaces.is_empty() {
        return Err(format!("no [dotfiles.registry.*] surface renders into {TREE}/").into());
    }
    // The committed render must be current: a stale tree would build an older SSOT. It is the vendor
    // layer's render, so the host and user layers stay out of the comparison.
    let current = renderer(root)?
        .arg("check")
        .args(surfaces)
        .env("MIOS_THEME_ROOT", root)
        .env("MIOS_TOML_ROOT", root)
        .env("MIOS_VENDOR_TOML", root.join("usr/share/mios/mios.toml"))
        .env("MIOS_HOST_TOML", "/nonexistent.toml")
        .env("MIOS_USER_TOML", "/nonexistent.toml")
        .env_remove("MIOS_TOML")
        .status();
    if !on(Path::new("mios-dotfiles-render"), current)?.success() {
        return Err(
            "the committed product tree drifted from the SSOT (mios-dotfiles-render check)".into(),
        );
    }
    if out.exists() && on(out, fs::read_dir(out))?.next().is_some() {
        return Err(format!(
            "{} exists and is not empty -- stage into a fresh directory",
            out.display()
        )
        .into());
    }
    let versions = read_versions(versions)?;
    let lane = options.get("--lane").filter(|lane| !lane.is_empty());
    let lane = lane
        .map(String::as_str)
        .or(text(builder, "lane"))
        .unwrap_or("");
    let (files, filled) = staged(root, &merged, &versions, lane)?;
    for (rel, data) in &files {
        write(&out.join(rel), data)?;
    }
    let brand = text(gecko, "brand").unwrap_or_default();
    fs::create_dir_all(out.join("configs/branding").join(brand).join("content"))?;
    for (rel, _) in walk(out)?.into_iter().filter(|entry| entry.1) {
        mode(&out.join(rel), 0o755)?;
    }
    mode(out, 0o755)?;
    // What landed on disk is what verify-stage will derive again later.
    let landed = file_hashes(out)?;
    let (again, filled_again) = staged(root, &merged, &versions, lane)?;
    if landed != hashes(&again)? || filled != filled_again {
        return Err("stage and verify-stage disagree (non-deterministic stage)".into());
    }
    let ssot = |key: &str| text(gecko, key).map_or(Json::Null, |v| Json::Str(v.into()));
    let dict = |rows: &mut dyn Iterator<Item = (&String, &String)>| {
        Json::Dict(
            rows.map(|(k, v)| (k.clone(), Json::Str(v.clone())))
                .collect(),
        )
    };
    let manifest = Json::Dict(vec![
        ("product".into(), ssot("name")),
        ("binary".into(), ssot("binary")),
        ("brand".into(), ssot("brand")),
        ("icon_source".into(), ssot("icon_source")),
        ("lane".into(), Json::Str(lane.into())),
        (
            "resolved".into(),
            dict(&mut versions.iter().filter(|v| filled.contains(v.0))),
        ),
        ("files".into(), dict(&mut landed.iter())),
    ]);
    let manifest = manifest.pretty(2, true, true) + "\n";
    write(&out.join(STAGE_MANIFEST), manifest.as_bytes())?;
    let used: Vec<_> = filled
        .iter()
        .map(|k| format!("{k}={}", versions[k]))
        .collect();
    say(format!(
        "staged {TREE} -> {} (lane {lane}; {})",
        out.display(),
        used.join(", ")
    ))
}

/// Staged files are world-readable whatever the caller's umask: a 0600 icon in the package is
/// unreadable to the user who runs the browser.
fn write(path: &Path, data: &[u8]) -> Outcome<()> {
    if let Some(dir) = path.parent() {
        on(dir, fs::create_dir_all(dir))?;
    }
    on(path, fs::write(path, data))?;
    mode(path, 0o644)
}

fn mode(path: &Path, bits: u32) -> Outcome<()> {
    on(
        path,
        fs::set_permissions(path, fs::Permissions::from_mode(bits)),
    )
}

fn load(path: &Path) -> Outcome<Json> {
    let body = on(path, fs::read_to_string(path))?;
    Json::parse(&body).map_err(|e| format!("{}: {e}", path.display()).into())
}

fn refuse(kind: &str, problems: &[String], summary: String) -> Outcome<()> {
    if problems.is_empty() {
        return Ok(());
    }
    for problem in problems.iter().take(200) {
        let _ = writeln!(
            io::stderr(),
            "[mios-portal-tree] {kind} mismatch: {problem}"
        );
    }
    Err(format!("{} difference(s) between {summary}", problems.len()).into())
}

/// Both directions: the artifact's stage manifest equals the stage of the current tree, and its
/// install overlay equals the staged install/.
fn verify_stage(root: &Path, manifest: &Path, overlay: Option<&Path>) -> Outcome<()> {
    let stage = load(manifest)?;
    let shown = manifest.display();
    let map = |key: &str| match stage.get(key) {
        Some(Json::Dict(rows)) if !rows.is_empty() => rows
            .iter()
            .map(|(k, v)| Some((k.clone(), v.as_str().filter(|v| !v.is_empty())?.to_owned())))
            .collect::<Option<Versions>>(),
        _ => None,
    };
    let files = map("files").ok_or_else(|| format!("{shown} lists no staged files"))?;
    let resolved =
        map("resolved").ok_or_else(|| format!("{shown} records no resolved versions"))?;
    let lane = stage
        .get("lane")
        .and_then(Json::as_str)
        .filter(|l| !l.is_empty());
    let lane = lane.ok_or_else(|| format!("{shown} records no lane"))?;
    let (expect, filled) = staged(root, &support::config()?, &resolved, lane)?;
    let expect = hashes(&expect)?;
    let mut problems = Vec::new();
    let mut compare = |have: &Versions, want: &Versions, words: [&str; 4], prefix: &str| {
        let absent = want.keys().filter(|rel| !have.contains_key(*rel));
        problems.extend(absent.map(|rel| format!("{prefix}{rel}: {}", words[0])));
        let extra = have.keys().filter(|rel| !want.contains_key(*rel));
        problems.extend(extra.map(|rel| format!("{prefix}{rel}: {}", words[1])));
        for (rel, sum) in have {
            if let Some(wanted) = want.get(rel).filter(|wanted| *wanted != sum) {
                let (sum, wanted) = (short(sum), short(wanted));
                problems.push(format!(
                    "{prefix}{rel}: {} {sum}{} {wanted}",
                    words[2], words[3]
                ));
            }
        }
    };
    let words = [
        "produced by the current tree, absent from the artifact's stage",
        "in the artifact's stage, not produced by the current tree",
        "artifact",
        ", current tree",
    ];
    compare(&files, &expect, words, "");
    let mut checked = String::new();
    if let Some(overlay) = overlay {
        if !overlay.is_dir() {
            return Err(format!("install overlay {} is absent", overlay.display()).into());
        }
        let install = files
            .iter()
            .filter_map(|(rel, sum)| Some((rel.strip_prefix("install/")?.into(), sum.clone())))
            .collect();
        let found = file_hashes(overlay)?;
        checked = format!("; overlay {} file(s) equal", found.len());
        let words = [
            "staged, missing from the artifact's install overlay",
            "in the artifact's install overlay, never staged",
            "overlay",
            " is not the staged",
        ];
        compare(&found, &install, words, "install/");
    }
    if !resolved.keys().eq(&filled) {
        problems.push(format!(
            "resolved versions {:?} differ from the sentinels the tree fills {filled:?}",
            resolved.keys().collect::<Vec<_>>()
        ));
    }
    refuse(
        "stage",
        &problems,
        format!("{shown} and the current {TREE}"),
    )?;
    let used: Vec<_> = resolved.iter().map(|(k, v)| format!("{k}={v}")).collect();
    say(format!(
        "verify-stage: {} staged file(s) equal the current {TREE} (lane {lane}, {}{checked})",
        files.len(),
        used.join(", ")
    ))
}

fn field<'a>(from: &'a Json, dotted: &str) -> Outcome<&'a Json> {
    dotted
        .split('.')
        .try_fold(from, |node, key| node.get(key))
        .ok_or_else(|| format!("{dotted} is missing").into())
}

/// Validate the off-image deliverable before it becomes an OCI build context; returns the package name.
fn verify_run(root: &Path, run: &Path) -> Outcome<String> {
    let invalid = |e| format!("{}: invalid Portal artifact: {e}", run.display());
    let manifest = load(&run.join("manifest.json")).map_err(invalid)?;
    let metrics = load(&run.join("metrics.json")).map_err(invalid)?;
    let of = |from, name| field(from, name).map_err(invalid);
    let product = of(&metrics, "product")?.as_str();
    if *of(&metrics, "exit")? != Json::Int(0)
        || !product.is_some_and(|p| p.starts_with("staged:"))
        || ![Json::Int(0), Json::Str("0".into())].contains(of(&metrics, "smoke")?)
    {
        return Err("builder metrics require exit 0, a staged product and smoke 0".into());
    }
    let string = |name| of(&manifest, name).map(|v| v.as_str().unwrap_or(""));
    let (name, sum) = (string("package.file")?, string("package.sha256")?);
    let (program, version) = (string("package.executable")?, string("resolved.firefox")?);
    if ["", ".", ".."].contains(&name)
        || name.contains(|c: char| c == '/' || c.is_whitespace() || c.is_control())
        || sum.len() != 64
        || !sum.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        || program.is_empty()
        || version.is_empty()
    {
        return Err("manifest.json package fields are incomplete or unsafe".into());
    }
    let kind = |path: &Path| fs::symlink_metadata(path).map(|m| m.file_type());
    for name in ["manifest.json", "metrics.json", "stage.json", name] {
        if !kind(&run.join(name)).is_ok_and(|k| k.is_file()) {
            return Err(format!("{name} must be a regular artifact file").into());
        }
    }
    let overlay = run.join("install-overlay");
    if !kind(&overlay).is_ok_and(|k| k.is_dir()) {
        return Err("install-overlay must be an artifact directory".into());
    }
    for (rel, _) in walk(&overlay)? {
        let path = overlay.join(rel);
        if !kind(&path).is_ok_and(|k| k.is_dir() || k.is_file()) {
            return Err(format!("unsafe artifact overlay entry: {}", path.display()).into());
        }
    }
    if sha256(&run.join(name))? != sum {
        return Err(format!("{name} sha256 mismatch").into());
    }
    verify_stage(root, &run.join("stage.json"), Some(&overlay))?;
    say(format!(
        "verify-run: staged Portal {version}, package sha256 {sum}"
    ))?;
    Ok(name.into())
}

/// Whether the native phase plan, one `SCRIPT:FATAL` a line, runs `script`.
fn planned(script: &str, plan: &str) -> Outcome<bool> {
    let is_script = |name: &str| {
        let known = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
        name.strip_suffix(".sh")
            .is_some_and(|stem| !stem.is_empty() && stem.bytes().all(known))
    };
    if !is_script(script) {
        return Err("mios.toml [desktop.portal.gecko].phase_script is invalid".into());
    }
    let mut selected = BTreeSet::new();
    for row in plan.lines() {
        let name = row.strip_suffix(":true").or(row.strip_suffix(":false"));
        if !name.is_some_and(|name| is_script(name) && selected.insert(name)) {
            return Err("invalid or duplicate entry in the native build phase plan".into());
        }
    }
    if selected.is_empty() {
        return Err("native build phase plan is empty".into());
    }
    Ok(selected.contains(script))
}

/// Admit the artifact before the system bake, when the selected profile installs it at all.
fn verify_image_context(
    root: &Path,
    merged: &toml::Value,
    run: &Path,
    phase_list: &Path,
) -> Outcome<()> {
    let script = text(table(merged, "desktop.portal.gecko")?, "phase_script").unwrap_or("");
    let plan = on(phase_list, fs::read_to_string(phase_list))
        .map_err(|e| format!("cannot read the native build phase plan: {e}"))?;
    if !planned(script, &plan)? {
        return say(format!(
            "image-context: {script} is outside the selected profile"
        ));
    }
    verify_run(root, &plain(run)?)?;
    say("image-context: verified before system bake".into())
}

/// Export only a verified deliverable, never the artifact store or its logs.
fn stage_run(root: &Path, run: &Path, out: &Path) -> Outcome<()> {
    let package = verify_run(root, run)?;
    if out.symlink_metadata().is_ok() {
        return Err(format!("output already exists: {}", out.display()).into());
    }
    let parent = out.parent().ok_or("the output has no parent directory")?;
    on(parent, fs::create_dir_all(parent))?;
    // Removed again when any step below fails.
    let temporary = tempfile::Builder::new()
        .prefix(".mios-portal-stage-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    let copy = |rel: &str| -> Outcome<PathBuf> {
        let to = temporary.path().join(rel);
        on(&run.join(rel), fs::copy(run.join(rel), &to))?;
        Ok(to)
    };
    for name in ["manifest.json", "metrics.json", "stage.json", &package] {
        mode(&copy(name)?, 0o644)?;
    }
    let overlay = run.join("install-overlay");
    let mut directories = vec![("install-overlay".to_owned(), overlay.clone())];
    fs::create_dir(temporary.path().join("install-overlay"))?;
    for (rel, directory) in walk(&overlay)? {
        let below = format!("install-overlay/{rel}");
        if directory {
            fs::create_dir(temporary.path().join(&below))?;
            directories.push((below, overlay.join(rel)));
        } else {
            copy(&below)?;
        }
    }
    for (below, from) in directories.iter().rev() {
        mode(&temporary.path().join(below), from.metadata()?.mode())?;
    }
    // The copied bytes too: a changed input must not publish a partial context.
    verify_run(root, temporary.path())?;
    mode(temporary.path(), 0o755)?;
    on(out, fs::rename(temporary.path(), out))?;
    let _ = temporary.keep();
    say(format!("stage-run: {}", out.display()))
}

struct Member {
    name: String,
    link: String,
    kind: u8,
    size: u64,
}

/// The archive's plain tar stream, and the program unpacking it.
fn unpacked(path: &Path) -> Outcome<(Box<dyn Read>, Option<Child>)> {
    let mut magic = Vec::new();
    on(path, File::open(path))?
        .take(6)
        .read_to_end(&mut magic)?;
    let file = File::open(path)?;
    let program = match magic.as_slice() {
        [0xfd, b'7', b'z', ..] => "xz",
        [0x1f, 0x8b, ..] => "gzip",
        [b'B', b'Z', b'h', ..] => "bzip2",
        [0x28, 0xb5, 0x2f, 0xfd, ..] => "zstd",
        _ => return Ok((Box::new(file), None)),
    };
    let mut child = Command::new(program)
        .arg("-dc")
        .stdin(file)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    let stream = child.stdout.take().ok_or("no pipe")?;
    Ok((Box::new(stream), Some(child)))
}

/// Call `each` on every member of a tar archive (ustar, GNU long names, pax paths) with its content.
fn members(path: &Path, mut each: impl FnMut(Member, &mut dyn Read) -> Outcome<()>) -> Outcome<()> {
    let (mut stream, child) = unpacked(path)?;
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut block = [0u8; 512];
    loop {
        let whole = stream.read_exact(&mut block);
        whole.map_err(|_| format!("{}: truncated", path.display()))?;
        if block == [0; 512] {
            break;
        }
        let part = |from: usize, to: usize| {
            let raw = block[from..to].split(|b| *b == 0).next().unwrap_or(&[]);
            String::from_utf8_lossy(raw).into_owned()
        };
        let octal = |from, to| u64::from_str_radix(part(from, to).trim(), 8);
        let sum: u64 = block.iter().map(|b| u64::from(*b)).sum();
        let own: u64 = block[148..156].iter().map(|b| u64::from(*b)).sum();
        if octal(148, 156) != Ok(sum - own + 8 * 32) {
            return Err(format!("{}: bad tar header", path.display()).into());
        }
        let kind = block[156];
        // Links, devices, directories and pipes carry no content whatever the field says.
        let size = match kind {
            b'1'..=b'6' => 0,
            _ => octal(124, 136)?,
        };
        if matches!(kind, b'L' | b'K' | b'x' | b'g') {
            let mut data = Vec::new();
            (&mut stream)
                .take(size.next_multiple_of(512))
                .read_to_end(&mut data)?;
            data.truncate(size as usize);
            let long = String::from_utf8_lossy(&data)
                .trim_end_matches('\0')
                .to_owned();
            match kind {
                b'L' => pairs.push(("path".into(), long)),
                b'K' => pairs.push(("linkpath".into(), long)),
                b'x' => pax(&data, &mut pairs)?,
                _ => {}
            }
            continue;
        }
        let prefix = part(345, 500);
        let mut name = part(0, 100);
        if block[257..263] == *b"ustar\0" && !prefix.is_empty() {
            name = format!("{prefix}/{name}");
        }
        let mut link = part(157, 257);
        for (key, value) in pairs.drain(..) {
            match key.as_str() {
                "path" => name = value,
                "linkpath" => link = value,
                _ => {}
            }
        }
        let kind = match kind {
            0 if name.ends_with('/') => b'5',
            0 | b'7' => b'0',
            kind => kind,
        };
        let member = Member {
            name,
            link,
            kind,
            size,
        };
        let mut content = (&mut stream).take(size.next_multiple_of(512));
        each(member, &mut content)?;
        io::copy(&mut content, &mut io::sink())?;
        if content.limit() > 0 {
            return Err(format!("{}: truncated", path.display()).into());
        }
    }
    io::copy(&mut stream, &mut io::sink())?;
    if let Some(mut child) = child {
        if !child.wait()?.success() {
            return Err(format!("{}: cannot be unpacked", path.display()).into());
        }
    }
    Ok(())
}

/// The `LENGTH KEY=VALUE\n` records of a pax header.
fn pax(mut data: &[u8], into: &mut Vec<(String, String)>) -> Outcome<()> {
    while !data.is_empty() {
        let space = data.iter().position(|b| *b == b' ');
        let length: usize = std::str::from_utf8(&data[..space.unwrap_or(0)])?.parse()?;
        let record = data
            .get(space.unwrap_or(0) + 1..length)
            .and_then(|record| record.strip_suffix(b"\n"))
            .ok_or("bad pax header")?;
        if let Some((key, value)) = String::from_utf8_lossy(record).split_once('=') {
            into.push((key.into(), value.into()));
        }
        data = &data[length..];
    }
    Ok(())
}

/// The installed tree is the artifact: every tarball entry (first path component stripped) and every
/// overlay file is there with the same bytes, and nothing else is but the binary link.
fn verify_install(run: &Path, dest: &Path, binary: &str, root_owned: bool) -> Outcome<()> {
    let manifest = load(&run.join("manifest.json"))?;
    let string = |name| -> Outcome<&str> {
        let value = field(&manifest, name).ok().and_then(Json::as_str);
        value.ok_or_else(|| format!("{}/manifest.json: no {name}", run.display()).into())
    };
    let (package, want) = (string("package.file")?, string("package.sha256")?);
    let program = Path::new(string("package.executable")?);
    let tarball = run.join(package);
    if sha256(&tarball)? != want {
        return Err(format!("{} sha256 is not the manifest's", tarball.display()).into());
    }
    let is = |path: &Path, test: fn(&fs::FileType) -> bool| {
        fs::symlink_metadata(path).is_ok_and(|m| test(&m.file_type()))
    };
    let points = |path: &Path, to: &str| fs::read_link(path).is_ok_and(|at| at == Path::new(to));
    let overlay = run.join("install-overlay");
    let overlaid = if overlay.is_dir() {
        walk(&overlay)?
    } else {
        Vec::new()
    };
    let (mut problems, mut expected) = (Vec::new(), BTreeSet::new());
    let mut count = 0;
    members(&tarball, |member, content| {
        let name = member.name.trim_end_matches('/');
        let Some((_, rel)) = name.split_once('/').filter(|(_, rel)| !rel.is_empty()) else {
            return Ok(());
        };
        let path = dest.join(rel);
        expected.insert(rel.to_owned());
        match member.kind {
            b'5' if !is(&path, fs::FileType::is_dir) => {
                problems.push(format!("{rel}/: directory missing"));
            }
            b'2' if !points(&path, &member.link) => problems.push(format!(
                "{rel}: symlink to {} missing or retargeted",
                member.link
            )),
            b'5' | b'2' => {}
            b'0' => {
                count += 1;
                if !is(&path, fs::FileType::is_file) {
                    problems.push(format!("{rel}: file missing"));
                } else if !overlaid.iter().any(|(o, directory)| o == rel && !directory)
                    && hash(content.take(member.size))? != sha256(&path)?
                {
                    problems.push(format!("{rel}: installed bytes differ from the artifact"));
                }
            }
            _ => problems.push(format!("{rel}: unexpected tar member type in the artifact")),
        }
        Ok(())
    })?;
    let mut overlay_count = 0;
    for (rel, directory) in overlaid {
        if !directory {
            overlay_count += 1;
            let path = dest.join(&rel);
            if !is(&path, fs::FileType::is_file) || sha256(&path)? != sha256(&overlay.join(&rel))? {
                problems.push(format!(
                    "{rel}: installed overlay file differs from the artifact's install-overlay"
                ));
            }
        }
        expected.insert(rel);
    }
    let base = program.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if binary != base {
        expected.insert(binary.into());
        if !points(&dest.join(binary), base) {
            problems.push(format!("{binary}: not a symlink to {base}"));
        }
    }
    for (rel, _) in walk(dest)? {
        if !expected.contains(&rel) {
            problems.push(format!("{rel}: installed but not part of the artifact"));
        }
        if !root_owned {
            continue;
        }
        let meta = fs::symlink_metadata(dest.join(&rel))?;
        let bits = meta.mode() & 0o7777;
        if meta.uid() != 0 || meta.gid() != 0 {
            let owner = format!("{}:{}", meta.uid(), meta.gid());
            problems.push(format!("{rel}: owned by {owner}, not root"));
        }
        if !meta.is_symlink() {
            if bits & 0o022 != 0 {
                problems.push(format!("{rel}: group/other-writable ({bits:#o})"));
            }
            let needed = if meta.is_dir() { 0o005 } else { 0o004 };
            if bits & needed != needed {
                problems.push(format!("{rel}: not world-readable ({bits:#o})"));
            }
        }
    }
    let mut owned = "";
    if root_owned {
        owned = ", root-owned, world-readable";
        let meta = fs::symlink_metadata(dest)?;
        let bits = meta.mode() & 0o7777;
        if meta.uid() != 0 || bits & 0o022 != 0 || bits & 0o005 == 0 {
            problems.push(format!(
                "{}: owner {}, mode {bits:#o} (want root, 0755)",
                dest.display(),
                meta.uid()
            ));
        }
    }
    let (at, from) = (dest.display(), run.display());
    refuse(
        "install",
        &problems,
        format!("{at} and the artifact {from}"),
    )?;
    let run = Path::new(run.file_name().unwrap_or_default()).display();
    say(format!(
        "verify-install: {at} == {run} ({count} tarball file(s), {overlay_count} overlay file(s), sha256 {}{owned})",
        short(want)
    ))
}

/// Surfer only logs a copy-patch it could not link, so every other file under the project's src/
/// must now exist at the same path under engine/.
fn check_import(project: &Path, engine: Option<&String>) -> Outcome<()> {
    let engine = plain(&engine.map_or_else(|| project.join("engine"), PathBuf::from))?;
    let src = project.join("src");
    let (from, into) = (src.display(), engine.display());
    if !src.is_dir() || !engine.is_dir() {
        return Err(format!("{from} or {into} is absent").into());
    }
    let mut expected = walk(&src)?;
    expected.retain(|(rel, directory)| !directory && !rel.ends_with(".patch"));
    if expected.is_empty() {
        return Err(format!("{from} holds no copy-patch, so the check proved nothing").into());
    }
    let missing: Vec<_> = expected
        .iter()
        .map(|entry| entry.0.as_str())
        .filter(|rel| !engine.join(rel).exists())
        .collect();
    if !missing.is_empty() {
        return Err(format!("surfer import did not place: {}", missing.join(", ")).into());
    }
    say(format!(
        "{} copy-patch file(s) present in {into}",
        expected.len()
    ))
}

/// Width, height and 8-bit RGBA pixels.
pub(super) type Image = (usize, usize, Vec<u8>);

/// The branding icon set as {file name: bytes}.
pub(super) fn icons(source: &Path) -> Outcome<Files> {
    if !source.is_file() {
        return Err(format!(
            "[desktop.portal.gecko].icon_source {} does not exist",
            source.display()
        )
        .into());
    }
    let image = decode(&fs::read(source)?).map_err(|e| format!("{}: {e}", source.display()))?;
    let big = resize(&image, 512, 512);
    let mut out = Files::new();
    for size in LOGO_SIZES {
        out.insert(
            format!("logo{size}.png"),
            encode(&resize(&image, size, size))?,
        );
    }
    for copy in ["logo.png", "logo-mac.png"] {
        out.insert(copy.into(), out["logo512.png"].clone());
    }
    for (name, sizes) in ICO_SIZES {
        let mut head = vec![0, 0, 1, 0, sizes.len() as u8, 0];
        let mut body = Vec::new();
        for size in sizes {
            let png = encode(&resize(&big, *size, *size))?;
            let side = *size as u8; // 256 wraps to 0, which is how the format writes it
            head.extend([side, side, 0, 0, 0, 0, 32, 0]);
            head.extend((png.len() as u32).to_le_bytes());
            head.extend(((6 + 16 * sizes.len() + body.len()) as u32).to_le_bytes());
            body.extend(png);
        }
        head.extend(body);
        out.insert(name.into(), head);
    }
    Ok(out)
}

/// Lanczos over premultiplied alpha, in the fixed-point steps the committed icons were always made with.
pub(super) fn resize(image: &Image, width: usize, height: usize) -> Image {
    let (w, h, pixels) = image;
    if (*w, *h) == (width, height) {
        return image.clone();
    }
    let mut data = pixels.clone();
    for p in data.as_chunks_mut::<4>().0 {
        for i in 0..3 {
            let t = u32::from(p[i]) * u32::from(p[3]) + 128;
            p[i] = (((t >> 8) + t) >> 8) as u8;
        }
    }
    let turned = squeeze(&(*w, *h, data), width);
    let mut done = squeeze(&turned, height);
    for p in done.2.as_chunks_mut::<4>().0 {
        let alpha = u32::from(p[3]);
        if alpha != 0 && alpha != 255 {
            for c in &mut p[..3] {
                *c = (255 * u32::from(*c) / alpha).min(255) as u8;
            }
        }
    }
    done
}

/// Resample every row to `width` and return the image transposed, so two passes restore it.
fn squeeze((w, h, data): &Image, width: usize) -> Image {
    const BITS: u32 = 22;
    let sinc = |x: f64| if x == 0.0 { 1.0 } else { x.sin() / x };
    let lanczos = |x: f64| {
        let x = x * std::f64::consts::PI;
        sinc(x) * sinc(x / 3.0)
    };
    let scale = *w as f64 / width as f64;
    let stretch = scale.max(1.0);
    let mut out = vec![0; width * h * 4];
    for x in 0..width {
        let center = (x as f64 + 0.5) * scale;
        let first = (center - 3.0 * stretch + 0.5).max(0.0) as usize;
        let last = ((center + 3.0 * stretch + 0.5) as usize).min(*w);
        let weights: Vec<f64> = (first..last)
            .map(|at| (at as f64 - center + 0.5) / stretch)
            .map(|x| {
                if (-3.0..3.0).contains(&x) {
                    lanczos(x)
                } else {
                    0.0
                }
            })
            .collect();
        let total: f64 = weights.iter().sum();
        let weights: Vec<i32> = weights
            .iter()
            .map(|k| (k / total * f64::from(1 << BITS)).round() as i32)
            .collect();
        for y in 0..*h {
            for channel in 0..4 {
                let from = (y * w + first) * 4 + channel;
                let sum: i32 = weights
                    .iter()
                    .zip(data[from..].iter().step_by(4))
                    .map(|(k, v)| k * i32::from(*v))
                    .sum();
                let value = (sum + (1 << (BITS - 1))) >> BITS;
                out[(x * h + y) * 4 + channel] = value.clamp(0, 255) as u8;
            }
        }
    }
    (*h, width, out)
}

/// What PNG filter `kind` predicts from the bytes to the left, above and above-left.
fn predict(kind: u8, a: u8, b: u8, c: u8) -> u8 {
    let (left, up, corner) = (i32::from(a), i32::from(b), i32::from(c));
    let guess = left + up - corner;
    match kind {
        1 => a,
        2 => b,
        3 => ((left + up) / 2) as u8,
        4 if (guess - left).abs() <= (guess - up).abs()
            && (guess - left).abs() <= (guess - corner).abs() =>
        {
            a
        }
        4 if (guess - up).abs() <= (guess - corner).abs() => b,
        4 => c,
        _ => 0,
    }
}

fn adler(data: &[u8]) -> [u8; 4] {
    let (a, b) = data.iter().fold((1u32, 0u32), |(a, b), byte| {
        let a = (a + u32::from(*byte)) % 65521;
        (a, (b + a) % 65521)
    });
    (b << 16 | a).to_be_bytes()
}

fn gzip(option: &str, data: &[u8]) -> Outcome<support::Finished> {
    support::run(&["gzip", option], Some(data), None).map_err(|e| {
        format!("gzip is required to derive (and verify) the branding icons: {e}").into()
    })
}

/// An 8-bit RGB or RGBA PNG without interlacing.
pub(super) fn decode(png: &[u8]) -> Outcome<Image> {
    let mut rest = png
        .strip_prefix(b"\x89PNG\r\n\x1a\n")
        .ok_or("not a PNG image")?;
    let (mut header, mut packed) = (Vec::new(), Vec::new());
    while let Some((length, tail)) = rest.split_first_chunk::<4>() {
        let length = u32::from_be_bytes(*length) as usize;
        let data = tail.get(4..4 + length).ok_or("truncated PNG")?;
        match &tail[..4] {
            b"IHDR" => header = data.to_vec(),
            b"IDAT" => packed.extend_from_slice(data),
            b"tRNS" => return Err("a tRNS chunk is not supported".into()),
            _ => {}
        }
        rest = tail.get(length + 8..).ok_or("truncated PNG")?;
    }
    let (
        &[w0, w1, w2, w3, h0, h1, h2, h3, 8, colour @ (2 | 6), 0, 0, 0],
        [_, _, body @ .., s0, s1, s2, s3],
    ) = (header.as_slice(), packed.as_slice())
    else {
        return Err("only 8-bit RGB or RGBA PNG without interlacing is supported".into());
    };
    let width = u32::from_be_bytes([w0, w1, w2, w3]) as usize;
    let height = u32::from_be_bytes([h0, h1, h2, h3]) as usize;
    let depth = if colour == 6 { 4 } else { 3 };
    let stride = width * depth + 1;
    // zlib's own checksum replaces the one gzip complains about: the PNG does not carry gzip's.
    let framed = [b"\x1f\x8b\x08\0\0\0\0\0\0\xff", body, &[0; 8]].concat();
    let raw = gzip("-dc", &framed)?.stdout;
    if width == 0 || raw.len() != stride * height || adler(&raw) != [*s0, *s1, *s2, *s3] {
        return Err("corrupt PNG pixel data".into());
    }
    let mut above = vec![0; stride];
    let mut pixels = Vec::with_capacity(width * height * 4);
    for row in raw.chunks_exact(stride) {
        let mut line = row.to_vec();
        for i in 1..stride {
            let (a, c) = if i > depth {
                (line[i - depth], above[i - depth])
            } else {
                (0, 0)
            };
            line[i] = line[i].wrapping_add(predict(row[0], a, above[i], c));
        }
        for p in line[1..].chunks_exact(depth) {
            pixels.extend([p[0], p[1], p[2], p.get(3).copied().unwrap_or(255)]);
        }
        above = line;
    }
    Ok((width, height, pixels))
}

pub(super) fn encode((width, height, pixels): &Image) -> Outcome<Vec<u8>> {
    // Unfiltered rows: a flat mark packs smaller without PNG's row prediction.
    let raw: Vec<u8> = pixels
        .chunks_exact(width * 4)
        .flat_map(|row| [&[0], row].concat())
        .collect();
    let packed = gzip("-9", &raw)?;
    // Read from a pipe, gzip writes its bare ten-byte header and an eight-byte trailer.
    let body = match packed.stdout.as_slice() {
        [0x1f, 0x8b, 8, 0, _, _, _, _, _, _, body @ .., _, _, _, _, _, _, _, _]
            if packed.code == 0 =>
        {
            body
        }
        _ => return Err("gzip could not pack an icon".into()),
    };
    let mut header = Vec::from((*width as u32).to_be_bytes());
    header.extend((*height as u32).to_be_bytes());
    header.extend([8, 6, 0, 0, 0]);
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut png, b"IHDR", &header);
    chunk(
        &mut png,
        b"IDAT",
        &[&[0x78, 0xda], body, &adler(&raw)].concat(),
    );
    chunk(&mut png, b"IEND", &[]);
    Ok(png)
}

fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    png.extend((data.len() as u32).to_be_bytes());
    let start = png.len();
    png.extend(kind);
    png.extend(data);
    let crc = png[start..].iter().fold(!0u32, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            crc >> 1 ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
        })
    });
    png.extend((!crc).to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn options_sentinels_pax_records_and_icons_are_read() {
        let parsed = |line: &str| {
            let args: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
            parse(&args)
        };
        let (command, options) =
            parsed("verify-install --run=r --dest d --binary b --root-owned").unwrap();
        assert_eq!(command, "verify-install");
        assert_eq!((&*options["--run"], &*options["--dest"]), ("r", "d"));
        assert!(options.contains_key("--root-owned"));
        assert_eq!(parsed("stage --help").unwrap_err().0, 0);
        for bad in [
            "",
            "bogus",
            "stage --out x",
            "stage --out --versions v",
            "verify-run --run r x",
            "verify-image-context --run r",
        ] {
            assert_eq!(parsed(bad).unwrap_err().0, 2, "{bad}");
        }

        let root = tempfile::tempdir().unwrap();
        let own = root.path().join("usr/libexec/mios/mios-dotfiles-render");
        fs::create_dir_all(own.parent().unwrap()).unwrap();
        for (held, ours) in [
            ("", false),
            ("../../bin/miosd", false),
            ("#!/bin/sh\n", true),
            ("\x7fELF", true),
        ] {
            fs::write(&own, held).unwrap();
            let used = renderer(root.path()).unwrap();
            assert_eq!(used.get_program() == own.as_os_str(), ours, "{held:?}");
        }
        fs::remove_file(&own).unwrap();
        symlink("../../bin/miosd", &own).unwrap();
        let used = renderer(root.path()).unwrap();
        assert_ne!(used.get_program(), own.as_os_str(), "a link to nothing");

        for (script, plan, wanted) in [
            ("6-b.sh", "5-a.sh:true\n6-b.sh:false\n", Ok(true)),
            ("6-b.sh", "5-a.sh:true\r\n", Ok(false)),
            ("6-b.sh", "", Err("plan is empty")),
            ("6-b.sh", "6-b\n", Err("invalid or duplicate")),
            ("6-b.sh", "6-b.sh:maybe\n", Err("invalid or duplicate")),
            ("6-b.sh", "6-b.sh:true:true\n", Err("invalid or duplicate")),
            ("6-b.sh", "../6-b.sh:true\n", Err("invalid or duplicate")),
            ("6-b.sh", ".sh:true\n", Err("invalid or duplicate")),
            ("6-b.sh", "6-b.sh:true\n\n", Err("invalid or duplicate")),
            (
                "6-b.sh",
                "6-b.sh:true\n6-b.sh:false\n",
                Err("invalid or duplicate"),
            ),
            ("", "6-b.sh:true\n", Err("phase_script is invalid")),
        ] {
            match (planned(script, plan), wanted) {
                (Ok(got), Ok(wanted)) => assert_eq!(got, wanted, "{plan:?}"),
                (Err(got), Err(wanted)) => {
                    assert!(got.to_string().contains(wanted), "{plan:?}: {got}");
                }
                (got, _) => panic!("{plan:?}: {got:?}"),
            }
        }

        // A run that is not there matters only to a profile which installs the Portal.
        let top = tempfile::tempdir().unwrap();
        let gecko: toml::Value =
            toml::from_str("[desktop.portal.gecko]\nphase_script = \"6-b.sh\"").unwrap();
        for (name, plan, wanted) in [
            ("plan", "5-a.sh:true\n", None),
            ("plan", "6-b.sh:true\n", Some("invalid Portal artifact")),
            (
                "absent",
                "",
                Some("cannot read the native build phase plan"),
            ),
        ] {
            write(&top.path().join("plan"), plan.as_bytes()).unwrap();
            let (run, list) = (top.path().join("run"), top.path().join(name));
            let why = verify_image_context(top.path(), &gecko, &run, &list).err();
            let why = why.map(|e| e.to_string());
            assert_eq!(why.is_some(), wanted.is_some(), "{plan:?}: {why:?}");
            assert!(why.unwrap_or_default().contains(wanted.unwrap_or("")));
        }

        let versions = Versions::from([("firefox_version".into(), "158.0".into())]);
        let mut filled = BTreeSet::new();
        let mut on = |raw: &[u8]| fill("f", raw.to_vec(), &versions, &mut filled);
        assert_eq!(on(b"v=@BUILD:firefox_version@").unwrap(), b"v=158.0");
        assert_eq!(on(b"\0@BUILD:other@").unwrap(), b"\0@BUILD:other@");
        let missing = on(b"@BUILD:other@").unwrap_err().to_string();
        assert!(missing.contains("f needs @BUILD:other@"), "{missing}");
        assert!(on(b"@MIOS:colors.bg@").is_err());
        assert_eq!(filled.len(), 1);

        let mut pairs = Vec::new();
        pax(b"11 path=\xc3\xa9\n", &mut pairs).unwrap();
        assert_eq!(pairs, [("path".to_owned(), "\u{e9}".to_owned())]);
        for bad in [
            "8 a=bcd", "99 a=b\n", "0 a=b\n", "1 a=b\n", "x a=b\n", " \n", "a",
        ] {
            assert!(pax(bad.as_bytes(), &mut pairs).is_err(), "{bad}");
        }

        // The sums are of the pixels Pillow made.
        let pixel = |x: usize, y: usize| {
            [x * 37 + y * 11, x * x + y * 5, x * y, x * 53 + y * 29].map(|v| (v % 256) as u8)
        };
        let pixels = (0..30).flat_map(|y| (0..40).flat_map(move |x| pixel(x, y)));
        let image = (40, 30, pixels.collect());
        for (width, height, sum) in [
            (
                16,
                16,
                "3126ab86f0f781ffebcdb7f78015c1a463356904a5793579fa53b0e4f877b22d",
            ),
            (
                64,
                48,
                "7e259339b293b108d08edaa85618702486673aa37ad41db181228672cb08e7a9",
            ),
        ] {
            let resized = resize(&image, width, height);
            assert_eq!(hash(resized.2.as_slice()).unwrap(), sum, "{width}");
            let again = decode(&encode(&resized).unwrap()).unwrap();
            assert!(again == resized, "{width}");
        }
        let mut broken = encode(&image).unwrap();
        let at = broken.len() - 20;
        broken[at] ^= 1;
        assert!(decode(&broken).is_err());
    }

    #[test]
    fn installs_and_runs_that_differ_are_refused() {
        let top = tempfile::tempdir().unwrap();
        let (run, dest) = (top.path().join("run"), top.path().join("firefox"));
        let deep = dest.join(format!("{}/{}", "d".repeat(90), "n".repeat(120)));
        write(&dest.join("firefox"), b"program").unwrap();
        write(&deep, b"deep").unwrap();
        symlink("firefox", dest.join("link")).unwrap();
        write(&run.join("install-overlay/policies.json"), b"{}").unwrap();
        let ball = run.join("fx.tar.gz");
        let (to, from) = (ball.to_str().unwrap(), top.path().to_str().unwrap());
        let made = support::run(&["tar", "-czf", to, "-C", from, "firefox"], None, None).unwrap();
        assert_eq!(made.code, 0);
        let manifest = format!(
            r#"{{"package":{{"file":"fx.tar.gz","sha256":"{}","executable":"firefox/firefox"}}}}"#,
            sha256(&ball).unwrap()
        );
        write(&run.join("manifest.json"), manifest.as_bytes()).unwrap();
        write(&dest.join("policies.json"), b"{}").unwrap();
        symlink("firefox", dest.join("mios-portal")).unwrap();
        let check = || verify_install(&run, &dest, "mios-portal", false);
        check().unwrap();
        write(&deep, b"DEEP").unwrap();
        write(&dest.join("stray"), b"").unwrap();
        write(&dest.join("policies.json"), b"[]").unwrap();
        let refused = check().unwrap_err().to_string();
        assert!(refused.starts_with("3 difference(s)"), "{refused}");
        let cut = fs::read(&ball).unwrap();
        write(&ball, &cut[..cut.len() - 1]).unwrap();
        assert!(check().unwrap_err().to_string().contains("sha256"));

        let run = top.path().join("weak");
        write(&run.join("stage.json"), b"{}").unwrap();
        write(&run.join("p"), b"package").unwrap();
        symlink("p", run.join("linked")).unwrap();
        fs::create_dir(run.join("install-overlay")).unwrap();
        let refused = |name: &str, sum: &str, metrics: &str| {
            let manifest = format!(
                r#"{{"package":{{"file":"{name}","sha256":"{sum}","executable":"f/f"}},"resolved":{{"firefox":"1"}}}}"#
            );
            write(&run.join("manifest.json"), manifest.as_bytes()).unwrap();
            write(&run.join("metrics.json"), metrics.as_bytes()).unwrap();
            verify_run(&run, &run).unwrap_err().to_string()
        };
        let good = r#"{"exit":0,"product":"staged:x","smoke":"0"}"#;
        let sum = "0".repeat(64);
        for weak in [
            r#"{"exit":1,"product":"staged:x","smoke":0}"#,
            r#"{"exit":false,"product":"staged:x","smoke":0}"#,
            r#"{"exit":0,"product":"built","smoke":0}"#,
            r#"{"exit":0,"product":"staged:x","smoke":1}"#,
        ] {
            let why = refused("p", &sum, weak);
            assert!(why.contains("metrics require"), "{weak}: {why}");
        }
        for (name, sum, wanted) in [
            ("", &*sum, "unsafe"),
            ("..", &sum, "unsafe"),
            ("a/p", &sum, "unsafe"),
            ("a b", &sum, "unsafe"),
            ("a\\u001cb", &sum, "unsafe"),
            ("p", "00", "unsafe"),
            ("p", &sum, "p sha256 mismatch"),
            ("linked", &sum, "regular"),
        ] {
            let why = refused(name, sum, good);
            assert!(why.contains(wanted), "{name:?} {sum}: {why}");
        }
        symlink("/etc", run.join("install-overlay/out")).unwrap();
        assert!(refused("p", &sum, good).contains("unsafe artifact overlay entry"));
    }
}
