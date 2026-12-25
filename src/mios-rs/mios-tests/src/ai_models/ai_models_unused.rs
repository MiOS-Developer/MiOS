// AI-hint: Tests of the models each inference lane serves, the compute device list and the 3D room's shipped choices.
// AI-related: usr/share/mios/llamacpp/mios-llm-light.yaml, usr/libexec/mios/ai/compute_devices.py, usr/share/mios/hyprland/patches/hypr3d-mios-crt.patch
use crate::support::*;
use serde_json::{json, Map, Value};
use std::{collections::HashSet, error::Error, fs, os::unix::fs::symlink};

const LANES: [&str; 2] = ["mios-llm-light.yaml", "mios-llm-light-cpu.yaml"];
fn lane(name: &str) -> &'static str {
    text(&format!("usr/share/mios/llamacpp/{name}"))
}

/// Every name a llama-swap file answers to: its models, their aliases and its peers' models.
fn served(file: &str) -> HashSet<&str> {
    let (mut part, mut list, mut names) = ("", "", HashSet::new());
    for line in file.lines().filter(|l| !l.trim_start().starts_with('#')) {
        let (depth, word) = (line.len() - line.trim_start().len(), line.trim());
        if let Some(item) = word.strip_prefix("- ") {
            if (part, list) == ("models", "aliases") || (part, list) == ("peers", "models") {
                names.insert(item.trim_matches('"'));
            }
        } else if let Some(key) = word.strip_suffix(':') {
            match (part, depth) {
                (_, 0) => part = key,
                ("models", 2) => {
                    names.insert(key.trim_matches('"'));
                }
                _ => list = key,
            }
        } else if word.contains(": ") {
            list = "";
        }
    }
    names
}

const NVIDIA: &str = "0000:01:00.0";
const AMD: &str = "0000:7a:00.0";
const NPU: &str = "0000:7b:00.1";
const SPARE: &str = "0000:02:00.0";
const DEVICES: &str = "usr/libexec/mios/ai/compute_devices.py";
const ASK: &str = "import json, sys, pathlib
sys.path.insert(0, 'usr/libexec/mios/ai')
import compute_devices as cd
ask = json.load(sys.stdin)
real = cd.devices(pathlib.Path(ask['root']), 4096, ask['nvidia'])
print(json.dumps([real, [cd.refused(saved, real) for saved in ask['saved']]]))";

/// A made-up /sys and /proc, and what the NVIDIA driver says.
struct Machine {
    root: tempfile::TempDir,
    nvidia: Map<String, Value>,
}
impl Machine {
    fn empty() -> Machine {
        let machine = Machine {
            root: tempfile::tempdir().unwrap(),
            nvidia: Map::new(),
        };
        machine.file("proc/sys/kernel/random/boot_id", "first-start");
        let memory = "MemTotal:       33554432 kB\nMemAvailable:   1 kB";
        machine.file("proc/meminfo", memory);
        machine
    }
    /// An NVIDIA card, the processor's own AMD graphics and an NPU.
    fn full() -> Machine {
        let mut machine = Machine::empty();
        machine.gpu(NVIDIA, "0x10de", "nvidia", 0);
        machine.nvidia.insert(NVIDIA.into(), json!(24564));
        machine.gpu(AMD, "0x1002", "amdgpu", 512);
        machine.pci(NPU, "0x1022", "amdxdna", "0x118000");
        let accel = machine.root.path().join("sys/class/accel/accel0");
        fs::create_dir_all(&accel).unwrap();
        let npu = machine.root.path().join("sys/bus/pci/devices").join(NPU);
        symlink(npu, accel.join("device")).unwrap();
        machine
    }
    fn file(&self, path: &str, content: &str) {
        write(&self.root.path().join(path), &format!("{content}\n"));
    }
    fn pci(&self, address: &str, vendor: &str, driver: &str, class: &str) {
        let device = format!("sys/bus/pci/devices/{address}");
        self.file(&format!("{device}/class"), class);
        self.file(&format!("{device}/vendor"), vendor);
        self.bind(address, driver);
    }
    fn gpu(&self, address: &str, vendor: &str, driver: &str, vram_mib: u64) {
        self.pci(address, vendor, driver, "0x030000");
        let device = format!("sys/bus/pci/devices/{address}");
        fs::create_dir_all(self.root.path().join(&device).join("drm/renderD128")).unwrap();
        if vram_mib > 0 {
            let bytes = (vram_mib << 20).to_string();
            self.file(&format!("{device}/mem_info_vram_total"), &bytes);
        }
    }
    fn bind(&self, address: &str, driver: &str) {
        let pci = self.root.path().join("sys/bus/pci");
        let (target, link) = (
            pci.join("drivers").join(driver),
            pci.join("devices").join(address).join("driver"),
        );
        fs::create_dir_all(&target).unwrap();
        fs::remove_file(&link).ok();
        symlink(target, link).unwrap();
    }
    /// What the machine has, and which entries of each saved list are refused.
    fn check(&self, saved: &[Value]) -> Result<(Vec<Value>, Vec<Value>), Box<dyn Error>> {
        let ask = json!({"root": self.root.path(), "nvidia": self.nvidia, "saved": saved});
        let answer = run("python3")
            .args(["-B", "-c", ASK])
            .input(&ask.to_string())
            .ok()?;
        Ok(serde_json::from_str(&answer)?)
    }
    fn devices(&self) -> Result<Vec<Value>, Box<dyn Error>> {
        Ok(self.check(&[])?.0)
    }
}
/// One fact of each device.
fn each<'a>(devices: &'a [Value], fact: &str) -> Vec<&'a Value> {
    devices.iter().map(|device| &device[fact]).collect()
}
/// The device with some facts replaced.
fn but(device: &Value, facts: Value) -> Value {
    let mut changed = device.clone();
    let facts = facts.as_object().unwrap().clone();
    changed.as_object_mut().unwrap().extend(facts);
    changed
}

