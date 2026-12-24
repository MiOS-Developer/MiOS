// AI-hint: Fixtures shared by the MiOS-Xbox module tests: the live settings rendered with the fixture identity, build inputs, a rendered bundle, an offline image and guest answers.
// AI-related: tests/fixtures/mios-xbox/fixture-identity.toml, tools/native/mios-install/src/xbox/spec.rs, tools/native/mios-install/src/xbox/items.rs
#![allow(dead_code)] // Until every Python test has moved; then drop this line and what is still unused.
use super::{
    answer::{PKT, SETUP_SCRIPT},
    base::{self, sha256_bytes, sha256_file, shell_file_bytes, vendored_member},
    conform, coverage,
    identity::{oem_logo_bmp, rgb, solid_bmp},
    image::collect_image,
    items::{
        canon_type, canon_value, items_from_spec, spec_policy, Finding, TS_POLICIES, TS_POLICY_KEY,
    },
    observe::collect_rendered,
    probe,
    spec::{self, guest_projection},
    stage,
    value::{Trace, Value},
};
use crate::dict;
use base64::{engine::general_purpose::STANDARD, Engine};
use mios_runtime::support::{self, Outcome};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, Weak},
};
use tempfile::TempDir;
use zip::{write::SimpleFileOptions, ZipWriter};

// ---- the checkout, its settings and small edits ----

/// The settings layers of every rendered document, below the checkout.
pub(crate) const LAYERS: [&str; 2] = [
    "usr/share/mios/mios.toml",
    "tests/fixtures/mios-xbox/fixture-identity.toml",
];

/// The checkout's root.
pub(crate) fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// The repository's own settings with the fixture identity, then the TOML text `extra` on top.
pub(crate) fn merged(extra: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = LAYERS.map(|layer| repo().join(layer)).to_vec();
    layers.push(put(dir.path(), "top.toml", extra));
    base::load_merged(Some(&layers)).unwrap()
}

/// `merged` rendered with an empty home, so that no real SSH key is read.
pub(crate) fn render(merged: &Value, trace: Option<&Trace>) -> Outcome<Value> {
    let home = tempfile::tempdir()?;
    let layers = LAYERS.map(PathBuf::from);
    spec::render(merged, &layers, &repo(), home.path(), trace)
}

/// The merged settings and the document they render to, made once per process.
pub(crate) fn live() -> (Value, Value) {
    static LIVE: LazyLock<(Value, Value)> = LazyLock::new(|| {
        let merged = merged("");
        let doc = render(&merged, None).unwrap();
        (merged, doc)
    });
    LIVE.clone()
}

/// Settings text that declares every key the image does not read yet, so that the settings with it pass the coverage
/// gate. tests/test-mios-spec-coverage.sh checks the settings without it.
pub(crate) fn declared() -> String {
    static DECLARED: LazyLock<String> = LazyLock::new(|| {
        let (_, bad) = coverage::check(&live().0, &[], &repo(), None).unwrap();
        let named = |prefix: &str, end: &str, set: &str| -> String {
            let keys = bad
                .iter()
                .filter_map(|why| why.strip_prefix(prefix)?.split_once(end));
            keys.map(|(key, _)| format!("\"{key}\" = {set}\n"))
                .collect()
        };
        let sections = named("spec section [", "] has no ", "{ images = \"all\" }");
        let keys = named("mios-xbox: ", " applies to ", "\"declared for this test\"");
        format!("[spec.coverage.sections]\n{sections}[spec.coverage.pending.mios-xbox]\n{keys}")
    });
    DECLARED.clone()
}

/// The recorded spec; its values do not follow the settings.
pub(crate) fn fixture_spec() -> Value {
    let path = repo().join("tests/fixtures/mios-xbox/xbox-spec.fixture.json");
    Value::parse_json(&fs::read_to_string(path).unwrap()).unwrap()
}

/// The recorded answer of a guest: `conforming` or `legacy`.
pub(crate) fn recorded(name: &str) -> Value {
    let name = format!("tests/fixtures/mios-xbox/probe-{name}.recorded.json");
    Value::parse_json(&fs::read_to_string(repo().join(name)).unwrap()).unwrap()
}

/// The value at a dotted path of `doc`, to be changed.
pub(crate) fn at_mut<'a>(doc: &'a mut Value, path: &str) -> &'a mut Value {
    path.split('.').fold(doc, |node, key| match node {
        Value::List(rows) => &mut rows[key.parse::<usize>().unwrap()],
        node => node.as_dict_mut().unwrap().get_mut(key).unwrap(),
    })
}

/// Sets the key at a dotted path, which may be new in its table.
pub(crate) fn set(doc: &mut Value, path: &str, value: impl Into<Value>) {
    let (node, key) = match path.rsplit_once('.') {
        Some((above, key)) => (at_mut(doc, above), key),
        None => (doc, path),
    };
    node.as_dict_mut().unwrap().insert(key, value);
}

/// The item called `id`.
pub(crate) fn item_mut<'a>(items: &'a mut [Value], id: &str) -> &'a mut Value {
    let found = items.iter_mut().find(|item| item["id"].text() == id);
    found.unwrap_or_else(|| panic!("no item {id}"))
}

pub(crate) fn put(root: &Path, rel: &str, data: impl AsRef<[u8]>) -> PathBuf {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, data).unwrap();
    path
}

/// Replaces text in a file, UTF-16 as it is; each text must be there.
pub(crate) fn edit(root: &Path, rel: &str, edits: &[(&str, &str)]) {
    let path = root.join(rel);
    let mut text = read_utf(&path);
    let utf16 = fs::read(&path).unwrap().starts_with(b"\xff\xfe");
    for (from, to) in edits {
        assert!(text.contains(from), "{rel} has no {from}");
        text = text.replace(from, to);
    }
    let data = match utf16 {
        true => {
            let units = text.encode_utf16().flat_map(u16::to_le_bytes);
            b"\xff\xfe".iter().copied().chain(units).collect()
        }
        false => text.into_bytes(),
    };
    fs::write(path, data).unwrap();
}

/// A file as text: UTF-16 with its mark, else UTF-8.
pub(crate) fn read_utf(path: &Path) -> String {
    let data = fs::read(path).unwrap();
    let Some(units) = data.strip_prefix(b"\xff\xfe") else {
        return String::from_utf8(data).unwrap();
    };
    let (units, _) = units.as_chunks();
    let units: Vec<_> = units.iter().map(|unit| u16::from_le_bytes(*unit)).collect();
    String::from_utf16(&units).unwrap()
}

