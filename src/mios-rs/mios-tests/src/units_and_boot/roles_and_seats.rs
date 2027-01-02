// AI-hint: Tests of what each kind of machine starts: the role ladder, hardware-proven capabilities, seats, role targets, presets and the supervisor unit.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/lib/mios/blade.sh, usr/libexec/mios/role-apply, usr/libexec/mios/mios-blade
use crate::support::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::symlink,
};
use tempfile::TempDir;
use toml::Value;

type Set = BTreeSet<String>;
/// Files of a stand-in machine; content starting with @ is a link.
type Files<'a> = &'a [(&'a str, &'a str)];
type Env<'a> = &'a [(&'a str, &'a str)];
/// What a shell printed; for role-apply, also what it did to the system.
type Answer<T = String> = Result<T, Box<dyn std::error::Error>>;

/// Stand-in graphics hardware by name. The PCI cards end in the driver that holds them.
fn hardware(name: &str) -> Vec<(String, String)> {
    let render = "sys/class/drm/renderD128/device";
    let (vendor, memory) = match name {
        "big" => ("0x1002", "8589934592"),
        "small" => ("0x1002", "536870912"),
        "CAPITALS" => ("0x10DE", ""),
        "intel" => ("0x8086", ""),
        "virtio" => ("0x1af4", ""),
        _ => ("", ""),
    };
    let file = |path: String, content: &str| (path, content.to_owned());
    let mut files = Vec::new();
    if !vendor.is_empty() {
        files.push(file(format!("{render}/vendor"), vendor));
    }
    if !memory.is_empty() {
        files.push(file(format!("{render}/mem_info_vram_total"), memory));
    }
    for (n, driver) in name.split('+').enumerate().filter(|_| name.contains("pci")) {
        let at = format!("sys/bus/pci/devices/0000:01:00.{n}");
        let class = ["0x030000", "0x040300"][n];
        files.push(file(format!("{at}/vendor"), "0x10de"));
        files.push(file(format!("{at}/class"), class));
        files.push(file(format!("{at}/driver"), &format!("@/{driver}")));
    }
    if name == "wsl-gpu" {
        // A WSL guest that was handed a CUDA GPU; /dev/null (1:3) stands in for the GPU node.
        files.push(file("dev/dxg".into(), "@/dev/null"));
        let devices = "Character devices:\n  1 misc\n\nBlock devices:\n  8 sd\n";
        files.push(file("proc/devices".into(), devices));
        files.push(file("sys/class/misc/dxg/dev".into(), "1:3\n"));
        files.push(file(LIBCUDA.into(), "\x7fELF\x02\x01\x01"));
        files.push(file("outside.so".into(), "\x7fELF"));
    }
    files
}
/// The settings file a machine's owner adds.
const HOST: &str = "etc/mios/mios.d/68-host.toml";
const LIBCUDA: &str = "usr/lib/wsl/lib/libcuda.so.1";
const WSL_KEYS: Env = &[
    ("VIRT", "wsl"),
    ("SSOT_WSL_GPU_FALLBACK", "compute"),
    ("SSOT_WSL_GPU_NODE", "/dev/dxg"),
    ("SSOT_WSL_GPU_LIB_DIR", "/usr/lib/wsl"),
    ("SSOT_WSL_GPU_LIBCUDA", "lib/libcuda.so.1"),
];

fn put(root: &TempDir, files: Files) {
    for (path, content) in files {
        let path = root.path().join(path);
        fs::remove_file(&path).ok();
        match content.strip_prefix('@') {
            Some(target) => {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                symlink(target, path).unwrap();
            }
            None => write(&path, content),
        }
    }
}
fn machine(graphics: &str, files: Files) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    for (path, content) in hardware(graphics) {
        put(&root, &[(&path, &content)]);
    }
    put(&root, files);
    root
}
/// The rows of a table written as text, one row a line, cells split at |.
fn rows(table: &str) -> Vec<Vec<&str>> {
    let lines = table.lines().filter(|line| line.contains('|'));
    lines
        .map(|line| line.split('|').map(str::trim).collect())
        .collect()
}
/// `A=1; B=two words` as environment settings.
fn env_of(cell: &str) -> Vec<(&str, &str)> {
    cell.split("; ")
        .filter_map(|one| one.split_once('='))
        .collect()
}
/// Fails unless mios.toml has these values, one `path/to/key = value` a line.
fn settings_are(wanted: &str) -> Check {
    for (path, want) in wanted.lines().filter_map(|line| line.split_once(" = ")) {
        let value = setting(&path.trim().split('/').collect::<Vec<_>>());
        let got = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        same(path, &got, want)?;
    }
    Ok(())
}

/// A shell on that machine: the shipped settings plus its own etc/mios/mios.d, never this computer's.
fn on(root: &TempDir, program: &str) -> Run {
    let at = |path: &str| root.path().join(path);
    run(program)
        .env("HW_ROOT", root.path())
        .env("ROLE_CONF", at("etc/mios/role.conf"))
        .env("BLADE_D", at("etc/mios/blade.d"))
        .env("CMDLINE_FILE", at("cmdline"))
        .env("FAILOVER_STATE_DIR", at("run/failover"))
        .env("MIOS_ETC_DIR", at("etc/mios"))
        .env("MIOS_VAR_DIR", at("var"))
        .env("MIOS_USR_DIR", repo().join("usr/lib/mios"))
        .env("MIOS_TOML_ROOT", repo())
        .env("MIOS_VENDOR_TOML", repo().join("usr/share/mios/mios.toml"))
        .env("MIOS_HOST_TOML", at("none.toml"))
        .env("MIOS_HOST_TOML_D", at("etc/mios/mios.d"))
        .env("MIOS_USER_TOML", at("none.toml"))
        .env("MIOS_USER_TOML_D", at("none.d"))
        .env("MIOS_BLADE_NAME", "stand-in")
}

