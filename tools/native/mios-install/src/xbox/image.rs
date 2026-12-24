// AI-hint: Reads a Windows image offline for the Xbox gate: wimlib and hivex commands, the image for an edition, and everything the gate can observe in it.
// AI-related: usr/libexec/mios/win/xbox/conform.py, tools/native/mios-install/src/xbox/observe.rs, tools/native/mios-install/src/xbox/items.rs
use super::{
    items::{Finding, START2_TARGET},
    observe::{
        bounded_walk, is_answer_file, parse_admx, parse_answer_file, parse_reg_text, parse_script,
        read_text, Observations, SCRIPT_EXT,
    },
    value::{repr, Value},
};
use mios_runtime::support::{self, Finished, Outcome};
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    io::ErrorKind,
    path::Path,
    sync::LazyLock,
    time::Duration,
};

pub const TOOLS: &[mios_runtime::Tool] = &[];

const TOOL_TIMEOUT: Duration = Duration::from_secs(600);
pub const WINDOWSAPPS: &str = "/Program Files/WindowsApps";
/// The image's Remote Desktop Services administrative template.
pub const TS_ADMX: &str = "/Windows/PolicyDefinitions/TerminalServer.admx";
const DRIVER_STORE: &str = "/Windows/System32/DriverStore/FileRepository";
/// Windows-defined places the pipeline stages payloads; the spec adds its own.
const STAGING_ROOTS: &[&str] = &["/Windows/Setup/Scripts", "/ProgramData/MiOS"];
/// Scope, image path, export prefix.
const HIVES: [(&str, &str, &str); 3] = [
    (
        "software",
        "/Windows/System32/config/SOFTWARE",
        r"HKEY_LOCAL_MACHINE\SOFTWARE",
    ),
    (
        "system",
        "/Windows/System32/config/SYSTEM",
        r"HKEY_LOCAL_MACHINE\SYSTEM",
    ),
    (
        "user",
        "/Users/Default/NTUSER.DAT",
        r"HKEY_USERS\DefaultUser",
    ),
];
const CBS_FEATURES: &str =
    r"Microsoft\Windows\CurrentVersion\Component Based Servicing\Notifications\OptionalFeatures";
const CURRENT_VERSION: &str = r"Microsoft\Windows NT\CurrentVersion";

fn pattern(text: &str) -> Regex {
    Regex::new(text).unwrap_or_else(|e| panic!("{text}: {e}"))
}

/// `Name_Version_Arch_ResourceId_PublisherId`: the folder of a provisioned package.
static PACKAGE_DIR: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)^([A-Z0-9][A-Z0-9.\-]*)_[^_/]+_[^_/]*_[^_/]*_([a-z0-9]{13})$"));
/// A `Setup\CmdLine` that replaces Windows Setup's own first-boot command with a script hook.
pub static SETUP_HOOK_RE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)setupcomplete|\bcmd(?:\.exe)?\s+/[ck]\b"));
pub static SCRIPT_REF_RE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)[\w.\-]+\.(?:ps1|cmd|bat|vbs)\b"));

