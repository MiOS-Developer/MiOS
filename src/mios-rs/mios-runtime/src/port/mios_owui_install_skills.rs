// AI-hint: Imports the canonical skill packages [owui.skills] names into Open WebUI through its skills API; an operator's own skills, grants and activation choices are never touched.
// AI-related: usr/share/mios/mios.toml [owui.skills], .agents/skills, usr/share/mios/hermes/skills, usr/libexec/mios/mios-hermes-firstboot
use crate::{
    shared::{mios_credentials, mios_owui_accounts},
    support::{at, quiet_pipe, Json, Outcome},
};
use mios_resolver::emit;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, Metadata, OpenOptions},
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Component, Path, PathBuf},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-owui-install-skills", main)];

const USAGE: &str =
    "usage: mios-owui-install-skills [-h] (--export | --plan | --apply) [--root ROOT]";
const HELP: &str = "
  --export     print the packages as Open WebUI's skill import JSON
  --plan       sign in, read only, and print what --apply would do
  --apply      create the missing packages and refresh the unmodified managed ones
  --root ROOT  FHS source root, for --export only";
const MANAGED: &str = "mios-canonical-skill";
const SOURCE: &str = "mios-source:";
const DIGEST: &str = "mios-package-sha256:";
const DESCRIPTION_DIGEST: &str = "mios-description-sha256:";
const EXPORT: &str = "/api/v1/skills/export";
const MAX_ANSWER: u64 = 8 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Export,
    Plan,
    Apply,
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let (mode, root) = match arguments(args) {
        Ok(Some(asked)) => asked,
        Ok(None) => {
            println!("{USAGE}\n{HELP}");
            return 0;
        }
        Err(why) => {
            eprintln!("{USAGE}\nmios-owui-install-skills: error: {why}");
            return 2;
        }
    };
    // A full disk below a redirected stdout is an error, not a panic.
    let shown = |text| Ok(writeln!(std::io::stdout(), "{text}")?);
    match install(mode, &root).and_then(shown) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("canonical skills refused: {error}");
            1
        }
    }
}

/// None when help was asked for.
fn arguments(args: &[String]) -> Result<Option<(Mode, String)>, String> {
    let (mut mode, mut root) = (None, "/".to_owned());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let asked = match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--export" => Mode::Export,
            "--plan" => Mode::Plan,
            "--apply" => Mode::Apply,
            "--root" => {
                root = args
                    .next()
                    .filter(|value| !value.starts_with('-'))
                    .ok_or("argument --root: expected one argument")?
                    .clone();
                continue;
            }
            other => match other.strip_prefix("--root=") {
                Some(value) => {
                    root = value.into();
                    continue;
                }
                None => return Err(format!("unrecognized arguments: {other}")),
            },
        };
        if mode.is_some_and(|earlier| earlier != asked) {
            return Err("only one of --export --plan --apply is allowed".into());
        }
        mode = Some(asked);
    }
    let mode = mode.ok_or("one of the arguments --export --plan --apply is required")?;
    Ok(Some((mode, root)))
}

/// Returns what to print.
fn install(mode: Mode, root: &str) -> Outcome<String> {
    // Root and services never take paths, catalogues or addresses from the lower-privileged operator tier.
    install_from(&mios_credentials::operator_load()?.data, mode, root)
}

fn install_from(data: &toml::Value, mode: Mode, root: &str) -> Outcome<String> {
    let Some(policy) = policy(data)? else {
        return Ok(r#"{"managed": false, "changes": []}"#.into());
    };
    let desired = packages(&policy, Path::new(root))?;
    if mode == Mode::Export {
        return Ok(Json::List(desired).pretty(2, false, false));
    }
    if Path::new(root) != Path::new("/") {
        return Err("alternate source roots are export-only".into());
    }
    let (base, session) = operator_session(data)?;
    let token = str_of(&session, "token")?;
    let api = |path: &str, payload: Option<&Json>| request(&base, path, token, payload);
    Ok(converge(&api, &session, &desired, mode == Mode::Apply)?.dumps(false, true))
}

/// [owui.skills]
#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct Policy {
    managed: bool,
    id_prefix: String,
    name_prefix: String,
    source_dirs: Vec<String>,
    catalog: Vec<String>,
    summary_characters: usize,
    max_files: usize,
    max_file_bytes: u64,
    max_package_bytes: u64,
}

/// None when MiOS does not manage the skills.
fn policy(data: &toml::Value) -> Outcome<Option<Policy>> {
    let Some(table) = at(data, "owui.skills") else {
        return Ok(None);
    };
    if table.get("managed").and_then(toml::Value::as_bool) == Some(false) {
        return Ok(None);
    }
    let policy: Policy = table
        .clone()
        .try_into()
        .map_err(|error| format!("owui.skills: {error}"))?;
    let unique = |rows: &[String]| {
        !rows.is_empty() && rows.iter().collect::<BTreeSet<_>>().len() == rows.len()
    };
    let slug = |text: &str| {
        !text.starts_with(['_', '-'])
            && !text.is_empty()
            && text
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
    };
    let absolute =
        |source: &String| source.starts_with('/') && source.split('/').all(|part| part != "..");
    let why = if !policy.managed {
        "managed must be boolean"
    } else if !slug(&policy.id_prefix) || policy.name_prefix.is_empty() {
        "id_prefix must be a safe slug and name_prefix is required"
    } else if !unique(&policy.source_dirs) || !policy.source_dirs.iter().all(absolute) {
        "source_dirs must list unique absolute FHS source trees"
    } else if !unique(&policy.catalog) || !policy.catalog.iter().all(|name| slug(name)) {
        "catalog must contain unique safe names"
    } else if policy.summary_characters.min(policy.max_files) == 0
        || policy.max_file_bytes.min(policy.max_package_bytes) == 0
    {
        "summary_characters and the max_ limits must be positive integers"
    } else {
        return Ok(Some(policy));
    };
    Err(format!("owui.skills: {why}").into())
}