/// What a script prints after sourcing the shipped blade.sh; warnings are left out.
fn ask(root: &TempDir, env: Env, script: &str) -> Answer {
    let script = format!("source usr/lib/mios/blade.sh\n{script}");
    let base: Env = &[
        ("SSOT_TYPE", "hybrid"),
        ("SSOT_FALLBACK", "headless"),
        ("SSOT_ARCH_HYBRID", "gpu-serving controller service-plane"),
        ("SSOT_ARCH_HEADLESS", "service-plane"),
        ("SSOT_ARCH_COMPUTE", "gpu-serving service-plane"),
        ("SSOT_ALIASES", "ha=ha-node k3s=k3s-master"),
        ("SSOT_CAPS_LEGAL", "controller gpu-serving service-plane"),
        (
            "SSOT_HW_CAPS",
            "gpu-serving=gpu-vram stream-host=gpu-encoder",
        ),
        ("SSOT_ENCODER_VENDORS", "0x1002 0x8086 0x10de"),
        ("SSOT_BLADE_VRAM_BUDGET_MB", "11000"),
    ];
    let shell = on(root, "bash").args(["-c", &script]);
    base.iter()
        .chain(env)
        .fold(shell, |shell, (k, v)| shell.env(k, v))
        .ok()
}
/// The scripts read the settings with python3.
fn settings_reader() -> Check {
    if installed("python3") {
        return Ok(());
    }
    skip("python3 is not installed")
}
fn same(what: &str, got: &str, want: &str) -> Check {
    if got == want {
        return Ok(());
    }
    Err(format!("{what}: got {got:?}, want {want:?}").into())
}

/// role-apply on a stand-in machine: every path it writes is moved below `root`, and the programs that change a system only log.
fn role_apply(root: &TempDir, args: &[&str]) -> Answer<(String, String)> {
    let base = root.path().display().to_string();
    // `${VAR}/sys` is relative already.
    let absolute = r"([^\w}])/(etc|run|sys|usr/(?:lib|bin|libexec|share))/";
    let absolute = regex::Regex::new(absolute).unwrap();
    let moved = |text| absolute.replace_all(text, format!("${{1}}{base}/$2/"));
    let script = root.path().join("usr/libexec/mios/role-apply");
    write(&script, &moved(text("usr/libexec/mios/role-apply")));
    let lib = root.path().join("usr/lib/mios");
    write(&lib.join("paths.sh"), text("usr/lib/mios/paths.sh"));
    write(&lib.join("blade.sh"), text("usr/lib/mios/blade.sh"));
    for link in ["usr/lib/systemd", "usr/share"] {
        if !root.path().join(link).exists() {
            symlink(repo().join(link), root.path().join(link)).unwrap();
        }
    }
    let mut people = String::new();
    for (name, id) in [("owner", 1000), ("core", 1001), ("cephadm", 1005)] {
        people += &format!("{name}:x:{id}:{id}::{base}:/bin/sh\n");
    }
    let id = "0123456789abcdef0123456789abcdef\n";
    put(root, &[("etc/passwd", &people), ("etc/machine-id", id)]);
    let log = root.path().join("log");
    write(&log, "");
    let bin = root.path().join("bin");
    let logs = format!("[ $1 = get-default ] || echo \"${{0##*/}} $*\" >>'{base}/log'");
    let person = format!("grep \"^$2:\" '{base}/etc/passwd'");
    for (name, script) in [
        ("systemctl", &*logs),
        ("hostnamectl", &logs),
        ("usermod", &logs),
        ("chown", &logs),
        ("hostname", "echo mios"),
        ("lspci", "echo NVIDIA GB203"),
        ("getent", &person),
        ("id", &format!("{person} | cut -d: -f3")),
        // It exits non-zero on bare metal, after printing none.
        (
            "systemd-detect-virt",
            &format!("cat '{base}/virt'; ! grep -q none '{base}/virt'"),
        ),
    ] {
        stand_in(&bin, name, &format!("#!/bin/bash\n{script}\n"));
    }
    let done = on(root, "bash")
        .path_first(&bin)
        .args([script.to_str().unwrap()])
        .args(args)
        .done()?;
    if done.code != 0 {
        return Err(format!("role-apply failed: {done:?}").into());
    }
    Ok((done.out + &done.err, fs::read_to_string(log)?))
}
fn entries(root: &TempDir, dir: &str) -> String {
    let found = fs::read_dir(root.path().join(dir)).unwrap();
    let names: Set = found
        .map(|e| e.unwrap().file_name().to_string_lossy().into())
        .collect();
    names.into_iter().collect::<Vec<_>>().join(" ")
}

fn words(value: &Value) -> Set {
    match value {
        Value::String(one) => one.split_whitespace().map(str::to_owned).collect(),
        list => {
            let list = list.as_array().unwrap().iter();
            list.map(|v| v.as_str().unwrap().to_owned()).collect()
        }
    }
}
fn set(names: &[&str]) -> Set {
    names.iter().map(|name| name.to_string()).collect()
}
fn keys(path: &[&str]) -> Set {
    let table = setting(path).as_table().unwrap();
    table.keys().cloned().collect()
}
fn blade(key: &str) -> Set {
    words(setting(&["blade", key]))
}
fn required(unit: &str) -> Set {
    setting(&["blade", "requires"])
        .get(unit)
        .map_or_else(Set::new, words)
}
/// The containers a machine of this archetype starts: all required capabilities, one of the alternatives, or named for a seat.
fn starts(archetype: &str) -> Set {
    let have = words(setting(&["blade", "archetypes", archetype]));
    let (any, seat) = (setting(&["blade", "any_of"]), blade("seat_side"));
    let mut found = keys(&["containers"]);
    found.retain(|name| match any.get(name) {
        Some(alternatives) => !words(alternatives).is_disjoint(&have),
        None if seat.contains(name) => true,
        None => required(name).is_subset(&have),
    });
    found
}
fn presets() -> BTreeMap<&'static str, &'static str> {
    let mut out = BTreeMap::new();
    for line in text("usr/lib/systemd/system-preset/90-mios.preset").lines() {
        if let Some((word @ ("enable" | "disable"), unit)) = line.split_once(' ') {
            out.entry(unit.trim()).or_insert(word);
        }
    }
    out
}
/// The value below `value` at `a/b/c`, if it is there.
fn at<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('/').try_fold(value, |here, key| here.get(key))
}

