// AI-hint: Downloads and verifies every input the Xbox build resolved, renders the update converter's settings, and records the verified files in inputs.json for the answer file and the worker.
// AI-related: usr/libexec/mios/win/xbox/fetch.py, tools/native/mios-install/src/xbox/fetch_parts.rs, tools/native/mios-install/src/xbox/manifest.rs, tools/native/mios-install/src/xbox/build.rs
use super::{
    base::{sha256_file, write_atomic},
    fetch_parts::{
        artifact, at, fetch_uup, fetch_virtio, live_answer, live_url, matches_row, refuse,
        safe_name, setting, size_of, url_name, verify, Download, Downloader, FetchError, Result,
    },
    manifest::verify_tree,
    resolve::{Curl, Http, SHELL_TOOLS},
    value::{repr, Dict, Value},
};
use crate::dict;
use mios_runtime::support;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, DirBuilder, File},
    io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

pub const TOOLS: &[mios_runtime::Tool] = &[("fetch.py", main)];

const INPUTS_SCHEMA: &str = "mios-xbox-inputs/1";

/// A value the manifest or the rendered spec must have.
fn need<'a>(doc: &'a Value, dotted: &str) -> Result<&'a Value> {
    doc.at(dotted)
        .ok_or_else(|| FetchError(format!("the manifest or spec has no {dotted}")))
}

fn sha256(path: &Path) -> Result<String> {
    sha256_file(path).map_err(at(path))
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(at(path)(e)),
        _ => Ok(()),
    }
}

/// The live files of the resolved update, every edition and language.
fn live_files(art: &Value, spec: &Value, dl: &dyn Download, http: &dyn Http) -> Result<Value> {
    let query = format!("id={}", art["uuid"]);
    Ok(live_answer(spec, &query, dl.tries(), http)?["files"].clone())
}

/// Downloads one file of the resolved update to `path` and verifies it.
fn fetch_listed(
    manifest: &Value,
    live: &Value,
    row: &Value,
    label: &str,
    path: &Path,
    dl: &dyn Download,
) -> Result<()> {
    let name = row["name"].text();
    let label = format!("{label} {name}");
    let url = live_url(&live[name], row, &label)?;
    let Some(size) = size_of(row) else {
        return refuse(format!("[windows_uup] {label}: no resolved size"));
    };
    dl.get(url, path, Some(size))?;
    verify(manifest, "windows_uup", path, Some(name))
}

/// The capability packages of the resolved update in `dest`, under the names DISM looks for. They stay out of the
/// update set, so the converter never sees them.
fn fetch_fod(
    manifest: &Value,
    spec: &Value,
    dest: &Path,
    dl: &dyn Download,
    http: &dyn Http,
) -> Result<()> {
    let art = artifact(manifest, "windows_uup")?;
    let rows = art["fod_files"].rows();
    if need(spec, "spec.features")?["capabilities_add"].truthy() && rows.is_empty() {
        return refuse("[windows_uup] the manifest resolves no FOD file for windows.xbox.features.capabilities_add (re-resolve)");
    }
    fs::create_dir_all(dest).map_err(at(dest))?;
    if rows.is_empty() {
        return Ok(());
    }
    let live = live_files(art, spec, dl, http)?;
    for row in rows {
        let (canonical, name) = (row["canonical"].text(), row["name"].text());
        let label = "FOD file name";
        let target = dest.join(safe_name(canonical, "windows_uup", "~", label)?);
        let path = dest.join(safe_name(name, "windows_uup", "", label)?);
        if !matches_row(&target, row) {
            fetch_listed(manifest, &live, row, "FOD", &path, dl)?;
            fs::rename(&path, &target).map_err(at(&target))?;
        }
    }
    Ok(())
}

fn wanted_apps(spec: &Value) -> Vec<String> {
    let apps = spec["spec"]["source"]["apps"].rows();
    apps.iter().map(Value::to_string).collect()
}

/// The inbox apps and their frameworks, placed in the update set under the names the converter sorts them by.
fn fetch_apps(
    manifest: &Value,
    spec: &Value,
    dest: &Path,
    dl: &dyn Download,
    http: &dyn Http,
) -> Result<()> {
    let art = artifact(manifest, "windows_uup")?;
    let rows = art["app_files"].rows();
    let mut want = wanted_apps(spec);
    want.sort();
    let apps = rows.iter().filter(|row| row["role"].text() == "app");
    let got: BTreeSet<_> = apps.map(|row| row["pfn"].to_string()).collect();
    if !got.iter().eq(&want) {
        return refuse(format!(
            "[windows_uup] the manifest's inbox apps differ from windows.xbox.source.apps (re-resolve): {} wanted, {} resolved",
            want.len(),
            got.len()
        ));
    }
    fs::create_dir_all(dest).map_err(at(dest))?;
    if rows.is_empty() {
        return Ok(());
    }
    let live = live_files(art, spec, dl, http)?;
    for row in rows {
        let name = row["name"].text();
        let allowed = |c: char| c.is_alphanumeric() || "_.-~".contains(c);
        if !name
            .strip_prefix("IPA_")
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(allowed))
        {
            return refuse(format!(
                "[windows_uup] unsafe inbox app file name {}",
                repr(name)
            ));
        }
        let path = dest.join(name);
        if !matches_row(&path, row) {
            fetch_listed(manifest, &live, row, "inbox app", &path, dl)?;
        }
    }
    Ok(())
}

/// The file name of a release asset, which must come over https.
fn asset_name<'a>(url: &'a str, what: &str) -> Result<&'a str> {
    if !url.starts_with("https://") {
        return refuse(format!("[{what}] {} is not an https URL", repr(url)));
    }
    safe_name(url_name(url), what, "", "file name")
}

/// A release asset with the sha256 its upstream published. A cached file is reused only while it still matches.
fn fetch_pinned(
    url: &str,
    want: &str,
    work: &Path,
    dl: &dyn Download,
    what: &str,
) -> Result<PathBuf> {
    let name = asset_name(url, what)?;
    if want.len() != 64 || !want.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return refuse(format!(
            "[{what}] the expected digest is not a lower-case sha256"
        ));
    }
    let path = work.join(name);
    if path.is_file() {
        if sha256(&path)? == want {
            return Ok(path);
        }
        remove(&path)?;
    }
    dl.get(url, &path, None)?;
    let got = sha256(&path)?;
    if got != want {
        remove(&path)?;
        return refuse(format!(
            "[{what}] {name}: sha256 {got} differs from the expected digest {want}"
        ));
    }
    Ok(path)
}

