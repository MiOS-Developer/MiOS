// AI-hint: Captures the Start layout of a Windows build family in one worker session, verifies the record, installs it into the tree, and tells the build whether a family's layout is there and unaltered.
// AI-related: usr/libexec/mios/win/xbox/capture.py, usr/share/mios/windows/build/MiOS-Xbox-Capture.ps1, tools/native/mios-install/src/xbox/worker.rs, usr/share/mios/mios.toml
use super::{
    base::sha256_bytes,
    value::{repr, Value},
    worker::{self, Host, WorkerConfig, WorkerError},
};
use crate::dict;
use std::{
    fmt,
    fs::{self, DirBuilder, File, Permissions},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::{chown, DirBuilderExt, MetadataExt, PermissionsExt},
    panic::{catch_unwind, resume_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
};

pub const TOOLS: &[mios_runtime::Tool] = &[];

const SCRIPT: &str = "MiOS-Xbox-Capture.ps1";
/// Below the tree root.
const SCRIPT_DIR: &str = "usr/share/mios/windows/build";
const JOB_SCHEMA: &str = "mios-xbox-capture-job/1";
const CAPTURE_SCHEMA: &str = "mios-xbox-start-capture/1";
const START_OWNERS: [&str; 2] = ["start.folders", "start.pins"];
const MAX_START2: usize = 4 << 20;

/// The Start layout could not be captured or verified: the build must stop.
#[derive(Clone, Debug)]
pub struct CaptureError(pub String);

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CaptureError {}

type Result<T> = std::result::Result<T, CaptureError>;

fn fail<T>(why: impl Into<String>) -> Result<T> {
    Err(CaptureError(why.into()))
}

/// An error at `path`, which the system's own message does not name.
fn at(path: &Path) -> impl Fn(io::Error) -> CaptureError + '_ {
    move |e| CaptureError(format!("{}: {e}", path.display()))
}

fn remove_tree(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

/// The SSOT key and asset table of a build family; the case of a build's branch name varies.
pub fn find_asset<'a>(doc: &'a Value, family: &str) -> Option<(&'a str, &'a Value)> {
    let assets = doc.at("spec.start.layout_assets")?.as_dict()?;
    let family = family.to_lowercase();
    assets
        .items()
        .find(|(key, asset)| key.to_lowercase() == family && asset.as_dict().is_some())
        .map(|(key, asset)| (key.as_str(), asset))
}

/// The registry items that make the Start policy.
fn start_policy(doc: &Value) -> impl Iterator<Item = &Value> {
    let items = doc["registry"].rows().iter();
    items.filter(|item| START_OWNERS.contains(&item["owner"].text()))
}

/// Make `job_dir` with the capture script of `tree` and capture.json: all the guest needs, and no credential.
pub fn capture_job(doc: &Value, family: Option<&str>, job_dir: &Path, tree: &Path) -> Result<()> {
    let start = &doc["spec"]["start"];
    let capture = &start["capture"];
    if capture.as_dict().is_none() {
        return fail("windows.xbox.start.capture missing");
    }
    let user = capture["user"].text();
    let named = |what| {
        fail(format!(
            "windows.xbox.start.capture.user {} {what}",
            repr(user)
        ))
    };
    let safe = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    // Windows allows a local account name 20 characters.
    if !user.starts_with(|c: char| c.is_ascii_alphabetic())
        || !user.chars().all(safe)
        || user.len() > 20
    {
        return named("is not a valid local account name");
    }
    let taken =
        ["desktop", "service_account"].map(|role| doc["users"][role]["name"].text().to_lowercase());
    let lower = user.to_lowercase();
    if lower == "administrator" || taken.contains(&lower) {
        return named("collides with a real account of the image");
    }
    if !START_OWNERS
        .iter()
        .all(|owner| start_policy(doc).any(|item| item["owner"].text() == *owner))
    {
        return fail("xbox-spec.json has no start.pins / start.folders registry items");
    }
    let mut registry = Vec::new();
    for item in start_policy(doc) {
        let kind = item["type"].text();
        if item["hive"].text() != "SOFTWARE"
            || item["delete"].truthy()
            || !["REG_DWORD", "REG_SZ"].contains(&kind)
        {
            let (owner, name) = (&item["owner"], &item["name"]);
            return fail(format!(
                "Start policy item {owner}:{name} is not a SOFTWARE value"
            ));
        }
        let row = ["key", "name", "type", "data"].map(|key| (key, &item[key]));
        registry.push(row.into_iter().collect::<Value>());
    }
    let seconds = |key: &str| {
        let value = capture[key].as_int();
        value.ok_or_else(|| {
            CaptureError(format!("windows.xbox.start.capture.{key}: not an integer"))
        })
    };
    let job = dict! {
        "schema" => JOB_SCHEMA,
        "family" => family.unwrap_or_default(),
        "family_source" => &start["layout_family_source"],
        "user" => user,
        "logon_timeout_s" => seconds("logon_timeout_s")?,
        "settle_s" => seconds("settle_s")?,
        "open_start_after_s" => seconds("open_start_after_s")?,
        "pins" => &start["pins"],
        "registry" => registry,
    };
    remove_tree(job_dir).map_err(at(job_dir))?;
    if let Some(up) = job_dir.parent() {
        fs::create_dir_all(up).map_err(at(up))?;
    }
    DirBuilder::new()
        .mode(0o700)
        .create(job_dir)
        .map_err(at(job_dir))?;
    // Not fs::copy: the copy must not take over a read-only mode.
    let source = tree.join(SCRIPT_DIR).join(SCRIPT);
    let script = fs::read(&source).map_err(at(&source))?;
    fs::write(job_dir.join(SCRIPT), script).map_err(at(job_dir))?;
    fs::write(
        job_dir.join("capture.json"),
        job.json().pretty(2, true, true),
    )
    .map_err(at(job_dir))
}