// ---------------------------------------------------------------- reading the sources

/// What must stay the same while a source is read.
fn identity(seen: &Metadata) -> [i64; 11] {
    [
        seen.dev() as i64,
        seen.ino() as i64,
        seen.mode().into(),
        seen.uid().into(),
        seen.gid().into(),
        seen.size() as i64,
        seen.mtime(),
        seen.mtime_nsec(),
        seen.ctime(),
        seen.ctime_nsec(),
        seen.nlink() as i64,
    ]
}

/// A source opened under its pinned parent. No link is followed and a FIFO does not block.
struct Pinned {
    file: File,
    /// Its name below the parent's descriptor, so it means nothing once the parent is closed.
    path: PathBuf,
    seen: Metadata,
}

impl Pinned {
    fn open(path: PathBuf, directory: bool) -> Outcome<Pinned> {
        let observed = path.symlink_metadata();
        Self::open_observed(path, directory, observed)
    }

    /// Refused when `path` no longer leads to what was `observed` there.
    fn open_observed(
        path: PathBuf,
        directory: bool,
        observed: std::io::Result<Metadata>,
    ) -> Outcome<Pinned> {
        let name = path.file_name().unwrap_or(path.as_os_str());
        let failed = |error| format!("{error}: {}", name.to_string_lossy());
        let observed = observed.map_err(failed)?;
        if directory && !observed.is_dir() {
            return Err("skill source parent is not a real directory".into());
        }
        let only = if directory { libc::O_DIRECTORY } else { 0 };
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | only)
            .open(&path)
            .map_err(failed)?;
        let seen = file.metadata()?;
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 && (seen.uid() != 0 || seen.mode() & 0o022 != 0) {
            return Err(
                "privileged skill source must be root-owned and not group/other writable".into(),
            );
        }
        if !directory && !(seen.is_file() && seen.nlink() == 1) {
            return Err("skill source is not a singly linked regular file".into());
        }
        if identity(&seen) != identity(&observed) {
            return Err("skill source changed while opening".into());
        }
        Ok(Pinned { file, path, seen })
    }

    /// The path of `name` in this very directory, whatever its own name leads to by now.
    fn below(&self, name: impl AsRef<Path>) -> PathBuf {
        Path::new("/proc/self/fd")
            .join(self.file.as_raw_fd().to_string())
            .join(name)
    }

    /// Reads at most one byte past `limit`, however fast the file grows.
    fn content(&self, limit: u64) -> Outcome<Vec<u8>> {
        let mut content = Vec::new();
        if self.seen.size() <= limit {
            (&self.file).take(limit + 1).read_to_end(&mut content)?;
        }
        if self.seen.size().max(content.len() as u64) > limit {
            return Err("canonical skill file too large".into());
        }
        Ok(content)
    }

    fn unchanged(&self) -> Outcome<()> {
        if identity(&self.file.metadata()?) != identity(&self.seen)
            || identity(&self.path.symlink_metadata()?) != identity(&self.seen)
        {
            return Err("skill source changed while reading".into());
        }
        Ok(())
    }
}

#[derive(Default)]
struct Package {
    files: BTreeMap<String, String>,
    size: u64,
}

impl Package {
    fn read(&mut self, folder: &Pinned, prefix: &str, policy: &Policy) -> Outcome<()> {
        for entry in std::fs::read_dir(folder.below(""))? {
            let entry = entry?;
            let name = entry.file_name();
            let path = format!(
                "{prefix}{}",
                name.to_str().ok_or("skill source name is not UTF-8")?
            );
            let kind = entry.file_type()?;
            if kind.is_dir() {
                let child = Pinned::open(folder.below(&name), true)?;
                self.read(&child, &format!("{path}/"), policy)?;
                child.unchanged()?;
            } else if kind.is_file() {
                let source = Pinned::open(folder.below(&name), false)?;
                let content = source.content(policy.max_file_bytes)?;
                source.unchanged()?;
                self.size += content.len() as u64;
                self.files.insert(path, String::from_utf8(content)?);
                if self.files.len() > policy.max_files || self.size > policy.max_package_bytes {
                    return Err("canonical skill package too large".into());
                }
            } else {
                return Err("canonical skill contains a link or non-regular entry".into());
            }
        }
        Ok(())
    }
}

/// The packages as Open WebUI imports them, in catalog order.
fn packages(policy: &Policy, root: &Path) -> Outcome<Vec<Json>> {
    let mut top = PathBuf::from("/");
    for part in std::env::current_dir()?.join(root).components() {
        match part {
            Component::Normal(name) => top.push(name),
            Component::ParentDir => _ = top.pop(),
            _ => {}
        }
    }
    // Every directory on the way stays open, and is looked at again once all is read.
    let mut opened = Vec::new();
    let mut trees = Vec::new();
    for source in &policy.source_dirs {
        opened.push(Pinned::open("/".into(), true)?);
        let whole = top.join(source.trim_start_matches('/'));
        for part in whole.components().skip(1) {
            let path = opened[opened.len() - 1].below(part);
            opened.push(Pinned::open(path, true)?);
        }
        trees.push(opened.len() - 1);
    }
    let mut output = Vec::new();
    for slug in &policy.catalog {
        // A copy in a second tree is ambiguous.
        let mut owner = None;
        for path in trees.iter().map(|tree| opened[*tree].below(slug)) {
            match path.symlink_metadata() {
                Ok(_) if owner.is_some() => {
                    return Err(format!("ambiguous canonical skill source: {slug}").into())
                }
                Ok(_) => owner = Some(path),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("{error}: {slug}").into()),
            }
        }
        let owner = owner.ok_or_else(|| format!("missing canonical skill source: {slug}"))?;
        let folder = Pinned::open(owner, true)?;
        let mut package = Package::default();
        package.read(&folder, "", policy)?;
        folder.unchanged()?;
        output.push(described(policy, slug, package.files)?);
    }
    opened.iter().rev().try_for_each(Pinned::unchanged)?;
    Ok(output)
}