/// A release asset without a published digest: always downloaded, since a cached copy proves nothing, and of exactly
/// the size the release lists.
fn fetch_observed(
    url: &str,
    size: &Value,
    work: &Path,
    dl: &dyn Download,
    what: &str,
) -> Result<PathBuf> {
    let name = asset_name(url, what)?;
    let size = size.as_int().and_then(|size| u64::try_from(size).ok());
    let Some(size) = size.filter(|size| *size > 0) else {
        return refuse(format!(
            "[{what}] no listed size to check an undigested download against"
        ));
    };
    let path = work.join(name);
    remove(&path)?;
    dl.get(url, &path, Some(size))?;
    Ok(path)
}

/// The inputs.json entry of the cursor build: what was resolved, the sha256 of the file, and what vouches for it.
fn fetch_cursor(manifest: &Value, spec: &Value, work: &Path, dl: &dyn Download) -> Result<Value> {
    let cursor = &spec["identity"]["cursor"];
    let art = &manifest["artifacts"]["cursor_windows"];
    let (integrity, url) = (&art["integrity"], art["fetch"].text());
    let (asset, repo) = (&cursor["asset"], &cursor["repo"]);
    if !asset.truthy() || url.is_empty() {
        return refuse("[cursor_windows] the spec or the manifest has no cursor build (render + resolve first)");
    }
    let releases = format!("https://github.com/{repo}/releases/download/");
    if art["asset"] != *asset || !url.starts_with(&releases) {
        return refuse(format!(
            "[cursor_windows] the manifest's {} is not the spec's {} from {repo}",
            art["asset"].repr(),
            asset.repr()
        ));
    }
    let what = "identity.cursor";
    let (path, anchor) = match integrity["kind"].text() {
        "sha256" => (
            fetch_pinned(url, integrity["value"].text(), work, dl, what)?,
            "sha256 = the upstream GitHub release asset digest (verified)",
        ),
        "sha256-observed" => (
            fetch_observed(url, &integrity["size"], work, dl, what)?,
            "sha256 OBSERVED at download: upstream publishes no digest (not publisher authentication)",
        ),
        _ => {
            return refuse(format!(
                "[cursor_windows] unusable integrity entry {}",
                integrity["kind"].repr()
            ))
        }
    };
    let or_empty = |key: &str| art.get(key).cloned().unwrap_or_else(|| "".into());
    Ok(dict! {
        "path" => path.to_string_lossy().into_owned(), "sha256" => sha256(&path)?, "url" => url,
        "version" => or_empty("version"), "tag" => or_empty("tag"), "asset" => asset,
        "integrity" => &integrity["kind"], "anchor" => anchor,
    })
}

/// A single-file artefact, saved as `name` or under its upstream name.
fn fetch_file(
    manifest: &Value,
    what: &str,
    work: &Path,
    dl: &dyn Download,
    name: Option<&str>,
) -> Result<PathBuf> {
    let art = artifact(manifest, what)?;
    let url = art["fetch"].text();
    let name = name.unwrap_or_else(|| url_name(url));
    let path = work.join(safe_name(name, what, "", "file name")?);
    if !path.is_file() {
        dl.get(url, &path, size_of(&art["integrity"]))?;
    }
    verify(manifest, what, &path, None)?;
    Ok(path)
}

/// Extracts the regular files below `<top>/<sub>/` of a source tarball to `out`, new and empty. Links, devices and
/// names that leave `out` are refused.
fn safe_extract(tarball: &Path, out: &Path, sub: &str) -> Result<()> {
    let _ = fs::remove_dir_all(out);
    fs::create_dir_all(out).map_err(at(out))?;
    let file = File::open(tarball).map_err(at(tarball))?;
    let mut archive = tar::Archive::new(flate2::read::MultiGzDecoder::new(file));
    for entry in archive.entries().map_err(at(tarball))? {
        let mut entry = entry.map_err(at(tarball))?;
        let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let below = name.split_once('/').and_then(|(_, below)| {
            let below = below.strip_prefix(sub)?.strip_prefix('/')?;
            Some(below).filter(|below| !below.is_empty())
        });
        let kind = entry.header().entry_type();
        // Old archives mark a directory only by the slash after its name.
        let dir = kind.is_dir() || kind.is_file() && name.ends_with('/');
        let Some(below) = below.filter(|_| !dir) else {
            continue;
        };
        if !(kind.is_file() || kind.is_contiguous() || kind.is_gnu_sparse()) {
            return refuse(format!("[uup_converter] {name}: links/devices are refused"));
        }
        let mut parts = Vec::new();
        let mut inside = !below.starts_with('/');
        for part in below.split('/').filter(|part| !matches!(*part, "" | ".")) {
            if part != ".." {
                parts.push(part);
            } else if parts.pop().is_none() {
                inside = false;
            }
        }
        if !inside || parts.first().is_some_and(|part| part.starts_with("..")) {
            return refuse(format!(
                "[uup_converter] {name}: path escapes the converter directory"
            ));
        }
        let target = out.join(parts.join("/"));
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir).map_err(at(dir))?;
        }
        let mut file = File::create(&target).map_err(at(&target))?;
        io::copy(&mut entry, &mut file).map_err(at(&target))?;
    }
    Ok(())
}

/// The converter's [Store_Apps] settings and the text of CustomAppsList.txt, None without inbox apps. The two keys
/// that follow from windows.xbox.source.apps may not be set as well.
fn converter_store_apps(spec: &Value) -> Result<(Dict, Option<String>)> {
    let table = &need(spec, "spec.build.converter")?["store_apps"];
    let mut store = table.as_dict().cloned().unwrap_or_default();
    let derived = |key: &&str| matches!(&*key.to_lowercase(), "skipapps" | "customlist");
    if let Some(key) = store.keys().find(derived) {
        return refuse(format!("windows.xbox.build.converter.store_apps.{key}: derived from windows.xbox.source.apps, never set"));
    }
    let apps = wanted_apps(spec);
    store.insert("SkipApps", i64::from(apps.is_empty()));
    store.insert("CustomList", i64::from(!apps.is_empty()));
    let list = (!apps.is_empty()).then(|| {
        format!("### MiOS-Xbox: windows.xbox.source.apps (rendered by usr/libexec/mios/win/xbox/fetch.py; never edit by hand)\r\n{}\r\n", apps.join("\r\n"))
    });
    Ok((store, list))
}

