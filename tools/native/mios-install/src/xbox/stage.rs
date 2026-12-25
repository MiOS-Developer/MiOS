// AI-hint: Writes the whole Xbox image payload from the rendered xbox-spec.json and the verified build inputs: the rendered scripts plus every component, driver, installer, Portal, identity and shell file, each hashed into payload.json.
// AI-related: usr/libexec/mios/win/xbox/answer.py, tools/native/mios-install/src/xbox/answer.rs, tools/native/mios-install/src/xbox/setup_script.rs, tools/native/mios-install/src/xbox/build.rs
use super::{
    answer::{
        crlf, render_answer_file, render_registry, req, win_rel, write, PayloadError, PKT,
        PROVISION_SCRIPT, SETUP_SCRIPT, STATE_DIR,
    },
    base::{
        checked_path, checked_tree_file, sha256_bytes, sha256_file, shell_file_bytes, tree,
        vendored_member, SCHEMA,
    },
    identity::{oem_logo_bmp, rgb, solid_bmp},
    portal_home::{portal_home_config, read_portal_pack},
    setup_script::{
        installer, installer_names, render_setup_script, render_setupcomplete_cmd, shell_tools,
    },
    spec::guest_projection,
    value::{repr, Value},
};
use crate::dict;
use mios_runtime::support::{quiet_pipe, Outcome};
use regex::{Captures, Regex};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, Permissions},
    io::{self, Read, Seek},
    os::unix::fs::{DirBuilderExt, FileExt, PermissionsExt},
    path::{Path, PathBuf},
};
use zip::ZipArchive;

pub const TOOLS: &[mios_runtime::Tool] = &[("answer.py", main)];

fn fail<T>(why: impl Into<String>) -> Outcome<T> {
    Err(PayloadError(why.into()).into())
}

fn at(path: &Path) -> impl Fn(io::Error) -> PayloadError + '_ {
    move |e| PayloadError(format!("{}: {e}", path.display()))
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or_default()
}

fn text<'a>(row: &'a Value, key: &str, what: &str) -> Outcome<&'a str> {
    match row[key].as_str() {
        Some(text) => Ok(text),
        None => fail(format!("{what}.{key}: no text in xbox-spec.json")),
    }
}

fn row(name: &str, rel: &str, sha: &str) -> Value {
    dict! {"name" => name, "path" => rel, "sha256" => sha}
}

fn target(out: &Path, name: &str, rel: &str) -> Outcome<PathBuf> {
    Ok(checked_path(
        out,
        rel,
        &format!("{name} destination"),
        false,
    )?)
}

/// Copy the bytes, not the mode, of `src` to `rel` in the payload.
fn copy(out: &Path, name: &str, rel: &str, src: &Path) -> Outcome<Value> {
    let target = target(out, name, rel)?;
    if let Some(dir) = target.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut from = File::open(src).map_err(at(src))?;
    io::copy(&mut from, &mut File::create(&target).map_err(at(&target))?).map_err(at(src))?;
    Ok(row(name, rel, &sha256_file(&target)?))
}

/// `copy`, readable by all whatever the umask.
fn copy_public(out: &Path, name: &str, rel: &str, src: &Path) -> Outcome<Value> {
    let made = copy(out, name, rel, src)?;
    fs::set_permissions(out.join(rel), Permissions::from_mode(0o644))?;
    Ok(made)
}

fn put(out: &Path, name: &str, rel: &str, data: &[u8]) -> Outcome<Value> {
    let target = target(out, name, rel)?;
    write(&target, data, 0o644).map_err(at(&target))?;
    Ok(row(name, rel, &sha256_bytes(data)))
}

fn json_file(value: &Value) -> Vec<u8> {
    (value.json().pretty(2, true, true) + "\n").into_bytes()
}

/// The sha256 the native build recorded for `exe`.
fn native_sha(dir: &Path, exe: &str) -> Outcome<Option<String>> {
    let path = dir.join("manifest.json");
    let read = || -> Outcome<Value> { Value::parse_json(&fs::read_to_string(&path)?) };
    let made = read().map_err(|e| {
        PayloadError(format!(
            "windows.xbox.build.native_dir: {} unreadable ({e}); build build.native.windows first",
            path.display()
        ))
    })?;
    let rows = [&made, &made["artifacts"], &made["files"]];
    let rows = rows
        .iter()
        .find(|rows| rows.truthy() && rows.as_list().is_some());
    let named = |row: &&Value| {
        row["sha256"].truthy() && row["name"].text().to_lowercase() == exe.to_lowercase()
    };
    let found = rows.and_then(|rows| rows.rows().iter().rfind(named));
    Ok(found.map(|row| row["sha256"].to_string().to_lowercase()))
}

fn stage_components(x: &Value, out: &Path, root: &Path, native: &Path) -> Outcome<Vec<Value>> {
    let dest = win_rel(&req(x, "components.dest_dir")?.to_string());
    let mut staged = Vec::new();
    for (i, comp) in req(x, "components.ship")?.rows().iter().enumerate() {
        let what = format!("windows.xbox.components.ship[{i}]");
        let (name, source) = (text(comp, "name", &what)?, text(comp, "source", &what)?);
        let (path, file) = match text(comp, "kind", &what)? {
            "native" => {
                let word = |c: char| c.is_alphanumeric() || "_.-".contains(c);
                let built = source.strip_prefix("build.native.windows:");
                let Some(built) = built.filter(|b| !b.is_empty() && b.chars().all(word)) else {
                    return fail(format!(
                        "{what}.source: native source must be build.native.windows:<name>"
                    ));
                };
                let exe = format!("{built}.exe");
                let path = native.join(&exe);
                let want = native_sha(native, &exe)?.filter(|_| path.is_file());
                let Some(want) = want else {
                    let dir = native.display();
                    return fail(format!(
                        "component {name}: {exe} is not in the native build output ({dir})"
                    ));
                };
                if sha256_file(&path).map_err(at(&path))? != want {
                    let path = path.display();
                    return fail(format!(
                        "component {name}: {path} does not match the native build manifest"
                    ));
                }
                (path, format!("{name}.exe"))
            }
            "script" | "binary" | "config" => {
                if source.starts_with('/') || source.split('/').any(|part| part == "..") {
                    return fail(format!("{what}.source: must be a tree-relative path"));
                }
                let path = root.join(source);
                if !path.is_file() {
                    return fail(format!(
                        "component {name}: {source} missing in the MiOS tree"
                    ));
                }
                (path, file_name(source).to_owned())
            }
            kind => return fail(format!("{what}.kind: {} unknown", repr(kind))),
        };
        staged.push(copy(out, name, &format!("{dest}/{file}"), &path)?);
    }
    let gpu = req(x, "gpu")?;
    let source = root.join(req(x, "drivers.gpu_step")?.to_string());
    if !source.is_file() {
        return fail(
            "windows.xbox.drivers.gpu_step: the GPU detection script is missing in the MiOS tree",
        );
    }
    let rel = win_rel(text(gpu, "script_path", "windows.xbox.gpu")?);
    let mut made = copy(out, "mios-gpu-driver", &rel, &source)?;
    if let Some(made) = made.as_dict_mut() {
        made.insert("task", text(gpu, "task_name", "windows.xbox.gpu")?);
    }
    staged.push(made);
    let source = root.join(PROVISION_SCRIPT);
    if !source.is_file() {
        return fail(format!("{PROVISION_SCRIPT} missing"));
    }
    let rel = format!("{dest}/windows/{}", file_name(PROVISION_SCRIPT));
    staged.push(copy(out, "MiOS-Xbox.Provision", &rel, &source)?);
    Ok(staged)
}

/// A build input directory.
fn input_dir<'a>(inputs: &'a Value, key: &str, why: &str) -> Outcome<&'a Path> {
    match Path::new(inputs[key].text()) {
        dir if dir.is_dir() => Ok(dir),
        _ => fail(format!("build input {key}: {why} (inputs.json)")),
    }
}

/// Every file below `dir` as (directory, name), the directory relative to the top. Linked directories are left out.
fn files_below(dir: &Path, rel: &str, found: &mut Vec<(String, String)>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir() {
            files_below(&entry.path(), &format!("{rel}{name}/"), found)?;
        } else if !entry.path().is_dir() {
            found.push((rel.to_owned(), name));
        }
    }
    Ok(())
}