pub(crate) fn put_json(root: &Path, rel: &str, data: &Value) -> PathBuf {
    put(root, rel, data.json().pretty(2, false, true))
}

pub(crate) fn put_zip(
    root: &Path,
    rel: &str,
    rows: &[(impl AsRef<str>, impl AsRef<[u8]>)],
) -> PathBuf {
    let path = put(root, rel, "");
    let mut zip = ZipWriter::new(fs::File::create(&path).unwrap());
    for (name, data) in rows {
        zip.start_file(name.as_ref(), SimpleFileOptions::default())
            .unwrap();
        zip.write_all(data.as_ref()).unwrap();
    }
    zip.finish().unwrap();
    path
}

/// The rendered setup stage of a payload with `\n` line ends, and its steps in order: (name, device or "", body).
pub(crate) fn setup_stage(payload: &Path) -> (String, Vec<(String, String, String)>) {
    let path = payload.join("Windows/Setup/Scripts").join(SETUP_SCRIPT);
    let text = fs::read_to_string(path).unwrap().replace("\r\n", "\n");
    let step = r"(?ms)^Invoke-MiOS(?:Guest)?Step '([^']+)'(?: '([^']+)')? \{\n(.*?)^\}";
    let steps = regex::Regex::new(step).unwrap();
    let part = |found: &regex::Captures, at| found.get(at).map_or("", |m| m.as_str()).to_owned();
    let steps = steps.captures_iter(&text);
    let steps = steps.map(|found| (part(&found, 1), part(&found, 2), part(&found, 3)));
    let steps = steps.collect();
    (text, steps)
}

/// Whether the programs a test needs are here. The test must return when not; this says so past the output capture.
pub(crate) fn have(tools: &[&str]) -> bool {
    let missing = |tool: &&&str| {
        let argv: &[&str] = match **tool {
            "hivexregedit" => &["perl", "-MWin::Hivex", "-e", "1"],
            tool => &[tool, "--version"],
        };
        !support::run(argv, None, None).is_ok_and(|done| done.code == 0)
    };
    let missing: Vec<_> = tools.iter().filter(missing).copied().collect();
    if !missing.is_empty() {
        let test = std::thread::current().name().unwrap_or("?").to_owned();
        let why = format!("UNRUN {test}: not installed: {}\n", missing.join(", "));
        std::io::stderr().write_all(why.as_bytes()).unwrap();
    }
    missing.is_empty()
}

/// What an image test needs; the gate also runs the GPU step's own PowerShell.
pub(crate) const IMAGE_TOOLS: &[&str] = &["wimlib-imagex", "hivexregedit", "pwsh"];

/// What `main` returns and prints. A test cannot see its own output, so a child runs `test`, the caller, again; there
/// this call does not return.
pub(crate) fn program(test: &str, main: fn(&[String]) -> i32, args: &[&str]) -> (i32, String) {
    const CHILD: &str = "XBOX_TEST_PROGRAM";
    if let Ok(args) = std::env::var(CHILD) {
        let args: Vec<_> = args.lines().map(str::to_owned).collect();
        std::process::exit(main(&args));
    }
    let done = std::process::Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture"])
        .env(CHILD, args.join("\n"))
        .output()
        .unwrap();
    let said = [done.stdout, done.stderr].concat();
    (
        done.status.code().unwrap(),
        String::from_utf8(said).unwrap(),
    )
}

/// Fails unless PowerShell can parse the script.
pub(crate) fn assert_parses(script: &Path) {
    if !have(&["pwsh"]) {
        return;
    }
    let parse = format!(
        "$e = $null; [void][System.Management.Automation.Language.Parser]::ParseFile({}, [ref]$null, [ref]$e); \
         $e | ForEach-Object {{ \"$($_.Message) @$($_.Extent.StartLineNumber)\" }}; exit [int]($e.Count -gt 0)",
        base::psq(script.display())
    );
    let argv = ["pwsh", "-NoProfile", "-NonInteractive", "-Command", &parse];
    let done = support::run(&argv, None, None).unwrap();
    assert_eq!(done.code, 0, "{}", String::from_utf8_lossy(&done.stdout));
}

fn tool(argv: &[&str], input: Option<&[u8]>) {
    let done = support::run(argv, input, None).unwrap();
    let said = String::from_utf8_lossy(&done.stderr);
    assert_eq!(done.code, 0, "{}: {said}", argv[0]);
}

/// What a script prints in PowerShell 7; it must succeed.
pub(crate) fn pwsh(dir: &Path, script: &str) -> String {
    let path = put(dir, "run.ps1", format!("\u{feff}{script}"));
    let argv = "pwsh -NoProfile -NonInteractive -ExecutionPolicy Bypass -File".split(' ');
    let argv: Vec<_> = argv.chain([path.to_str().unwrap()]).collect();
    let done = support::run(&argv, None, None).unwrap();
    let said = [done.stdout, done.stderr].map(|out| String::from_utf8(out).unwrap());
    assert_eq!(done.code, 0, "{}", said.join("\n"));
    said[0].clone()
}

// ---- build inputs, as the fetch step records them ----

fn fetched(path: &Path, version: &str) -> Value {
    let name = path.file_name().unwrap().to_string_lossy();
    dict! {
        "path" => path.to_string_lossy().into_owned(), "sha256" => sha256_file(path).unwrap(),
        "signer" => "", "anchor" => "fixture", "version" => version,
        "url" => format!("https://example.invalid/{name}"),
    }
}

/// A cursor build whose install.inf states the cursor settings of `doc`.
pub(crate) fn cursor_inputs(dir: &Path, doc: &Value) -> Value {
    let cursor = &doc["identity"]["cursor"];
    let files: Vec<_> = cursor["scheme_files"]
        .rows()
        .iter()
        .map(Value::text)
        .collect();
    let var = |file: &str| {
        let at = files.iter().position(|known| *known == file).unwrap();
        format!(r"%10%\%CUR_DIR%\%f{at}%")
    };
    let scheme: Vec<_> = files.iter().map(|file| var(file)).collect();
    let mut inf = format!(
        "[Version]\nsignature=\"$CHICAGO$\"\n\n[Scheme.Reg]\n\
         HKCU,\"Control Panel\\Cursors\\Schemes\",\"%SCHEME_NAME%\",,\"{}\"\n\n\
         [Wreg]\nHKCU,\"Control Panel\\Cursors\",,0x00020000,\"%SCHEME_NAME%\"\n",
        scheme.join(",")
    );
    for (role, file) in cursor["roles"].as_dict().unwrap().items() {
        let file = var(file.text());
        inf += &format!("HKCU,\"Control Panel\\Cursors\",{role},0x00020000,\"{file}\"\n");
    }
    let (at, name) = (&cursor["install_dir"], &cursor["scheme_name"]);
    inf += &format!("\n[Strings]\nCUR_DIR = \"{at}\"\nSCHEME_NAME = \"{name}\"\n");
    for (at, file) in files.iter().enumerate() {
        inf += &format!("f{at} = \"{file}\"\n");
    }
    let folder = &cursor["variant_dir"];
    let mut rows = vec![(format!("{folder}/install.inf"), inf.replace('\n', "\r\n"))];
    rows.extend(
        files
            .iter()
            .map(|file| (format!("{folder}/{file}"), format!("fixture cursor {file}"))),
    );
    let mut row = fetched(&put_zip(dir, "fixture-cursor-windows.zip", &rows), "0.0.0");
    let (repo, asset) = (&cursor["repo"], &cursor["asset"]);
    let url = format!("https://github.com/{repo}/releases/download/v0.0.0/{asset}");
    set(&mut row, "url", url);
    set(&mut row, "tag", "v0.0.0");
    set(&mut row, "asset", asset);
    set(&mut row, "integrity", "sha256");
    dict! {"cursor_archive" => row}
}