/// One process per hive reads single keys, so a 100 MB SOFTWARE hive is opened once and never exported whole.
const HIVEX_KEYS: &str = r#"
use strict; use warnings; use Win::Hivex;
my ($file, $prefix, @keys) = @ARGV;
my $h = Win::Hivex->open($file);
print "Windows Registry Editor Version 5.00\n\n";
KEY: for my $k (@keys) {
  my $n = $h->root();
  for my $part (grep { length } split /\\/, $k) {
    $n = $h->node_get_child($n, $part);
    next KEY unless $n;
  }
  print "[$prefix$k]\n";
  for my $v ($h->node_values($n)) {
    my $name = $h->value_key($v);
    my ($t, $data) = $h->value_value($v);
    $name =~ s/\\/\\\\/g; $name =~ s/"/\\"/g;
    my $nm = length($name) ? "\"$name\"" : "@";
    printf "%s=hex(%x):%s\n", $nm, $t, join(",", map { sprintf "%02x", ord } split //, $data);
  }
  print "\n";
}
"#;

/// A tool is missing, failed or timed out.
#[derive(Debug)]
pub struct ToolError(pub String);

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ToolError {}

fn failed<T>(why: String) -> Outcome<T> {
    Err(ToolError(why).into())
}

fn run(argv: &[&str]) -> Outcome<Finished> {
    match support::run(argv, None, Some(TOOL_TIMEOUT)) {
        Ok(done) if done.timed_out => failed(format!("{} timed out", argv[0])),
        Err(e) if e.kind() == ErrorKind::NotFound => failed(format!("{} not installed", argv[0])),
        done => done.map_err(|e| format!("{}: {e}", argv[0]).into()),
    }
}

fn run_ok(argv: &[&str]) -> Outcome<String> {
    let done = run(argv)?;
    if done.code != 0 {
        let (what, why) = (argv[..2].join(" "), complaint(&done, 300));
        return failed(format!("{what} failed rc={}: {why}", done.code));
    }
    Ok(String::from_utf8(done.stdout)?)
}

fn complaint(done: &Finished, limit: usize) -> String {
    let text = String::from_utf8_lossy(&done.stderr);
    text.trim().chars().take(limit).collect()
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or_default()
}

/// The images of a WIM or ESD, or the one at `index`: lower-case field -> value.
fn wim_images(wim: &str, index: Option<i64>) -> Outcome<Vec<BTreeMap<String, String>>> {
    let index = index.map(|index| index.to_string());
    let mut argv = vec!["wimlib-imagex", "info", wim];
    argv.extend(index.as_deref());
    let mut images: Vec<BTreeMap<_, _>> = Vec::new();
    for (key, value) in run_ok(&argv)?.lines().filter_map(|l| l.split_once(':')) {
        let key = key.trim().to_lowercase();
        if key == "index" {
            images.push(BTreeMap::new());
        }
        if let Some(image) = images.last_mut() {
            image.insert(key, value.trim().to_owned());
        }
    }
    Ok(images)
}

/// The one image whose Edition ID is the spec's `source.edition`, in any case.
pub fn pick_index(wim: &str, edition: &str) -> Outcome<i64> {
    let wanted = edition.to_lowercase();
    let mut images = wim_images(wim, None)?;
    images.retain(|image| {
        image
            .get("edition id")
            .map_or("", String::as_str)
            .to_lowercase()
            == wanted
    });
    match &images[..] {
        [image] => Ok(image["index"].parse()?),
        hits => failed(format!(
            "{} images with Edition ID {} in {}; pass --index",
            hits.len(),
            repr(edition),
            base_name(wim)
        )),
    }
}

/// Every path at and below `path`, or none when the image has no such path.
fn wim_dir(wim: &str, index: i64, path: &str) -> Outcome<Vec<String>> {
    let (index, path) = (index.to_string(), format!("--path={path}"));
    let done = run(&["wimlib-imagex", "dir", wim, &index, &path])?;
    if done.code != 0 {
        return Ok(Vec::new());
    }
    let listing = String::from_utf8(done.stdout)?;
    let lines = listing.lines().map(str::trim);
    Ok(lines.filter(|l| !l.is_empty()).map(str::to_owned).collect())
}

/// Extract `paths` (globs allowed) below `dest`; a path the image does not have is skipped.
pub fn wim_extract(wim: &str, index: i64, paths: &[&str], dest: &Path) -> Outcome<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let (index, dest) = (index.to_string(), format!("--dest-dir={}", dest.display()));
    let head = ["wimlib-imagex", "extract", wim, &index];
    let tail = [&dest, "--preserve-dir-structure", "--no-acls", "--nullglob"];
    run_ok(&[&head, paths, &tail].concat()).map(drop)
}

/// The values of single hive keys as .reg text; an absent key is left out.
pub fn hive_keys(hive: &Path, prefix: &str, keys: &[&str]) -> Outcome<String> {
    let file = hive.to_string_lossy();
    let done = run(&[&["perl", "-e", HIVEX_KEYS, &file, prefix], keys].concat())?;
    if done.code != 0 {
        let (name, why) = (base_name(&file), complaint(&done, 200));
        return failed(format!("Win::Hivex read of {name} failed: {why}"));
    }
    Ok(String::from_utf8(done.stdout)?)
}

/// A whole hive as .reg text.
fn hive_export(hive: &Path, prefix: &str) -> Outcome<String> {
    let file = hive.to_string_lossy();
    let done = run(&["hivexregedit", "--export", "--prefix", prefix, &file, "\\"])?;
    if done.code != 0 {
        let (name, why) = (base_name(&file), complaint(&done, 200));
        return failed(format!("hivexregedit failed on {name} \\: {why}"));
    }
    Ok(String::from_utf8(done.stdout)?)
}

