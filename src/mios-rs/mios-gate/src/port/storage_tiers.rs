// AI-hint: Checks the storage and image tiers of mios.toml against what implements them: CephFS home mounts, first-boot images, the bootc image store and the VM import wrapper.
// AI-related: usr/share/mios/mios.toml, usr/lib/bootc/bound-images.d, usr/lib/mios/bake/plan.d/firstboot.list, usr/libexec/mios/mios-v2v-import
use super::support::{
    at, present, repr, repr_str, ssot, text, text_lossy, toml_file, under, Check, Ctx, SSOT,
};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use toml::{Table, Value};

pub const CHECKS: &[super::Named] = &[
    ("cephfs-ssot", |ctx| finish(cephfs_ssot(&ctx.root))),
    ("firstboot-tier", |ctx| finish(firstboot_tier(&ctx.root))),
    ("bound-image-store", |ctx| finish(bound_image_store(ctx))),
    ("v2v-import-ssot", |ctx| finish(v2v_import_ssot(&ctx.root))),
];
pub const TOOLS: &[super::Tool] = &[];

const CEPHFS: &str = "storage.cephfs";
const CEPHFS_SETUP: &str = "automation/firstboot/mios-cephfs-mount-setup.sh";
const HOME_MOUNT: &str = "usr/share/mios/systemd/home-@.mount.tmpl";
const HOME_AUTOMOUNT: &str = "usr/share/mios/systemd/home-@.automount.tmpl";
const FIRSTBOOT_LIST: &str = "usr/lib/mios/bake/plan.d/firstboot.list";
const FIRSTBOOT_CONSUMER: &str = "usr/libexec/mios/mios-ai-firstboot";
const QUADLETS: &str = "usr/share/containers/systemd";
const HOST_QUADLETS: &str = "etc/containers/systemd";
const BOUND_IMAGES: &str = "usr/lib/bootc/bound-images.d";
const STORE_OPTION: &str = "additionalimagestore=";
const V2V_WRAPPER: &str = "usr/libexec/mios/mios-v2v-import";

fn finish(outcome: Result<Check, String>) -> Check {
    outcome.unwrap_or_else(Check::cannot_run)
}

/// The table at `dotted`, empty when absent; anything else there is an error.
fn section(ssot: &Value, dotted: &str) -> Result<Table, String> {
    let mut here = ssot.as_table();
    for key in dotted.split('.') {
        here = match here.and_then(|table| table.get(key)) {
            None => return Ok(Table::new()),
            Some(Value::Table(table)) => Some(table),
            Some(_) => return Err(format!("{SSOT} [{dotted}]: {key} is not a table")),
        };
    }
    Ok(here.cloned().unwrap_or_default())
}

/// The string at `key`, empty when absent.
fn string<'a>(table: &'a Table, key: &str) -> Result<&'a str, String> {
    table.get(key).map_or(Ok(""), |value| {
        value.as_str().ok_or(format!("{key} must be a string"))
    })
}

fn string_array(table: &Table, key: &str) -> Result<Vec<String>, String> {
    let Some(value) = table.get(key) else {
        return Ok(Vec::new());
    };
    value
        .as_array()
        .and_then(|a| a.iter().map(|v| v.as_str().map(str::to_owned)).collect())
        .ok_or(format!("{key} must be a string array"))
}

/// Python's truth value of a setting that may be absent.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None => false,
        Some(Value::Boolean(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Integer(i)) => *i != 0,
        Some(Value::Float(f)) => *f != 0.0,
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Table(t)) => !t.is_empty(),
        Some(Value::Datetime(_)) => true,
    }
}

/// `open(path, errors="ignore").read()`.
fn text_ignoring(path: &Path) -> io::Result<String> {
    let bytes = std::fs::read(path)?;
    Ok(bytes.utf8_chunks().map(|chunk| chunk.valid()).collect())
}

/// Stripped lines, a lone carriage return ending one too.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split(['\n', '\r']).map(str::trim)
}

fn has_token(image: &str, tokens: &[String]) -> bool {
    tokens
        .iter()
        .any(|t| !t.is_empty() && image.contains(t.as_str()))
}

/// What a glob `*` lists in `dir`, by path; nothing when it is not a directory.
fn entries(dir: &Path) -> Result<Vec<PathBuf>, String> {
    use io::ErrorKind::{NotADirectory, NotFound};
    let failed = |e: io::Error| format!("{}: {e}", dir.display());
    let listing = match std::fs::read_dir(dir) {
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => return Ok(Vec::new()),
        listing => listing.map_err(failed)?,
    };
    let mut paths = Vec::new();
    for entry in listing {
        let entry = entry.map_err(failed)?;
        if !entry.file_name().to_string_lossy().starts_with('.') {
            paths.push(entry.path());
        }
    }
    paths.sort();
    Ok(paths)
}

fn is_quadlet(path: &Path) -> bool {
    path.extension()
        .is_some_and(|x| x == "container" || x == "image")
}

fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