/// The prompt program and the system-information archive of the Windows shell.
pub(crate) fn shell_inputs(dir: &Path) -> Value {
    let prompt = put(dir, "posh-windows-amd64.exe", "fixture oh-my-posh");
    let rows = [
        ("fastfetch.exe", "fixture fastfetch"),
        ("presets/examples/1.jsonc", "{}"),
    ];
    let info = put_zip(dir, "fastfetch-windows-amd64.zip", &rows);
    dict! {"oh_my_posh" => fetched(&prompt, "fixture"), "fastfetch" => fetched(&info, "fixture")}
}

/// The Portal's Windows package: manifest.json and app/. Returns its directory.
pub(crate) fn portal_pack(dir: &Path) -> PathBuf {
    let pack = dir.join("portal-pack");
    let icon = "browser/chrome/icons/default/main-window.ico";
    let files = [
        ("firefox.exe", "fixture portal exe"),
        ("browser/application.ini", "[App]\nName=MiOS Portal\n"),
        (icon, "fixture icon"),
    ];
    let files = files.map(|(rel, data)| {
        let path = put(&pack.join("app"), rel, data);
        (rel, sha256_file(&path).unwrap())
    });
    let install = r"%LOCALAPPDATA%\Programs\MiOS Portal";
    let profile = r"%APPDATA%\MiOS Portal\Profile";
    let ini = format!(r"{install}\browser\application.ini");
    let manifest = dict! {
        "executable" => "firefox.exe", "app_dir" => "app", "files" => files.into_iter().collect::<Value>(),
        "windows" => dict! {
            "install_dir" => install, "profile_dir" => profile, "icon" => icon,
            "arguments" => vec!["-app", &ini, "-profile", profile],
        },
    };
    put_json(&pack, "manifest.json", &manifest);
    pack
}

/// Stand-ins for every verified input of the payload; the native programs are in `dir`/native.
pub(crate) fn build_inputs(dir: &Path, doc: &Value) -> Value {
    let x = &doc["spec"];
    let mut native = Vec::new();
    for shipped in x["components"]["ship"].rows() {
        if shipped["kind"].text() == "native" {
            let name = shipped["source"].text().split_once(':').unwrap().1;
            let name = format!("{name}.exe");
            let data = format!("fixture native {name}");
            put(dir, &format!("native/{name}"), &data);
            let sha = sha256_bytes(data.as_bytes());
            native.push(dict! {"name" => name, "sha256" => sha, "bytes" => data.len() as i64});
        }
    }
    put_json(dir, "native/manifest.json", &native.into());
    let installers = [
        ("virtio_guest_tools", "virtio-win-gt-x64.msi"),
        ("spice_vdagent", "spice-vdagent-x64.msi"),
        ("qemu_ga", "qemu-ga-x86_64.msi"),
        ("winfsp", "winfsp-9.9.99999.msi"),
        ("webview2", "MicrosoftEdgeWebView2RuntimeInstallerX64.exe"),
        ("looking_glass_host", "looking-glass-host.zip"),
        ("looking_glass_idd", "looking-glass-idd.zip"),
        ("pwsh", "PowerShell-7.99.0-win-x64.msi"),
    ];
    let installers = installers.map(|(role, name)| {
        let path = put(dir, &format!("dl/{name}"), format!("fixture {role}"));
        let mut row = fetched(&path, "fixture");
        set(&mut row, "signer", "Fixture Signer");
        (role, row)
    });
    let virtio = &x["drivers"]["virtio_win"];
    for inf in virtio["inf"].rows() {
        let (os, arch) = (&virtio["os_dir"], &virtio["arch"]);
        let path = format!("drivers/{inf}/{os}/{arch}/{inf}.inf");
        put(
            dir,
            &path,
            virtio_inf(inf.text(), "System", "Red Hat, Inc."),
        );
    }
    let (features, arch) = (&x["features"], &x["source"]["arch"]);
    for cap in features["capabilities_add"].rows() {
        let package = &features["capability_fod"][cap.text()]["package"];
        let cab = format!("fod/{package}~{PKT}~{arch}~~.cab");
        put(dir, &cab, format!("fixture fod {cap}"));
    }
    let metadata = format!("fod/{}", features["fod_metadata"]);
    put(dir, &metadata, "fixture fod metadata");
    let at = |rel: &str| dir.join(rel).to_string_lossy().into_owned();
    dict! {
        "installers" => installers.into_iter().collect::<Value>(),
        "drivers_dir" => at("drivers"), "fod_dir" => at("fod"),
        "identity" => cursor_inputs(&dir.join("identity"), doc),
        "shell" => shell_inputs(&dir.join("shell")),
        "portal_pack_dir" => portal_pack(dir).to_string_lossy().into_owned(),
    }
}

/// A tree with every component source and Start asset that `doc` names, in bytes that never change.
pub(crate) fn fixture_root(dir: &Path, doc: &Value) -> PathBuf {
    let root = dir.join("root");
    probe::fixture_tree(&root, &doc["spec"]).unwrap();
    root
}

// ---- a rendered bundle ----

/// The registry value of an item; one with `kv_field` owns a field of a `k=v;` text.
fn reg_value(item: &Value) -> Value {
    match &item["kv_field"] {
        Value::Null => item["value"].clone(),
        field => format!("{field}={};", item["value"]).into(),
    }
}