fn role_ladder() -> Check {
    // The generated kernel argument repeats the vendor default, so it is no choice.
    // Without readable settings nothing is invented.
    let table = "
        ro                                    |         |        |      | hybrid     | [blade].type
        ro mios.blade=hybrid                  |         |        |      | hybrid     | [blade].type
        ro mios.blade=hybrid                  | desktop |        |      | desktop    | role.conf
        mios.blade=hybrid mios.blade=compute  | desktop |        |      | compute    | cmdline
        ro mios.role=controller               | desktop |        |      | controller | cmdline
        ro mios.blade=hybrid                  |         | no-drm |      | headless   | hardware:no-drm
        ro mios.blade=hybrid                  | desktop | no-drm |      | desktop    | role.conf
        ro mios.blade=desktop                 |         | no-drm |      | desktop    | cmdline
        ro mios.blade=hybrid                  |         |        | SSOT_TYPE=; SSOT_FALLBACK= | hybrid | cmdline
        ro                                    |         |        | SSOT_TYPE=; SSOT_FALLBACK= |        | unresolved";
    for row in rows(table) {
        let conf = format!("ROLE=\"{}\"\n", row[1]);
        let root = machine("", &[("cmdline", row[0]), ("etc/mios/role.conf", &conf)]);
        let script = format!("_hw_demotion() {{ printf '{}'; }}; _resolve_role", row[2]);
        let got = ask(&root, &env_of(row[3]), &script)?;
        let source = format!("{}/etc/mios/role.conf", root.path().display());
        let want = format!("{}\t{}", row[4], row[5]).replace("role.conf", &source);
        same(&row.join(" | "), &got, &want)?;
    }
    Ok(())
}

fn wsl_roles() -> Check {
    let table = "
        a real GPU                          |                        |            |                         | compute | hardware:wsl-gpu
        a GPU guest that is not called wsl  |                        |            | VIRT=none               | compute | hardware:wsl-gpu
        no GPU role set                     |                        |            | SSOT_WSL_GPU_FALLBACK=  | headless | hardware:wsl
        no GPU node set                     |                        |            | SSOT_WSL_GPU_NODE=      | headless | hardware:wsl
        no fallback set                     |                        |            | SSOT_FALLBACK=          | hybrid | [blade].type
        no driver store                     | LIBCUDA                | @/nowhere  |                         | headless | hardware:wsl
        a libcuda that is no program        | LIBCUDA                | not an ELF |                         | headless | hardware:wsl
        a libcuda outside the driver store  | LIBCUDA | @../../../../outside.so   |                         | headless | hardware:wsl
        a libcuda key that climbs out       |                        |            | SSOT_WSL_GPU_LIBCUDA=../../../outside.so | headless | hardware:wsl
        a plain file as the node            | dev/dxg                | plain      |                         | headless | hardware:wsl
        another device's node               | sys/class/misc/dxg/dev | 10:258     |                         | headless | hardware:wsl
        a chosen role                       | cmdline                | mios.blade=desktop |                 | desktop | cmdline";
    for row in rows(table) {
        let root = machine("wsl-gpu", &[]);
        if !row[1].is_empty() {
            put(&root, &[(&row[1].replace("LIBCUDA", LIBCUDA), row[2])]);
        }
        let got = ask(
            &root,
            &[WSL_KEYS, &env_of(row[3])].concat(),
            "_resolve_role",
        )?;
        same(row[0], &got, &row[4..].join("\t"))?;
    }
    Ok(())
}

fn capabilities_of_a_role() -> Check {
    let table = "
        headless hardware:no-drm     | gpu-serving controller service-plane
        headless hardware:wsl        | gpu-serving controller service-plane
        compute hardware:wsl-gpu     | gpu-serving controller service-plane
        headless /etc/mios/role.conf | service-plane
        compute cmdline              | gpu-serving service-plane";
    for row in rows(table) {
        let got = ask(&machine("", &[]), &[], &format!("_role_caps {}", row[0]))?;
        same(row[0], &got, row[1])?;
    }
    Ok(())
}

fn proven_capabilities() -> Check {
    // What is kept of gpu-serving and stream-host; service-plane needs no proof and always stays.
    let table = "
        a big card                       | big      | none      |                                | gpu stream
        serving switched off             | big      | none      | SSOT_BLADE_VRAM_BUDGET_MB=0    | stream
        a vendor in capitals             | CAPITALS | none      |                                | gpu stream
        a small built-in GPU             | small    | none      |                                | stream
        no GPU                           |          | none      |                                |
        a virtual GPU on bare metal      | virtio   | none      |                                |
        no encoder vendors               | big      | none      | SSOT_ENCODER_VENDORS=          | gpu
        memory unknown                   | intel    | none      |                                | stream
        memory unknown, budget set here  | intel    | none      | SSOT_BLADE_VRAM_EXPLICIT=1     | gpu stream
        a card held by its driver        | pci/nvidia   | none  |                                | gpu
        a card handed to a guest         | pci/vfio-pci | none  |                                |
        that card with its sound device  | pci/vfio-pci+pci/snd_hda_intel | none |               |
        a guest with a real card         | pci/nvidia   | kvm   |                                | gpu
        a guest with a virtual GPU       | virtio   | kvm       |                                |
        a guest never streams            | big      | kvm       |                                | gpu
        nor does a container             | big      | container |                                | gpu
        nor does an unknown machine      | big      | None      |                                | gpu
        a WSL guest with a GPU           | wsl-gpu  | wsl       |                                | gpu
        the same, serving switched off   | wsl-gpu  | wsl       | SSOT_BLADE_VRAM_BUDGET_MB=0    |
        a WSL guest without one          | big      | wsl       |                                |
        an unknown proof                 | big      | none      | SSOT_HW_CAPS=stream-host=what  | gpu
        no proof asked                   |          | wsl       | SSOT_HW_CAPS=                  | gpu stream";
    for row in rows(table) {
        let env = [WSL_KEYS, &[("VIRT", row[2])], &env_of(row[3])].concat();
        let script = "_proven_caps service-plane gpu-serving stream-host";
        let got = ask(&machine(row[1], &[]), &env, script)?;
        let kept = row[4].replace("gpu", "gpu-serving");
        let want = format!("service-plane {}", kept.replace("stream", "stream-host"));
        same(row[0], &got, want.trim())?;
    }
    for (env, cap, why) in [
        (
            ("VIRT", "wsl"),
            "stream-host",
            "a hosted guest (virtualization: wsl)",
        ),
        (
            ("SSOT_BLADE_VRAM_BUDGET_MB", "invalid:x"),
            "gpu-serving",
            "is invalid ('invalid:x'",
        ),
    ] {
        let script = format!("_proven_caps {cap} 2>&1");
        let said = ask(&machine("", &[]), &[env], &script)?;
        has(&said, &["withholding capability", cap, why])?;
    }
    Ok(())
}