fn cephfs_ssot(root: &Path) -> Result<Check, String> {
    if !root.join(SSOT).is_file() {
        let gone = format!("{SSOT} is missing, so [{CEPHFS}] was never read");
        return Ok(Check::of(vec![gone], ""));
    }
    let cephfs = section(&ssot(root)?, CEPHFS)?;
    let mut bad = Vec::new();
    if truthy(cephfs.get("enable")) {
        let monitors = string_array(&cephfs, "monitors")?;
        if monitors.is_empty() || monitors == ["127.0.0.1:6789"] {
            bad.push(format!(
                "[{CEPHFS}].monitors must be set to actual monitor IPs when enable=true"
            ));
        }
        let cache = string(&cephfs, "xdg_cache_home_override")?;
        let mut hosts = monitors.iter().filter_map(|m| m.split(':').next());
        if cache.to_lowercase().contains("ceph")
            || cache.contains("/tenants/")
            || cache.starts_with("/home/")
            || hosts.any(|h| !h.is_empty() && cache.contains(h))
        {
            bad.push(format!("[{CEPHFS}].xdg_cache_home_override must be local tmpfs, NEVER CephFS (MDS storm hazard)"));
        }
        let hot = string(&cephfs, "data_pool_hot")?;
        if !hot.is_empty() && hot == string(&cephfs, "data_pool_bulk")? {
            bad.push(format!(
                "[{CEPHFS}] data_pool_hot and data_pool_bulk must be distinct pools for tiering"
            ));
        }
        let script = string(&cephfs, "provision_script")?;
        if !script.is_empty()
            && !root.join(script.trim_start_matches('/')).exists()
            && !Path::new(script).exists()
        {
            bad.push(format!(
                "[{CEPHFS}].provision_script path '{script}' does not exist on disk"
            ));
        }
        if truthy(cephfs.get("automount_enable")) && !root.join(HOME_MOUNT).exists() {
            bad.push(format!("home-@.mount.tmpl is missing from usr/share/mios/systemd/ but [{CEPHFS}].automount_enable is true"));
        }
    }

    let setup = text_ignoring(&root.join(CEPHFS_SETUP)).ok();
    if setup.is_none() {
        bad.push(format!(
            "{CEPHFS_SETUP} is missing, so no template token is substituted"
        ));
    }
    // A token is named from its table path, so a renamed table cannot leave this matching nothing.
    let prefix = format!("MIOS_{}_", CEPHFS.replace('.', "_").to_uppercase());
    let token = Regex::new(&format!(r"\$\{{{prefix}([A-Z0-9_]+)\}}")).map_err(|e| e.to_string())?;
    let mut compared = 0;
    for template in [HOME_MOUNT, HOME_AUTOMOUNT].map(|t| root.join(t)) {
        if !template.exists() {
            continue;
        }
        let body = text_ignoring(&template).map_err(|e| format!("{}: {e}", template.display()))?;
        let names: BTreeSet<&str> = token
            .captures_iter(&body)
            .filter_map(|c| c.get(1).map(|m| m.as_str()))
            .collect();
        compared += names.len();
        for name in names {
            let (reference, key) = (format!("${{{prefix}{name}}}"), name.to_lowercase());
            if !cephfs.contains_key(&key) {
                bad.push(format!(
                    "Template token {reference} has no corresponding key '{key}' in [{CEPHFS}]"
                ));
            }
            if setup.as_ref().is_some_and(|s| !s.contains(&reference)) {
                bad.push(format!(
                    "Template token {reference} is not substituted by mios-cephfs-mount-setup.sh"
                ));
            }
        }
    }
    if compared == 0 {
        bad.push(format!(
            "the home-@ templates carry no ${{{prefix}*}} token, so nothing was compared"
        ));
    }
    Ok(Check::of(
        bad,
        format!("[{CEPHFS}] is consistent; {compared} template token(s) resolve"),
    ))
}

fn firstboot_tier(root: &Path) -> Result<Check, String> {
    let subjects = [SSOT, FIRSTBOOT_LIST].map(|p| present(root, &root.join(p)));
    let gone: Vec<String> = subjects.iter().filter_map(|s| s.clone().err()).collect();
    if !gone.is_empty() {
        return Ok(Check::of(gone, ""));
    }
    if subjects.contains(&Ok(false)) {
        return Ok(Check::pass(format!(
            "skipped: this tree has no {SSOT} or no {FIRSTBOOT_LIST}"
        )));
    }
    let data = ssot(root)?;
    let tokens = string_array(&section(&data, "build.bake")?, "firstboot_tokens")?;
    if tokens.is_empty() {
        return Ok(Check::pass("no firstboot_tokens are declared"));
    }
    let reasons = section(&data, "build.bake.firstboot_justifications")?;
    let mut bad: Vec<String> = tokens
        .iter()
        .filter(|t| !truthy(reasons.get(t.as_str())))
        .map(|t| format!("firstboot token '{t}' has no justification in [build.bake.firstboot_justifications]"))
        .collect();

    for image in lines(&text(&root.join(FIRSTBOOT_LIST))?) {
        if !image.is_empty() && !image.starts_with('#') && !has_token(image, &tokens) {
            bad.push(format!(
                "firstboot.list entry '{image}' matches no token in firstboot_tokens"
            ));
        }
    }

    let bound = root.join(BOUND_IMAGES);
    if bound.is_dir() {
        for quadlet in entries(&root.join(QUADLETS))? {
            if !is_quadlet(&quadlet) {
                continue;
            }
            let body =
                text_ignoring(&quadlet).map_err(|e| format!("{}: {e}", quadlet.display()))?;
            let image = lines(&body).find_map(|l| l.strip_prefix("Image="));
            let image = image.unwrap_or_default().trim();
            let name = file_name(&quadlet);
            if has_token(image, &tokens) && bound.join(&name).symlink_metadata().is_ok() {
                bad.push(format!("Firstboot-tier Quadlet '{name}' ({image}) is wrongly symlinked under bound-images.d"));
            }
        }
    }

    let consumer = root.join(FIRSTBOOT_CONSUMER);
    if present(root, &consumer)? {
        let body = text_ignoring(&consumer).map_err(|e| format!("{}: {e}", consumer.display()))?;
        if !body.contains("firstboot.list") {
            bad.push(format!(
                "{FIRSTBOOT_CONSUMER} does not reference firstboot.list"
            ));
        }
    }
    Ok(Check::of(
        bad,
        format!(
            "{} firstboot token(s) justified and kept out of bound-images.d",
            tokens.len()
        ),
    ))
}