fn described(policy: &Policy, slug: &str, files: BTreeMap<String, String>) -> Outcome<Json> {
    let content = files
        .get("SKILL.md")
        .ok_or("canonical package has no root SKILL.md")?;
    let (name, description) = frontmatter(content)?;
    if name != slug {
        return Err("canonical skill directory/name mismatch".into());
    }
    let mut description = words(&description);
    if description.chars().count() > policy.summary_characters {
        let kept: String = description
            .chars()
            .take(policy.summary_characters - 1)
            .collect();
        description = format!("{}…", kept.trim_end());
    }
    let files = files
        .into_iter()
        .map(|(path, content)| dict([("path", text(path)), ("content", text(content))]));
    let files = Json::List(files.collect());
    let tags = [
        MANAGED.into(),
        format!("{SOURCE}{slug}"),
        format!("{DIGEST}{}", package_hash(&files)),
        format!("{DESCRIPTION_DIGEST}{}", sha256(&description)),
    ];
    Ok(dict([
        ("id", text(format!("{}{slug}", policy.id_prefix))),
        ("name", text(format!("{}{name}", policy.name_prefix))),
        ("description", text(description)),
        ("files", files),
        ("is_active", Json::Bool(true)),
        (
            "meta",
            dict([
                ("i18n", Json::Null),
                ("tags", Json::List(tags.map(text).into())),
            ]),
        ),
    ]))
}

fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The name and description. A scalar this cannot read is refused rather than read as something else.
fn frontmatter(content: &str) -> Outcome<(String, String)> {
    let content = content.replace("\r\n", "\n");
    let mut lines = content.split([
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ]);
    if lines.next() != Some("---") {
        return Err("SKILL.md requires YAML frontmatter".into());
    }
    let lines: Vec<_> = lines.collect();
    let end = lines.iter().position(|line| *line == "---");
    let lines = &lines[..end.ok_or("SKILL.md requires YAML frontmatter")?];
    let mut found = [None, None];
    for (index, line) in lines.iter().enumerate() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let Some(slot) = ["name", "description"].iter().position(|k| *k == key) else {
            continue;
        };
        if found[slot].is_some() {
            return Err("duplicate skill frontmatter key".into());
        }
        let value = value.trim_start();
        let value = if ["|", ">", "|-", ">-"].contains(&value) {
            let block = lines[index + 1..].iter();
            let block = block.take_while(|line| !line.starts_with(|c: char| !c.is_whitespace()));
            words(&block.copied().collect::<Vec<_>>().join(" "))
        } else if value.starts_with('"') {
            Json::parse_exact(value)?
                .as_str()
                .unwrap_or_default()
                .into()
        } else if let Some(quoted) = value.strip_prefix('\'') {
            let quoted = quoted.strip_suffix('\'');
            quoted
                .ok_or("invalid quoted frontmatter")?
                .replace("''", "'")
        } else {
            value.into()
        };
        if value.trim().is_empty() {
            return Err("empty skill frontmatter".into());
        }
        found[slot] = Some(value.trim().to_owned());
    }
    match found {
        [Some(name), Some(description)] => Ok((name, description)),
        _ => Err("skill name and description required".into()),
    }
}

// ---------------------------------------------------------------- JSON

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.into(), value)).into())
}

fn str_of<'a>(row: &'a Json, key: &str) -> Outcome<&'a str> {
    let value = row.get(key).and_then(Json::as_str);
    Ok(value.ok_or_else(|| format!("unexpected skill API answer: {key}"))?)
}

/// One text for equal values, whatever the order of their keys.
fn canon(value: Option<&Json>) -> String {
    value.unwrap_or(&Json::Null).compact(true, false)
}

fn same(a: &Json, b: &Json, key: &str) -> bool {
    canon(a.get(key)) == canon(b.get(key))
}

fn sha256(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

fn package_hash(files: &Json) -> String {
    let mut rows = match files {
        Json::List(rows) => rows.clone(),
        _ => Vec::new(),
    };
    rows.sort_by(|a, b| {
        let path = |row| Json::get(row, "path").and_then(Json::as_str);
        path(a).cmp(&path(b))
    });
    sha256(&canon(Some(&Json::List(rows))))
}

fn rows(answer: &Json) -> Outcome<&[Json]> {
    match answer {
        Json::List(rows) => Ok(rows),
        _ => Err("unexpected native skill export schema".into()),
    }
}

fn by<'a>(rows: &'a [Json], key: &str) -> Outcome<BTreeMap<&'a str, &'a Json>> {
    rows.iter()
        .map(|row| Ok((str_of(row, key)?, row)))
        .collect()
}

/// Every skill but `except`, as comparable text.
fn others<'a>(rows: &'a [Json], except: &str) -> Outcome<BTreeMap<&'a str, String>> {
    let rows = by(rows, "id")?.into_iter();
    Ok(rows
        .filter(|(id, _)| *id != except)
        .map(|(id, row)| (id, canon(Some(row))))
        .collect())
}

// ---------------------------------------------------------------- the plan and Open WebUI

/// A skill's ID, what to do with it, and what to send.
type Step<'a> = (&'a str, &'static str, Option<Json>);

/// Plans the whole set before any write; an operator's edit or a colliding name refuses all of it.
fn import_plan<'a>(
    desired: &'a [Json],
    existing: &[Json],
    details: &BTreeMap<&str, Json>,
    owner: &str,
) -> Outcome<Vec<Step<'a>>> {
    let (by_id, by_name) = (by(existing, "id")?, by(existing, "name")?);
    if by_id.len() != existing.len() || by_name.len() != existing.len() {
        return Err("ambiguous existing skill identities".into());
    }
    desired
        .iter()
        .map(|wanted| {
            let id = str_of(wanted, "id")?;
            let holder = by_name.get(str_of(wanted, "name")?);
            if holder.is_some_and(|row| row.get("id") != wanted.get("id")) {
                return Err(format!("operator skill name collision: {id}").into());
            }
            Ok(match by_id.get(id) {
                Some(previous) => match refresh(id, wanted, previous, details.get(id), owner)? {
                    Some(payload) => (id, "update", Some(payload)),
                    None => (id, "unchanged", None),
                },
                None => {
                    let private = [("access_grants", Json::List(vec![]))];
                    (id, "create", Some(with(wanted, private)))
                }
            })
        })
        .collect()
}