fn hardware_marker() -> Check {
    let table = "
        none      | blade | blade edge | yes
        none      | edge  | blade edge | yes
        kvm       | blade | blade edge | no
        wsl       | blade | blade edge | no
        microsoft | blade | blade edge | no
        container | blade | blade edge | no
        None      | blade | blade edge | no
                  | blade | blade edge | no
        none      | node  | blade edge | no
        none      |       | blade edge | no
        none      |       |            | no";
    for row in rows(table) {
        // A marker left from before must go.
        let root = machine("", &[("etc/mios/node.d/marker", "")]);
        let mut env = vec![
            ("VIRT", row[0]),
            ("SSOT_NODE_KIND", row[1]),
            ("SSOT_BARE_KINDS", row[2]),
            ("SSOT_BARE_METAL_MARKER", "/etc/mios/node.d/marker"),
        ];
        let script = "_node_kind_marker && echo yes || echo no";
        same(&row.join("|"), ask(&root, &env, script)?.trim(), row[3])?;
        let marker = root.path().join("etc/mios/node.d/marker");
        assert_eq!(marker.exists(), row[3] == "yes", "{row:?}");
        assert!(!root.path().join("etc/mios/blade.d").exists());
        env[3].1 = "";
        same("no marker set", ask(&root, &env, script)?.trim(), "no")?;
    }
    Ok(())
}

fn names_and_targets() -> Check {
    let conf = "ROLE=\"desktop\"\nFEATURES=\"controller$(touch pwned)\"\n";
    let cmdline = ("cmdline", "mios.features=gpu-serving");
    let root = machine("", &[cmdline, ("etc/mios/role.conf", conf)]);
    let script = r#"cd "$HW_ROOT"
        echo $(_resolve_features) $(_conf_get "$ROLE_CONF" ROLE)
        echo $(_canon_role k3s) $(_canon_role ha) $(_canon_role k3sx)
        for c in service-plane ai k3s; do _is_legal_cap $c && echo $c; done
        echo $(_target_for headless) $(_target_action a b 1) $(_target_action a b 0) $(_target_action b b 1) $(_target_action b "" 1)"#;
    let want = "gpu-serving,controller$(touch pwned) desktop\nk3s-master ha-node k3sx\nservice-plane\nmios-headless.target start defer none none\n";
    same("answers", &ask(&root, &[], script)?, want)?;
    assert!(!root.path().join("pwned").exists());
    for name in keys(&["blade", "archetypes"]) {
        text(&format!("usr/lib/systemd/system/mios-{name}.target"));
    }
    Ok(())
}

fn resolver_settings() -> Check {
    settings_reader()?;
    let table = "
        SSOT_NODE_KIND            | blade/node_kind
        SSOT_BARE_METAL_MARKER    | blade/bare_metal_marker
        SSOT_WSL_GPU_FALLBACK     | blade/wsl_gpu_fallback
        SSOT_WSL_GPU_NODE         | llamacpp/heavy_wsl/device_node
        SSOT_WSL_GPU_LIB_DIR      | llamacpp/heavy_wsl/lib_dir
        SSOT_WSL_GPU_LIBCUDA      | llamacpp/heavy_wsl/libcuda
        SSOT_ENCODER_VENDORS      | streaming/encoder/vendors
        SSOT_CUDA_NODES           | llamacpp/heavy_auto/cuda_nodes
        SSOT_APU_MAX_VRAM_MIB     | llamacpp/tier_policy/apu_max_vram_mib
        SSOT_BLADE_VRAM_BUDGET_MB | dispatch/vram_budget_mb";
    // seat-floor is opt-in: legal, though no archetype grants it.
    let mut script = "eval \"$(_ssot_query)\"
        for c in seat-floor service-plane no-such; do _is_legal_cap $c && echo $c; done
        echo $SSOT_BARE_KINDS, $SSOT_HW_CAPS\n"
        .to_owned();
    let mut want =
        "seat-floor\nservice-plane\nblade edge, gpu-serving=gpu-vram stream-host=gpu-encoder\n"
            .to_owned();
    for row in rows(table) {
        script += &format!("echo {0} ${0}\n", row[0]);
        let value = match setting(&row[1].split('/').collect::<Vec<_>>()) {
            Value::String(one) => one.clone(),
            other => other.to_string().replace(['[', ']', '"', ','], ""),
        };
        want += &format!("{} {}\n", row[0], value.to_lowercase());
    }
    settings_are("blade/node_kind = node")?;
    same("settings", &ask(&machine("", &[]), &[], &script)?, &want)
}