/// The `reg add` command that sets an item below `prefix`.
pub(crate) fn reg_add_line(prefix: &str, item: &Value) -> String {
    let kind = canon_type(item["type"].text());
    let data = match kind.as_str() {
        "dword" | "qword" => canon_value(&kind, &item["value"]).to_string(),
        _ => format!("\"{}\"", reg_value(item).to_string().replace('"', "\\\"")),
    };
    let (path, name) = (&item["path"], &item["name"]);
    let kind = kind.to_uppercase();
    format!("reg add \"{prefix}\\{path}\" /v \"{name}\" /t REG_{kind} /d {data} /f")
}

/// The items as .reg text with full keys; for a hive file (`offline`) the keys start at the hive's root.
pub(crate) fn reg_file(items: &[&Value], offline: bool) -> String {
    let mut keys: BTreeMap<(String, String), String> = BTreeMap::new();
    let quote = |text: &str| format!("\"{}\"", text.replace('\\', r"\\").replace('"', "\\\""));
    for item in items {
        let (path, scope) = (item["path"].text(), item["scope"].text());
        let key = match (offline, scope) {
            (true, "system") => match path.split_once('\\') {
                Some((set, rest)) if set.eq_ignore_ascii_case("CurrentControlSet") => {
                    format!(r"\ControlSet001\{rest}")
                }
                _ => format!(r"\{path}"),
            },
            (true, _) => format!(r"\{path}"),
            (_, "user") => format!(r"HKEY_USERS\.DEFAULT\{path}"),
            _ => format!(r"HKEY_LOCAL_MACHINE\{}\{path}", scope.to_uppercase()),
        };
        let kind = canon_type(item["type"].text());
        let data = match kind.as_str() {
            "dword" => {
                let number = canon_value(&kind, &item["value"]).as_int().unwrap();
                format!("dword:{:08x}", number as u32)
            }
            "binary" => {
                let hex = canon_value(&kind, &item["value"]).to_string();
                let bytes = hex.as_bytes().chunks(2).map(String::from_utf8_lossy);
                format!("hex:{}", bytes.collect::<Vec<_>>().join(","))
            }
            _ => quote(&reg_value(item).to_string()),
        };
        let line = format!("{}={data}\r\n", quote(item["name"].text()));
        *keys.entry((key.to_lowercase(), key)).or_default() += &line;
    }
    let mut out = String::from("Windows Registry Editor Version 5.00\r\n\r\n");
    for ((_, key), lines) in keys {
        out += &format!("[{key}]\r\n{lines}\r\n");
    }
    out
}

/// An answer file with the accounts of `doc` and `script` as its specialize script. AutoLogon is the desktop
/// account's unless `autologon` names another.
pub(crate) fn answer_file(doc: &Value, script: &str, autologon: Option<&str>) -> String {
    let utf16 = |text: &str| {
        let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        STANDARD.encode(bytes)
    };
    let password = |account: &Value, tag: &str| {
        let value = utf16(&format!("{}{tag}", account["password"].text()));
        format!("<{tag}><Value>{value}</Value><PlainText>false</PlainText></{tag}>")
    };
    let users = &doc["users"];
    let account = |account: &Value| {
        let group = account["groups"].rows().first();
        let group = group.map_or("Administrators", Value::text);
        let (name, password) = (&account["name"], password(account, "Password"));
        format!("\n<LocalAccount wcm:action=\"add\"><Name>{name}</Name><Group>{group}</Group>{password}</LocalAccount>")
    };
    let (desktop, admin) = (&users["desktop"], &users["admin"]);
    let accounts = [desktop, admin].map(|user| match user.truthy() {
        true => account(user),
        false => String::new(),
    });
    let theme = &doc["identity"]["theme"];
    let theme = match theme.truthy() {
        true => format!(
            "\n<Themes><DesktopBackground>{}</DesktopBackground><ThemeName>{}</ThemeName>\
             <UWPAppsUseLightTheme>{}</UWPAppsUseLightTheme><WindowColor>{}</WindowColor></Themes>",
            theme["background"]["unattend"],
            theme["name"],
            theme["uwp_apps_use_light_theme"].truthy(),
            theme["window_color"]
        ),
        false => String::new(),
    };
    let shell = format!("<component name=\"Microsoft-Windows-Shell-Setup\" processorArchitecture=\"amd64\" publicKeyToken=\"{PKT}\" language=\"neutral\" versionScope=\"nonSxS\">");
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
<settings pass="specialize">{shell}<ComputerName>{}</ComputerName></component></settings>
<settings pass="oobeSystem">{shell}{theme}
<UserAccounts>{}
<LocalAccounts>{}
</LocalAccounts></UserAccounts>
<AutoLogon><Username>{}</Username><Enabled>true</Enabled><LogonCount>9999999</LogonCount>{}</AutoLogon>
</component></settings>
<Extensions xmlns="urn:mios:unattend"><SpecializeScript>{}</SpecializeScript></Extensions>
</unattend>
"#,
        users["computer_name"],
        password(&users["builtin_administrator"], "AdministratorPassword"),
        accounts.concat(),
        autologon.unwrap_or(desktop["name"].text()),
        password(desktop, "Password"),
        utf16(script),
    )
}

pub(crate) fn virtio_inf(base: &str, class: &str, provider: &str) -> String {
    format!("; {base}.inf (fixture)\n[Version]\nSignature=\"$WINDOWS NT$\"\nClass={class}\nProvider=%VENDOR%\n\n[Strings]\nVENDOR=\"{provider}\"\n")
}

/// The bytes the build ships for a component or file item: real ones where the spec pins their hash.
fn component(item: &Value, doc: &Value, root: &Path) -> Vec<u8> {
    let id = item["id"].text();
    let from = |rel: &str| match root.join(rel).is_file() {
        true => root.to_owned(),
        false => repo(),
    };
    let read = |rel: &str| fs::read(from(rel).join(rel)).unwrap();
    let named = |rows: &Value, key: &str, name: &str| {
        let found = rows.rows().iter().find(|row| row[key].text() == name);
        found
            .unwrap_or_else(|| panic!("no source for {id}"))
            .clone()
    };
    let identity = &doc["identity"];
    let colour = |value: &Value| rgb(value.text(), "fixture").unwrap();
    let px = |of: &Value| of["px"].as_int().unwrap() as usize;
    let (part, name) = id.split_once('.').unwrap();
    match (part, name) {
        ("identity", "theme.background") => {
            let of = &identity["theme"]["background"];
            solid_bmp(colour(&of["color"]), px(of))
        }
        ("identity", "oem_logo") => {
            let of = &identity["oem_logo"];
            oem_logo_bmp(
                &read(of["source"].text()),
                px(of),
                colour(&of["background"]),
            )
            .unwrap()
        }
        ("identity", name) if name.starts_with("font.") => {
            let font = &identity["font"];
            let file = named(&font["files"], "file", &name["font.".len()..]);
            let archive = font["archive"].text();
            let archive = vendored_member(&from(archive), archive).unwrap();
            let mut zip = stage::open_zip(&archive).unwrap();
            let data = stage::member(&mut zip, file["member"].text());
            data.unwrap().unwrap()
        }
        ("shell", name) if item["kind"].text() == "file_hash" => {
            let file = named(&doc["shell"]["files"], "name", name);
            shell_file_bytes(&file, &from(file["source"].text())).unwrap()
        }
        ("portal_home", name) => read(doc["portal_home"][name].text()),
        ("gpu", "script") => read(doc["spec"]["drivers"]["gpu_step"].text()),
        ("components", name) => {
            let shipped = named(&doc["spec"]["components"]["ship"], "name", name);
            match shipped["kind"].text() {
                "native" => b"MZ fixture native component\n".to_vec(),
                _ => read(shipped["source"].text()),
            }
        }
        // Only its presence counts.
        _ => format!("fixture {id}\n").into_bytes(),
    }
}

