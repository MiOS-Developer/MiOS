// AI-hint: Root side of the graphical agent container: mounts the installed image read-only for every account and writes its Dock catalog, icons and desktop entries.
// AI-doc: usr/share/doc/mios/guides/agent-apps.md
// AI-related: usr/lib/systemd/system/mios-agent-apps.service, usr/share/mios/quickshell/DockLamp.qml
use super::{config, dock_projection, field, launch, string};
use serde_json::{json, Value as Json};
use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use toml::Value;

const MAX_ICON: u64 = 2 * 1024 * 1024;
const MAX_ENTRY: u64 = 64 * 1024;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub(super) struct Member {
    pub id: String,
    pub desktop_id: String,
    pub schemes: Vec<String>,
}
/// The mounted image as the root service published it. Everything here is root's; an account can only read it.
pub(super) struct Installed {
    pub rootfs: PathBuf,
    apps: Vec<Member>,
}

fn runtime_root(cfg: &Value) -> Result<PathBuf, String> {
    let root = PathBuf::from(string(cfg, "runtime_root")?);
    if !root.starts_with("/run/") || root.components().any(|c| c.as_os_str() == "..") {
        return Err("runtime_root must be a folder in /run".into());
    }
    Ok(root)
}

impl Installed {
    pub fn read(cfg: &Value) -> Result<Self, String> {
        let root = runtime_root(cfg)?;
        let catalog = root.join("catalog.json");
        let rootfs = root.join("rootfs");
        let missing = "the agent apps container is not installed on this machine".to_string();
        let meta = fs::symlink_metadata(&catalog).map_err(|_| missing.clone())?;
        let mounted = fs::metadata(rootfs.join("usr/bin")).map_err(|_| missing)?;
        if meta.uid() != 0 || !meta.is_file() || meta.mode() & 0o022 != 0 || mounted.uid() != 0 {
            return Err("the agent apps container was not mounted by the system".into());
        }
        let doc: Json =
            serde_json::from_str(&fs::read_to_string(&catalog).map_err(err)?).map_err(err)?;
        let apps = doc["apps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| {
                Some(Member {
                    id: row["id"].as_str()?.into(),
                    desktop_id: row["desktop_id"].as_str()?.into(),
                    schemes: strings(&row["schemes"]),
                })
            })
            .collect();
        Ok(Self { rootfs, apps })
    }
    pub fn app(&self, id: &str) -> Result<&Member, String> {
        self.apps
            .iter()
            .find(|m| m.id == id)
            .ok_or_else(|| format!("{id} is not in the installed agent apps container"))
    }
}

fn strings(v: &Json) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(String::from))
        .collect()
}