fn gpu_budget() -> Check {
    settings_reader()?;
    let script = "eval \"$(_ssot_query)\"; echo $SSOT_BLADE_VRAM_BUDGET_MB $SSOT_BLADE_VRAM_EXPLICIT; _proven_caps gpu-serving service-plane";
    for (host, want) in [
        (
            "[blades.stand-in]\nvram_budget_mb = 0",
            "0 1\nservice-plane",
        ),
        (
            "[blades.stand-in]\nvram_budget_mb = 4096",
            "4096 1\ngpu-serving service-plane",
        ),
        (
            "[dispatch]\nvram_budget_mb = \"many\"",
            "invalid:many 0\nservice-plane",
        ),
    ] {
        let root = machine("intel", &[(HOST, host)]);
        same(host, &ask(&root, &[("VIRT", "none")], script)?, want)?;
    }
    Ok(())
}

fn add_capability() -> Check {
    settings_reader()?;
    let root = machine("big", &[]);
    let bin = root.path().join("bin");
    stand_in(
        &bin,
        "systemd-detect-virt",
        "#!/bin/sh\necho none\nexit 1\n",
    );
    stand_in(&bin, "systemctl", "#!/bin/sh\n");
    let add = |cap: &str| {
        let verb = on(&root, "bash").path_first(&bin);
        verb.args(["usr/libexec/mios/mios-blade", "add-capability", cap])
    };
    add("no-such").refused("is not a blade capability")?;
    put(&root, &[(HOST, "[dispatch]\nvram_budget_mb = \"many\"\n")]);
    add("gpu-serving").refused("vram_budget_mb is invalid")?;
    put(&root, &[(HOST, "")]);
    // A tree whose settings reader is missing.
    let broken = root.path().join("broken");
    write(&broken.join("blade.sh"), text("usr/lib/mios/blade.sh"));
    let unread = add("gpu-serving").env("MIOS_USR_DIR", &broken);
    unread.refused("cannot read blade capabilities")?;
    assert!(!root.path().join("etc/mios/blade.d").exists());
    add("gpu-serving").ok()?;
    same("marker", &entries(&root, "etc/mios/blade.d"), "gpu-serving")?;
    let conf = fs::read_to_string(root.path().join("etc/mios/role.conf"))?;
    same("role.conf", &conf, "FEATURES=\"gpu-serving\"\n")
}

fn role_apply_on_bare_metal() -> Check {
    settings_reader()?;
    let root = machine(
        "big",
        &[
            ("virt", "none\n"),
            ("cmdline", "ro mios.blade=hybrid\n"),
            ("etc/mios/role.conf", "FEATURES=\"ai,seat-floor\"\n"),
            (HOST, "[blade]\nnode_kind = \"blade\"\n"),
            ("dev/dri/renderD128", ""),
        ],
    );
    let libexec = root.path().join("usr/libexec/mios");
    // The headless toggle is on.
    stand_in(&libexec, "miosd", "#!/bin/sh\n[ \"$*\" = 'boot-target --role-target mios-hybrid.target' ] && echo mios-headless.target\n");
    stand_in(
        &libexec,
        "mios-gen",
        "#!/bin/sh\necho mios-rdp-gnome.service\n",
    );
    let (said, log) = role_apply(&root, &[])?;
    let units = "Role units (from role-units.json): k3s-agent.service";
    has(&said, &["unknown capability 'ai'", units])?;
    let markers = entries(&root, "etc/mios/blade.d");
    same(
        "markers",
        &markers,
        "agent-browser controller gpu-serving seat-floor service-plane stream-host",
    )?;
    assert!(root.path().join("etc/mios/node.d/bare-metal").exists());
    let active = || fs::read_to_string(root.path().join("var/role.active")).unwrap();
    has(
        &active(),
        &[
            "ROLE=hybrid\nROLE_SOURCE=[blade].type\n",
            "TARGET=mios-hybrid.target\n",
            "VIRT=none\n",
        ],
    )?;
    // Only the boot default follows the toggle; only the owner's login becomes an administrator.
    has(
        &log,
        &[
            "systemctl set-default --no-block mios-headless.target\n",
            "systemctl start --no-block mios-headless.target\n",
            "systemctl preset mios-rdp-gnome.service\n",
            "usermod -aG wheel owner\n",
        ],
    )?;
    lacks(&log, &[" core\n", " cephadm\n"])?;
    // A changed role under --no-start waits for the next boot.
    put(&root, &[("etc/mios/role.conf", "ROLE=k3s\n")]);
    let (said, log) = role_apply(&root, &["--no-start"])?;
    has(&said, &["takes effect at the next boot"])?;
    has(&log, &["set-default --no-block mios-k3s-master.target\n"])?;
    lacks(&log, &["systemctl start"])?;
    has(&active(), &["ROLE=k3s-master\n"])?;
    let (said, log) = role_apply(&root, &[])?;
    has(&said, &["Role unchanged"])?;
    lacks(&log, &["systemctl start"])
}

fn role_apply_without_a_display() -> Check {
    settings_reader()?;
    for (virt, reason) in [("none", "no-drm"), ("wsl", "wsl")] {
        let conf = ("etc/mios/role.conf", "FEATURES=\"stream-host\"\n");
        let root = machine("", &[("virt", virt), ("cmdline", "ro\n"), conf]);
        role_apply(&root, &[])?;
        let active = fs::read_to_string(root.path().join("var/role.active"))?;
        let role = format!("ROLE=headless\nROLE_SOURCE=hardware:{reason}\n");
        has(&active, &[&role, "TARGET=mios-headless.target\n"])?;
        let markers = entries(&root, "etc/mios/blade.d");
        same(virt, &markers, "agent-browser controller service-plane")?;
        assert!(!root.path().join("etc/mios/node.d/bare-metal").exists());
    }
    Ok(())
}