/// Upstream's ConvertConfig.ini with the values of each (section, key under windows.xbox.build.converter, table). Every
/// value must replace one upstream has.
fn render_converter_config(upstream: &str, sections: &[(&str, &str, &Dict)]) -> Result<String> {
    let mut left: BTreeMap<(usize, String), &str> = BTreeMap::new();
    for (at, (_, _, table)) in sections.iter().enumerate() {
        left.extend(table.keys().map(|key| ((at, key.to_lowercase()), key)));
    }
    let wanted = left.clone();
    let mut current = None;
    let mut out = Vec::new();
    for line in upstream.replace("\r\n", "\n").split('\n') {
        let header = line.strip_prefix('[');
        let header = header.and_then(|rest| rest.trim_end().strip_suffix(']'));
        if let Some(name) = header.filter(|name| !name.is_empty()) {
            current = sections.iter().position(|section| section.0 == name);
        }
        let set = line
            .split_once('=')
            .zip(current)
            .and_then(|((lead, _), at)| {
                let key = lead.trim();
                let plain = |c: char| c.is_ascii_alphanumeric() || c == '_';
                if key.is_empty() || !key.chars().all(plain) {
                    return None;
                }
                let row = (at, key.to_lowercase());
                Some((lead, *wanted.get(&row)?, row))
            });
        let Some((lead, key, row)) = set else {
            out.push(line.to_owned());
            continue;
        };
        let (_, under, table) = sections[row.0];
        match table.get(key) {
            Some(value @ (Value::Int(_) | Value::Str(_))) => out.push(format!("{lead}={value}")),
            _ => {
                return refuse(format!(
                    "windows.xbox.build.converter.{under}.{key}: must be an integer or string"
                ))
            }
        }
        left.remove(&row);
    }
    if let Some((at, _)) = left.keys().next() {
        let missing = left.iter().filter(|(row, _)| row.0 == *at);
        let missing: Vec<_> = missing.map(|(_, key)| *key).collect();
        let (section, under, _) = sections[*at];
        return refuse(format!(
            "windows.xbox.build.converter.{under}: upstream ConvertConfig.ini has no [{section}] key(s) {}",
            missing.join(", ")
        ));
    }
    Ok(out.join("\r\n"))
}

/// Upstream's converter at the resolved commit, checked blob by blob, with the spec's settings and app list.
fn fetch_converter(
    manifest: &Value,
    spec: &Value,
    work: &Path,
    dl: &dyn Download,
) -> Result<PathBuf> {
    let art = artifact(manifest, "uup_converter")?;
    let (tarball, out) = (work.join("converter.tar.gz"), work.join("converter"));
    dl.get(art["fetch"].text(), &tarball, None)?;
    safe_extract(&tarball, &out, art["subdir"].text())?;
    if let Err(error) = verify_tree(manifest, "uup_converter", &out) {
        let _ = fs::remove_dir_all(&out);
        return refuse(format!("[uup_converter] {error}"));
    }
    let ini = out.join("ConvertConfig.ini");
    let entry = out.join(setting(spec, "spec.build.converter.entry")?);
    if !ini.is_file() || !entry.is_file() {
        return refuse(
            "[uup_converter] resolved commit lacks ConvertConfig.ini or the entry script",
        );
    }
    let (store, apps) = converter_store_apps(spec)?;
    let Some(config) = need(spec, "spec.build.converter.config")?.as_dict() else {
        return refuse("spec.build.converter.config is not a table");
    };
    let upstream = fs::read(&ini).map_err(at(&ini))?;
    let upstream = String::from_utf8_lossy(&upstream).replace("\r\n", "\n");
    let upstream = upstream.replace('\r', "\n");
    let text = render_converter_config(
        upstream.strip_prefix('\u{feff}').unwrap_or(&upstream),
        &[
            ("convert-UUP", "config", config),
            ("Store_Apps", "store_apps", &store),
        ],
    )?;
    let write = |path: &Path, text: &str| {
        if !text.is_ascii() {
            return refuse(format!("[uup_converter] {}: not ASCII", path.display()));
        }
        fs::write(path, text).map_err(at(path))
    };
    write(&ini, &text)?;
    // The converter prefers the second list: only the rendered one may exist.
    let list = out.join("CustomAppsList.txt");
    remove(&list)?;
    remove(&out.join("CustomAppsList2.txt"))?;
    if let Some(apps) = apps {
        write(&list, &apps)?;
    }
    Ok(out)
}

/// Fetches and verifies every input below `work` and returns the inputs.json table; the first failure ends it. Without
/// `dl`, the spec says how often a download is tried.
pub fn fetch_all(
    manifest: &Value,
    spec: &Value,
    work: &Path,
    dl: Option<&dyn Download>,
    http: &dyn Http,
) -> Result<Value> {
    let real;
    let dl = match dl {
        Some(dl) => dl,
        None => {
            let tries = setting(spec, "spec.build.download_tries")?;
            let bad = |e| FetchError(format!("spec.build.download_tries: {e}"));
            let tries = tries.parse::<i64>().map_err(bad)?.max(1);
            real = Downloader {
                tries: u32::try_from(tries).unwrap_or(u32::MAX),
            };
            &real
        }
    };
    if !work.is_dir() {
        if let Some(parent) = work.parent() {
            fs::create_dir_all(parent).map_err(at(parent))?;
        }
        let made = DirBuilder::new().mode(0o700).create(work);
        made.map_err(at(work))?;
    }
    let file = |what: &str, name: Option<&str>| fetch_file(manifest, what, work, dl, name);

    let virtio = fetch_virtio(manifest, spec, work, dl)?;
    let agent = setting(spec, "spec.guest_tools.qemu_ga.package")?;
    let qemu_ga = file("qemu_ga", Some(&agent))?;
    let winfsp = file("winfsp", None)?;
    let webview2 = file("webview2", None)?;
    let host = file("looking_glass_host", Some("looking-glass-host.zip"))?;
    let idd = file("looking_glass_idd", Some("looking-glass-idd.zip"))?;
    let converter = fetch_converter(manifest, spec, work, dl)?;
    let (uup, fod) = (work.join("uup"), work.join("fod"));
    fetch_uup(manifest, spec, &uup, dl, http)?;
    fetch_apps(manifest, spec, &uup, dl, http)?;
    fetch_fod(manifest, spec, &fod, dl, http)?;
    let cursor = fetch_cursor(manifest, spec, work, dl)?;
    let shell = &spec["spec"]["shell"];
    if SHELL_TOOLS.iter().any(|t| shell[*t].as_dict().is_none()) {
        return refuse(
            "xbox-spec.json has no [windows.xbox.shell] tools (render it with render_spec.py)",
        );
    }
    let pwsh = file("pwsh", None)?;
    let prompt = file("oh_my_posh", None)?;
    let fastfetch = file("fastfetch", None)?;

    let text = |path: &Path| path.to_string_lossy().into_owned();
    let row = |path: &Path, what: &str, signer: &str, anchor: &str| -> Result<Value> {
        let source = manifest["artifacts"][what].get("source").cloned();
        Ok(dict! {
            "path" => text(path), "sha256" => sha256(path)?, "signer" => signer, "anchor" => anchor,
            "version" => need(manifest, &format!("artifacts.{what}.version"))?,
            "url" => source.unwrap_or_else(|| "".into()),
        })
    };
    // Upstream signs none of these: the package header's sha256 is what vouches for them.
    let header = "sha256 (virtio-win RPM header <- CHECKSUM); unsigned: no Authenticode check";
    let carved = format!("Burn manifest SHA-1 of the {header}");
    let release = "sha256 (GitHub release asset digest)";
    let looking_glass = "sha256 (looking-glass.io) + Authenticode of the installer";
    let lg_signer = setting(spec, "spec.resolve.lg_signer")?;
    let webview2_signer = setting(spec, "spec.resolve.webview2_signer")?;
    let pwsh_signer = setting(spec, "spec.shell.pwsh.signer")?;
    Ok(dict! {
        "schema" => INPUTS_SCHEMA,
        "installers" => dict! {
            "virtio_guest_tools" => row(&virtio.gt_msi, "virtio_win", "", header)?,
            "spice_vdagent" => row(&virtio.spice_msi, "virtio_win", "", &carved)?,
            "qemu_ga" => row(&qemu_ga, "qemu_ga", "", header)?,
            "winfsp" => row(&winfsp, "winfsp", "", release)?,
            "webview2" => row(&webview2, "webview2", &webview2_signer, "Authenticode (Microsoft) + size")?,
            "looking_glass_host" => row(&host, "looking_glass_host", &lg_signer, looking_glass)?,
            "looking_glass_idd" => row(&idd, "looking_glass_idd", &lg_signer, looking_glass)?,
            "pwsh" => row(&pwsh, "pwsh", &pwsh_signer, &format!("{release} + Authenticode of the MSI"))?,
        },
        "shell" => dict! {
            "oh_my_posh" => row(&prompt, "oh_my_posh", "", release)?,
            "fastfetch" => row(&fastfetch, "fastfetch", "", release)?,
        },
        "drivers_dir" => text(&virtio.drivers),
        "uup_dir" => text(&uup),
        "fod_dir" => text(&fod),
        "converter_dir" => text(&converter),
        "identity" => dict! {"cursor_archive" => cursor},
    })
}

