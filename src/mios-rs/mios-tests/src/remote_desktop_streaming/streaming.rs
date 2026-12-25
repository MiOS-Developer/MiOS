// AI-hint: Tests of game and screen streaming: ports, launch hints, encoders and seats.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/remote_desktop_streaming.rs
use crate::support::*;
use serde_json::json;
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};
use toml::Value;

const STREAM_HOST: &str = "stream-host";
/// Sunshine's fixed offsets from its base port.
const SUNSHINE: [(&str, i64); 7] = [
    ("sunshine_https", -5),
    ("sunshine", 0),
    ("sunshine_web", 1),
    ("sunshine_video", 9),
    ("sunshine_control", 10),
    ("sunshine_audio", 11),
    ("sunshine_rtsp", 21),
];
/// The ports Steam's clients assume.
const STEAM: [(&str, i64); 3] = [
    ("steam_remote_play", 27036),
    ("steam_stream_tcp", 27037),
    ("steam_stream_udp", 27031),
];

/// A string or a list of strings, as a set.
fn words(value: Option<&Value>) -> BTreeSet<&str> {
    match value {
        Some(Value::String(one)) => [one.as_str()].into(),
        Some(Value::Array(all)) => all.iter().filter_map(Value::as_str).collect(),
        _ => BTreeSet::new(),
    }
}
fn at<'a>(data: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(data, |here, key| here.get(key))
}
/// What is wrong with the declared streaming hardware and the Selkies lane.
fn problems(data: &Value) -> Vec<&'static str> {
    let at = |path: &str| at(data, path);
    let text = |path: &str| at(path).and_then(Value::as_str).unwrap_or_default();
    let mut found = Vec::new();
    let mut rule = |holds: bool, what| {
        if !holds {
            found.push(what);
        }
    };

    let needs = "streaming.requirements";
    let unit = text(&format!("{needs}.container"));
    let devices = words(at(&format!("containers.{unit}.Container.AddDevice")));
    let devices: BTreeSet<_> = devices.iter().filter(|d| d.starts_with("/dev/")).collect();
    let declared = words(at(&format!("{needs}.devices")));
    let required = words(at(&format!("blade.requires.{unit}")));
    let capability = text(&format!("{needs}.capability"));
    rule(
        !declared.is_empty() && devices == declared.iter().collect(),
        "devices differ",
    );
    rule(required.contains(capability), "not gated on its capability");
    rule(
        at(&format!("blade.hardware_caps.{capability}")).is_some(),
        "capability without a hardware proof",
    );
    rule(
        at(&format!("{needs}.software_encoding.supported")) == Some(&false.into()),
        "software encoding",
    );
    rule(
        text(&format!("{needs}.on_missing")).contains("{missing}"),
        "message does not name what is missing",
    );
    rule(
        at(text(&format!("{needs}.cdi_device"))) == Some(&"nvidia.com/gpu=all".into()),
        "CDI device",
    );
    let vendors = words(at("streaming.encoder.vendors"));
    let vendor = text(&format!("{needs}.cdi_vendor"));
    rule(vendors.contains(vendor), "CDI vendor");

    let mode = text("remote.selkies.mode");
    rule(
        at("remote.selkies.enabled").is_some_and(Value::is_bool),
        "Selkies switch",
    );
    rule(["auto", "always", "off"].contains(&mode), "Selkies mode");
    let fallback = text("remote.selkies.fallback");
    rule(
        !fallback.is_empty() && at(&format!("remote.transports.{fallback}")).is_some(),
        "Selkies fallback",
    );
    let lane = "containers.mios-selkies";
    let gate = text(&format!("{lane}.Unit.ConditionPathExists"));
    rule(
        mode != "auto" || (!gate.is_empty() && gate == text("remote.selkies.gpu_device")),
        "Selkies starts without its GPU",
    );
    let environment = words(at(&format!("{lane}.Container.Environment")));
    rule(
        environment.contains("SELKIES_ENCODER=nvh264enc")
            && text("remote.selkies.encoder") == "nvh264enc",
        "Selkies encoder",
    );
    found
}

