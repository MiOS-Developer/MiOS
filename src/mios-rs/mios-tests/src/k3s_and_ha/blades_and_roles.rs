// AI-hint: Tests: blade ports, roles, placement and failover, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use toml::{Table, Value};

const TOML: &str = "usr/share/mios/mios.toml";
const QUADLETS: &str = "usr/share/containers/systemd";
const UNITS: &str = "usr/lib/systemd/system";

/// A setting that is one value or a list of them.
fn list(value: Option<&Value>) -> Vec<&str> {
    match value {
        Some(Value::Array(all)) => all.iter().filter_map(Value::as_str).collect(),
        Some(one) => one.as_str().into_iter().collect(),
        None => Vec::new(),
    }
}

/// The path of a program built from this checkout, for scripts that take one.
fn built(program: &str) -> Result<PathBuf, Box<dyn Error>> {
    let args = ["-x", "tools/lib/native.sh", program, "--version"];
    let done = run("bash").args(args).done()?;
    let path = done.err.rsplit_once("+ exec ");
    let path = path.and_then(|(_, line)| line.split(' ').next());
    path.map(PathBuf::from).ok_or_else(|| done.err.into())
}

/// Unit, key and a text its values must hold once baked; `{key}` is a port, `{table.key}` another setting.
const BAKED: &str = r"
mios-k3s.container Exec server --disable=traefik
mios-k3s.container Exec --https-listen-port={k3s_api}
mios-guacd.container Exec -l {guacd}
mios-guacd.container HealthCmd nc -z 127.0.0.1 {guacd}
mios-guacamole.container Environment GUACD_PORT={guacd}
mios-guacamole.container Environment CATALINA_OPTS=-Dmios.guacamole.port={guacamole_web}
mios-guacamole.container Environment GUACAMOLE_HOME={guacamole.template_mount}
mios-guacamole.container Environment SKIP_IF_UNAVAILABLE={guacamole.skip_if_unavailable}
mios-guacamole.container Volume /run/{guacamole.runtime_dir}:{guacamole.template_mount}:ro,z
mios-guacamole.container Volume /usr/share/mios/guacamole/server.xml:/usr/local/tomcat/conf/server.xml:ro
mios-pxe-hub.container Exec -address 0.0.0.0:{pxe_hub_api}
mios-piper.container Exec --port {piper}
mios-open-webui.container Environment PORT={open_webui_app}
mios-otelcol.container Exec --set=receivers.otlp.protocols.grpc.endpoint=:{otelcol_otlp}
mios-otelcol.container Environment OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:{otelcol_otlp}
mios-node.service Environment MIOS_PORTS_NODE={node}
mios-node.service Environment MIOS_AI_ENDPOINT=http://127.0.0.1:{agent_pipe}/v1
mios-opencode-gateway.service Environment MIOS_PORTS_OPENCODE_GATEWAY={opencode_gateway}
mios-opencode-gateway.service Environment MIOS_OPENCODE_HOST=127.0.0.1";