/// What the SYSTEM stage needs beside the components: the SSH inputs, the packages the capability fallback installs
/// from, the drivers, the wallpaper page, and a host copy with its .cfg for each service MiosServiceTool hosts.
fn stage_extras(doc: &Value, inputs: &Value, out: &Path, root: &Path) -> Outcome<Vec<Value>> {
    let x = &doc["spec"];
    let dest_dir = req(x, "components.dest_dir")?;
    let dest = win_rel(&dest_dir.to_string());
    let ship = req(x, "components.ship")?.rows();
    let shipped = |name: &Value| ship.iter().rfind(|comp| comp["name"] == *name);
    let mut rows = Vec::new();

    let ssh = &doc["ssh"];
    if !ssh["authorized_keys"].truthy() || !ssh["windows"].truthy() {
        return fail("xbox-spec.json ssh: missing (render it with render_spec.py)");
    }
    let Ok(port) = ssh["port"].to_string().trim().parse::<i64>() else {
        return fail("xbox-spec.json ssh.port: not an integer");
    };
    let settings = json_file(&dict! {"port" => port, "windows" => &ssh["windows"]});
    let rel = win_rel(text(ssh, "settings_path", "xbox-spec.json ssh")?);
    rows.push(put(out, "ssh-settings", &rel, &settings)?);
    let keys = ssh["authorized_keys"].rows().iter();
    let keys: String = keys.map(|key| format!("{key}\n")).collect();
    if !keys.is_ascii() {
        return fail("xbox-spec.json ssh.authorized_keys: not ASCII");
    }
    let rel = win_rel(text(ssh, "authorized_keys_path", "xbox-spec.json ssh")?);
    rows.push(put(out, "ssh-authorized-keys", &rel, keys.as_bytes())?);

    let caps = req(x, "features.capabilities_add")?.rows();
    if !caps.is_empty() {
        let dir = input_dir(
            inputs,
            "fod_dir",
            "the capability FOD set is not fetched/verified",
        )?;
        let arch = req(x, "source.arch")?;
        // A capability name holds dots, so it is no dotted lookup.
        let packages = req(x, "features.capability_fod")?;
        let package = |cap: &Value| &packages[cap.text()]["package"];
        let missing: Vec<Value> = caps
            .iter()
            .filter(|cap| !package(cap).truthy())
            .cloned()
            .collect();
        if !missing.is_empty() {
            let missing = Value::List(missing).repr();
            return fail(format!(
                "windows.xbox.features.capability_fod: no FOD package for {missing}"
            ));
        }
        // The file name Microsoft's repository gives a capability package.
        let cab = |cap| format!("{}~{PKT}~{arch}~~.cab", package(cap));
        let mut want: Vec<String> = caps.iter().map(cab).collect();
        want.push(req(x, "features.fod_metadata")?.to_string());
        let mut have = BTreeMap::new();
        for entry in fs::read_dir(dir).map_err(at(dir))? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            have.insert(name.to_lowercase(), name);
        }
        for cab in want {
            let Some(name) = have.get(&cab.to_lowercase()) else {
                return fail(format!("build input fod_dir: {cab} missing (resolve + fetch stage it from the UUP update)"));
            };
            let rel = format!("{dest}/fod/{name}");
            rows.push(copy_public(
                out,
                &format!("fod:{cab}"),
                &rel,
                &dir.join(name),
            )?);
        }
    }

    let dir = input_dir(
        inputs,
        "drivers_dir",
        "the verified virtio driver tree is not staged",
    )?;
    let mut files = Vec::new();
    files_below(dir, "", &mut files).map_err(at(dir))?;
    // By directory without its closing slash: `a` before `a-b` before `a/c`.
    files.sort_by(|a, b| (a.0.trim_end_matches('/'), &a.1).cmp(&(b.0.trim_end_matches('/'), &b.1)));
    for (below, name) in files {
        let file = format!("{below}{name}");
        let rel = format!("{dest}/drivers/{file}");
        rows.push(copy_public(
            out,
            &format!("driver:{file}"),
            &rel,
            &dir.join(&file),
        )?);
    }

    let setup = &req(x, "wallpaper")?["setup_component"];
    let page = text(&doc["resolved"], "wallpaper.html_ref", "resolved")?;
    let source = root.join(page.trim_start_matches('/'));
    if !source.is_file() {
        return fail(format!(
            "windows.xbox.wallpaper.html_ref: {page} missing in the MiOS tree"
        ));
    }
    let rel = win_rel(text(&doc["resolved"], "wallpaper.target_ref", "resolved")?);
    rows.push(copy_public(out, "wallpaper-page", &rel, &source)?);
    if shipped(setup).is_none() {
        return fail("windows.xbox.wallpaper.setup_component: not a components.ship entry");
    }

    let services = req(x, "services")?.as_dict().into_iter();
    for (name, service) in services.flat_map(|rows| rows.items()) {
        if service["host"].text() != "MiosServiceTool" {
            continue;
        }
        let what = format!("windows.xbox.services.{name}");
        let Some(tool) = shipped(&"MiosServiceTool".into()) else {
            return fail(format!("{what}: MiosServiceTool is not shipped"));
        };
        let tool = format!("{dest}/{}", file_name(tool["source"].text()));
        if !out.join(&tool).is_file() {
            return fail(format!("{what}: {tool} not staged"));
        }
        let Some(comp) = shipped(&service["component"]) else {
            return fail(format!("{what}.component: not a components.ship entry"));
        };
        let exe = match comp["kind"].text() {
            "native" => format!("{}.exe", comp["name"]),
            _ => file_name(comp["source"].text()).to_owned(),
        };
        let host = format!("{dest}/{}", text(service, "host_name", &what)?);
        rows.push(copy_public(
            out,
            &format!("service-host:{name}"),
            &format!("{host}.exe"),
            &out.join(&tool),
        )?);
        // MiosServiceTool reads <its exe>.cfg: line 1 the program, line 2 its arguments.
        let args = Some(&service["args"]).filter(|args| args.truthy());
        let args = args.map(Value::to_string).unwrap_or_default();
        rows.push(put(
            out,
            &format!("service-host-cfg:{name}"),
            &format!("{host}.cfg"),
            format!("{dest_dir}\\{exe}\r\n{args}\r\n").as_bytes(),
        )?);
    }
    Ok(rows)
}

/// The Portal as the Xbox mode home: its built app folder, the register script, the launcher source and the script's
/// inputs. No built app is an error, unless the home is off.
fn stage_portal_home(doc: &Value, inputs: &Value, out: &Path, root: &Path) -> Outcome<Vec<Value>> {
    let rec = &doc["portal_home"];
    if rec.as_dict().is_none() {
        return fail("xbox-spec.json has no portal_home record (render it with render_spec.py)");
    }
    if !rec["enable"].truthy() {
        return Ok(Vec::new());
    }
    let given = [&inputs["portal_pack_dir"], &rec["pack_dir"]];
    let pack = Path::new(given.iter().find(|p| p.truthy()).map_or("", |p| p.text()));
    let pack_manifest = read_portal_pack(pack, true)?;
    let config = portal_home_config(
        rec,
        &pack_manifest,
        None,
        doc["region"]["ui_language"].text(),
    )?;
    let mut rows = Vec::new();
    let app = pack.join(pack_manifest["app_dir"].text());
    let portal = win_rel(rec["portal_dir"].text());
    let files = pack_manifest["files"].as_dict().into_iter();
    let mut files: Vec<_> = files.flat_map(|files| files.items()).collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    for (file, sha) in files {
        let source = checked_path(&app, file, "portal_home app file", false)?;
        let (name, rel) = (format!("portal:{file}"), format!("{portal}/{file}"));
        copy(out, &name, &rel, &source)?;
        // The recorded sum: the worker then refuses a file that changed since it was verified.
        rows.push(row(&name, &rel, sha.text()));
    }
    let dest = win_rel(&req(&doc["spec"], "components.dest_dir")?.to_string());
    let home = win_rel(rec["home_dir"].text());
    for (name, key, dir) in [
        (
            "portal-home:register",
            "register_script",
            format!("{dest}/windows"),
        ),
        ("portal-home:launcher", "launcher_source", home),
    ] {
        let source = rec[key].text();
        let what = format!("windows.xbox.portal_home.{key}");
        let path = checked_tree_file(root, source, &what, false)?;
        rows.push(copy(
            out,
            name,
            &format!("{dir}/{}", file_name(source)),
            &path,
        )?);
    }
    let rel = win_rel(rec["config_path"].text());
    rows.push(put(out, "portal-home:config", &rel, &json_file(&config))?);
    Ok(rows)
}

/// What a cursor build's install.inf installs.
#[derive(Debug, Default, PartialEq)]
struct CursorInf {
    scheme_name: String,
    cur_dir: String,
    /// The file of each role; role names in lower case, as Windows compares them.
    roles: BTreeMap<String, String>,
    order: Vec<String>,
}

fn parse_cursor_inf(text: &str) -> Outcome<CursorInf> {
    let mut sections: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut current = None;
    for line in text.split(['\n', '\r']).map(str::trim) {
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        let name = line.strip_prefix('[').and_then(|l| l.strip_suffix(']'));
        if let Some(name) = name.filter(|name| !name.is_empty() && !name.contains(']')) {
            current = Some(name);
        } else if let Some(name) = current {
            sections.entry(name).or_default().push(line);
        }
    }
    let lines = |name: &str| sections.get(name).into_iter().flatten().copied();
    let strings: BTreeMap<String, &str> = lines("Strings")
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            let value = value.trim().strip_prefix('"')?.strip_suffix('"')?;
            Some((key.trim().to_lowercase(), value)).filter(|row| !row.0.is_empty())
        })
        .collect();
    let named = Regex::new("%([^%]+)%")?;
    let file = |text: &str| {
        let full = named.replace_all(text, |found: &Captures| {
            let value = strings.get(&found[1].to_lowercase());
            value.map_or_else(|| found[0].to_owned(), |value| (*value).to_owned())
        });
        full.rsplit('\\').next().unwrap_or_default().to_owned()
    };
    let mut inf = CursorInf::default();
    for line in lines("Wreg") {
        let parts: Vec<_> = line.splitn(5, ',').map(str::trim).collect();
        if let ["HKCU", key, role, _, value] = parts[..] {
            if key.trim_matches('"') == r"Control Panel\Cursors" && !role.is_empty() {
                let value = file(value.trim_matches('"'));
                inf.roles.insert(role.to_lowercase(), value);
            }
        }
    }
    for line in lines("Scheme.Reg") {
        if let Some(value) = line.splitn(5, ',').nth(4) {
            let value = value.trim().trim_matches('"');
            inf.order = value.split(',').map(file).collect();
        }
    }
    let string = |key: &str| strings.get(key).copied().unwrap_or_default().to_owned();
    (inf.scheme_name, inf.cur_dir) = (string("scheme_name"), string("cur_dir"));
    Ok(inf)
}

