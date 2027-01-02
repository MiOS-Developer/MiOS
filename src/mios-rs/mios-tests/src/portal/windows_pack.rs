// AI-hint: The Windows Portal package, as rows of the portal table.
// AI-related: src/mios-rs/mios-tests/src/portal.rs, src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    error::Error,
    fmt::Debug,
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};

type Res<T> = Result<T, Box<dyn Error>>;

const VERSION: &str = "1.0";
const SUFFIX: &str = "tail0000.ts.net";
const JAR: &str = "browser/omni.ja";
const INI: &str = "browser/application.ini";
const DISTRIBUTION: &str = "distribution/distribution.ini";
const CHANNEL: &str = "defaults/pref/channel-prefs.js";
const POLICIES: &str = "distribution/policies.json";
const PREFS: &str = "browser/defaults/preferences";
const INSTALL: &str = "src/mios-portal/install/";
const JAR_PREFS: &str = "defaults/preferences/firefox-branding.js";

fn gecko(key: &str) -> &'static str {
    let value = setting(&["desktop", "portal", "gecko", key]);
    value.as_str().unwrap()
}
fn windows(key: &str) -> &'static toml::Value {
    setting(&["desktop", "portal", "gecko", "windows", key])
}
fn win(key: &str) -> &'static str {
    windows(key).as_str().unwrap()
}
fn omit() -> BTreeSet<&'static str> {
    let names = windows("omit").as_array().unwrap().iter();
    names.map(|name| name.as_str().unwrap()).collect()
}
fn app_name() -> &'static str {
    let name = setting(&["desktop", "portal", "builder", "artifact_app_name"]);
    name.as_str().unwrap()
}
/// The package's path below a release.
fn archive() -> String {
    let form = win("package").replace("{app}", app_name());
    form.replace("{version}", VERSION)
}
fn home() -> String {
    let form = win("home_url_form").replace("{label}", win("home_service"));
    form.replace("{suffix}", SUFFIX)
}
fn local_home() -> String {
    format!("http://localhost:{}/", setting(&["ports", "agent_pipe"]))
}
fn branding() -> &'static str {
    let folder = "src/mios-portal/src/browser/branding";
    let brand = gecko("brand");
    text(&format!("{folder}/{brand}/pref/firefox-branding.js"))
}
fn load(path: impl AsRef<Path>) -> Res<String> {
    let path = path.as_ref();
    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()).into())
}
fn read_json(path: impl AsRef<Path>) -> Res<Value> {
    Ok(serde_json::from_str(&load(path)?)?)
}
fn same<A: PartialEq<B> + Debug, B: Debug>(what: &str, got: A, want: B) -> Check {
    match got == want {
        true => Ok(()),
        false => Err(format!("{what}: got {got:?}, want {want:?}").into()),
    }
}
/// The lines of an INI or pref file that are not blank or comments.
fn rules(text: &str) -> Vec<&str> {
    let lines = text.lines().map(str::trim);
    lines
        .filter(|l| !l.is_empty() && !l.starts_with([';', '#', '/', '*']))
        .collect()
}
/// What a folder holds, sorted.
fn names(dir: &Path) -> Res<String> {
    let found = fs::read_dir(dir)?.map(|f| f.unwrap().file_name().into_string().unwrap());
    let found: BTreeSet<_> = found.collect();
    Ok(Vec::from_iter(found).join(" "))
}
fn pref_names(text: &str) -> BTreeSet<String> {
    let name = regex::Regex::new(r#"(?m)^\s*pref\(\s*"([^"]+)""#).unwrap();
    let found = name.captures_iter(text);
    found.map(|name| name[1].to_owned()).collect()
}

fn harness(verb: &str, request: Value) -> Res<String> {
    let script = "src/mios-rs/mios-tests/fixtures/portal/windows_pack.js";
    let run = run("node").args([script, verb]);
    run.input(&request.to_string()).ok()
}
/// The hash of every file below a folder and, when asked, the entries of the browser's jar in it.
fn look(dir: &Path, jar: bool) -> Res<Value> {
    let seen = harness("look", json!({"dir": dir, "jar": jar.then_some(JAR)}))?;
    Ok(serde_json::from_str(&seen)?)
}
fn words<'a>(look: &'a Value, entry: &str) -> &'a str {
    look["entries"][entry]["text"].as_str().unwrap_or("absent")
}

