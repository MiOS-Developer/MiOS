// AI-hint: Finds the newest Windows build on the SSOT ring and lists its edition, offline capability and inbox app files, each with the digests the update service and Microsoft publish.
// AI-related: usr/libexec/mios/win/xbox/resolve_latest.py, tools/native/mios-install/src/xbox/resolve.rs, usr/share/mios/mios.toml
use super::{
    base::sha256_bytes,
    resolve::{fetch, hex, Call, Http, ResolveError, UUP},
    value::{repr, Value},
};
use crate::dict;
use base64::{engine::general_purpose::STANDARD, Engine};
use regex::{escape, Regex};
use std::collections::{BTreeMap, BTreeSet};

pub const TOOLS: &[mios_runtime::Tool] = &[];

/// Microsoft's public key token in the names of capability packages.
const FOD_TOKEN: &str = "31bf3856ad364e35";

/// An update's files by name, sorted.
type Files<'a> = BTreeMap<&'a str, &'a Value>;

fn refuse<T>(why: String) -> Result<T, ResolveError> {
    Err(ResolveError(why))
}

/// The `response` of one API call.
fn ask(http: &dyn Http, url: &str, tries: u32) -> Result<Value, ResolveError> {
    let mut reply = fetch(http, url, &Call { tries, ..UUP })?.json()?;
    let response = reply.as_dict_mut().and_then(|rows| rows.remove("response"));
    Ok(response.unwrap_or_default())
}

fn files_of<'a>(got: &'a Value, what: &str) -> Result<Files<'a>, ResolveError> {
    let files = got["files"].as_dict().filter(|files| !files.is_empty());
    match files {
        Some(files) if !got["error"].truthy() => {
            Ok(files.items().map(|(name, file)| (&**name, file)).collect())
        }
        _ => refuse(format!(
            "UUP get.php {what} returned no file list ({})",
            got["error"]
        )),
    }
}

fn digest(rows: &Value) -> String {
    sha256_bytes(rows.json().compact(true, true).as_bytes())
}

