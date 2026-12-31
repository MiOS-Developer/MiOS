// AI-hint: The dock's view of a private agent app image: its catalog file and the official PNG icons taken from its packages, checked and shrunk.
// AI-doc: usr/share/doc/mios/guides/agent-apps.md
use super::{broker, err, field, lower_hex, sha256, storage, string, uid, usage, Fail, OWNER};
use mios_runtime::{port::mios_dock_icon_assets::png_icon, support};
use serde_json::{json, Value as Json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Component, Path},
    time::Duration,
};
use toml::Value;

const MAX_SOURCE: usize = 2 << 20;
const MAX_METADATA: usize = 65536;
const ROOTS: [&str; 4] = [
    "/usr/share/applications",
    "/usr/share/icons",
    "/usr/share/pixmaps",
    "/opt/mios-agent-apps",
];

struct Icon {
    app: String,
    metadata: String,
    name: String,
    asset: String,
}

/// Paths come from the settings alone, never from the dock or an argument.
fn vendor_paths(cfg: &Value, doc: &Json) -> Result<Vec<Icon>, String> {
    let apps = field(super::config(cfg)?, "apps")?;
    let rows = doc["apps"].as_array().ok_or("missing catalog apps")?;
    let icon = |row: &Json| {
        let app = row["id"].as_str().ok_or("invalid member ID")?;
        let spec = field(apps, app)?;
        let metadata = string(spec, "vendor_icon_metadata")?;
        let asset = string(spec, "vendor_icon_asset")?;
        for path in [metadata, asset].map(Path::new) {
            if path.components().any(|c| c == Component::ParentDir)
                || !ROOTS.iter().any(|root| path.starts_with(root))
            {
                return Err("vendor asset outside canonical package paths".into());
            }
        }
        if !asset.ends_with(".png")
            || !(metadata.ends_with(".desktop") || metadata.ends_with(".json"))
        {
            return Err("unsupported vendor icon format".into());
        }
        Ok(Icon {
            app: app.into(),
            metadata: metadata.into(),
            name: string(spec, "vendor_icon_name")?.into(),
            asset: asset.into(),
        })
    };
    rows.iter().map(icon).collect()
}

/// Reads exactly the named regular files out of the image, with no host directory mounted.
fn read_inputs(
    runtime: &Path,
    store: &Path,
    image: &str,
    icons: &[Icon],
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let files: BTreeSet<&str> = icons
        .iter()
        .flat_map(|i| [&i.metadata, &i.asset])
        .map(|path| path.trim_start_matches('/'))
        .collect();
    let mut command = broker::podman_private(runtime, store);
    command
        .args(["run", "--rm", "--pull=never", "--network=none", "--read-only"])
        .args(["--userns=host", "--user=1000:1000", "--cap-drop=all"])
        .args(["--security-opt=no-new-privileges", "--memory=128m", "--workdir", "/"])
        .args([image, "sh", "-ec"])
        .arg(r#"for f do test -f "$f"; test ! -L "$f"; test "$(stat -c %s -- "$f")" -le 2097152; done; exec tar --no-recursion -cf - -- "$@""#)
        .arg("icon-inputs")
        .args(&files);
    let done = support::run_command(command, None, Some(Duration::from_secs(20))).map_err(err)?;
    if done.timed_out || done.code != 0 {
        eprint!("{}", String::from_utf8_lossy(&done.stderr));
        return Err("could not read the icon inputs of the private image".into());
    }
    unpack(&done.stdout, &files)
}

fn unpack(raw: &[u8], files: &BTreeSet<&str>) -> Result<BTreeMap<String, Vec<u8>>, String> {
    if raw.len() > MAX_SOURCE * files.len() + 65536 {
        return Err("oversized icon archive".into());
    }
    let mut found = BTreeMap::new();
    for member in tar::Archive::new(raw).entries().map_err(err)? {
        let mut member = member.map_err(err)?;
        let name = String::from_utf8_lossy(&member.path_bytes()).into_owned();
        if !files.contains(name.as_str())
            || found.contains_key(&name)
            || !member.header().entry_type().is_file()
            || !(1..=MAX_SOURCE as u64).contains(&member.size())
        {
            return Err("unexpected icon input member".into());
        }
        let mut data = Vec::new();
        member.read_to_end(&mut data).map_err(err)?;
        if data.len() as u64 != member.size() {
            return Err("truncated icon input".into());
        }
        found.insert(name, data);
    }
    if found.len() != files.len() {
        return Err("missing icon inputs".into());
    }
    Ok(found)
}

/// The Icon of the [Desktop Entry] group; a repeated group or key is refused.
fn desktop_icon(text: &str) -> Result<String, String> {
    let (mut group, mut seen, mut icon) = (String::new(), BTreeSet::new(), None);
    for line in text.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with(['#', ';']) {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|x| x.split(']').next()) {
            group = name.into();
            if !seen.insert((group.clone(), None)) {
                return Err(format!("repeated group {name} in vendor desktop entry"));
            }
        } else if !line.starts_with(char::is_whitespace) {
            let (key, value) = line
                .split_once(['=', ':'])
                .filter(|_| !group.is_empty())
                .ok_or("malformed vendor desktop entry")?;
            let key = key.trim_end().to_lowercase();
            if group == "Desktop Entry" && key == "icon" {
                icon = Some(value.trim().to_owned());
            }
            if !seen.insert((group.clone(), Some(key))) {
                return Err("repeated key in vendor desktop entry".into());
            }
        }
    }
    icon.ok_or("vendor desktop entry names no icon".into())
}