fn hostnames() -> Check {
    settings_reader()?;
    let name = |virt: &str, mac: &str| {
        let root = machine("", &[("virt", virt), ("sys/class/net/eth0/address", mac)]);
        let (_, log) = role_apply(&root, &[]).unwrap();
        let line = log.lines().find(|l| l.starts_with("hostnamectl"));
        line.unwrap().rsplit(' ').next().unwrap().to_owned()
    };
    assert_eq!(name("wsl", "00:15:5d:31:46:30"), "mios-a7a2e");
    assert_eq!(name("wsl", "00:15:5d:2c:38:60"), "mios-a7a2e");
    let bare = name("none", "aa:bb:cc:dd:ee:01");
    assert_eq!(bare, name("kvm", "aa:bb:cc:dd:ee:01"));
    assert_ne!(bare, name("none", "aa:bb:cc:dd:ee:02"));
    Ok(())
}

fn seat() -> Check {
    let person = [
        "mios-agent-pipe",      // the front door every client dials
        "hermes-dashboard",     // the UI
        "mios-hermes-browser",  // the browser the person watches
        "mios-hermes-tail",     // the journal view
        "mios-ttyd-bash",       // a terminal
        "mios-ttyd-powershell", // a terminal
        "mios-gdm-remote",      // the remote login, on demand
        "mios-selkies",         // a stream of the seat's own desktop
        "mios-llm-igpu",        // the model on the seat's own built-in GPU
        "mios-keys",            // the trusted USB keys that lock the screen
        "mios-compositor",      // priority for the desktop on the screen
        "mios-inputd-broker",   // the controllers in the person's hands
    ];
    assert_eq!(blade("seat_side"), set(&person));
    settings_are("blade/archetypes/endpoint = []\nblade/ungated = []")?;
    assert_eq!(starts("endpoint"), set(&["mios-llm-igpu", "mios-selkies"]));
    for unit in [
        "mios-thermald",
        "mios-powerd",
        "mios-power-sampler",
        "ventulusd",
        "mios-fhs-sync",
    ] {
        let body = text(&format!("usr/lib/systemd/system/{unit}.service"));
        assert_ne!(unit_values(body, "Service", "Type"), ["oneshot"], "{unit}");
        assert_eq!(required(unit), set(&["service-plane"]), "{unit}");
    }
    Ok(())
}

fn seat_opt_in() -> Check {
    settings_are(
        r#"blade/opt_in_caps = ["seat-floor"]
        blade/any_of = { mios-llm-light = ["service-plane", "seat-floor"] }"#,
    )?;
    assert!(required("mios-llm-light").is_empty());
    let archetypes = setting(&["blade", "archetypes"]).to_string();
    lacks(&archetypes, &["seat-floor"])?;
    let dropin = "usr/share/mios/dropins/blade-any-mios-llm-light.conf";
    let lines = text(dropin).lines().filter(|l| !l.starts_with('#'));
    let any = "ConditionPathExists=|/etc/mios/blade.d";
    let want = format!("[Unit]\n{any}/service-plane\n{any}/seat-floor");
    same(dropin, lines.collect::<Vec<_>>().join("\n").trim(), &want)?;
    // The build puts it on the unit.
    let root = tree(&[dropin]);
    let ssot = "[blade.any_of]\nmios-llm-light = [\"service-plane\", \"seat-floor\"]\n";
    write(&root.path().join("usr/share/mios/mios.toml"), ssot);
    let render = || {
        native("miosd")
            .args(["render-dropins", "--root"])
            .args([root.path()])
    };
    render().ok()?;
    let installed = "usr/lib/systemd/system/mios-llm-light.service.d/50-blade-any.conf";
    same(
        installed,
        &fs::read_to_string(root.path().join(installed))?,
        text(dropin),
    )?;
    fs::remove_file(root.path().join(dropin))?;
    render().refused("any-of drop-in not found").map(drop)
}

fn archetypes() -> Check {
    let gpu = set(&["mios-llm-heavy", "mios-llm-worker@"]);
    for name in [
        "hybrid",
        "compute",
        "controller",
        "headless",
        "desktop",
        "endpoint",
    ] {
        let on = starts(name);
        assert_eq!(on.contains("mios-pgvector"), name != "endpoint", "{name}");
        let lanes = on.intersection(&gpu).count();
        let want = if ["hybrid", "compute"].contains(&name) {
            2
        } else {
            0
        };
        assert_eq!(lanes, want, "{name}");
    }
    Ok(())
}

fn role_targets() -> Check {
    let mut declared: BTreeMap<String, Set> = BTreeMap::new();
    for (unit, body) in setting(&["units"]).as_table().unwrap() {
        for role in body.get("roles").map_or_else(Set::new, words) {
            declared.entry(role).or_default().insert(unit.clone());
        }
    }
    assert!(!declared.is_empty());
    let map: BTreeMap<String, Set> = serde_json::from_str(text("usr/share/mios/role-units.json"))?;
    assert_eq!(map, declared);
    for (role, units) in &map {
        let target = text(&format!("usr/lib/systemd/system/mios-{role}.target"));
        let wants = unit_values(target, "Unit", "Wants").join(" ");
        assert!(units.is_subset(&words(&wants.into())), "{role}: {units:?}");
    }
    Ok(())
}