/// The newest build on the ring, from a live update scan, with every file's sha256. The download URLs expire, so only
/// the digests are recorded.
pub fn resolve_uup(cfg: &Value, http: &dyn Http) -> Result<Value, ResolveError> {
    let api = cfg["uupdump_api"].text().trim_end_matches('/');
    let (arch, ring) = (cfg["uup_arch"].text(), cfg["uup_ring"].text());
    let edition = cfg["uup_edition"].to_string().to_lowercase();
    let lang = cfg["uup_lang"].to_string().to_lowercase();
    let scan = ask(
        http,
        &format!("{api}/fetchupd.php?arch={arch}&ring={ring}"),
        5,
    )?;
    if scan["error"].truthy() {
        return refuse(format!("UUP fetchupd ({ring}/{arch}): {}", scan["error"]));
    }
    let number = Regex::new("[0-9]+")?;
    let newest = |update: &&Value| -> Vec<u64> {
        let build = update["foundBuild"].to_string();
        let parts = number.find_iter(&build).take(2);
        parts
            .map(|part| part.as_str().parse().unwrap_or(u64::MAX))
            .collect()
    };
    let updates = &scan["updateArray"];
    let updates = if updates.truthy() {
        updates.rows()
    } else {
        std::slice::from_ref(&scan)
    };
    let client = |update: &&Value| {
        let title = update["updateTitle"].to_string().to_lowercase();
        update["updateId"].truthy()
            && update["foundBuild"].truthy()
            && update.get("arch").is_none_or(|own| own.text() == arch)
            && !title.contains("server")
    };
    // Reversed: of equal builds the first listed wins.
    let Some(pick) = updates.iter().filter(client).rev().max_by_key(newest) else {
        return refuse(format!(
            "UUP fetchupd returned no {ring}/{arch} client build"
        ));
    };
    let (uuid, build) = (pick["updateId"].to_string(), pick["foundBuild"].to_string());
    if !Regex::new("^[0-9a-f-]{36}$")?.is_match(&uuid) {
        return refuse(format!(
            "UUP returned a malformed update id {}",
            repr(&uuid)
        ));
    }

    let names = |list: &Value| -> Vec<String> {
        let rows = list.rows().iter();
        rows.map(|row| row.to_string().to_lowercase()).collect()
    };
    let langs = ask(http, &format!("{api}/listlangs.php?id={uuid}"), 3)?;
    let langs = names(&langs["langList"]);
    if !langs.contains(&lang) {
        return refuse(format!(
            "UUP build {build}: language {} not available ({} langs)",
            repr(&lang),
            langs.len()
        ));
    }
    let editions = format!("{api}/listeditions.php?id={uuid}&lang={lang}");
    let editions = names(&ask(http, &editions, 3)?["editionList"]);
    if !editions.contains(&edition) {
        return refuse(format!(
            "UUP build {build}: edition {} not available for {lang} ({})",
            repr(&edition),
            editions.join(", ")
        ));
    }

    let source = format!("{api}/get.php?id={uuid}&lang={lang}&edition={edition}");
    let got = ask(http, &source, 5)?;
    let files = files_of(&got, &format!("for {build} {edition}/{lang}"))?;
    let files: Result<Vec<_>, _> = files.iter().map(|(name, file)| row(name, file)).collect();
    let files = files?;
    let count = files.len() as i64;
    let files = Value::List(files);
    let mut integrity = dict! {
        "kind" => "sha256-per-file",
        "source" => "uupdump get.php (sha256) cross-checked against Microsoft FileDigest (sha1)",
        "files_digest" => digest(&files),
    };
    let mut out = dict! {
        "version" => build,
        "uuid" => &*uuid,
        "title" => pick.get("updateTitle").map(Value::to_string).unwrap_or_default(),
        "ring" => ring,
        "arch" => arch,
        "edition" => edition,
        "lang" => lang,
        "source" => source,
        "files" => files,
        "file_count" => count,
        "note" => "download URLs are short-lived signed CDN links; the fetch step requests fresh ones and must match every file to this sha256 list",
    };
    let (fods, apps) = (&cfg["fod_packages"], &cfg["app_packages"]);
    if fods.truthy() || apps.truthy() {
        // The edition's own list lacks the capabilities, inbox apps and frameworks.
        let full = ask(http, &format!("{api}/get.php?id={uuid}&noLinks=1"), 5)?;
        let full = files_of(&full, &format!("(full list) for {uuid}"))?;
        let mut add = |kind: &str, rows: Vec<Value>| {
            let rows = Value::List(rows);
            if let (Value::Dict(out), Value::Dict(integrity)) = (&mut out, &mut integrity) {
                integrity.insert(format!("{kind}_digest"), digest(&rows));
                out.insert(format!("{kind}_files"), rows);
                out.insert(format!("{kind}_source"), format!("{api}/get.php?id={uuid}"));
            }
        };
        if fods.truthy() {
            add("fod", resolve_fod(cfg, &full, &uuid, arch)?);
        }
        if apps.truthy() {
            add("app", resolve_apps(cfg, &full, &uuid)?);
        }
    }
    if let Value::Dict(out) = &mut out {
        out.insert("integrity", integrity);
    }
    Ok(out)
}

/// One file's digests and size. Microsoft's own digest, when published, must agree.
fn row(name: &str, file: &Value) -> Result<Value, ResolveError> {
    let what = format!("UUP file {name}");
    let sha256 = hex("sha256", &file["sha256"], &what)?;
    let sha1 = hex("sha1", &file["sha1"], &what)?;
    let published = Regex::new("<FileDigest>([A-Za-z0-9+/=]+)</FileDigest>")?;
    if let Some(found) = published.captures(&file["debug"].to_string()) {
        let Ok(bytes) = STANDARD.decode(&found[1]) else {
            return refuse(format!("{what}: Microsoft FileDigest is not base64"));
        };
        let theirs: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        if theirs != sha1 {
            return refuse(format!(
                "{what}: published sha1 {sha1} != Microsoft FileDigest {theirs} (tampered)"
            ));
        }
    }
    let Ok(size) = file["size"].to_string().trim().parse::<i64>() else {
        return refuse(format!("{what}: missing size"));
    };
    Ok(dict! {"name" => name, "sha256" => sha256, "sha1" => sha1, "size" => size})
}