/// The package's own metadata must name this icon and the asset must be the file that name stands for.
fn check_association(icon: &Icon, data: &[u8]) -> Result<(), String> {
    if data.len() > MAX_METADATA {
        return Err("oversized vendor icon metadata".into());
    }
    let actual = if icon.metadata.ends_with(".desktop") {
        let file = Path::new(&icon.asset).file_name().and_then(|n| n.to_str());
        if file != Some(format!("{}.png", icon.name).as_str()) {
            return Err("vendor desktop icon does not match asset name".into());
        }
        desktop_icon(std::str::from_utf8(data).map_err(err)?)?
    } else {
        // The archive's official product resource uses resources/linux/code.png.
        if !icon
            .asset
            .ends_with("/resources/app/resources/linux/code.png")
        {
            return Err("unexpected archive IDE icon resource".into());
        }
        let product: Json = serde_json::from_slice(data).map_err(err)?;
        product["linuxIconName"].as_str().unwrap_or_default().into()
    };
    if actual != icon.name {
        return Err("vendor icon association mismatch".into());
    }
    Ok(())
}

fn normalize(raw: &[u8]) -> Result<(Vec<u8>, (u32, u32)), String> {
    if raw.len() > MAX_SOURCE || !raw.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR") {
        return Err("not a bounded PNG".into());
    }
    png_icon(raw).map_err(err)
}

/// Writes a private file of `dir` in one step. Without `replace` an existing file stays and is an error.
fn publish(dir: &Path, name: &str, data: &[u8], replace: bool) -> Result<(), String> {
    let temp = dir.join(format!(".{name}.{}", std::process::id()));
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .and_then(|mut file| {
            file.write_all(data)?;
            file.sync_all()?;
            match replace {
                true => fs::rename(&temp, dir.join(name)),
                false => fs::hard_link(&temp, dir.join(name)),
            }
        });
    let _ = fs::remove_file(&temp);
    written.map_err(err)
}