/// A stand-in upstream release, and folders of programs that hold a tailscale only when asked for.
struct Release {
    dir: tempfile::TempDir,
}
impl Release {
    fn new(change: Value) -> Res<Release> {
        for name in ["node", "xz"].iter().filter(|name| !installed(name)) {
            skip(format!("{name} is not installed"))?;
        }
        let dir = tempfile::tempdir()?;
        let mut request = json!({
            "dir": dir.path(), "app": app_name(), "version": VERSION, "archive": archive(), "omit": omit(),
        });
        let change = change.as_object().unwrap().clone();
        request.as_object_mut().unwrap().extend(change);
        harness("make", request)?;
        let release = Release { dir };
        fs::create_dir(release.path("programs"))?;
        let path = std::env::var_os("PATH").unwrap_or_default();
        for name in "bash curl dirname find git grep gzip xz".split(' ') {
            let mut places = std::env::split_paths(&path).map(|place| place.join(name));
            let found = places.find(|place| place.is_file());
            let Some(found) = found else {
                skip(format!("{name} is not installed"))?;
                continue;
            };
            symlink(found, release.path("programs").join(name))?;
        }
        let suffix = format!("{SUFFIX}.");
        release.tailscale("tailnet", json!({"MagicDNSSuffix": suffix}));
        release.host("")?;
        Ok(release)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn upstream(&self, name: &str) -> Vec<u8> {
        fs::read(self.path("upstream").join(name)).unwrap()
    }
    /// A folder with a tailscale that answers `status --json` and nothing else.
    fn tailscale(&self, name: &str, status: Value) {
        let script = "#!/bin/sh\n[ \"$*\" = 'status --json' ] || exit 9\nprintf %s '{}'\n";
        let script = script.replace("{}", &status.to_string());
        stand_in(&self.path(name), "tailscale", &script);
    }
    fn host(&self, more: &str) -> Check {
        let settings = r#"[desktop.portal.builder]
product_details_url = "file://DIR/versions"
archive_url = "file://DIR/archive"
[tailscale.status]
windows_cli = "DIR/absent/tailscale.exe"
"#;
        let settings = settings.replace("DIR", self.dir.path().to_str().unwrap());
        Ok(fs::write(self.path("host.toml"), settings + more)?)
    }
    /// A tool whose PATH is the programs it needs after one folder of this release.
    fn tool(&self, tool: &str, args: &[&str], first: &str) -> Run {
        let path = [self.path(first), self.path("programs")];
        miosd(tool)
            .args(args)
            .env("PATH", std::env::join_paths(path).unwrap())
            .env("MIOS_VENDOR_TOML", repo().join("usr/share/mios/mios.toml"))
            .env("MIOS_HOST_TOML", self.path("host.toml"))
            .env("MIOS_USER_TOML", self.path("absent.toml"))
            .env("MIOS_THEME_ROOT", repo())
            .limit(300)
    }
    fn build(&self, out: &Path, more: &[&str], first: &str) -> Run {
        let (out, root) = (out.to_str().unwrap(), repo().to_str().unwrap());
        let args = [&["build", "--out", out, "--root", root], more].concat();
        self.tool("mios-portal-winpack", &args, first)
    }
    fn verify(&self, dir: &Path, first: &str) -> Run {
        let (dir, root) = (dir.to_str().unwrap(), repo().to_str().unwrap());
        let args = ["verify", "--dir", dir, "--root", root];
        self.tool("mios-portal-winpack", &args, first)
    }
    fn refuses(&self, args: &[&str], first: &str, why: &[&str]) -> Check {
        let out = self.path("out");
        has(&self.build(&out, args, first).refused(why[0])?, why)?;
        same("a refused build left a folder", out.exists(), false)
    }
}

/// One package built from a release whose jar has the plain or the optimized layout.
struct Built {
    release: Release,
    upstream: Value,
    out: PathBuf,
    dir: PathBuf,
    app: Value,
    manifest: Value,
}
/// Rows that run at the same time share a build; the last one to finish removes it.
fn built(optimized: bool) -> Res<Arc<Built>> {
    static SHARED: [Mutex<Weak<Built>>; 2] = [const { Mutex::new(Weak::new()) }; 2];
    let shared = &SHARED[usize::from(optimized)];
    let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(built) = shared.upgrade() {
        return Ok(built);
    }
    let release = Release::new(json!({"optimized": optimized}))?;
    let out = release.path("out");
    release.build(&out, &[], "tailnet").ok()?;
    let built = Arc::new(Built {
        upstream: look(&release.path("upstream"), true)?,
        app: look(&out.join("app"), true)?,
        manifest: read_json(out.join("manifest.json"))?,
        dir: out.join("app"),
        release,
        out,
    });
    *shared = Arc::downgrade(&built);
    Ok(built)
}
fn both(check: fn(&Built) -> Check) -> Check {
    check(&*built(false)?)?;
    check(&*built(true)?).map_err(|e| format!("optimized jar: {e}").into())
}
/// Verifying a copy of a good package after `break_it` must fail and say `why`.
fn refuse_broken(built: &Built, why: &str, break_it: impl FnOnce(&Path) -> Check) -> Check {
    let dir = tempfile::tempdir()?;
    let copy = dir.path().join("copy");
    let args = ["-a".as_ref(), built.out.as_path(), &copy];
    run("cp").args(args).ok()?;
    break_it(&copy)?;
    built.release.verify(&copy, "tailnet").refused(why)?;
    Ok(())
}
/// Every pref and policy that is the home page says `url`, and nothing else in the policies changed.
fn check_home(app: &Path, url: &str) -> Check {
    let prefs = load(app.join(PREFS).join(win("prefs_file")))?;
    let local = format!(", \"{}\");", local_home());
    let homes = branding().lines().filter_map(|l| l.strip_suffix(&local));
    for start in homes.chain(["pref(\"browser.startup.homepage\""]) {
        has(&prefs, &[&format!("{start}, \"{url}\");")])?;
    }
    let shipped = text("src/mios-portal/install/distribution/policies.json");
    if url == local_home() {
        return same(POLICIES, load(app.join(POLICIES))?.as_str(), shipped);
    }
    let mut want: Value = serde_json::from_str(shipped)?;
    want["policies"]["Homepage"]["URL"] = json!(url);
    same(POLICIES, read_json(app.join(POLICIES))?, want)
}

pub const CASES: &[Case] = &[
    ("a Windows package verifies on any tailnet", || {
        both(|b| {
            let other = json!({"MagicDNSSuffix": "tail9999.ts.net"});
            b.release.tailscale("other", other);
            for first in ["tailnet", "other", "programs"] {
                let said = b.release.verify(&b.out, first).ok()?;
                has(&said, &["verify:", &home()])?;
            }
            Ok(())
        })
    }),
    ("a Windows package lacks updaters and crash tools", || {
        both(|b| {
            for (name, hash) in b.upstream["files"].as_object().unwrap() {
                if name == "updatev3.manifest" || omit().contains(name.as_str()) {
                    same(name, b.dir.join(name).symlink_metadata().is_ok(), false)?;
                } else if ![JAR, CHANNEL].contains(&name.as_str()) {
                    same(name, &b.app["files"][name], hash)?;
                }
            }
            same("folder", names(&b.out)?, "app manifest.json package")
        })
    }),
    ("the Windows jar carries the MiOS brand", || {
        both(|b| {
            let (short, name, vendor) = (gecko("short_name"), gecko("name"), gecko("vendor"));
            let terms = format!("-brand-shorter-name = {short}|-brand-short-name = {name}|-brand-full-name = {name}|-vendor-short-name = {vendor}");
            let props = format!("brandShorterName={short}|brandFullName={name}");
            for (file, wanted) in [
                ("localization/en-US/branding/brand.ftl", &terms),
                ("localization/de/branding/brand.ftl", &terms),
                ("chrome/en-US/locale/branding/brand.properties", &props),
            ] {
                let text = words(&b.app, file);
                lacks(text, &["Firefox", "Mozilla"]).map_err(|e| format!("{file}: {e}"))?;
                for line in wanted.split('|') {
                    same(line, text.lines().any(|l| l == line), true)?;
                }
            }
            let art = |name: &str| format!("chrome/browser/content/branding/{name}");
            let logo = words(&b.app, &art("about-logo.svg"));
            has(logo, &["data:image/png;base64,"])?;
            has(words(&b.app, &art("about-wordmark.svg")), &[name])?;
            let about = [&b.app, &b.upstream].map(|look| &look["entries"][art("about.png")]);
            same("about.png", &about[0]["box"], &json!([30, 20]))?;
            assert_ne!(about[0]["sha"], about[1]["sha"], "about.png");
            same("the brand's prefs", words(&b.app, JAR_PREFS), branding())?;
            let css = "chrome/browser/skin/classic/browser/browser-shared.css";
            let css = words(&b.app, css);
            let ours = text("src/mios-portal/src/browser/themes/custom/shared/shared.inc.css");
            let parts = ["skin/b.css\");", ours.trim_end(), ":root,\nbody {"];
            let found = parts.map(|part| css.find(part));
            assert!(found[0].is_some() && found.is_sorted(), "{found:?}");

            let (stage, versions) = (b.release.path("stage"), b.release.path("versions.txt"));
            let zeros = "0".repeat(40);
            let text = format!(
                "firefox_version={VERSION}\nfirefox_revision={zeros}\nsurfer_version=1.0.0\n"
            );
            fs::write(&versions, text)?;
            let paths = [&stage, &versions].map(|path| path.to_str().unwrap());
            let args = ["stage", "--out", paths[0], "--versions", paths[1]];
            b.release.tool("mios-portal-tree", &args, "tailnet").ok()?;
            let icons = look(&stage.join("configs/branding").join(gecko("brand")), false)?;
            let icon = |name: &str| &icons["files"][name];
            for pair in
                "icon16.png=logo16.png icon32.png=logo32.png document.ico=firefox.ico".split(' ')
            {
                let (name, from) = pair.split_once('=').unwrap();
                same(name, &b.app["entries"][art(name)]["sha"], icon(from))?;
            }
            for (name, from) in [
                ("default16.png", "logo16.png"),
                ("default32.png", "logo32.png"),
                ("default48.png", "logo48.png"),
                (&format!("{}.ico", win("window_icon")), "firefox.ico"),
            ] {
                let path = format!("browser/chrome/icons/default/{name}");
                same(name, &b.app["files"][path], icon(from))?;
            }
            Ok(())
        })
    }),
    ("untouched jar entries stay byte for byte", || {
        both(|b| {
            let record = &b.manifest["omni"][JAR];
            let mut kept = b.upstream["order"].as_array().unwrap().clone();
            same("order", &b.app["order"], &json!(kept))?;
            // The release has its first three entries read ahead; so must the new jar.
            let ahead = &b.app["entries"][kept[3].as_str().unwrap()]["at"];
            let plain = b.upstream["ahead"].is_null();
            let want = if plain { &Value::Null } else { ahead };
            same("read ahead", &b.app["ahead"], want)?;
            kept.retain(|name| record["replaced"].get(name.as_str().unwrap()).is_none());
            for (name, old) in b.upstream["entries"].as_object().unwrap() {
                let new = &b.app["entries"][name];
                same(name, &new["method"], &old["method"])?;
                if kept.contains(&json!(name)) {
                    same(name, &new["span"], &old["span"])?;
                }
            }
            let script = json!("chrome/browser/content/browser/browser.js");
            let module = json!("modules/untouched.sys.mjs");
            assert!(kept.contains(&script) && kept.contains(&module), "{kept:?}");
            same("untouched", &record["untouched"], &json!(kept.len()))
        })
    }),
    ("a Windows package carries the product tree", || {
        // The browser reads this folder in reverse name order, so the Windows file wins.
        assert!(win("prefs_file") < "mios-portal.js");
        both(|b| {
            let installed = files(&format!("^{INSTALL}"));
            assert!(installed.len() > 2);
            for path in installed.iter().filter(|path| !path.ends_with(POLICIES)) {
                let name = path.strip_prefix(INSTALL).unwrap();
                let packed = fs::read(b.dir.join(name)).map_err(|e| format!("{name}: {e}"))?;
                same(name, packed == fs::read(repo().join(path))?, true)?;
            }
            let prefs = b.dir.join(PREFS);
            for (pref, key) in [("mica", "mica"), ("mica.toplevel-backdrop", "backdrop")] {
                let line = format!("pref(\"widget.windows.{pref}\", {});", windows(key));
                has(&load(prefs.join("mios-portal.js"))?, &[&line])?;
            }
            let ours = load(prefs.join(win("prefs_file")))?;
            lacks(&ours, &["widget.windows.mica"])?;
            let tailnet = format!("https://{}.{SUFFIX}", win("home_service"));
            has(&home(), &[&tailnet])?;
            check_home(&b.dir, &home())
        })
    }),
    ("a Windows package has the MiOS identity", || {
        both(|b| {
            let (name, brand, id) = (gecko("name"), gecko("brand"), gecko("app_id"));
            let upstream = String::from_utf8(b.release.upstream("application.ini"))?;
            let ours = upstream
                .replace("Vendor=Mozilla", &format!("Vendor={}", gecko("vendor")))
                .replace("\nName=Firefox", &format!("\nName={name}"))
                .replace("=firefox\n", &format!("={}\n", gecko("binary")))
                .replace("Enabled=1", "Enabled=0")
                .replace("ServerURL=https://upstream.example/submit", "");
            let (ours, _) = ours.split_once("[AppUpdate]").unwrap();
            let about = format!("[Global]\nid={id}\nversion={VERSION}\nabout={name}");
            let channel = format!("pref(\"app.update.channel\", \"{brand}\");");
            for (file, want) in [(INI, ours), (DISTRIBUTION, &about), (CHANNEL, &channel)] {
                same(file, rules(&load(b.dir.join(file))?), rules(want))?;
            }
            Ok(())
        })
    }),
    ("the Windows manifest serves the installer", || {
        both(|b| {
            let release = b.release.path("archive/releases").join(VERSION);
            let release = look(&release, false)?;
            let (name, install) = (gecko("name"), win("install_dir"));
            let want = json!({
                "/firefox_version": VERSION,
                "/package/sha256": release["files"][archive()],
                "/executable": format!("{}.exe", app_name()),
                "/files": b.app["files"],
                "/omitted": omit(),
                "/windows/install_dir": install,
                "/windows/profile_dir": win("profile_dir"),
                "/windows/app_user_model_id": win("app_user_model_id"),
                "/windows/shortcut_name": name,
                "/windows/taskbar_ids": {
                    "key": format!("Software\\Mozilla\\{name}\\TaskBarIDs"),
                    "value_name": install, "data": win("app_user_model_id"),
                },
                // The browser reads -app only as its first argument.
                "/windows/arguments": ["-app", format!("{install}\\browser\\application.ini"), "-profile", win("profile_dir")],
                "/windows/home": {"url": home(), "resolved_by": "tailscale (tailscale): MagicDNSSuffix"},
                "/identity": {
                    "application_ini": INI, "vendor": gecko("vendor"), "name": name, "remoting_name": gecko("binary"),
                    "app_id": "{00000000-0000-0000-0000-000000000000}", "distribution_id": gecko("app_id"),
                    "update_channel": gecko("brand"), "crash_reporter": false, "update_url": null,
                },
            });
            for (place, want) in want.as_object().unwrap() {
                same(place, b.manifest.pointer(place), Some(want))?;
            }
            assert!(b.manifest.get("source_commit").is_some());
            for (name, hash) in b.manifest["overlay"].as_object().unwrap() {
                same(name, &b.app["files"][name], hash)?;
            }
            let replaced = b.manifest["replaced"].as_object().unwrap();
            same("replaced files", replaced.len(), 1)?;
            let old = &b.upstream["files"][CHANNEL];
            same(CHANNEL, &replaced[CHANNEL]["from"], old)
        })
    }),
    ("the MiOS brand sets every pref the release sets", || {
        let policy = |key| setting(&["desktop", "portal", "gecko", "policies", key]);
        let days = policy("check_install_time_days");
        let by_age = policy("check_install_time").as_bool();
        same("check_install_time", by_age, Some(false))?;
        let days = format!("pref(\"app.update.checkInstallTime.days\", {days});");
        let off = "pref(\"app.update.checkInstallTime\", false);";
        has(branding(), &[off, &days])?;
        both(|b| {
            let upstream = pref_names(words(&b.upstream, JAR_PREFS));
            let ours = pref_names(branding());
            let missing: Vec<_> = upstream.difference(&ours).collect();
            same("missing prefs", missing, [""; 0])?;
            let recorded = &b.manifest["omni"][JAR]["branding_prefs"];
            same("recorded prefs", recorded, &json!(upstream))
        })
    }),
    ("a changed Windows package fails to verify", || {
        let b = built(false)?;
        let break_file = |file: &str, data: Vec<u8>, why: &str| {
            refuse_broken(&b, why, |copy| Ok(fs::write(copy.join(file), data)?))
        };
        let longer = |name: &str| {
            let mut data = fs::read(b.out.join(name)).unwrap();
            data.extend(b"\n// planted\n");
            data
        };
        for (name, data) in [
            ("mios-autoconfig.cfg", longer("app/mios-autoconfig.cfg")),
            (INI, b.release.upstream("application.ini")),
            (DISTRIBUTION, b"[Global]\nid=other\n".into()),
            (CHANNEL, b.release.upstream(CHANNEL)),
            (JAR, b.release.upstream(JAR)),
        ] {
            break_file(
                &format!("app/{name}"),
                data,
                &format!("drift: {name}: app/ "),
            )?;
        }
        let extra = "planted.dll: in app/, not derived";
        break_file("app/planted.dll", b"x".into(), extra)?;
        let omitted = "updater.exe: [desktop.portal.gecko.windows].omit leaves it out";
        break_file("app/updater.exe", b"x".into(), omitted)?;
        let package = format!("package/{}", archive().rsplit('/').next().unwrap());
        let other = "is missing or is not the package the manifest recorded";
        break_file(&package, longer(&package), other)?;
        let windows = "manifest.json: windows differs";
        let args = json!(["-profile", win("profile_dir")]);
        let other = json!("https://portal.tail9999.ts.net/");
        for (place, value, why) in [
            ("install_dir", json!("C:\\planted"), windows),
            ("arguments", args, windows),
            ("home/url", other, "mios-portal-windows.js: app/ "),
            ("home/url", json!(local_home()), "not an https URL"),
        ] {
            refuse_broken(&b, why, |copy| {
                let mut manifest = b.manifest.clone();
                *manifest["windows"]
                    .pointer_mut(&format!("/{place}"))
                    .unwrap() = value;
                Ok(fs::write(copy.join("manifest.json"), manifest.to_string())?)
            })?;
        }
        Ok(())
    }),
    ("a damaged or unknown release is not packed", || {
        let omits = format!("omits pref(s) that {JAR}!{JAR_PREFS} defines: app.update.new-pref");
        for (change, why) in [
            (json!({"extra_pref": "app.update.new-pref"}), omits.as_str()),
            (json!({"wrong_sum": true}), "sha256"),
            (json!({"no_versions": true}), "firefox_versions.json"),
        ] {
            Release::new(change)?.refuses(&[], "tailnet", &[why])?;
        }
        Ok(())
    }),
    ("where the Windows home page comes from", || {
        let release = Release::new(json!({}))?;
        let status = json!({"CurrentTailnet": {"MagicDNSSuffix": SUFFIX}});
        release.tailscale("files/Tailscale", status);
        let flag = "https://portal.example.ts.net/";
        let host = "https://portal.host-layer.example/";
        let page = &*format!("[desktop.portal.gecko]\nhome_url_windows = \"{host}\"\n");
        let by_host = "[desktop.portal.gecko].home_url_windows";
        // A path with a variable in it, as %ProgramFiles% is on Windows.
        let client = "%MIOS_TEST_FILES%/Tailscale/tailscale";
        let table = "[desktop.portal.gecko.windows]";
        let clients = &*format!("{table}\ntailscale_cli = [\"tailscale\", \"{client}\"]\n");
        let by_client = &*format!("tailscale ({client}): MagicDNSSuffix");
        let local = "--allow-local-home";
        for (first, args, settings, url, by) in [
            (
                "tailnet",
                &["--home-url", flag][..],
                page,
                flag,
                "--home-url",
            ),
            ("tailnet", &[], page, host, by_host),
            ("programs", &[], clients, &home(), by_client),
            ("programs", &[local], "", &local_home(), local),
        ] {
            release.host(settings)?;
            let dir = tempfile::tempdir()?;
            let out = dir.path().join("out");
            let build = release.build(&out, args, first);
            build.env("MIOS_TEST_FILES", release.path("files")).ok()?;
            let home = &read_json(out.join("manifest.json"))?["windows"]["home"];
            same("home", home, &json!({"url": url, "resolved_by": by}))?;
            check_home(&out.join("app"), url)?;
            release.host("")?;
            release.verify(&out, "programs").ok()?;
        }
        Ok(())
    }),
    ("no Windows package without a safe home page", || {
        let release = Release::new(json!({}))?;
        release.tailscale("logged out", json!({"BackendState": "NeedsLogin"}));
        let local = local_home();
        let none = ["no Windows home URL", "--allow-local-home"];
        release.refuses(&[], "programs", &none)?;
        release.refuses(&[], "logged out", &["no MagicDNSSuffix"])?;
        release.refuses(&["--home-url", &local], "tailnet", &["not an https URL"])?;
        release.host("[desktop.portal.gecko.windows]\nhome_service = \"no-such-service\"\n")?;
        release.refuses(&[], "tailnet", &["[tailscale.services]"])
    }),
    ("the status snapshot is whole and private", || {
        let unit = setting(&["units", "mios-podman-ps.service", "Service"]).to_string();
        has(&unit, &["ExecStopPost = \"-/usr/bin/miosd portal-spec\""])?;
        lacks(&unit, &["portal_spec", "PYTHONPATH"])?;
        // Seconds for each probe, how the work tree is made, and the changed files the writer counts.
        let git = "git init -q && git add . && git -c user.name=t -c user.email=t@t commit -qm x && echo b > file";
        for (seconds, tree, dirty) in [
            (20, git, Some(json!(1))),
            (20, "true", Some(Value::Null)),
            (40, git, None),
        ] {
            let root = tempfile::tempdir()?;
            // The writer reads the tree as an account of its own.
            fs::set_permissions(root.path(), fs::Permissions::from_mode(0o755))?;
            let (snapshots, work) = (root.path().join("snapshots"), root.path().join("tree"));
            fs::create_dir(&snapshots)?;
            write(&work.join("file"), "a\n");
            run("sh").args(["-c", tree]).dir(&work).ok()?;
            let settings = format!("[portal.status]\nsnapshot_dir = {snapshots:?}\nrepo_root = {work:?}\nprobe_timeout_s = {seconds}\n[units.\"mios-podman-ps.service\".Service]\nTimeoutStopSec = \"60s\"\n");
            write(&root.path().join("usr/share/mios/mios.toml"), &settings);
            let writer = std::env::var("MIOS_MIOSD_BIN")
                .map_or_else(|_| native("miosd"), |own| run(&own))
                .args(["portal-spec".as_ref(), "--root".as_ref(), root.path()]);
            let Some(dirty) = dirty else {
                writer.refused("[portal.status] is missing or invalid")?;
                same("files", names(&snapshots)?, "")?;
                continue;
            };
            writer.ok()?;
            same("files", names(&snapshots)?, "spec.json")?;
            let spec = snapshots.join("spec.json");
            let mode = fs::metadata(&spec)?.permissions().mode();
            same("mode", mode & 0o777, 0o640)?;
            let doc = read_json(&spec)?;
            same("schema", &doc["schema"], &json!("mios.status.spec.v1"))?;
            same("changed files", &doc["git_dirty"], &dirty)?;
            let mut boot: Vec<_> = doc["bootc"].as_object().unwrap().keys().cloned().collect();
            boot.sort_unstable();
            let want = "booted_digest booted_image rollback_image staged_image state";
            same("boot fields", boot.join(" "), want)?;
        }
        Ok(())
    }),
];