fn row_with(name: &str, file: &Value, more: &[(&str, &str)]) -> Result<Value, ResolveError> {
    let mut made = row(name, file)?;
    if let Value::Dict(rows) = &mut made {
        for (key, value) in more {
            rows.insert(*key, *value);
        }
    }
    Ok(made)
}

/// The package of every SSOT capability, then the capability metadata, each under the name it is served as and the
/// repository name (`canonical`) it is staged as.
fn resolve_fod(
    cfg: &Value,
    full: &Files,
    uuid: &str,
    arch: &str,
) -> Result<Vec<Value>, ResolveError> {
    let lower: BTreeMap<_, _> = full.iter().map(|row| (row.0.to_lowercase(), row)).collect();
    let find = |name: &str| lower.get(&name.to_lowercase());
    let packages = cfg["fod_packages"].as_dict();
    let packages: BTreeMap<_, _> = packages
        .iter()
        .flat_map(|rows| rows.items())
        .map(|(capability, package)| (capability, package.text()))
        .collect();
    let mut rows = Vec::new();
    for (capability, package) in packages {
        let canonical = format!("{package}~{FOD_TOKEN}~{arch}~~.cab");
        let served = find(&format!("cabs_{package}-{arch}.cab"))
            .or_else(|| find(&format!("{package}-{arch}.cab")))
            .or_else(|| find(&canonical));
        let Some((name, file)) = served else {
            return refuse(format!("UUP update {uuid} offers no FOD package {package} ({arch}) for capability {capability}"));
        };
        let more = [
            ("capability", &**capability),
            ("canonical", &canonical),
            ("role", "package"),
        ];
        rows.push(row_with(name, file, &more)?);
    }
    let metadata = cfg["fod_metadata"].text();
    let Some((name, file)) = find(metadata) else {
        return refuse(format!("UUP update {uuid} offers no {metadata}"));
    };
    let more = [("canonical", metadata), ("role", "metadata")];
    rows.push(row_with(name, file, &more)?);
    Ok(rows)
}

