// AI-hint: Tests of the ShaderGlass overlay: its settings, key glue, WineCap patch, image step, and the built `miosd shaderglass` in private directories.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/miosd/src/shaderglass.rs, usr/bin/mios-shaderglass, usr/share/mios/shaderglass
use super::{
    found,
    live::{needs, Fallible},
    part,
};
use crate::support::*;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const GLUE: &str = "usr/bin/mios-shaderglass";
const PATCH: &str = "usr/share/mios/shaderglass/patches/winecap-mios-portal.patch";
const RUST: &str = "src/mios-rs/miosd/src/shaderglass";
const GPL: &str = "GNU GENERAL PUBLIC LICENSE\n Version 3, 29 June 2007\n";
const RECORDS: &str = "state/mios/shaderglass/state.json";

/// A shipped setting of the overlay by its dotted path; "" is the whole table.
fn sg(path: &str) -> &'static toml::Value {
    let path = path.split('.').filter(|key| !key.is_empty());
    let table = ["desktop", "shaderglass"];
    setting(&table.into_iter().chain(path).collect::<Vec<_>>())
}
fn word(value: &toml::Value) -> &str {
    value.as_str().unwrap()
}
fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// Fails unless `whole` has every text, each first found after the one before it.
fn ordered(whole: &str, wanted: &[&str]) -> Check {
    has(whole, wanted)?;
    let mut pairs = wanted.windows(2);
    match pairs.find(|two| whole.find(two[0]) >= whole.find(two[1])) {
        Some(two) => Err(format!("{} must come before {}", two[0], two[1]).into()),
        None => Ok(()),
    }
}
fn words(all: &str) -> BTreeSet<String> {
    all.split(' ').map(String::from).collect()
}
/// What the state file keeps of a session with one pane.
fn one_pane(runtime: &str, address: &str) -> Value {
    json!({"runtime": runtime, "attached":
        [{"address": address, "pid": 1, "stable_id": "", "class": "kitty", "setup": false}]})
}