/// `shlex.split`: POSIX quoting, no comments.
fn shell_words(text: &str) -> Result<Vec<String>, &'static str> {
    let (mut words, mut word) = (Vec::new(), None::<String>);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if matches!(c, ' ' | '\t' | '\r' | '\n') {
            words.extend(word.take());
            continue;
        }
        let word = word.get_or_insert_with(String::new);
        match c {
            '\\' => word.push(chars.next().ok_or("No escaped character")?),
            '\'' | '"' => loop {
                match chars.next().ok_or("No closing quotation")? {
                    end if end == c => break,
                    '\\' if c == '"' => {
                        let escaped = chars.next().ok_or("No escaped character")?;
                        if !matches!(escaped, '"' | '\\') {
                            word.push('\\');
                        }
                        word.push(escaped);
                    }
                    inner => word.push(inner),
                }
            },
            plain => word.push(plain),
        }
    }
    words.extend(word);
    Ok(words)
}

/// The Image= and GlobalArgs= values of a Quadlet's own section.
fn image_settings(path: &Path) -> Result<(Vec<String>, Vec<String>), String> {
    let body = text_lossy(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let own = if path.extension().is_some_and(|x| x == "container") {
        "Container"
    } else {
        "Image"
    };
    let (mut section, mut images, mut args) = ("", Vec::new(), Vec::new());
    for line in lines(&body) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name;
        } else if section == own && !line.starts_with(['#', ';']) {
            match line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
                Some(("Image", value)) => images.push(value.to_owned()),
                Some(("GlobalArgs", value)) => args.push(value.to_owned()),
                _ => {}
            }
        }
    }
    Ok((images, args))
}

/// Every image store the arguments add, in either spelling of the option.
fn added_stores(args: &[String]) -> Result<Vec<String>, &'static str> {
    let mut words = Vec::new();
    for arg in args {
        words.extend(shell_words(arg)?);
    }
    let joined = words.iter().map(|w| w.strip_prefix("--storage-opt="));
    let split = words
        .windows(2)
        .map(|w| (w[0] == "--storage-opt").then_some(w[1].as_str()));
    let options = joined.chain(split).flatten();
    Ok(options
        .filter_map(|o| o.strip_prefix(STORE_OPTION).map(str::to_owned))
        .collect())
}

/// `os.path.abspath`.
fn absolute(path: &Path) -> Result<PathBuf, String> {
    let given = std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = PathBuf::new();
    for part in given.components() {
        if part == std::path::Component::ParentDir {
            out.pop();
        } else {
            out.push(part);
        }
    }
    Ok(out)
}

/// Whether `path` is absolute, and its components, with `root` standing for `/`.
fn image_path(root: &Path, path: &Path) -> Result<(bool, VecDeque<String>), String> {
    let (root, path) = (root.to_string_lossy(), path.to_string_lossy());
    if path.chars().any(|c| c < ' ') {
        return Err("control character in rooted path".into());
    }
    let inside = path
        .strip_prefix(&*root)
        .filter(|rest| root != "/" && (rest.is_empty() || rest.starts_with('/')))
        .unwrap_or(&path);
    let parts = inside.split('/').filter(|p| !p.is_empty() && *p != ".");
    Ok((inside.starts_with('/'), parts.map(str::to_owned).collect()))
}

fn ascend(root: &Path, here: &mut PathBuf) -> Result<(), String> {
    if here == root {
        return Err("symlink target escapes the checkout root".into());
    }
    here.pop();
    Ok(())
}

/// Where a link in `dir` points inside the image, by text alone.
fn link_target(root: &Path, dir: &Path, target: &Path) -> Result<PathBuf, String> {
    let (from_root, parts) = image_path(root, target)?;
    let mut here = if from_root { root } else { dir }.to_owned();
    for part in parts {
        if part == ".." {
            ascend(root, &mut here)?;
        } else {
            here.push(part);
        }
    }
    Ok(here)
}

/// Python's text for an OSError.
fn os_error(e: &io::Error, path: &Path) -> String {
    let text = e.to_string();
    let text = text.split(" (os error").next().unwrap_or_default();
    let path = repr_str(&path.to_string_lossy());
    format!("[Errno {}] {text}: {path}", e.raw_os_error().unwrap_or(0))
}