/// A bundle in `out` that sets every item, with the Start layout of build family `branch`.
pub(crate) fn render_bundle(out: &Path, doc: &Value, items: &[Value], root: &Path, branch: &str) {
    let of = |keep: &dyn Fn(&str, bool) -> bool| -> Vec<&Value> {
        let kept = items.iter().filter(|item| {
            let own = !item["owner"].text().starts_with("debloat.");
            let set = item["kind"].text() == "reg" && !item["absent"].truthy();
            set && keep(item["scope"].text(), own)
        });
        kept.collect()
    };
    let mut script = vec![r"reg load HKU\MiOSDefault C:\Users\Default\NTUSER.DAT".to_owned()];
    let user = of(&|scope, _| scope == "user");
    script.extend(
        user.iter()
            .map(|item| reg_add_line(r"HKU\MiOSDefault", item)),
    );
    script.push(r"reg unload HKU\MiOSDefault".into());
    let script: Vec<_> = script
        .iter()
        .map(|line| format!("& cmd.exe /d /c '{line}'"))
        .collect();
    put(
        out,
        "autounattend.xml",
        answer_file(doc, &script.join("\r\n"), None),
    );

    let machine = of(&|scope, own| scope != "user" && own);
    let mut lines = vec!["@echo off".to_owned()];
    lines.extend(machine.iter().map(|item| {
        let hive = item["scope"].text().to_uppercase();
        reg_add_line(&format!(r"HKLM\{hive}"), item)
    }));
    lines.push("reg import \"%~dp0mios-debloat.reg\"".into());
    let scripts = out.join("payload/Windows/Setup/Scripts");
    let payload = out.join("payload");
    for item in items {
        let (name, path, task) = (&item["name"], &item["path"], &item["task"]);
        let state = item["state"].text();
        match item["kind"].text() {
            "feature" if state == "enabled" => lines.push(format!(
                "dism /online /enable-feature /featurename:{name} /all /norestart"
            )),
            "feature" if state == "disabled" => lines.push(format!(
                "dism /online /disable-feature /featurename:{name} /norestart"
            )),
            "capability" => lines.push(format!(
                "dism /online /add-capability /capabilityname:{name}~~~~0.0.1.0"
            )),
            "guest_tool" if item["installer"].truthy() => {
                let file = item["installer"].text();
                lines.push(match file.contains('*') {
                    true => {
                        format!("for %%f in (\"%~dp0{file}\") do msiexec /i \"%%f\" /qn /norestart")
                    }
                    false => format!("start \"\" /wait \"%~dp0{file}\" /quiet /norestart"),
                });
                put(
                    &scripts,
                    &file.replace('*', "fixture"),
                    "fixture installer\n",
                );
            }
            "rid500" => lines.push("net user Administrator /active:no".into()),
            "driver" => {
                let inf = item["inf"].text();
                let text = virtio_inf(inf, "SCSIAdapter", "Red Hat, Inc.");
                put(out, &format!("drivers/{inf}/{inf}.inf"), text);
            }
            "component" | "file_hash" => {
                if task.truthy() {
                    lines.push(format!("powershell -NoProfile -ExecutionPolicy Bypass -File \"C:\\{path}\" -Register"));
                    lines.push(format!("schtasks /create /tn \"{task}\" /sc onstart /ru SYSTEM /rl highest /tr \"powershell -File C:\\{path}\" /f"));
                }
                match item["installed_by"].text() {
                    "" => put(&payload, path.text(), component(item, doc, root)),
                    by => {
                        let file = format!("installers/{}", by.replace('*', "fixture"));
                        put(&payload, &file, "fixture installer\n")
                    }
                };
            }
            // The spec the GPU step reads holds no credential.
            "gpu_step" if item["spec_path"].truthy() => {
                put_json(&payload, item["spec_path"].text(), &guest_projection(doc));
            }
            "build_family" => {
                let start = root.join(item["families"][branch]["start2"].text());
                let target = item["start2_target"].text();
                put(&payload, target, fs::read(start).unwrap());
                let built = dict! {"build" => BUILD, "branch" => branch};
                put_json(out, "build-manifest.json", &dict! {"windows" => built});
            }
            _ => {}
        }
    }
    put(&scripts, "SetupComplete.cmd", lines.join("\r\n") + "\r\n");
    let debloat = of(&|scope, own| scope != "user" && !own);
    put(&scripts, "mios-debloat.reg", reg_file(&debloat, false));
}

// ---- an offline image: real hives in a real WIM ----

pub(crate) const BUILD: &str = "29683";

/// An empty hive holds one root key and one security record; hivexregedit fills it, parents first.
pub(crate) fn put_hive(root: &Path, rel: &str, reg: &str) {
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
    let path = put(root, rel, &hive);
    let argv = ["hivexregedit", "--merge", path.to_str().unwrap()];
    let mut text = String::from("Windows Registry Editor Version 5.00\n\n");
    for line in reg
        .lines()
        .filter(|line| !line.starts_with("Windows Registry"))
    {
        if line.starts_with('[') {
            for (at, _) in line.match_indices('\\').skip(1) {
                text += &format!("{}]\n\n", &line[..at]);
            }
        }
        text += &format!("{line}\n");
    }
    tool(&argv, Some(text.as_bytes()));
}