/// Private homes and overlay settings that install in here, for the built `miosd shaderglass`.
struct Session(tempfile::TempDir);
impl Session {
    /// `changes` are settings under desktop.shaderglass with their new TOML value.
    fn new(changes: &[(&str, &str)]) -> Session {
        let s = Session(tempfile::tempdir().unwrap());
        write(&s.at("run/mios/.keep"), "");
        fs::set_permissions(s.at("run"), fs::Permissions::from_mode(0o700)).unwrap();
        // Only the tables miosd reads for this, so that each run is quick.
        let mut doc = toml::Table::new();
        for table in ["desktop", "build"] {
            doc.insert(table.into(), setting(&[table]).clone());
        }
        let [image, update] = ["image", "update"].map(|dir| format!("'{}'", s.text(dir)));
        let own = [("install_dir", &*image), ("update_dir", &*update)];
        for (path, value) in own.iter().chain(changes) {
            let value: toml::Table = format!("x = {value}").parse().unwrap();
            let mut here = &mut doc["desktop"]["shaderglass"];
            for key in path.split('.') {
                here = here.get_mut(key).expect(path);
            }
            *here = value["x"].clone();
        }
        doc["desktop"]["hyprland"]["xdph"]["stock_picker"] = "echo".into();
        write(&s.at("mios.toml"), &doc.to_string());
        s
    }
    fn at(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }
    fn text(&self, name: &str) -> String {
        self.at(name).display().to_string()
    }
    fn env(&self, mut run: Run) -> Run {
        let homes = "XDG_RUNTIME_DIR=run XDG_CONFIG_HOME=config XDG_DATA_HOME=data XDG_CACHE_HOME=cache \
            XDG_STATE_HOME=state MIOS_SHADERGLASS_WORK=work MIOS_VENDOR_TOML=mios.toml MIOS_HOST_TOML=none \
            MIOS_USER_TOML=none MIOS_THEME_OUT_DIR=theme LOG=log";
        for (name, path) in homes.split(' ').filter_map(|home| home.split_once('=')) {
            run = run.env(name, self.at(path));
        }
        let run = run.env("HYPRLAND_INSTANCE_SIGNATURE", "mios-none");
        run.env("MIOS_ROOT", repo()).path_first(&self.at("bin"))
    }
    fn sg(&self, args: &str) -> Run {
        self.env(native("miosd").args(["shaderglass"]).args(args.split(' ')))
    }
    fn status(&self) -> Fallible<Value> {
        Ok(serde_json::from_str(&self.sg("status").ok()?)?)
    }
    fn stored(&self, path: &str) -> Value {
        serde_json::from_str(&read(&self.at(path))).unwrap()
    }
    fn program(&self, name: &str, script: &str) -> PathBuf {
        stand_in(&self.at("bin"), name, &format!("#!/bin/bash\n{script}\n"))
    }
    /// A tree miosd takes for an installed ShaderGlass.
    fn image(&self) {
        let record = r#"{"release": {"tag": "v1.0.0"}, "files": {}}"#;
        write(&self.at("image/ShaderGlass.exe"), "");
        write(&self.at("image/WineCap.dll"), "");
        write(&self.at("image/INSTALLED.json"), record);
    }
    /// Makes a release zip, the release list with its digest and a WineCap.dll; returns the install command.
    fn release(&self, licence: &str, library: &str) -> Fallible<String> {
        let zip = "ShaderGlass-9.9.9-win-x64.zip";
        for name in ["ShaderGlass.exe", "README.txt", "MANUAL.pdf", "extra.txt"] {
            write(&self.at(name), "MZ body");
        }
        write(&self.at("LICENSE"), licence);
        write(&self.at("WineCap.dll"), library);
        let pack =
            format!("python3 -m zipfile -c {zip} *.exe *.txt *.pdf LICENSE && sha256sum {zip}");
        let sum = run("sh").dir(self.0.path()).args(["-c", &pack]).ok()?;
        let page = "https://github.com/mausimus/ShaderGlass/releases";
        let list = json!([{"tag_name": "v9.9.9", "prerelease": false, "draft": false,
            "published_at": "2030-01-01T00:00:00Z", "html_url": format!("{page}/tag/v9.9.9"),
            "assets": [{"name": zip, "size": 1, "digest": format!("sha256:{}", &sum[..64]),
                "browser_download_url": format!("{page}/download/v9.9.9/{zip}")}]}]);
        write(&self.at("list.json"), &list.to_string());
        let [list, zip, dll] = ["list.json", zip, "WineCap.dll"].map(|name| self.text(name));
        Ok(format!(
            "install --releases-json {list} --archive {zip} --winecap {dll}"
        ))
    }
    /// Runs the key glue with stand-ins for miosd and hyprctl; also returns their calls. The room is "0" for closed,
    /// "1" for open or "1 old" for open in a plugin without Lua.
    fn glue(&self, glue: &str, verb: &str, room: &str, nested: bool) -> Fallible<(Done, String)> {
        assert_eq!(mode(&repo().join(GLUE)) & 0o100, 0o100, "not executable");
        let miosd = self.text("bin/miosd");
        let libexec = repo().join("usr/libexec/mios").display().to_string();
        // It does not wait for what it leaves in the background; here it must.
        let waits = "set -euo pipefail\ntrap wait EXIT\n";
        let script = glue
            .replace("MIOSD=/usr/bin/miosd", &format!("MIOSD={miosd}"))
            .replace("/usr/libexec/mios", &libexec)
            .replace("/tmp/hypr3d-status.txt", &self.text("status"))
            .replace("set -euo pipefail\n", waits);
        assert!(script.contains(&miosd) && script.contains(waits));
        let script = stand_in(self.0.path(), "glue", &script);
        // The question about the room is answered in the file it names.
        self.program(
            "hyprctl",
            r#"if [[ "$2" =~ io\.open\(\'([^\']+)\' ]]; then printf %s "${ROOM% old}" >"${BASH_REMATCH[1]}"; exit; fi
            echo hyprctl "$@" >>"$LOG"
            [[ $1 != eval || $ROOM != *old ]]"#,
        );
        fs::remove_file(self.at("log")).ok();
        let run = run(script)
            .args([verb])
            .path_first(&self.at("bin"))
            .limit(20);
        let run = run.env("ROOM", room).env("LOG", self.at("log"));
        let run = run.env("MIOS_TOML_ROOT", repo());
        let run = match nested {
            true => run.env("XDG_RUNTIME_DIR", self.at("run")),
            false => run,
        };
        let done = run.done()?;
        Ok((done, read(&self.at("log"))))
    }
}

/// The least that passes for a Winelib library: an x86-64 ELF header and the two names it must carry.
fn library() -> String {
    let mut elf = [0u8; 128];
    elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
    (elf[16], elf[18]) = (3, 62);
    let names = "\0libpipewire-0.3.so.0\0__wine_spec_nt_header\0";
    String::from_utf8(elf.into()).unwrap() + names
}