pub(super) fn open_zip(path: &Path) -> Outcome<ZipArchive<File>> {
    let file = File::open(path).map_err(at(path))?;
    ZipArchive::new(file).map_err(|e| format!("{}: {e}", path.display()).into())
}

/// One member's bytes, or None when the archive has no such member.
pub(super) fn member(
    zip: &mut ZipArchive<impl Read + Seek>,
    name: &str,
) -> Outcome<Option<Vec<u8>>> {
    let Some(index) = zip.index_for_name(name) else {
        return Ok(None);
    };
    let mut data = Vec::new();
    let read = zip.by_index(index).map_err(io::Error::from);
    read.and_then(|mut file| file.read_to_end(&mut data))
        .map_err(|e| format!("archive member {name}: {e}"))?;
    Ok(Some(data))
}

fn pixels(row: &Value, what: &str) -> Outcome<usize> {
    let px = row["px"].as_int().and_then(|px| usize::try_from(px).ok());
    px.ok_or_else(|| PayloadError(format!("{what}.px: not a size in xbox-spec.json")).into())
}

/// The MiOS identity files: the fetched cursor build checked against its own install.inf, the SSOT font family, and the
/// theme background and OEM logo rendered again. Anything that differs from the spec refuses the payload.
fn stage_identity(doc: &Value, inputs: &Value, out: &Path, root: &Path) -> Outcome<Vec<Value>> {
    let identity = &doc["identity"];
    let (cur, font) = (&identity["cursor"], &identity["font"]);
    if cur.as_dict().is_none() || font.as_dict().is_none() {
        return fail("xbox-spec.json has no identity record (render it with render_spec.py)");
    }
    let mut rows = Vec::new();
    let archive = &inputs["identity"]["cursor_archive"];
    let path = Path::new(archive["path"].text());
    if !path.is_file() {
        return fail("build input identity.cursor_archive: not fetched/verified (inputs.json)");
    }
    if sha256_file(path).map_err(at(path))? != archive["sha256"].text().to_lowercase() {
        return fail("cursor archive sha256 differs from the one fetch.py recorded (inputs.json)");
    }
    if archive["asset"] != cur["asset"] {
        let (have, want) = (archive["asset"].repr(), cur["asset"].repr());
        return fail(format!("cursor archive {have} is not the spec's {want}"));
    }
    let mut zip = open_zip(path)?;
    let variant = &cur["variant_dir"];
    let name = format!("{variant}/install.inf");
    let Some(inf) = member(&mut zip, &name)? else {
        return fail(format!("cursor archive has no {name}"));
    };
    let inf = String::from_utf8_lossy(&inf);
    let inf = parse_cursor_inf(inf.strip_prefix('\u{feff}').unwrap_or(&inf))?;
    let mut problems = Vec::new();
    if inf.scheme_name != cur["scheme_name"].text() {
        problems.push(format!("SCHEME_NAME {}", repr(&inf.scheme_name)));
    }
    let dir = inf.cur_dir.replace('/', "\\");
    if dir.trim_matches('\\') != cur["install_dir"].text() {
        problems.push(format!("CUR_DIR {}", repr(&inf.cur_dir)));
    }
    let files = cur["scheme_files"].rows();
    if !files.iter().map(Value::text).eq(inf.order.iter()) {
        problems.push("the scheme file order".into());
    }
    let roles = cur["roles"].as_dict().into_iter();
    let roles: BTreeMap<_, _> = roles
        .flat_map(|roles| roles.items())
        .map(|(role, file)| (role.to_lowercase(), file.to_string()))
        .collect();
    if roles != inf.roles {
        problems.push("the role map".into());
    }
    if !problems.is_empty() {
        let problems = problems.join("; ");
        return fail(format!(
            "cursor archive install.inf disagrees with [theme.cursor_windows]: {problems}"
        ));
    }
    for file in files {
        let Some(data) = member(&mut zip, &format!("{variant}/{file}"))? else {
            return fail(format!("cursor file {file} is missing from {variant}"));
        };
        let rel = format!("{}/{file}", cur["dest_dir"]);
        rows.push(put(out, &format!("cursor:{file}"), &rel, &data)?);
    }

    let source = font["archive"].text();
    let mut path = checked_path(root, source, "identity.font archive", false)?;
    if !path.is_file() {
        // Tracked only inside a vendored bundle.
        match vendored_member(root, source) {
            Ok(found) => path = found,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    let changed = |sha: &Value, have: &str| sha.text().to_lowercase() != have;
    if !path.is_file()
        || changed(
            &font["archive_sha256"],
            &sha256_file(&path).map_err(at(&path))?,
        )
    {
        return fail(format!(
            "{source} is absent or changed since the spec was rendered"
        ));
    }
    let mut zip = open_zip(&path)?;
    for entry in font["files"].rows() {
        let file = &entry["file"];
        let data = member(&mut zip, entry["member"].text())?;
        let data = data.filter(|data| entry["sha256"].text() == sha256_bytes(data));
        let Some(data) = data else {
            return fail(format!(
                "font {file}: sha256 differs from the rendered spec"
            ));
        };
        let rel = format!("{}/{file}", font["dest_dir"]);
        rows.push(put(out, &format!("font:{file}"), &rel, &data)?);
    }

    let ground = &identity["theme"]["background"];
    if !ground["path"].truthy() || !ground["sha256"].truthy() {
        return fail(
            "xbox-spec.json has no identity.theme.background (render it with render_spec.py)",
        );
    }
    let colour = rgb(ground["color"].text(), "identity.theme.background.color")?;
    let data = solid_bmp(colour, pixels(ground, "identity.theme.background")?);
    if sha256_bytes(&data) != ground["sha256"].text() {
        return fail("theme background: the rendered image differs from the spec's sha256");
    }
    rows.push(put(out, "theme:background", ground["path"].text(), &data)?);

    let logo = &identity["oem_logo"];
    if ["path", "sha256", "source"]
        .iter()
        .any(|key| !logo[*key].truthy())
    {
        return fail("xbox-spec.json has no identity.oem_logo (render it with render_spec.py)");
    }
    let source = logo["source"].text();
    let mark = checked_path(root, source, "identity.oem_logo source", false)?;
    let found = mark.is_file();
    let mark = if found {
        fs::read(&mark).map_err(at(&mark))?
    } else {
        Vec::new()
    };
    if !found || changed(&logo["source_sha256"], &sha256_bytes(&mark)) {
        return fail(format!(
            "{source} is absent or changed since the spec was rendered"
        ));
    }
    let colour = rgb(logo["background"].text(), "identity.oem_logo.background")?;
    let data = oem_logo_bmp(&mark, pixels(logo, "identity.oem_logo")?, colour)?;
    if sha256_bytes(&data) != logo["sha256"].text() {
        return fail("OEM logo: the rendered image differs from the spec's sha256");
    }
    rows.push(put(out, "oem:logo", logo["path"].text(), &data)?);
    Ok(rows)
}

/// The shell tool archive's files as (member, path below the tool's folder). Judged on the raw names, before a single
/// top folder is dropped; one unsafe member refuses the archive.
fn tool_members(path: &Path, zip: &mut ZipArchive<File>) -> Outcome<Vec<(String, String)>> {
    let raw = File::open(path).map_err(at(path))?;
    let mut names = Vec::new();
    for index in 0..zip.len() {
        let file = zip.by_index_raw(index)?;
        let name = file.name().to_owned();
        if name.ends_with('/') {
            continue;
        }
        // The high half of the external attributes: unix_mode() ignores it in an archive that says it is from DOS.
        let mut mode = [0; 2];
        raw.read_exact_at(&mut mode, file.central_header_start() + 40)?;
        let odd = |part: &str| ["", ".", ".."].contains(&part);
        if u16::from_le_bytes(mode) & 0o170000 == 0o120000
            || name.contains([':', '\\'])
            || name.split('/').any(odd)
        {
            return fail(format!(
                "build input shell.fastfetch: unsafe archive member {}",
                repr(&name)
            ));
        }
        names.push(name);
    }
    let tops: BTreeSet<_> = names
        .iter()
        .map(|name| name.split_once('/').map(|parts| parts.0))
        .collect();
    let drop = tops.len() == 1 && !tops.contains(&None);
    let below = |name: String| {
        let below = name.split_once('/').filter(|_| drop);
        let below = below.map_or(name.as_str(), |parts| parts.1).to_owned();
        (name, below)
    };
    Ok(names.into_iter().map(below).collect())
}

/// The MiOS Windows shell: every rendered or tree file with the spec's sha256, and the two tools from the build inputs.
/// PowerShell itself is an installer the SYSTEM stage runs.
fn stage_shell(doc: &Value, inputs: &Value, out: &Path, root: &Path) -> Outcome<Vec<Value>> {
    let tools = shell_tools(doc)?;
    let mut rows = Vec::new();
    for file in doc["shell"]["files"].rows() {
        let name = &file["name"];
        let data = shell_file_bytes(file, root)
            .map_err(|e| PayloadError(format!("shell file {name}: {e}")))?;
        if sha256_bytes(&data) != file["sha256"].text() {
            return fail(format!(
                "shell file {name}: bytes differ from the rendered spec's sha256"
            ));
        }
        let rel = file["path"].text();
        rows.push(put(out, &format!("shell:{name}"), rel, &data)?);
    }
    let input = |tool: &str| {
        let row = &inputs["shell"][tool];
        let path = Path::new(row["path"].text());
        if !path.is_file() || !row["sha256"].truthy() {
            return fail(format!(
                "build input shell.{tool}: not fetched/verified (inputs.json)"
            ));
        }
        if sha256_file(path).map_err(at(path))? != row["sha256"].text().to_lowercase() {
            return fail(format!("build input shell.{tool}: sha256 differs from inputs.json (changed since the fetch)"));
        }
        Ok(path)
    };
    let (prompt, archive) = (input("oh_my_posh")?, input("fastfetch")?);
    let rel = tools["oh_my_posh"]["path"].text();
    rows.push(copy_public(out, "shell:oh_my_posh", rel, prompt)?);
    let fetch = &tools["fastfetch"];
    let (dest, exe) = (fetch["dest_dir"].text(), fetch["path"].text());
    let mut zip = open_zip(archive)?;
    let mut found = false;
    for (name, below) in tool_members(archive, &mut zip)? {
        let data = member(&mut zip, &name)?.unwrap_or_default();
        let rel = format!("{dest}/{below}");
        rows.push(put(out, &format!("shell:fastfetch/{below}"), &rel, &data)?);
        found |= rel == exe;
    }
    if !found {
        let exe = file_name(exe);
        return fail(format!(
            "build input shell.fastfetch: the archive has no {exe}"
        ));
    }
    Ok(rows)
}

/// Write the payload into the new or empty directory `out`; returns its summary, which holds no secret.
pub fn render_payload(
    doc: &Value,
    inputs: &Value,
    out: &Path,
    root: &Path,
    native: Option<&Path>,
) -> Outcome<Value> {
    let x = &doc["spec"];
    if doc["schema"] != Value::Int(SCHEMA)
        || doc.get("spec").is_none()
        || doc.get("users").is_none()
    {
        return fail("not a render_spec.py xbox-spec.json");
    }
    if doc["projection"].text() == "guest" {
        return fail(
            "a guest projection carries no credentials; render the payload from the full spec",
        );
    }
    let fresh = !out.exists();
    if !fresh && fs::read_dir(out).map_err(at(out))?.next().is_some() {
        let out = out.display();
        return fail(format!(
            "{out} is not empty (a payload is rendered into a fresh directory)"
        ));
    }
    let native: PathBuf = match native {
        Some(dir) => dir.to_owned(),
        None => req(x, "build.native_dir")?.to_string().into(),
    };
    if fresh {
        if let Some(above) = out.parent() {
            fs::create_dir_all(above).map_err(at(above))?;
        }
        let made = fs::DirBuilder::new().mode(0o700).create(out);
        made.map_err(at(out))?;
    }
    let save = |rel: String, data: Vec<u8>, mode| {
        let path = out.join(rel);
        write(&path, &data, mode).map_err(at(&path))
    };
    // It holds the account credentials.
    save("autounattend.xml".into(), render_answer_file(doc)?, 0o600)?;
    let scripts = "Windows/Setup/Scripts";
    let hook = render_setupcomplete_cmd(doc)?;
    if !hook.is_ascii() {
        return fail("SetupComplete.cmd: not ASCII");
    }
    save(
        format!("{scripts}/SetupComplete.cmd"),
        hook.into_bytes(),
        0o644,
    )?;
    let script = crlf(&render_setup_script(doc, inputs, root)?);
    save(format!("{scripts}/{SETUP_SCRIPT}"), script, 0o644)?;
    let registry = render_registry(doc)?;
    save(format!("{STATE_DIR}/xbox-registry.reg"), registry, 0o644)?;
    let guest = json_file(&guest_projection(doc));
    save(format!("{STATE_DIR}/xbox-spec.json"), guest, 0o644)?;

    let mut components = stage_components(x, out, root, &native)?;
    components.extend(stage_extras(doc, inputs, out, root)?);
    components.extend(stage_portal_home(doc, inputs, out, root)?);
    let dest = win_rel(&req(x, "components.dest_dir")?.to_string());
    let names = installer_names(doc, inputs)?;
    let mut installers = Vec::new();
    for (role, name) in names {
        let input = installer(inputs, role)?;
        let rel = format!("{dest}/installers/{name}");
        copy(out, role, &rel, Path::new(input["path"].text()))?;
        let given = |key: &str| input.get(key).cloned().unwrap_or_else(|| "".into());
        let row = dict! {
            "path" => rel,
            "sha256" => &input["sha256"],
            "version" => given("version"),
            "signer" => given("signer"),
        };
        installers.push((role, row));
    }
    let identity = stage_identity(doc, inputs, out, root)?;
    let shell = stage_shell(doc, inputs, out, root)?;
    // The cursor build floats, so the payload records which one it carries.
    let archive = &inputs["identity"]["cursor_archive"];
    let cursor = [
        "asset",
        "version",
        "tag",
        "url",
        "sha256",
        "integrity",
        "anchor",
    ]
    .iter()
    .map(|key| (*key, archive.get(key).cloned().unwrap_or_else(|| "".into())));
    let items = doc["registry"].rows().len() + doc["debloat_services"].rows().len();
    let summary = dict! {
        "schema" => "mios-xbox-payload/1",
        "components" => components,
        "installers" => installers.into_iter().collect::<Value>(),
        "identity" => identity,
        "shell" => shell,
        "sources" => dict! {"cursor" => cursor.collect::<Value>()},
        "registry_items" => items as i64,
        "answer_file" => "autounattend.xml",
    };
    save(
        format!("{STATE_DIR}/payload.json"),
        json_file(&summary),
        0o644,
    )?;
    Ok(summary)
}

const USAGE: &str = "\
usage: answer.py [-h] --spec SPEC --inputs INPUTS --out OUT [--root ROOT]
                 [--native-dir NATIVE_DIR]";
const HELP: &str = "\
Render the MiOS-Xbox image payload from xbox-spec.json

options:
  -h, --help            show this help message and exit
  --spec SPEC
  --inputs INPUTS       inputs.json written by fetch.py
  --out OUT
  --root ROOT           MiOS tree holding the component sources
  --native-dir NATIVE_DIR";

const OPTIONS: [&str; 5] = ["--spec", "--inputs", "--out", "--root", "--native-dir"];

/// The values of OPTIONS, in that order.
fn parse(args: &[String]) -> Result<[Option<&str>; 5], String> {
    let (mut given, mut unknown) = ([None; 5], Vec::new());
    let mut rest = args.iter().map(String::as_str).peekable();
    while let Some(arg) = rest.next() {
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
        let Some(slot) = OPTIONS.iter().position(|option| *option == name) else {
            unknown.push(arg);
            continue;
        };
        let value = value.or_else(|| rest.next_if(|next| *next == "-" || !next.starts_with('-')));
        given[slot] = Some(value.ok_or(format!("argument {name}: expected one argument"))?);
    }
    let missing = (0..3).filter(|i| given[*i].is_none());
    let missing: Vec<_> = missing.map(|i| OPTIONS[i]).collect();
    if !missing.is_empty() {
        let missing = missing.join(", ");
        return Err(format!("the following arguments are required: {missing}"));
    }
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    Ok(given)
}

/// 0 rendered, 2 the spec, an input or the command line is wrong (named).
fn main(args: &[String]) -> i32 {
    quiet_pipe();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{USAGE}\n\n{HELP}");
        return 0;
    }
    let given = match parse(args) {
        Ok(given) => given,
        Err(why) => {
            eprintln!("{USAGE}\nanswer.py: error: {why}");
            return 2;
        }
    };
    let [spec, inputs, out] = [0, 1, 2].map(|i| given[i].unwrap_or_default());
    let load = |path: &str| -> Outcome<Value> {
        let text = fs::read_to_string(path).map_err(at(Path::new(path)))?;
        Value::parse_json(&text).map_err(|e| format!("{path}: {e}").into())
    };
    let made = || {
        let root = given[3].map_or_else(tree, PathBuf::from);
        let native = given[4].filter(|dir| !dir.is_empty()).map(Path::new);
        render_payload(&load(spec)?, &load(inputs)?, Path::new(out), &root, native)
    };
    match made() {
        Ok(made) => {
            let installers = made["installers"].as_dict().map_or(0, |rows| rows.len());
            eprintln!(
                "answer: payload {out}: {} components, {installers} installers, {} registry values",
                made["components"].rows().len(),
                made["registry_items"]
            );
            0
        }
        Err(e) => {
            eprintln!("answer: {e}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xbox::{
        testing::{self, at_mut, cursor_inputs, live, put, put_zip, read_utf, repo, set, Case},
        xml,
    };
    use tempfile::{tempdir, TempDir};

    fn save(dir: &TempDir, rel: &str, data: impl AsRef<[u8]>) -> PathBuf {
        put(dir.path(), rel, data)
    }
    fn zipped(dir: &TempDir, rel: &str, rows: &[(&str, &str)]) -> Value {
        input(&put_zip(dir.path(), rel, rows))
    }
    fn input(path: &Path) -> Value {
        dict! {"path" => path.to_str().unwrap(), "sha256" => sha256_file(path).unwrap().to_uppercase()}
    }
    /// Each row as `name path`, after checking the file it names.
    fn named(out: &TempDir, rows: &[Value]) -> Vec<String> {
        let name = |row: &Value| {
            let path = row["path"].text();
            let sha = sha256_file(&out.path().join(path)).unwrap();
            assert_eq!(row["sha256"].text(), sha, "{path}");
            format!("{} {path}", row["name"])
        };
        rows.iter().map(name).collect()
    }
    fn why<T>(result: Outcome<T>) -> String {
        result.err().unwrap().to_string()
    }

    const INF: &str = "[Scheme.Reg]\r\nHKCU,\"Control Panel\\Cursors\\Schemes\",\"%SCHEME_NAME%\",,\"%10%\\%CUR_DIR%\\%a%,%10%\\%CUR_DIR%\\%b%\"\r\n; note\r\n[Wreg]\r\nHKCU,\"Control Panel\\Cursors\",,0x00020000,\"%SCHEME_NAME%\"\r\nHKCU,\"Control Panel\\Cursors\",Arrow,0x00020000,\"%10%\\%CUR_DIR%\\%A%\"\r\nHKLM,\"Control Panel\\Cursors\",Help,0,\"x\"\r\n[Strings]\r\nCUR_DIR = \"Cursors\\MiOS\"\r\nSCHEME_NAME = \"MiOS Dark\"\r\na = \"arrow.cur\"\r\nbad = none\r\n";

    #[test]
    fn a_cursor_inf_reads_as_in_python() {
        let want = CursorInf {
            scheme_name: "MiOS Dark".into(),
            cur_dir: r"Cursors\MiOS".into(),
            roles: [("arrow".into(), "arrow.cur".into())].into(),
            order: vec!["arrow.cur".into(), "%b%".into()],
        };
        assert_eq!(parse_cursor_inf(INF).unwrap(), want);
    }

    #[test]
    fn a_cursor_build_that_disagrees_with_the_spec_is_refused() {
        let (dir, out) = (tempdir().unwrap(), tempdir().unwrap());
        let archive = zipped(&dir, "c.zip", &[("v/install.inf", INF)]);
        let inputs = dict! {"identity" => dict! {"cursor_archive" => archive}};
        let cursor = dict! {
            "variant_dir" => "v", "scheme_name" => "MiOS Light", "install_dir" => r"Cursors\MiOS",
            "scheme_files" => vec!["arrow.cur"], "roles" => dict! {"ARROW" => "arrow.cur"},
        };
        let doc = dict! {"identity" => dict! {"cursor" => cursor, "font" => Value::dict()}};
        assert_eq!(
            why(stage_identity(&doc, &inputs, out.path(), dir.path())),
            "cursor archive install.inf disagrees with [theme.cursor_windows]: SCHEME_NAME 'MiOS Dark'; the scheme file order"
        );
        assert!(fs::read_dir(out.path()).unwrap().next().is_none());
    }

    #[test]
    fn components_and_extras_are_staged_and_checked() {
        let (dir, out) = (tempdir().unwrap(), tempdir().unwrap());
        let root = dir.path();
        for rel in [
            "win/Set-Page.ps1",
            "win/gpu.ps1",
            "win/MiosServiceTool.exe",
            "page.html",
            PROVISION_SCRIPT,
        ] {
            save(&dir, rel, rel);
        }
        let exe = save(&dir, "native/svc.exe", "svc");
        let manifest = dict! {"artifacts" => vec![dict! {"name" => "SVC.exe", "sha256" => sha256_file(&exe).unwrap()}]};
        save(&dir, "native/manifest.json", json_file(&manifest));
        save(&dir, "fod/Ssh~31BF3856AD364E35~amd64~~.cab", "cab");
        save(&dir, "fod/meta.cab", "meta");
        for rel in ["a/x.inf", "a-b/x.inf", "a/c/x.inf", "top.inf"] {
            save(&dir, &format!("drv/{rel}"), rel);
        }
        let doc = Value::parse_json(
            r#"{"spec": {
              "source": {"arch": "amd64"},
              "components": {"dest_dir": "C:\\MiOS", "ship": [
                {"name": "worker", "kind": "native", "source": "build.native.windows:svc"},
                {"name": "MiosServiceTool", "kind": "binary", "source": "win/MiosServiceTool.exe"},
                {"name": "page", "kind": "script", "source": "win/Set-Page.ps1"}]},
              "drivers": {"gpu_step": "win/gpu.ps1"},
              "gpu": {"script_path": "C:\\MiOS\\gpu.ps1", "task_name": "MiOS\\Gpu"},
              "features": {"capabilities_add": ["Open.Ssh"], "capability_fod": {"Open.Ssh": {"package": "Ssh"}}, "fod_metadata": "meta.cab"},
              "wallpaper": {"setup_component": "page"},
              "services": {"own": {"host": "self"}, "h": {"host": "MiosServiceTool", "component": "worker", "host_name": "Host", "args": "-x"}}},
             "resolved": {"wallpaper.html_ref": "/page.html", "wallpaper.target_ref": "C:/W/page.html"},
             "ssh": {"port": 22, "windows": {"b": 1}, "authorized_keys": ["k1", "k2"], "settings_path": "C:\\S\\ssh.json", "authorized_keys_path": "C:\\S\\keys"}}"#,
        )
        .unwrap();
        let x = &doc["spec"];
        let native = root.join("native");
        let rows = stage_components(x, out.path(), root, &native).unwrap();
        assert_eq!(
            named(&out, &rows),
            [
                "worker MiOS/worker.exe",
                "MiosServiceTool MiOS/MiosServiceTool.exe",
                "page MiOS/Set-Page.ps1",
                "mios-gpu-driver MiOS/gpu.ps1",
                "MiOS-Xbox.Provision MiOS/windows/MiOS-Xbox.Provision.ps1",
            ]
        );
        assert_eq!(rows[3]["task"].text(), r"MiOS\Gpu");
        let dirs = |fod: &str| {
            dict! {"fod_dir" => root.join(fod).to_str().unwrap(), "drivers_dir" => root.join("drv").to_str().unwrap()}
        };
        let rows = stage_extras(&doc, &dirs("fod"), out.path(), root).unwrap();
        assert_eq!(
            named(&out, &rows),
            [
                "ssh-settings S/ssh.json",
                "ssh-authorized-keys S/keys",
                "fod:Ssh~31bf3856ad364e35~amd64~~.cab MiOS/fod/Ssh~31BF3856AD364E35~amd64~~.cab",
                "fod:meta.cab MiOS/fod/meta.cab",
                "driver:top.inf MiOS/drivers/top.inf",
                "driver:a/x.inf MiOS/drivers/a/x.inf",
                "driver:a-b/x.inf MiOS/drivers/a-b/x.inf",
                "driver:a/c/x.inf MiOS/drivers/a/c/x.inf",
                "wallpaper-page W/page.html",
                "service-host:h MiOS/Host.exe",
                "service-host-cfg:h MiOS/Host.cfg",
            ]
        );
        let read = |rel: &str| fs::read_to_string(out.path().join(rel)).unwrap();
        assert_eq!(read("MiOS/Host.cfg"), "C:\\MiOS\\worker.exe\r\n-x\r\n");
        assert_eq!(
            read("S/ssh.json"),
            "{\n  \"port\": 22,\n  \"windows\": {\n    \"b\": 1\n  }\n}\n"
        );

        assert_eq!(
            why(stage_extras(&doc, &dirs("gone"), out.path(), root)),
            "build input fod_dir: the capability FOD set is not fetched/verified (inputs.json)"
        );
        let undriven = dict! {"fod_dir" => root.join("fod").to_str().unwrap()};
        assert_eq!(
            why(stage_extras(&doc, &undriven, out.path(), root)),
            "build input drivers_dir: the verified virtio driver tree is not staged (inputs.json)"
        );
        fs::write(&exe, "swapped").unwrap();
        assert!(why(stage_components(x, out.path(), root, &native))
            .ends_with("svc.exe does not match the native build manifest"));
    }

    #[test]
    fn a_tool_archive_loses_its_one_top_folder_and_no_member_leaves_it() {
        let (dir, out) = (tempdir().unwrap(), tempdir().unwrap());
        let doc = Value::parse_json(
            r#"{"shell": {"files": [], "tools": {"oh_my_posh": {"path": "T/omp.exe"}, "fastfetch": {"dest_dir": "T/ff", "path": "T/ff/ff.exe"}}}}"#,
        )
        .unwrap();
        let prompt = input(&save(&dir, "omp", "omp"));
        let stage = |fetch: Value| {
            let inputs =
                dict! {"shell" => dict! {"oh_my_posh" => prompt.clone(), "fastfetch" => fetch}};
            stage_shell(&doc, &inputs, out.path(), dir.path())
        };
        let rows = stage(zipped(&dir, "a", &[("v1/ff.exe", "x"), ("v1/p/1", "y")])).unwrap();
        assert_eq!(
            named(&out, &rows),
            [
                "shell:oh_my_posh T/omp.exe",
                "shell:fastfetch/ff.exe T/ff/ff.exe",
                "shell:fastfetch/p/1 T/ff/p/1"
            ]
        );
        assert_eq!(
            why(stage(zipped(
                &dir,
                "b",
                &[("v1/ff.exe", "x"), ("w/q", "y")]
            ))),
            "build input shell.fastfetch: the archive has no ff.exe"
        );
        assert_eq!(
            why(stage(zipped(
                &dir,
                "c",
                &[("ff.exe", "x"), ("p/../../q", "y")]
            ))),
            "build input shell.fastfetch: unsafe archive member 'p/../../q'"
        );
        for name in ["../ff.exe", "C:/ff.exe"] {
            let unsafe_name = why(stage(zipped(&dir, "d", &[(name, "x")])));
            assert!(unsafe_name.ends_with(&format!("unsafe archive member '{name}'")));
        }
        assert_eq!(
            why(stage(Value::Null)),
            "build input shell.fastfetch: not fetched/verified (inputs.json)"
        );
        // A link, in an archive that claims to come from DOS.
        let path = dir.path().join("a");
        let mut data = fs::read(&path).unwrap();
        let entry = data.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        data[entry + 5] = 0;
        data[entry + 40..entry + 42].copy_from_slice(&0o120777u16.to_le_bytes());
        fs::write(&path, data).unwrap();
        assert_eq!(
            why(stage(input(&path))),
            "build input shell.fastfetch: unsafe archive member 'v1/ff.exe'"
        );
        let mut stale = input(&path);
        stale.as_dict_mut().unwrap().insert("sha256", "00");
        assert!(why(stage(stale)).ends_with("(changed since the fetch)"));
    }

    #[test]
    fn identity_files_are_checked_against_the_spec() {
        const MARK: &str = "usr/share/mios/portal/icon-512.png";
        let (dir, out) = (tempdir().unwrap(), tempdir().unwrap());
        let mark = fs::read(repo().join(MARK)).unwrap();
        save(&dir, MARK, &mark);
        let cursor = zipped(
            &dir,
            "c.zip",
            &[
                ("v/install.inf", &INF.replace("%b%", "%A%")),
                ("v/arrow.cur", "arrow"),
            ],
        );
        let inputs = dict! {"identity" => dict! {"cursor_archive" => cursor}};
        let font = zipped(&dir, "font.zip", &[("m/f.otf", "font")]);
        let ground = solid_bmp([1, 2, 3], 4);
        let logo = oem_logo_bmp(&mark, 8, [1, 2, 3]).unwrap();
        let doc = dict! {"identity" => dict! {
            "cursor" => dict! {
                "variant_dir" => "v", "scheme_name" => "MiOS Dark", "install_dir" => r"Cursors\MiOS",
                "scheme_files" => vec!["arrow.cur", "arrow.cur"], "roles" => dict! {"ARROW" => "arrow.cur"},
                "dest_dir" => "W/C",
            },
            "font" => dict! {
                "archive" => "font.zip", "archive_sha256" => &font["sha256"], "dest_dir" => "W/F",
                "files" => vec![dict! {"file" => "f.otf", "member" => "m/f.otf", "sha256" => sha256_bytes(b"font")}],
            },
            "theme" => dict! {"background" => dict! {
                "path" => "W/bg.bmp", "sha256" => sha256_bytes(&ground), "color" => "#010203", "px" => 4,
            }},
            "oem_logo" => dict! {
                "path" => "W/logo.bmp", "sha256" => sha256_bytes(&logo), "source" => MARK,
                "source_sha256" => sha256_bytes(&mark).to_uppercase(), "background" => "#010203", "px" => 8,
            },
        }};
        let stage = |doc: &Value| stage_identity(doc, &inputs, out.path(), dir.path());
        assert_eq!(
            named(&out, &stage(&doc).unwrap()),
            [
                "cursor:arrow.cur W/C/arrow.cur",
                "cursor:arrow.cur W/C/arrow.cur",
                "font:f.otf W/F/f.otf",
                "theme:background W/bg.bmp",
                "oem:logo W/logo.bmp"
            ]
        );
        for (path, bad, want) in [
            ("font.archive_sha256", "0", "font.zip is absent or changed since the spec was rendered"),
            ("font.files.0.sha256", "0", "font f.otf: sha256 differs from the rendered spec"),
            ("theme.background.color", "#000001", "theme background: the rendered image differs from the spec's sha256"),
            ("theme", "", "xbox-spec.json has no identity.theme.background (render it with render_spec.py)"),
            ("oem_logo", "", "xbox-spec.json has no identity.oem_logo (render it with render_spec.py)"),
            ("oem_logo.background", "#000001", "OEM logo: the rendered image differs from the spec's sha256"),
            ("oem_logo.source", "gone.png", "gone.png is absent or changed since the spec was rendered"),
            ("font.archive", "gone.zip", "gone.zip is absent or changed since the spec was rendered"),
            ("theme.background.sha256", "0", "theme background: the rendered image differs from the spec's sha256"),
            ("oem_logo.source_sha256", "0", "usr/share/mios/portal/icon-512.png is absent or changed since the spec was rendered"),
            ("oem_logo.sha256", "0", "OEM logo: the rendered image differs from the spec's sha256"),
            ("cursor.dest_dir", "..", "cursor:arrow.cur destination: path contains traversal, a drive/stream, or an empty component"),
        ] {
            let mut doc = doc.clone();
            *at_mut(&mut doc, &format!("identity.{path}")) = bad.into();
            assert_eq!(why(stage(&doc)), want);
        }
        let mut stale = inputs.clone();
        *at_mut(&mut stale, "identity.cursor_archive.sha256") = "0".into();
        assert!(why(stage_identity(&doc, &stale, out.path(), dir.path()))
            .starts_with("cursor archive sha256 differs"));
    }

    #[test]
    fn a_shell_file_has_the_sha256_of_the_spec() {
        let (dir, out) = (tempdir().unwrap(), tempdir().unwrap());
        let file = dict! {"name" => "f", "text" => "x", "encoding" => "utf-8", "path" => "f", "sha256" => "0"};
        let doc = dict! {"shell" => dict! {"tools" => Value::dict(), "files" => vec![file]}};
        assert_eq!(
            why(stage_shell(&doc, &Value::Null, out.path(), dir.path())),
            "shell file f: bytes differ from the rendered spec's sha256"
        );
        assert!(!out.path().join("f").exists());
    }

    #[test]
    fn a_payload_needs_the_full_spec_and_an_empty_directory() {
        let dir = tempdir().unwrap();
        let mut doc = dict! {"schema" => 1, "spec" => Value::dict(), "users" => Value::dict()};
        let render = |doc: &Value| {
            why(render_payload(
                doc,
                &Value::Null,
                dir.path(),
                dir.path(),
                None,
            ))
        };
        assert_eq!(
            render(&doc),
            "windows.xbox.build.native_dir: missing in xbox-spec.json"
        );
        save(&dir, "old", "");
        assert!(
            render(&doc).ends_with("is not empty (a payload is rendered into a fresh directory)")
        );
        doc.as_dict_mut().unwrap().insert("projection", "guest");
        assert!(render(&doc).starts_with("a guest projection carries no credentials"));
    }

    #[test]
    fn the_command_line_is_checked() {
        let args = |line: &str| line.split(' ').map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(
            parse(&args("--spec=a --inputs b --out c --root r")).unwrap(),
            [Some("a"), Some("b"), Some("c"), Some("r"), None]
        );
        assert_eq!(
            parse(&args("--spec 3")).unwrap_err(),
            "the following arguments are required: --inputs, --out"
        );
        assert_eq!(
            parse(&args("--zap --spec - --inputs b --out c d")).unwrap_err(),
            "unrecognized arguments: --zap d"
        );
        assert_eq!(
            parse(&args("--spec --out")).unwrap_err(),
            "argument --spec: expected one argument"
        );
    }

    #[test]
    fn the_live_payload_holds_what_setup_reads() {
        let (merged, doc) = live();
        let case = Case::live_payload();
        let x = &doc["spec"];
        let dest = win_rel(x["components"]["dest_dir"].text());
        let read = |rel: &str| fs::read_to_string(case.good.join(rel)).unwrap();
        let json = |rel: &str| Value::parse_json(&read(rel)).unwrap();

        // The zone Setup applies is the one the image build bakes; it reads it from the guest spec.
        let zone = doc["region"]["timezone"].text();
        let answer = read("autounattend.xml");
        assert!(!answer.contains("FirstLogonCommands"));
        assert!(answer.contains("<PreventDeviceEncryption>true</PreventDeviceEncryption>"));
        let zones: Vec<_> = answer.split("<TimeZone>").skip(1).collect();
        assert!(zones.len() == 1 && zones[0].starts_with(&format!("{zone}</TimeZone>")));
        let guest = json(&format!("{STATE_DIR}/xbox-spec.json"));
        assert_eq!(guest["region"]["timezone"].text(), zone);

        let scripts = fs::read_dir(case.good.join("Windows/Setup/Scripts")).unwrap();
        let mut scripts: Vec<_> = scripts.map(|e| e.unwrap().file_name()).collect();
        scripts.sort();
        assert_eq!(scripts, ["SetupComplete.cmd", SETUP_SCRIPT]);
        let hook = read("Windows/Setup/Scripts/SetupComplete.cmd");
        assert!(hook.contains(SETUP_SCRIPT) && hook.contains("> COM1 2>nul"));

        let ssh = |key: &str| win_rel(doc["ssh"][key].text());
        let settings =
            dict! {"port" => &merged["ports"]["ssh"], "windows" => &merged["ssh"]["windows"]};
        assert_eq!(json(&ssh("settings_path")), settings);
        let key = &merged["auth"]["existing_ssh_key"];
        assert_eq!(read(&ssh("authorized_keys_path")), format!("{key}\n"));

        // The relay is run per request: shipped, but no task.
        let ship = x["components"]["ship"].rows().iter();
        let relay = ship
            .clone()
            .find(|c| c["name"].text() == "mios-agent-relay");
        assert_eq!(relay.unwrap()["invocation"].text(), "per-request");
        assert!(x["tasks"].get("MiOS-AgentRelay").is_none());

        let virtio = &x["drivers"]["virtio_win"];
        let mut files = vec![
            "mios-agent-relay.exe".to_owned(),
            "fod/OpenSSH-Server-Package~31bf3856ad364e35~amd64~~.cab".into(),
            format!("fod/{}", x["features"]["fod_metadata"]),
            "installers/virtio-win-gt-x64.msi".into(),
            "installers/spice-vdagent-x64.msi".into(),
        ];
        files.extend(virtio["inf"].rows().iter().map(|inf| {
            let (os, arch) = (&virtio["os_dir"], &virtio["arch"]);
            format!("drivers/{inf}/{os}/{arch}/{inf}.inf")
        }));
        let summary = json(&format!("{STATE_DIR}/payload.json"));
        let rows = summary["components"].rows().iter();
        let rows = rows.chain(
            summary["installers"]
                .as_dict()
                .unwrap()
                .items()
                .map(|row| &row.1),
        );
        let staged: Vec<_> = rows.map(|row| row["path"].text()).collect();
        for file in files {
            let path = format!("{dest}/{file}");
            assert!(staged.contains(&&*path), "{path} is not in the summary");
            assert!(case.good.join(&path).is_file(), "{path}");
        }

        let bytes = |path: PathBuf| fs::read(path).unwrap();
        let shipped = |name: &str| bytes(case.good.join(&dest).join(name));
        assert_eq!(shipped("MiOS-Daemon.exe"), shipped("MiosServiceTool.exe"));
        let config = read(&format!("{dest}/MiOS-Daemon.cfg"));
        let wanted = format!("{}\\miosd.exe\r\ndaemon ", x["components"]["dest_dir"]);
        assert!(config.starts_with(&wanted), "{config}");
        assert_eq!(
            bytes(case.good.join("Windows/Web/MiOS/living-wallpaper.html")),
            bytes(repo().join("usr/share/mios/branding/living-wallpaper.html"))
        );
    }

    #[test]
    fn a_cursor_archive_must_be_the_one_the_spec_describes() {
        let case = Case::live_payload();
        let archive = &case.inputs["identity"]["cursor_archive"];
        let cursor = &case.doc["identity"]["cursor"];
        let edited = |key: &str, value: Value| {
            let mut doc = case.doc.clone();
            set(&mut doc, &format!("identity.cursor.{key}"), value);
            cursor_inputs(&case.scratch(), &doc)["cursor_archive"].clone()
        };
        let without = |file: &str| {
            let mut zip = open_zip(Path::new(archive["path"].text())).unwrap();
            let names: Vec<_> = zip.file_names().map(str::to_owned).collect();
            let kept = names.into_iter().filter(|name| !name.ends_with(file));
            let rows = kept.map(|name| {
                let data = member(&mut zip, &name).unwrap().unwrap();
                (name, data)
            });
            let path = put_zip(&case.scratch(), "c.zip", &rows.collect::<Vec<_>>());
            let mut row = archive.clone();
            set(&mut row, "sha256", sha256_file(&path).unwrap());
            set(&mut row, "path", path.to_str().unwrap());
            row
        };
        let with = |key: &str, value: &str| {
            let mut row = archive.clone();
            set(&mut row, key, value);
            row
        };
        let files = cursor["scheme_files"].rows();
        let turned: Vec<_> = files.iter().rev().cloned().collect();
        let mut roles = cursor["roles"].clone();
        let swap: Vec<_> = roles.as_dict().unwrap().items().cloned().collect();
        let other = swap.iter().find(|role| role.1 != swap[0].1).unwrap();
        set(&mut roles, &swap[0].0, &other.1);
        set(&mut roles, &other.0, &swap[0].1);
        for (archive, want) in [
            (Value::Null, "not fetched"),
            (
                with("sha256", ""),
                "sha256 differs from the one fetch.py recorded",
            ),
            (
                with("asset", "Other-Windows.zip"),
                "'Other-Windows.zip' is not the spec's",
            ),
            (
                edited("scheme_name", "X".into()),
                "[theme.cursor_windows]: SCHEME_NAME 'X'",
            ),
            (
                edited("install_dir", r"Cursors\X".into()),
                r"CUR_DIR 'Cursors\\X'",
            ),
            (
                edited("scheme_files", turned.into()),
                ": the scheme file order",
            ),
            (edited("roles", roles), ": the role map"),
            (without(files.last().unwrap().text()), "is missing from"),
            (without("install.inf"), "install.inf"),
        ] {
            let inputs = dict! {"identity" => dict! {"cursor_archive" => archive}};
            let error = why(stage_identity(
                &case.doc,
                &inputs,
                &case.scratch(),
                &case.root,
            ));
            assert!(error.contains(want), "{want}: {error}");
        }
    }

    #[test]
    fn a_staged_file_never_leaves_the_payload_or_the_tree() {
        let case = Case::live_payload();
        let dir = case.scratch();
        let font = &case.doc["identity"]["font"];
        let archive = font["archive"].text();
        let victims = [
            put(
                &dir,
                &format!("outside/{}", font["files"].rows()[0]["file"]),
                "kept",
            ),
            put(&dir, "outside.json", "kept"),
        ];
        let linked = dir.join("nested/linked");
        fs::create_dir_all(linked.join("Windows")).unwrap();
        fs::create_dir(dir.join("nested/tree")).unwrap();
        let link = dir.join("nested/tree").join(archive);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        for (from, to) in [
            (vendored_member(&case.root, archive).unwrap(), link),
            (dir.join("outside"), linked.join("Windows/Fonts")),
            (dir.join("outside"), linked.join("tool-link")),
        ] {
            std::os::unix::fs::symlink(from, to).unwrap();
        }
        let mut stolen = case.doc["shell"]["files"].clone();
        let index = stolen
            .rows()
            .iter()
            .position(|f| f["name"].text() == "omp_config");
        let index = index.unwrap().to_string();
        set(at_mut(&mut stolen, &index), "source", "../../outside.json");
        set(at_mut(&mut stolen, &index), "sha256", sha256_bytes(b"kept"));
        for (part, path, value, out, tree, want) in [
            (
                "identity",
                "font.dest_dir",
                "../../outside".into(),
                "out",
                "",
                "path contains traversal",
            ),
            (
                "identity",
                "font.dest_dir",
                "Windows/Fonts".into(),
                "linked",
                "",
                "path resolves outside",
            ),
            (
                "identity",
                "font.archive",
                archive.into(),
                "out",
                "tree",
                "path resolves outside",
            ),
            (
                "shell",
                "files.0.path",
                "../../outside.json".into(),
                "out",
                "",
                "path contains traversal",
            ),
            (
                "shell",
                "files",
                stolen,
                "out",
                "tree",
                "shell file omp_config: ",
            ),
            (
                "shell",
                "tools.oh_my_posh.path",
                "tool-link/omp.exe".into(),
                "linked",
                "",
                "path resolves outside",
            ),
        ] {
            let mut doc = case.doc.clone();
            *at_mut(&mut doc, &format!("{part}.{path}")) = value;
            let root = match tree {
                "" => case.root.clone(),
                tree => dir.join("nested").join(tree),
            };
            let stage = if part == "shell" {
                stage_shell
            } else {
                stage_identity
            };
            let error = why(stage(
                &doc,
                &case.inputs,
                &dir.join("nested").join(out),
                &root,
            ));
            assert!(error.contains(want), "{path}: {error}");
        }
        for victim in &victims {
            assert_eq!(fs::read(victim).unwrap(), b"kept");
        }
        assert_eq!(fs::read_dir(dir.join("outside")).unwrap().count(), 1);
    }

    #[test]
    fn the_shipped_payload_holds_and_records_every_file() {
        let case = Case::live_payload();
        let (idn, shell) = (&case.doc["identity"], &case.doc["shell"]);
        let text = |rel: &str| read_utf(&case.good.join(rel));
        let record = Value::parse_json(&text("ProgramData/MiOS/payload.json")).unwrap();
        let names = |rows: &Value, key: &str, prefix: &str| -> Vec<String> {
            let name = |row: &Value| match key {
                "" => format!("{prefix}{row}"),
                key => format!("{prefix}{}", row[key]),
            };
            rows.rows().iter().map(name).collect()
        };
        let mut identity = names(&idn["cursor"]["scheme_files"], "", "cursor:");
        identity.extend(names(&idn["font"]["files"], "file", "font:"));
        identity.extend(["theme:background".into(), "oem:logo".into()]);
        let mut programs = names(&shell["files"], "name", "shell:");
        let info = [
            "oh_my_posh",
            "fastfetch/fastfetch.exe",
            "fastfetch/presets/examples/1.jsonc",
        ];
        programs.extend(info.map(|name| format!("shell:{name}")));
        for (part, want) in [("identity", identity), ("shell", programs)] {
            let rows = record[part].rows();
            assert_eq!(names(&record[part], "name", ""), want);
            for row in rows {
                let sha = sha256_file(&case.good.join(row["path"].text())).unwrap();
                assert_eq!(row["sha256"].text(), sha, "{}", row["name"]);
            }
        }
        for tool in ["oh_my_posh", "fastfetch"] {
            let path = &shell["tools"][tool]["path"];
            assert!(record["shell"]
                .rows()
                .iter()
                .any(|row| row["path"] == *path));
        }
        let archive = &case.inputs["identity"]["cursor_archive"];
        let cursor = record["sources"]["cursor"].as_dict().unwrap();
        let keys = [
            "asset",
            "version",
            "tag",
            "url",
            "sha256",
            "integrity",
            "anchor",
        ];
        assert_eq!(cursor.len(), keys.len());
        for key in keys {
            assert!(
                archive[key].truthy() && cursor.get(key) == Some(&archive[key]),
                "{key}"
            );
        }

        let registry = text("ProgramData/MiOS/xbox-registry.reg");
        let logo = idn["oem_logo"]["live"].text().replace('\\', r"\\");
        let mut lines = vec![
            format!("@=\"{}\"", idn["cursor"]["scheme_name"]),
            format!("\"Logo\"=\"{logo}\""),
        ];
        let fonts = idn["font"]["files"].rows().iter();
        lines.extend(
            fonts.map(|font| format!("\"{}\"=\"{}\"", font["registry_name"], font["file"])),
        );
        for want in lines {
            assert!(registry.lines().any(|line| line == want), "{want}");
        }
        assert!(!registry.contains("\"\"="));

        let answer = text("autounattend.xml");
        let answer: String = answer.lines().map(str::trim).collect();
        let theme = &idn["theme"];
        // The schema fixes this order.
        let want = format!(
            "<Themes><DesktopBackground>{}</DesktopBackground><ThemeName>{}</ThemeName>\
             <UWPAppsUseLightTheme>{}</UWPAppsUseLightTheme><WindowColor>{}</WindowColor></Themes>",
            theme["background"]["unattend"],
            theme["name"],
            theme["uwp_apps_use_light_theme"].truthy(),
            theme["window_color"]
        );
        let pass = answer
            .split("<settings pass=\"oobeSystem\"")
            .nth(1)
            .unwrap();
        assert!(pass.contains(&want), "{pass}");
        assert_eq!(answer.matches("<Themes>").count(), 1);
    }

    #[test]
    fn the_portal_and_its_home_are_staged_from_an_unchanged_pack() {
        let (dir, out) = (tempdir().unwrap(), tempdir().unwrap());
        let (_, doc) = live();
        let pack = testing::portal_pack(dir.path());
        let stage = |pack: &Path| {
            let inputs = dict! {"portal_pack_dir" => pack.to_str().unwrap()};
            stage_portal_home(&doc, &inputs, out.path(), &repo())
        };
        assert_eq!(
            named(&out, &stage(&pack).unwrap()),
            [
                "portal:browser/application.ini Program Files/MiOS/Portal/browser/application.ini",
                "portal:browser/chrome/icons/default/main-window.ico Program Files/MiOS/Portal/browser/chrome/icons/default/main-window.ico",
                "portal:firefox.exe Program Files/MiOS/Portal/firefox.exe",
                "portal-home:register Program Files/MiOS/windows/Register-MiOSPortalHome.ps1",
                "portal-home:launcher Program Files/MiOS/PortalHome/mios-portal-home.cs",
                "portal-home:config ProgramData/MiOS/portal-home.json",
            ]
        );
        let config = fs::read_to_string(out.path().join("ProgramData/MiOS/portal-home.json"));
        let config = Value::parse_json(&config.unwrap()).unwrap();
        assert_eq!(config["aumid"], doc["portal_home"]["aumid"]);
        assert_eq!(config["language"], doc["region"]["ui_language"]);
        let refused = why(stage(&dir.path().join("absent")));
        let named = refused.contains("portal_home.pack_dir");
        assert!(
            named && refused.contains("mios-portal-winpack build"),
            "{refused}"
        );
        put(&pack, "app/firefox.exe", "tampered");
        assert!(why(stage(&pack)).contains("firefox.exe differs"));
    }

    #[test]
    fn the_live_payload_carries_the_settings_and_one_credential_file() {
        let case = Case::live_payload();
        let (doc, users) = (&case.doc, &case.doc["users"]);
        let scripts = case.good.join("Windows/Setup/Scripts");
        let read = |path: &Path| fs::read_to_string(path).unwrap();

        let answer = case.good.join("autounattend.xml");
        assert_eq!(
            fs::metadata(&answer).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let answer = xml::parse(&fs::read(&answer).unwrap()).unwrap();
        let ns = |path: &str| {
            let tags = path.split('/');
            let tags = tags.map(|tag| format!("{{urn:schemas-microsoft-com:unattend}}{tag}"));
            tags.collect::<Vec<_>>().join("/")
        };
        let found = |path: &str| answer.findtext(&format!(".//{}", ns(path))).unwrap();
        let home = doc["spec"]["xbox"]["start_on_startup"].truthy().to_string();
        for (path, want) in [
            ("AutoLogon/Username", users["desktop"]["name"].text()),
            ("AutoLogon/LogonCount", "9999999"),
            (
                "AutoLogon/Password/Value",
                users["desktop"]["password"].text(),
            ),
            (
                "AdministratorPassword/Value",
                users["builtin_administrator"]["password"].text(),
            ),
            ("ComputerName", users["computer_name"].text()),
            ("TimeZone", doc["region"]["timezone"].text()),
            ("StartupToGamingHome", &home),
        ] {
            assert_eq!(found(path), want, "{path}");
        }
        for (role, group) in [
            ("desktop", users["desktop"]["groups"].rows()[0].text()),
            ("admin", "Administrators"),
        ] {
            let name = users[role]["name"].text();
            let tag = ns("LocalAccount");
            let account = answer.iter_tag(&tag).find_map(|account| {
                let named = account.findtext(&ns("Name")) == Some(name);
                named.then(|| account.findtext(&ns("Group")).unwrap())
            });
            assert_eq!(account, Some(group), "{role}");
        }

        let mut files = vec![case.good.clone()];
        while let Some(path) = files.pop() {
            if path.is_dir() {
                files.extend(fs::read_dir(path).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            if path.ends_with("autounattend.xml") {
                continue;
            }
            let data = fs::read(&path).unwrap();
            for role in ["desktop", "builtin_administrator"] {
                let secret = users[role]["password"].text();
                let wide: Vec<u8> = secret.encode_utf16().flat_map(u16::to_le_bytes).collect();
                for secret in [secret.as_bytes(), &wide] {
                    let holds = data.windows(secret.len()).any(|part| part == secret);
                    assert!(!holds, "{} holds a credential", path.display());
                }
            }
        }

        let units = fs::read(case.good.join("ProgramData/MiOS/xbox-registry.reg")).unwrap();
        let units = units.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
        let registry = String::from_utf16(&units.collect::<Vec<_>>()).unwrap();
        assert!(registry.starts_with("\u{feff}Windows Registry Editor Version 5.00"));
        for want in [
            "\"TaskbarAl\"=dword:00000001",
            "\"SearchboxTaskbarMode\"=dword:00000000",
            r"[HKEY_LOCAL_MACHINE\MiOS_DEFU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced]",
        ] {
            assert!(registry.contains(want), "{want}");
        }
        assert!(!registry.contains("\"TaskbarAl\"=dword:00000000"));

        let setup = read(&scripts.join(SETUP_SCRIPT));
        let complete = read(&scripts.join("SetupComplete.cmd"));
        assert!(complete.contains(SETUP_SCRIPT));
        for want in [
            "virtio-win-gt-x64.msi",
            "spice-vdagent-x64.msi",
            "Invoke-MiOSMsi",
            "qemu-ga-x86_64.msi",
            "winfsp-9.9.99999.msi",
            "VirtioFsSvc",
            "MicrosoftEdgeWebView2RuntimeInstallerX64.exe",
            "mios-looking-glass-idd.ps1",
            "mios-gpu-driver.ps1",
            "-Register",
            "Enable-PSRemoting",
            "MiOS-WinRM-HTTP",
            "-RemoteAddress 'LocalSubnet'",
            "Assert-MiOSSigned",
            "Assert-MiOSSha256",
            "S-1-5-32-555",
            "Add-WindowsCapability",
            // What the first sign-in once did is SYSTEM's work.
            "Disable-LocalUser",
            "AutoLogonCount",
            "MiOS-StoreHydrate",
            "MiOS-Verify",
            // Each guest tool runs behind its device gate; the display driver is the one Looking Glass server.
            "\nInvoke-MiOSGuestStep 'looking_glass_idd' 'ivshmem' {",
            "\nInvoke-MiOSGuestStep 'qemu_ga' 'virtio_serial' {",
        ] {
            assert!(setup.contains(want), "{want}");
        }
        for never in [
            "AllowUnencrypted -Value $true",
            "looking-glass-host-setup.exe",
            "virtio-win-guest-tools.exe",
        ] {
            assert!(!setup.contains(never), "{never}");
        }
        let password = Regex::new(r"(?i)-Password\s").unwrap();
        for text in [&setup, &complete] {
            assert!(!text.contains("TaskbarAl") && !password.is_match(text));
        }

        let summary = read(&case.good.join("ProgramData/MiOS/payload.json"));
        let summary = Value::parse_json(&summary).unwrap();
        let staged = summary["components"].rows();
        let find = |name: &str| staged.iter().find(|row| row["name"].text() == name);
        for shipped in doc["spec"]["components"]["ship"].rows() {
            assert!(find(shipped["name"].text()).is_some(), "{}", shipped.repr());
        }
        let gpu = &find("mios-gpu-driver").unwrap()["task"];
        assert_eq!(gpu, &doc["spec"]["gpu"]["task_name"]);
    }
}