fn tags(skill: &Json) -> Outcome<Vec<&str>> {
    let tags = match skill.get("meta").and_then(|meta| meta.get("tags")) {
        None | Some(Json::Null) => Some(Vec::new()),
        Some(Json::List(tags)) => tags.iter().map(Json::as_str).collect(),
        Some(_) => None,
    };
    Ok(tags.ok_or("invalid managed skill tags")?)
}

/// What to send to bring a managed skill up to date; None when it is.
fn refresh(
    id: &str,
    wanted: &Json,
    previous: &Json,
    detail: Option<&Json>,
    owner: &str,
) -> Outcome<Option<Json>> {
    let detail = detail.unwrap_or(&Json::Null);
    let (old, new) = (tags(previous)?, tags(wanted)?);
    let digest = |tag: &&str| tag.starts_with(DIGEST) || tag.starts_with(DESCRIPTION_DIGEST);
    let only = |prefix: &str, value: &str| {
        let mut held = old.iter().filter_map(|tag| tag.strip_prefix(prefix));
        held.next() == Some(value) && held.next().is_none()
    };
    let description = previous.get("description").and_then(Json::as_str);
    if detail.get("user_id").and_then(Json::as_str) != Some(owner)
        || !same(previous, wanted, "name")
        || new.iter().any(|tag| !digest(tag) && !old.contains(tag))
        || !only(
            DIGEST,
            &package_hash(previous.get("files").unwrap_or(&Json::Null)),
        )
        || !only(DESCRIPTION_DIGEST, &sha256(description.unwrap_or_default()))
    {
        return Err(format!("operator-owned or edited skill collision: {id}").into());
    }
    if same(previous, wanted, "files") && same(previous, wanted, "description") {
        return Ok(None);
    }
    let version = detail.get("version_id").and_then(Json::as_str);
    let version = version
        .filter(|version| !version.is_empty())
        .ok_or_else(|| format!("managed skill revision unavailable: {id}"))?;
    let tags = old.iter().filter(|tag| !digest(tag));
    let tags = tags.chain(new.iter().filter(|tag| digest(tag)));
    let tags = Json::List(tags.map(|tag| text(*tag)).collect());
    let meta = with(
        previous.get("meta").unwrap_or(&Json::Null),
        [("tags", tags)],
    );
    // Without is_active and access_grants Open WebUI keeps the operator's activation and grants.
    let kept = ["id", "name", "description", "files"]
        .map(|key| (key, wanted.get(key).cloned().unwrap_or(Json::Null)));
    Ok(Some(with(
        &dict(kept),
        [
            ("meta", meta),
            ("expected_version_id", text(version)),
            (
                "commit_message",
                text("Refresh canonical MiOS skill source"),
            ),
        ],
    )))
}

/// `object` with these keys set; a key it has keeps its place.
fn with<const N: usize>(object: &Json, changes: [(&str, Json); N]) -> Json {
    let mut rows = match object {
        Json::Dict(rows) => rows.clone(),
        _ => Vec::new(),
    };
    for (key, value) in changes {
        match rows.iter_mut().find(|row| row.0 == key) {
            Some(row) => row.1 = value,
            None => rows.push((key.into(), value)),
        }
    }
    Json::Dict(rows)
}

type Api<'a> = &'a dyn Fn(&str, Option<&Json>) -> Outcome<Json>;

/// Carries the plan out one write at a time. Nothing is sent twice: after a doubtful write the answer is to read.
fn converge(api: Api, session: &Json, desired: &[Json], apply: bool) -> Outcome<Json> {
    let owner = str_of(session, "id")?;
    let mut existing = api(EXPORT, None)?;
    let detail = |id: &str| api(&format!("/api/v1/skills/id/{id}"), None);
    let mut details = BTreeMap::new();
    let held = by(rows(&existing)?, "id")?;
    for id in desired.iter().filter_map(|row| row.get("id")?.as_str()) {
        if held.contains_key(id) {
            details.insert(id, detail(id)?);
        }
    }
    let plan = import_plan(desired, rows(&existing)?, &details, owner)?;
    let mut actions = Vec::new();
    for (id, action, payload) in &plan {
        actions.push(dict([("id", text(*id)), ("action", text(*action))]));
        let Some(payload) = payload.as_ref().filter(|_| apply) else {
            continue;
        };
        if others(rows(&api(EXPORT, None)?)?, "")? != others(rows(&existing)?, "")? {
            return Err("skill set changed after preflight; no next write".into());
        }
        let create = *action == "create";
        if create {
            api("/api/v1/skills/create", Some(payload))?;
        } else {
            api(&format!("/api/v1/skills/id/{id}/update"), Some(payload))?;
        }
        let fresh = api(EXPORT, None)?;
        if others(rows(&fresh)?, id)? != others(rows(&existing)?, id)? {
            return Err("unrelated skill changed; stop without retry".into());
        }
        let current = by(rows(&fresh)?, "id")?;
        let actual = current.get(id).copied().filter(|actual| {
            let mut keys = ["name", "description", "files", "meta"].iter();
            keys.all(|key| same(actual, payload, key))
        });
        let actual = actual.ok_or("native skill write did not converge; reconcile read-only")?;
        let now = detail(id)?;
        if create {
            if now.get("user_id").and_then(Json::as_str) != Some(owner)
                || now.get("access_grants") != Some(&Json::List(vec![]))
                || actual.get("is_active") != Some(&Json::Bool(true))
            {
                return Err("new skill owner/privacy/activation mismatch".into());
            }
        } else if !["user_id", "access_grants"]
            .iter()
            .all(|key| same(&now, &details[*id], key))
            || !same(actual, by(rows(&existing)?, "id")?[id], "is_active")
        {
            return Err("skill owner/grants/activation changed; stop".into());
        }
        existing = fresh;
    }
    Ok(dict([
        ("applied", Json::Bool(apply)),
        ("canonical_count", Json::Int(desired.len() as i64)),
        ("actions", Json::List(actions)),
        ("operator_skills_preserved", Json::Bool(true)),
        ("model_config_tool_knowledge_writes", Json::Bool(false)),
        (
            "activation",
            text("native metadata discovery; explicit view loads full files"),
        ),
    ]))
}