/// `path` below its hive's root; an offline SYSTEM hive has no CurrentControlSet.
fn offline_key(scope: &str, path: &str) -> String {
    let mut parts: Vec<_> = path.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    if let Some(first) = parts.first_mut().filter(|_| scope == "system") {
        if first.eq_ignore_ascii_case("currentcontrolset") {
            *first = "ControlSet001";
        }
    }
    format!("\\{}", parts.join("\\"))
}

/// Lower-case family names of the packages in a listing of `WINDOWSAPPS`.
pub fn windowsapps_families(listing: &[impl AsRef<str>]) -> BTreeSet<String> {
    let family = |entry: &str| {
        let entry = entry.replace('\\', "/");
        let below = match entry.split_at_checked(WINDOWSAPPS.len()) {
            Some((head, rest)) if head.eq_ignore_ascii_case(WINDOWSAPPS) => rest,
            _ => &entry,
        };
        let top = below.trim_matches('/').split('/').next()?;
        let found = PACKAGE_DIR.captures(top)?;
        Some(format!("{}_{}", &found[1], &found[2]).to_lowercase())
    };
    listing.iter().filter_map(|e| family(e.as_ref())).collect()
}

/// The image paths the spec's items are checked against.
fn wanted_files(items: &[Value]) -> Vec<String> {
    let rooted = |path: &str| format!("/{}", path.trim_start_matches('/'));
    let mut files: Vec<String> = HIVES.iter().map(|hive| hive.1.to_owned()).collect();
    files.extend([
        "/Windows/Setup/Scripts/*".into(),
        format!("{DRIVER_STORE}/*/*.inf"),
        "/Windows/Panther/unattend.xml".into(),
        "/Windows/System32/Sysprep/unattend.xml".into(),
    ]);
    for item in items {
        let named = |key: &str| item.get(key).filter(|v| v.truthy()).map(Value::text);
        match item["kind"].text() {
            "component" => {
                files.push(rooted(item["path"].text()));
                let task = named("task").map(|task| task.replace('\\', "/"));
                files.extend(task.map(|task| format!("/Windows/System32/Tasks/{task}")));
            }
            "file_hash" => files.push(rooted(item["path"].text())),
            "capability" => {
                files.extend(named("proof").map(|proof| rooted(&proof.replace('\\', "/"))));
            }
            "build_family" => {
                let target = item.get("start2_target").map_or(START2_TARGET, Value::text);
                files.push(format!("/{target}"));
            }
            "gpu_step" => files.extend(named("spec_path").map(rooted)),
            "reg" if named("policy").is_some() && !files.iter().any(|f| f == TS_ADMX) => {
                files.push(TS_ADMX.into());
            }
            _ => {}
        }
    }
    files
}

/// Record the values of the image's extracted hives below `tree`.
fn read_hives(tree: &Path, items: &[Value], obs: &mut Observations) -> Outcome<Vec<&'static str>> {
    let mut absent = Vec::new();
    for (scope, path, prefix) in HIVES {
        let hive = tree.join(&path[1..]);
        if !hive.is_file() {
            absent.push(path);
            continue;
        }
        if scope == "user" {
            // Small, so all of it is exported: the deny-list then sees every value.
            parse_reg_text(&hive_export(&hive, prefix)?, "NTUSER.DAT", obs)?;
            continue;
        }
        // The deny-list reads keys the spec does not name; SYSTEM\Setup holds the first-boot command.
        let mut keys = if scope == "system" {
            BTreeSet::from([offline_key(scope, "Setup")])
        } else {
            let explorer = r"Policies\Microsoft\Windows\Explorer";
            BTreeSet::from([explorer, CURRENT_VERSION].map(|key| offline_key(scope, key)))
        };
        for item in items {
            match item["kind"].text() {
                "reg" if item["scope"].text() == scope => {
                    keys.insert(offline_key(scope, item["path"].text()));
                }
                "feature" if scope == "software" => {
                    let name = item["name"].text();
                    keys.insert(offline_key(scope, &format!(r"{CBS_FEATURES}\{name}")));
                }
                _ => {}
            }
        }
        let keys: Vec<_> = keys.iter().map(String::as_str).collect();
        parse_reg_text(&hive_keys(&hive, prefix, &keys)?, base_name(path), obs)?;
    }
    Ok(absent)
}