/// mios-gpu-passthrough --sunshine-only with its own settings, CDI folder and one logged-in user.
struct Gpu {
    dir: tempfile::TempDir,
    drop_in: PathBuf,
}
const MANAGED: &str = "# Managed by mios-gpu-passthrough: Sunshine CDI; preserve base AddDevice entries.\n[Container]\n";
const CARD: &str = "AddDevice=nvidia.com/gpu=all\n";
impl Gpu {
    fn new() -> Gpu {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path();
        let log = "printf '%s\\n' \"$*\" >>\"$COMMANDS\"";
        for (name, script) in [
            ("toml-get", "cat \"$SSOT/$2\"".to_owned()),
            (
                "systemctl",
                format!("{log}\necho 'user@1000.service loaded active running User Manager'"),
            ),
            (
                "getent",
                "echo operator:x:1000:1000::/home/operator:/bin/bash".into(),
            ),
            ("id", "echo 1000".into()),
            ("setpriv", format!("{log}\nexit \"$RELOAD\"")),
        ] {
            stand_in(&top.join("bin"), name, &format!("#!/bin/sh\n{script}\n"));
        }
        fs::create_dir(top.join("cdi")).unwrap();
        let gpu = Gpu {
            drop_in: top.join("users/mios-sunshine.container.d/20-mios-cdi.conf"),
            dir,
        };
        gpu.set("services.sunshine", json!({"cdi_vendors": ["nvidia"]}));
        gpu.set("gpu.vendors", json!({}));
        gpu.set(
            "gpu.cdi",
            json!({
                "nvidia": {"device": "nvidia.com/gpu=all", "specs": ["nvidia.yaml"]},
                "amd": {"device": "amd.com/gpu=all", "specs": ["amd.json"]},
            }),
        );
        gpu
    }
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn set(&self, section: &str, value: serde_json::Value) {
        write(&self.path("ssot").join(section), &value.to_string());
    }
    /// Writes a spec; `edits` go on top of a sound one, whose only node is /dev/null.
    fn spec(&self, edits: serde_json::Value) {
        let nodes = edits.get("deviceNodes").cloned();
        let nodes = nodes.unwrap_or(json!([{"path": "/dev/null"}]));
        let spec = json!({
            "cdiVersion": "0.6.0", "kind": "nvidia.com/gpu",
            "devices": [{"name": "all", "containerEdits": {"deviceNodes": nodes}}],
            "containerEdits": {"mounts": edits.get("mounts").unwrap_or(&json!([])), "hooks": edits.get("hooks").unwrap_or(&json!([]))},
        });
        write(&self.path("cdi/nvidia.yaml"), &spec.to_string());
        self.mode(0o644);
    }
    fn mode(&self, mode: u32) {
        let mode = fs::Permissions::from_mode(mode);
        fs::set_permissions(self.path("cdi/nvidia.yaml"), mode).unwrap();
    }
    fn run(&self, reload: &str) -> Done {
        run("bash")
            .args(["usr/libexec/mios/mios-gpu-passthrough", "--sunshine-only"])
            .path_first(&self.path("bin"))
            .env("_MIOS_TOML_GET", self.path("bin/toml-get"))
            .env("SSOT", self.path("ssot"))
            .env("COMMANDS", self.path("commands"))
            .env("RELOAD", reload)
            .env("MIOS_CDI_DIR", self.path("cdi"))
            .env("MIOS_USER_QUADLET_DIR", self.path("users"))
            .env("MIOS_GPU_PASSTHROUGH_CONF", self.path("absent"))
            .done()
            .unwrap()
    }
    fn written(&self) -> String {
        fs::read_to_string(&self.drop_in).unwrap()
    }
    fn commands(&self) -> String {
        fs::read_to_string(self.path("commands")).unwrap()
    }
}
const RELOAD: &str = "--reuid=1000 --regid=1000 --init-groups -- env XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus systemctl --user daemon-reload\n";

/// A root with the three capability drop-ins and these settings.
fn blade_root(settings: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let share = root.path().join("usr/share/mios");
    write(&share.join("mios.toml"), settings);
    for cap in ["service-plane", STREAM_HOST, "gpu-serving"] {
        let marker = format!("[Unit]\nConditionPathExists=/etc/mios/blade.d/{cap}\n");
        write(&share.join(format!("dropins/blade-{cap}.conf")), &marker);
    }
    root
}
fn fan_out(root: &Path) -> Run {
    run("bash")
        .args(["automation/48-mios-dropin-fanout.sh"])
        .env("MIOS_QUADLET_DEPLOY_ROOT", root)
}