fn on_by_default() -> Check {
    let (presets, users) = (presets(), words(setting(&["quadlets", "scope", "user"])));
    let containers = setting(&["containers"]).as_table().unwrap();
    let mut off = Set::new();
    for (name, spec) in containers {
        let wanted = at(spec, "Install/WantedBy").is_some_and(|w| w.as_str() != Some(""));
        let on = presets.get(&*format!("{name}.service")) == Some(&"enable");
        if wanted && !on && !users.contains(name) {
            off.insert(name.clone());
        }
        // A failed container is retried, but systemd does not start again what requires it.
        for unit in at(spec, "Unit/Requires").map_or_else(Set::new, words) {
            let other = unit.trim_end_matches(".service");
            assert!(!containers.contains_key(other), "{name} requires {unit}");
        }
    }
    let reasons = [
        "mios-radosgw",     // needs a Ceph cluster with disks of its own
        "mios-headscale",   // the owner uses the hosted control server
        "mios-llm-worker@", // a template started per worker
        "mios-selkies",     // off in [remote.selkies]
    ];
    assert_eq!(off, set(&reasons));
    settings_are("remote/selkies/enabled = false")?;
    for name in blade("seat_side") {
        let unit = format!("{name}.service");
        if at(setting(&["units"]), &format!("{unit}/Install/WantedBy")).is_some() {
            // The key watch can power a machine off, so the owner enrols a key first.
            let want = if name == "mios-keys" {
                "disable"
            } else {
                "enable"
            };
            assert_eq!(presets.get(&*unit), Some(&want), "{unit}");
        }
    }
    Ok(())
}