const USAGE: &str = "usage: fetch.py [-h] --manifest MANIFEST --spec SPEC --dir DIR [--out OUT]";
const OPTIONS: [&str; 4] = ["--manifest", "--spec", "--dir", "--out"];

/// The value of each of OPTIONS; the last one given counts.
fn parse(args: &[String]) -> std::result::Result<[Option<String>; 4], String> {
    let mut given = [const { None }; 4];
    let mut unknown = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let Some(at) = OPTIONS.iter().position(|option| *option == name) else {
            unknown.push(arg.as_str());
            continue;
        };
        let mut next = || args.next().filter(|v| *v == "-" || !v.starts_with('-'));
        let value = inline.or_else(|| next().cloned());
        given[at] = Some(value.ok_or(format!("argument {name}: expected one argument"))?);
    }
    let missing: Vec<_> = (0..3).filter(|at| given[*at].is_none()).collect();
    if missing.is_empty() && unknown.is_empty() {
        return Ok(given);
    }
    if missing.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    let missing: Vec<_> = missing.iter().map(|at| OPTIONS[*at]).collect();
    Err(format!(
        "the following arguments are required: {}",
        missing.join(", ")
    ))
}

fn read_json(path: &str) -> Result<Value> {
    let text = fs::read_to_string(path).map_err(at(Path::new(path)))?;
    Value::parse_json(&text).map_err(|e| FetchError(format!("{path}: {e}")))
}

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{USAGE}\n\nFetch + verify the resolved MiOS-Xbox build inputs\n\n  --out OUT  inputs.json path (default: <dir>/inputs.json)");
        return 0;
    }
    let [manifest, spec, dir, out] = match parse(args) {
        Ok(given) => given.map(Option::unwrap_or_default),
        Err(why) => {
            eprintln!("{USAGE}\nfetch.py: error: {why}");
            return 2;
        }
    };
    let dir = Path::new(&dir);
    let fetched = read_json(&manifest)
        .and_then(|manifest| fetch_all(&manifest, &read_json(&spec)?, dir, None, &Curl));
    let inputs = match fetched {
        Ok(inputs) => inputs,
        Err(error) => {
            eprintln!("[fetch] ABORT: {error}");
            return 2;
        }
    };
    let out = match out.as_str() {
        "" => dir.join("inputs.json"),
        out => out.into(),
    };
    if let Err(error) = write_atomic(&out, &inputs.json().pretty(2, true, true)) {
        eprintln!("[fetch] {}: {error}", out.display());
        return 1;
    }
    let count = inputs["installers"].as_dict().map_or(0, Dict::len);
    println!(
        "[fetch] verified {count} installers, drivers, converter and the UUP set -> {}",
        out.display()
    );
    0
}

#[cfg(test)]
mod tests {
    use super::super::{
        base::sha256_bytes,
        resolve::{Call, Failure, Response},
    };
    use super::*;
    use crate::xbox::{fetch_parts::tests as parts, testing};
    use sha1::{Digest, Sha1};
    use std::cell::RefCell;
    use tar::EntryType;

    fn why<T>(got: Result<T>) -> String {
        got.err().unwrap().0
    }
    fn files(dir: &Path) -> Vec<String> {
        let rows = fs::read_dir(dir).unwrap();
        let mut rows: Vec<_> = rows
            .map(|row| row.unwrap().file_name().into_string().unwrap())
            .collect();
        rows.sort();
        rows
    }