fn podman(args: &[&str]) -> Result<String, String> {
    let out = Command::new("/usr/bin/podman")
        .args(args)
        .output()
        .map_err(|e| format!("podman: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "podman {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8(out.stdout).map_err(err)
}

/// A file of the image, by its path in there. A link that leaves the image is refused.
fn image_file(rootfs: &Path, inner: &str, limit: u64) -> Result<Vec<u8>, String> {
    let path = rootfs
        .join(inner.trim_start_matches('/'))
        .canonicalize()
        .map_err(|e| format!("{inner}: {e}"))?;
    let meta = fs::metadata(&path).map_err(err)?;
    if !path.starts_with(rootfs) || !meta.is_file() || meta.len() > limit {
        return Err(format!("{inner} is not a usable file of the image"));
    }
    fs::read(&path).map_err(err)
}

/// Link schemes and window class the vendor's own desktop entries declare. http and https stay with the browser.
fn vendor_entries(rootfs: &Path) -> BTreeMap<String, (Vec<String>, Option<String>)> {
    let mut out: BTreeMap<String, (Vec<String>, Option<String>)> = BTreeMap::new();
    let Ok(dir) = fs::read_dir(rootfs.join("usr/share/applications")) else {
        return out;
    };
    let mut names: Vec<String> = dir
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(".desktop"))
        .collect();
    names.sort();
    for name in names {
        let inner = format!("/usr/share/applications/{name}");
        let Ok(raw) = image_file(rootfs, &inner, MAX_ENTRY) else {
            continue;
        };
        out.insert(inner, parse_entry(&String::from_utf8_lossy(&raw)));
    }
    out
}

fn parse_entry(text: &str) -> (Vec<String>, Option<String>) {
    let (mut schemes, mut class, mut main) = (Vec::new(), None, false);
    for line in text.lines() {
        if line.starts_with('[') {
            main = line.trim() == "[Desktop Entry]";
        } else if let Some((key, value)) = line.split_once('=').filter(|_| main) {
            match key.trim() {
                "MimeType" => schemes.extend(
                    value
                        .split(';')
                        .filter_map(|m| m.trim().strip_prefix("x-scheme-handler/"))
                        .filter(|s| !matches!(*s, "http" | "https" | "file" | ""))
                        .filter(|s| {
                            s.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
                        })
                        .map(String::from),
                ),
                "StartupWMClass" => class = Some(value.trim().to_string()),
                _ => {}
            }
        }
    }
    (schemes, class.filter(|c| plain(c)))
}

/// One line of plain text for a desktop entry.
fn plain(text: &str) -> bool {
    !text.is_empty() && text.len() <= 100 && !text.chars().any(|c| c.is_control() || c == '\\')
}

fn desktop_entry(row: &Json, icon: &Path, class: Option<&str>) -> Result<String, String> {
    let title = row["title"]
        .as_str()
        .filter(|t| plain(t))
        .ok_or("invalid app label")?;
    let id = row["id"].as_str().ok_or("invalid app id")?;
    let schemes = strings(&row["schemes"]);
    let mut entry = format!(
        "[Desktop Entry]\nType=Application\nName={title}\nComment=Runs in the MiOS agent apps container\nExec=/usr/bin/miosd agent-apps launch {id} %U\nIcon={}\nTerminal=false\nCategories=Development;\nKeywords=AI;agent;container;\nX-MiOS-Agent-App={id}\n",
        icon.display()
    );
    if let Some(class) = class {
        entry += &format!("StartupWMClass={class}\n");
    }
    if !schemes.is_empty() {
        entry += "MimeType=";
        for scheme in schemes {
            entry += &format!("x-scheme-handler/{scheme};");
        }
        entry.push('\n');
    }
    Ok(entry)
}

fn public_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))?;
    fs::set_permissions(path, Permissions::from_mode(0o755)).map_err(err)
}
fn publish(path: &Path, data: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("no folder")?;
    let name = path.file_name().ok_or("no name")?.to_string_lossy();
    let temp = dir.join(format!(".{name}.new"));
    fs::write(&temp, data).map_err(|e| format!("{}: {e}", temp.display()))?;
    fs::set_permissions(&temp, Permissions::from_mode(0o644)).map_err(err)?;
    fs::rename(&temp, path).map_err(err)
}

/// Takes back what [`attach`] made. Entries another program put in the same folder stay.
pub fn detach(root_cfg: &Value) -> Result<Json, String> {
    let cfg = config(root_cfg)?;
    let root = runtime_root(cfg)?;
    let entries = PathBuf::from(string(cfg, "desktop_entries")?);
    for entry in fs::read_dir(&entries).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("mios-agent-apps.") && name.ends_with(".desktop") {
            fs::remove_file(entry.path()).map_err(err)?;
        }
    }
    let _ = fs::remove_file(root.join("catalog.json"));
    launch::unmount(&root.join("rootfs"));
    if let Ok(image) = installed_image(cfg) {
        let _ = podman(&["image", "unmount", &image]);
    }
    refresh_links(&entries);
    Ok(json!({"attached": false}))
}

fn installed_image(cfg: &Value) -> Result<String, String> {
    Ok(format!(
        "{}:{}",
        string(cfg, "image")?,
        string(cfg, "installed_tag")?
    ))
}

/// The links ("claude://...") an app handles are looked up in this folder's cache.
fn refresh_links(entries: &Path) {
    let _ = Command::new("update-desktop-database")
        .arg("-q")
        .arg(entries)
        .status();
}

pub fn attach(root_cfg: &Value) -> Result<Json, String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("mounting the app image for every account needs root".into());
    }
    let cfg = config(root_cfg)?;
    let image = installed_image(cfg)?;
    if podman(&["image", "exists", &image]).is_err() {
        // Most machines: nothing to do is not a failure.
        detach(root_cfg)?;
        return Ok(json!({"attached": false, "reason": format!("{image} is not on this machine")}));
    }
    let meta: Json = serde_json::from_str(&podman(&["image", "inspect", &image])?).map_err(err)?;
    let meta = &meta[0];
    let id = meta["Id"].as_str().ok_or("the image has no ID")?;
    let id = format!("sha256:{}", id.trim_start_matches("sha256:"));
    let mut catalog = dock_projection(root_cfg, &id, std::env::consts::ARCH, meta)?;
    detach(root_cfg)?;

    let root = runtime_root(cfg)?;
    let (rootfs, icons) = (root.join("rootfs"), root.join("icons"));
    let entries = PathBuf::from(string(cfg, "desktop_entries")?);
    for dir in [&root, &rootfs, &icons, &entries] {
        public_dir(dir)?;
    }
    let mounted = podman(&["image", "mount", &id])?;
    launch::bind_read_only(Path::new(mounted.trim()), &rootfs)?;
    let done = publish_apps(cfg, &mut catalog, &rootfs, &icons, &entries);
    if done.is_err() {
        detach(root_cfg)?;
    }
    done?;
    publish(
        &root.join("catalog.json"),
        format!("{catalog:#}\n").as_bytes(),
    )?;
    refresh_links(&entries);
    Ok(catalog)
}