fn heavy_engines() -> Check {
    settings_are(
        "containers/mios-llm-heavy/engine/select = ai.heavy_engine
        containers/mios-llm-heavy/Container/ContainerName = mios-llm-heavy
        containers/mios-llm-heavy/engine/auto/Service/ExecCondition = /usr/bin/mios-gen model-tier --root / --lane heavy --probe
        ai/heavy_engine = auto
        llamacpp/tier_lanes/heavy/engines/auto = detect
        llamacpp/tier_lanes/heavy/engines/llamacpp = cuda
        llamacpp/tier_lanes/heavy/engines/llamacpp-vulkan = vulkan
        llamacpp/heavy_auto/prefer = [\"cuda\", \"vulkan\"]
        llamacpp/heavy_gpu_layers = all
        llamacpp/heavy_wsl/gpu_layers = auto",
    )?;
    assert!(setting(&["llamacpp", "heavy_fit_target_mib"]).as_integer() > Some(0));
    for (name, spec) in setting(&["containers"]).as_table().unwrap() {
        let select = at(spec, "engine/select").and_then(Value::as_str);
        assert_eq!(
            select == Some("ai.heavy_engine"),
            name == "mios-llm-heavy",
            "{name}"
        );
    }
    let lane = setting(&["containers", "mios-llm-heavy"]);
    let images = keys(&["images", "mios-llm-heavy", "engine"]);
    assert_eq!(keys(&["containers", "mios-llm-heavy", "engine"]), images);
    // A lost CDI spec is made again before each start; Vulkan needs none. The steps run as root.
    let step = "/usr/bin/mios-gen model-tier --root / --lane heavy";
    let apply = format!("{step} --apply");
    let cuda = Value::from(vec![format!("-{step} --ensure-cdi"), apply.clone()]);
    for (engine, device, steps) in [
        ("auto", "${MIOS_LLAMACPP_HEAVY_LLAMA_DEVICE}", cuda.clone()),
        ("llamacpp", "CUDA0", cuda),
        ("llamacpp-vulkan", "Vulkan0", apply.into()),
    ] {
        let container = |key: &str| {
            let value = at(lane, &format!("engine/{engine}/Container/{key}"));
            value.and_then(Value::as_str).unwrap_or_default()
        };
        assert_eq!(container("Entrypoint"), "/app/llama-server");
        let gpu = format!("--device {device} --n-gpu-layers ${{MIOS_LLAMACPP_HEAVY_GPU_LAYERS}} --fit-target ${{MIOS_LLAMACPP_HEAVY_FIT_TARGET_MIB}} ");
        let cache = "--flash-attn on --cache-type-k ${MIOS_LLAMACPP_HEAVY_CACHE_TYPE} --cache-type-v ${MIOS_LLAMACPP_HEAVY_CACHE_TYPE} ";
        has(
            container("Exec"),
            &[&gpu, cache, "--alias ${MIOS_NODES_LOCAL_HEAVY_MODEL} "],
        )?;
        assert!(!["", "0"].contains(&container("User")), "{engine}");
        if engine != "llamacpp" {
            assert_eq!(container("AddDevice"), "${MIOS_LLAMACPP_HEAVY_DEVICE}");
            assert_eq!(container("GroupAdd"), "${MIOS_LLAMACPP_HEAVY_DEVICE_GID}");
        }
        assert_eq!(
            at(lane, &format!("engine/{engine}/Service/ExecStartPre")),
            Some(&steps)
        );
        assert_eq!(at(lane, &format!("engine/{engine}/Service/User")), None);
    }
    assert_eq!(at(lane, "Service/User"), None);
    assert!(!words(setting(&["quadlets", "scope", "user"])).contains("mios-llm-heavy"));
    let known = words(setting(&["generator", "placeholders"]));
    let lane_keys = setting(&["llamacpp", "tier_lanes", "heavy", "keys"]);
    let hardware = "device device_gid llama_device gpu_layers fit_target_mib cache_type";
    for field in hardware.split(' ') {
        let key = lane_keys[field].as_str().unwrap();
        setting(&key.split('.').collect::<Vec<_>>());
        let name = format!("MIOS_{}", key.replace('.', "_").to_uppercase());
        assert!(known.contains(&name), "{name}");
    }
    Ok(())
}

fn heavy_image() -> Check {
    // An upgrade pulls every bound image, so the shipped Image= is a real one. The projection comes
    // with the heavy lane, never with the boot.
    settings_are(
        "containers/mios-llm-heavy/engine/auto/Container/Image = ${MIOS_LLM_HEAVY_LLAMACPP_IMAGE}
        containers/mios-llm-heavy/engine/auto/Unit/Requires = mios-heavy-engine.service
        units/mios-heavy-engine.service/Unit/Before = mios-llm-heavy.service
        units/mios-heavy-engine.service/Service/Type = oneshot
        units/mios-heavy-engine.service/Service/RemainAfterExit = no
        units/mios-heavy-engine.service/Service/ExecStart = /usr/bin/mios-gen model-tier --root / --lane heavy --image-dropin --apply --reload
        units/mios-heavy-engine.service/Install/WantedBy = mios-llm-heavy.service",
    )?;
    assert_eq!(presets().get("mios-heavy-engine.service"), Some(&"disable"));
    let lane = setting(&["containers", "mios-llm-heavy"]);
    lacks(&lane.to_string(), &["${MIOS_LLAMACPP_HEAVY_IMAGE}"])?;
    let known = words(setting(&["generator", "placeholders"]));
    assert!(!known.contains("MIOS_LLAMACPP_HEAVY_IMAGE"));
    assert_eq!(setting(&["llamacpp"]).get("heavy_image"), None);
    let mut after = words(&lane["Unit"]["After"]);
    after.insert("mios-heavy-engine.service".into());
    assert!(after.is_subset(&words(&lane["engine"]["auto"]["Unit"]["After"])));
    let dropin = setting(&["llamacpp", "tier_policy", "heavy_dropin"]).as_str();
    let folder = "/etc/containers/systemd/mios-llm-heavy.container.d/30-";
    assert!(dropin.unwrap().starts_with(folder), "{dropin:?}");
    let baked = words(setting(&["build", "bake", "core"]));
    let vulkan = setting(&["llamacpp", "heavy_vulkan", "image_key"]).as_str();
    for key in ["llm_heavy_llamacpp", vulkan.unwrap()] {
        let image = setting(&["image", "sidecars", key]).as_str().unwrap();
        assert!(baked.contains(image), "{image}");
    }
    Ok(())
}

fn gpu_description() -> Check {
    settings_are("llamacpp/heavy_wsl/device_node = /dev/dxg\nllamacpp/heavy_wsl/selector = all\ngpu/cdi/nvidia/device = nvidia.com/gpu=all")?;
    let cdi = setting(&["gpu", "cdi", "nvidia"]);
    for key in ["Wants", "After"] {
        let units = words(setting(&["containers", "mios-llm-heavy", "Unit", key]));
        assert!(units.contains("mios-cdi-detect.service"), "{key}");
    }
    let producer = cdi["producer"].as_str().unwrap();
    let folder = setting(&["llamacpp", "heavy_wsl", "cdi_dir"]).as_str();
    for spec in ["nvidia-wsl.yaml", "wsl2-nvidia.yaml"] {
        let written = format!("{}/{spec}", folder.unwrap());
        has(text(&producer[1..]), &[&written])?;
        assert!(words(&cdi["specs"]).contains(spec));
    }
    let unit = text("usr/lib/systemd/system/mios-cdi-detect.service");
    assert_eq!(unit_values(unit, "Service", "ExecStart"), [producer]);
    // Two specs that name one device make podman refuse both.
    let other = text("usr/lib/systemd/system/nvidia-cdi-refresh.service.d/10-mios-ordering.conf");
    assert_eq!(
        unit_values(other, "Unit", "ConditionVirtualization"),
        ["!wsl"]
    );
    Ok(())
}

fn supervisor() -> Check {
    let table = "
        miosd       | Unit    | Upholds         | mios-daemon.service
        miosd       | Service | ExecStart       | /usr/libexec/mios/miosd daemon --state-dir=/var/lib/mios/daemon/native
        miosd       | Service | MemoryMax       | 15M
        miosd       | Service | ProtectSystem   | strict
        miosd       | Service | NoNewPrivileges | true
        miosd       | Service | Restart         | always
        miosd       | Install | WantedBy        | multi-user.target
        mios-daemon | Unit    | PartOf          | miosd.service";
    for row in rows(table) {
        let unit = text(&format!("usr/lib/systemd/system/{}.service", row[0]));
        assert_eq!(unit_values(unit, row[1], row[2]), [row[3]], "{row:?}");
    }
    assert_eq!(presets().get("miosd.service"), Some(&"enable"));
    assert_eq!(presets().get("mios-daemon.service"), Some(&"disable"));
    Ok(())
}

#[test]
fn cases() {
    const CASES: &[Case] = &[
        (
            "an explicit choice beats the host file, the default and the hardware",
            role_ladder,
        ),
        (
            "only a proven GPU keeps a WSL guest on the GPU role",
            wsl_roles,
        ),
        (
            "a hardware demotion keeps the features, a chosen role has its own",
            capabilities_of_a_role,
        ),
        (
            "a capability needs the hardware that backs it",
            proven_capabilities,
        ),
        (
            "only a bare-metal kind on bare metal gets the hardware marker",
            hardware_marker,
        ),
        (
            "the host file is read and never run, and names match exactly",
            names_and_targets,
        ),
        (
            "the role resolver reads its keys from the settings",
            resolver_settings,
        ),
        (
            "a machine's own GPU budget wins, and a broken one shuts serving off",
            gpu_budget,
        ),
        (
            "mios blade add-capability refuses what the machine cannot hold",
            add_capability,
        ),
        (
            "role-apply sets up a bare-metal machine",
            role_apply_on_bare_metal,
        ),
        (
            "role-apply boots a machine without a display headless with its features",
            role_apply_without_a_display,
        ),
        (
            "a WSL guest keeps its hostname when the network address changes",
            hostnames,
        ),
        (
            "a seat runs what the person touches and nothing that serves",
            seat,
        ),
        ("the small model on a seat is the one opt-in", seat_opt_in),
        (
            "every other machine serves, only GPU machines start GPU lanes",
            archetypes,
        ),
        (
            "each role target pulls in the units of its role",
            role_targets,
        ),
        (
            "everything is on that has no reason to be off",
            on_by_default,
        ),
        (
            "the heavy lane is one unit whose engine follows the GPU",
            heavy_engines,
        ),
        (
            "the heavy lane's image is written before each start",
            heavy_image,
        ),
        (
            "one program describes the GPU to containers, on WSL too",
            gpu_description,
        ),
        (
            "the supervisor starts at boot, is confined and owns the daemon",
            supervisor,
        ),
    ];
    table(CASES);
}
