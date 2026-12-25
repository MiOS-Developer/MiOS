// AI-hint: Above a storage usage threshold, removes podman images that nothing uses and a registry can give back, oldest first.
// AI-related: usr/libexec/mios/storage/container_gc.py, usr/lib/systemd/system/mios-container-gc.service
use crate::support::{float_repr, quiet_pipe, run, Json};
use std::{
    collections::HashSet,
    ffi::CString,
    fs, io,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("container_gc.py", main)];

const STORAGE: &str = "/var/lib/containers/storage";
/// A stopped service's image has no container, only its unit's Image= line.
const UNIT_DIRS: [&str; 3] = [
    "/etc/containers/systemd",
    "/run/containers/systemd",
    "/usr/share/containers/systemd",
];
/// Where Python's splitlines ends a line, so an odd file protects the same images.
const LINE_ENDS: [char; 10] = [
    '\n', '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}',
];
const USAGE: &str = "usage: container_gc.py [-h] [--scan] [--plan] [--prune]
                       [--threshold THRESHOLD] [--mock] [--json]
";
const HELP: &str = "
MiOS Container Storage LRU Garbage Collector

options:
  -h, --help            show this help message and exit
  --scan                List container images and storage usage
  --plan                Calculate LRU prune plan
  --prune               Execute LRU prune of unreferenced images
  --threshold THRESHOLD
                        Storage trigger watermark percentage
  --mock                Run with deterministic mock fixtures
  --json                Output in structured JSON
";
const FLAGS: [&str; 7] = [
    "--help",
    "--scan",
    "--plan",
    "--prune",
    "--threshold",
    "--mock",
    "--json",
];

#[derive(Debug, Default, PartialEq)]
struct Options {
    plan: bool,
    prune: bool,
    threshold: f64,
    mock: bool,
    json: bool,
}

/// Unique prefixes of a flag are accepted, as argparse does. Ok(None) asks for the help text.
fn parse(args: &[String]) -> Result<Option<Options>, String> {
    let mut options = Options {
        threshold: 85.0,
        ..Options::default()
    };
    let mut unknown = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            unknown.push(arg.as_str());
            unknown.extend(args.by_ref().map(String::as_str));
            break;
        }
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(name, value)| (name, Some(value)));
        let matches: Vec<&str> = FLAGS
            .into_iter()
            .filter(|flag| name.starts_with("--") && flag.starts_with(name))
            .collect();
        let flag = match matches[..] {
            _ if name == "-h" => "--help",
            [] => {
                unknown.push(arg.as_str());
                continue;
            }
            [flag] => flag,
            _ => {
                let could = matches.join(", ");
                return Err(format!("ambiguous option: {arg} could match {could}"));
            }
        };
        if flag == "--threshold" {
            let text = inline
                .or_else(|| {
                    let next = args.next()?.as_str();
                    let number = |rest: &str| {
                        rest.is_empty()
                            || rest.ends_with(|c: char| c.is_ascii_digit())
                                && rest.chars().all(|c| c.is_ascii_digit() || c == '.')
                                && rest.parse::<f64>().is_ok()
                    };
                    next.strip_prefix('-').is_none_or(number).then_some(next)
                })
                .ok_or("argument --threshold: expected one argument")?;
            options.threshold = text
                .trim()
                .parse()
                .map_err(|_| format!("argument --threshold: invalid float value: '{text}'"))?;
            continue;
        }
        if let Some(value) = inline {
            let flag = if flag == "--help" { "-h/--help" } else { flag };
            return Err(format!(
                "argument {flag}: ignored explicit argument '{value}'"
            ));
        }
        match flag {
            "--help" => return Ok(None),
            "--plan" => options.plan = true,
            "--prune" => options.prune = true,
            "--mock" => options.mock = true,
            "--json" => options.json = true,
            _ => {}
        }
    }
    if unknown.is_empty() {
        Ok(Some(options))
    } else {
        Err(format!("unrecognized arguments: {}", unknown.join(" ")))
    }
}