/// Run the capture in one worker session and return the directory with its output. Once preflight passed, the worker
/// is always stopped, copied out and removed, also when `host` or `log` panics: its overlay holds the capture
/// account's sign-in secret.
pub fn run_capture(
    cfg: &WorkerConfig,
    job_dir: &Path,
    dest: &Path,
    host: &dyn Host,
    log: &dyn Fn(&str),
) -> std::result::Result<PathBuf, WorkerError> {
    worker::preflight(cfg, host)?;
    let captured = catch_unwind(AssertUnwindSafe(|| drive(cfg, job_dir, host, log)));
    worker::stop(cfg, host);
    if cfg.exchange().exists() {
        let copied = remove_tree(dest).map_err(WorkerError::from);
        if let Err(e) = copied.and_then(|()| worker::extract(cfg, dest, host)) {
            log(&format!("capture: copy-out failed: {e}"));
        }
    }
    let cleaned = worker::cleanup(cfg, host);
    if let Err(e) = &cleaned {
        log(&format!("capture: cleanup failed: {e}"));
    }
    let _ = fs::remove_dir_all(job_dir);
    match captured {
        Ok(captured) => captured.and(cleaned).map(|()| dest.join("out")),
        Err(panic) => resume_unwind(panic),
    }
}

fn drive(
    cfg: &WorkerConfig,
    job_dir: &Path,
    host: &dyn Host,
    log: &dyn Fn(&str),
) -> std::result::Result<(), WorkerError> {
    worker::prepare_exchange(cfg, job_dir, host)?;
    worker::define(cfg, host)?;
    worker::start(cfg, host)?;
    log(&format!("capture: worker {} started", cfg.name));
    let guest = worker::wait_winrm(cfg, host)?;
    log(&format!("capture: {}", worker::quiesce(&*guest, host)?));
    let said = worker::run_exchange_script(&*guest, SCRIPT, "-Phase prepare", host)?;
    let said = said.trim();
    let skip = said.chars().count().saturating_sub(600);
    log(&format!(
        "capture: prepare {}",
        said.chars().skip(skip).collect::<String>()
    ));
    let guest = worker::reboot_and_wait(cfg, &*guest, host)?;
    log("capture: worker rebooted into the capture account's autologon");
    let said = worker::run_exchange_script(&*guest, SCRIPT, "-Phase collect", host)?;
    log(&format!(
        "capture: collect {} bytes of record",
        said.trim().len()
    ));
    Ok(())
}

/// An absent grid is an empty one. Anything else that is not a list is never the SSOT's.
fn same_grid(grid: &Value, pins: &Value) -> bool {
    grid == pins || !(grid.truthy() || pins.truthy())
}

