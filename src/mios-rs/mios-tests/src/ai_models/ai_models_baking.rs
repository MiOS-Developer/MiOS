// AI-hint: Tests of baked and first-boot models: the image's bake step, the licences, the first-boot download units, the speech engines' in-image models and the trace collector.
// AI-related: automation/73-model-prep.sh, usr/share/mios/piper/install-piper.py, usr/libexec/mios/mios-ai-firstboot, usr/share/mios/mios.toml
use crate::support::*;
use std::{
    fs,
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};

const PAYLOAD: &str = "GGUF good";
const PAYLOAD_SHA256: &str = "bd4973334fac37c360b6d2d890410f97b920568aa1ff3df1f03c20380dc8ec97";
const LICENCE: &str = "LICENCE-FIXTURE\n";

/// A command of this checkout; the case is skipped while its program is not built.
fn built(run: Run) -> Result<Done, Box<dyn std::error::Error>> {
    let done = run.done()?;
    match done.code {
        127 => Err(skip(done.err).unwrap_err()),
        _ => Ok(done),
    }
}

/// A Quadlet as the generator writes it, with other images set for the light and the CPU lane.
fn quadlet(name: &str) -> Result<String, Box<dyn std::error::Error>> {
    static MADE: OnceLock<(tempfile::TempDir, Result<(), String>)> = OnceLock::new();
    let (dir, made) = MADE.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let (host, absent) = (dir.path().join("host.toml"), dir.path().join("absent"));
        write(
            &host,
            "[image.sidecars]\nllm_light = 'example.invalid/gpu'\nllm_light_cpu = 'example.invalid/cpu'\n",
        );
        let made = native("mios-gen")
            .args(["pod-quadlets", "--root"])
            .args([repo()])
            .env("MIOS_POD_OUT", dir.path())
            .env("MIOS_VENDOR_TOML", repo().join("usr/share/mios/mios.toml"))
            .env("MIOS_VENDOR_TOML_D", repo().join("usr/lib/mios/mios.d"))
            .env("MIOS_HOST_TOML", &host)
            .env("MIOS_USER_TOML", "/dev/null")
            .env("MIOS_HOST_TOML_D", &absent)
            .env("MIOS_USER_TOML_D", &absent)
            .done();
        let made = match made {
            Ok(done) if done.code == 0 => Ok(()),
            Ok(done) => Err(done.err),
            Err(e) => Err(e.to_string()),
        };
        (dir, made)
    });
    match made {
        Err(why) if why.contains("is not built") => Err(skip(why).unwrap_err()),
        Err(why) => Err(why.as_str().into()),
        Ok(()) => Ok(fs::read_to_string(
            dir.path().join(format!("{name}.container")),
        )?),
    }
}

/// Runs the bake step on a tree of its own, with a hub that serves the licence or nothing.
fn bake(
    spec: &str,
    present: &str,
    licence: &str,
    how: &str,
) -> Result<(Done, bool, bool), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut script = text("automation/73-model-prep.sh").to_owned();
    for place in [
        "/usr/share/mios",
        "/usr/share/licenses",
        "/var/lib/mios",
        "/usr/lib/mios",
    ] {
        script = script.replace(place, &format!("{}{place}", root.display()));
    }
    write(&root.join("automation/73-model-prep.sh"), &script);
    let log = ["log", "ok", "skip", "warn", "err"]
        .map(|kind| format!("mios_{kind}(){{ echo \"$*\"; }}\n"));
    write(&root.join("automation/lib/common.sh"), &log.concat());
    let models = root.join("models");
    // A marker from an earlier bake must not survive a failed one.
    write(&models.join(".ready"), "");
    for name in present.split_whitespace() {
        write(&models.join(name), PAYLOAD);
    }
    let serve = "case \"${@: -1}\" in */org/repo/resolve/main/LICENSE)\n\
                 while (($#)); do [[ $1 != -o ]] || cat \"$LICENCE\" >\"$2\"; shift; done; exit 0 ;;\nesac\n";
    let curl = format!(
        "#!/bin/bash\n{}echo planted failure >&2\nexit 22\n",
        if how == "text" { serve } else { "" }
    );
    stand_in(&root.join("bin"), "curl", &curl);
    write(&root.join("licence"), LICENCE);
    let done = run("bash")
        .args([root.join("automation/73-model-prep.sh")])
        .path_first(&root.join("bin"))
        .env("LICENCE", root.join("licence"))
        .env("MIOS_LLAMACPP_MODELS_DIR", &models)
        .env("MIOS_LLAMACPP_BAKE_MODELS", spec)
        .env("MIOS_LIVE_APPLY", if how == "live" { "1" } else { "0" })
        .env("MIOS_LLAMACPP_GGUF_HEAD_GGUF_LICENCE", licence)
        .done()?;
    let shipped = match fs::read_to_string(root.join("usr/share/licenses/head/LICENSE")) {
        Ok(text) if text == LICENCE => true,
        Ok(text) => return Err(format!("another licence was shipped: {text}").into()),
        Err(_) => false,
    };
    Ok((done, models.join(".ready").exists(), shipped))
}