/// A TerminalServer.admx with these policies (name, value name, enabled, disabled); [`TS_POLICIES`] is the real table.
pub(crate) fn terminalserver_admx(policies: &[(&str, &str, i64, i64)]) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<policyDefinitions xmlns=\"http://schemas.microsoft.com/GroupPolicy/2006/07/PolicyDefinitions\" revision=\"1.0\" schemaVersion=\"1.0\">\n<policies>\n");
    for (name, value, on, off) in policies {
        out += &format!(
            "<policy name=\"{name}\" class=\"Machine\" displayName=\"$(string.{name})\" key=\"SOFTWARE\\{TS_POLICY_KEY}\" valueName=\"{value}\">\n\
             <parentCategory ref=\"TS_REDIRECTION\" />\n<enabledValue><decimal value=\"{on}\" /></enabledValue>\n\
             <disabledValue><decimal value=\"{off}\" /></disabledValue>\n</policy>\n"
        );
    }
    out + "</policies>\n</policyDefinitions>\n"
}

/// What an image holds besides its bundle and items.
#[derive(Default)]
pub(crate) struct Extra<'a> {
    /// CurrentBuild, [`BUILD`] unless named.
    pub build: Option<&'a str>,
    /// More registry items of the software hive and of the default user's.
    pub software: Vec<Value>,
    pub user: Vec<Value>,
    /// (INF base name, text) of more drivers in the driver store.
    pub infs: Vec<(&'a str, String)>,
    /// Paths left out of the image.
    pub drop: Vec<&'a str>,
    pub admx: Option<String>,
}

/// `out`/install.wim: the bundle's payload as the image, the items in its hives, their drivers in its driver store.
pub(crate) fn build_image(
    out: &Path,
    bundle: &Path,
    items: &[Value],
    branch: &str,
    extra: Extra,
) -> PathBuf {
    let tree = out.join("tree");
    let (from, to) = (bundle.join("payload"), tree.to_string_lossy());
    tool(&["cp", "-r", &from.to_string_lossy(), &to], None);
    let software = |path: &str, name: &str, kind: &str, value: Value| dict! {"scope" => "software", "path" => path, "name" => name, "type" => kind, "value" => value};
    let version = r"Microsoft\Windows NT\CurrentVersion";
    let mut more = extra.software;
    more.push(software(version, "BuildBranch", "sz", branch.into()));
    let build = extra.build.unwrap_or(BUILD);
    more.push(software(version, "CurrentBuild", "sz", build.into()));
    let mut infs = extra.infs;
    for item in items {
        match (item["kind"].text(), item["state"].text()) {
            ("feature", state @ ("enabled" | "disabled")) => {
                let path = format!(
                    r"Microsoft\Windows\CurrentVersion\Component Based Servicing\Notifications\OptionalFeatures\{}",
                    item["name"]
                );
                let on = i64::from(state == "enabled");
                more.push(software(&path, "Selection", "dword", on.into()));
            }
            ("driver", _) => {
                let inf = item["inf"].text();
                if !infs.iter().any(|known| known.0 == inf) {
                    infs.push((inf, virtio_inf(inf, "SCSIAdapter", "Red Hat, Inc.")));
                }
            }
            ("component", _) if item["task"].truthy() => {
                let task = item["task"].text().replace('\\', "/");
                put(
                    &tree,
                    &format!("Windows/System32/Tasks/{task}"),
                    "<Task/>\n",
                );
            }
            _ => {}
        }
    }
    for (base, text) in infs {
        let id = &sha256_bytes(base.as_bytes())[..16];
        let path =
            format!("Windows/System32/DriverStore/FileRepository/{base}.inf_amd64_{id}/{base}.inf");
        put(&tree, &path, text);
    }
    for (rel, scope, more) in [
        ("Windows/System32/config/SOFTWARE", "software", &more),
        ("Windows/System32/config/SYSTEM", "system", &vec![]),
        ("Users/Default/NTUSER.DAT", "user", &extra.user),
    ] {
        let set = |item: &&Value| {
            let reg = item["kind"].text() == "reg" && !item["absent"].truthy();
            reg && item["scope"].text() == scope
        };
        let rows: Vec<_> = items.iter().filter(set).chain(more).collect();
        put_hive(&tree, rel, &reg_file(&rows, true));
    }
    let admx = extra
        .admx
        .unwrap_or_else(|| terminalserver_admx(TS_POLICIES));
    put(&tree, "Windows/PolicyDefinitions/TerminalServer.admx", admx);
    for rel in extra.drop {
        let path = tree.join(rel);
        match path.is_dir() {
            true => fs::remove_dir_all(path).unwrap(),
            false => fs::remove_file(path).unwrap(),
        }
    }
    let wim = out.join("install.wim");
    let made = wim.to_string_lossy();
    let options = ["Windows 11 Pro", "--compress=none", "--no-acls"];
    tool(
        &[&["wimlib-imagex", "capture", &to, &made][..], &options].concat(),
        None,
    );
    wim
}

// ---- a spec with its items and a conforming bundle, and the gate over it ----

/// Result rows and findings of a gate.
pub(crate) type Verdict = (Vec<Value>, Vec<Finding>);

pub(crate) fn ids(found: &[Finding]) -> Vec<&str> {
    found.iter().map(|finding| finding.id.as_str()).collect()
}

/// A spec, its items and a folder that conforms to them.
pub(crate) struct Case {
    pub dir: TempDir,
    pub doc: Value,
    pub root: PathBuf,
    pub items: Vec<Value>,
    /// The first build family of the spec.
    pub branch: String,
    /// The bundle or payload that conforms; change a [`Case::copy`] of it.
    pub good: PathBuf,
    /// What a payload was made from; its drivers_dir is gated with it.
    pub inputs: Value,
}

impl Case {
    /// A bundle of stand-in files.
    pub fn new(doc: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = fixture_root(dir.path(), &doc);
        let mut case = Self::over(dir, root, doc);
        case.good = case.bundle(&case.items);
        case
    }

    /// The payload the build stages from the checkout and stand-in inputs.
    pub fn payload(doc: Value) -> Self {
        let mut case = Self::over(tempfile::tempdir().unwrap(), repo(), doc);
        let dir = case.dir.path();
        case.inputs = build_inputs(dir, &case.doc);
        case.good = dir.join("payload");
        let native = dir.join("native");
        stage::render_payload(
            &case.doc,
            &case.inputs,
            &case.good,
            &case.root,
            Some(&native),
        )
        .unwrap();
        case
    }

    /// The payload of [`live`], shared by the tests that run at the same time: it takes seconds to stage.
    pub fn live_payload() -> Arc<Self> {
        static SHARED: Mutex<Weak<Case>> = Mutex::new(Weak::new());
        let mut shared = SHARED.lock().unwrap();
        shared.upgrade().unwrap_or_else(|| {
            let case = Arc::new(Self::payload(live().1));
            *shared = Arc::downgrade(&case);
            case
        })
    }