/// One request, never repeated, redirected or handed to a proxy. An error names the status, never the answer.
fn request(base: &str, path: &str, token: &str, payload: Option<&Json>) -> Outcome<Json> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .proxy(None)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .build()
        .into();
    let mut request = ureq::http::Request::builder()
        .method(if payload.is_some() { "POST" } else { "GET" })
        .uri(format!("{}{path}", base.trim_end_matches('/')))
        .header("Content-Type", "application/json");
    if !token.is_empty() {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let mut answer = match payload {
        Some(payload) => agent.run(request.body(payload.dumps(false, true))?)?,
        None => agent.run(request.body(())?)?,
    };
    match answer.status().as_u16() {
        200..=299 => {}
        300..=399 => return Err("skill API redirect refused".into()),
        status => return Err(format!("the skill API answered HTTP {status}").into()),
    }
    let mut body = Vec::new();
    let mut bounded = answer.body_mut().as_reader().take(MAX_ANSWER + 1);
    bounded.read_to_end(&mut body)?;
    if body.len() as u64 > MAX_ANSWER {
        return Err("skill API response exceeds bound".into());
    }
    // Exact, because an operator's own metadata is written back with an update.
    Json::parse_exact(std::str::from_utf8(&body)?)
}

/// Open WebUI's address and its administrator's session.
fn operator_session(data: &toml::Value) -> Outcome<(String, Json)> {
    let mut exports = emit::build_exports_map(data, mios_resolver::stack_offset_of(data));
    emit::resolve_cross_references(&mut exports);
    let base = exports
        .remove("MIOS_URLS_OPEN_WEBUI")
        .filter(|base| local(base))
        .ok_or("skills import requires the configured local Open WebUI endpoint")?;
    let (base, session) = mios_owui_accounts::admin_session(|| {
        let password = mios_credentials::surface_password("owui", data)?.value;
        if password.is_empty() || password == mios_credentials::RANDOM_OPT_IN {
            return Err("existing Open WebUI credential unavailable".into());
        }
        let email = at(data, "identity.email").and_then(toml::Value::as_str);
        let form = dict([
            ("email", text(email.ok_or("identity.email is not set")?)),
            ("password", text(password)),
        ]);
        let session = request(&base, "/api/v1/auths/signin", "", Some(&form))?;
        Ok((base, session))
    })?;
    let held = |key| str_of(&session, key).is_ok_and(|value| !value.is_empty());
    if session.get("role").and_then(Json::as_str) != Some("admin") || !held("token") || !held("id")
    {
        return Err("skills import requires the existing administrator".into());
    }
    Ok((base, session))
}