/// What the gate can observe in image `index`. The files it needs are left extracted in `workdir`.
/// `staging_roots` replaces the default ones unless empty.
pub fn collect_image(
    wim: &str,
    index: i64,
    items: &[Value],
    workdir: &Path,
    answer: Option<&Path>,
    staging_roots: &[String],
) -> Outcome<Observations> {
    let mut obs = Observations::default();
    let mut info = wim_images(wim, Some(index))?.pop().unwrap_or_default();
    obs.build = info.remove("build").filter(|build| !build.is_empty());
    let tree = workdir.join("extract");
    fs::create_dir_all(&tree)?;

    let mut roots = staging_roots.to_vec();
    if roots.is_empty() {
        roots.extend(STAGING_ROOTS.iter().map(|root| (*root).to_owned()));
    }
    for item in items.iter().filter(|i| i["kind"].text() == "component") {
        if let Some((folder, _)) = item["path"].text().rsplit_once('/') {
            let root = format!("/{folder}");
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    for root in &roots {
        let paths = wim_dir(wim, index, root)?;
        let paths = paths
            .iter()
            .map(|p| p.trim_start_matches('/').to_lowercase());
        obs.listing.extend(paths);
    }

    let files = wanted_files(items);
    let files: Vec<_> = files.iter().map(String::as_str).collect();
    wim_extract(wim, index, &files, &tree)?;
    let admx = tree.join(&TS_ADMX[1..]);
    if admx.is_file() {
        obs.admx = Some(parse_admx(&read_text(&admx)?)?);
    }
    for hive in read_hives(&tree, items, &mut obs)? {
        let what = format!("{hive} not in image index {index}");
        let finding = Finding::new("image.hive-missing", what, base_name(wim));
        obs.findings.push(finding);
    }
    let features = format!("{}\\", CBS_FEATURES.to_lowercase());
    let version = CURRENT_VERSION.to_lowercase();
    for o in obs.reg.iter().filter(|o| o.scope == "software") {
        if o.path.starts_with(&features) && o.name == "selection" {
            let name = o.path.rsplit('\\').next().unwrap_or_default().to_owned();
            let on = o.value == Value::Int(1);
            let state = if on { "enabled" } else { "disabled" };
            let seen = obs.features.entry(name).or_default();
            seen.push((state, o.source.clone()));
        } else if o.path == version && o.name == "buildbranch" {
            obs.branch = Some(o.value.to_string());
        } else if o.path == version && o.name == "currentbuild" && obs.build.is_none() {
            obs.build = Some(o.value.to_string());
        }
    }

    let inbox = |item: &Value| item["kind"].text() == "appx" && item["inbox"].truthy();
    if items.iter().any(inbox) {
        obs.provisioned_apps = Some(windowsapps_families(&wim_dir(wim, index, WINDOWSAPPS)?));
    }
    for entry in wim_dir(wim, index, DRIVER_STORE)? {
        let package = entry.get(DRIVER_STORE.len()..).unwrap_or_default();
        let package = package.trim_matches('/').to_lowercase();
        if !package.is_empty() && !package.contains('/') {
            let base = package.split(".inf_").next().unwrap_or_default();
            obs.driver_bases.insert(base.to_owned());
        }
    }

    for (path, rel) in bounded_walk(&tree)? {
        let (lower, source) = (rel.to_lowercase(), format!("image:/{rel}"));
        if let Some(inf) = rel
            .strip_prefix(&DRIVER_STORE[1..])
            .filter(|inf| lower.ends_with(".inf") && inf.split('/').count() == 3)
        {
            let base = base_name(&lower);
            let base = base.strip_suffix(".inf").unwrap_or(base);
            obs.infs
                .insert(format!("{base}|{DRIVER_STORE}{inf}"), read_text(&path)?);
        } else if lower.starts_with("windows/setup/scripts/")
            && SCRIPT_EXT.iter().any(|ext| lower.ends_with(ext))
        {
            parse_script(&read_text(&path)?, &source, &mut obs);
        } else if lower.starts_with("windows/system32/tasks/") {
            obs.tasks.insert(base_name(&lower).to_owned());
        } else if lower.ends_with("unattend.xml") && is_answer_file(&path)? {
            parse_answer_file(&path, &source, &mut obs)?;
        }
        obs.add_file(lower, path);
    }
    if let Some(answer) = answer {
        let name = answer.file_name().unwrap_or_default().to_string_lossy();
        parse_answer_file(answer, &name, &mut obs)?;
    }
    Ok(obs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dict;

    fn put(root: &Path, rel: &str, bytes: &[u8]) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    /// An empty hive holds one root key and one security record; hivexregedit fills it, parents first.
    fn put_hive(root: &Path, rel: &str, reg: &str) {
        let mut hive = vec![0; 0x2000];
        for (at, word) in [
            (0x0, 0x66676572),
            (0x4, 0x1),
            (0x8, 0x1),
            (0x14, 0x1),
            (0x18, 0x5),
            (0x20, 0x1),
            (0x24, 0x20),
            (0x28, 0x1000),
            (0x2c, 0x1),
            (0x1fc, 0x66677556),
            (0x1000, 0x6e696268),
            (0x1008, 0x1000),
            (0x1020, 0xffffffa8),
            (0x1024, 0x2c6b6e),
            (0x1034, 0xffffffff),
            (0x1040, 0xffffffff),
            (0x1044, 0xffffffff),
            (0x104c, 0xffffffff),
            (0x1050, 0x78),
            (0x1054, 0xffffffff),
            (0x106c, 0x4),
            (0x1070, 0x544f4f52),
            (0x1078, 0xffffffd0),
            (0x107c, 0x6b73),
            (0x1080, 0x78),
            (0x1084, 0x78),
            (0x1088, 0x1),
            (0x108c, 0x14),
            (0x1090, 0x80040001),
            (0x10a8, 0xf58),
        ] {
            hive[at..at + 4].copy_from_slice(&u32::to_le_bytes(word));
        }
        put(root, rel, &hive);
        let path = root.join(rel);
        let argv = ["hivexregedit", "--merge", path.to_str().unwrap()];
        let mut text = String::from("Windows Registry Editor Version 5.00\n\n");
        for line in reg.lines() {
            if line.starts_with('[') {
                for (at, _) in line.match_indices('\\').skip(1) {
                    text += &format!("{}]\n\n", &line[..at]);
                }
            }
            text += &format!("{line}\n");
        }
        let done = support::run(&argv, Some(text.as_bytes()), None).unwrap();
        assert_eq!(done.code, 0, "{}", complaint(&done, 300));
    }

    fn have_tools() -> bool {
        let perl = support::run(&["perl", "-MWin::Hivex", "-e", "1"], None, None);
        let wimlib = support::run(&["wimlib-imagex", "--version"], None, None);
        let found = perl.is_ok_and(|done| done.code == 0) && wimlib.is_ok();
        if !found {
            eprintln!("skipped: wimlib-imagex or Win::Hivex is not installed");
        }
        found
    }

    #[test]
    fn a_real_image_yields_what_the_gate_checks() {
        if !have_tools() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("tree");
        let software = format!(
            "[\\{CURRENT_VERSION}]\n\"CurrentBuild\"=\"29683\"\n\"BuildBranch\"=\"br\"\n\n\
             [\\{CBS_FEATURES}\\NetFx3]\n\"Selection\"=dword:00000001\n\n[\\Unasked]\n\"a\"=\"b\"\n"
        );
        put_hive(&tree, "Windows/System32/config/SOFTWARE", &software);
        let user = "[\\Software\\Any]\n\"q\\\"b\"=dword:00000002\n";
        put_hive(&tree, "Users/Default/NTUSER.DAT", user);
        let store = "Windows/System32/DriverStore/FileRepository/Net.inf_amd64_01";
        put(&tree, &format!("{store}/Net.inf"), b"[Version]");
        put(&tree, &format!("{store}/net.sys"), b"x");
        let nested = format!("{store}/sub/Deep.inf");
        put(&tree, &nested, b"x");
        put(
            &tree,
            "Windows/Setup/Scripts/s.cmd",
            b"net localgroup Users bob /add\r\n",
        );
        put(&tree, "Windows/System32/Tasks/MiOS/T One", b"x");
        put(&tree, "opt/a/Tool.exe", b"x");
        put(&tree, "opt/a/other.exe", b"x");
        let app = "Program Files/WindowsApps/A.B_1.0_x64__8wekyb3d8bbwe/f";
        put(&tree, app, b"x");
        let wim = dir.path().join("i.wim");
        let (tree, wim) = (tree.to_str().unwrap(), wim.to_str().unwrap());
        run_ok(&["wimlib-imagex", "capture", tree, wim, "One", "--no-acls"]).unwrap();
        run_ok(&["wimlib-imagex", "append", tree, wim, "Two", "--no-acls"]).unwrap();
        let edition = ["--image-property", "WINDOWS/EDITIONID=Professional"];
        run_ok(&[&["wimlib-imagex", "info", wim, "2"][..], &edition].concat()).unwrap();
        assert_eq!(pick_index(wim, "professional").unwrap(), 2);
        assert_eq!(
            pick_index(wim, "Core").unwrap_err().to_string(),
            "0 images with Edition ID 'Core' in i.wim; pass --index"
        );

        let items = [
            dict! {"kind" => "component", "path" => "opt/a/Tool.exe", "task" => r"MiOS\T One"},
            dict! {"kind" => "file_hash", "path" => nested},
            dict! {"kind" => "feature", "name" => "NetFx3"},
            dict! {"kind" => "appx", "inbox" => true},
        ];
        let obs = collect_image(wim, 2, &items, dir.path(), None, &[]).unwrap();
        let reg: Vec<_> = obs.reg.iter().map(|o| (o.name.as_str(), o.scope)).collect();
        let software = ["currentbuild", "buildbranch", "selection"].map(|n| (n, "software"));
        assert_eq!(reg, [&software[..], &[("q\"b", "user")]].concat());
        assert_eq!(obs.features["netfx3"], [("enabled", "SOFTWARE:8".into())]);
        assert_eq!(obs.build.as_deref(), Some("29683"));
        assert_eq!(obs.branch.as_deref(), Some("br"));
        let missing =
            "image.hive-missing: /Windows/System32/config/SYSTEM not in image index 2 [i.wim]";
        assert_eq!(obs.findings.len(), 1);
        assert_eq!(obs.findings[0].to_string(), missing);
        assert!(obs.listing.contains("opt/a/other.exe"));
        assert!(obs.files.iter().any(|f| f.0 == "opt/a/tool.exe"));
        assert!(!obs.files.iter().any(|f| f.0 == "opt/a/other.exe"));
        assert_eq!(obs.driver_bases, BTreeSet::from(["net".into()]));
        let inf = format!("net|/{store}/Net.inf");
        assert_eq!(obs.infs, BTreeMap::from([(inf, "[Version]".into())]));
        assert_eq!(obs.tasks, BTreeSet::from(["t one".into()]));
        assert_eq!(obs.group_adds[0].2, "image:/Windows/Setup/Scripts/s.cmd:1");
        let apps = BTreeSet::from(["a.b_8wekyb3d8bbwe".into()]);
        assert_eq!(obs.provisioned_apps, Some(apps));
    }

    #[test]
    fn a_failed_tool_is_a_tool_error() {
        if !have_tools() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "SOFTWARE", b"not a hive");
        let hive = dir.path().join("SOFTWARE");
        let unread = hive_keys(&hive, "HKEY_LOCAL_MACHINE", &[]).unwrap_err();
        assert!(unread.is::<ToolError>());
        let unread = unread.to_string();
        assert!(unread.starts_with("Win::Hivex read of SOFTWARE failed: hivex_open:"));
        let absent = dir.path().join("none.wim");
        let refused = pick_index(absent.to_str().unwrap(), "Core").unwrap_err();
        assert!(refused.is::<ToolError>());
        let refused = refused.to_string();
        assert!(refused.starts_with("wimlib-imagex info failed rc=47: [ERROR] Can't open"));
        let missing = run(&["mios-no-such-tool"]).err().unwrap().to_string();
        assert_eq!(missing, "mios-no-such-tool not installed");
    }

    #[test]
    fn names_and_keys_are_read_as_windows_writes_them() {
        let families = windowsapps_families(&[
            "/Program Files/WindowsApps/Microsoft.Foo_1.0_x64__8wekyb3d8bbwe/a",
            r"\program files\windowsapps\B-c_1_neutral_~_8WEKYB3D8BBWE",
            "/Program Files/WindowsApps/Bad_x64",
        ]);
        let expected = ["b-c_8wekyb3d8bbwe", "microsoft.foo_8wekyb3d8bbwe"];
        assert_eq!(families, BTreeSet::from(expected.map(String::from)));
        let key = offline_key("system", r"/CurrentControlSet\\A/b");
        assert_eq!(key, r"\ControlSet001\A\b");
        assert_eq!(
            offline_key("software", r"CurrentControlSet\A"),
            r"\CurrentControlSet\A"
        );
        assert!(
            SETUP_HOOK_RE.is_match("CMD.exe  /c x")
                && !SETUP_HOOK_RE.is_match(r"oobe\windeploy.exe")
        );
    }
}