    fn over(dir: TempDir, root: PathBuf, doc: Value) -> Self {
        let items = items_from_spec(&doc, Some(&root)).unwrap();
        let family = items.iter().find(|i| i["kind"].text() == "build_family");
        let families = family.unwrap()["families"].as_dict().unwrap();
        let branch = families.keys().min().unwrap().to_owned();
        Case {
            dir,
            doc,
            root,
            items,
            branch,
            good: PathBuf::new(),
            inputs: Value::Null,
        }
    }

    /// A new directory, removed with the case.
    pub fn scratch(&self) -> PathBuf {
        tempfile::tempdir_in(self.dir.path()).unwrap().keep()
    }

    /// A copy of the conforming folder.
    pub fn copy(&self) -> PathBuf {
        let out = self.scratch().join("bundle");
        let (from, to) = (self.good.to_string_lossy(), out.to_string_lossy());
        tool(&["cp", "-r", &from, &to], None);
        out
    }

    /// A bundle that sets `items` instead of the spec's own.
    pub fn bundle(&self, items: &[Value]) -> PathBuf {
        let out = self.scratch();
        render_bundle(&out, &self.doc, items, &self.root, &self.branch);
        out
    }

    /// The gate over rendered inputs, against the spec's items. Needs pwsh when the spec has a GPU step.
    pub fn rendered(&self, inputs: &[impl AsRef<Path>]) -> Verdict {
        let obs = collect_rendered(inputs).unwrap();
        let gpu = spec_policy(&self.doc).unwrap();
        conform::evaluate(&self.items, &obs, false, &gpu).unwrap()
    }

    /// The items whose id holds one of `parts`.
    pub fn part(&self, parts: &[&str]) -> Vec<Value> {
        let held = |item: &&Value| parts.iter().any(|part| item["id"].text().contains(part));
        self.items.iter().filter(held).cloned().collect()
    }

    /// The findings of a payload folder that name one of `parts`, sorted.
    pub fn found(&self, dir: &Path, parts: &[&str]) -> Vec<String> {
        let obs = collect_rendered(&[dir]).unwrap();
        let gpu = spec_policy(&self.doc).unwrap();
        let (_, found) = conform::evaluate(&self.part(parts), &obs, false, &gpu).unwrap();
        let mut found: Vec<_> = found.into_iter().map(|finding| finding.id).collect();
        found.retain(|id| parts.iter().any(|part| id.contains(part)));
        found.sort();
        found
    }

    /// The verdict on a guest that matches `parts` of the items except for what `seen` answers.
    pub fn guest(&self, parts: &[&str], seen: &[(&str, Value)]) -> Verdict {
        let mut answer = conforming_probe(&self.items, &self.branch);
        let rows = at_mut(&mut answer, "observations").as_dict_mut().unwrap();
        for (id, value) in seen {
            assert!(rows.contains(id), "{id}");
            rows.insert(*id, value);
        }
        probe::evaluate(&self.part(parts), &answer, &Value::Null).unwrap()
    }

    /// The gate over an image whose bundle and hives carry `items`, against the spec's. Needs [`IMAGE_TOOLS`].
    pub fn image(&self, items: &[Value], extra: Extra) -> Verdict {
        let bundle = self.bundle(items);
        let wim = build_image(&self.scratch(), &bundle, items, &self.branch, extra);
        let (wim, work) = (wim.to_string_lossy(), self.scratch());
        let answer = self.good.join("autounattend.xml");
        let obs = collect_image(&wim, 1, &self.items, &work, Some(&answer), &[]).unwrap();
        let gpu = spec_policy(&self.doc).unwrap();
        conform::evaluate(&self.items, &obs, true, &gpu).unwrap()
    }
}

// ---- answers from upstream and from a guest ----

/// The answer of a guest that matches every item.
pub(crate) fn conforming_probe(items: &[Value], branch: &str) -> Value {
    let present = || dict! {"present" => true};
    let seen = |item: &Value| match item["kind"].text() {
        "reg" if item["absent"].truthy() => dict! {"present" => false},
        "reg" => {
            let kind = canon_type(item["type"].text());
            let value = canon_value(&kind, &reg_value(item));
            dict! {"present" => true, "type" => kind, "value" => value}
        }
        "feature" if item["state"].text() == "disabled" => dict! {"state" => "Disabled"},
        "feature" => dict! {"state" => "Enabled"},
        "capability" => dict! {"state" => "Installed"},
        "driver" => dict! {"present" => true, "version" => "100.0.0.0"},
        "guest_tool" if item["service"].truthy() => {
            dict! {"service" => dict! {"present" => true, "status" => "Running", "start" => "Automatic"}}
        }
        "guest_tool" => Value::dict(),
        "component" | "file_hash" => {
            let mut row = present();
            if item["sha256"].truthy() {
                set(&mut row, "sha256", &item["sha256"]);
            }
            if item["task"].truthy() {
                let task = dict! {"present" => true, "state" => "Ready"};
                set(&mut row, "task", task);
            }
            row
        }
        "build_family" => {
            let sha = &item["families"][branch]["start2_sha256"];
            dict! {"present" => true, "sha256" => sha}
        }
        "user" => {
            let groups = item["groups"].rows().to_vec();
            dict! {"present" => true, "enabled" => true, "groups" => groups}
        }
        "rid500" => dict! {"present" => true, "enabled" => false},
        "computer_name" => {
            let name = item["value"].to_string().to_uppercase();
            dict! {"value" => name.chars().take(15).collect::<String>()}
        }
        "appx" => dict! {"present" => true, "version" => "1.0.0.0"},
        "gpu_step" => {
            let device = dict! {
                "vendor" => "nvidia", "vendor_id" => "10DE", "device_id" => "2684", "status" => "installed",
                "version" => "999.99", "installed_driver_version" => "32.0.15.9999", "driver_provider" => "NVIDIA",
            };
            let record = dict! {"schema" => 1, "status" => "ok", "devices" => vec![device], "skipped" => Value::List(vec![])};
            dict! {"present" => true, "record" => record}
        }
        // The guest says nothing.
        _ => Value::Null,
    };
    let rows = items.iter().map(|item| (item["id"].text(), seen(item)));
    let observations: Value = rows.filter(|row| row.1 != Value::Null).collect();
    let desktop = items.iter().find(|item| item["role"].text() == "desktop");
    let desktop = &desktop.unwrap()["name"];
    let display = |id: &str, name: &str, provider: &str, version: &str, inf: &str| dict! {"device_id" => id, "name" => name, "provider" => provider, "version" => version, "inf" => inf};
    let none = || Value::List(vec![]);
    dict! {
        "schema" => "mios-xbox-probe/1", "probed_at" => "2026-10-16T00:00:00Z", "auth_user" => desktop,
        "build" => BUILD, "branch" => branch, "ubr" => 1000,
        "desktop_user" => dict! {"name" => desktop, "sid" => "S-1-5-21-1-2-3-1001", "hive" => "signed-in"},
        "autologon" => dict! {"auto_admin_logon" => "1", "default_user" => desktop, "logon_count" => Value::Null, "password_sha256" => Value::Null},
        "nested_virt" => false, "hypervisor" => true,
        "display" => vec![
            display(r"PCI\VEN_10DE&DEV_2684&SUBSYS_00000000&REV_A1\4&1", "NVIDIA GeForce RTX 4090", "NVIDIA", "32.0.15.9999", "oem12.inf"),
            display(r"PCI\VEN_1AF4&DEV_1050&SUBSYS_11001AF4&REV_01\3&1", "Red Hat VirtIO GPU DOD controller", "Red Hat, Inc.", "100.0.0.0", "oem5.inf"),
        ],
        "third_party_drivers" => none(), "observations" => observations, "errors" => none(),
    }
}