fn publish_apps(
    cfg: &Value,
    catalog: &mut Json,
    rootfs: &Path,
    icons: &Path,
    entries: &Path,
) -> Result<(), String> {
    let vendor = vendor_entries(rootfs);
    let rows = catalog["apps"].as_array_mut().ok_or("invalid catalog")?;
    for row in rows {
        let id = row["id"].as_str().ok_or("invalid app id")?.to_string();
        let spec = field(field(cfg, "apps")?, &id)?;
        let entrypoint = string(spec, "entrypoint")?;
        let meta = string(spec, "vendor_icon_metadata")?;
        let (mut schemes, mut class) = if meta.ends_with(".desktop") {
            parse_entry(&String::from_utf8_lossy(&image_file(
                rootfs, meta, MAX_ENTRY,
            )?))
        } else {
            (Vec::new(), None)
        };
        // A vendor may keep its link handler in a second entry; the SSOT names it.
        if let Some(extra) = spec.get("link_entry").and_then(Value::as_str) {
            let (more, its) = vendor
                .get(extra)
                .cloned()
                .ok_or(format!("{id}: no {extra}"))?;
            schemes.extend(more);
            class = class.or(its);
        }
        if let Some(named) = spec.get("window_class").and_then(Value::as_str) {
            class = Some(named.to_string());
        }
        if spec.get("link_schemes").is_some() {
            schemes.extend(
                super::array(spec, "link_schemes")?
                    .into_iter()
                    .map(String::from),
            );
        }
        schemes.sort();
        schemes.dedup();
        // The path itself, not where it leads: grok-bot's goes through an absolute /etc/alternatives link.
        if fs::symlink_metadata(rootfs.join(entrypoint.trim_start_matches('/'))).is_err() {
            return Err(format!("{id}: {entrypoint} is not in the image"));
        }
        let png = image_file(rootfs, string(spec, "vendor_icon_asset")?, MAX_ICON)?;
        if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(format!("{id}: the vendor icon is not a PNG"));
        }
        let icon = icons.join(format!("{id}.png"));
        publish(&icon, &png)?;
        row["schemes"] = json!(schemes);
        row["launch_admitted"] = json!(true);
        row["icon"] = json!(icon);
        row["reason"] = json!("Opens from the agent apps container");
        let desktop_id = row["desktop_id"].as_str().ok_or("invalid desktop id")?;
        let entry = desktop_entry(row, &icon, class.as_deref())?;
        publish(&entries.join(desktop_id), entry.as_bytes())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vendor_entry_keeps_own_schemes_and_leaves_the_web_to_the_browser() {
        let (schemes, class) = parse_entry(
            "[Desktop Entry]\nMimeType=x-scheme-handler/codex;x-scheme-handler/https;text/csv;x-scheme-handler/a b;\nStartupWMClass=ChatGPT\n[Desktop Action x]\nMimeType=x-scheme-handler/other;\n",
        );
        assert_eq!(schemes, ["codex"]);
        assert_eq!(class.as_deref(), Some("ChatGPT"));
    }
    #[test]
    fn entry_runs_the_launcher_and_refuses_injected_lines() {
        let row = json!({"id":"claude","title":"Claude Desktop","schemes":["claude"]});
        let text = desktop_entry(&row, Path::new("/run/x.png"), Some("Claude")).expect("entry");
        assert!(text.contains("\nExec=/usr/bin/miosd agent-apps launch claude %U\n"));
        assert!(text.contains("\nMimeType=x-scheme-handler/claude;\n"));
        let bad = json!({"id":"claude","title":"x\nExec=/bin/sh","schemes":[]});
        assert!(desktop_entry(&bad, Path::new("/run/x.png"), None).is_err());
    }
    #[test]
    fn image_files_cannot_lead_out_of_the_image() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path().canonicalize().expect("path");
        std::os::unix::fs::symlink("/etc/passwd", root.join("out")).expect("link");
        fs::write(root.join("in"), "x").expect("file");
        assert!(image_file(&root, "/out", 1 << 20).is_err());
        assert_eq!(image_file(&root, "/in", 10).expect("file"), b"x");
        assert!(image_file(&root, "/in", 0).is_err());
    }
}