/// Every file of each SSOT inbox app's group (bundle, stubs, resource packs), then every framework package the update
/// offers. Files are served as IPA_<group>_<file>, and the converter expects exactly those names.
fn resolve_apps(cfg: &Value, full: &Files, uuid: &str) -> Result<Vec<Value>, ResolveError> {
    let mut rows: Vec<Value> = Vec::new();
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    for app in cfg["app_packages"].rows().iter().map(Value::text) {
        let main = Regex::new(&format!(
            r"(?i)^IPA_([A-Za-z0-9.\-]+)_{}\.(msixbundle|appxbundle|msix|appx)$",
            escape(app)
        ))?;
        let groups = full.keys().filter_map(|name| main.captures(name)?.get(1));
        let mut groups: BTreeSet<_> = groups.map(|group| group.as_str()).collect();
        let (Some(group), true) = (groups.pop_first(), groups.is_empty()) else {
            let many = if groups.is_empty() {
                "no"
            } else {
                "more than one"
            };
            return refuse(format!("UUP update {uuid} offers {many} inbox app {app} (IPA_<group>_{app}.msixbundle|appxbundle|msix|appx; windows.xbox.source.apps)"));
        };
        let prefix = format!("ipa_{group}_").to_lowercase();
        for (name, file) in full {
            if name.to_lowercase().starts_with(&prefix) && !seen.contains_key(name) {
                seen.insert(name, rows.len());
                let more = [("role", "app"), ("pfn", app), ("group", group)];
                rows.push(row_with(name, file, &more)?);
            }
        }
    }
    let framework = fancy_regex::Regex::new(&format!("(?i){}", cfg["app_frameworks"].text()))
        .map_err(|e| ResolveError(e.to_string()))?;
    let served = Regex::new(r"^IPA_([A-Za-z0-9.\-]+)_(.+)$")?;
    let mut offered = false;
    for (name, file) in full {
        let Some(parts) = served.captures(name) else {
            continue;
        };
        let matched = framework.is_match(&parts[2]);
        if !matched.map_err(|e| ResolveError(e.to_string()))? {
            continue;
        }
        offered = true;
        match seen.get(name).and_then(|at| rows.get_mut(*at)) {
            // A framework inside a selected app's own group.
            Some(Value::Dict(row)) => {
                row.insert("role", "framework");
                row.remove("pfn");
            }
            _ => {
                let more = [("role", "framework"), ("group", &parts[1])];
                rows.push(row_with(name, file, &more)?);
            }
        }
    }
    if !offered {
        return refuse(format!("UUP update {uuid} offers no framework package matching windows.xbox.source.app_frameworks"));
    }
    // Not \w: here that also takes combining marks and joiners.
    let safe = Regex::new(r"^[\p{L}\p{N}_.\-~]+$")?;
    match rows.iter().find(|row| !safe.is_match(row["name"].text())) {
        Some(row) => refuse(format!(
            "UUP update {uuid}: unsafe inbox app file name {}",
            row["name"].repr()
        )),
        None => Ok(rows),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xbox::{
        resolve::{load_config, Failure, Response},
        testing,
    };
    use sha1::{Digest, Sha1};
    use std::cell::Cell;

    const ID: &str = "11111111-2222-3333-4444-555555555555";
    const SCAN: &str = "fetchupd.php?arch=amd64&ring=Dev";
    const FULL: &[&str] = &[
        "cabs_OpenSSH-Server-Package-amd64.cab",
        "fodmetadata_client.cab",
        "IPA_Store_Ms.Store_8wekyb3d8bbwe.msixbundle",
        "IPA_Store_Stub_x64.msix",
        "IPA_store_Microsoft.VCLibs.x64.14.00.appx",
        "IPA_frameworks_Microsoft.UI.Xaml.x64.2.7.appx",
        "IPA_Paint_Ms.Paint_8wekyb3d8bbwe.msixbundle",
    ];

    /// The `response` of each path, and how often the full list was asked for; an unknown path is a 404.
    struct Fake(BTreeMap<String, Value>, Cell<usize>);
    impl Http for Fake {
        fn request(&self, url: &str, _: &Call) -> Result<Response, Failure> {
            self.1
                .set(self.1.get() + usize::from(url.ends_with("noLinks=1")));
            let answer = self.0.get(url.trim_start_matches("https://u.test/"));
            let body = answer.map(|rows| dict! {"response" => rows}.json().compact(false, true));
            let status = if body.is_some() { 200 } else { 404 };
            Ok(Response::new(status, &[], body.unwrap_or_default()))
        }
    }

    fn file(payload: &str) -> Value {
        let sha1 = Sha1::digest(payload);
        dict! {
            "sha1" => format!("{sha1:x}"),
            "sha256" => sha256_bytes(payload.as_bytes()),
            "size" => payload.len().to_string(),
            "debug" => format!("<FileDigest>{}</FileDigest>", STANDARD.encode(sha1)),
        }
    }
    fn listing<'a>(names: impl IntoIterator<Item = &'a str>) -> Value {
        let files: Value = names.into_iter().map(|name| (name, file(name))).collect();
        dict! {"files" => files}
    }
    fn edition_files(key: &str, value: impl Into<Value>) -> Value {
        let mut esd = file("esd");
        esd.as_dict_mut().unwrap().insert(key, value);
        let cab =
            dict! {"sha1" => &file("cab")["sha1"], "sha256" => &file("cab")["sha256"], "size" => 3};
        dict! {"files" => dict! {"b.esd" => esd, "a.cab" => cab}}
    }
    fn get(rest: &str) -> String {
        format!("get.php?id={ID}&{rest}")
    }

    /// Resolve against one consistent upstream, with one answer replaced.
    fn resolve(path: &str, answer: Value) -> Result<Value, String> {
        let update = |id: &str, title: &str, build: &str| dict! {"updateId" => id, "updateTitle" => title, "foundBuild" => build};
        let mut arm = update(&"3".repeat(36), "arm", "29999.1");
        arm.as_dict_mut().unwrap().insert("arch", "arm64");
        let updates = vec![
            update(&"0".repeat(36), "Windows Server", "99999.1"),
            update(&"1".repeat(36), "old", "9683.9000"),
            update(ID, "Windows 11", "29683.1000"),
            update(&"2".repeat(36), "same, later", "29683.1000"),
            arm,
        ];
        let mut routes = BTreeMap::from([
            (SCAN.to_owned(), dict! {"updateArray" => updates}),
            (
                format!("listlangs.php?id={ID}"),
                dict! {"langList" => vec!["de-de", "en-US"]},
            ),
            (
                format!("listeditions.php?id={ID}&lang=en-us"),
                dict! {"editionList" => vec!["CORE", "PROFESSIONAL"]},
            ),
            (
                get("lang=en-us&edition=professional"),
                edition_files("size", "3"),
            ),
            (get("noLinks=1"), listing(FULL.iter().copied())),
        ]);
        routes.insert(path.to_owned(), answer);
        let cfg = dict! {
            "uupdump_api" => "https://u.test/", "uup_arch" => "amd64", "uup_ring" => "Dev",
            "uup_edition" => "Professional", "uup_lang" => "en-US",
            "fod_packages" => dict! {"OpenSSH.Server" => "OpenSSH-Server-Package"},
            "fod_metadata" => "FoDMetadata_Client.cab",
            "app_packages" => vec!["Ms.Store_8wekyb3d8bbwe"],
            "app_frameworks" => r"^Microsoft\.(VCLibs|UI\.Xaml)\.",
        };
        let http = Fake(routes, Cell::default());
        let got = resolve_uup(&cfg, &http).map_err(|e| e.0);
        assert!(http.1.get() <= 1, "capabilities and apps share one list");
        got
    }

    #[test]
    fn the_whole_record_matches_python() {
        let got = resolve("unused", Value::Null).unwrap();
        assert_eq!(got["uuid"].text(), ID);
        let roles = got["app_files"].rows().iter();
        let roles: Vec<_> = roles
            .map(|row| (row["role"].text(), row["group"].text()))
            .collect();
        let framework = "framework";
        assert_eq!(
            roles,
            [
                ("app", "Store"),
                ("app", "Store"),
                (framework, "Store"),
                (framework, "frameworks")
            ]
        );
        // sha256 of the Python's record for the same answers, as sorted compact JSON
        assert_eq!(
            digest(&got),
            "e30274dc2834cc450b65b263fbbb84c8ee81500253cf63faaf4e522308c44828"
        );
    }

    #[test]
    fn unverifiable_or_missing_files_are_refused() {
        let edition = get("lang=en-us&edition=professional");
        let full = get("noLinks=1");
        let without =
            |gone: &str| listing(FULL.iter().copied().filter(|name| !name.contains(gone)));
        let with = |more: &'static str| listing(FULL.iter().copied().chain([more]));
        let cases = [
            (&*edition, edition_files("debug", "<FileDigest>AAAA</FileDigest>"), "UUP file b.esd: published sha1 cb4fc4206a10eb1e63aafc82ae0f03e5296591d4 != Microsoft FileDigest 000000 (tampered)"),
            (&edition, edition_files("debug", "<FileDigest>AAA</FileDigest>"), "UUP file b.esd: Microsoft FileDigest is not base64"),
            (&edition, edition_files("size", Value::Null), "UUP file b.esd: missing size"),
            (&edition, edition_files("sha256", "zz"), "UUP file b.esd: upstream sha256 is missing or malformed ('zz'); refusing unverifiable input"),
            (&edition, dict! {"files" => Vec::<Value>::new()}, "UUP get.php for 29683.1000 professional/en-us returned no file list (None)"),
            (SCAN, dict! {"error" => "WU"}, "UUP fetchupd (Dev/amd64): WU"),
            (SCAN, dict! {"updateArray" => Vec::<Value>::new()}, "UUP fetchupd returned no Dev/amd64 client build"),
            (SCAN, dict! {"updateId" => "x", "foundBuild" => "1"}, "UUP returned a malformed update id 'x'"),
            (&format!("listlangs.php?id={ID}"), dict! {"langList" => vec!["de-de"]}, "UUP build 29683.1000: language 'en-us' not available (1 langs)"),
            (&format!("listeditions.php?id={ID}&lang=en-us"), dict! {"editionList" => vec!["CORE"]}, "UUP build 29683.1000: edition 'professional' not available for en-us (core)"),
            (&full, dict! {"error" => "EMPTY"}, &format!("UUP get.php (full list) for {ID} returned no file list (EMPTY)")),
            (&full, without("OpenSSH"), &format!("UUP update {ID} offers no FOD package OpenSSH-Server-Package (amd64) for capability OpenSSH.Server")),
            (&full, without("fodmeta"), &format!("UUP update {ID} offers no FoDMetadata_Client.cab")),
            (&full, without("Ms.Store"), &format!("UUP update {ID} offers no inbox app Ms.Store_8wekyb3d8bbwe (IPA_<group>_Ms.Store_8wekyb3d8bbwe.msixbundle|appxbundle|msix|appx; windows.xbox.source.apps)")),
            (&full, with("IPA_Other_ms.store_8wekyb3d8bbwe.appx"), &format!("UUP update {ID} offers more than one inbox app Ms.Store_8wekyb3d8bbwe (IPA_<group>_Ms.Store_8wekyb3d8bbwe.msixbundle|appxbundle|msix|appx; windows.xbox.source.apps)")),
            (&full, without("Microsoft."), &format!("UUP update {ID} offers no framework package matching windows.xbox.source.app_frameworks")),
            (&full, with("IPA_Store_evil $.appx"), &format!("UUP update {ID}: unsafe inbox app file name 'IPA_Store_evil $.appx'")),
            (&full, with("IPA_Store_e\u{301}.appx"), &format!("UUP update {ID}: unsafe inbox app file name 'IPA_Store_e\u{301}.appx'")),
        ];
        for (path, answer, why) in cases {
            assert_eq!(resolve(path, answer).unwrap_err(), why);
        }
    }

    #[test]
    fn the_settings_apps_come_with_every_framework() {
        let (merged, doc) = testing::live();
        let cfg = load_config(&merged, "mios-xbox").unwrap();
        let apps = &doc["spec"]["source"]["apps"];
        assert_eq!(cfg["app_packages"], *apps);
        let mut want = Vec::new();
        for app in apps.rows().iter().map(Value::text) {
            let group = format!("G{}", app.split('_').next().unwrap().replace('.', ""));
            for file in [
                &format!("{app}.msixbundle"),
                "AppxMetadata_Stub_x64_stub.msix",
                "App_1.0.0.0_language-de.msix",
            ] {
                let name = format!("IPA_{group}_{file}");
                want.push((name, "app", app, group.clone()));
            }
        }
        // In a selected group, in the group of an app that is not selected, and in none.
        let first = want[0].3.clone();
        for (group, file) in [
            (&*first, "Microsoft.VCLibs.x64.14.00.appx"),
            ("Paint", "Microsoft.WindowsAppRuntime.x64.1.8.appx"),
            ("frameworks", "Microsoft.UI.Xaml.x64.2.7.appx"),
        ] {
            let name = format!("IPA_{group}_{file}");
            want.push((name, "framework", "", group.into()));
        }
        let unwanted = [
            "IPA_Paint_Microsoft.Paint_8wekyb3d8bbwe.msixbundle",
            "MetadataESD_professional_en-us.esd",
        ];
        let full = listing(want.iter().map(|row| &*row.0).chain(unwanted));
        let full = files_of(&full, "").unwrap();
        let rows = resolve_apps(&cfg, &full, ID).unwrap();
        let mut got: Vec<_> = rows
            .iter()
            .map(|row| {
                let name = row["name"].text();
                assert_eq!(row["sha256"], full[name]["sha256"]);
                let group = row["group"].to_string();
                (
                    name.to_owned(),
                    row["role"].text(),
                    row["pfn"].text(),
                    group,
                )
            })
            .collect();
        got.sort();
        want.sort();
        assert_eq!(got, want);
    }
}