/// Whether `url` is plain http on this machine, with no login, query or fragment.
fn local(url: &str) -> bool {
    let url = url.to_ascii_lowercase();
    let Some(rest) = url
        .strip_prefix("http://")
        .filter(|r| !r.contains(['?', '#']))
    else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or_default();
    let host = match authority.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => authority,
    };
    ["localhost", "127.0.0.1", "[::1]"].contains(&host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, fs, os::unix::fs::symlink};

    fn rules(changes: &str) -> Outcome<Option<Policy>> {
        let mut data: toml::Value = toml::from_str(
            r#"[owui.skills]
managed = true
source_dirs = ["/other", "/canonical"]
id_prefix = "mios-"
name_prefix = "MiOS: "
summary_characters = 20
max_files = 3
max_file_bytes = 200
max_package_bytes = 280
catalog = ["fixture"]"#,
        )?;
        let changes = toml::from_str::<toml::Table>(changes)?;
        if let Some(table) = data["owui"]["skills"].as_table_mut() {
            table.extend(changes);
        }
        policy(&data)
    }

    /// A tree root accepts as a source: not below a directory anyone can write.
    fn tree() -> (tempfile::TempDir, PathBuf) {
        // SAFETY: geteuid has no preconditions.
        let root = unsafe { libc::geteuid() } == 0;
        let home = if root {
            "/root".into()
        } else {
            std::env::temp_dir()
        };
        let dir = tempfile::tempdir_in(home).unwrap();
        let folder = dir.path().join("canonical/fixture");
        fs::create_dir_all(folder.join("references")).unwrap();
        fs::create_dir(dir.path().join("other")).unwrap();
        fs::write(
            folder.join("SKILL.md"),
            "---\nname: \"fixture\"\ndescription: >-\n  One  long\n  description é, folded\nx: y\n---\nbody\n",
        )
        .unwrap();
        fs::write(folder.join("references/a.md"), "é\"\u{7f}\n").unwrap();
        (dir, folder)
    }

    #[test]
    fn a_package_is_what_the_python_exported() {
        let (dir, _) = tree();
        let policy = rules("").unwrap().unwrap();
        let made = packages(&policy, dir.path()).unwrap();
        assert_eq!(Json::List(made).dumps(false, true), PYTHON_EXPORT);
    }

    const PYTHON_EXPORT: &str = r#"[{"id": "mios-fixture", "name": "MiOS: fixture", "description": "One long descriptio\u2026", "files": [{"path": "SKILL.md", "content": "---\nname: \"fixture\"\ndescription: >-\n  One  long\n  description \u00e9, folded\nx: y\n---\nbody\n"}, {"path": "references/a.md", "content": "\u00e9\"\u007f\n"}], "is_active": true, "meta": {"i18n": null, "tags": ["mios-canonical-skill", "mios-source:fixture", "mios-package-sha256:19265a0441ae15d26c3f5fb1d719f3683cd64ac5d8a3f23a9ce6bb06262012d1", "mios-description-sha256:af505cdcc9e26d35e96723a6548be2884c8a51e38c44867a926c7b809a6941f9"]}}]"#;

    #[test]
    fn an_unsafe_source_is_refused() {
        let policy = rules("").unwrap().unwrap();
        let refused = |spoil: &dyn Fn(&Path, &Path), why: &str| {
            let (dir, folder) = tree();
            spoil(dir.path(), &folder);
            let error = packages(&policy, dir.path()).unwrap_err().to_string();
            assert!(error.contains(why), "{error}");
        };
        let link = |from: &Path, to: &Path| symlink(from, to).unwrap();
        refused(&|_, f| link(&f.join("SKILL.md"), &f.join("l")), "a link");
        refused(
            &|_, f| fs::hard_link(f.join("SKILL.md"), f.join("l")).unwrap(),
            "singly",
        );
        refused(
            &|_, f| {
                assert!(
                    crate::support::run(&["mkfifo", f.join("p").to_str().unwrap()], None, None)
                        .unwrap()
                        .code
                        == 0
                )
            },
            "non-regular",
        );
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            use std::os::unix::fs::{chown, PermissionsExt};
            let mode = |bits| fs::Permissions::from_mode(bits);
            refused(
                &|_, f| fs::set_permissions(f.join("SKILL.md"), mode(0o664)).unwrap(),
                "root-owned",
            );
            refused(
                &|d, _| fs::set_permissions(d, mode(0o757)).unwrap(),
                "root-owned",
            );
            refused(
                &|_, f| chown(f.join("SKILL.md"), Some(1000), None).unwrap(),
                "root-owned",
            );
        }
        refused(&|d, f| link(f, &d.join("other/fixture")), "ambiguous");
        refused(&|_, f| fs::remove_dir_all(f).unwrap(), "missing");
        refused(
            &|d, f| {
                fs::rename(f, d.join("moved")).unwrap();
                link(&d.join("moved"), f);
            },
            "not a real directory",
        );
        refused(
            &|_, f| fs::write(f.join("big"), [b'x'; 201]).unwrap(),
            "file too large",
        );
        refused(
            &|_, f| fs::write(f.join("big"), [b'x'; 200]).unwrap(),
            "package too large",
        );
        refused(
            &|_, f| fs::write(f.join("SKILL.md"), "---\nname: b\ndescription: d\n---").unwrap(),
            "mismatch",
        );
    }

    #[test]
    fn a_source_replaced_while_it_is_read_is_refused() {
        let (_dir, folder) = tree();
        let file = Pinned::open(folder.join("SKILL.md"), false).unwrap();
        let held = Pinned::open(folder.clone(), true).unwrap();
        file.unchanged().unwrap();
        fs::remove_file(folder.join("SKILL.md")).unwrap();
        symlink("/etc/hostname", folder.join("SKILL.md")).unwrap();
        assert!(file.unchanged().is_err() && held.unchanged().is_err());
    }

    #[test]
    fn a_source_swapped_before_it_is_opened_is_refused_without_blocking() {
        let swapped = |directory: bool, swap: &dyn Fn(&Path, &Path)| {
            let (dir, folder) = tree();
            let outside = dir.path().join("outside");
            fs::create_dir(&outside).unwrap();
            fs::write(outside.join("SKILL.md"), "secret").unwrap();
            let path = if directory {
                folder
            } else {
                folder.join("SKILL.md")
            };
            let observed = path.symlink_metadata();
            fs::rename(&path, dir.path().join("moved")).unwrap();
            swap(&path, &outside);
            Pinned::open_observed(path, directory, observed).is_err()
        };
        assert!(swapped(false, &|path, outside| symlink(
            outside.join("SKILL.md"),
            path
        )
        .unwrap()));
        assert!(swapped(false, &|path, _| {
            let made = crate::support::run(&["mkfifo", path.to_str().unwrap()], None, None);
            assert_eq!(made.unwrap().code, 0);
        }));
        assert!(swapped(false, &|path, _| fs::write(path, "new").unwrap()));
        assert!(swapped(true, &|path, outside| symlink(outside, path).unwrap()));
        assert!(swapped(true, &|path, outside| fs::rename(outside, path).unwrap()));
    }

    #[test]
    fn a_folder_swapped_after_it_is_opened_never_leads_elsewhere() {
        let (dir, folder) = tree();
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("SKILL.md"), "secret").unwrap();
        let held = Pinned::open(folder.clone(), true).unwrap();
        fs::rename(&folder, dir.path().join("moved")).unwrap();
        symlink(&outside, &folder).unwrap();
        let read = Pinned::open(held.below("SKILL.md"), false).unwrap();
        assert!(read.content(200).unwrap().ends_with(b"body\n"));
        assert!(held.unchanged().is_err());
    }

    #[test]
    fn a_growing_file_is_read_only_to_its_limit() {
        use std::io::Seek;
        let (_dir, folder) = tree();
        let path = folder.join("references/a.md");
        let mut source = Pinned::open(path.clone(), false).unwrap();
        assert_eq!(source.content(128).unwrap(), fs::read(&path).unwrap());
        source.file.rewind().unwrap();
        let mut grown = OpenOptions::new().append(true).open(&path).unwrap();
        grown.write_all(&[b'x'; 4096]).unwrap();
        let error = source.content(128).unwrap_err().to_string();
        assert!(error.contains("too large"), "{error}");
        assert_eq!(source.file.stream_position().unwrap(), 129);
    }

    #[test]
    fn frontmatter_and_policy_refuse_what_they_cannot_read() {
        let read = |text: &str| frontmatter(text).ok();
        assert_eq!(
            read("---\r\ndescription: 'operator''s skill'\r\nname: f\r\n---"),
            Some(("f".into(), "operator's skill".into()))
        );
        for text in [
            "body only",
            "---\nname: f\n---",
            "---\nname: f\nname: g\ndescription: d\n---",
            "---\nname: f\ndescription: 'd\n---",
            "---\nname: f\ndescription:\n---",
        ] {
            assert_eq!(read(text), None, "{text}");
        }
        assert!(rules("managed = false\ncatalog = 1").unwrap().is_none());
        for change in [
            "managed = \"true\"",
            "catalog = [\"../escape\"]",
            "catalog = [\"a\", \"a\"]",
            "source_dirs = [\"/path/../escape\"]",
            "source_dirs = [\"relative\"]",
            "id_prefix = \"bad/\"",
            "summary_characters = true",
            "max_files = 0",
        ] {
            assert!(rules(change).is_err(), "{change}");
        }
        assert!(local("http://localhost:8200/") && local("http://[::1]:1"));
        for url in [
            "https://localhost",
            "http://a@localhost",
            "http://localhost.evil:1",
            "http://h/?q",
        ] {
            assert!(!local(url), "{url}");
        }
    }

    fn skill(name: &str, body: &str) -> Json {
        let policy = rules("").unwrap().unwrap();
        let head = format!("---\nname: {name}\ndescription: d\n---\n{body}");
        described(&policy, name, BTreeMap::from([("SKILL.md".into(), head)])).unwrap()
    }

    /// Open WebUI with `rows`; returns the outcome of an apply and the bodies it was sent.
    fn applied(
        rows: Vec<Json>,
        version: &str,
        wanted: &[Json],
        fails: bool,
    ) -> (Outcome<Json>, Vec<Json>) {
        let (rows, sent) = (RefCell::new(rows), RefCell::new(Vec::new()));
        let grants = RefCell::new(Json::List(vec![text("reader")]));
        let api = |path: &str, payload: Option<&Json>| -> Outcome<Json> {
            let Some(payload) = payload else {
                return Ok(if path == EXPORT {
                    Json::List(rows.borrow().clone())
                } else {
                    let grants = grants.borrow().clone();
                    dict([
                        ("user_id", text("owner")),
                        ("version_id", text(version)),
                        ("access_grants", grants),
                    ])
                });
            };
            sent.borrow_mut().push(payload.clone());
            if fails {
                return Err("lost answer".into());
            }
            let mut rows = rows.borrow_mut();
            match rows.iter_mut().find(|row| same(row, payload, "id")) {
                Some(row) => {
                    let new = ["description", "files", "meta"]
                        .map(|key| (key, payload.get(key).unwrap().clone()));
                    *row = with(row, new);
                }
                None => {
                    *grants.borrow_mut() = payload.get("access_grants").unwrap().clone();
                    rows.push(payload.clone());
                }
            }
            Ok(Json::Null)
        };
        let session = dict([("id", text("owner"))]);
        let outcome = converge(&api, &session, wanted, true);
        (outcome, sent.into_inner())
    }

    #[test]
    fn it_creates_refreshes_and_leaves_alone() {
        let wanted = [
            skill("one", "new"),
            skill("two", "same"),
            skill("three", "x"),
        ];
        let label = text("operator-label");
        let old = skill("one", "old");
        let mut tags = rows(old.get("meta").unwrap().get("tags").unwrap())
            .unwrap()
            .to_vec();
        tags.push(label.clone());
        let meta = dict([("tags", Json::List(tags)), ("i18n", text("mine"))]);
        let old = with(&old, [("meta", meta), ("is_active", Json::Bool(false))]);
        let (outcome, sent) = applied(vec![old, wanted[1].clone()], "v1", &wanted, false);
        let done = outcome.unwrap().dumps(false, true);
        assert!(done.contains(r#""actions": [{"id": "mios-one", "action": "update"}, {"id": "mios-two", "action": "unchanged"}, {"id": "mios-three", "action": "create"}]"#), "{done}");
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].get("expected_version_id"), Some(&text("v1")));
        assert!(sent[0].get("is_active").is_none() && sent[0].get("access_grants").is_none());
        let meta = sent[0].get("meta").unwrap();
        assert_eq!(meta.get("i18n"), Some(&text("mine")));
        assert!(rows(meta.get("tags").unwrap()).unwrap().contains(&label));
        assert_eq!(sent[1].get("access_grants"), Some(&Json::List(vec![])));
    }

    #[test]
    fn an_operators_skill_stops_the_whole_set_and_a_lost_write_is_not_repeated() {
        let wanted = [skill("one", "new"), skill("two", "new")];
        let old = skill("two", "old");
        for (row, version) in [
            (with(&old, [("description", text("edited"))]), "v1"),
            (with(&old, [("name", text("Mine"))]), "v1"),
            (with(&old, [("id", text("mine"))]), "v1"),
            (with(&old, [("meta", Json::Null)]), "v1"),
            (old, ""),
        ] {
            let (outcome, sent) = applied(vec![row], version, &wanted, false);
            assert!(outcome.is_err() && sent.is_empty());
        }
        let (outcome, sent) = applied(vec![], "", &wanted, true);
        assert!(outcome.is_err());
        assert_eq!(sent.len(), 1);
    }

    #[test]
    fn somebody_elses_change_stops_it() {
        let wanted = [skill("one", "new")];
        let old = with(&skill("one", "old"), [("is_active", Json::Bool(false))]);
        let theirs = [skill("two", "theirs")];
        // How often the skills were listed before the change, and how many writes went out by then.
        for (after, writes) in [(1, 0), (2, 1)] {
            for activation in [false, true] {
                if activation && writes == 0 {
                    continue;
                }
                let (lists, sent) = (RefCell::new(0), RefCell::new(None::<Json>));
                let api = |path: &str, payload: Option<&Json>| -> Outcome<Json> {
                    if let Some(payload) = payload {
                        assert!(sent.replace(Some(payload.clone())).is_none());
                        return Ok(Json::Null);
                    }
                    if path != EXPORT {
                        return Ok(dict([
                            ("user_id", text("owner")),
                            ("version_id", text("v1")),
                        ]));
                    }
                    let changed = *lists.borrow() >= after;
                    *lists.borrow_mut() += 1;
                    let mut row = old.clone();
                    if let Some(sent) = &*sent.borrow() {
                        row = with(
                            &row,
                            ["files", "meta"].map(|key| (key, sent.get(key).unwrap().clone())),
                        );
                    }
                    if changed && activation {
                        row = with(&row, [("is_active", Json::Bool(true))]);
                    }
                    let others = theirs.iter().filter(|_| changed && !activation).cloned();
                    Ok(Json::List([row].into_iter().chain(others).collect()))
                };
                let session = dict([("id", text("owner"))]);
                let error = converge(&api, &session, &wanted, true).unwrap_err();
                assert!(error.to_string().contains("changed"), "{error}");
                assert_eq!(usize::from(sent.borrow().is_some()), writes);
            }
        }
    }

    #[test]
    fn from_test_owui_canonical_skills() {
        // What is read and what is refused.
        let literal = "---\nname: f\ndescription: |\n  one\n  two\n---";
        assert_eq!(
            frontmatter(literal).unwrap(),
            ("f".into(), "one two".into())
        );
        let none = toml::Value::Table(toml::Table::new());
        assert!(policy(&none).unwrap().is_none());
        for dirs in ["\"/canonical\"", "[]", "[\"/a\", \"/a\"]"] {
            assert!(rules(&format!("source_dirs = {dirs}")).is_err(), "{dirs}");
        }
        let (dir, folder) = tree();
        let gone = rules("source_dirs = [\"/other\", \"/gone\"]")
            .unwrap()
            .unwrap();
        assert!(packages(&gone, dir.path()).is_err());
        let source = folder.join("SKILL.md");
        fs::rename(&source, dir.path().join("sentinel.md")).unwrap();
        symlink(dir.path().join("sentinel.md"), &source).unwrap();
        let found = rules("").unwrap().unwrap();
        let error = packages(&found, dir.path()).unwrap_err().to_string();
        assert!(
            error.contains("a link") && !error.contains("sentinel"),
            "{error}"
        );

        // A plan writes nothing, a new skill is private, and somebody else's or an edited one is left alone.
        let wanted = [skill("one", "new")];
        let session = |id| dict([("id", text(id))]);
        let plan = |row: Option<&Json>, owner| {
            let api = |path: &str, payload: Option<&Json>| -> Outcome<Json> {
                assert!(payload.is_none(), "{path}");
                Ok(match path {
                    EXPORT => Json::List(row.cloned().into_iter().collect()),
                    _ => dict([("user_id", text("owner")), ("version_id", text("v1"))]),
                })
            };
            Ok::<_, String>(
                converge(&api, &session(owner), &wanted, false)
                    .map_err(|error| error.to_string())?
                    .dumps(false, true),
            )
        };
        let old = skill("one", "old");
        for (row, action) in [(None, "create"), (Some(&old), "update")] {
            let made = plan(row, "owner").unwrap();
            assert!(made.contains(&format!(r#""action": "{action}""#)), "{made}");
            assert!(made.starts_with(r#"{"applied": false"#), "{made}");
            assert!(made.contains(r#""model_config_tool_knowledge_writes": false"#));
        }
        let edited = with(
            &old,
            [("files", skill("one", "mine").get("files").unwrap().clone())],
        );
        for (row, owner) in [(&old, "someone-else"), (&edited, "owner")] {
            assert!(plan(Some(row), owner).unwrap_err().contains("mios-one"));
        }
        let (made, sent) = applied(vec![], "", &wanted, false);
        assert!(made.is_ok());
        assert_eq!(
            sent,
            [with(&wanted[0], [("access_grants", Json::List(vec![]))])]
        );

        // It signs in once, where and as whom the configuration says; unmanaged it contacts nobody.
        let (dir, _) = tree();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let data = |managed: bool| {
            toml::from_str(&format!(
                "[urls]\nopen_webui = 'http://{}'\n\
                 [identity]\nemail = 'fixture@example.invalid'\ndefault_password = 'fixture password'\n\
                 [owui.skills]\nmanaged = {managed}\nsource_dirs = ['{}/canonical']\nid_prefix = 'mios-'\n\
                 name_prefix = 'MiOS: '\nsummary_characters = 20\nmax_files = 3\nmax_file_bytes = 200\n\
                 max_package_bytes = 280\ncatalog = ['fixture']\n",
                server.server_addr(),
                dir.path().display()
            ))
            .unwrap()
        };
        assert_eq!(
            install_from(&data(false), Mode::Apply, "/").unwrap(),
            r#"{"managed": false, "changes": []}"#
        );
        let said = std::thread::scope(|scope| {
            let done = scope.spawn(|| install_from(&data(true), Mode::Plan, "/").unwrap());
            for (path, bearer, form, answer) in [
                (
                    "/api/v1/auths/signin",
                    None,
                    r#"{"email": "fixture@example.invalid", "password": "fixture password"}"#,
                    r#"{"role": "admin", "token": "private", "id": "owner"}"#,
                ),
                (EXPORT, Some("Bearer private"), "", "[]"),
            ] {
                let wait = Duration::from_secs(20);
                let mut request = server.recv_timeout(wait).unwrap().expect(path);
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let mut held = request.headers().iter();
                let held = held.find(|row| row.field.equiv("Authorization"));
                let held = held.map(|row| row.value.as_str());
                assert_eq!((request.url(), held, body.as_str()), (path, bearer, form));
                let answer = tiny_http::Response::from_string(answer);
                request.respond(answer).unwrap();
            }
            done.join().unwrap()
        });
        let made = r#""actions": [{"id": "mios-fixture", "action": "create"}]"#;
        assert!(said.contains(made), "{said}");
        assert!(server.try_recv().unwrap().is_none());
    }
}