/// The capture record, the start2.bin bytes and the SSOT key of their family, or what is wrong with them.
pub fn verify_capture(
    out_dir: &Path,
    doc: &Value,
    family: Option<&str>,
) -> Result<(Value, Vec<u8>, String)> {
    let unreadable =
        |e: &dyn fmt::Display| CaptureError(format!("capture output unreadable ({e})"));
    let [text, blob] = ["capture.json", "start2.bin"].map(|name| out_dir.join(name));
    let text = fs::read_to_string(&text).map_err(|e| unreadable(&at(&text)(e)))?;
    let record =
        Value::parse_json(text.trim_start_matches('\u{feff}')).map_err(|e| unreadable(&e))?;
    let mut data = Vec::new();
    File::open(&blob)
        .and_then(|file| file.take(MAX_START2 as u64 + 1).read_to_end(&mut data))
        .map_err(|e| unreadable(&at(&blob)(e)))?;
    if record["schema"].text() != CAPTURE_SCHEMA || record["status"].text() != "done" {
        return fail(format!(
            "capture.json is not a finished {CAPTURE_SCHEMA} record"
        ));
    }
    let captured = record["family"].text();
    if captured.is_empty() {
        return fail("capture record names no build family");
    }
    let family = family.filter(|f| !f.is_empty() && f.to_lowercase() != captured.to_lowercase());
    if let Some(family) = family {
        let (captured, family) = (repr(captured), repr(family));
        return fail(format!(
            "captured family {captured} is not the image family {family}"
        ));
    }
    let Some((key, _)) = find_asset(doc, captured) else {
        let name = repr(captured);
        return fail(format!(
            "captured family {name} has no [windows.xbox.start.layout_assets.{captured}] in the SSOT"
        ));
    };
    if data.is_empty() || data.len() > MAX_START2 {
        return fail(format!("start2.bin size {} is implausible", data.len()));
    }
    if sha256_bytes(&data) != record["start2_sha256"].text().to_lowercase()
        || record["start2_size"].as_int() != i64::try_from(data.len()).ok()
    {
        return fail("start2.bin differs from its capture record");
    }
    let Some(grid) = record["pinned_export"].get("pinnedList") else {
        return fail("capture record has no exported Start layout (pinnedList)");
    };
    let pins = &doc["spec"]["start"]["pins"];
    if !same_grid(grid, pins) {
        // PowerShell can write a list of one pin as that pin.
        let got = grid.as_dict().map_or(grid.rows().len(), |pin| pin.len());
        let want = pins.rows().len();
        return fail(format!(
            "captured Start grid has {got} pins; windows.xbox.start.pins has {want}"
        ));
    }
    let id = |item: &Value| ["key", "name"].map(|field| item[field].text().to_lowercase());
    for item in start_policy(doc) {
        let want = id(item);
        let seen = record["policy_observed"]
            .rows()
            .iter()
            .rfind(|seen| id(seen) == want);
        if seen.map(|seen| &seen["value"]) != Some(&item["data"]) {
            let [key, name] = want;
            return fail(format!(
                "Start policy {key}\\{name} was not in effect during the capture"
            ));
        }
    }
    let key = key.to_owned();
    Ok((record, data, key))
}

/// Who gets what is written into the tree; None when this process may not give files away.
type Owner = Option<(u32, u32)>;

fn give(path: &Path, owner: Owner) -> io::Result<()> {
    owner.map_or(Ok(()), |(uid, gid)| chown(path, Some(uid), Some(gid)))
}

/// Replace `path` with `data`, on disk on return. Missing directories are made with the same owner.
fn install(path: &Path, data: &[u8], owner: Owner) -> io::Result<()> {
    let dir = path.parent().unwrap_or(path);
    let missing: Vec<_> = dir.ancestors().take_while(|up| !up.exists()).collect();
    for made in missing.into_iter().rev() {
        fs::create_dir(made)?;
        fs::set_permissions(made, Permissions::from_mode(0o755))?;
        give(made, owner)?;
    }
    let mut made = tempfile::Builder::new()
        .prefix(".capture.")
        .tempfile_in(dir)?;
    made.write_all(data)?;
    made.as_file()
        .set_permissions(Permissions::from_mode(0o644))?;
    give(made.path(), owner)?;
    made.as_file().sync_all()?;
    made.persist(path)?;
    File::open(dir)?.sync_all()
}

/// Install start2.bin and its capture record at the family's places in `tree`, owned like the tree, and return the
/// record's path.
pub fn install_assets(
    doc: &Value,
    key: &str,
    record: &Value,
    data: &[u8],
    tree: &Path,
    worker: &str,
) -> Result<PathBuf> {
    let start = &doc["spec"]["start"];
    let asset = &start["layout_assets"][key];
    let tree = std::path::absolute(tree).map_err(at(tree))?;
    let [blob, places] = ["start2", "visible_places"].map(|name| tree.join(asset[name].text()));
    let near = blob.ancestors().find_map(|up| fs::metadata(up).ok());
    // SAFETY: geteuid takes nothing and cannot fail.
    let root = unsafe { libc::geteuid() } == 0;
    let owner = near.filter(|_| root).map(|st| (st.uid(), st.gid()));
    let note = "Windows wrote no VisiblePlaces value: the Start folder row is enforced by the start.folders policy \
                (Policy CSP AllowPinnedFolder*), which was in effect during the capture (policy_observed)";
    let mut kept = dict! {
        "schema" => CAPTURE_SCHEMA,
        "family" => key,
        "captured_on" => (!worker.is_empty()).then_some(worker),
        "start2" => &asset["start2"],
        "start2_sha256" => sha256_bytes(data),
        "start2_size" => data.len() as i64,
        "folders" => &start["folders"],
        "visible_places_note" => (!record["visible_places"].truthy()).then_some(note),
    };
    if let Some(kept) = kept.as_dict_mut() {
        for field in [
            "family_source",
            "build",
            "ubr",
            "edition",
            "captured_at",
            "pinned_export",
            "visible_places",
            "policy_observed",
            "neutralized_legacy",
            "opened_start",
        ] {
            kept.insert(field, &record[field]);
        }
    }
    let text = kept.json().pretty(2, true, true) + "\n";
    install(&blob, data, owner).map_err(at(&blob))?;
    install(&places, text.as_bytes(), owner).map_err(at(&places))?;
    Ok(places)
}