/// The names in [llamacpp].bake_models.
fn baked() -> Vec<&'static str> {
    let spec = setting(&["llamacpp", "bake_models"]).as_str().unwrap();
    spec.split(',')
        .map(|entry| entry.split('=').next().unwrap().trim())
        .collect()
}

/// What is wrong with the register of files that may still name a retired backend.
fn register_faults(found: &[&str], sites: &toml::Table) -> Vec<String> {
    let classes = ["enforcement", "cleanup", "upstream-compat", "history"];
    let mut faults: Vec<String> = found
        .iter()
        .filter(|path| !sites.contains_key(**path))
        .map(|path| format!("not registered: {path}"))
        .collect();
    for (path, class) in sites {
        if !found.contains(&path.as_str()) {
            faults.push(format!("registered without need: {path}"));
        }
        if !classes.iter().any(|known| class.as_str() == Some(known)) {
            faults.push(format!("unknown class {class}: {path}"));
        }
    }
    faults
}

/// A path without `//`, `.` and `..`.
fn plain(path: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for part in Path::new(path).components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// Everything a speech engine's setup is made of; the cases break one part at a time.
#[derive(Clone)]
struct Speech {
    engine: &'static str,
    unit: String,
    settings: toml::Table,
    tmpfiles: String,
    containerfile: String,
}

impl Speech {
    fn shipped(engine: &'static str) -> Result<Speech, Box<dyn std::error::Error>> {
        Ok(Speech {
            engine,
            unit: quadlet(&format!("mios-{engine}"))?,
            settings: setting(&["services", engine]).as_table().unwrap().clone(),
            tmpfiles: files(r"^usr/lib/tmpfiles\.d/.*\.conf$")
                .into_iter()
                .map(text)
                .collect(),
            containerfile: text("usr/share/mios/piper/Containerfile").into(),
        })
    }

    /// The model is image content: nothing may name a host store for it, or be mounted over it.
    fn faults(&self) -> Vec<String> {
        let (engine, unit) = (self.engine, self.unit.as_str());
        let mut faults = Vec::new();
        let store = PathBuf::from(format!("/var/lib/mios/{engine}"));
        for key in ["model_dir", "model"] {
            if self.settings.contains_key(key) {
                faults.push(format!("setting {key} names a host store"));
            }
        }
        for line in self.tmpfiles.lines().filter(|line| !line.starts_with('#')) {
            let path = line.split_whitespace().nth(1).unwrap_or_default();
            if plain(path).starts_with(&store) {
                faults.push(format!("tmpfiles makes {path}"));
            }
        }
        for path in unit_values(unit, "Unit", "AssertPathExists") {
            if plain(path).starts_with(&store) {
                faults.push(format!("asserts {path}"));
            }
        }

        let exec = unit_values(unit, "Container", "Exec")
            .join(" ")
            .replace('\'', "");
        let argv: Vec<&str> = exec.split_whitespace().collect();
        let flag = |names: &[&str]| {
            let at = argv.iter().position(|word| names.contains(word))?;
            argv.get(at + 1).copied()
        };
        let model = flag(&["-m", "--model"]).unwrap_or_default();
        let folder = if engine == "piper" {
            let voice = self.settings.get("voice").and_then(toml::Value::as_str);
            if voice != Some(model) {
                faults.push(format!("speaks with {model}, not the baked voice"));
            }
            let folder = flag(&["--data-dir"]).unwrap_or_default();
            if ["/models", "/var"]
                .iter()
                .any(|host| folder.starts_with(host))
            {
                faults.push(format!("looks for its voice in {folder}, not in its image"));
            }
            let voice = "${MIOS_SERVICES_PIPER_VOICE}";
            for step in [
                format!("--download-dir {folder} "),
                format!("test -s \"{folder}/{voice}.onnx\""),
            ] {
                if !self.containerfile.contains(&step) {
                    faults.push(format!("the image build lacks {step}"));
                }
            }
            folder
        } else {
            if !model.starts_with("/app/models/") {
                faults.push(format!("loads {model}, not a model of its image"));
            }
            // It writes a WAV per request, and its own file system is read-only.
            let one = |key: &str| unit_values(unit, "Container", key).join(" ");
            let scratch = one("Tmpfs").starts_with("/tmp:rw,") && one("ReadOnly") == "true";
            if !scratch || one("WorkingDir") != "/tmp" || flag(&["--tmp-dir"]) != Some("/tmp") {
                faults.push("has no writable /tmp to work in".into());
            }
            model.rsplit_once('/').map_or("", |path| path.0)
        };

        let mut mounts = Vec::new();
        for volume in unit_values(unit, "Container", "Volume") {
            let mut parts = volume.split(':');
            let source = parts.next().unwrap();
            mounts.push((source, parts.next().unwrap_or(source)));
        }
        for mount in unit_values(unit, "Container", "Mount") {
            let option = |names: &[&str]| {
                let mut options = mount.split(',').filter_map(|option| option.split_once('='));
                options.find(|o| names.contains(&o.0)).map_or("", |o| o.1)
            };
            let target = option(&["target", "destination", "dst"]);
            mounts.push((option(&["source", "src"]), target));
        }
        for tmpfs in unit_values(unit, "Container", "Tmpfs") {
            mounts.push(("", tmpfs.split(':').next().unwrap()));
        }
        for (source, target) in mounts {
            if [store.as_path(), Path::new("/srv")]
                .iter()
                .any(|s| plain(source).starts_with(s))
            {
                faults.push(format!("mounts the host store {source}"));
            }
            let (target, hides) = (plain(target), |held: &str| {
                let held = Path::new(held);
                plain(target).starts_with(held) || held.starts_with(plain(target))
            });
            if [folder, "/models"].into_iter().any(hides) {
                faults.push(format!("hides the model behind {}", target.display()));
            }
        }
        faults
    }

    /// The same setup with one line put before the unit's volume.
    fn mounting(&self, line: &str) -> Speech {
        let volume = "Volume=/run/mios:/run/mios:Z";
        self.with(volume, &format!("{line}\n{volume}"))
    }

    fn with(&self, old: &str, new: &str) -> Speech {
        let mut changed = self.clone();
        assert!(changed.unit.contains(old), "the unit has no {old}");
        changed.unit = changed.unit.replacen(old, new, 1);
        changed
    }

    fn names(&self, wanted: &[&str]) -> Check {
        let faults = self.faults();
        let missing = wanted
            .iter()
            .find(|w| !faults.iter().any(|f| f.contains(*w)));
        match missing {
            Some(wanted) => {
                Err(format!("{}: not found: {wanted} in {faults:?}", self.engine).into())
            }
            None => Ok(()),
        }
    }
}

const CASES: &[Case] = &[
    ("a bake needs every model and its licence", || {
        let two = "head.gguf=org/repo:head,embed.gguf=org/repo:embed";
        let one = "head.gguf=org/repo:head";
        let malformed = "planted-malformed,embed.gguf=org/repo:embed";
        let (all, other) = ("head.gguf embed.gguf", "LicenseRef-Test");
        // What is baked, what is there already, its licence, and whether the hub has its text or
        // the host is live; then whether the bake is ready or ships a text too, and what it says.
        for (spec, present, licence, how, end, said) in [
            (two, all, "", "", "ready", ""),
            (two, "embed.gguf", "", "", "refused", "GGUF bake: 1/2"),
            (two, "embed.gguf", "", "", "refused", "planted failure"),
            (malformed, all, "", "", "refused", "Malformed entry"),
            (one, all, other, "text", "text", ""),
            (one, all, other, "", "refused", other),
            (one, all, "Apache-2.0", "", "ready", ""),
            // A live host serves its own copy, so it keeps its lane.
            (one, all, other, "live", "ready", "No LICENSE for head.gguf"),
        ] {
            let (done, ready, shipped) = bake(spec, present, licence, how)?;
            let label = format!("{spec} [{present}] {licence} {how}: {done:?}");
            assert_eq!(
                (done.code == 0, ready),
                (end != "refused", end != "refused"),
                "{label}"
            );
            assert_eq!(shipped, end == "text", "{label}");
            has(&(done.out + &done.err), &[said]).map_err(|e| format!("{label}: {e}"))?;
        }
        Ok(())
    }),
    ("every served GGUF names its licence", || {
        for (name, row) in setting(&["llamacpp", "gguf"]).as_table().unwrap() {
            let licence = row.get("licence").and_then(toml::Value::as_str);
            assert!(licence.is_some_and(|l| !l.is_empty()), "{name}");
        }
        // The baked weights have a licence of their own, whose text must ship with them.
        for name in baked() {
            let licence = setting(&["llamacpp", "gguf", name, "licence"]).as_str();
            assert!(licence.unwrap().starts_with("LicenseRef-"), "{name}");
        }
        Ok(())
    }),
    ("only the micro model is baked, the rest is fetched", || {
        let llama = setting(&["llamacpp"]);
        assert_eq!(baked(), ["lfm2-700m.gguf"]);
        assert_eq!(
            llama["cpu_node_model_file"].as_str(),
            Some("lfm2-700m.gguf")
        );
        let micro = llama["tiers"]["micro"].as_array().unwrap();
        let row = micro
            .iter()
            .find(|row| row["model_file"].as_str() == Some("lfm2-700m.gguf"));
        assert!(row.unwrap()["need_mib"].as_integer().unwrap() << 20 <= 1_300_000_000);
        let fetched = setting(&["ai", "firstboot_models"]).as_array().unwrap();
        for name in [
            "granite-4.1-8b.gguf",
            "embeddinggemma-300m-qat-q8_0.gguf",
            "LFM3-1.7B-Q8_0.gguf",
        ] {
            assert!(
                fetched
                    .iter()
                    .any(|model| model["name"].as_str() == Some(name)),
                "{name}"
            );
        }
        let cloud = setting(&["deployment", "cloud", "overlay", "ai", "firstboot_pulls"]);
        assert_eq!(cloud.as_bool(), Some(false));
        Ok(())
    }),
    ("first boot fetches a verified model once", || {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let hub = "https://huggingface.co";
        write(&root.join("weight"), PAYLOAD);
        write(
            &root.join("api.json"),
            &format!(
                r#"{{"sha":"{commit}","siblings":[{{"rfilename":"w.gguf","lfs":{{"sha256":"{PAYLOAD_SHA256}"}}}}]}}"#
            ),
        );
        // A second first boot starts while the weight is still coming in.
        let curl =
            "#!/bin/sh\nfor url; do :; done\necho \"$url\" >>\"$ROOT/asked\"\ncase $url in\n\
                    */api/*) cat \"$ROOT/api.json\" ;;\n\
                    *) [ ! -e \"$ROOT/state/.models-firstboot-done-v2\" ] || echo early >>\"$ROOT/asked\"\n \
                    while [ \"$1\" != -o ]; do shift; done\n cp \"$ROOT/weight\" \"$2\"\n \
                    bash tools/lib/miosd.sh mios-models-firstboot >\"$ROOT/second\" ;;\nesac\n";
        stand_in(&root.join("bin"), "curl", curl);
        let models = "[ai]\n[[ai.firstboot_models]]\nname = 'w.gguf'\nsource = ";
        let models = format!("{models}'{hub}/a/b/resolve/main/w.gguf'");
        write(&root.join("mios.toml"), &models);
        let boot = || {
            let mut boot = run("sh")
                .args([
                    "-c",
                    "umask 077; exec bash tools/lib/miosd.sh mios-models-firstboot",
                ])
                .path_first(&root.join("bin"))
                .env("ROOT", root);
            for (name, place) in [
                ("MIOS_TOML", "mios.toml"),
                ("MIOS_HOST_TOML", "host.toml"),
                ("MIOS_USER_TOML", "absent"),
                ("MIOS_VENDOR_TOML_D", "absent"),
                ("MIOS_HOST_TOML_D", "absent"),
                ("MIOS_USER_TOML_D", "absent"),
                ("MIOS_TOML_GET", "absent"),
                ("MIOS_MODELS_DIR", "models"),
                ("MIOS_MODELS_STATE_DIR", "state"),
            ] {
                boot = boot.env(name, root.join(place));
            }
            built(boot)
        };
        let marker = root.join("state/.models-firstboot-done-v2");
        write(&root.join("host.toml"), "[ai]\nfirstboot_pulls = false\n");
        let done = boot()?;
        assert_eq!(done.code, 0, "{done:?}");
        assert!(!marker.exists() && !root.join("asked").exists(), "{done:?}");

        fs::remove_file(root.join("host.toml"))?;
        let done = boot()?;
        assert!(done.code == 0 && marker.exists(), "{done:?}");
        let asked = fs::read_to_string(root.join("asked"))?;
        let addresses = format!(
            "{hub}/api/models/a/b/revision/main?blobs=true\n{hub}/a/b/resolve/{commit}/w.gguf\n"
        );
        assert_eq!(asked, addresses);
        has(
            &fs::read_to_string(root.join("second"))?,
            &["already running"],
        )?;
        for file in ["models/w.gguf", "models/models.tsv"] {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(root.join(file))?.permissions().mode();
            assert_eq!(mode & 0o777, 0o640, "{file}");
        }
        assert_eq!(fs::read_to_string(root.join("models/w.gguf"))?, PAYLOAD);
        Ok(())
    }),
    ("an unfinished first boot is tried again", || {
        for name in ["mios-models-firstboot", "mios-ai-firstboot"] {
            let service = text(&format!("usr/lib/systemd/system/{name}.service"));
            let timer = text(&format!("usr/lib/systemd/system/{name}.timer"));
            assert_eq!(
                unit_values(service, "Service", "Type"),
                ["oneshot"],
                "{name}"
            );
            // A service that stays active would never let the timer start it again.
            for value in unit_values(service, "Service", "RemainAfterExit") {
                assert!(["no", "false", "off", "0"].contains(&value), "{name}");
            }
            let unit = format!("{name}.service");
            assert_eq!(unit_values(timer, "Timer", "Unit"), [unit]);
            assert_eq!(
                unit_values(timer, "Timer", "OnUnitInactiveSec").len(),
                1,
                "{name}"
            );
        }
        Ok(())
    }),
    ("the last build step enables system and user units", || {
        if !installed("systemctl") {
            return skip("no systemctl");
        }
        let script = text("automation/88-finalize.sh");
        let commands: Vec<&str> = script
            .lines()
            .filter(|line| line.starts_with("systemctl ") && line.contains("preset-all"))
            .collect();
        assert_eq!(commands.len(), 2);
        let image = tree(&[
            "usr/lib/systemd/system/mios-models-firstboot.service",
            "usr/lib/systemd/system/mios-models-firstboot.timer",
            "usr/lib/systemd/system-preset/90-mios.preset",
            "usr/lib/systemd/user/mios-launcher.service",
            "usr/lib/systemd/user-preset/90-mios.preset",
        ]);
        let enabled = |unit: &str| image.path().join("etc/systemd").join(unit).is_symlink();
        let timer = "system/timers.target.wants/mios-models-firstboot.timer";
        let user = "user/default.target.wants/mios-launcher.service";
        let (global, system): (Vec<&str>, Vec<&str>) =
            commands.iter().partition(|line| line.contains("--global"));
        // The system presets alone leave the user's services off.
        for (command, after) in [(system[0], (true, false)), (global[0], (true, true))] {
            let words = command.split_whitespace().skip(1);
            run("systemctl")
                .args(["--root"])
                .args([image.path()])
                .args(words)
                .ok()?;
            assert_eq!((enabled(timer), enabled(user)), after, "{command}");
        }
        Ok(())
    }),
    ("heavy weights come only with their engine", || {
        let script = text("usr/libexec/mios/mios-ai-firstboot");
        let from = script
            .find("_heavy_engine=\"${MIOS_AI_HEAVY_ENGINE:-}\"")
            .unwrap();
        let to = script.find("VLLM_DIR=").unwrap();
        let choice = format!("{}\nprintf '%s' \"$VLLM_MODEL\"", &script[from..to]);
        let dir = tempfile::tempdir()?;
        let getter = stand_in(
            dir.path(),
            "toml-get",
            "#!/bin/sh\ncase \"$1.$2\" in\nai.heavy_engine) printf %s \"$ENGINE\" ;;\n\
             ai.vllm.enable) printf %s \"$ENABLED\" ;;\nai.sglang.bake_model) printf synthetic/weights ;;\n\
             *) exit 1 ;;\nesac\n",
        );
        for (engine, enabled, chosen, wanted) in [
            ("vllm", "false", "", ""),
            ("vllm", "true", "", "synthetic/weights"),
            ("vllm", "false", "operator/selected", "operator/selected"),
            ("sglang", "false", "operator/selected", "operator/selected"),
            ("llamacpp", "true", "", ""),
            ("llamacpp", "true", "operator/stale", ""),
            ("llamacpp-vulkan", "true", "operator/stale", ""),
            ("auto", "true", "operator/stale", ""),
        ] {
            let fetched = run("bash")
                .args(["-c", &choice])
                .env("MIOS_TOML_GET", &getter)
                .env("MIOS_SGLANG_BAKE_MODEL", chosen)
                .env("ENGINE", engine)
                .env("ENABLED", enabled)
                .ok()?;
            assert_eq!(
                fetched, wanted,
                "{engine} enabled={enabled} chosen={chosen}"
            );
        }
        Ok(())
    }),
    ("the lanes share the models read-only", || {
        let volumes = |lane: &str| -> Vec<&str> {
            let volumes = setting(&["containers", lane, "Container", "Volume"]);
            volumes
                .as_array()
                .unwrap()
                .iter()
                .filter_map(toml::Value::as_str)
                .collect()
        };
        for lane in ["mios-cpu-node", "mios-llm-light", "mios-llm-worker@"] {
            let volumes = volumes(lane);
            let models: Vec<_> = volumes.iter().filter(|v| v.contains(":/models:")).collect();
            assert!(
                models.len() == 1 && models[0].ends_with(":/models:ro"),
                "{lane}: {models:?}"
            );
        }
        let light = volumes("mios-llm-light");
        assert!(light
            .iter()
            .any(|v| v.contains("/slots") && v.ends_with(":Z")));
        // The backend's drop-in mounts the model map there, so the base unit must not.
        assert!(!light.iter().any(|v| v.contains(":/app/config.yaml")));
        for (name, backend) in setting(&["llamacpp", "light_backends"]).as_table().unwrap() {
            let map = backend["config"].as_str().unwrap();
            assert!(
                map.starts_with("/usr/share/mios/llamacpp/"),
                "{name}: {map}"
            );
        }
        Ok(())
    }),
    ("the CPU node has an image setting of its own", || {
        assert!(setting(&["image", "sidecars", "llm_light_cpu"]).is_str());
        let node = quadlet("mios-cpu-node")?;
        assert_eq!(
            unit_values(&node, "Container", "Image"),
            ["example.invalid/cpu"]
        );
        has(&node, &["--n-gpu-layers 0 "])
    }),
    ("the hardware profile command answers and refuses", || {
        let profile = || miosd("mios-hardware-profile").args(["--emulate", "nas"]);
        for (option, said) in [
            ("--help", "--emulate"),
            ("--tier", "nas"),
            ("--json", "\"tier\": \"nas\""),
            ("--env", "export MIOS_HARDWARE_TIER='nas'"),
            ("--enroll-test", "\"passed\": true"),
        ] {
            let done = built(profile().args([option]))?;
            assert_eq!(done.code, 0, "{option}: {done:?}");
            has(&done.out, &[said])?;
        }
        profile()
            .args(["--emulate", "no-such-tier"])
            .refused("invalid choice: 'no-such-tier'")?;
        let graphics = || miosd("mios-hardware-profile").args(["--graphics"]);
        for (display, error) in [
            ("", "no local X11 or Xwayland display selected"),
            ("other-host:0", "no local X11 or Xwayland display selected"),
            // No X server has this number, so the probe fails with or without glxinfo.
            (":65000", "/usr/bin/glxinfo"),
        ] {
            let seen = graphics()
                .args(["--require-accelerated"])
                .env("DISPLAY", display)
                .done()?;
            assert_eq!(seen.code, 1, "{display}: {seen:?}");
            let report: serde_json::Value = serde_json::from_str(&seen.out)?;
            assert!(report["glx"]["accelerated"].is_null(), "{display}");
            has(report["glx"]["error"].as_str().unwrap(), &[error])?;
        }
        let root = tempfile::tempdir()?;
        let apply = graphics().args(["--apply", "--root"]).args([root.path()]);
        let done = apply.done()?;
        assert_eq!(done.code, 2, "{done:?}");
        has(&done.err, &["cannot apply"])?;
        assert_eq!(fs::read_dir(root.path())?.count(), 0);
        Ok(())
    }),
    ("the installer writes only known settings", || {
        let script = text("build-mios.ps1");
        let line = script
            .lines()
            .find(|line| line.starts_with("for p in ") && line.ends_with("; do"));
        let emitted = text("usr/share/mios/reference/env-baseline.txt");
        let name = regex::Regex::new(r#""(MIOS_[A-Z0-9_]+)="#)?;
        let names: Vec<_> = name
            .captures_iter(line.ok_or("the list is gone")?)
            .collect();
        assert!(!names.is_empty());
        for name in names {
            let line = format!("{}=", &name[1]);
            assert!(emitted.lines().any(|l| l.starts_with(&line)), "{line}");
        }
        Ok(())
    }),
    ("retired backends are named only where registered", || {
        let tokens = setting(&["docs", "retired_backend_tokens"])
            .as_array()
            .unwrap();
        assert!(tokens.iter().any(|token| token.as_str() == Some("ollama")));
        let tokens = tokens
            .iter()
            .map(|token| regex::escape(token.as_str().unwrap()));
        let tokens = regex::Regex::new(&format!("(?i){}", tokens.collect::<Vec<_>>().join("|")))?;
        let mut found = files("^usr/(lib|libexec)/mios/");
        found.retain(|path| {
            let path = repo().join(path);
            !path.is_symlink() && fs::read_to_string(path).is_ok_and(|text| tokens.is_match(&text))
        });
        let mut sites = setting(&["docs", "retired_backend_sites"])
            .as_table()
            .unwrap()
            .clone();
        assert!(!sites.is_empty());
        let shipped = register_faults(&found, &sites);

        let planted = [
            "usr/libexec/mios/new",
            "usr/libexec/mios/gone",
            "usr/libexec/mios/odd",
        ];
        found.extend([planted[0], planted[2]]);
        sites.insert(planted[1].into(), "history".into());
        sites.insert(planted[2].into(), "bogus".into());
        let faults = register_faults(&found, &sites);
        for fault in [
            "not registered: usr/libexec/mios/new",
            "registered without need: usr/libexec/mios/gone",
            "unknown class \"bogus\": usr/libexec/mios/odd",
        ] {
            assert!(faults.iter().any(|f| f == fault), "{faults:?}");
        }
        assert_eq!(faults.len(), shipped.len() + 3);
        if !shipped.is_empty() {
            return Err(shipped.join("\n").into());
        }
        Ok(())
    }),
    ("traces go to the current collector", || {
        let image = setting(&["image", "sidecars", "otelcol"]).as_str().unwrap();
        let unit = setting(&["containers", "mios-otelcol", "Container"]);
        // Jaeger v1 is out of support; its settings and its all-in-one image must not return.
        let current = [
            "jaegertracing/jaeger:2.",
            "otel/opentelemetry-collector-contrib",
        ];
        assert!(current.iter().any(|name| image.contains(name)), "{image}");
        has(unit["Image"].as_str().unwrap(), &[image])?;
        has(
            unit["Exec"].as_str().unwrap(),
            &["MIOS_PORTS_OTELCOL_OTLP", "MIOS_PORTS_OTELCOL_UI"],
        )?;
        for variable in unit["Environment"].as_array().unwrap() {
            assert!(!variable.as_str().unwrap().starts_with("COLLECTOR_OTLP"));
        }
        lacks(
            text("usr/share/mios/mios.toml"),
            &["jaegertracing/all-in-one"],
        )?;
        let key = setting(&["observability", "genai_semconv"]).as_str();
        assert_eq!(key, Some("gen_ai.provider.name"));
        let heavy = setting(&[
            "containers",
            "mios-llm-heavy",
            "engine",
            "vllm",
            "Container",
            "Exec",
        ]);
        let heavy = heavy.as_str().unwrap();
        has(
            heavy,
            &["--otlp-traces-endpoint ${MIOS_OBSERVABILITY_OTEL_ENDPOINT:-"],
        )?;
        lacks(heavy, &["--otlp-traces-endpoint http"])
    }),
    ("piper installs only the published wheel", || {
        let container = text("usr/share/mios/piper/Containerfile");
        has(
            container,
            &["install-piper.py \"${MIOS_SERVICES_PIPER_VERSION}\""],
        )?;
        lacks(container, &["pip install \"piper-tts[http]=="])?;
        let wheel = "piper_tts-1.9.2-cp39-abi3-manylinux_2_17_x86_64.whl";
        for genuine in [true, false] {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let pip = "#!/bin/sh\necho \"$*\" >>\"$ROOT/log\"\n\
                       [ \"$1\" != download ] || printf 'GGUF good' >\"$5/$WHEEL\"\n";
            let pip = stand_in(root, "pip", pip);
            let sha = if genuine {
                PAYLOAD_SHA256.into()
            } else {
                "1".repeat(64)
            };
            let index = serde_json::json!({
                "info": { "version": "1.9.2" },
                "urls": [
                    { "filename": wheel, "digests": { "sha256": sha } },
                    { "filename": "piper_tts-1.9.2.tar.gz", "digests": { "sha256": "0".repeat(64) } },
                ],
            });
            write(&root.join("index/piper-tts/json"), &index.to_string());
            let record = root.join("record");
            let done = run("python3")
                .args(["usr/share/mios/piper/install-piper.py", "latest"])
                .args([&record])
                .env("MIOS_PYPI_JSON", format!("file://{}/index", root.display()))
                .env("PIPER_PIP", &pip)
                .env("ROOT", root)
                .env("WHEEL", wheel)
                .done()?;
            let log = fs::read_to_string(root.join("log"))?;
            let calls: Vec<&str> = log.lines().collect();
            assert!(calls[0].starts_with("download --no-deps --only-binary=:all: --dest "));
            assert!(calls[0].ends_with(" piper-tts==1.9.2"), "{log}");
            if !genuine {
                assert_eq!((done.code, calls.len()), (3, 1), "{done:?}{log}");
                assert!(!record.exists());
                has(&done.err, &["INTEGRITY"])?;
                continue;
            }
            assert_eq!((done.code, calls.len()), (0, 2), "{done:?}{log}");
            assert!(calls[1].starts_with("install "), "{log}");
            assert!(calls[1].ends_with(&format!("{wheel}[http]")), "{log}");
            let record: serde_json::Value = serde_json::from_str(&fs::read_to_string(record)?)?;
            for (key, value) in [
                ("version", "1.9.2"),
                ("requested", "latest"),
                ("file", wheel),
                ("sha256", PAYLOAD_SHA256),
            ] {
                assert_eq!(record[key], value);
            }
        }
        Ok(())
    }),
    ("the speech engines use the model in their image", || {
        for (engine, folder) in [
            ("piper", "/usr/share/piper/voices"),
            ("whisper", "/app/models"),
        ] {
            let shipped = Speech::shipped(engine)?;
            assert!(
                shipped.faults().is_empty(),
                "{engine}: {:?}",
                shipped.faults()
            );
            let store = format!("/var/lib/mios/{engine}");
            let above = folder.rsplit_once('/').unwrap().0;
            let (host, hidden) = ("mounts the host store", "hides the model");
            for (line, faults) in [
                (
                    format!("Volume={store}/models:/models:ro,Z"),
                    &[host, hidden][..],
                ),
                (format!("Volume={store}:/data:ro,Z"), &[host]),
                (format!("Volume=/srv/mios/{engine}:/data:ro,Z"), &[host]),
                (
                    format!("Volume=/var/lib//mios/x/.././{engine}:/data:ro,Z"),
                    &[host],
                ),
                (
                    format!("Volume={store}/models:{folder}:ro,Z"),
                    &[host, hidden],
                ),
                (
                    format!("Volume=mios-{engine}-models:{folder}/sub:Z"),
                    &[hidden],
                ),
                (format!("Volume=/opt/x:{above}:ro,Z"), &[hidden]),
                (
                    format!("Mount=type=bind,source={store},target={folder}"),
                    &[host, hidden],
                ),
                (
                    format!("Mount=type=bind,src=/srv/x,dst={folder}"),
                    &[host, hidden],
                ),
                (format!("Tmpfs={folder}"), &[hidden]),
                (format!("Tmpfs={above}"), &[hidden]),
            ] {
                shipped
                    .mounting(&line)
                    .names(faults)
                    .map_err(|e| format!("{line}: {e}"))?;
            }
            shipped
                .with(
                    "[Unit]\n",
                    &format!("[Unit]\nAssertPathExists={store}/models/x\n"),
                )
                .names(&["asserts /var/lib/mios/"])?;
            let mut broken = shipped.clone();
            broken.tmpfiles += &format!("\nd {store}/models 0755 root root -\n");
            for key in ["model_dir", "model"] {
                broken.settings.insert(key.into(), store.as_str().into());
            }
            broken.names(&["tmpfiles makes", "setting model_dir", "setting model names"])?;
        }

        let piper = Speech::shipped("piper")?;
        piper
            .with(
                "Exec=-m en_US-lessac-medium --data-dir /usr/share/piper/voices",
                "Exec=--model /models/x.onnx",
            )
            .names(&["speaks with /models/x.onnx"])?;
        piper
            .with("--data-dir /usr/share", "--data-dir /var/lib")
            .names(&["looks for its voice in /var/lib/piper/voices"])?;
        for step in [
            "--download-dir /usr/share/piper/voices",
            "test -s \"/usr/share/piper/voices",
        ] {
            let mut unbaked = piper.clone();
            let moved = step.replace("/usr/share/piper", "/tmp");
            unbaked.containerfile = unbaked.containerfile.replacen(step, &moved, 1);
            unbaked.names(&["the image build lacks"])?;
        }
        let whisper = Speech::shipped("whisper")?;
        whisper
            .with("--model /app/models/", "--model /models/")
            .names(&["loads /models/"])?;
        for (old, new) in [
            ("WorkingDir=/tmp", "WorkingDir=/app"),
            ("--tmp-dir /tmp", "--tmp-dir /app"),
            ("Tmpfs=/tmp:rw,", "Tmpfs=/other:rw,"),
        ] {
            whisper.with(old, new).names(&["no writable /tmp"])?;
        }
        Ok(())
    }),
];
#[test]
fn ai_models_baking() {
    table(CASES);
}