struct Image {
    id: String,
    repository: String,
    tag: String,
    size_mb: f64,
    created_at: f64,
    last_used: f64,
    pinned: bool,
    in_use: bool,
    digests: Vec<String>,
}

/// What holds an image in place besides a "mios" name.
#[derive(Default)]
struct Kept {
    /// Image IDs of every container, stopped and external ones included.
    ids: HashSet<String>,
    /// Image names in container units.
    names: HashSet<String>,
}

impl Image {
    /// One row of `podman images --format json`; None when a field has an unusable type.
    fn from_podman(row: &Json, now: f64, kept: &Kept) -> Option<Image> {
        let Json::Dict(_) = row else { return None };
        let number = |key, default| match row.get(key) {
            None => Some(default),
            Some(Json::Int(value)) => Some(*value as f64),
            Some(Json::Float(value)) => Some(*value),
            Some(_) => None,
        };
        let texts = |key| match row.get(key) {
            None | Some(Json::Null) => Some(Vec::new()),
            Some(Json::List(rows)) => rows.iter().map(Json::as_str).collect(),
            Some(_) => None,
        };
        let names: Vec<&str> = texts("Names")?;
        let name = names.first().copied().unwrap_or("<none>");
        let id = row.get("Id").map_or(Some(""), Json::as_str)?;
        let mut parts = name.split(':');
        let repository = parts.next().unwrap_or_default().to_owned();
        let created = number("Created", now)?;
        Some(Image {
            id: id.to_owned(),
            tag: parts.next().unwrap_or("latest").to_owned(),
            size_mb: round2(number("Size", 0.0)? / 1_048_576.0),
            created_at: created,
            last_used: created,
            pinned: repository.contains("mios"),
            in_use: kept.ids.contains(id)
                || names
                    .iter()
                    .any(|name| kept.names.contains(*name) || name.starts_with("localhost/")),
            digests: texts("RepoDigests")?
                .into_iter()
                .map(String::from)
                .collect(),
            repository,
        })
    }

    fn json(&self) -> Json {
        dict([
            ("image_id", Json::Str(self.id.clone())),
            ("repository", Json::Str(self.repository.clone())),
            ("tag", Json::Str(self.tag.clone())),
            ("size_mb", Json::Float(self.size_mb)),
            ("created_at", Json::Float(self.created_at)),
            ("last_used", Json::Float(self.last_used)),
            ("is_pinned", Json::Bool(self.pinned)),
            ("in_use", Json::Bool(self.in_use)),
            (
                "digests",
                Json::List(self.digests.iter().cloned().map(Json::Str).collect()),
            ),
        ])
    }
}