/// None when `tree` has the captured, unaltered Start layout of `family`; else why the build must refuse.
pub fn check_assets(doc: &Value, family: &str, tree: &Path) -> Option<String> {
    let Some((key, asset)) = find_asset(doc, family) else {
        let name = repr(family);
        return Some(format!(
            "image build family {name} has no [windows.xbox.start.layout_assets.{family}]"
        ));
    };
    let (blob, places) = (asset["start2"].text(), asset["visible_places"].text());
    if let Some(missing) = [blob, places]
        .iter()
        .find(|path| !tree.join(path).is_file())
    {
        return Some(format!("{missing} (family {key}) is not captured yet"));
    }
    let read = || -> mios_runtime::support::Outcome<_> {
        let record = Value::parse_json(&fs::read_to_string(tree.join(places))?)?;
        Ok((record, sha256_bytes(&fs::read(tree.join(blob))?)))
    };
    let (record, sha) = match read() {
        Ok(read) => read,
        Err(e) => {
            return Some(format!(
                "Start layout assets of family {key} unreadable ({e})"
            ))
        }
    };
    if record["schema"].text() != CAPTURE_SCHEMA
        || record["family"].text().to_lowercase() != key.to_lowercase()
    {
        return Some(format!(
            "{places} is not the capture record of family {key}"
        ));
    }
    if record["start2_sha256"].text() != sha {
        return Some(format!(
            "{blob} differs from its capture record (altered or re-captured without a record)"
        ));
    }
    let export = &record["pinned_export"];
    if (export.truthy() && export.as_dict().is_none())
        || !same_grid(&export["pinnedList"], &doc["spec"]["start"]["pins"])
    {
        return Some(format!(
            "the captured Start grid of family {key} is not windows.xbox.start.pins (re-capture)"
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{
        super::{
            testing::{assert_parses, at_mut, live, render, repo},
            winrm::{self, PowerShell, Reply},
        },
        *,
    };
    use std::{cell::RefCell, net::Ipv4Addr, net::TcpListener, rc::Rc, time::Duration};

    fn doc() -> Value {
        Value::parse_json(
            r#"{"spec": {"start": {"pins": [], "folders": ["Network"], "layout_family_source": "BuildBranch",
              "capture": {"user": "mios-capture", "logon_timeout_s": 900, "settle_s": 60, "open_start_after_s": 90},
              "layout_assets": {"rs_pre": {"start2": "w/rs/start2.bin", "visible_places": "w/rs/vp.json"}}}},
            "users": {"desktop": {"name": "mios", "password": "hidden"}, "service_account": {"name": "svc"}},
            "registry": [
              {"owner": "start.folders", "hive": "SOFTWARE", "key": "K\\Start", "name": "AllowPinnedFolderNetwork", "type": "REG_DWORD", "data": 1},
              {"owner": "start.pins", "hive": "SOFTWARE", "key": "K\\Start", "name": "ConfigureStartPins", "type": "REG_SZ", "data": "{\"pinnedList\":[]}"},
              {"owner": "other", "hive": "SYSTEM", "key": "K", "name": "X", "type": "REG_SZ", "data": "hidden"}]}"#,
        )
        .unwrap()
    }

    /// `doc` with the value at `path` replaced.
    fn with(mut doc: Value, path: &str, value: impl Into<Value>) -> Value {
        let (up, last) = path.rsplit_once('.').unwrap_or(("", path));
        let mut node = &mut doc;
        for key in up.split('.').filter(|key| !key.is_empty()) {
            node = node.as_dict_mut().unwrap().get_mut(key).unwrap();
        }
        node.as_dict_mut().unwrap().insert(last, value);
        doc
    }

    /// A tree with the capture script.
    fn tree(dir: &Path) -> PathBuf {
        let scripts = dir.join("src").join(SCRIPT_DIR);
        fs::create_dir_all(&scripts).unwrap();
        fs::write(scripts.join(SCRIPT), "script").unwrap();
        dir.join("src")
    }

    #[test]
    fn the_job_is_the_start_policy_without_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let (tree, job) = (tree(dir.path()), dir.path().join("a/job"));
        fs::create_dir_all(job.join("stale")).unwrap();
        capture_job(&doc(), Some("rs_pre"), &job, &tree).unwrap();
        let expected = r#"{
  "family": "rs_pre",
  "family_source": "BuildBranch",
  "logon_timeout_s": 900,
  "open_start_after_s": 90,
  "pins": [],
  "registry": [
    {
      "data": 1,
      "key": "K\\Start",
      "name": "AllowPinnedFolderNetwork",
      "type": "REG_DWORD"
    },
    {
      "data": "{\"pinnedList\":[]}",
      "key": "K\\Start",
      "name": "ConfigureStartPins",
      "type": "REG_SZ"
    }
  ],
  "schema": "mios-xbox-capture-job/1",
  "settle_s": 60,
  "user": "mios-capture"
}"#;
        assert_eq!(
            fs::read_to_string(job.join("capture.json")).unwrap(),
            expected
        );
        assert_eq!(fs::read(job.join(SCRIPT)).unwrap(), b"script");
        assert_eq!(fs::read_dir(&job).unwrap().count(), 2);
        assert_eq!(fs::metadata(&job).unwrap().mode() & 0o777, 0o700);

        let refused = |doc: Value| capture_job(&doc, None, &job, &tree).unwrap_err().0;
        let user = "windows.xbox.start.capture.user";
        for (name, why) in [
            ("SVC", "'SVC' collides with a real account of the image"),
            ("mios", "'mios' collides with a real account of the image"),
            (
                "Administrator",
                "'Administrator' collides with a real account of the image",
            ),
            ("a b", "'a b' is not a valid local account name"),
            ("", "'' is not a valid local account name"),
            (
                "xxxxxxxxxxxxxxxxxxxxx",
                "'xxxxxxxxxxxxxxxxxxxxx' is not a valid local account name",
            ),
        ] {
            assert_eq!(
                refused(with(doc(), "spec.start.capture.user", name)),
                format!("{user} {why}")
            );
        }
        assert_eq!(
            refused(with(doc(), "spec.start.capture", Value::Null)),
            "windows.xbox.start.capture missing"
        );
        let rows = doc()["registry"].rows().to_vec();
        assert_eq!(
            refused(with(doc(), "registry", rows[..1].to_vec())),
            "xbox-spec.json has no start.pins / start.folders registry items"
        );
        for (field, value) in [
            ("hive", "SYSTEM"),
            ("delete", "yes"),
            ("type", "REG_BINARY"),
        ] {
            let bad = vec![rows[0].clone(), with(rows[1].clone(), field, value)];
            assert_eq!(
                refused(with(doc(), "registry", bad)),
                "Start policy item start.pins:ConfigureStartPins is not a SOFTWARE value"
            );
        }
    }

    #[test]
    fn the_live_settings_give_the_capture_its_policy() {
        let dir = tempfile::tempdir().unwrap();
        let (merged, doc) = live();
        capture_job(
            &doc,
            Some("rs_prerelease"),
            &dir.path().join("job"),
            &repo(),
        )
        .unwrap();
        let text = fs::read_to_string(dir.path().join("job/capture.json")).unwrap();
        for role in ["desktop", "builtin_administrator"] {
            let secret = doc["users"][role]["password"].text();
            assert!(!secret.is_empty() && !text.contains(secret), "{role}");
        }
        let (job, start) = (Value::parse_json(&text).unwrap(), &doc["spec"]["start"]);
        assert_eq!(job["family"].text(), "rs_prerelease");
        assert_eq!(job["user"], start["capture"]["user"]);
        let data = |name: &str| {
            let mut rows = job["registry"].rows().iter();
            rows.find(|row| row["name"].text() == name)
                .map(|row| &row["data"])
        };
        let pins = Value::parse_json(data("ConfigureStartPins").unwrap().text()).unwrap();
        assert_eq!(pins, dict! {"pinnedList" => &start["pins"]});
        for folder in start["folders_universe"].rows() {
            let on = data(&format!("{}{folder}", start["folder_policy_prefix"])).unwrap();
            let want = start["folders"].rows().contains(folder);
            assert_eq!(*on == Value::Int(1), want, "{folder}");
        }

        for (table, key) in [("start.capture", "settle_s"), ("gate", "negative_controls")] {
            let mut merged = merged.clone();
            let table = at_mut(&mut merged, &format!("windows.xbox.{table}"));
            table.as_dict_mut().unwrap().remove(key).unwrap();
            let error = render(&merged, None).unwrap_err().to_string();
            assert!(error.contains(key), "{error}");
        }
    }

    /// The script runs on Windows alone: here it must parse, refuse before it changes anything, and keep its secret.
    #[test]
    fn the_capture_script_refuses_first_and_keeps_its_secret() {
        let path = repo().join(SCRIPT_DIR).join(SCRIPT);
        let text = fs::read_to_string(&path).unwrap();
        let at = |what: &str| text.find(what).unwrap_or_else(|| panic!("no {what}"));
        assert!(at("capture refused") < at("New-LocalUser"));
        assert!(at("capture refused") < at("Remove-ItemProperty"));
        for needed in [
            "RandomNumberGenerator",
            "$secret = $null",
            "StartupToGamingHome",
        ] {
            at(needed);
        }
        for legacy in [
            "'TaskbarAl' -Value 0",
            "Start_ShowDownloads",
            "LayoutModification.xml' -Value",
            "ForceUnsigned",
        ] {
            assert!(!text.contains(legacy), "{legacy}");
        }
        // Windows refuses a longer account description.
        let described = regex::Regex::new(r"-Description\s+'([^']*)'").unwrap();
        for found in described.captures_iter(&text) {
            assert!(found[1].chars().count() <= 48, "{}", &found[1]);
        }
        for line in text.lines().filter(|line| line.contains("$secret")) {
            for leak in [
                "Write-",
                "ConvertTo-Json",
                "$rec",
                "Out-File",
                "Add-Content",
            ] {
                assert!(!line.contains(leak), "{line}");
            }
        }
        assert_parses(&path);
    }

    const DATA: &[u8] = b"blob\0\x01";

    fn record() -> Value {
        Value::parse_json(
            r#"{"schema": "mios-xbox-start-capture/1", "status": "done", "family": "RS_pre", "build": "29683", "ubr": 1000,
            "start2_sha256": "5B56EC25E489357AE30B51BF7FF459FFC6E3AEF776AC5C1FD169655F71B40E38", "start2_size": 6,
            "pinned_export": {"pinnedList": []}, "visible_places": null, "opened_start": false,
            "policy_observed": [{"key": "k\\start", "name": "ALLOWPinnedFolderNetwork", "value": 1},
                                {"key": "K\\Start", "name": "ConfigureStartPins", "value": "{\"pinnedList\":[]}"}]}"#,
        )
        .unwrap()
    }

    #[test]
    fn every_defect_of_a_capture_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let verify = |record: Value, data: &[u8], family| {
            let text = format!("\u{feff}{}", record.json().dumps(false, true));
            fs::write(dir.path().join("capture.json"), text).unwrap();
            fs::write(dir.path().join("start2.bin"), data).unwrap();
            verify_capture(dir.path(), &doc(), family)
        };
        let missing = verify_capture(dir.path(), &doc(), None).unwrap_err().0;
        assert!(missing.starts_with("capture output unreadable ("));
        assert!(missing.contains("capture.json: "), "{missing}");
        let (_, data, key) = verify(record(), DATA, Some("rs_PRE")).unwrap();
        assert_eq!((&data[..], &key[..]), (DATA, "rs_pre"));
        let changed = |path: &str, value: Value| with(record(), path, value);
        let observed = record()["policy_observed"].rows()[..1].to_vec();
        let off = vec![with(observed[0].clone(), "value", 0)];
        for (record, data, family, why) in [
            (
                changed("status", "x".into()),
                DATA,
                None,
                "capture.json is not a finished mios-xbox-start-capture/1 record",
            ),
            (
                changed("family", "".into()),
                DATA,
                None,
                "capture record names no build family",
            ),
            (
                changed("family", "zz".into()),
                DATA,
                Some("rs_pre"),
                "captured family 'zz' is not the image family 'rs_pre'",
            ),
            (
                changed("family", "zz".into()),
                DATA,
                None,
                "captured family 'zz' has no [windows.xbox.start.layout_assets.zz] in the SSOT",
            ),
            (record(), b"", None, "start2.bin size 0 is implausible"),
            (
                record(),
                b"blob\0\x02",
                None,
                "start2.bin differs from its capture record",
            ),
            (
                changed("start2_size", 7.into()),
                DATA,
                None,
                "start2.bin differs from its capture record",
            ),
            (
                changed("pinned_export", Value::dict()),
                DATA,
                None,
                "capture record has no exported Start layout (pinnedList)",
            ),
            (
                changed("pinned_export.pinnedList", vec!["a"].into()),
                DATA,
                None,
                "captured Start grid has 1 pins; windows.xbox.start.pins has 0",
            ),
            (
                changed("pinned_export.pinnedList", dict! {"desktopAppLink" => "x"}),
                DATA,
                None,
                "captured Start grid has 1 pins; windows.xbox.start.pins has 0",
            ),
            (
                changed("policy_observed", off.into()),
                DATA,
                None,
                "Start policy k\\start\\allowpinnedfoldernetwork was not in effect during the capture",
            ),
            (
                changed("policy_observed", observed.into()),
                DATA,
                None,
                "Start policy k\\start\\configurestartpins was not in effect during the capture",
            ),
        ] {
            assert_eq!(verify(record, data, family).unwrap_err().0, why);
        }
        let pins = with(doc(), "spec.start.pins", vec!["a"]);
        verify(record(), DATA, None).unwrap();
        assert!(verify_capture(dir.path(), &pins, None).is_err());
        verify(
            changed("pinned_export.pinnedList", vec!["a"].into()),
            DATA,
            None,
        )
        .unwrap_err();
        verify_capture(dir.path(), &pins, None).unwrap();
    }

    #[test]
    fn installed_assets_are_checked_against_their_record() {
        let dir = tempfile::tempdir().unwrap();
        let check = |family| check_assets(&doc(), family, dir.path());
        assert_eq!(
            check("zz").unwrap(),
            "image build family 'zz' has no [windows.xbox.start.layout_assets.zz]"
        );
        assert_eq!(
            check("rs_PRE").unwrap(),
            "w/rs/start2.bin (family rs_pre) is not captured yet"
        );
        let path = install_assets(&doc(), "rs_pre", &record(), DATA, dir.path(), "w1").unwrap();
        assert_eq!(path, dir.path().join("w/rs/vp.json"));
        let expected = r#"{
  "build": "29683",
  "captured_at": null,
  "captured_on": "w1",
  "edition": null,
  "family": "rs_pre",
  "family_source": null,
  "folders": [
    "Network"
  ],
  "neutralized_legacy": null,
  "opened_start": false,
  "pinned_export": {
    "pinnedList": []
  },
  "policy_observed": [
    {
      "key": "k\\start",
      "name": "ALLOWPinnedFolderNetwork",
      "value": 1
    },
    {
      "key": "K\\Start",
      "name": "ConfigureStartPins",
      "value": "{\"pinnedList\":[]}"
    }
  ],
  "schema": "mios-xbox-start-capture/1",
  "start2": "w/rs/start2.bin",
  "start2_sha256": "5b56ec25e489357ae30b51bf7ff459ffc6e3aef776ac5c1fd169655f71b40e38",
  "start2_size": 6,
  "ubr": 1000,
  "visible_places": null,
  "visible_places_note": "Windows wrote no VisiblePlaces value: the Start folder row is enforced by the start.folders policy (Policy CSP AllowPinnedFolder*), which was in effect during the capture (policy_observed)"
}
"#;
        let good = fs::read_to_string(&path).unwrap();
        assert_eq!(good, expected);
        assert_eq!(check("rs_PRE"), None);
        let blob = dir.path().join("w/rs/start2.bin");
        for (path, mode) in [
            (&path, 0o644),
            (&blob, 0o644),
            (&dir.path().join("w"), 0o755),
        ] {
            assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, mode);
        }
        assert_eq!(fs::read_dir(dir.path().join("w/rs")).unwrap().count(), 2);
        for (from, to, why) in [
            ("{", "", "Start layout assets of family rs_pre unreadable ("),
            (
                "rs_pre\"",
                "ge\"",
                "w/rs/vp.json is not the capture record of family rs_pre",
            ),
            (
                "\"pinnedList\": []",
                "\"pinnedList\": [1]",
                "the captured Start grid of family rs_pre is not",
            ),
            (
                "\"pinnedList\": []",
                "\"pinnedList\": {\"a\": 1}",
                "the captured Start grid of family rs_pre is not",
            ),
            (
                "\"pinned_export\": {",
                "\"pinned_export\": 1, \"x\": {",
                "the captured Start grid of family rs_pre is not",
            ),
            (
                "5b56",
                "0000",
                "w/rs/start2.bin differs from its capture record",
            ),
        ] {
            fs::write(&path, good.replacen(from, to, 1)).unwrap();
            let got = check("rs_pre").unwrap();
            assert!(got.starts_with(why), "{got}");
        }
        fs::write(&path, &good).unwrap();
        assert_eq!(
            (fs::read(&blob).unwrap(), check("rs_pre")),
            (DATA.to_vec(), None)
        );
        fs::write(&blob, [DATA, b"tamper"].concat()).unwrap();
        let altered = "w/rs/start2.bin differs from its capture record";
        assert!(check("rs_pre").unwrap().starts_with(altered));
        fs::remove_file(&path).unwrap();
        let gone = "w/rs/vp.json (family rs_pre) is not captured yet";
        assert_eq!(check("rs_pre").unwrap(), gone);
    }

    /// Answers like virsh, the disk tools and the guest, and records what was asked.
    #[derive(Clone, Default)]
    struct Fake {
        log: Rc<RefCell<Vec<String>>>,
        base: String,
        broken: bool,
        panics: bool,
        stuck: bool,
        /// The restarts before this session opened.
        boot: usize,
    }

    impl Fake {
        fn asked(&self, what: &str) -> usize {
            self.log
                .borrow()
                .iter()
                .filter(|line| line.contains(what))
                .count()
        }
    }

    impl PowerShell for Fake {
        fn run_ps(&self, script: &str) -> winrm::Result<Reply> {
            self.log.borrow_mut().push(script.to_owned());
            let collect = script.contains("-Phase collect");
            assert!(!(self.panics && collect), "stop");
            assert!(!collect || self.boot == 1, "collected from the old boot");
            let out = match script {
                s if s.contains("LastBootUpTime") => format!("boot-{}", self.boot),
                _ if collect && self.broken => {
                    return Ok(Reply {
                        status_code: 1,
                        std_err: b"no layout".to_vec(),
                        ..Default::default()
                    });
                }
                _ => " ok\n".into(),
            };
            Ok(Reply {
                std_out: out.into_bytes(),
                ..Default::default()
            })
        }
        fn run_ps_input(&self, script: &str, _: &str) -> winrm::Result<Reply> {
            self.run_ps(script)
        }
    }

    type Worked<T> = std::result::Result<T, WorkerError>;

    impl Host for Fake {
        fn run(&self, argv: &[&str]) -> (i32, String) {
            let up = self.asked("start worker") > self.asked("shutdown worker");
            let (code, out) = match argv {
                [.., "domstate", "worker"] if up => (0, "running"),
                [.., "domstate", "worker"] if self.asked(" define ") == 0 => (1, ""),
                [.., "domstate", _] => (0, "shut off"),
                [.., "dumpxml", "--inactive", _] => (0, &self.base[..]),
                [.., "domifaddr", _, _, _] => (0, "vnet0 52:54:00 ipv4 127.0.0.1/24"),
                ["qemu-img", .., disk, "9G"] | ["qemu-img", .., disk] => {
                    fs::write(disk, "x").unwrap();
                    (0, "")
                }
                _ => (0, ""),
            };
            self.log.borrow_mut().push(argv.join(" "));
            (code, out.into())
        }
        fn sleep(&self, _: Duration) {
            std::thread::sleep(Duration::from_millis(5));
        }
        fn mem_available_gib(&self) -> Worked<f64> {
            Ok(64.0)
        }
        fn watchdog_inactive(&self) -> Worked<bool> {
            Ok(true)
        }
        fn qemu_access(&self, _: &WorkerConfig, _: bool) -> Worked<()> {
            Ok(())
        }
        fn session(&self, _: &WorkerConfig, _: Ipv4Addr) -> Worked<Box<dyn PowerShell>> {
            let boot = if self.stuck {
                0
            } else {
                self.asked("shutdown.exe")
            };
            Ok(Box::new(Fake {
                boot,
                ..self.clone()
            }))
        }
    }

    #[test]
    fn the_worker_is_removed_whether_the_capture_works_or_not() {
        for end in ["done", "broken", "panics", "stuck"] {
            let [broken, panics, stuck] = ["broken", "panics", "stuck"].map(|bad| bad == end);
            let limit = if stuck { 1 } else { 5 };
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().display();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let spec = format!(
                r#"{{"spec": {{"vm": {{"name": "target", "worker": {{"name": "worker", "overlay_of": "base", "memory_gib": 8,
                "gpu_passthrough": false, "vcpus": 6, "credential_source": "base-answer-file", "base_answer_file": "/none"}}}},
                "build": {{"work_root": "{root}", "memory_headroom_gib": 6, "exchange_disk_gib": 9, "worker_boot_timeout_s": {limit},
                "worker_build_timeout_s": 5, "worker_poll_s": 1, "extract_memsize_mib": 768}},
                "probe": {{"winrm_port": {port}, "transport": "ntlm", "operation_timeout_s": 120, "read_timeout_s": 180}}}}}}"#
            );
            let work = dir.path().join("w");
            let cfg = WorkerConfig::from_spec(&Value::parse_json(&spec).unwrap(), &work).unwrap();
            let vars = dir.path().join("VARS.fd");
            fs::write(&vars, "vars").unwrap();
            let base = format!(
                "<domain type='kvm'><name>base</name><os firmware='efi'><type machine='q35'>hvm</type><nvram>{}</nvram></os>\
                 <cpu mode='host-passthrough'/><devices><disk type='file' device='disk'><driver name='qemu' type='qcow2'/>\
                 <source file='/base.qcow2'/><target dev='vda' bus='virtio'/></disk></devices></domain>",
                vars.display()
            );
            let host = Fake {
                base,
                broken,
                panics,
                stuck,
                ..Default::default()
            };
            let (job, dest) = (dir.path().join("job"), dir.path().join("copy"));
            capture_job(&doc(), None, &job, &tree(dir.path())).unwrap();
            fs::create_dir(&dest).unwrap();
            fs::write(dest.join("stale"), "").unwrap();
            let said = RefCell::new(Vec::new());
            let log = |line: &str| said.borrow_mut().push(line.to_owned());
            let run = || run_capture(&cfg, &job, &dest, &host, &log);
            let done = catch_unwind(AssertUnwindSafe(run));
            assert_eq!(done.is_err(), panics);
            let mut lines = vec![
                "capture: worker worker started",
                "capture: ok",
                "capture: prepare ok",
                "capture: worker rebooted into the capture account's autologon",
                "capture: collect 2 bytes of record",
            ];
            lines.truncate(match end {
                "done" => 5,
                "stuck" => 3,
                _ => 4,
            });
            match done {
                Ok(Err(e)) if stuck => assert!(e.0.contains("did not come back"), "{e}"),
                Ok(Err(e)) => assert_eq!(e.0, "worker command failed rc=1: no layout"),
                Ok(Ok(out)) => assert!(end == "done" && out == dest.join("out")),
                Err(_) => {}
            }
            assert_eq!(*said.borrow(), lines);
            assert!(!job.exists() && !dest.join("stale").exists());
            assert_eq!(fs::read_dir(&work).unwrap().count(), 0);
            let asked = host.log.borrow().join("\n");
            let steps = [
                "--rw",
                " define ",
                "start worker",
                "quiesced",
                "-Phase prepare",
                "shutdown.exe",
                "-Phase collect",
                "shutdown worker",
                "--ro",
                "undefine worker",
            ];
            let mut from = 0;
            for step in steps
                .into_iter()
                .filter(|s| !stuck || !s.contains("collect"))
            {
                from += asked[from..]
                    .find(step)
                    .unwrap_or_else(|| panic!("{step} is out of order in {asked}"));
            }
        }
    }
}