/// Adds each app's icon to its row and returns what was taken from where. Only `write` touches the runtime.
fn project(
    icons: &[Icon],
    inputs: &BTreeMap<String, Vec<u8>>,
    doc: &mut Json,
    runtime: &Path,
    write: bool,
) -> Result<Json, String> {
    let dir = runtime.join("mios-agent-apps-icons");
    if write {
        if !dir.exists() {
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700).create(&dir).map_err(err)?;
        }
        storage::private_dir(&dir, uid(), 0o077)?;
    }
    let mut receipts = Vec::new();
    for (index, icon) in icons.iter().enumerate() {
        let input = |path: &str| {
            let data = inputs.get(path.trim_start_matches('/'));
            data.ok_or("missing icon inputs")
        };
        let raw = input(&icon.asset)?;
        check_association(icon, input(&icon.metadata)?)?;
        let (payload, (width, height)) = normalize(raw)?;
        let sha = sha256(&payload);
        let name = format!("{}-{sha}.png", icon.app);
        doc["apps"][index]["icon_asset"] =
            json!({"file":name,"sha256":sha,"width":width,"height":height});
        receipts.push(
            json!({"id":icon.app,"vendor_icon":icon.name,"source_sha256":sha256(raw),
            "source_bytes":raw.len(),"projected_sha256":sha,"width":width,"height":height,
            "bytes":payload.len()}),
        );
        if !write {
            continue;
        }
        if fs::symlink_metadata(dir.join(&name)).is_err() {
            publish(&dir, &name, &payload, false)?;
        } else if private_read(&dir.join(&name), payload.len(), uid())? != payload {
            return Err("unexpected existing content-addressed icon".into());
        }
    }
    Ok(Json::Array(receipts))
}

/// Takes the icons the settings name out of the image; the receipts go to standard error.
pub(super) fn vendor(
    cfg: &Value,
    doc: &mut Json,
    store: &Path,
    image: &str,
    write: bool,
) -> Result<(), String> {
    let runtime = Path::new("/run/user/1000");
    let icons = vendor_paths(cfg, doc)?;
    let store = storage::admit(store, false, &storage::Host::real())?.path;
    let inputs = read_inputs(runtime, &store, image, &icons)?;
    eprintln!(
        "{}",
        super::pretty(&project(&icons, &inputs, doc, runtime, write)?)?
    );
    Ok(())
}

pub(super) fn write_catalog(runtime: &Path, text: &str) -> Result<(), Fail> {
    let name = "mios-agent-apps-catalog.json";
    let held = fs::symlink_metadata(runtime.join(name));
    if held.is_ok_and(|st| !st.is_file() || st.uid() != uid() || st.mode() & 0o077 != 0) {
        return Err(usage("refusing unexpected catalog destination"));
    }
    Ok(publish(runtime, name, text.as_bytes(), true)?)
}