fn dict<'a>(rows: impl IntoIterator<Item = (&'a str, Json)>) -> Json {
    Json::Dict(
        rows.into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

fn count(rows: usize) -> Json {
    Json::Int(rows as i64)
}

/// Python's round(value, 2): the exact binary value, correctly rounded.
fn round2(value: f64) -> f64 {
    format!("{value:.2}").parse().unwrap_or(value)
}

fn mock_images(now: f64) -> Vec<Image> {
    [
        (
            "sha256:111111111111",
            "ghcr.io/mios-developer/mios",
            "latest",
            4500.0,
            5.0,
            1.0 / 24.0,
            true,
        ),
        (
            "sha256:222222222222",
            "docker.io/library/postgres",
            "16-alpine",
            280.0,
            20.0,
            2.0,
            true,
        ),
        (
            "sha256:333333333333",
            "docker.io/library/alpine",
            "3.18",
            7.5,
            45.0,
            30.0,
            false,
        ),
        (
            "sha256:444444444444",
            "docker.io/library/node",
            "18-slim",
            185.0,
            15.0,
            10.0,
            false,
        ),
    ]
    .map(|(id, repository, tag, size_mb, age, idle, kept)| Image {
        id: id.into(),
        repository: repository.into(),
        tag: tag.into(),
        size_mb,
        created_at: now - 86400.0 * age,
        last_used: now - 86400.0 * idle,
        pinned: kept,
        in_use: kept,
        digests: Vec::new(),
    })
    .into()
}

/// Rows up to the first unusable one; nothing when podman fails or prints no JSON list.
fn parse_images(text: &str, now: f64, kept: &Kept) -> Vec<Image> {
    match Json::parse(text) {
        Ok(Json::List(rows)) => rows
            .iter()
            .map_while(|row| Image::from_podman(row, now, kept))
            .collect(),
        _ => Vec::new(),
    }
}

/// stdout of a podman call that succeeded.
fn podman(args: &[&str]) -> Option<String> {
    let done = Command::new("podman")
        .args(args)
        .stdin(Stdio::inherit())
        .output()
        .ok()?;
    if !done.status.success() {
        return None;
    }
    String::from_utf8(done.stdout).ok()
}

/// Image IDs of the containers `podman ps` lists; None when one row does not say.
fn container_image_ids(text: &str) -> Option<HashSet<String>> {
    match Json::parse(text).ok()? {
        Json::Null => Some(HashSet::new()),
        Json::List(rows) => rows
            .iter()
            .map(|row| Some(row.get("ImageID")?.as_str()?.to_owned()))
            .collect(),
        _ => None,
    }
}

/// Every image a container, image or volume unit or its drop-ins name. Before a prune an unreadable
/// directory is an error, because the images it names could not be protected; a report leaves it out.
fn unit_images(dirs: &[&Path], prune: bool) -> io::Result<HashSet<String>> {
    let mut images = HashSet::new();
    let mut pending: Vec<_> = dirs.iter().map(|dir| dir.to_path_buf()).collect();
    while let Some(dir) = pending.pop() {
        let at = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", dir.display()));
        let entries = match fs::read_dir(&dir) {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue
            }
            Err(e) if !prune && e.kind() == io::ErrorKind::PermissionDenied => {
                eprintln!("container_gc.py: left out: {}", at(e));
                continue;
            }
            entries => entries.map_err(at)?,
        };
        for entry in entries {
            let entry = entry.map_err(at)?;
            let path = entry.path();
            if entry.file_type().map_err(at)?.is_dir() {
                pending.push(path);
                continue;
            }
            let unit = path.extension().is_some_and(|suffix| {
                ["container", "image", "volume", "conf"].contains(&suffix.to_str().unwrap_or(""))
            });
            if !unit {
                continue;
            }
            let at = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", path.display()));
            match fs::metadata(&path) {
                Ok(meta) if meta.is_file() => {}
                // A link to nothing names no image; any other failure could hide one.
                Err(e)
                    if !matches!(
                        e.raw_os_error(),
                        Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP)
                    ) =>
                {
                    return Err(at(e))
                }
                _ => continue,
            }
            let text = fs::read(&path).map_err(at)?;
            for line in String::from_utf8_lossy(&text).split(LINE_ENDS) {
                if let Some((key, value)) = line.split_once('=') {
                    let blank = |c: char| c.is_whitespace() || c == '\u{1f}';
                    let value = value.trim_matches(blank);
                    if key.trim_matches(blank) == "Image" && !value.is_empty() {
                        images.insert(value.to_owned());
                    }
                }
            }
        }
    }
    Ok(images)
}

/// Where this exact content may be pulled from; a localhost/ digest was only ever built here.
fn sources(image: &Image) -> impl Iterator<Item = String> + '_ {
    let remote = image
        .digests
        .iter()
        .filter(|d| !d.starts_with("localhost/"));
    remote.map(|digest| format!("docker://{digest}"))
}

/// Whether a registry still serves this exact content, so the image can be pulled again.
fn registry_holds(image: &Image) -> bool {
    sources(image).any(|source| {
        run(
            &["skopeo", "inspect", "--raw", &source],
            Some(b""),
            Some(Duration::from_secs(60)),
        )
        .is_ok_and(|done| done.code == 0 && !done.timed_out)
    })
}