/// Follows every link of `path` inside `root`, never through the host's own `/`.
fn resolve(root: &Path, path: &Path) -> Result<PathBuf, String> {
    let (_, mut pending) = image_path(root, path)?;
    let (mut here, mut followed) = (root.to_owned(), 0);
    while let Some(part) = pending.pop_front() {
        if part == ".." {
            ascend(root, &mut here)?;
            continue;
        }
        let next = here.join(part);
        let kind = next.symlink_metadata().map_err(|e| os_error(&e, &next))?;
        if kind.is_symlink() {
            followed += 1;
            if followed > 40 {
                return Err("symlink cycle or excessive indirection".into());
            }
            let target = next.read_link().map_err(|e| os_error(&e, &next))?;
            let (from_root, parts) = image_path(root, &target)?;
            pending = parts.into_iter().chain(pending).collect();
            if from_root {
                here = root.to_owned();
            }
        } else if !pending.is_empty() && !kind.is_dir() {
            return Err(next.display().to_string());
        } else {
            here = next;
        }
    }
    Ok(here)
}

/// Findings about one link that should lead to `expected`.
fn binding_faults(root: &Path, link: &Path, expected: &Path, bad: &mut Vec<String>) {
    let name = file_name(link);
    let mut follow = || {
        let target = link.read_link().map_err(|e| os_error(&e, link))?;
        let dir = link.parent().unwrap_or(root);
        if link_target(root, dir, &target)? != expected {
            bad.push(format!(
                "bound-images.d/{name}: symlink targets wrong Quadlet"
            ));
        }
        let file = resolve(root, link)?;
        if !file.is_file() {
            return Err("target is not a Quadlet file".to_owned());
        }
        std::fs::File::open(&file)
            .and_then(|mut f| f.read(&mut [0]))
            .map_err(|e| os_error(&e, &file))
    };
    if let Err(why) = follow() {
        bad.push(format!(
            "bound-images.d/{name}: missing or broken symlink: {why}"
        ));
    }
}

fn globally_enabled(config: &Table, store: &str) -> bool {
    config.iter().any(|(key, value)| match value {
        Value::Array(stores) if key == "additionalimagestores" => {
            stores.iter().any(|s| s.as_str() == Some(store))
        }
        Value::Table(inner) => globally_enabled(inner, store),
        _ => false,
    })
}

