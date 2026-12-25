// AI-hint: Build steps for the Hermes agent and the package list.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_build_step.rs, automation/72-hermes-agent.sh, automation/90-generate-sbom.sh
use super::Step;
use crate::port::mios_web_extract::scan;
use crate::support::{self, Json, Outcome};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub const STEPS: &[Step] = &[
    ("dashboard-builder", |args| finish(dashboard_builder(args))),
    ("dashboard-install", |args| finish(dashboard_install(args))),
    ("dashboard-unpack", |args| finish(dashboard_unpack(args))),
    ("python-lock", |args| finish(python_lock(args))),
    ("unit-environment", |args| finish(unit_environment(args))),
];

const RECEIPT: &str = "mios-dashboard-artifact.json";
/// The backend and lock files a dashboard build belongs to.
const INPUTS: [&str; 4] = [
    "hermes_cli/main.py",
    "hermes_cli/web_server.py",
    "web/package.json",
    "package-lock.json",
];

fn finish(result: Outcome<()>) -> i32 {
    result.map_or_else(
        |why| {
            eprintln!("{why}");
            1
        },
        |()| 0,
    )
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn read(path: &Path) -> Outcome<Vec<u8>> {
    Ok(fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?)
}

fn dict(rows: impl IntoIterator<Item = (&'static str, Json)>) -> Json {
    Json::Dict(rows.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

/// UNIT NAME: every value the unit gives the variable; [units] as JSON on stdin.
fn unit_environment(args: &[String]) -> Outcome<()> {
    let [unit, name] = args else {
        return Err("usage: unit-environment UNIT NAME < units.json".into());
    };
    let units = Json::parse(&io::read_to_string(io::stdin())?)?;
    let Some(Json::Dict(service)) = units.get(unit).and_then(|unit| unit.get("Service")) else {
        return Err(format!("{unit} has no [Service] settings").into());
    };
    let named = |key: &str| key == "Environment" || key.starts_with("Environment#");
    for (_, value) in service.iter().filter(|row| named(&row.0)) {
        let one = std::slice::from_ref(value);
        for item in if let Json::List(items) = value {
            items
        } else {
            one
        } {
            let set = item.as_str().ok_or("an Environment entry is not text")?;
            if let Some((_, value)) = set.split_once('=').filter(|set| set.0 == name) {
                println!("{value}");
            }
        }
    }
    Ok(())
}

/// MARKER: only the named dev container or an image bake may run npm.
fn dashboard_builder(args: &[String]) -> Outcome<()> {
    let [marker] = args else {
        return Err("usage: dashboard-builder MARKER".into());
    };
    let marker = match Path::new(marker).is_file() {
        true => fs::read_to_string(marker)?,
        false => String::new(),
    };
    let value = |key: &str| {
        let mut rows = marker.lines().rev().filter_map(|line| line.split_once('='));
        let value = rows.find(|row| row.0 == key).map_or("", |row| row.1);
        value.trim().trim_matches(['"', '\''])
    };
    let (name, engine) = (value("name"), value("engine"));
    let safe = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
    let dev = name == "podman-MiOS-DEV" || name.starts_with("podman-MiOS-DEV-");
    let bake = name.ends_with("-working-container");
    if name.chars().all(safe)
        && (engine.starts_with("podman-") && dev || engine.starts_with("buildah-") && bake)
    {
        return Ok(());
    }
    Err("Hermes dashboard build requires the actual MiOS-DEV container or its image bake; refusing live npm".into())
}

/// Every folder and file below `top`; a link or a device is refused.
fn walk(top: &Path, found: &mut Vec<(PathBuf, bool)>) -> Outcome<()> {
    for entry in fs::read_dir(top)? {
        let (path, kind) = entry.and_then(|e| Ok((e.path(), e.file_type()?)))?;
        if kind.is_symlink() {
            return Err("Hermes dashboard artifact contains a symlink".into());
        } else if kind.is_dir() {
            walk(&path, found)?;
        } else if !kind.is_file() {
            return Err("Hermes dashboard artifact contains a special file".into());
        }
        found.push((path, kind.is_dir()));
    }
    found.sort();
    Ok(())
}

/// Each file's size and digest by its path below `top`, as the receipt lists them.
fn assets(top: &Path) -> Outcome<Vec<(String, Json)>> {
    let mut found = Vec::new();
    walk(top, &mut found)?;
    let mut rows = Vec::new();
    for (path, _) in found.iter().filter(|row| !row.1) {
        let bytes = read(path)?;
        let name = path.strip_prefix(top)?.to_str();
        let name = name.ok_or("Hermes dashboard artifact has a file name that is not text")?;
        let size = Json::Int(bytes.len() as i64);
        let row = dict([("bytes", size), ("sha256", text(&sha256(&bytes)))]);
        rows.push((name.into(), row));
    }
    Ok(rows)
}

fn inputs(source: &Path) -> Outcome<Json> {
    let mut rows = Vec::new();
    for name in INPUTS {
        rows.push((name, text(&sha256(&read(&source.join(name))?))));
    }
    Ok(dict(rows))
}

/// The page must load compiled scripts, and everything it loads must be in `built`.
fn check_page(built: &Path) -> Outcome<()> {
    let filled = |path: &Path| fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0);
    let index = built.join("index.html");
    if !filled(&index) {
        return Err("Hermes dashboard artifact has no nonempty index.html".into());
    }
    let page = scan(&fs::read_to_string(index)?);
    if !page.assets.iter().any(|asset| asset.0) {
        return Err(
            "Hermes dashboard artifact has no compiled script; API-only stubs are not a SPA".into(),
        );
    }
    let elsewhere = Regex::new(r"^(//|[A-Za-z][A-Za-z0-9+.-]*:)")?;
    let mut compiled = false;
    for (script, to) in &page.assets {
        // What a browser drops from an address before it reads it.
        let to = to.replace(['\t', '\r', '\n'], "");
        let to = to.trim_start_matches(|c| c <= ' ');
        let path = to.split(['?', '#']).next().unwrap_or_default();
        let asset = built.join(path.trim_start_matches('/'));
        let outside = |real: PathBuf| !built.canonicalize().is_ok_and(|top| real.starts_with(top));
        if elsewhere.is_match(to)
            || path.split('/').any(|part| part == "..")
            || asset.canonicalize().is_ok_and(outside)
        {
            return Err(
                "Hermes dashboard artifact references an external or escaping asset".into(),
            );
        }
        if !filled(&asset) {
            return Err(format!("Hermes dashboard artifact is incomplete: {path}").into());
        }
        compiled |= *script && path.starts_with("/assets/") && path.ends_with(".js");
    }
    match compiled {
        true => Ok(()),
        false => Err("Hermes dashboard artifact has no compiled assets/*.js".into()),
    }
}

/// SOURCE BUILT DESTINATION: checks a built dashboard and swaps it in with a receipt; a refusal changes nothing.
fn dashboard_install(args: &[String]) -> Outcome<()> {
    let [source, built, destination] = args else {
        return Err("usage: dashboard-install SOURCE BUILT DESTINATION".into());
    };
    let (built, to) = (Path::new(built), Path::new(destination));
    check_page(built)?;
    let parent = to.parent().filter(|_| to.is_absolute() && !to.is_symlink());
    let parent =
        parent.ok_or("Hermes dashboard destination must be an absolute non-symlink directory")?;
    if to.exists() && !to.is_dir() {
        return Err("Hermes dashboard destination is not a directory".into());
    }
    let files = assets(built)?;
    let (count, sizes) = (files.len(), files.iter().map(|file| file.1.get("bytes")));
    let bytes: i64 = sizes
        .map(|size| if let Some(Json::Int(n)) = size { *n } else { 0 })
        .sum();
    let receipt = dict([
        ("schema", Json::Int(1)),
        ("source", text("installed persistent Hermes vendor tree")),
        ("source_inputs_sha256", inputs(Path::new(source))?),
        ("assets", Json::Dict(files)),
    ]);
    fs::create_dir_all(parent)?;
    let staged = tempfile::Builder::new()
        .prefix(".mios-hermes-dashboard-")
        .tempdir_in(parent)?;
    let staged = staged.path();
    let from = built.join(".").display().to_string();
    command(&[
        "cp",
        "-r",
        "--preserve=timestamps",
        "--",
        &from,
        &staged.display().to_string(),
    ])?;
    fs::write(staged.join(RECEIPT), receipt.pretty(2, false, true) + "\n")?;
    let mut found = vec![(staged.to_path_buf(), true)];
    walk(staged, &mut found)?;
    for (path, folder) in found {
        fs::set_permissions(
            path,
            fs::Permissions::from_mode(if folder { 0o755 } else { 0o644 }),
        )?;
    }
    let mut previous = staged.as_os_str().to_owned();
    previous.push(".previous");
    if to.exists() {
        fs::rename(to, &previous)?;
    }
    if let Err(why) = fs::rename(staged, to) {
        if Path::new(&previous).exists() {
            fs::rename(&previous, to)?;
        }
        return Err(why.into());
    }
    if Path::new(&previous).exists() {
        fs::remove_dir_all(&previous)?;
    }
    println!("Hermes dashboard installed: {count} files, {bytes} bytes");
    Ok(())
}

/// The output of a program that must succeed.
fn command(argv: &[&str]) -> Outcome<String> {
    let done = support::run(argv, None, None)?;
    if done.code != 0 {
        let why = String::from_utf8_lossy(&done.stderr);
        return Err(format!("{} failed: {}", argv[0], why.trim()).into());
    }
    Ok(String::from_utf8_lossy(&done.stdout).into_owned())
}

/// SOURCE ARCHIVE SHA256 FOLDER: unpacks a prebuilt dashboard whose digest, members and receipt all hold.
fn dashboard_unpack(args: &[String]) -> Outcome<()> {
    let [source, archive, expected, folder] = args else {
        return Err("usage: dashboard-unpack SOURCE ARCHIVE SHA256 FOLDER".into());
    };
    if sha256(&read(Path::new(archive))?) != *expected {
        return Err("Hermes dashboard prebuilt archive digest differs from SSOT".into());
    }
    let tar = [
        "tar",
        "--force-local",
        "--quoting-style=escape",
        "--numeric-owner",
        "-f",
        archive,
    ];
    let listed = command(&[&tar[..], &["-tv"]].concat())?;
    // Mode, owner, size, date, time, name; only plain files and folders match.
    let row = Regex::new(r"^[-d]\S* \S+ +(\d+) \S+ \S+ (.+)$")?;
    let (mut names, mut size) = (HashSet::new(), 0u64);
    for line in listed.lines() {
        let member = row.captures(line).map(|m| m.extract::<2>().1);
        let [bytes, name] =
            member.ok_or("Hermes dashboard prebuilt archive has an unsafe member")?;
        let name = name.trim_end_matches('/');
        if name.is_empty()
            || name.starts_with('/')
            || name.split('/').any(|part| part == "..")
            || !names.insert(name)
        {
            return Err("Hermes dashboard prebuilt archive has an unsafe member".into());
        }
        size = size.saturating_add(bytes.parse()?);
    }
    if names.len() > 4096 || size > 32 * 1024 * 1024 {
        return Err("Hermes dashboard prebuilt archive exceeds its bounded artifact size".into());
    }
    let unpack = [
        "-x",
        "--no-same-owner",
        "--no-same-permissions",
        "-C",
        folder,
    ];
    command(&[&tar[..], &unpack].concat())?;
    let folder = Path::new(folder);
    let receipt = folder.join(RECEIPT);
    let claimed = Json::parse(&String::from_utf8(read(&receipt)?)?)?;
    // The installer writes a fresh receipt, which must not list this one.
    fs::remove_file(&receipt)?;
    let table = |key: &str| -> BTreeMap<String, Json> {
        match claimed.get(key) {
            Some(Json::Dict(rows)) => rows.iter().cloned().collect(),
            _ => BTreeMap::new(),
        }
    };
    let (built_from, listed) = (table("source_inputs_sha256"), table("assets"));
    if claimed.get("schema") != Some(&Json::Int(1))
        || built_from.len() != INPUTS.len()
        || !INPUTS.iter().all(|name| built_from.contains_key(*name))
    {
        return Err(
            "Hermes dashboard prebuilt artifact has no complete paired-source receipt".into(),
        );
    }
    let installed = inputs(Path::new(source))?;
    if built_from
        .iter()
        .any(|(name, sha)| installed.get(name) != Some(sha))
    {
        return Err(
            "Hermes dashboard prebuilt artifact does not match the installed backend and lockfile"
                .into(),
        );
    }
    let files: BTreeMap<_, _> = assets(folder)?.into_iter().collect();
    if !files.keys().eq(listed.keys()) {
        return Err(
            "Hermes dashboard prebuilt artifact file inventory differs from its receipt".into(),
        );
    }
    let same = |key: &str| {
        files
            .iter()
            .all(|(name, file)| file.get(key) == listed[name].get(key))
    };
    let exact = |row: &Json| matches!(row, Json::Dict(rows) if rows.len() == 2);
    if !same("bytes") || !same("sha256") || !listed.values().all(exact) {
        return Err("Hermes dashboard prebuilt artifact asset differs from its receipt".into());
    }
    Ok(())
}

/// FOLDER LOCK COMPONENTS VERSION: a pip freeze on stdin becomes a pinned lock and its CycloneDX list.
fn python_lock(args: &[String]) -> Outcome<()> {
    let [folder, lock, components, version] = args else {
        return Err("usage: python-lock FOLDER LOCK COMPONENTS VERSION < freeze".into());
    };
    let frozen = io::read_to_string(io::stdin())?;
    let pin = Regex::new(r"^([A-Za-z0-9_.\-]+)==([^\s=;]+)$")?;
    let mut pins: Vec<&str> = frozen
        .lines()
        .map(str::trim)
        .filter(|line| pin.is_match(line))
        .collect();
    pins.sort_by_key(|pin| (pin.to_lowercase(), *pin));
    pins.dedup();
    if pins.is_empty() {
        return Err("python lock: venv resolved zero pinned packages".into());
    }
    let body = format!(
        "# Generated at build by automation/90-generate-sbom.sh; do not edit.\n{}\n",
        pins.join("\n")
    );
    let digest = sha256(body.as_bytes());
    fs::write(Path::new(folder).join(lock), &body)?;
    let library = |pin: &&str| {
        let (name, version) = pin.split_once("==").unwrap_or((pin, ""));
        let slug = name.to_lowercase().replace('_', "-");
        dict([
            ("type", text("library")),
            ("name", text(name)),
            ("version", text(version)),
            ("purl", text(&format!("pkg:pypi/{slug}@{version}"))),
        ])
    };
    let mios = [
        ("type", "application"),
        ("name", "mios"),
        ("version", version),
    ];
    let lock_digest = [("name", "mios:constraints.lock.sha256"), ("value", &digest)];
    let row =
        |rows: &[(&'static str, &str)]| dict(rows.iter().map(|(key, value)| (*key, text(value))));
    let list = dict([
        ("bomFormat", text("CycloneDX")),
        ("specVersion", text("1.5")),
        ("version", Json::Int(1)),
        (
            "metadata",
            dict([
                ("component", row(&mios)),
                ("properties", Json::List(vec![row(&lock_digest)])),
            ]),
        ),
        ("components", Json::List(pins.iter().map(library).collect())),
    ]);
    fs::write(
        Path::new(folder).join(components),
        list.pretty(2, false, true) + "\n",
    )?;
    println!("python lock: {} pins, sha256 {digest}", pins.len());
    Ok(())
}