/// Without --force podman itself refuses an image a container has started using since.
fn remove(image: &Image) -> bool {
    registry_holds(image) && podman(&["rmi", &image.id]).is_some()
}

/// No images when podman cannot say which ones containers use.
fn list_images(mock: bool, prune: bool) -> io::Result<Vec<Image>> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |age| age.as_secs_f64());
    if mock {
        return Ok(mock_images(now));
    }
    let listed = podman(&[
        "ps",
        "--all",
        "--external",
        "--no-trunc",
        "--format",
        "json",
    ]);
    let Some(ids) = listed.and_then(|text| container_image_ids(&text)) else {
        return Ok(Vec::new());
    };
    let names = unit_images(&UNIT_DIRS.map(Path::new), prune)?;
    Ok(
        podman(&["images", "--format", "json"]).map_or_else(Vec::new, |text| {
            parse_images(&text, now, &Kept { ids, names })
        }),
    )
}

/// Percent of the storage filesystem in use; 50 when it cannot be measured.
fn usage_pct(mock: bool) -> f64 {
    if mock {
        return 88.5;
    }
    let measure = || {
        let path = if Path::new(STORAGE).exists() {
            STORAGE
        } else {
            "/"
        };
        let path = CString::new(path).ok()?;
        // SAFETY: statvfs is plain data, and both pointers are valid for the call.
        let (stat, code) = unsafe {
            let mut stat: libc::statvfs = std::mem::zeroed();
            let code = libc::statvfs(path.as_ptr(), &mut stat);
            (stat, code)
        };
        (code == 0 && stat.f_blocks > 0)
            .then(|| round2((stat.f_blocks - stat.f_bfree) as f64 / stat.f_blocks as f64 * 100.0))
    };
    measure().unwrap_or(50.0)
}

/// Images neither pinned nor in use, least recently used first.
fn unreferenced(images: &[Image]) -> Vec<&Image> {
    let mut rows: Vec<_> = images.iter().filter(|i| !i.pinned && !i.in_use).collect();
    rows.sort_by(|a, b| a.last_used.total_cmp(&b.last_used));
    rows
}

fn total_mb(images: &[&Image]) -> f64 {
    round2(images.iter().fold(0.0, |sum, image| sum + image.size_mb))
}