/// Runs the image build's own Quadlet steps, from a build folder into a separate image folder.
fn bake() -> Check {
    let deploy = "MIOS_QUADLET_DEPLOY_ROOT=/ /tmp/build/automation/build.sh";
    has(text("Containerfile"), &[deploy])?;
    let mut rows = Vec::new();
    for row in BAKED.trim().lines() {
        let row: Vec<&str> = row.splitn(3, ' ').collect();
        rows.push((row[0], row[1], row[2]));
    }
    // A Quadlet or a systemd unit: its folder and its section.
    let kind = |unit: &str| match unit.ends_with(".container") {
        true => (QUADLETS, "Container"),
        false => (UNITS, "Service"),
    };
    let mut copied = files(
        r"^(usr/lib/sysusers\.d|tools/lib/(miosd|native)\.sh|automation/(lib/|33-generate-q|34-render-q|48-mios-d))",
    );
    copied.extend([TOML, "usr/lib/mios/log.sh"]);
    let (build, image, bin) = (tree(&copied), tree(&[TOML]), tempfile::tempdir()?);
    let find = |unit: &str| image.path().join(kind(unit).0).join(unit);
    fs::create_dir_all(image.path().join(QUADLETS))?;
    for (unit, ..) in rows.iter().filter(|row| row.0.ends_with(".service")) {
        write(&find(unit), text(&format!("{UNITS}/{unit}")));
    }
    let (gen, miosd) = (built("mios-gen")?, built("miosd")?);
    for name in ["mios-gen", "mios-unit-gen", "mios-render-quadlets"] {
        std::os::unix::fs::symlink(&gen, bin.path().join(name))?;
    }
    let tool = |name: &str| bin.path().join(name);
    let bash = |script: &str| {
        run("bash")
            .args([build.path().join("automation").join(script)])
            .env("MIOS_ROOT", build.path())
            .env("MIOS_QUADLET_DEPLOY_ROOT", image.path())
            .env("MIOS_VENDOR_TOML", build.path().join(TOML))
            .env("MIOS_VENDOR_TOML_D", "/dev/null")
            .env("MIOS_HOST_TOML", "/dev/null")
            .env("MIOS_UNIT_REF", repo().join("tools/mios-unit-ref.py"))
            .env("MIOS_MIOSD_BIN", &miosd)
            .env("MIOS_GEN_BIN", tool("mios-gen"))
            .env("MIOS_UNIT_GEN_BIN", tool("mios-unit-gen"))
            .env("MIOS_RENDER_QUADLETS_BIN", tool("mios-render-quadlets"))
            .env("MIOS_BUILD_BAKE_ADDITIONAL_IMAGE_STORE", bin.path())
            .env("MIOS_BUILD_QUADLET_RENDER_GENERATED_MODE", "off")
    };
    let render = || bash("34-render-quadlets.sh");
    bash("33-generate-quadlets.sh").ok()?;
    let dropins = run(tool("mios-unit-gen")).args(["blade-dropins", "--root"]);
    dropins.args([image.path()]).ok()?;
    bash("48-mios-dropin-fanout.sh").ok()?;
    cluster_starts_by_role(image.path())?;

    let mut templates = BTreeMap::new();
    for (unit, ..) in &rows {
        templates.insert(*unit, fs::read_to_string(find(unit))?);
    }
    let restore = || {
        let mut all = templates.iter();
        all.try_for_each(|(unit, text)| fs::write(find(unit), text))
    };
    let names = regex::Regex::new(r"\{([\w.]+)\}")?;
    // First the shipped ports, then a host that moved every one of them.
    for moved in [0, 10_000] {
        restore()?;
        let value = |key: &str| match key.split_once('.') {
            Some((table, key)) => setting(&[table, key]).as_str().unwrap().to_owned(),
            None => (setting(&["ports", key]).as_integer().unwrap() + moved).to_string(),
        };
        let mut render = render();
        let ports = names.captures_iter(BAKED).map(|key| key[1].to_owned());
        for key in ports.filter(|key| moved > 0 && !key.contains('.')) {
            let name = format!("MIOS_PORTS_{}", key.to_uppercase());
            render = render.env(&name, value(&key));
        }
        render.ok()?;
        for (unit, key, wanted) in &rows {
            let baked = fs::read_to_string(find(unit))?;
            lacks(&baked, &["${MIOS_PORTS"]).map_err(|e| format!("{unit}: {e}"))?;
            let wanted = names.replace_all(wanted, |key: &regex::Captures| value(&key[1]));
            // The spaces keep one port from passing as the start of a longer one.
            let values = unit_values(&baked, kind(unit).1, key);
            assert!(*key != "Exec" || values.len() == 1, "{unit}: {values:?}");
            let values = format!(" {} ", values.join(" "));
            has(&values, &[&format!(" {wanted} ")])
                .map_err(|e| format!("{unit}: {e} in {values}"))?;
        }
    }
    let baked = |unit: &str| fs::read_to_string(find(unit));
    // These images start the program themselves: a leading word would end option parsing.
    for unit in ["mios-guacd.container", "mios-pxe-hub.container"] {
        let unit = baked(unit)?;
        assert!(unit_values(&unit, "Container", "Exec")[0].starts_with('-'));
    }
    let guacamole = baked("mios-guacamole.container")?;
    let folder = setting(&["guacamole", "runtime_dir"]).as_str().unwrap();
    let folders = unit_values(&guacamole, "Service", "RuntimeDirectory");
    assert_eq!(folders, [folder]);
    // The leading "-": a failed render never keeps the service down.
    let before = unit_values(&guacamole, "Service", "ExecStartPre");
    assert_eq!(before, ["-/usr/bin/mios-gen render-guacamole --root /"]);
    // Tomcat takes its port from the property the unit sets, and binds no shutdown port.
    let ports = regex::Regex::new(r#"<(?:Server|Connector) port="([^"]*)""#)?;
    let ports = ports.captures_iter(text("usr/share/mios/guacamole/server.xml"));
    let ports: Vec<_> = ports.map(|port| port.extract::<1>().1[0]).collect();
    assert_eq!(ports, ["-1", "${mios.guacamole.port}"]);

    // A renderer that only says it worked is not believed.
    let idle = stand_in(bin.path(), "idle", "#!/bin/sh\n");
    let idle = || render().env("MIOS_RENDER_QUADLETS_BIN", &idle);
    for unit in ["mios-piper.container", "mios-open-webui.container"] {
        let good = baked(unit)?;
        idle().ok()?;
        fs::write(find(unit), &templates[unit])?;
        idle().refused(&format!("{unit}: final Quadlet"))?;
        fs::write(find(unit), good)?;
    }
    for port in ["0", "65536", "${UNRESOLVED}", "not-a-number"] {
        restore()?;
        let bad = render().env("MIOS_PORTS_K3S_API", port);
        bad.refused("Invalid or unresolved K3s server Exec")?;
    }

    // Podman hands K3s that one port. It would refuse the pod, whose unit is not here.
    let quadlet = "/usr/lib/systemd/system-generators/podman-system-generator";
    if !Path::new(quadlet).exists() {
        return skip("needs podman's Quadlet generator");
    }
    restore()?;
    render().ok()?;
    let k3s = baked("mios-k3s.container")?.replace("Pod=mios-system.pod\n", "");
    let alone = tempfile::tempdir()?;
    write(&alone.path().join("mios-k3s.container"), &k3s);
    let podman = run(quadlet).args(["-dryrun", "-no-kmsg-log"]);
    let service = podman.env("QUADLET_UNIT_DIRS", alone.path()).ok()?;
    let start = unit_values(&service, "Service", "ExecStart").join(" ");
    let ports = start
        .split(' ')
        .filter(|arg| arg.starts_with("--https-listen-port"));
    let port = setting(&["ports", "k3s_api"]);
    assert_eq!(
        Vec::from_iter(ports),
        [format!("--https-listen-port={port}")]
    );
    Ok(())
}

/// What each cluster service waits for: its own conditions and the drop-ins the build adds.
fn cluster_starts_by_role(image: &Path) -> Check {
    let server = "/etc/mios/blade.d/controller";
    let plane = "/etc/mios/blade.d/service-plane";
    let container = fs::read_to_string(image.join(QUADLETS).join("mios-k3s.container"))?;
    let native = |unit| text(&format!("{UNITS}/{unit}.service"));
    let not_agent = "!/etc/rancher/k3s/mios-agent-role";
    for (service, unit, wanted) in [
        ("mios-k3s", &*container, &[server, plane, not_agent][..]),
        ("k3s", native("k3s"), &[plane, not_agent]),
        ("k3s-agent", native("k3s-agent"), &[plane, &not_agent[1..]]),
    ] {
        let mut all = unit.to_owned();
        for entry in fs::read_dir(image.join(UNITS).join(format!("{service}.service.d")))? {
            all += &fs::read_to_string(entry?.path())?;
        }
        let waits: BTreeSet<_> = unit_values(&all, "Unit", "ConditionPathExists")
            .into_iter()
            .collect();
        assert_eq!(waits, wanted.iter().copied().collect(), "{service}");
    }
    Ok(())
}

/// One host runs one K3s: each copy checks that the other is down, and neither stops the other.
fn one_k3s_per_host() -> Check {
    let unit = text("usr/lib/systemd/system/k3s.service");
    let native = setting(&["units", "k3s.service"]);
    let container = setting(&["containers", "mios-k3s"]);
    let condition = native["Service"]["ExecCondition"].as_str().unwrap();
    assert_eq!(unit_values(unit, "Service", "ExecCondition"), [condition]);
    assert!(native["Unit"].get("Conflicts").is_none());
    assert!(unit_values(unit, "Unit", "Conflicts").is_empty());
    // One stops before the other starts, and an etcd voter goes before the desktop.
    let after = unit_values(unit, "Unit", "After").join(" ");
    for after in [&after, native["Unit"]["After"].as_str().unwrap()] {
        assert!(after.split(' ').any(|other| other == "mios-k3s.service"));
    }
    for key in ["CPUWeight", "IOWeight"] {
        assert_eq!(unit_values(unit, "Service", key), ["1000"]);
        for copy in [native, container] {
            assert_eq!(copy["Service"][key].as_str(), Some("1000"));
        }
    }
    // The native unit gets its port from the settings the resolver writes.
    let start = unit_values(unit, "Service", "ExecStart");
    assert_eq!(start.len(), 1);
    assert!(start[0].ends_with(" --https-listen-port=${MIOS_PORTS_K3S_API}"));
    assert!(unit_values(unit, "Service", "EnvironmentFile").contains(&"-/etc/mios/install.env"));

    let bin = tempfile::tempdir()?;
    let script = "#!/bin/sh\n[ \"$*\" = \"show -P ActiveState $OTHER\" ] && echo \"$STATE\"\n";
    stand_in(bin.path(), "systemctl", script);
    let other = container["Service"]["ExecCondition"].as_str().unwrap();
    for (condition, other) in [(condition, "mios-k3s.service"), (other, "k3s.service")] {
        // systemd turns $$ into $ before it runs the line.
        let (_, command) = condition.split_once("-c ").unwrap();
        let command = command.trim_matches('\'').replace("$$", "$");
        let states = "inactive failed active activating reloading deactivating";
        for (nth, state) in states.split(' ').enumerate() {
            let check = run("/bin/sh").args(["-c", &command]).path_first(bin.path());
            let code = check.env("OTHER", other).env("STATE", state).done()?.code;
            assert_eq!(code, i32::from(nth > 1), "{other} is {state}");
        }
    }
    Ok(())
}

/// K3s deploys every file in its server/manifests folder at start, so nothing may be mounted there.
fn no_second_copies() -> Check {
    let volumes = list(setting(&["containers", "mios-k3s", "Container"]).get("Volume"));
    assert!(volumes.contains(&"/var/lib/rancher/k3s:/var/lib/rancher/k3s:Z"));
    lacks(&volumes.join(" "), &["server/manifests"])?;
    // An older unit in /etc still mounts this folder there.
    let folder = repo().join("usr/share/mios/k3s-manifests").canonicalize()?;
    let folder = folder.strip_prefix(repo().canonicalize()?)?.display();
    // K3s reads only .yaml, .yml and .json files there.
    let shipped = [
        "README.md",
        "generated/tailscale/README.md",
        "venv-services/Containerfile",
    ];
    let shipped = shipped.map(|name| format!("{folder}/{name}"));
    assert_eq!(files(&format!("^{folder}/")), shipped);
    let role = setting(&["units", "mios-k3s-master.target", "Unit"]);
    assert_eq!(role["Requires"].as_str(), Some("multi-user.target"));
    assert_eq!(role["Wants"].as_str(), Some("mios-k3s.service"));
    Ok(())
}

/// Quadlet refuses a whole unit for one key it does not know: podman-container.unit(5), as far as we use it.
const KEYS: &str = "AddCapability AddDevice AddHost AutoUpdate ContainerName DropCapability Entrypoint \
    Environment EnvironmentFile Exec GlobalArgs Group GroupAdd HealthCmd HealthInterval HealthRetries \
    HealthStartPeriod HealthTimeout Image Label Mount Network NoNewPrivileges Pod PodmanArgs PublishPort \
    Pull ReadOnly RunInit Secret SeccompProfile SecurityLabelDisable ShmSize StartWithPod Sysctl Tmpfs \
    Ulimit User UserNS Volume WorkingDir";

fn podman_accepts() -> Check {
    let known: Vec<&str> = KEYS.split_whitespace().collect();
    let mut parts = Vec::new();
    for (name, spec) in setting(&["containers"]).as_table().unwrap() {
        let engines = spec.get("engine").and_then(Value::as_table);
        let specs = std::iter::once(spec).chain(engines.into_iter().flat_map(Table::values));
        parts.extend(specs.filter_map(|spec| Some((name, spec.get("Container")?.as_table()?))));
    }
    for (name, container) in parts {
        for key in container.keys() {
            assert!(known.contains(&key.as_str()), "{name}: {key}");
        }
        // Podman has no "-" for an optional file: it would look for a folder of that name.
        for file in list(container.get("EnvironmentFile")) {
            assert!(file.starts_with('/'), "{name}: {file}");
        }
    }
    let enforcer = setting(&["containers", "mios-enforcer", "Unit"]);
    let owners_own = enforcer["ConditionDirectoryNotEmpty"].as_str();
    assert_eq!(owners_own, Some("/etc/tetragon/tetragon.tp.d"));
    Ok(())
}

/// ConditionVirtualization= in a WSL guest, which systemd also counts as a container.
fn starts_on_wsl(unit: &Value) -> bool {
    let rows = list(unit.get("ConditionVirtualization"));
    let holds = |row: &str| match row.trim_start_matches('|').strip_prefix('!') {
        Some(kind) => !["wsl", "container", "yes"].contains(&kind),
        None => ["wsl", "container", "yes"].contains(&row.trim_start_matches('|')),
    };
    let (any, all): (Vec<&str>, Vec<&str>) = rows.into_iter().partition(|row| row.starts_with('|'));
    all.into_iter().all(holds) && (any.is_empty() || any.into_iter().any(holds))
}

fn wsl_guest() -> Check {
    let containers = setting(&["containers"]).as_table().unwrap();
    let off = containers.iter().filter(|c| !starts_on_wsl(&c.1["Unit"]));
    let off: Vec<&str> = off.map(|(name, _)| name.as_str()).collect();
    // The WSL kernel restricts tracepoints, and Ceph needs disks of its own.
    assert_eq!(off, ["mios-enforcer", "mios-radosgw"]);
    // WSL has /dev/kvm: virtual machines are set up there too.
    let machines = setting(&["units", "mios-libvirtd-setup.service", "Unit"]);
    assert!(starts_on_wsl(machines));
    Ok(())
}

/// Which machine kind holds which role shape, and which service belongs to which shape.
fn role_shapes() -> Check {
    let blade = setting(&["blade"]);
    let kinds: BTreeSet<_> = blade["node_kinds"].as_table().unwrap().keys().collect();
    assert_eq!(Vec::from_iter(kinds), ["blade", "edge", "node"]);
    let shapes = blade["shapes"].as_table().unwrap();
    let services = &blade["shape_services"];
    assert!(services
        .as_table()
        .unwrap()
        .keys()
        .all(|shape| shapes.contains_key(shape)));
    assert_eq!(shapes.len(), 4);
    for (shape, hosts, service) in [
        ("universal-per-blade", &["blade"][..], "mios-hostapd"),
        ("singleton-across-blades", &["blade"], "mios-wan-gateway"),
        ("blade-or-edge-only", &["blade", "edge"], "mios-pgvector"),
        ("any-node", &["blade", "edge", "node"], "mios-open-webui"),
    ] {
        assert_eq!(list(shapes[shape].get("hosts")), hosts, "{shape}");
        for (other, _) in shapes {
            // A service no shape lists may run anywhere.
            let listed = list(services.get(other)).contains(&service);
            assert_eq!(
                listed,
                other == shape && shape != "any-node",
                "{service} is {other}"
            );
        }
    }
    // The cluster votes with its own machines, and bare metal is one Blade's own affair.
    let any = &shapes["any-node"];
    assert!(list(any.get("roles")).contains(&"quorum-member"));
    assert_eq!(any["quorum_external_arbiter"].as_bool(), Some(false));
    assert_eq!(setting(&["metal", "scope"]).as_str(), Some("per-blade"));
    assert_eq!(setting(&["metal", "implies_peers"]).as_bool(), Some(false));
    Ok(())
}

const ROLES: &str = r#"[blade]
type = "hybrid"
[blade.archetypes]
hybrid = ["gpu-serving", "controller"]
compute = ["gpu-serving"]
extra = ["custom-cap"]
headless = []
[blade.placement]
failover_order = ["localhost", "local"]
"#;

/// The shipped role programs in a private root, on stand-in bare metal.
fn blade_roles() -> Check {
    let programs = ["usr/libexec/mios/role-apply", "usr/libexec/mios/mios-blade"];
    let root = tree(&["usr/lib/mios/paths.sh", "usr/lib/mios/blade.sh"]);
    let at = |path: &str| root.path().join(path);
    let system = regex::Regex::new(r#"([\s"=(]|:-)(/(?:etc|usr|run|var)/)"#)?;
    for program in programs {
        let moved = format!("${{1}}{}$2", root.path().display());
        write(&at(program), &system.replace_all(text(program), moved));
    }
    fs::set_permissions(at(programs[0]), fs::Permissions::from_mode(0o755))?;
    write(&at(TOML), ROLES);
    for role in ["hybrid", "compute"] {
        write(&at(&format!("{UNITS}/mios-{role}.target")), "[Unit]\n");
    }
    let (bin, log) = (at("bin"), at("calls"));
    for name in ["systemctl", "hostnamectl"] {
        stand_in(&bin, name, "#!/bin/sh\necho \"$*\" >>\"$CALLS\"\n");
    }
    let bare_metal = "#!/bin/sh\necho none; exit 1\n";
    stand_in(&bin, "systemd-detect-virt", bare_metal);
    let program = |path: &str, args: &[&str]| {
        run("bash")
            .args([at(path)])
            .args(args)
            .path_first(&bin)
            .env("CALLS", &log)
            .env("MIOS_USR_DIR", repo().join("usr/lib/mios"))
            .env("MIOS_ETC_DIR", at("etc/mios"))
            .env("MIOS_VAR_DIR", at("var/lib/mios"))
            .env("MIOS_VENDOR_TOML", at(TOML))
            .env("MIOS_VENDOR_TOML_D", "/dev/null")
            .env("MIOS_HOST_TOML", at("etc/mios/mios.toml"))
            .env("FAILOVER_STATE_DIR", at("run/mios/failover"))
            .env("CMDLINE_FILE", "/dev/null")
    };
    let blade = |args: &[&str]| program(programs[1], args);
    let markers = || run("ls").args([at("etc/mios/blade.d")]).ok();
    let holds = |path: &str, wanted: &str| has(&fs::read_to_string(at(path))?, &[wanted]);

    program(programs[0], &[]).ok()?;
    assert_eq!(markers()?, "controller\ngpu-serving\n");
    holds("var/lib/mios/role.active", "ROLE=hybrid\n")?;
    holds("calls", "set-default --no-block mios-hybrid.target\n")?;
    holds("run/mios/blade.env", "FAILOVER_ORDER=\"localhost local\"")?;
    holds("run/mios/blade.env", "PLACEMENT_TIER=\"localhost\"")?;

    blade(&["set", "compute"]).ok()?;
    holds("etc/mios/role.conf", "ROLE=\"compute\"\n")?;
    assert_eq!(markers()?, "gpu-serving\n");
    holds("calls", "start --no-block mios-compute.target\n")?;

    blade(&["add-capability", "custom-cap"]).ok()?;
    assert_eq!(markers()?, "custom-cap\ngpu-serving\n");
    // The added capability is still there after the next start.
    blade(&["reapply"]).ok()?;
    assert_eq!(markers()?, "custom-cap\ngpu-serving\n");
    let status = blade(&["status"]).ok()?;
    has(&status, &["Blade Type:   compute\n", "  - custom-cap\n"])?;

    blade(&["set", "toaster"]).refused("'toaster' is not a blade archetype")?;
    blade(&["add-capability", "typo"]).refused("'typo' is not a blade capability")?;
    holds(
        "etc/mios/role.conf",
        "ROLE=\"compute\"\nFEATURES=\"custom-cap\"\n",
    )
}

/// An order of places, then checks of one service, each at a second, with the place it is then given.
const FAILOVER: [&str; 3] = [
    // The third failure moves it; the next move waits for the recovery time.
    r#"["local", "localhost", "cluster"]
1000 failed -> local assigned
1001 failed -> local failed_checks
1002 failed -> localhost transitioned
1010 failed -> localhost failed_checks
1011 failed -> localhost failed_checks
1012 failed -> localhost flapping_suppressed
1200 failed -> cluster transitioned"#,
    // The order is the setting's, not the program's.
    r#"["localhost", "local", "cluster"]
2000 failed -> localhost assigned
2001 failed -> localhost failed_checks
2002 failed -> local transitioned"#,
    // One good check starts the count again.
    r#"["local", "localhost", "cluster"]
3000 failed -> local assigned
3001 failed -> local failed_checks
3002 ok -> local ok
3003 failed -> local failed_checks
3004 failed -> local failed_checks
3005 failed -> localhost transitioned"#,
];

fn failover() -> Check {
    let resolve = |order: &str, checks: &str| {
        let root = tempfile::tempdir()?;
        let limits = "[blade.collapse]\nfail_checks = 3\nrecover_dwell_s = 120";
        let toml = format!("{limits}\n[blade.placement]\nfailover_order = {order}\n");
        write(&root.path().join("mios.toml"), &toml);
        let script = "set -euo pipefail; . usr/lib/mios/blade.sh
            while read -r NOW_OVERRIDE status _; do
                got=$(_resolve_placement_failover guest $status | cut -f1,2 --output-delimiter=' ')
                echo \"$NOW_OVERRIDE $status -> $got\"
            done";
        run("bash")
            .args(["-c", script])
            .input(checks)
            .env("MIOS_USR_DIR", repo().join("usr/lib/mios"))
            .env("MIOS_VENDOR_TOML", root.path().join("mios.toml"))
            .env("MIOS_VENDOR_TOML_D", "/dev/null")
            .env("MIOS_HOST_TOML", "/dev/null")
            .env("FAILOVER_STATE_DIR", root.path().join("state"))
            .done()
    };
    for checks in FAILOVER {
        let (order, checks) = checks.split_once('\n').unwrap();
        let done = resolve(order, &format!("{checks}\n"))?;
        assert_eq!(done.out.trim_end(), checks, "{order}: {}", done.err);
    }
    for (order, why) in [
        (r#"["local", "cloud"]"#, "unknown failover tier: cloud"),
        ("[]", "empty failover_order"),
    ] {
        let done = resolve(order, "1000 failed\n")?;
        assert_ne!(done.code, 0, "{order}");
        has(&done.err, &[why])?;
    }
    Ok(())
}

const CASES: &[Case] = &[
    ("blade ports are baked from the settings", bake),
    ("one host runs one K3s", one_k3s_per_host),
    ("K3s starts no second copy of a service", no_second_copies),
    ("podman accepts every container", podman_accepts),
    ("a WSL guest runs all it can", wsl_guest),
    ("roles stay on the machines for them", role_shapes),
    ("a blade takes and keeps its role", blade_roles),
    ("a failing service moves without flapping", failover),
];
#[test]
fn cases() {
    table(CASES);
}