/// The start of an RPM: lead, signature header and a main header that lists `files` (path, sha256, size).
pub(crate) fn rpm_header(
    name: &str,
    version: &str,
    release: &str,
    files: &[(&str, &str, u32)],
) -> Vec<u8> {
    const INT16: u32 = 3;
    const INT32: u32 = 4;
    const STRING: u32 = 6;
    const STRINGS: u32 = 8;
    let text = |rows: &[&str]| -> Vec<u8> {
        let rows = rows.iter().flat_map(|row| [row.as_bytes(), b"\0"].concat());
        rows.collect()
    };
    let ints =
        |rows: &[u32]| -> Vec<u8> { rows.iter().copied().flat_map(u32::to_be_bytes).collect() };
    let header = |entries: &[(u32, u32, usize, Vec<u8>)]| -> Vec<u8> {
        let (mut index, mut store) = (Vec::new(), Vec::new());
        for (tag, kind, count, data) in entries {
            let align = [INT16, INT32].iter().position(|int| int == kind);
            store.resize(
                store.len().next_multiple_of(align.map_or(1, |at| 2 << at)),
                0,
            );
            index.extend([*tag, *kind, store.len() as u32, *count as u32]);
            store.extend(data);
        }
        let sizes = ints(&[0, entries.len() as u32, store.len() as u32]);
        [&b"\x8e\xad\xe8\x01"[..], &sizes, &ints(&index), &store].concat()
    };
    let mut files = files.to_vec();
    files.sort();
    let (mut dirs, mut bases, mut at): (Vec<String>, _, _) = (vec![], vec![], vec![]);
    for (path, ..) in &files {
        let (dir, base) = path.rsplit_once('/').unwrap();
        let dir = format!("/{}/", dir.trim_start_matches('/'));
        if !dirs.contains(&dir) {
            dirs.push(dir.clone());
        }
        at.push(dirs.iter().position(|known| *known == dir).unwrap() as u32);
        bases.push(base);
    }
    let dirs: Vec<_> = dirs.iter().map(String::as_str).collect();
    let shas: Vec<_> = files.iter().map(|file| file.1).collect();
    let sizes: Vec<_> = files.iter().map(|file| file.2).collect();
    let count = files.len();
    let main = header(&[
        (1000, STRING, 1, text(&[name])),
        (1001, STRING, 1, text(&[version])),
        (1002, STRING, 1, text(&[release])),
        (1028, INT32, count, ints(&sizes)),
        (1030, INT16, count, 0o100644_u16.to_be_bytes().repeat(count)),
        (1035, STRINGS, count, text(&shas)),
        (1116, INT32, count, ints(&at)),
        (1117, STRINGS, count, text(&bases)),
        (1118, STRINGS, dirs.len(), text(&dirs)),
        (5011, INT32, 1, ints(&[8])),
    ]);
    let mut out = b"\xed\xab\xee\xdb\x03\0\0\0\0\x01".to_vec();
    out.extend(name.as_bytes());
    out.resize(76, 0);
    out.extend(b"\0\x01\0\x05");
    out.resize(96, 0);
    out.extend(header(&[(273, STRING, 1, text(&[&sha256_bytes(&main)]))]));
    out.resize(out.len().next_multiple_of(8), 0);
    out.extend(main);
    out
}

/// The counts and the answer are what the Python fixtures gave.
#[test]
fn conforming_fixtures_pass_every_gate() {
    let case = Case::new(fixture_spec());
    let answer = conforming_probe(&case.items, "rs_prerelease");
    assert_eq!(answer, recorded("conforming"));
    let judge = |(results, found): Verdict, skipped: &[&str]| {
        assert_eq!((found, results.len()), (vec![], 234));
        let other = results.iter().filter(|row| row["status"].text() != "pass");
        assert_eq!(
            other.map(|row| row["id"].text()).collect::<Vec<_>>(),
            skipped
        );
    };
    judge(
        probe::evaluate(&case.items, &answer, &Value::Null).unwrap(),
        &["guest_tools.virtio_win_guest_tools", "guest_tools.winfsp"],
    );
    if !have(IMAGE_TOOLS) {
        return;
    }
    // Only a running guest shows these.
    const OFFLINE: &[&str] = &[
        "features.Microsoft-Windows-Subsystem-Linux",
        "features.VirtualMachinePlatform",
        "guest_tools.looking_glass_host",
        "guest_tools.spice_vdagent",
        "guest_tools.virtiofs",
        "store_hydrate.Microsoft.GamingServices",
    ];
    judge(case.rendered(&[&case.good]), OFFLINE);
    judge(case.image(&case.items, Extra::default()), OFFLINE);

    let staged = Case::live_payload();
    let drivers = Path::new(staged.inputs["drivers_dir"].text());
    assert_eq!(staged.rendered(&[&staged.good, drivers]).1, []);

    let case = Case::new(live().1);
    assert_eq!(case.rendered(&[&case.good]).1, []);
    let mut items = case.items.clone();
    set(
        item_mut(&mut items, "reg.preferences.taskbar_align"),
        "value",
        0,
    );
    let (_, found) = case.rendered(&[case.bundle(&items)]);
    assert!(ids(&found).contains(&"deny.TaskbarAl=0"), "{found:?}");
}