fn report(options: &Options) -> io::Result<String> {
    let images = list_images(options.mock, options.prune && !options.plan)?;
    let usage = usage_pct(options.mock);
    let loose = unreferenced(&images);
    let targets: &[&Image] = if usage >= options.threshold {
        &loose
    } else {
        &[]
    };
    let percent = float_repr(usage);
    let (action, text, body) = if options.plan {
        let reclaimable = total_mb(targets);
        let text = format!(
            "Plan: {} targets ({}MB reclaimable) at {percent}% usage.",
            targets.len(),
            float_repr(reclaimable)
        );
        let plan = dict([
            ("total_images", count(images.len())),
            ("unreferenced_images", count(loose.len())),
            ("prune_targets_count", count(targets.len())),
            ("reclaimable_mb", Json::Float(reclaimable)),
            ("current_usage_pct", Json::Float(usage)),
            ("threshold_pct", Json::Float(options.threshold)),
            (
                "prune_targets",
                Json::List(targets.iter().map(|i| i.json()).collect()),
            ),
        ]);
        ("plan", text, vec![("plan", plan)])
    } else if options.prune {
        let mut pruned = targets.to_vec();
        pruned.retain(|image| options.mock || remove(image));
        let reclaimed = total_mb(&pruned);
        let text = format!(
            "Successfully pruned {} image(s), reclaiming {}MB.",
            pruned.len(),
            float_repr(reclaimed)
        );
        let body = vec![
            ("images_pruned", count(pruned.len())),
            ("reclaimed_mb", Json::Float(reclaimed)),
        ];
        ("prune", text, body)
    } else {
        let mut text = format!("Storage usage: {percent}% across {} images.", images.len());
        for image in &images {
            let state = match (image.pinned, image.in_use) {
                (true, _) => "PINNED",
                (_, true) => "IN_USE",
                _ => "DANGLING",
            };
            let (name, tag, size) = (&image.repository, &image.tag, float_repr(image.size_mb));
            text += &format!("\n  - {name}:{tag} ({size}MB) [{state}]");
        }
        let body = vec![
            ("storage_usage_pct", Json::Float(usage)),
            ("images_count", count(images.len())),
            (
                "images",
                Json::List(images.iter().map(Image::json).collect()),
            ),
        ];
        ("scan", text, body)
    };
    if !options.json {
        return Ok(format!("[container-gc] {text}"));
    }
    let mut rows = vec![
        ("status", Json::Str("success".into())),
        ("action", Json::Str(action.into())),
    ];
    rows.extend(body);
    rows.push(("mock", Json::Bool(options.mock)));
    Ok(dict(rows).pretty(2, false, true))
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    match parse(args) {
        Ok(Some(options)) => match report(&options) {
            Ok(text) => println!("{text}"),
            Err(why) => {
                eprintln!("container_gc.py: {why}");
                return 1;
            }
        },
        Ok(None) => print!("{USAGE}{HELP}"),
        Err(why) => {
            eprintln!("{USAGE}container_gc.py: error: {why}");
            return 2;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn only_images_nothing_uses_and_a_registry_holds_may_go() {
        let root = tempfile::tempdir().unwrap();
        let units = root.path();
        fs::create_dir(units.join("web.container.d")).unwrap();
        for (file, text) in [
            ("idle.container", "[Container]\nImage=quay.io/a/stopped:1\n"),
            (
                "web.container.d/10.conf",
                "[Container]\rImage = quay.io/a/dropin:1\r\n",
            ),
            ("notes.txt", "Image=quay.io/a/free:1\n"),
        ] {
            fs::write(units.join(file), text).unwrap();
        }
        for target in ["absent", "loop.container"] {
            symlink(target, units.join("loop.container")).unwrap();
            assert_eq!(unit_images(&[units], true).unwrap().len(), 2, "{target}");
            fs::remove_file(units.join("loop.container")).unwrap();
        }
        symlink("x".repeat(300), units.join("unknown.container")).unwrap();
        assert!(unit_images(&[units], true).is_err());
        fs::remove_file(units.join("unknown.container")).unwrap();
        let kept = Kept {
            ids: container_image_ids(r#"[{"ImageID":"running"}]"#).unwrap(),
            names: unit_images(&[units, &units.join("absent")], true).unwrap(),
        };
        // Reading stops at the broken row, so "after" is not seen.
        let images = parse_images(
            r#"[{"Id":"new","Names":["docker.io/library/node:18"],"Size":193986560,"Created":1700000300},
                {"Id":"old","Names":null,"Size":1234567,"Created":1700000100},
                {"Id":"port","Names":["localhost:5000/mios:1"],"Created":1700000400},
                {"Id":"pin","Names":["ghcr.io/x/mios:latest"],"Size":1,"Created":1.5},
                {"Id":"free","Names":["quay.io/a/free:1"]},
                {"Id":"running","Names":["quay.io/a/running:1"]},
                {"Id":"stopped","Names":["quay.io/a/stopped:1"]},
                {"Id":"dropin","Names":["quay.io/a/dropin:1"]},
                {"Id":"local","Names":["localhost/tool:latest"]},
                {"Id":"aliased","Names":["quay.io/a/aliased:1","localhost/alias:1"]},
                {"Id":"nodigest"},
                {"Id":"digests","RepoDigests":["localhost/a@sha256:1","quay.io/a@sha256:2"]},
                {"Id":"broken","Size":null},
                {"Id":"after"}]"#,
            0.0,
            &kept,
        );
        assert_eq!(images.len(), 12);
        let seen: Vec<_> = images[..4]
            .iter()
            .map(|i| (i.repository.as_str(), i.tag.as_str(), i.size_mb, i.pinned))
            .collect();
        assert_eq!(
            seen,
            [
                ("docker.io/library/node", "18", 185.0, false),
                ("<none>", "latest", 1.18, false),
                ("localhost", "5000/mios", 0.0, false),
                ("ghcr.io/x/mios", "latest", 0.0, true),
            ]
        );
        let loose = unreferenced(&images);
        let loose: Vec<_> = loose.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(loose, ["free", "nodigest", "digests", "old", "new", "port"]);
        let from: Vec<_> = images.iter().flat_map(sources).collect();
        assert_eq!(from, ["docker://quay.io/a@sha256:2"]);

        for text in ["nope", "null"] {
            assert!(parse_images(text, 0.0, &kept).is_empty(), "{text}");
        }
        assert_eq!(container_image_ids("null"), Some(HashSet::new()));
        for text in ["", "nope", "{}", r#"[{"Image":"x"}]"#, r#"["x"]"#] {
            assert_eq!(container_image_ids(text), None, "{text}");
        }
    }

    #[test]
    fn arguments_and_mock_reports_match_the_python() {
        let options = |line: &str| parse(&line.split(' ').map(String::from).collect::<Vec<_>>());
        assert_eq!(options("--pl --th -5").unwrap().unwrap().threshold, -5.0);
        assert_eq!(options("--bad -h"), Ok(None));
        for (line, why) in [
            ("--p", "ambiguous option: --p could match --plan, --prune"),
            (
                "--threshold --json",
                "argument --threshold: expected one argument",
            ),
            (
                "--threshold x",
                "argument --threshold: invalid float value: 'x'",
            ),
            ("--json=1", "argument --json: ignored explicit argument '1'"),
            ("-h=1", "argument -h/--help: ignored explicit argument '1'"),
            (
                "--threshold -5.",
                "argument --threshold: expected one argument",
            ),
            ("--mock -- x", "unrecognized arguments: -- x"),
        ] {
            assert_eq!(options(line), Err(why.to_owned()), "{line}");
        }

        let images = mock_images(0.0);
        let names = |images: &[&Image]| -> Vec<String> {
            images
                .iter()
                .map(|image| image.repository.clone())
                .collect()
        };
        let pinned: Vec<_> = images.iter().filter(|image| image.pinned).collect();
        assert_eq!((images.len(), pinned.len()), (4, 2));
        assert!(names(&pinned).contains(&"ghcr.io/mios-developer/mios".into()));
        // The least recently used goes first.
        assert_eq!(
            names(&unreferenced(&images)),
            ["docker.io/library/alpine", "docker.io/library/node"]
        );

        let text = |line| report(&options(line).unwrap().unwrap()).unwrap();
        for (line, expected) in [
            (
                "--mock --plan --prune",
                "[container-gc] Plan: 2 targets (192.5MB reclaimable) at 88.5% usage.",
            ),
            (
                "--mock --plan --threshold 95",
                "[container-gc] Plan: 0 targets (0.0MB reclaimable) at 88.5% usage.",
            ),
            (
                "--mock --prune --threshold 95",
                "[container-gc] Successfully pruned 0 image(s), reclaiming 0.0MB.",
            ),
            (
                "--mock --prune --json",
                "{\n  \"status\": \"success\",\n  \"action\": \"prune\",\n  \"images_pruned\": 2,\n  \"reclaimed_mb\": 192.5,\n  \"mock\": true\n}",
            ),
        ] {
            assert_eq!(text(line), expected, "{line}");
        }
        assert!(
            text("--mock").ends_with("\n  - docker.io/library/node:18-slim (185.0MB) [DANGLING]")
        );
    }
}