pub const CASES: &[Case] = &[
    (
        "streaming is granted only where an encoder can be proven",
        || {
            let blade = setting(&["blade"]);
            let grants = |name: &str| words(blade["archetypes"].get(name)).contains(STREAM_HOST);
            let all = blade["archetypes"].as_table().unwrap();
            let granted: BTreeSet<&str> = all
                .keys()
                .map(String::as_str)
                .filter(|n| grants(n))
                .collect();
            assert_eq!(granted, ["compute", "desktop", "hybrid"].into());
            assert!(
                all["endpoint"].as_array().unwrap().is_empty(),
                "a seat grants nothing"
            );
            // A WSL guest with a GPU gets a role that grants streaming, so only the proof withholds it.
            assert!(grants(blade["wsl_gpu_fallback"].as_str().unwrap()));
            assert!(!grants(blade["fallback"].as_str().unwrap()));
            assert_eq!(
                blade["hardware_caps"][STREAM_HOST].as_str(),
                Some("gpu-encoder")
            );
            assert_eq!(
                blade["hardware_caps"]["gpu-serving"].as_str(),
                Some("gpu-vram")
            );
            assert_eq!(
                setting(&["streaming", "capability"]).as_str(),
                Some(STREAM_HOST)
            );
            assert_eq!(
                words(blade["requires"].get("mios-sunshine")),
                ["service-plane", STREAM_HOST].into()
            );
            assert!(words(Some(setting(&["quadlets", "scope", "user"]))).contains("mios-sunshine"));
            // role-apply compares these with what sysfs prints.
            let vendor = regex::Regex::new("^0x[0-9a-f]{4}$")?;
            let vendors = words(Some(setting(&["streaming", "encoder", "vendors"])));
            assert!(vendors.iter().all(|v| vendor.is_match(v)), "{vendors:?}");
            assert!(
                vendors.contains("0x1002"),
                "AMD encodes on two of the fleet's Blades"
            );
            Ok(())
        },
    ),
    (
        "capability drop-ins of a user Quadlet land in the user manager's folder",
        || {
            let requires = "[blade.requires]\nmios-sunshine = [\"service-plane\", \"stream-host\"]\nmios-llm-heavy = [\"gpu-serving\", \"service-plane\"]\n[quadlets.scope]\nuser = [\"mios-sunshine\"]\n";
            let root = blade_root(requires);
            fan_out(root.path()).ok()?;
            let units = root.path().join("usr/lib/systemd");
            let names = |folder: &str| -> BTreeSet<String> {
                let found = fs::read_dir(units.join(folder)).unwrap();
                found
                    .map(|e| e.unwrap().file_name().into_string().unwrap())
                    .collect()
            };
            assert_eq!(names("user"), ["mios-sunshine.service.d".into()].into());
            assert_eq!(names("system"), ["mios-llm-heavy.service.d".into()].into());
            assert_eq!(
                names("user/mios-sunshine.service.d"),
                [
                    "50-blade-service-plane.conf".into(),
                    "50-blade-stream-host.conf".into()
                ]
                .into()
            );
            assert!(names("system/mios-llm-heavy.service.d").contains("50-blade-gpu-serving.conf"));
            let written = fs::read_to_string(
                units.join("user/mios-sunshine.service.d/50-blade-stream-host.conf"),
            )?;
            assert_eq!(
                unit_values(&written, "Unit", "ConditionPathExists"),
                ["/etc/mios/blade.d/stream-host"]
            );

            fs::remove_file(
                root.path()
                    .join("usr/share/mios/dropins/blade-stream-host.conf"),
            )?;
            fan_out(root.path()).refused("capability drop-in not found")?;
            Ok(())
        },
    ),
    (
        "the stream ports follow Sunshine's offsets and Steam's fixed numbers",
        || {
            let ports = setting(&["ports"]);
            let port = |key: &str| ports[key].as_integer().unwrap();
            let band = &ports["categories"]["stream"];
            let (first, members) = (
                band["base"].as_integer().unwrap(),
                band["members"].as_array().unwrap(),
            );
            assert_eq!(band["stride"].as_integer(), Some(1));
            for (key, offset) in SUNSHINE {
                assert_eq!(port(key), port("sunshine") + offset, "{key}");
                assert_eq!(members[(port(key) - first) as usize].as_str(), Some(key));
            }
            // The other slots, Sunshine's unused microphone stream among them, stay empty.
            assert_eq!(
                members.iter().filter(|m| m.as_str() != Some("")).count(),
                SUNSHINE.len()
            );
            assert_eq!(band["pinned"].as_table().unwrap().len(), STEAM.len());
            for (key, number) in STEAM {
                assert_eq!(
                    (port(key), band["pinned"][key].as_integer()),
                    (number, Some(number)),
                    "{key}"
                );
            }
            Ok(())
        },
    ),
    (
        "every stream port is opened on the tailnet alone or stays local",
        || {
            let declared: BTreeSet<&str> =
                SUNSHINE.iter().chain(&STEAM).map(|(key, _)| *key).collect();
            let hosts = setting(&["streaming", "hosts"]).as_table().unwrap();
            let listed = |kind| hosts.values().flat_map(move |host| words(host.get(kind)));
            let named: BTreeSet<&str> = ["tcp", "udp", "local_only"]
                .into_iter()
                .flat_map(listed)
                .flat_map(|e| e.split(".."))
                .collect();
            assert_eq!(named, declared);
            for public in [
                &["firewall", "open_ports"][..],
                &["firewall", "windows", "expose"],
            ] {
                let open = words(Some(setting(public)));
                assert!(
                    !open.is_empty() && open.is_disjoint(&declared),
                    "{public:?}"
                );
            }
            let tailnet: Vec<&str> = setting(&["streaming", "tailnet_cidrs"])
                .as_str()
                .unwrap()
                .split('.')
                .collect();
            assert!(words(Some(setting(&tailnet))).contains("100.64.0.0/10"));
            Ok(())
        },
    ),
    (
        "the stream firewall runs at every boot, after the role is known",
        || {
            let unit = text("usr/lib/systemd/system/mios-stream-firewall.service");
            assert_eq!(
                unit_values(unit, "Service", "ExecStart"),
                ["/usr/bin/mios-gen stream-firewall --root / --apply"]
            );
            assert_eq!(unit_values(unit, "Service", "Type"), ["oneshot"]);
            let after: BTreeSet<&str> = unit_values(unit, "Unit", "After")
                .iter()
                .flat_map(|v| v.split_whitespace())
                .collect();
            assert!(
                after.is_superset(&["firewalld.service", "mios-role.service"].into()),
                "{after:?}"
            );
            let preset = text("usr/lib/systemd/system-preset/90-mios.preset");
            assert!(preset
                .lines()
                .any(|line| line == "enable mios-stream-firewall.service"));
            // A host that lost the capability must still close what is open.
            assert!(setting(&["blade", "requires"])
                .get("mios-stream-firewall")
                .is_none());
            let steps = setting(&["generation", "sync", "steps"])
                .as_array()
                .unwrap();
            let mut calls = steps
                .iter()
                .filter_map(|s| s.get("calls")?.as_array())
                .flatten();
            let render = Value::from(vec!["stream-firewall", "--root", "{root}"]);
            assert!(
                calls.any(|call| call.get("args") == Some(&render)),
                "not rendered by the sync"
            );
            Ok(())
        },
    ),
    (
        "every streaming host says how to open it, and the manual names the contract",
        || {
            let manual = text("usr/share/doc/mios/manual/ch80-hardware-video-encoding.md");
            for (name, host) in setting(&["streaming", "hosts"]).as_table().unwrap() {
                for hint in ["launch_uri", "launch_cli", "launch_help"] {
                    let filled = host
                        .get(hint)
                        .and_then(Value::as_str)
                        .is_some_and(|t| !t.trim().is_empty());
                    assert!(filled, "{name}: {hint}");
                    has(manual, &[hint])?;
                }
                has(manual, &[host["launch_uri"].as_str().unwrap()])?;
            }
            let sunshine = setting(&["streaming", "hosts", "mios-sunshine"]);
            assert_eq!(sunshine["launch_port"].as_str(), Some("sunshine"));
            has(sunshine["launch_uri"].as_str().unwrap(), &["{host}"])?;
            let variable = "MIOS_STREAMING_HOSTS_MIOS_SUNSHINE_LAUNCH_URI";
            has(text("usr/share/mios/names.generated.txt"), &[variable])?;
            has(
                manual,
                &[
                    "[streaming].capability",
                    "launch_port",
                    "mios-gen stream-hints",
                    "mios.stream.launch_hint",
                    "\"requires\"",
                    variable,
                ],
            )
        },
    ),
    (
        "Sunshine and its health check use the configured ports",
        || {
            let sunshine = setting(&["containers", "mios-sunshine", "Container"]);
            let (command, health) = (
                sunshine["Exec"].as_str().unwrap(),
                sunshine["HealthCmd"].as_str().unwrap(),
            );
            assert_eq!(command, "capture=portal port=${MIOS_PORTS_SUNSHINE}");
            has(
                health,
                &["https://localhost:${MIOS_PORTS_SUNSHINE_WEB}/api/configLocale"],
            )?;
            for key in ["sunshine", "sunshine_web"] {
                lacks(
                    &format!("{command}{health}"),
                    &[&setting(&["ports", key]).to_string()],
                )?;
            }
            // The rendered Quadlet keeps these names until the image build fills them in.
            let kept = words(Some(setting(&["generator", "placeholders"])));
            assert!(kept.is_superset(&["MIOS_PORTS_SUNSHINE", "MIOS_PORTS_SUNSHINE_WEB"].into()));
            Ok(())
        },
    ),
    (
        "streaming hardware and the Selkies lane are declared soundly",
        || {
            let sections = ["blade", "containers", "gpu", "remote", "streaming"];
            let shipped = sections.map(|name| (name.to_owned(), setting(&[name]).clone()));
            let shipped = Value::Table(shipped.into_iter().collect());
            assert_eq!(problems(&shipped), [""; 0]);
            assert_eq!(
                at(&shipped, "remote.selkies.enabled"),
                Some(&false.into()),
                "opt-in"
            );
            assert_eq!(at(&shipped, "remote.selkies.fallback"), Some(&"vnc".into()));
            assert_eq!(at(&shipped, "remote.vnc.enabled"), Some(&true.into()));
            let declared = words(at(&shipped, "streaming.requirements.devices"));
            assert_eq!(declared, ["/dev/dri", "/dev/uinput"].into());

            let words = |all: &[&str]| Some(Value::from(all.to_vec()));
            let sunshine = "containers.mios-sunshine.Container.AddDevice";
            for (path, value, want) in [
                (
                    "blade.requires.mios-sunshine",
                    words(&["service-plane"]),
                    &["not gated on its capability"][..],
                ),
                (
                    "blade.hardware_caps.stream-host",
                    None,
                    &["capability without a hardware proof"],
                ),
                (sunshine, words(&["/dev/dri"]), &["devices differ"]),
                (
                    sunshine,
                    words(&["/dev/dri", "/dev/uinput", "/dev/kvm"]),
                    &["devices differ"],
                ),
                (
                    "streaming.requirements.software_encoding.supported",
                    Some(true.into()),
                    &["software encoding"],
                ),
                (
                    "streaming.requirements.on_missing",
                    Some("no GPU".into()),
                    &["message does not name what is missing"],
                ),
                (
                    "streaming.requirements.cdi_vendor",
                    Some("0x1af4".into()),
                    &["CDI vendor"],
                ),
                ("gpu.cdi.nvidia.device", None, &["CDI device"]),
                ("remote.selkies.mode", Some("x".into()), &["Selkies mode"]),
                (
                    "remote.selkies.fallback",
                    Some("nope".into()),
                    &["Selkies fallback"],
                ),
                (
                    "containers.mios-selkies.Unit.ConditionPathExists",
                    None,
                    &["Selkies starts without its GPU"],
                ),
                (
                    "containers.mios-selkies.Container.Environment",
                    None,
                    &["Selkies encoder"],
                ),
                (
                    "remote.selkies",
                    None,
                    &[
                        "Selkies switch",
                        "Selkies mode",
                        "Selkies fallback",
                        "Selkies encoder",
                    ],
                ),
            ] {
                let mut broken = shipped.clone();
                let (table, key) = path.rsplit_once('.').unwrap();
                let table = table
                    .split('.')
                    .fold(&mut broken, |here, key| &mut here[key]);
                let table = table.as_table_mut().unwrap();
                let old = match value {
                    Some(value) => table.insert(key.into(), value),
                    None => table.remove(key),
                };
                assert!(old.is_some(), "{path} is not a setting");
                assert_eq!(problems(&broken), want, "{path}");
            }
            Ok(())
        },
    ),
    (
        "Sunshine gets the NVIDIA card only from a sound CDI spec",
        || {
            type Change = fn(&Gpu);
            let cases: &[(&str, Change, &str, &str)] = &[
                ("sound", |g| g.spec(json!({})), CARD, "1 CDI selection"),
                ("absent", |_| (), "", "0 CDI selection"),
                (
                    "AMD only",
                    |g| {
                        write(
                            &g.path("cdi/amd.json"),
                            r#"{"kind":"amd.com/gpu","devices":[{"name":"all"}]}"#,
                        )
                    },
                    "",
                    "0 CDI selection",
                ),
                (
                    "switched off",
                    |g| {
                        g.spec(json!({}));
                        g.set("gpu.vendors", json!({"nvidia": false}))
                    },
                    "",
                    "0 CDI selection",
                ),
                (
                    "no node",
                    |g| g.spec(json!({"deviceNodes": []})),
                    "",
                    "has no host device nodes",
                ),
                (
                    "a file as node",
                    |g| g.spec(json!({"deviceNodes": [{"path": g.path("bin/id")}]})),
                    "",
                    "not a character device",
                ),
                (
                    "missing node",
                    |g| g.spec(json!({"deviceNodes": [{"path": g.path("gone")}]})),
                    "",
                    "No such file",
                ),
                (
                    "missing driver",
                    |g| g.spec(json!({"mounts": [{"hostPath": g.path("gone")}]})),
                    "",
                    "driver mount is absent",
                ),
                (
                    "missing hook",
                    |g| g.spec(json!({"hooks": [{"path": g.path("gone")}]})),
                    "",
                    "runtime hook is absent",
                ),
                (
                    "writable by all",
                    |g| {
                        g.spec(json!({}));
                        g.mode(0o666)
                    },
                    "",
                    "not a protected regular file",
                ),
                (
                    "a link",
                    |g| {
                        g.spec(json!({}));
                        fs::rename(g.path("cdi/nvidia.yaml"), g.path("spec")).unwrap();
                        symlink(g.path("spec"), g.path("cdi/nvidia.yaml")).unwrap();
                    },
                    "",
                    "not a protected regular file",
                ),
            ];
            for (name, change, card, said) in cases {
                let gpu = Gpu::new();
                change(&gpu);
                let done = gpu.run("0");
                assert_eq!(done.code, 0, "{name}: {done:?}");
                has(&done.err, &[said]).map_err(|e| format!("{name}: {e} in {}", done.err))?;
                assert_eq!(gpu.written(), format!("{MANAGED}{card}"), "{name}");
                assert!(
                    gpu.commands().ends_with(RELOAD),
                    "{name}: {}",
                    gpu.commands()
                );
                lacks(&gpu.commands(), &["restart"])?;
            }
            Ok(())
        },
    ),
    (
        "Sunshine's GPU drop-in is replaced only when it changes and only if it is ours",
        || {
            let gpu = Gpu::new();
            gpu.spec(json!({}));
            assert_eq!(gpu.run("1").code, 2, "a failed reload is reported");
            let file = fs::metadata(&gpu.drop_in)?.ino();
            assert_eq!(gpu.run("0").code, 0);
            assert_eq!(gpu.commands().matches(RELOAD).count(), 2, "and tried again");
            lacks(&gpu.commands(), &["restart"])?;
            assert_eq!(
                fs::metadata(&gpu.drop_in)?.ino(),
                file,
                "the same text is not written again"
            );

            gpu.set("services.sunshine", json!({"cdi_vendors": "nvidia"}));
            let done = gpu.run("0");
            assert_eq!(done.code, 2);
            has(&done.err, &["cdi_vendors must be a list"])?;
            assert_eq!(gpu.written(), format!("{MANAGED}{CARD}"));

            gpu.set("services.sunshine", json!({"cdi_vendors": ["nvidia"]}));
            let own = gpu.drop_in.with_file_name("90-operator.conf");
            write(&own, "[Container]\nAddDevice=/dev/video0\n");
            fs::remove_file(gpu.path("cdi/nvidia.yaml"))?;
            assert_eq!(gpu.run("0").code, 0);
            assert_eq!(gpu.written(), MANAGED);
            assert_eq!(
                fs::read_to_string(own)?,
                "[Container]\nAddDevice=/dev/video0\n"
            );

            let foreign = "[Container]\nAddDevice=operator.example/gpu=all\n";
            write(&gpu.drop_in, foreign);
            let done = gpu.run("0");
            assert_eq!(done.code, 2);
            has(&done.err, &["not managed by this helper"])?;
            assert_eq!(gpu.written(), foreign);
            Ok(())
        },
    ),
    ("an NVIDIA refresh updates Sunshine's card", || {
        assert_eq!(
            words(Some(setting(&["services", "sunshine", "cdi_vendors"]))),
            ["nvidia"].into()
        );
        let hook =
            text("usr/lib/systemd/system/nvidia-cdi-refresh.service.d/50-mios-sunshine.conf");
        assert_eq!(
            unit_values(hook, "Service", "ExecStartPost"),
            ["/usr/libexec/mios/mios-gpu-passthrough --sunshine-only"]
        );
        Ok(())
    }),
];