// The normal launcher remains blocked.  Preserve a previously generated
// local icon receipt only after bounded structural and content verification.
fn private_read(path: &Path, max: usize, owner: u32) -> Result<Vec<u8>, String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(err)?;
    let st = file.metadata().map_err(err)?;
    if !st.is_file() || st.uid() != owner || st.mode() & 0o077 != 0 || st.len() > max as u64 {
        return Err("invalid private icon receipt file".into());
    }
    let mut raw = Vec::new();
    file.take((max + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(err)?;
    if raw.len() > max {
        return Err("oversized icon receipt".into());
    }
    Ok(raw)
}
fn png_crc(raw: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in raw {
        crc ^= *byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb88320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}
fn png_dimensions(raw: &[u8]) -> Option<(u32, u32)> {
    if raw.len() < 45 || raw.len() > 256 * 1024 || &raw[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut offset = 8usize;
    let mut dim = None;
    let mut image_data = false;
    while offset.checked_add(12)? <= raw.len() {
        let n = u32::from_be_bytes(raw.get(offset..offset + 4)?.try_into().ok()?) as usize;
        let end = offset.checked_add(12)?.checked_add(n)?;
        if end > raw.len() {
            return None;
        }
        let expected_crc = u32::from_be_bytes(raw.get(end - 4..end)?.try_into().ok()?);
        if png_crc(raw.get(offset + 4..end - 4)?) != expected_crc {
            return None;
        }
        let kind = raw.get(offset + 4..offset + 8)?;
        let bytes = raw.get(offset + 8..offset + 8 + n)?;
        match kind {
            b"IHDR" if offset == 8 && n == 13 => {
                let w = u32::from_be_bytes(bytes[..4].try_into().ok()?);
                let h = u32::from_be_bytes(bytes[4..8].try_into().ok()?);
                if !(1..=256).contains(&w)
                    || !(1..=256).contains(&h)
                    || bytes[8..] != [8, 6, 0, 0, 0]
                {
                    return None;
                }
                dim = Some((w, h));
            }
            b"IDAT" if dim.is_some() && n > 0 => image_data = true,
            b"IEND" if image_data && n == 0 && end == raw.len() => return dim,
            _ => return None,
        }
        offset = end;
    }
    None
}
pub(super) fn preserve_verified_icons(catalog: &mut Json) {
    // Missing or stale receipts never prevent the ordinary generic fallback.
    let runtime = Path::new("/run/user/1000");
    let private = |path: &Path| storage::private_dir(path, OWNER, 0o077).is_ok();
    if uid() != OWNER || !private(runtime) {
        return;
    }
    let icons = runtime.join("mios-agent-apps-icons");
    if !private(&icons) {
        return;
    }
    let Ok(raw) = private_read(
        &runtime.join("mios-agent-apps-catalog.json"),
        128 * 1024,
        OWNER,
    ) else {
        return;
    };
    let Ok(old) = serde_json::from_slice::<Json>(&raw) else {
        return;
    };
    if old["schema_version"] != 1
        || old["image_id"] != catalog["image_id"]
        || old["image_digest"] != catalog["image_digest"]
    {
        return;
    }
    let Some(rows) = old["apps"].as_array() else {
        return;
    };
    let Some(new) = catalog["apps"].as_array_mut() else {
        return;
    };
    for row in new {
        let Some(id) = row["id"].as_str() else {
            continue;
        };
        let mut matches = rows
            .iter()
            .filter(|a| a["id"] == id && a["desktop_id"] == row["desktop_id"]);
        let Some(previous) = matches.next() else {
            continue;
        };
        if matches.next().is_some() {
            continue;
        }
        let asset = &previous["icon_asset"];
        let Some(sha) = asset["sha256"].as_str().filter(|x| lower_hex(x, 64)) else {
            continue;
        };
        let name = format!("{id}-{sha}.png");
        if asset["file"].as_str() != Some(name.as_str()) {
            continue;
        }
        let Ok(payload) = private_read(&icons.join(&name), 256 * 1024, OWNER) else {
            continue;
        };
        if sha256(&payload) != sha {
            continue;
        }
        let Some((w, h)) = png_dimensions(&payload) else {
            continue;
        };
        if asset["width"].as_u64() != Some(w as u64) || asset["height"].as_u64() != Some(h as u64) {
            continue;
        }
        row["icon_asset"] = serde_json::json!({"file":name,"sha256":sha,"width":w,"height":h});
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{changed, real, ADMITTED};
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = png_crc(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }
    /// One opaque colour, with a text chunk.
    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut head = [width, height].map(u32::to_be_bytes).concat();
        head.extend([8, 6, 0, 0, 0]);
        let row = [&[0][..], &[120, 50, 50, 255].repeat(width as usize)].concat();
        let mut pixels = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
        pixels.write_all(&row.repeat(height as usize)).unwrap();
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        chunk(&mut out, b"IHDR", &head);
        chunk(&mut out, b"tEXt", b"private\0not propagated");
        chunk(&mut out, b"IDAT", &pixels.finish().unwrap());
        chunk(&mut out, b"IEND", &[]);
        out
    }
    fn icon(metadata: &str, name: &str, asset: &str) -> Icon {
        let own = String::from;
        Icon {
            app: own("app"),
            metadata: own(metadata),
            name: own(name),
            asset: own(asset),
        }
    }

    #[test]
    fn an_icon_is_the_one_its_package_names() {
        let entry = "/usr/share/applications/a.desktop";
        let product = "/opt/mios-agent-apps/a/resources/app/product.json";
        let code = "/opt/mios-agent-apps/a/resources/app/resources/linux/code.png";
        let foo = "/usr/share/icons/foo.png";
        let ide = r#"{"linuxIconName":"ide"}"#;
        let one =
            "[Desktop Entry]\n# note\nName[de] = x\nIcon=foo\n[Desktop Action n]\nIcon=other\n";
        for (metadata, name, asset, data, good) in [
            (entry, "foo", foo, "[Desktop Entry]\nIcon=foo\n", true),
            (entry, "foo", foo, one, true),
            (entry, "bar", foo, "[Desktop Entry]\nIcon=foo\n", false),
            (
                entry,
                "bar",
                "/usr/share/icons/bar.png",
                "[Desktop Entry]\nIcon=foo\n",
                false,
            ),
            (
                entry,
                "foo",
                "/usr/share/icons/bar.png",
                "[Desktop Entry]\nIcon=foo\n",
                false,
            ),
            (
                entry,
                "foo",
                foo,
                "[Desktop Entry]\nIcon=foo\nIcon=foo\n",
                false,
            ),
            (entry, "foo", foo, "[Other]\nIcon=foo\n", false),
            (product, "ide", code, ide, true),
            (
                product,
                "ide",
                "/opt/mios-agent-apps/a/icon.png",
                ide,
                false,
            ),
            (product, "other", code, ide, false),
        ] {
            let got = check_association(&icon(metadata, name, asset), data.as_bytes());
            assert_eq!(
                got.is_ok(),
                good,
                "{metadata} {name} {asset} {data}: {got:?}"
            );
        }
        let long = [
            b"[Desktop Entry]\nIcon=foo\n".to_vec(),
            vec![b'#'; MAX_METADATA],
        ]
        .concat();
        assert!(check_association(&icon(entry, "foo", foo), &long).is_err());

        let doc = json!({"apps":ADMITTED.map(|id| json!({"id":id}))});
        assert_eq!(vendor_paths(&real(), &doc).unwrap().len(), ADMITTED.len());
        let doc = json!({"apps":[{"id":"chatgpt"}]});
        for (key, path) in [
            ("vendor_icon_asset", "/home/sample.png"),
            ("vendor_icon_asset", "/usr/share/icons/../../etc/x.png"),
            ("vendor_icon_asset", "/usr/share/icons/sample.svg"),
            ("vendor_icon_metadata", "/etc/chatgpt.desktop"),
            ("vendor_icon_metadata", "/usr/share/applications/chatgpt.sh"),
        ] {
            let cfg = changed(&["apps", "chatgpt", key], Some(Value::String(path.into())));
            assert!(vendor_paths(&cfg, &doc).is_err(), "{path}");
        }
    }

    #[test]
    fn an_icon_is_shrunk_stripped_and_written_once() {
        let source = png(512, 512);
        let (small, size) = normalize(&source).unwrap();
        assert_eq!(size, (256, 256));
        // The dock's own reader takes only plain raster chunks.
        assert_eq!(png_dimensions(&small), Some((256, 256)));
        assert!(!small.windows(7).any(|x| x == b"private"));
        assert_eq!(normalize(&png(40, 8)).unwrap().1, (40, 8));
        let mut animated = source.clone();
        let mut control = Vec::new();
        chunk(&mut control, b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]);
        animated.splice(33..33, control);
        for (name, bad) in [
            ("wide", png(1025, 1)),
            ("animated", animated),
            ("cut", source[..source.len() / 2].to_vec()),
            ("svg", b"<svg/>".to_vec()),
            ("long", [&source[..], &vec![0; MAX_SOURCE]].concat()),
        ] {
            assert!(normalize(&bad).is_err(), "{name}");
        }

        let icons = [icon(
            "/usr/share/applications/a.desktop",
            "foo",
            "/usr/share/icons/foo.png",
        )];
        let entry = b"[Desktop Entry]\nIcon=foo\n".to_vec();
        let mut raw = tar::Builder::new(Vec::new());
        let mut member = |name: &str, data: &[u8]| {
            let mut head = tar::Header::new_gnu();
            head.set_size(data.len() as u64);
            head.set_cksum();
            raw.append_data(&mut head, name, data).unwrap();
        };
        member("usr/share/applications/a.desktop", &entry);
        member("usr/share/icons/foo.png", &source);
        let raw = raw.into_inner().unwrap();
        let files = BTreeSet::from([
            "usr/share/applications/a.desktop",
            "usr/share/icons/foo.png",
        ]);
        let inputs = unpack(&raw, &files).unwrap();
        for files in [
            BTreeSet::from(["usr/share/applications/a.desktop"]),
            [&files, &BTreeSet::from(["usr/share/icons/b.png"])]
                .into_iter()
                .flatten()
                .copied()
                .collect(),
        ] {
            assert!(unpack(&raw, &files).is_err(), "{files:?}");
        }

        let temp = tempfile::tempdir().unwrap();
        let runtime = temp.path().canonicalize().unwrap();
        let row = json!({"apps":[{"id":"app"}]});
        let mut doc = row.clone();
        let receipts = project(&icons, &inputs, &mut doc, &runtime, false).unwrap();
        assert_eq!(
            fs::read_dir(&runtime).unwrap().count(),
            0,
            "nothing was asked for"
        );
        assert_eq!(receipts[0]["source_sha256"], json!(sha256(&source)));
        let asset = &doc["apps"][0]["icon_asset"];
        let sha = sha256(&small);
        let name = format!("app-{sha}.png");
        assert_eq!(
            *asset,
            json!({"file":name,"sha256":sha,"width":256,"height":256})
        );
        for _ in 0..2 {
            let mut again = row.clone();
            project(&icons, &inputs, &mut again, &runtime, true).unwrap();
            assert_eq!(again, doc);
        }
        let dir = runtime.join("mios-agent-apps-icons");
        let written = dir.join(&name);
        assert_eq!(fs::read(&written).unwrap(), small);
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            1,
            "a temporary file was left"
        );
        fs::write(&written, "changed").unwrap();
        assert!(project(&icons, &inputs, &mut doc, &runtime, true).is_err());
        assert_eq!(fs::read(&written).unwrap(), b"changed");

        assert!(write_catalog(&runtime, "one").is_ok() && write_catalog(&runtime, "two").is_ok());
        let catalog = runtime.join("mios-agent-apps-catalog.json");
        assert_eq!(fs::read(&catalog).unwrap(), b"two");
        assert_eq!(fs::metadata(&catalog).unwrap().mode() & 0o777, 0o600);
        fs::set_permissions(&catalog, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(write_catalog(&runtime, "three"), Err(Fail(2, _))));
        assert_eq!(fs::read(&catalog).unwrap(), b"two");
    }

    #[test]
    fn projected_png_requires_bounds_crc_and_only_raster_chunks() {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        chunk(&mut png, b"IHDR", &[0, 0, 1, 0, 0, 0, 1, 0, 8, 6, 0, 0, 0]);
        chunk(&mut png, b"IDAT", &[1, 2, 3]);
        chunk(&mut png, b"IEND", &[]);
        assert_eq!(png_dimensions(&png), Some((256, 256)));
        let mut broken = png.clone();
        broken[16] = 255;
        assert!(png_dimensions(&broken).is_none());
        png.push(0);
        assert!(png_dimensions(&png).is_none());
    }
}