pub const CASES: &[Case] = &[
    ("ShaderGlass settings pin no upstream version", || {
        fn keys(value: &toml::Value, all: &mut String) {
            for (key, value) in value.as_table().into_iter().flatten() {
                *all += &format!("{key}\n");
                keys(value, all);
            }
        }
        let mut all = String::new();
        keys(sg(""), &mut all);
        has(&all, &["builder\n"])?;
        let pins = found("(?m)^(version|tag|revision|commit|sha256|digest)$", &all);
        let versions = found(r"\b(v?\d+\.\d+\.\d+)\b", &sg("").to_string());
        assert!(
            pins.is_empty() && versions.is_empty(),
            "{pins:?} {versions:?}"
        );
        has(
            word(sg("winecap.builder.base_image")),
            &["{fedora_release}"],
        )?;
        let tools = Regex::new(word(sg("window.tools_title")))?;
        assert!(tools.is_match("Choose Shader") && !tools.is_match("ShaderGlass"));
        assert!(sg("capture.request_ttl_ms").as_integer() <= Some(60_000));
        Ok(())
    }),
    ("glass is redrawn live and shadows are even", || {
        let glass = setting(&["desktop", "hyprland", "hyprglass", "config"]);
        assert_eq!(glass["layers"]["live_resample"].as_bool(), Some(true));
        let windows = glass.get("windows").and_then(|w| w.get("live_resample"));
        assert_ne!(windows.and_then(toml::Value::as_bool), Some(false));
        let config = setting(&["desktop", "hyprland", "config"]);
        assert_eq!(word(&config["decoration"]["shadow"]["offset"]), "0 0");
        Ok(())
    }),
    ("a hidden target starts neither portal nor Wine", || {
        let source = text("src/mios-rs/miosd/src/shaderglass.rs");
        let attach = part(source, "\nfn attach(cfg:", "\nfn ");
        let launch = part(source, "\n    fn launch(\n", "\n    fn ");
        let order = ["can_begin_capture", "ensure_portal_backend"];
        ordered(attach, &order)?;
        ordered(launch, &order)
    }),
    ("the ShaderGlass drawer entry follows the settings", || {
        let launcher = setting(&["desktop", "launchers", "mios-shaderglass"]);
        let hidden = launcher.get("no_display").and_then(toml::Value::as_bool);
        assert_ne!(hidden.unwrap_or_default(), sg("enabled").as_bool().unwrap());
        let dir = tempfile::tempdir()?;
        let entry = dir
            .path()
            .join("usr/share/applications/mios-shaderglass.desktop");
        fs::create_dir_all(entry.parent().unwrap())?;
        let gen = native("mios-gen").args(["render-desktop", "--root"]);
        let gen = gen.args([dir.path()]);
        gen.env("MIOS_TOML", repo().join("usr/share/mios/mios.toml"))
            .ok()?;
        let entry = read(&entry);
        let value = |key| unit_values(&entry, "Desktop Entry", key);
        assert_eq!(value("Exec"), [format!("{} toggle", word(sg("binary")))]);
        assert_eq!(value("NoDisplay") == ["true"], hidden == Some(true));
        // The pane must never be taken for the launcher's own window.
        assert!(value("StartupWMClass").is_empty(), "{entry}");
        Ok(())
    }),
    ("the key map shows ShaderGlass only while enabled", || {
        let combo = |keys: &str| {
            let mut keys: Vec<_> = keys.split('+').map(|k| k.trim().to_uppercase()).collect();
            keys.sort();
            keys.join("+")
        };
        let own = sg("bindings").as_array().unwrap().iter();
        let own: BTreeSet<_> = own.map(|b| combo(word(&b["key"]))).collect();
        for (enabled, wanted) in [("true", own), ("false", BTreeSet::new())] {
            let s = Session::new(&[("enabled", enabled)]);
            // The theme needs the other tables too.
            let mut doc = settings().clone();
            doc["desktop"]["shaderglass"]["enabled"] = (enabled == "true").into();
            write(&s.at("mios.toml"), &doc.to_string());
            let tool = repo().join("tools/lib/native.sh");
            let gen = s.program(
                "mios-gen",
                &format!("exec bash {} mios-gen \"$@\"", tool.display()),
            );
            let render = miosd("mios-dotfiles-render").args(["render", "theme-bridge-json"]);
            s.env(render).env("MIOS_GEN", gen).ok()?;
            let keymap = s.stored("theme/theme.json")["keymap"].clone();
            let rows = keymap.as_array().unwrap().iter();
            let rows = rows.filter(|row| row["label"].as_str().unwrap().starts_with("ShaderGlass"));
            let shown: BTreeSet<_> = rows
                .map(|row| combo(row["keys"].as_str().unwrap()))
                .collect();
            assert_eq!(shown, wanted, "enabled = {enabled}");
        }
        Ok(())
    }),
    ("the settings page shows the ShaderGlass settings", || {
        needs(&["node"])?;
        let wanted = "state.persist state.restart_limit state.resume state.save_timeout_ms wine.driver launch.cycle_shortcut";
        let ids = format!("{wanted} no_such_setting");
        let page = run("node").args([
            "--no-warnings",
            "tests/fixtures/shaderglass/settings-fields.mjs",
        ]);
        let ids = ids.split(' ').map(|id| format!("desktop.shaderglass.{id}"));
        let shown = page.args([repo()]).args(ids).ok()?;
        assert_eq!(found("desktop.shaderglass.(.+)", &shown), words(wanted));
        Ok(())
    }),
    ("full images carry Wine and the pinned ShaderGlass", || {
        let packages = setting(&["packages", "shaderglass", "pkgs"]).to_string();
        has(&packages, &["\"wine-core\"", "\"wine-dxvk\""])?;
        // Fedora has no such package.
        lacks(&packages, &["wine-staging"])?;
        let pin = setting(&["build", "pins", word(sg("bake.pin"))]);
        let one_source = "desktop.shaderglass.source_repository";
        assert_eq!(word(&pin["repository_from"]), one_source);
        let core = setting(&["profiles", "core"]);
        lacks(&core["phases"].to_string(), &["bake-hyprland"])?;
        lacks(&core["package_sections"].to_string(), &["shaderglass"])?;
        let step = text("automation/65-bake-hyprland.sh");
        run("bash")
            .args(["-n", "automation/65-bake-hyprland.sh"])
            .ok()?;
        ordered(step, &["install_packages \"shaderglass\"", "_sg_bake ||"])?;
        has(step, &["desktop.shaderglass.bake enabled"])?;
        let bake = part(step, "_sg_bake() {", "\n}\n");
        let order = [
            "desktop.shaderglass.winecap.builder packages",
            "mios_pinned_asset \"$pin\" \"$version\"",
            "shaderglass bake --root / --archive \"$mios_pin_file\"",
            "mios_record_resolved ShaderGlass",
            // What only built WineCap leaves the image again.
            "comm -13",
            "remove --noautoremove",
        ];
        ordered(bake, &order)
    }),
    ("git never tracks an installed ShaderGlass", || {
        let ignored = |path: &str| {
            let git = run("git").args(["check-ignore", "-q", "--no-index", path]);
            git.done().unwrap().code
        };
        let tree = &word(sg("install_dir"))[1..];
        for file in [
            "/ShaderGlass.exe",
            "/WineCap.dll",
            "/INSTALLED.json",
            ".prev/LICENSE",
        ] {
            assert_eq!(ignored(&format!("{tree}{file}")), 0, "{file}");
        }
        for file in [GLUE, "usr/libexec/mios/mios-share-picker"] {
            assert_eq!(ignored(file), 1, "{file}");
        }
        Ok(())
    }),
    ("the WineCap patch and miosd share their names", || {
        // Restore tokens need the patched library.
        assert_eq!(word(sg("winecap.source")), "build");
        assert_eq!(word(&sg("winecap.patches")[0]), PATCH);
        let (patch, state) = (text(PATCH), text(&format!("{RUST}/state.rs")));
        assert!(patch.starts_with("diff --git a/WineCap/"));
        let miosd = text("src/mios-rs/miosd/src/shaderglass.rs");
        let sent = [miosd, state, text(&format!("{RUST}/wine.rs"))].concat();
        let heard = found(r#"getenv\("(MIOS_WINECAP_\w+)"\)"#, patch);
        assert!(heard.len() > 5, "{heard:?}");
        assert_eq!(heard, found(r#""(MIOS_WINECAP_\w+)""#, &sent));
        let verbs = part(state, "pub const VERBS: &[&str] = ", ";\n");
        let verbs = found("\"([^\"]+)\"", verbs);
        assert_eq!(verbs, words("save next menu-on menu-off recapture"));
        for verb in verbs {
            has(patch, &[&format!("\"{verb}\"")])?;
        }
        let ids = found(r"#define MIOS_(ID[A-Z_]*) \d+", patch);
        assert_eq!(
            ids,
            words("ID_PROCESSING_SETASDEFAULT IDM_SHADER_NEXT IDM_TOGGLEMENU")
        );
        // The menu is set, never switched blindly, or setup mode and the menu drift apart.
        let wanted = r#""persist_mode", g_variant_new_uint32(2)
            "restore_token"
            mios_start_command_channel();
            SendMessageTimeoutW
            "%s.ready"
            "%s.ack"
            ok menu=%d
            (GetMenu(window) != NULL) == want_menu"#;
        has(patch, &wanted.lines().map(str::trim).collect::<Vec<_>>())?;
        lacks(patch, &["!strcmp(verb, \"menu\"))"])?;
        // A selection counts only once the portal has answered.
        let marked = "+\tmios_mark_selected(sc.pipewire_node);";
        ordered(patch, &["on_start_response_received_cb", marked])?;
        has(miosd, &["p.selected_file.as_deref()"])
    }),
    ("the WineCap builder gets what it asks for", || {
        let dir = &word(sg("winecap.builder.containerfile_dir"))[1..];
        let recipe = text(&format!("{dir}/Containerfile"));
        let given = text(&format!("{RUST}/release.rs"));
        let asked = found(r"(?m)^ARG (\w+)$", recipe);
        assert_eq!(
            asked,
            words("MIOS_WINECAP_BUILD_BASE MIOS_WINECAP_BUILD_PACKAGES")
        );
        assert_eq!(asked, found(r"(MIOS_WINECAP_BUILD_\w+)=", given));
        has(recipe, &["make -C /src all"])?;
        let packages = found("\"([^\"]+)\"", &sg("winecap.builder.packages").to_string());
        // winegcc drives g++ even for C.
        let needed = "wine-devel pipewire-devel glib2-devel gcc gcc-c++ make pkgconf-pkg-config";
        assert!(packages.is_superset(&words(needed)), "{packages:?}");
        Ok(())
    }),
    ("the ShaderGlass keys reach the overlay or the room", || {
        let s = Session::new(&[]);
        s.program("miosd", "[[ $2 == --help ]] || echo \"$@\" >>\"$LOG\"");
        let glue = text(GLUE);
        for verbs in [
            "toggle toggle",
            "cycle cycle",
            "preset cycle",
            "setup setup",
            "off stop",
            "on attach",
        ] {
            let (verb, wanted) = verbs.split_once(' ').unwrap();
            let (done, calls) = s.glue(glue, verb, "0", true)?;
            assert_eq!(calls, format!("shaderglass {wanted}\n"), "{}", done.err);
            assert_eq!(done.code, 0, "{}", done.err);
        }
        let overlay = "shaderglass cycle\n";
        let room = "hyprctl eval hl.plugin.hypr3d.crt(\"cycle\")\n";
        // A nested session asks its own compositor; only the main one reads the shared status file.
        for (nested, answer, status, wanted) in [
            (true, "1", "active=0\n", room),
            (true, "0", "active=1 target=1\n", overlay),
            (false, "0", "active=1 target=1\n", room),
            (false, "1", "active=1 target=0\n", overlay),
        ] {
            write(&s.at("status"), status);
            assert_eq!(s.glue(glue, "cycle", answer, nested)?.1, wanted, "{status}");
        }
        write(&s.at("status"), "active=0\n");
        let asks = "[[ \"$rdir\" != \"/run/user/$uid\" ]]";
        assert!(glue.contains(asks));
        let never_asks = glue.replace(asks, "false");
        assert_eq!(s.glue(&never_asks, "cycle", "1", true)?.1, overlay);
        // A plugin without Lua is told by its dispatcher.
        let select = "hyprctl eval hl.plugin.hypr3d.crt(\"select\")\n";
        let dispatch = "hyprctl dispatch hypr3d:crt select\n";
        for (room, wanted) in [
            ("1", select.into()),
            ("1 old", format!("{select}{dispatch}")),
        ] {
            let (done, calls) = s.glue(glue, "setup", room, true)?;
            assert_eq!(calls, wanted, "{}", done.err);
            assert_eq!(done.code, 0, "{}", done.err);
        }
        // A switch is never sent twice: once to the room, or once to the overlay that shares its look.
        let room = "hyprctl eval hl.plugin.hypr3d.crt(\"toggle\")\n";
        let asks = "\"$TOML_GET\" desktop.shaderglass native_enabled";
        assert!(glue.contains(asks));
        for (native, answer, wanted, code) in [
            ("false", "1", room, 0),
            ("false", "1 old", room, 1),
            ("true", "1", "shaderglass toggle\n", 0),
        ] {
            let glue = glue.replace(asks, &format!("echo {native}"));
            let (done, calls) = s.glue(&glue, "toggle", answer, true)?;
            assert_eq!(
                (&*calls, done.code),
                (wanted, code),
                "{native}: {}",
                done.err
            );
        }
        Ok(())
    }),
    (
        "a window's shader is switched in the room or not at all",
        || {
            needs(&["lua"])?;
            let code = text("src/mios-rs/miosd/src/shaderglass.rs");
            let lua = part(code, "let room = format!(\n        r#\"", "\"#");
            let lua = lua.replace("{id}", "0x5").replace("{pid}", "7");
            let stub = r#"
local active, replies = ...
local told = {}
local room = {active = function() return active == "open" end}
function room.crt_owner(op, id, pid)
  assert(id == "0x5" and pid == 7)
  told[#told + 1] = op
  local result, enabled, mode, preset = replies:match("(%S+) (%S+) (%S+) (%S+)")
  replies = replies:sub(#(result .. enabled .. mode .. preset) + 5)
  return {result = result, enabled = enabled == "on", mode = mode, preset = preset}
end
hl = {plugin = active ~= "none" and {hypr3d = room} or nil}
local ok, why = pcall(function()
"#;
            let end = "\nend)\nio.write(table.concat(told, ' '), ': ', ok and 'done' or why)";
            let inactive = "MIOS_ROOM_INACTIVE";
            let (on, off) = ("handled on room 2", "handled off room 2");
            let differs = "room shader state mismatch";
            let asked = |action: &str| format!("status {action} status");
            for (action, room, replies, asks, outcome) in [
                ("toggle", "open", [off, on, on], asked("toggle"), "done"),
                ("toggle", "open", [on, off, off], asked("toggle"), "done"),
                ("cycle", "open", [on, on, on], asked("cycle"), "done"),
                // Only these two let the flat desktop take over: nothing was changed yet.
                ("toggle", "closed", [on; 3], String::new(), inactive),
                ("toggle", "none", [on; 3], String::new(), inactive),
                (
                    "toggle",
                    "open",
                    ["inactive off - -", on, on],
                    "status".into(),
                    inactive,
                ),
                (
                    "toggle",
                    "open",
                    ["rejected off - -", on, on],
                    "status".into(),
                    "room shader target unavailable",
                ),
                (
                    "toggle",
                    "open",
                    [off, "rejected on - -", on],
                    "status toggle".into(),
                    "room shader action rejected",
                ),
                (
                    "toggle",
                    "open",
                    [off, "inactive on - -", on],
                    "status toggle".into(),
                    "room shader action rejected",
                ),
                ("toggle", "open", [off, on, off], asked("toggle"), differs),
                (
                    "toggle",
                    "open",
                    [off, on, "handled on flat 2"],
                    asked("toggle"),
                    differs,
                ),
                (
                    "toggle",
                    "open",
                    [off, on, "handled on room 3"],
                    asked("toggle"),
                    differs,
                ),
                (
                    "toggle",
                    "open",
                    [on; 3],
                    asked("toggle"),
                    "room shader did not change",
                ),
                (
                    "cycle",
                    "open",
                    [on, off, off],
                    asked("cycle"),
                    "room shader did not change",
                ),
            ] {
                let script = format!("{stub}{}{end}", lua.replace("{action}", action));
                let replies = replies.map(|reply| format!("{reply} ")).concat();
                let told = run("lua").args(["-", room, &replies]).input(&script).ok()?;
                // Some versions of Lua put the line in front of the reason.
                let (told, why) = told.split_once(": ").unwrap();
                let right = told == asks && why.ends_with(outcome);
                assert!(
                    right,
                    "{action} {room} {replies}: {told}: {why}, not {asks}: {outcome}"
                );
            }
            // Any other failure ends it, so that no toggle runs twice.
            ordered(
                part(code, "match hypr.eval(&room) {", "\n    }\n"),
                &[
                    "Ok(()) => return Ok(",
                    r#"Err(e) if e == "error: MIOS_ROOM_INACTIVE" || e == "MIOS_ROOM_INACTIVE" => {}"#,
                    "Err(e) => return Err(e)",
                ],
            )
        },
    ),
    ("a silent notification bus does not hold the key", || {
        let wait = sg("notify_timeout_s").to_string().parse::<f64>()?;
        assert!(wait > 0.0 && wait <= 5.0, "{wait}");
        let s = Session::new(&[]);
        let why = "ShaderGlass is not installed";
        s.program(
            "miosd",
            &format!("[[ $2 == --help ]] && exit 0\necho '{why}' >&2\nexit 3"),
        );
        for (server, silent) in [("exit 0", false), ("exec sleep 60", true)] {
            s.program("notify-send", &format!("echo \"$@\" >>\"$LOG\"\n{server}"));
            let start = Instant::now();
            let (done, notice) = s.glue(text(GLUE), "cycle", "0", true)?;
            // Far below the 25 seconds of the bus, with room for a busy machine.
            assert!(start.elapsed() < Duration::from_secs_f64(wait + 10.0));
            assert_eq!(done.code, 3, "{}", done.err);
            has(&notice, &[why])?;
            has(&done.err, &[why])?;
            assert_eq!(done.err.contains("was not shown within"), silent);
        }
        Ok(())
    }),
    ("the ShaderGlass key glue passes shellcheck", || {
        // The repo's shell lint does not look in usr/bin.
        needs(&["shellcheck"])?;
        run("shellcheck").args([GLUE]).ok().map(drop)
    }),
    ("the share picker falls back to the stock picker", || {
        let picker = setting(&["desktop", "hyprland", "xdph", "custom_picker_binary"]);
        let picker = &word(picker)[1..];
        let dir = tree(&[picker]);
        let script = dir.path().join(picker);
        let own = format!("MIOSD={}/miosd", dir.path().display());
        write(&script, &text(picker).replace("MIOSD=/usr/bin/miosd", &own));
        stand_in(
            dir.path(),
            "hyprland-share-picker",
            "#!/bin/sh\necho stock \"$@\"\n",
        );
        for (probe, wanted) in [
            (0, "shaderglass pick --allow-token\n"),
            (2, "stock --allow-token\n"),
        ] {
            let miosd = format!("#!/bin/sh\n[ \"$3\" = --probe ] && exit {probe}\necho \"$@\"\n");
            stand_in(dir.path(), "miosd", &miosd);
            let run = run(&script).args(["--allow-token"]);
            assert_eq!(run.path_first(dir.path()).ok()?, wanted);
        }
        Ok(())
    }),
    ("a share request is answered once", || {
        let s = Session::new(&[]);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        let request = |expires: u64, writer: u32| {
            let request =
                json!({"target": "0xab", "expires_ms": expires, "supervisor_pid": writer});
            let path = "run/mios/shaderglass/picks/00000000000000000002-1.json";
            write(&s.at(path), &request.to_string());
        };
        let offered = "4242[HC>]kitty[HT>]~/src[HE>]171[HA>]";
        let pick = || {
            s.sg("pick --allow-token")
                .env("XDPH_WINDOW_SHARING_LIST", offered)
                .ok()
        };
        // The stock picker, here echo, gets every other request with the same arguments.
        let stock = "--allow-token\n";
        request(now + 60_000, std::process::id());
        assert_eq!(pick()?, "[SELECTION]r/window:4242\n");
        assert_eq!(pick()?, stock);
        request(now - 1, std::process::id());
        assert_eq!(pick()?, stock, "too old");
        request(now + 60_000, (1 << 22) + 7);
        assert_eq!(pick()?, stock, "its writer is gone");
        assert_eq!(s.sg("pick --probe").ok()?, "ok\n");
        Ok(())
    }),
    ("a hand-edited portal config is reported", || {
        let s = Session::new(&[]);
        s.sg("portal-config --write").ok()?;
        let path = s.at("config/hypr/xdph.conf");
        let config = read(&path);
        for key in ["custom_picker_binary", "allow_token_by_default"] {
            let value = setting(&["desktop", "hyprland", "xdph", key]).to_string();
            has(
                &config,
                &[&format!("{key} = {}\n", value.trim_matches('"'))],
            )?;
        }
        assert_eq!(mode(&path), 0o644);
        s.sg("portal-config --check").ok()?;
        fs::write(&path, config + "# hand edit\n")?;
        s.sg("portal-config --check").refused("differs from")?;
        Ok(())
    }),
    ("an update leaves the image's own tree alone", || {
        let s = Session::new(&[]);
        s.image();
        let install = s.release(GPL, &library())?;
        let first = s.sg(&install).done()?;
        assert_eq!(first.code, 0, "{}", first.err);
        has(&first.err, &["resolved mausimus/ShaderGlass v9.9.9"])?;
        let names = |dir: &Path| -> BTreeSet<String> {
            let all = fs::read_dir(dir).unwrap();
            let all = all.map(|file| file.unwrap().file_name().into_string().unwrap());
            all.collect()
        };
        // Only the files the settings name, so not extra.txt.
        let wanted = "INSTALLED.json LICENSE MANUAL.pdf README.txt ShaderGlass.exe WineCap.dll";
        assert_eq!(names(&s.at("update")), words(wanted));
        assert_eq!(mode(&s.at("update")), 0o755);
        for name in names(&s.at("update")) {
            assert_eq!(mode(&s.at("update").join(&name)), 0o644, "{name}");
        }
        let record = s.stored("update/INSTALLED.json");
        assert_eq!(record["release"]["tag"], "v9.9.9");
        assert_eq!(record["winecap"]["source"], "build");
        assert_eq!(record["winecap"]["patches"][0]["path"], PATCH);
        assert_eq!(s.stored("image/INSTALLED.json")["release"]["tag"], "v1.0.0");
        assert!(read(&s.at("image/WineCap.dll")).is_empty() && !s.at("image.prev").exists());
        assert_eq!(s.status()?["active"]["origin"], "update");
        has(&s.sg(&install).ok()?, &["already installed at"])?;
        s.sg(&format!("{install} --force")).ok()?;
        assert!(s.at("update.prev").is_dir());
        assert!(
            names(&s.at("work/stage")).is_empty(),
            "something was left behind"
        );
        // A tree kept for the root step is checked again there.
        s.sg(&format!("{install} --force --stage-only")).ok()?;
        let kept = fs::read_dir(s.at("work/stage"))?.next().unwrap()?.path();
        assert_eq!(names(&kept), words("tree"));
        fs::write(kept.join("tree/WineCap.dll"), "changed")?;
        let root_step = format!("install --from-stage {}/tree", kept.display());
        s.sg(&root_step).refused("INTEGRITY")?;
        assert_eq!(read(&s.at("update/WineCap.dll")), library());
        Ok(())
    }),
    ("a changed archive, licence or library is refused", || {
        for (licence, library, end, why) in [
            (GPL, library(), "\0", "INTEGRITY"),
            ("MIT License\n", library(), "", "LICENSE no longer contains"),
            (GPL, "MZ not ELF".repeat(20), "", "ELF"),
        ] {
            let s = Session::new(&[]);
            let install = s.release(licence, &library)?;
            let zip = s.at("ShaderGlass-9.9.9-win-x64.zip");
            fs::write(&zip, [&fs::read(&zip)?, end.as_bytes()].concat())?;
            s.sg(&install).refused(why)?;
            assert!(!s.at("update").exists(), "{why}");
            let left = fs::read_dir(s.at("work/stage")).map_or(0, Iterator::count);
            assert_eq!(left, 0, "{why}: something was left behind");
            assert!(zip.is_file(), "the operator's own archive stays");
        }
        Ok(())
    }),
    ("ShaderGlass says why it does nothing", || {
        let s = Session::new(&[]);
        s.sg("attach --window 0x1").refused("not installed")?;
        for verb in ["cycle", "save", "setup"] {
            s.sg(verb).refused("no ShaderGlass pane is running")?;
        }
        assert_eq!(s.sg("detach").ok()?, "no ShaderGlass pane is running\n");
        let off = Session::new(&[("enabled", "false"), ("bake.enabled", "false")]);
        off.sg("attach").refused("disabled")?;
        let bake = format!("bake --root {} --archive /none", off.text("root"));
        off.sg(&bake).refused("bake is off")?;
        assert!(!off.at("root").exists());
        Ok(())
    }),
    ("a stopped session leaves the others their panes", || {
        let s = Session::new(&[]);
        let status = s.status()?;
        let unit = r"^(app-mios-org\.mios\.ShaderGlass@overlay-[0-9a-f]{8}\.service)$";
        assert_eq!(
            found(unit, status["unit"].as_str().unwrap()).len(),
            1,
            "{status}"
        );
        assert!(status["supervisor"].is_null());
        let mine = status["state"]["session"].as_str().unwrap();
        fs::create_dir(s.at("other"))?;
        let store = json!({"version": 1,
            "classes": {"kitty": {"profile": "kitty.sgp", "shader": "crt/crt-geom", "saved_ms": 1}},
            "sessions": {mine: one_pane(&s.text("run"), "0x1"), "overlay": one_pane("", "0x2"),
                "overlay-0000beef": one_pane(&s.text("other"), "0x3")}});
        write(&s.at(RECORDS), &store.to_string());
        let own = s.status()?["state"]["attached"].clone();
        assert_eq!(own.as_array().unwrap().len(), 1);
        assert_eq!(own[0]["address"], "0x1");
        s.sg("stop").ok()?;
        let state = s.at("run").join(word(sg("state.runtime_state")));
        assert_eq!(read(&state), "active=0\ntargets=\n");
        // Every session and sandbox shares /tmp.
        let miosd = text("src/mios-rs/miosd/src/shaderglass.rs");
        lacks(part(miosd, "use ", "mod tests"), &["\"/tmp/"])?;
        let left = s.stored(RECORDS);
        assert_eq!(left["classes"], store["classes"]);
        assert!(left["sessions"][mine].is_null(), "{left}");
        for (other, address) in [("overlay", "0x2"), ("overlay-0000beef", "0x3")] {
            assert_eq!(left["sessions"][other]["attached"][0]["address"], address);
        }
        // Only a pane to bring back needs an installed ShaderGlass.
        has(&s.sg("resume").ok()?, &["\"resumed\":false"])?;
        write(&s.at(RECORDS), &store.to_string());
        s.sg("resume").refused("not installed")?;
        Ok(())
    }),
    ("only the main session repairs the user's portal", || {
        // Bringing back a pane asks for the portal first and then stops at the missing Wine.
        let ready = |session: Option<&str>| {
            let s = Session::new(&[
                ("wine.binary", "'/none/wine'"),
                ("wine.wineboot", "'/none/wine'"),
            ]);
            s.image();
            for name in ["systemctl", "busctl"] {
                s.program(name, &format!("echo {name} \"$@\" >>\"$LOG\"; exit 1"));
            }
            let own = s.status().unwrap()["state"]["session"].clone();
            let session = session.unwrap_or(own.as_str().unwrap());
            let store = json!({"version": 1, "sessions": {session: one_pane("", "0x1")}});
            write(&s.at(RECORDS), &store.to_string());
            s
        };
        let s = ready(None);
        s.sg("resume").refused("/none/wine")?;
        assert_eq!(read(&s.at("log")), "");
        // A private /run stands in for the main session's, so nothing here reaches a real desktop.
        let private = "mount -t tmpfs mios /run && mkdir -p -m 700 /run/user/0";
        let probe = run("unshare").args(["-rm", "sh", "-c", private]).done();
        if !probe.is_ok_and(|done| done.code == 0) {
            return skip("no private mounts here for the main session's half");
        }
        let s = ready(Some("overlay"));
        let resume = format!("{private} && exec bash tools/lib/native.sh miosd shaderglass resume");
        let main = s.env(run("unshare").args(["-rm", "sh", "-c", &resume]));
        main.env("XDG_RUNTIME_DIR", "/run/user/0")
            .refused("/none/wine")?;
        has(
            &read(&s.at("log")),
            &["systemctl --user import-environment"],
        )
    }),
];