/// bootc's read-only image store is added by the bound system Quadlets, and by nothing else.
fn bound_image_store(ctx: &Ctx) -> Result<Check, String> {
    let root = absolute(&ctx.root)?;
    let fault = |why: &str| Ok(Check::of(vec![why.to_owned()], ""));
    if !root.join(SSOT).is_file() || !root.join(QUADLETS).is_dir() {
        return fault("SSOT or generated Quadlet directory is missing");
    }
    let bake = section(&ssot(&root)?, "build.bake")?;
    let store = bake.get("additional_image_store").and_then(Value::as_str);
    let Some(store) = store.filter(|s| s.starts_with('/') && !s.contains(char::is_whitespace))
    else {
        return fault("additional_image_store must be an absolute path without whitespace");
    };
    let tokens = match string_array(&bake, "firstboot_tokens") {
        Ok(tokens) => tokens,
        Err(why) => return fault(&why),
    };

    // The bake's precedence for one name: vendor before host, then by path; the last one wins.
    let mut definitions = BTreeMap::new();
    for dir in [QUADLETS, HOST_QUADLETS] {
        let mut paths = entries(&root.join(dir))?;
        for sub in paths.clone() {
            paths.extend(entries(&sub)?);
        }
        paths.retain(|p| is_quadlet(p));
        paths.sort_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
        for path in paths {
            let settings = image_settings(&path)?;
            definitions.insert(file_name(&path), (path, settings));
        }
    }
    let mut bad = Vec::new();
    if definitions.is_empty() {
        bad.push("no system or user Quadlet image definitions found".to_owned());
    }

    let mut expected = BTreeMap::new();
    for (name, (path, (images, args))) in &definitions {
        let image = match images.as_slice() {
            [image] if !image.is_empty() => image,
            _ => {
                bad.push(format!("{name}: expected one nonempty Image= value"));
                continue;
            }
        };
        let stores = match added_stores(args) {
            Ok(stores) => stores,
            Err(why) => {
                bad.push(format!("{name}: invalid GlobalArgs quoting: {why}"));
                continue;
            }
        };
        let firstboot = has_token(image, &tokens);
        if !firstboot {
            expected.insert(name.clone(), path);
        }
        if firstboot || path.parent().is_some_and(|p| p.ends_with("users")) {
            if !stores.is_empty() {
                bad.push(format!(
                    "{name}: firstboot or user-scope image must not use bootc's image store"
                ));
            }
        } else if name.ends_with(".container") && stores != [store] {
            bad.push(format!(
                "{name}: expected one additionalimagestore={store} argument"
            ));
        }
    }

    let bound = root.join(BOUND_IMAGES);
    let mut actual = BTreeSet::new();
    if bound.is_dir() {
        let failed = |e: io::Error| format!("{}: {e}", bound.display());
        for entry in std::fs::read_dir(&bound).map_err(failed)? {
            actual.insert(
                entry
                    .map_err(failed)?
                    .file_name()
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    // The bake removes .gitkeep: alone in the directory it marks a source tree with nothing bound yet.
    let marked = actual.remove(".gitkeep") && bound.join(".gitkeep").is_file();
    if !(marked && actual.is_empty()) {
        for name in &actual {
            let link = bound.join(name);
            if !link.is_symlink() {
                bad.push(format!("bound-images.d/{name}: missing or broken symlink"));
            } else if let Some(quadlet) = expected.get(name) {
                binding_faults(&root, &link, quadlet, &mut bad);
            } else {
                bad.push(format!(
                    "bound-images.d/{name}: not a declared bound Quadlet"
                ));
            }
        }
        for name in expected.keys().filter(|n| !actual.contains(*n)) {
            bad.push(format!(
                "bound-images.d/{name}: missing bound Quadlet symlink"
            ));
        }
    }

    for dir in ["etc/containers", "usr/share/containers"].map(|d| root.join(d)) {
        let mut configs = entries(&dir.join("storage.conf.d"))?;
        configs.retain(|p| p.extension().is_some_and(|x| x == "conf"));
        configs.push(dir.join("storage.conf"));
        for path in configs.iter().filter(|p| p.is_file()) {
            let rel = under(path, &root);
            match toml_file(path) {
                Err(why) => bad.push(format!("{rel}: cannot inspect storage config: {why}")),
                Ok(Value::Table(config)) if globally_enabled(&config, store) => {
                    bad.push(format!("{rel}: bootc store must not be enabled globally"));
                }
                Ok(_) => {}
            }
        }
    }
    bad.sort();
    Ok(Check::of(
        bad,
        format!(
            "{} Quadlet image definition(s) scope {store} correctly",
            definitions.len()
        ),
    ))
}

/// Both output streams of the import wrapper's dry run against `ssot`.
fn planned_import(wrapper: &Path, ssot: &Path) -> Result<String, String> {
    let out = Command::new("bash")
        .arg(wrapper)
        .arg("--dry-run")
        .env("MIOS_TOML", ssot)
        .output()
        .map_err(|e| format!("bash could not be run: {e}"))?;
    String::from_utf8([out.stdout, out.stderr].concat())
        .map_err(|e| format!("{}: unreadable plan: {e}", wrapper.display()))
}

fn v2v_import_ssot(root: &Path) -> Result<Check, String> {
    let (wrapper, toml_path) = (root.join(V2V_WRAPPER), root.join(SSOT));
    if !wrapper.is_file() || !toml_path.is_file() {
        let gone =
            "check_v2v_import_ssot: a required SSOT file is missing, so nothing was compared";
        return Ok(Check::of(vec![gone.to_owned()], ""));
    }
    let data = ssot(root)?;
    let format = at(&data, "virt.v2v.output_format");
    let Some(format) = format.filter(|f| truthy(Some(f))) else {
        let absent =
            "[virt.v2v].output_format is absent, so the wrapper has no SSOT value to resolve";
        return Ok(Check::of(vec![absent.to_owned()], ""));
    };
    let format = format.as_str().map_or_else(|| repr(format), str::to_owned);
    let mut bad = Vec::new();
    if !planned_import(&wrapper, &toml_path)?.contains(&format!("-of {format}")) {
        bad.push(format!(
            "mios-v2v-import --dry-run output does not contain expected '-of {format}' from SSOT"
        ));
    }

    // A wrapper that hardcodes today's value passes the comparison above; it cannot know these.
    let probe = [
        ("output_format", "-of", "negprobe-fmt"),
        ("output_storage", "-os", "negprobe-pool"),
    ];
    let failed = |e: io::Error| format!("no probe SSOT could be written: {e}");
    let dir = tempfile::tempdir().map_err(failed)?;
    let probe_toml = dir.path().join("mios.toml");
    let settings = probe.map(|(key, _, value)| format!("{key} = \"{value}\"\n"));
    std::fs::write(&probe_toml, format!("[virt.v2v]\n{}", settings.concat())).map_err(failed)?;
    let plan = planned_import(&wrapper, &probe_toml)?;
    for (key, flag, value) in probe {
        if !plan.contains(&format!("{flag} {value}")) {
            bad.push(format!("mios-v2v-import ignores [virt.v2v].{key}: a probe SSOT set it to '{value}' and '{flag} {value}' never appeared"));
        }
    }
    Ok(Check::of(
        bad,
        "mios-v2v-import takes its output format and storage from [virt.v2v]",
    ))
}

#[cfg(test)]
mod tests {
    use super::super::unit_files::planted::{verify, Files, Row, GONE, INDEXED};
    use super::*;

    const CORE: &str = "usr/share/containers/systemd/core.container";
    const BIG: &str = "usr/share/containers/systemd/big.container";
    const GITKEEP: &str = "usr/lib/bootc/bound-images.d/.gitkeep";
    const BOUND_CORE: &str = "usr/lib/bootc/bound-images.d/core.container";
    const STORAGE: &str = "etc/containers/storage.conf";
    const TOKEN: &str = "${MIOS_STORAGE_CEPHFS_MOUNT_OPTIONS}";
    const STORED: &str =
        "[Container]\nImage=example/core\nGlobalArgs=--storage-opt=additionalimagestore=/store\n";
    const UNSTORED: &str = "[Container]\nImage=example/core\n";
    const NO_SSOT: &str = "SSOT or generated Quadlet directory is missing";
    const BAD_STORE: &str = "additional_image_store must be an absolute path without whitespace";
    const WRONG: &str = "bound-images.d/core.container: symlink targets wrong Quadlet";
    const V2V_GONE: &str =
        "check_v2v_import_ssot: a required SSOT file is missing, so nothing was compared";
    const FIXED_FORMAT: &str = "mios-v2v-import ignores [virt.v2v].output_format: a probe SSOT set it to 'negprobe-fmt' and '-of negprobe-fmt' never appeared";

    /// A tree in which the check finds nothing.
    fn base(check: &str) -> Files<'static> {
        match check {
            "cephfs-ssot" => &[
                (SSOT, "[storage.cephfs]\nenable = true\nmonitors = ['10.0.0.2:6789']\nxdg_cache_home_override = '/run/cache'\ndata_pool_hot = 'h'\ndata_pool_bulk = 'b'\nprovision_script = '/usr/libexec/provision'\nautomount_enable = true\nmount_options = 'noatime'\n"),
                ("usr/libexec/provision", ""),
                (HOME_MOUNT, TOKEN),
                (CEPHFS_SETUP, TOKEN),
            ],
            "firstboot-tier" => &[
                (SSOT, "[build.bake]\nfirstboot_tokens = ['big']\n[build.bake.firstboot_justifications]\nbig = '20 GB'\n"),
                (FIRSTBOOT_LIST, "# late\nexample/big:1\n"),
                (BIG, "[Container]\nImage=example/big:1\n"),
                (GITKEEP, ""),
                (FIRSTBOOT_CONSUMER, "cat firstboot.list\n"),
            ],
            "bound-image-store" => &[
                (SSOT, "[build.bake]\nadditional_image_store = '/store'\nfirstboot_tokens = ['big']\n"),
                (CORE, STORED),
                (GITKEEP, ""),
                (STORAGE, "[storage.options]\n# additionalimagestores = ['/store']\n"),
            ],
            _ => &[
                (SSOT, "[virt.v2v]\noutput_format = \"raw\"\n"),
                (V2V_WRAPPER, "f=$(sed -n 's/^output_format = \"\\(.*\\)\"/\\1/p' \"$MIOS_TOML\")\ns=$(sed -n 's/^output_storage = \"\\(.*\\)\"/\\1/p' \"$MIOS_TOML\")\necho \"virt-v2v -os $s -of $f\"\n"),
            ],
        }
    }

    #[test]
    fn each_check_reports_exactly_what_is_planted() {
        let rows: &[Row] = &[
            ("cephfs-ssot", "sound tree", &[], &[]),
            ("cephfs-ssot", "disabled: only tokens are judged", &[(SSOT, "[storage.cephfs]\nenable = false\nmount_options = ''\n")], &[]),
            ("cephfs-ssot", "no SSOT", &[(SSOT, GONE)], &["usr/share/mios/mios.toml is missing, so [storage.cephfs] was never read"]),
            ("cephfs-ssot", "SSOT of another shape", &[(SSOT, "[storage]\ncephfs = 1\n")], &["cannot run: usr/share/mios/mios.toml [storage.cephfs]: cephfs is not a table"]),
            ("cephfs-ssot", "every setting wrong", &[(SSOT, "[storage.cephfs]\nenable = true\nxdg_cache_home_override = '/home/x'\ndata_pool_hot = 'p'\ndata_pool_bulk = 'p'\nprovision_script = '/no/such'\n"), (CEPHFS_SETUP, "")], &[
                "[storage.cephfs].monitors must be set to actual monitor IPs when enable=true",
                "[storage.cephfs].xdg_cache_home_override must be local tmpfs, NEVER CephFS (MDS storm hazard)",
                "[storage.cephfs] data_pool_hot and data_pool_bulk must be distinct pools for tiering",
                "[storage.cephfs].provision_script path '/no/such' does not exist on disk",
                "Template token ${MIOS_STORAGE_CEPHFS_MOUNT_OPTIONS} has no corresponding key 'mount_options' in [storage.cephfs]",
                "Template token ${MIOS_STORAGE_CEPHFS_MOUNT_OPTIONS} is not substituted by mios-cephfs-mount-setup.sh",
            ]),
            ("cephfs-ssot", "loopback monitor", &[(SSOT, "[storage.cephfs]\nenable = true\nmonitors = ['127.0.0.1:6789']\nmount_options = ''\n")], &["[storage.cephfs].monitors must be set to actual monitor IPs when enable=true"]),
            ("cephfs-ssot", "cache on a monitor", &[(SSOT, "[storage.cephfs]\nenable = true\nmonitors = ['mon:6789']\nxdg_cache_home_override = '/net/mon/c'\nmount_options = ''\n")], &["[storage.cephfs].xdg_cache_home_override must be local tmpfs, NEVER CephFS (MDS storm hazard)"]),
            ("cephfs-ssot", "cache on CephFS", &[(SSOT, "[storage.cephfs]\nenable = true\nmonitors = ['mon:6789']\nxdg_cache_home_override = '/mnt/CephFS'\nmount_options = ''\n")], &["[storage.cephfs].xdg_cache_home_override must be local tmpfs, NEVER CephFS (MDS storm hazard)"]),
            ("cephfs-ssot", "cache in a tenant tree", &[(SSOT, "[storage.cephfs]\nenable = true\nmonitors = ['mon:6789']\nxdg_cache_home_override = '/srv/tenants/c'\nmount_options = ''\n")], &["[storage.cephfs].xdg_cache_home_override must be local tmpfs, NEVER CephFS (MDS storm hazard)"]),
            ("cephfs-ssot", "no mount template", &[(HOME_MOUNT, GONE), (HOME_AUTOMOUNT, TOKEN)], &["home-@.mount.tmpl is missing from usr/share/mios/systemd/ but [storage.cephfs].automount_enable is true"]),
            ("cephfs-ssot", "no setup script", &[(CEPHFS_SETUP, GONE)], &["automation/firstboot/mios-cephfs-mount-setup.sh is missing, so no template token is substituted"]),
            ("cephfs-ssot", "tokens under a renamed prefix", &[(HOME_MOUNT, "${mios_storage_cephfs_mount_options}")], &["the home-@ templates carry no ${MIOS_STORAGE_CEPHFS_*} token, so nothing was compared"]),

            ("firstboot-tier", "sound tree", &[], &[]),
            ("firstboot-tier", "no tokens declared", &[(SSOT, "[build.bake]\n"), (FIRSTBOOT_LIST, "example/other\n")], &[]),
            ("firstboot-tier", "a tree that never had the list", &[(FIRSTBOOT_LIST, GONE)], &[]),
            ("firstboot-tier", "tracked list gone", &[INDEXED, (FIRSTBOOT_LIST, GONE)], &["usr/lib/mios/bake/plan.d/firstboot.list is tracked but missing from the worktree -- the subject of this check is gone, which is not a pass"]),
            ("firstboot-tier", "tracked consumer gone", &[INDEXED, (FIRSTBOOT_CONSUMER, GONE)], &["cannot run: usr/libexec/mios/mios-ai-firstboot is tracked but missing from the worktree -- the subject of this check is gone, which is not a pass"]),
            ("firstboot-tier", "every contract broken", &[
                (SSOT, "[build.bake]\nfirstboot_tokens = ['big', 'more']\n[build.bake.firstboot_justifications]\nmore = ''\n"),
                (FIRSTBOOT_LIST, "example/big:1\nexample/other\n"),
                (FIRSTBOOT_CONSUMER, ""),
                ("usr/lib/bootc/bound-images.d/big.container", "-> gone"),
            ], &[
                "firstboot token 'big' has no justification in [build.bake.firstboot_justifications]",
                "firstboot token 'more' has no justification in [build.bake.firstboot_justifications]",
                "firstboot.list entry 'example/other' matches no token in firstboot_tokens",
                "Firstboot-tier Quadlet 'big.container' (example/big:1) is wrongly symlinked under bound-images.d",
                "usr/libexec/mios/mios-ai-firstboot does not reference firstboot.list",
            ]),

            ("bound-image-store", "source tree, store only in a comment", &[], &[]),
            ("bound-image-store", "store as a separate word", &[(CORE, "[Container]\nImage=example/core\nGlobalArgs=--storage-opt \"additionalimagestore=/store\"\n")], &[]),
            ("bound-image-store", "no SSOT", &[(SSOT, GONE)], &[NO_SSOT]),
            ("bound-image-store", "no Quadlet directory", &[(QUADLETS, GONE)], &[NO_SSOT]),
            ("bound-image-store", "no store declared", &[(SSOT, "")], &[BAD_STORE]),
            ("bound-image-store", "relative store", &[(SSOT, "[build.bake]\nadditional_image_store = 'store'\n")], &[BAD_STORE]),
            ("bound-image-store", "store with a space", &[(SSOT, "[build.bake]\nadditional_image_store = '/a b'\n")], &[BAD_STORE]),
            ("bound-image-store", "tokens of another type", &[(SSOT, "[build.bake]\nadditional_image_store = '/store'\nfirstboot_tokens = [1]\n")], &["firstboot_tokens must be a string array"]),
            ("bound-image-store", "no Quadlet", &[(CORE, GONE)], &["no system or user Quadlet image definitions found"]),
            // A directory stands in for a file that opens but cannot be read, also as root.
            ("bound-image-store", "unreadable Quadlet", &[(CORE, GONE), ("usr/share/containers/systemd/core.container/x", "")], &["cannot run: @/usr/share/containers/systemd/core.container: Is a directory (os error 21)"]),
            ("bound-image-store", "store missing or misplaced", &[
                ("etc/containers/systemd/core.container", UNSTORED),
                (BIG, "[Container]\nImage=example/big\nGlobalArgs=--storage-opt=additionalimagestore=/store\n"),
                ("usr/share/containers/systemd/users/u.container", STORED),
                ("usr/share/containers/systemd/q.container", "[Container]\nImage=example/q\nGlobalArgs='open\n"),
                ("usr/share/containers/systemd/none.image", UNSTORED),
                (STORAGE, "[storage.options]\nadditionalimagestores = ['/store']\n"),
                ("usr/share/containers/storage.conf.d/1.conf", "\u{feff}"),
            ], &[
                "big.container: firstboot or user-scope image must not use bootc's image store",
                "core.container: expected one additionalimagestore=/store argument",
                "etc/containers/storage.conf: bootc store must not be enabled globally",
                "none.image: expected one nonempty Image= value",
                "q.container: invalid GlobalArgs quoting: No closing quotation",
                "u.container: firstboot or user-scope image must not use bootc's image store",
                "usr/share/containers/storage.conf.d/1.conf: cannot inspect storage config: @/usr/share/containers/storage.conf.d/1.conf: starts with a byte-order mark",
            ]),
            ("bound-image-store", "the host's Quadlet wins", &[(CORE, UNSTORED), ("etc/containers/systemd/core.container", STORED)], &[]),
            ("bound-image-store", "baked directory without bindings", &[(GITKEEP, GONE)], &["bound-images.d/core.container: missing bound Quadlet symlink"]),
            ("bound-image-store", "bound from the image's root", &[(GITKEEP, GONE), (BOUND_CORE, "-> /usr/share/containers/systemd/core.container")], &[]),
            ("bound-image-store", "bound by the checkout's path", &[(GITKEEP, GONE), (BOUND_CORE, "-> @/usr/share/containers/systemd/core.container")], &[]),
            ("bound-image-store", "bound by a relative path", &[(GITKEEP, GONE), (BOUND_CORE, "-> ../../../share/containers/systemd/core.container")], &[]),
            ("bound-image-store", "bound through an aliased directory", &[(GITKEEP, GONE), ("alias", "-> /usr/share/containers/systemd"), (BOUND_CORE, "-> /alias/core.container")], &[WRONG]),
            ("bound-image-store", "bound to another Quadlet", &[(GITKEEP, GONE), ("other.container", STORED), (BOUND_CORE, "-> @/other.container")], &[WRONG]),
            ("bound-image-store", "bound to a file only the host has", &[(GITKEEP, GONE), (STORAGE, GONE), ("etc/containers", GONE), (BOUND_CORE, "-> /etc/passwd")], &["bound-images.d/core.container: missing or broken symlink: [Errno 2] No such file or directory: '@/etc/passwd'", WRONG]),
            ("bound-image-store", "bound to nothing", &[(GITKEEP, GONE), (BOUND_CORE, "-> /usr/share/containers/systemd/missing.container")], &["bound-images.d/core.container: missing or broken symlink: [Errno 2] No such file or directory: '@/usr/share/containers/systemd/missing.container'", WRONG]),
            ("bound-image-store", "bound through a missing directory", &[(GITKEEP, GONE), (BOUND_CORE, "-> /missing/../usr/share/containers/systemd/core.container")], &["bound-images.d/core.container: missing or broken symlink: [Errno 2] No such file or directory: '@/missing'"]),
            ("bound-image-store", "bound to a directory", &[(GITKEEP, GONE), (BOUND_CORE, "-> /usr/share/containers/systemd")], &["bound-images.d/core.container: missing or broken symlink: target is not a Quadlet file", WRONG]),
            ("bound-image-store", "bound outside the tree", &[(GITKEEP, GONE), (BOUND_CORE, "-> ../../../../../escape")], &["bound-images.d/core.container: missing or broken symlink: symlink target escapes the checkout root"]),
            ("bound-image-store", "bound to itself", &[(GITKEEP, GONE), (BOUND_CORE, "-> core.container")], &["bound-images.d/core.container: missing or broken symlink: symlink cycle or excessive indirection", WRONG]),
            ("bound-image-store", "copied, firstboot and unknown entries", &[
                (BIG, "[Container]\nImage=example/big\n"),
                (BOUND_CORE, STORED),
                ("usr/lib/bootc/bound-images.d/big.container", "-> /usr/share/containers/systemd/big.container"),
                ("usr/lib/bootc/bound-images.d/x.container", "-> /usr/share/containers/systemd/core.container"),
            ], &[
                "bound-images.d/big.container: not a declared bound Quadlet",
                "bound-images.d/core.container: missing or broken symlink",
                "bound-images.d/x.container: not a declared bound Quadlet",
            ]),

            ("v2v-import-ssot", "sound tree", &[], &[]),
            ("v2v-import-ssot", "no SSOT", &[(SSOT, GONE)], &[V2V_GONE]),
            ("v2v-import-ssot", "no wrapper", &[(V2V_WRAPPER, GONE)], &[V2V_GONE]),
            ("v2v-import-ssot", "no format declared", &[(SSOT, "[virt.v2v]\n")], &["[virt.v2v].output_format is absent, so the wrapper has no SSOT value to resolve"]),
            ("v2v-import-ssot", "another format fixed", &[(V2V_WRAPPER, "echo -os negprobe-pool -of qcow2\n")], &["mios-v2v-import --dry-run output does not contain expected '-of raw' from SSOT", FIXED_FORMAT]),
            ("v2v-import-ssot", "the declared format fixed", &[(V2V_WRAPPER, "echo -os negprobe-pool -of raw\n")], &[FIXED_FORMAT]),
            ("v2v-import-ssot", "storage ignored", &[(V2V_WRAPPER, "echo -os pool -of raw -of negprobe-fmt >&2\n")], &["mios-v2v-import ignores [virt.v2v].output_storage: a probe SSOT set it to 'negprobe-pool' and '-os negprobe-pool' never appeared"]),
            ("v2v-import-ssot", "unreadable plan", &[(V2V_WRAPPER, "printf '\\377 -of raw -of negprobe-fmt -os negprobe-pool'\n")], &["cannot run: @/usr/libexec/mios/mios-v2v-import: unreadable plan: invalid utf-8 sequence of 1 bytes from index 0"]),
        ];
        verify(CHECKS, base, rows);
    }

    #[test]
    fn words_split_as_a_posix_shell_splits_them() {
        let rows: [(&str, Result<&[&str], &str>); 5] = [
            (r"a\ b 'c \d'", Ok(&["a b", r"c \d"])),
            (r#""e \"f\" \g" '' h"i"j"#, Ok(&[r#"e "f" \g"#, "", "hij"])),
            ("a\\", Err("No escaped character")),
            ("\"a", Err("No closing quotation")),
            ("'a", Err("No closing quotation")),
        ];
        let failed: Vec<_> = rows
            .iter()
            .map(|(text, want)| (text, shell_words(text), want))
            .filter(|(_, got, want)| match (got, want) {
                (Ok(got), Ok(want)) => got != want,
                (got, want) => got.as_ref().err() != want.as_ref().err(),
            })
            .collect();
        assert!(failed.is_empty(), "text, got, want: {failed:#?}");
    }
}