const CASES: &[Case] = &[
    ("every host serves each model it is offered", || {
        let sizes = ["small_ram_model", "mid_ram_model", "big_ram_model"];
        let model = |size| setting(&["ai", "host_thresholds", size]);
        assert_eq!(
            model("big_ram_model"),
            setting(&["nodes", "local-heavy", "model"])
        );
        let fields = setting(&["settings_page", "fields"]).as_array().unwrap();
        let picker: Vec<_> = fields
            .iter()
            .filter(|f| f["key"].as_str() == Some("ai.model"))
            .filter_map(|f| f.get("options")?.as_array())
            .collect();
        assert_eq!(picker.len(), 1, "one main model picker");
        let offered = sizes.map(model).into_iter().chain(picker[0]);
        for name in offered.map(|name| name.as_str().unwrap()) {
            for file in LANES {
                assert!(served(lane(file)).contains(name), "{file} lacks {name}");
            }
        }
        Ok(())
    }),
    ("the main lane serves the whole model catalogue", || {
        let served = served(lane(LANES[0]));
        let catalogue = setting(&["ai", "catalog"]).as_array().unwrap();
        assert!(!catalogue.is_empty());
        for id in catalogue.iter().map(|model| model["id"].as_str().unwrap()) {
            assert!(served.contains(id), "not served: {id}");
        }
        Ok(())
    }),
    (
        "only models, aliases and peers' models count as served",
        || {
            let file = "models:\n  \"a:1\":\n    aliases:\n      - b\n    cmd: |\n      - c\n    \
                        env:\n      - d\ngroups:\n  g:\n    members:\n    - e\n    aliases:\n    - f\n\
                        peers:\n  p:\n    proxy: x\n    models:\n    - h\n#    - i\n";
            assert_eq!(served(file), HashSet::from(["a:1", "b", "h"]));
            Ok(())
        },
    ),
    ("each lane keeps its context cache quantized", || {
        for file in LANES.iter().chain(&["llama-swap.yaml"]) {
            let used = |l: &&str| l.contains("--cache-type") && !l.trim_start().starts_with('#');
            let flags: Vec<_> = lane(file).lines().filter(used).collect();
            assert!(!flags.is_empty(), "{file} quantizes no cache");
            for line in flags {
                has(line, &["--cache-type-k q8_0 --cache-type-v q8_0"])?;
            }
        }
        Ok(())
    }),
    ("each compute device is listed once with its facts", || {
        let machine = Machine::full();
        let device = |id, kind, driver, apis: &[&str], memory: Option<u32>, separate| {
            json!({"boot": "first-start", "id": id, "kind": kind, "driver": driver, "apis": apis,
                   "memory_mib": memory, "separate": separate})
        };
        let mut want = vec![
            device("cpu", "cpu", "", &["cpu"], Some(32768), true),
            device(
                NVIDIA,
                "gpu",
                "nvidia",
                &["cuda", "vulkan"],
                Some(24564),
                true,
            ),
            device(AMD, "gpu", "amdgpu", &["vulkan"], Some(512), false),
            device(NPU, "npu", "amdxdna", &[], None, false),
        ];
        assert_eq!(machine.devices()?, want);
        // A virtual GPU, and a virtual part of a real one, are no devices.
        machine.gpu(SPARE, "0x1af4", "virtio-pci", 0);
        machine.gpu("0000:01:00.4", "0x10de", "nvidia", 0);
        let whole = "sys/bus/pci/devices/0000:01:00.4/physfn/class";
        machine.file(whole, "0x030000");
        assert_eq!(machine.devices()?, want);
        // An AMD card with memory of its own is separate.
        machine.gpu(SPARE, "0x1002", "amdgpu", 16384);
        want.insert(
            2,
            device(SPARE, "gpu", "amdgpu", &["vulkan"], Some(16384), true),
        );
        assert_eq!(machine.devices()?, want);
        assert_eq!(each(&Machine::empty().devices()?, "id"), ["cpu"]);
        Ok(())
    }),
    ("a compute device offers only what works now", || {
        let mut machine = Machine::full();
        machine.pci(SPARE, "0x10de", "nvidia", "0x030000");
        machine.nvidia.insert(SPARE.into(), json!(8192));
        let without_render = &machine.devices()?[2];
        assert_eq!(
            (&without_render["id"], &without_render["apis"]),
            (&json!(SPARE), &json!(["cuda"]))
        );

        let mut machine = Machine::full();
        machine.nvidia.clear(); // the driver does not answer
        machine.bind(AMD, "vfio-pci"); // given to a virtual machine
        let apis = [json!(["cpu"]), json!([]), json!([]), json!([])];
        assert_eq!(
            each(&machine.devices()?, "apis"),
            apis.iter().collect::<Vec<_>>()
        );

        // WSL has no entry for the Windows machine's NVIDIA card, but MiOS AI can use it.
        let mut wsl = Machine::empty();
        wsl.pci("44b7:00:00.0", "0x1414", "dxgkrnl", "0x030200");
        wsl.nvidia.insert(NVIDIA.into(), json!(8192));
        let found = wsl.devices()?;
        assert_eq!(
            found[1..],
            [but(
                &found[0],
                json!({"id": NVIDIA, "kind": "gpu", "driver": "dxgkrnl",
                "apis": ["cuda"], "memory_mib": 8192})
            )]
        );
        assert_eq!(wsl.check(&[json!(found)])?.1, [json!([])]);
        Ok(())
    }),
    (
        "saved compute devices that are false or old are refused",
        || {
            let machine = Machine::full();
            let saved = machine.devices()?;
            let [cpu, gpu, _, npu] = &saved[..] else {
                return Err("four devices expected".into());
            };
            let mut short = gpu.clone();
            short.as_object_mut().unwrap().remove("separate");
            let wrong = [
                but(npu, json!({"kind": "gpu", "apis": ["openvino"]})),
                but(gpu, json!({"apis": ["cuda", "hip"]})),
                but(gpu, json!({"memory_mib": 20000})), // free memory, not all of it
                but(gpu, json!({"free_mib": 20000})),
                but(gpu, json!({"separate": 1})),
                but(gpu, json!({"id": SPARE})),
                but(cpu, json!({"kind": "gpu"})),
                short,
            ];
            let no_lists = [json!({}), json!(null), json!({"cpu": cpu}), json!("cpu")];
            let mut asked = vec![json!(saved), json!([gpu, gpu])];
            let mut want = vec![json!([]), json!([gpu])];
            for entry in &wrong {
                asked.push(json!([cpu, entry]));
                want.push(json!([entry]));
            }
            for text in &no_lists {
                asked.push(text.clone());
                want.push(json!([text]));
            }
            assert_eq!(machine.check(&asked)?.1, want);

            machine.bind(NVIDIA, "vfio-pci");
            assert_eq!(machine.check(&[json!(saved)])?.1, [json!([gpu])]);
            machine.bind(NVIDIA, "nvidia");
            machine.file("proc/sys/kernel/random/boot_id", "second-start");
            assert_eq!(machine.check(&[json!(saved)])?.1, [json!(saved)]);
            Ok(())
        },
    ),
    ("the compute device command checks a saved list", || {
        let command = || run("python3").args(["-B", DEVICES]);
        let list = command().ok()?;
        let mut devices: Vec<Value> = serde_json::from_str(&list)?;
        assert_eq!(devices[0]["id"], "cpu");
        let dir = tempfile::tempdir()?;
        let saved = dir.path().join("saved.json");
        write(&saved, &list);
        let check = || command().args(["--check".as_ref(), saved.as_os_str()]);
        assert_eq!(check().ok()?.trim(), "[]");
        devices[0]["memory_mib"] = json!(1);
        write(&saved, &json!(devices).to_string());
        let answer = check().done()?;
        assert_eq!(answer.code, 1, "{answer:?}");
        assert_eq!(
            serde_json::from_str::<Vec<Value>>(&answer.out)?,
            devices[..1]
        );
        Ok(())
    }),
    ("the 3D room does not bob while walking", || {
        let bob = &["desktop", "hyprland", "hypr3d", "config", "player"];
        assert_eq!(setting(bob)["walk_bob"].as_bool(), Some(false));
        let patch = text("usr/share/mios/hyprland/patches/hypr3d-mios-crt.patch");
        has(
            patch,
            &["g_cfgWalkBob       = false;", "if (!g_cfgWalkBob)"],
        )?;
        lacks(patch, &["+static bool        g_cfgWalkBob       = true;"])
    }),
    (
        "the desktop's own notices become MiOS notifications",
        || {
            let patch = text("usr/share/mios/hyprland/patches/hypr3d-mios-crt.patch");
            let post = "call notifications post";
            has(patch, &["/usr/bin/notify-send -p -a 'Hypr3D'", post])?;
            has(
                text("usr/share/mios/hyprland/plugins/mios-pacing/main.cpp"),
                &[
                    "CNotificationOverlay::addNotification(",
                    "CNotificationOverlay::draw(",
                    "self->dismissNotifications(-1);",
                    post,
                ],
            )
        },
    ),
];
#[test]
fn ai_models_unused() {
    table(CASES);
}