    /// Serves these bytes for every URL, and the table as the live files of the update.
    struct Upstream<'a>(&'a [u8], Value);
    impl Download for Upstream<'_> {
        fn tries(&self) -> u32 {
            1
        }
        fn get(&self, _: &str, dest: &Path, size: Option<u64>) -> Result<()> {
            if size.is_some_and(|size| size != self.0.len() as u64) {
                return refuse("another size than the release lists");
            }
            fs::write(dest, self.0).map_err(at(dest))
        }
    }
    impl Http for Upstream<'_> {
        fn request(&self, url: &str, _: &Call) -> std::result::Result<Response, Failure> {
            assert_eq!(url, "https://api.test/get.php?id=u");
            let body = dict! {"response" => dict! {"files" => &self.1}};
            Ok(Response::new(200, &[], body.json().dumps(false, true)))
        }
    }

    /// A source tarball; a file's text is its last field.
    fn packed(rows: &[(&str, EntryType, &str)]) -> Vec<u8> {
        let mut made = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            Default::default(),
        ));
        for (name, kind, text) in rows {
            let mut header = tar::Header::new_gnu();
            // set_path refuses the very names this needs.
            header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            header.set_entry_type(*kind);
            header.set_size(text.len() as u64);
            header.set_cksum();
            made.append(&header, text.as_bytes()).unwrap();
        }
        made.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn only_regular_files_inside_the_directory_are_extracted() {
        let dir = tempfile::tempdir().unwrap();
        let (from, out) = (dir.path().join("t.tgz"), dir.path().join("out"));
        let file = EntryType::Regular;
        let extract = |rows: &[(&str, EntryType)]| {
            let text = |kind: EntryType| if kind.is_file() { "ok" } else { "" };
            let rows: Vec<_> = rows.iter().map(|row| (row.0, row.1, text(row.1))).collect();
            fs::write(&from, packed(&rows)).unwrap();
            safe_extract(&from, &out, "sub")
        };
        extract(&[
            ("top/link", EntryType::Symlink),
            ("top/subway/x", file),
            ("top/sub/bin", EntryType::Directory),
            ("top/sub/old/", file),
            ("top/sub/./bin//a/../ok.txt", file),
        ])
        .unwrap();
        assert_eq!(files(&out), ["bin"]);
        assert_eq!(fs::read(out.join("bin/ok.txt")).unwrap(), b"ok");
        for kind in [EntryType::Symlink, EntryType::Link, EntryType::Fifo] {
            assert_eq!(
                why(extract(&[("top/sub/evil", kind)])),
                "[uup_converter] top/sub/evil: links/devices are refused"
            );
        }
        for name in ["../../evil", "a/../../evil", "..evil", "/evil"] {
            assert_eq!(
                why(extract(&[(&format!("top/sub/{name}"), file)])),
                format!("[uup_converter] top/sub/{name}: path escapes the converter directory")
            );
            assert!(files(&out).is_empty());
        }
        assert_eq!(files(dir.path()), ["out", "t.tgz"]);
        fs::write(&from, "not a tarball").unwrap();
        assert!(safe_extract(&from, &out, "sub").is_err());
    }

    #[test]
    fn converter_settings_replace_upstream_ones_only() {
        const UPSTREAM: &str = "[convert-UUP]\r\nAutoStart    =0\r\nSkipISO      =0\r\na-b=0\r\n[Store_Apps] \r\nSkipApps     =0\r\nCustomList   =0\r\n[x]\r\nAutoStart =9\r\n";
        let spec = |apps: Vec<&str>, table: Value| {
            dict! {"spec" => dict! {
                "source" => dict! {"apps" => apps},
                "build" => dict! {"converter" => dict! {"store_apps" => table}},
            }}
        };
        let (store, list) =
            converter_store_apps(&spec(vec!["One_x", "Two_x"], Value::Null)).unwrap();
        assert!(list.unwrap().ends_with("by hand)\r\nOne_x\r\nTwo_x\r\n"));
        let render = |config: Value| {
            let config = config.as_dict().unwrap();
            let sections = [
                ("convert-UUP", "config", config),
                ("Store_Apps", "store_apps", &store),
            ];
            render_converter_config(UPSTREAM, &sections)
        };
        assert_eq!(
            render(dict! {"autostart" => 1}).unwrap(),
            "[convert-UUP]\r\nAutoStart    =1\r\nSkipISO      =0\r\na-b=0\r\n[Store_Apps] \r\nSkipApps     =0\r\nCustomList   =1\r\n[x]\r\nAutoStart =9\r\n"
        );
        assert_eq!(
            why(render(dict! {"Zed" => 1, "SkipApps" => 1})),
            "windows.xbox.build.converter.config: upstream ConvertConfig.ini has no [convert-UUP] key(s) SkipApps, Zed"
        );
        assert_eq!(
            why(render(dict! {"a-b" => 1})),
            "windows.xbox.build.converter.config: upstream ConvertConfig.ini has no [convert-UUP] key(s) a-b"
        );
        assert_eq!(
            why(render(dict! {"AutoStart" => true})),
            "windows.xbox.build.converter.config.AutoStart: must be an integer or string"
        );
        let absent = dict! {"NoSuchKey" => 1};
        let absent = [("Store_Apps", "store_apps", absent.as_dict().unwrap())];
        assert_eq!(
            why(render_converter_config(UPSTREAM, &absent)),
            "windows.xbox.build.converter.store_apps: upstream ConvertConfig.ini has no [Store_Apps] key(s) NoSuchKey"
        );
        // Each app of the settings on a line of its own, as full apps; without one the converter skips them.
        let mut doc = testing::live().1;
        let apps = doc["spec"]["source"]["apps"].clone();
        let (store, list) = converter_store_apps(&doc).unwrap();
        assert_eq!(
            Value::from(store).repr(),
            "{'StubAppsFull': 1, 'SkipApps': 0, 'CustomList': 1}"
        );
        let list = list.unwrap();
        let lines: Vec<_> = list.strip_suffix("\r\n").unwrap().split("\r\n").collect();
        assert!(lines[0].starts_with("###"));
        assert_eq!(Value::from(lines[1..].to_vec()), apps);
        testing::set(&mut doc, "spec.source.apps", Value::List(vec![]));
        let (store, list) = converter_store_apps(&doc).unwrap();
        assert_eq!(
            (Value::from(store).repr().as_str(), list),
            ("{'StubAppsFull': 1, 'SkipApps': 1, 'CustomList': 0}", None)
        );
        assert_eq!(
            why(converter_store_apps(&spec(vec![], dict! {"customlist" => 0}))),
            "windows.xbox.build.converter.store_apps.customlist: derived from windows.xbox.source.apps, never set"
        );
    }

    #[test]
    fn the_cursor_is_pinned_or_recorded_as_observed() {
        let dir = tempfile::tempdir().unwrap();
        let cached = dir.path().join("C.zip");
        let spec =
            dict! {"identity" => dict! {"cursor" => dict! {"asset" => "C.zip", "repo" => "o/c"}}};
        let get = |url: &str, integrity: Value| {
            let art = dict! {"asset" => "C.zip", "fetch" => url, "version" => "2", "integrity" => integrity};
            let manifest = dict! {"artifacts" => dict! {"cursor_windows" => art}};
            fs::write(&cached, "stale").unwrap();
            fetch_cursor(&manifest, &spec, dir.path(), &Upstream(b"new", Value::Null))
        };
        let url = "https://github.com/o/c/releases/download/v2/C.zip";
        let new = sha256_bytes(b"new");
        let pin = |value: &str| dict! {"kind" => "sha256", "value" => value};
        let seen = |size: i64| dict! {"kind" => "sha256-observed", "size" => size};
        for (integrity, anchor) in [
            (pin(&new), "upstream GitHub release asset digest (verified)"),
            (
                seen(3),
                "OBSERVED at download: upstream publishes no digest (not publisher authentication)",
            ),
        ] {
            let kind = integrity["kind"].clone();
            let got = get(url, integrity).unwrap();
            assert_eq!((got["sha256"].text(), got["tag"].text()), (&*new, ""));
            assert_eq!((got["version"].text(), got["url"].text()), ("2", url));
            assert_eq!(got["integrity"], kind);
            assert!(got["anchor"].text().contains(anchor));
        }
        assert_eq!(
            why(get(url, seen(4))),
            "another size than the release lists"
        );
        assert!(!cached.exists());
        let zero = "0".repeat(64);
        let differs = format!(
            "[identity.cursor] C.zip: sha256 {new} differs from the expected digest {zero}"
        );
        assert_eq!(why(get(url, pin(&zero))), differs);
        assert!(!cached.exists());
        for (url, integrity, want) in [
            (
                url,
                pin(&new.to_uppercase()),
                "[identity.cursor] the expected digest is not a lower-case sha256",
            ),
            (
                url,
                dict! {"kind" => "sha256-observed", "size" => true},
                "[identity.cursor] no listed size to check an undigested download against",
            ),
            (
                url,
                dict! {"kind" => "md5"},
                "[cursor_windows] unusable integrity entry 'md5'",
            ),
            (
                "https://github.com/o/c/releases/download/v2/",
                pin(&new),
                "[identity.cursor] unsafe file name ''",
            ),
            (
                "https://github.com/o/c/releases/download/v2/..",
                pin(&new),
                "[identity.cursor] unsafe file name '..'",
            ),
            (
                "https://github.com/o/d/releases/download/v2/C.zip",
                pin(&new),
                "[cursor_windows] the manifest's 'C.zip' is not the spec's 'C.zip' from o/c",
            ),
        ] {
            assert_eq!(why(get(url, integrity)), want);
        }
        let art = dict! {"asset" => "Other.zip", "fetch" => url, "integrity" => pin(&new)};
        let manifest = dict! {"artifacts" => dict! {"cursor_windows" => art}};
        let got = fetch_cursor(&manifest, &spec, dir.path(), &Upstream(b"new", Value::Null));
        assert_eq!(
            why(got),
            "[cursor_windows] the manifest's 'Other.zip' is not the spec's 'C.zip' from o/c"
        );
    }

    #[test]
    fn apps_and_capabilities_match_the_resolved_update() {
        let dir = tempfile::tempdir().unwrap();
        let x = sha256_bytes(b"x");
        let run = |key: &str, row: &[(&str, &str)], body: &[u8]| {
            let mut row: Value = row.iter().copied().collect();
            let fields = row.as_dict_mut().unwrap();
            fields.insert("size", 1);
            fields.insert("sha256", &x);
            let name = row["name"].text().to_owned();
            let changed = row["name"].text() == "IPA_g_moved";
            let sha = if changed {
                "00".into()
            } else {
                x.to_uppercase()
            };
            let framework = dict! {"name" => "IPA_f_W.appx", "role" => "framework", "size" => 1, "sha256" => &x};
            let live = dict! {
                name => dict! {"sha256" => sha, "url" => "http://cdn.test/f"},
                "IPA_f_W.appx" => dict! {"sha256" => &x, "url" => "http://cdn.test/f"},
            };
            let mut rows = vec![row];
            rows.extend((key == "app_files").then_some(framework));
            let art = dict! {"uuid" => "u", "integrity" => dict! {"kind" => "sha256-per-file"}, key => rows};
            let manifest = dict! {"artifacts" => dict! {"windows_uup" => art}};
            let spec = dict! {"spec" => dict! {
                "resolve" => dict! {"uupdump_api" => "https://api.test/"},
                "features" => dict! {"capabilities_add" => vec!["ssh"]},
                "source" => dict! {"apps" => vec!["A_x"]},
            }};
            let up = Upstream(body, live);
            match key {
                "app_files" => fetch_apps(&manifest, &spec, dir.path(), &up, &up),
                _ => fetch_fod(&manifest, &spec, dir.path(), &up, &up),
            }
        };
        let app = |name| [("name", name), ("role", "app"), ("pfn", "A_x")];
        let bad = "sha256/size mismatch against the resolved UUP file list";
        for (got, want) in [
            (run("app_files", &app("IPA_g_A.msix"), b"y"), format!("IPA_g_A.msix: {bad}")),
            (run("app_files", &app("IPA_g_moved"), b"x"), "inbox app IPA_g_moved: live sha256 differs from the resolved list".into()),
            (run("app_files", &app("IPA_../A"), b"x"), "unsafe inbox app file name 'IPA_../A'".into()),
            (run("app_files", &[("name", "IPA_f"), ("pfn", "F")], b"x"), "the manifest's inbox apps differ from windows.xbox.source.apps (re-resolve): 1 wanted, 0 resolved".into()),
            (run("fod_files", &[("name", "s.cab"), ("canonical", "..")], b"x"), "unsafe FOD file name '..'".into()),
            (run("fod_files", &[("name", "s.cab"), ("canonical", "S~~.cab")], b"y"), format!("s.cab: {bad}")),
            (run("none", &[], b"x"), "the manifest resolves no FOD file for windows.xbox.features.capabilities_add (re-resolve)".into()),
        ] {
            assert_eq!(why(got), format!("[windows_uup] {want}"));
        }
        assert!(files(dir.path()).is_empty());
        // No app wanted: nothing is asked upstream, where no list is served.
        let art = dict! {"integrity" => dict! {"kind" => "sha256-per-file"}, "app_files" => Value::List(vec![])};
        let none = dict! {"artifacts" => dict! {"windows_uup" => art}};
        let up = Upstream(b"", Value::Null);
        fetch_apps(&none, &Value::Null, dir.path(), &up, &up).unwrap();
        assert!(files(dir.path()).is_empty());
        run("app_files", &app("IPA_g_A.msix"), b"x").unwrap();
        // Verified before, so not fetched again: the upstream would now serve other bytes.
        run("app_files", &app("IPA_g_A.msix"), b"y").unwrap();
        let ssh = [("name", "s.cab"), ("canonical", "S~~.cab")];
        run("fod_files", &ssh, b"x").unwrap();
        assert_eq!(
            files(dir.path()),
            ["IPA_f_W.appx", "IPA_g_A.msix", "S~~.cab"]
        );
    }

    #[test]
    fn the_command_line_needs_its_three_paths() {
        let parse = |line: &str| parse(&line.split(' ').map(String::from).collect::<Vec<_>>());
        let got = parse("--manifest m --spec=s --dir d --dir e").unwrap();
        assert_eq!(got.map(Option::unwrap_or_default), ["m", "s", "e", ""]);
        for (line, want) in [
            (
                "--spec s",
                "the following arguments are required: --manifest, --dir",
            ),
            ("--dir --spec", "argument --dir: expected one argument"),
            (
                "m",
                "the following arguments are required: --manifest, --spec, --dir",
            ),
            (
                "--manifest m x --spec s --dir d --y",
                "unrecognized arguments: x --y",
            ),
        ] {
            assert_eq!(parse(line).unwrap_err(), want);
        }
        let args = ["--manifest", "/nonexistent", "--spec", "s", "--dir", "d"];
        assert_eq!(main(&args.map(String::from)), 2);
    }

    /// Serves these bytes for every URL and notes each download.
    struct Noted<'a>(&'a [u8], RefCell<Vec<(String, PathBuf)>>);
    impl Download for Noted<'_> {
        fn tries(&self) -> u32 {
            1
        }
        fn get(&self, url: &str, dest: &Path, _: Option<u64>) -> Result<()> {
            self.1.borrow_mut().push((url.into(), dest.into()));
            fs::write(dest, self.0).map_err(at(dest))
        }
    }

    const PINNED: &str = "https://example.invalid/releases/download/v1/C.zip";

    #[test]
    fn a_pinned_file_is_reused_replaced_or_refused() {
        let new = sha256_bytes(b"new");
        // The cached file before, and the bytes the upstream serves.
        let get = |url: &str, pin: &str, cached: Option<&str>, served: &[u8]| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("C.zip");
            if let Some(text) = cached {
                fs::write(&path, text).unwrap();
            }
            let dl = Noted(served, RefCell::default());
            let got = fetch_pinned(url, pin, dir.path(), &dl, "identity.cursor");
            let calls = dl.1.into_inner();
            assert!(calls.iter().all(|call| *call == (url.into(), path.clone())));
            if let Ok(got) = &got {
                assert_eq!((got, fs::read(got).unwrap()), (&path, b"new".to_vec()));
                assert_eq!(files(dir.path()), ["C.zip"]);
            } else {
                assert!(files(dir.path()).is_empty(), "a refused fetch left a file");
            }
            (got.map(drop).map_err(|e| e.0), calls.len())
        };
        for (cached, served, downloads) in [
            (None, &b"new"[..], 1),
            (Some("new"), b"never written", 0),
            (Some("older"), b"new", 1),
        ] {
            assert_eq!(get(PINNED, &new, cached, served), (Ok(()), downloads));
        }
        let refused =
            |url: &str, pin: &str, cached: Option<&str>, served: &[u8], why: &str, downloads| {
                let (got, calls) = get(url, pin, cached, served);
                let got = got.unwrap_err();
                assert!(got.contains(why), "{got}");
                assert_eq!(calls, downloads, "{url} {pin}");
            };
        refused(
            "http://example.invalid/C.zip",
            &new,
            None,
            b"new",
            "not an https URL",
            0,
        );
        for pin in [
            &new.to_uppercase(),
            &new[1..],
            "",
            &"g".repeat(64),
            &format!("{new}0"),
        ] {
            refused(PINNED, pin, None, b"new", "not a lower-case sha256", 0);
        }
        // A percent escape is not decoded.
        for name in [
            "",
            "releases/",
            "a%2F..%2Fx.zip",
            "a%20b.zip",
            "..",
            "x/.",
            ".hidden.zip",
        ] {
            let url = format!("https://example.invalid/{name}");
            refused(&url, &new, None, b"new", "unsafe file name", 0);
        }
        for cached in [None, Some("older")] {
            refused(
                PINNED,
                &new,
                cached,
                b"tampered",
                "differs from the expected digest",
                1,
            );
        }
    }

    #[test]
    fn an_unsafe_file_name_downloads_nothing() {
        const CANON: &str = "Microsoft-OpenSSH-Server-Package~31bf3856ad364e35~amd64~~.cab";
        let new = sha256_bytes(b"new");
        /// What to fetch, and the name asked for or staged.
        type Row<'a> = (&'a str, &'a str, Option<&'a str>);
        let run = |(kind, from, name): Row| {
            let dir = tempfile::tempdir().unwrap();
            let dl = Noted(b"new", RefCell::default());
            let url = format!("https://example.invalid/d/{from}");
            let art = |integrity: &str| dict! {"fetch" => &url, "integrity" => dict! {"kind" => integrity, "value" => &new}};
            let got = match kind {
                "fod" => {
                    let file =
                        dict! {"name" => from, "canonical" => name, "sha256" => &new, "size" => 3};
                    let live = dict! {from => dict! {"sha256" => &new, "url" => "https://example.invalid/fod.cab"}};
                    let art = dict! {"uuid" => "u", "integrity" => dict! {"kind" => "sha256-per-file"}, "fod_files" => vec![file]};
                    let manifest = dict! {"artifacts" => dict! {"windows_uup" => art}};
                    let spec = dict! {"spec" => dict! {
                        "features" => dict! {"capabilities_add" => vec!["OpenSSH.Server"]},
                        "resolve" => dict! {"uupdump_api" => "https://api.test"},
                    }};
                    fetch_fod(&manifest, &spec, dir.path(), &dl, &Upstream(b"", live))
                }
                "virtio" => {
                    let manifest = dict! {"artifacts" => dict! {"virtio_win" => art("sha256")}};
                    fetch_virtio(&manifest, &Value::dict(), dir.path(), &dl).map(drop)
                }
                _ => {
                    let manifest = dict! {"artifacts" => dict! {"tool" => art("sha256")}};
                    fetch_file(&manifest, "tool", dir.path(), &dl, name).map(|path| {
                        assert_eq!(Some(&*path), dl.1.borrow().first().map(|call| &*call.1));
                    })
                }
            };
            (
                got.map_err(|e| e.0),
                dl.1.into_inner().len(),
                files(dir.path()),
            )
        };
        for (row, stays) in [
            (("file", "Tool-1.zip", None), "Tool-1.zip"),
            (("file", "x", Some("tool.msi")), "tool.msi"),
            (
                ("fod", "cabs_OpenSSH-Server-Package-amd64.cab", Some(CANON)),
                CANON,
            ),
        ] {
            assert_eq!(run(row), (Ok(()), 1, vec![stays.to_owned()]));
        }
        // Past the name check: these bytes are no package.
        let (got, downloads, _) = run(("virtio", "virtio-win-0.1.302-1.noarch.rpm", None));
        assert!(!got.unwrap_err().contains("unsafe") && downloads == 1);
        for row in [
            ("file", "..", None),
            ("file", "", None),
            ("file", ".hidden", None),
            ("file", "x.zip", Some(".")),
            ("file", "x.zip", Some("..")),
            ("file", "x.zip", Some("")),
            ("virtio", "..", None),
            ("virtio", ".", None),
            ("virtio", "", None),
            ("fod", "cabs_x.cab", Some("..")),
            ("fod", "cabs_x.cab", Some(".")),
            ("fod", "cabs_x.cab", Some("~x.cab")),
            ("fod", ".", Some(CANON)),
            ("fod", "..", Some(CANON)),
        ] {
            let (got, downloads, left) = run(row);
            let got = got.unwrap_err();
            let label = if row.0 == "fod" {
                "unsafe FOD file name"
            } else {
                "unsafe"
            };
            assert!(got.contains(label), "{row:?}: {got}");
            assert_eq!((downloads, left), (0, vec![]), "{row:?}");
        }
    }

    #[test]
    fn a_whole_fetch_names_a_signer_only_for_files_their_publisher_signs() {
        const INI: &str = "[convert-UUP]\r\nAutoStart    =0\r\n[Store_Apps]\r\nSkipApps     =0\r\nCustomList   =0\r\n";
        let source = [
            ("ConvertConfig.ini", INI),
            ("convert.cmd", "@echo off"),
            ("CustomAppsList.txt", "Theirs"),
            ("CustomAppsList2.txt", "Theirs"),
        ];
        let paths = source.map(|(name, _)| format!("top/sub/{name}"));
        let source_rows: Vec<_> = paths
            .iter()
            .zip(source)
            .map(|(path, (_, text))| (path.as_str(), EntryType::Regular, text))
            .collect();
        /// The package and the converter's source by their URLs, "x" for any other; and the update's live files.
        struct Mirror(Vec<u8>);
        impl Download for Mirror {
            fn tries(&self) -> u32 {
                1
            }
            fn get(&self, url: &str, dest: &Path, _: Option<u64>) -> Result<()> {
                let body = match url.rsplit_once('.').unwrap().1 {
                    "rpm" => parts::unpacked(parts::RPM),
                    "tgz" => self.0.clone(),
                    _ => b"x".to_vec(),
                };
                fs::write(dest, body).map_err(at(dest))
            }
        }
        impl Http for Mirror {
            fn request(&self, url: &str, _: &Call) -> std::result::Result<Response, Failure> {
                let name = match url.contains("edition=pro") {
                    true => "a.esd",
                    false => "IPA_g_A.msix",
                };
                let file = dict! {"sha256" => sha256_bytes(b"x"), "url" => "http://cdn.test/f.x"};
                let body = dict! {"response" => dict! {"files" => dict! {name => file}}};
                Ok(Response::new(200, &[], body.json().dumps(false, true)))
            }
        }

        let (header, pins) = parts::header_and_pins();
        let mut manifest = parts::package(&header, &pins);
        let mut add = |name: &str, more: Value| {
            let mut art = dict! {"version" => "v", "source" => "https://v.test/"};
            for (key, value) in more.as_dict().unwrap().items() {
                testing::set(&mut art, key, value);
            }
            testing::set(&mut manifest, &format!("artifacts.{name}"), art);
        };
        let x = sha256_bytes(b"x");
        let pin = || dict! {"kind" => "sha256", "value" => &x};
        for (name, file) in [
            ("qemu_ga", "ga.msi"),
            ("winfsp", "fsp.msi"),
            ("webview2", "wv2.exe"),
            ("looking_glass_host", "host.zip"),
            ("looking_glass_idd", "idd.zip"),
            ("pwsh", "pwsh.msi"),
            ("oh_my_posh", "omp.exe"),
            ("fastfetch", "ff.zip"),
        ] {
            let url = format!("https://v.test/{file}");
            add(name, dict! {"fetch" => url, "integrity" => pin()});
        }
        let url = "https://github.com/o/c/releases/download/v2/C.zip";
        add(
            "cursor_windows",
            dict! {"asset" => "C.zip", "fetch" => url, "integrity" => pin()},
        );
        let blobs = source.map(|(path, text)| {
            let blob = Sha1::digest(format!("blob {}\0{text}", text.len()));
            dict! {"path" => path, "git_sha1" => format!("{blob:x}")}
        });
        add(
            "uup_converter",
            dict! {
                "fetch" => "https://v.test/t.tgz", "subdir" => "sub",
                "integrity" => dict! {"kind" => "git-tree"}, "files" => blobs.to_vec(),
            },
        );
        let row = |name: &str| dict! {"name" => name, "role" => "app", "pfn" => "A_x", "size" => 1, "sha256" => &x};
        add(
            "windows_uup",
            dict! {
                "uuid" => "u", "lang" => "en-us", "edition" => "pro",
                "integrity" => dict! {"kind" => "sha256-per-file"},
                "files" => vec![row("a.esd")], "app_files" => vec![row("IPA_g_A.msix")],
            },
        );
        testing::set(&mut manifest, "artifacts.virtio_win.version", "v");
        let spec = Value::parse_json(r#"{"identity": {"cursor": {"asset": "C.zip", "repo": "o/c"}}, "spec": {
            "source": {"apps": ["A_x"]}, "features": {},
            "drivers": {"virtio_win": {"os_dir": "w11", "arch": "amd64", "inf": ["netkvm"]}},
            "guest_tools": {"virtio_win_guest_tools": {"file": "gt.msi"}, "qemu_ga": {"package": "ga.msi"},
                "spice_vdagent": {"product": "Agent", "package": "spice.msi"}},
            "build": {"converter": {"entry": "convert.cmd", "config": {"AutoStart": 1}}},
            "resolve": {"uupdump_api": "https://api.test/", "webview2_signer": "Microsoft Corporation", "lg_signer": "HostFission"},
            "shell": {"pwsh": {"signer": "Microsoft Corporation"}, "oh_my_posh": {}, "fastfetch": {}}}}"#).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mirror = Mirror(packed(&source_rows));
        let got = fetch_all(&manifest, &spec, dir.path(), Some(&mirror), &mirror);
        let got = got.unwrap();

        let rows = ["installers", "shell"].map(|key| got[key].as_dict().unwrap().items());
        let rows = rows.into_iter().flatten().map(|(role, row)| {
            assert!(
                row["anchor"].text().contains("sha256") || role == "webview2",
                "{role}"
            );
            (role.as_str(), row["signer"].text())
        });
        let rows: BTreeMap<_, _> = rows.collect();
        assert_eq!(
            rows,
            BTreeMap::from([
                ("virtio_guest_tools", ""),
                ("spice_vdagent", ""),
                ("qemu_ga", ""),
                ("winfsp", ""),
                ("oh_my_posh", ""),
                ("fastfetch", ""),
                ("webview2", "Microsoft Corporation"),
                ("looking_glass_host", "HostFission"),
                ("looking_glass_idd", "HostFission"),
                ("pwsh", "Microsoft Corporation"),
            ])
        );
        assert_eq!(
            files(Path::new(got["uup_dir"].text())),
            ["IPA_g_A.msix", "a.esd"]
        );
        // The converter prefers upstream's second list, so only the rendered one is left.
        let converter = Path::new(got["converter_dir"].text());
        assert_eq!(
            files(converter),
            ["ConvertConfig.ini", "CustomAppsList.txt", "convert.cmd"]
        );
        let list = fs::read_to_string(converter.join("CustomAppsList.txt")).unwrap();
        assert!(list.starts_with("###") && list.ends_with("\r\nA_x\r\n"));
        let ini = fs::read_to_string(converter.join("ConvertConfig.ini")).unwrap();
        assert_eq!(
            ini,
            INI.replace("AutoStart    =0", "AutoStart    =1")
                .replace("CustomList   =0", "CustomList   =1")
        );
    }
}
