// AI-hint: Tests of the firewall, DNS and served ports: the bake steps 30, 44 and 45, the boot-time tailnet-only openings, the VPN guard, and the routes tailscale serve gets on Linux and Windows.
// AI-related: src/mios-rs/mios-tests/src/network_and_tailnet.rs, usr/libexec/mios/mios-rdp, automation/30-dns-config.sh, automation/44-firewall-ports.sh, automation/45-firewall.sh
use crate::{remote_desktop_streaming::stage::miosd_in, support::*};
use regex::{Captures, Regex};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

fn list(path: &[&str]) -> Vec<&'static str> {
    let items = setting(path).as_array().unwrap();
    items.iter().map(|item| item.as_str().unwrap()).collect()
}
/// A shipped setting by its dotted name.
fn shipped(name: &str) -> Value {
    json!(setting(&name.split('.').collect::<Vec<_>>()))
}
/// Fails unless every setting below `table` has its value; null is one that must not be there, in a table that must.
fn ships(table: &str, wanted: Value) -> Check {
    for (name, wanted) in wanted.as_object().unwrap() {
        let (above, key) = name.rsplit_once('.').unwrap_or(("", name));
        let above = format!("{table}.{above}");
        let found = shipped(above.trim_end_matches('.'))[key].clone();
        if found != *wanted {
            return Err(format!("{table}.{name} is {found}, not {wanted}").into());
        }
    }
    Ok(())
}
fn port(key: &str) -> i64 {
    setting(&["ports", key]).as_integer().unwrap()
}
fn sorted(mut items: Vec<String>) -> Vec<String> {
    items.sort();
    items
}
fn read(path: PathBuf) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

/// A bake step alone with `extra` files, over a small common.sh: the real one takes seconds to load.
fn step(script: &str, extra: &[&str]) -> (tempfile::TempDir, Run) {
    let dir = tree(&[&[script], extra].concat());
    write(
        &dir.path().join("automation/lib/common.sh"),
        "mios_log() { :; }\nmios_ok() { echo \"$*\"; }\nmios_err() { echo \"$*\" >&2; }\ndie() { mios_err \"$*\"; exit 1; }\n",
    );
    let run = run("bash").args([dir.path().join(script)]);
    (dir, run)
}

const DNS_STEP: &str = "automation/30-dns-config.sh";
const DROP_INS: [&str; 2] = [
    "usr/lib/systemd/resolved.conf.d/10-adguard.conf",
    "etc/systemd/resolved.conf.d/10-adguard.conf",
];
/// Bakes the DNS drop-ins with one line added to one of them.
fn bake_dns(file: &str, line: &str) -> (tempfile::TempDir, Run) {
    let (dir, run) = step(DNS_STEP, &DROP_INS);
    let text = format!("{}\n{line}\n", text(file));
    write(&dir.path().join(file), &text);
    let run = run.args([dir.path().join("out")]).env("CTX", dir.path());
    (dir, run)
}

/// The miosd that tools/lib/miosd.sh would run.
fn miosd_binary() -> PathBuf {
    let set = |name| std::env::var(name).unwrap_or_default();
    let built = repo().join("src/mios-rs/target");
    let native = Path::new(&set("MIOS_NATIVE_BIN_DIR")).join("miosd");
    let mut found = [
        set("MIOS_MIOSD_BIN").into(),
        native,
        built.join("release/miosd"),
        built.join("debug/miosd"),
    ]
    .into_iter();
    found
        .find(|path: &PathBuf| path.is_file())
        .unwrap_or_default()
}

/// Bakes the container isolation rules with one piece of mios.toml replaced.
fn bake_isolation(old: &str, new: &str) -> (tempfile::TempDir, Run) {
    let (dir, run) = step("automation/45-firewall.sh", &[]);
    let vendor = dir.path().join("usr/share/mios/mios.toml");
    let shipped = text("usr/share/mios/mios.toml");
    assert_eq!(shipped.matches(old).count(), 1, "{old}");
    write(&vendor, &shipped.replace(old, new));
    let run = run
        .env("MIOS_MIOSD_BIN", miosd_binary())
        .env("MIOS_ROOT", dir.path())
        .env("MIOS_VENDOR_TOML", vendor);
    (dir, run)
}

/// firewalld as folders: services/NAME holds ports, zones/NAME/{ports,services,rich} what a zone lets in.
const FIREWALL_CMD: &str = r#"#!/bin/sh
cd "$FAKE" || exit 9
[ "$1" = --permanent ] && shift
echo "$*" >> log
value=${2#*=}
drop() { grep -qxF -- "$value" "$1" || exit 1; grep -vxF -- "$value" "$1" > new; mv new "$1"; }
add() { grep -qxF -- "$value" "$1" || echo "$value" >> "$1"; }
case $1 in
--state|--reload) ;;
--get-services) cd services && echo * ;;
--get-zones) cd zones && echo * ;;
--get-default-zone) echo public ;;
--get-zone-of-interface=*) cat "interface-${1#*=}" 2>/dev/null || { echo no zone; exit 2; } ;;
--new-service=*) : > "services/${1#*=}" ;;
--service=*) f=services/${1#*=}
    case $2 in
    --get-ports) echo $(cat "$f") ;;
    --add-port=*) add "$f" ;;
    --remove-port=*) drop "$f" ;;
    esac ;;
--zone=*) z=zones/${1#*=}
    case $2 in
    --list-ports) echo $(cat "$z/ports") ;;
    --list-services) echo $(cat "$z/services") ;;
    --list-rich-rules) cat "$z/rich" ;;
    --remove-port=*) drop "$z/ports" ;;
    --remove-service=*) drop "$z/services" ;;
    --remove-rich-rule=*) drop "$z/rich" ;;
    --add-service=*) add "$z/services" ;;
    --add-rich-rule=*) add "$z/rich" ;;
    *) exit 2 ;;
    esac ;;
*) exit 2 ;;
esac
"#;

/// A machine whose firewalld, settings and virtualization are stand-ins, for `mios-rdp services-firewall`.
struct Machine(tempfile::TempDir);
impl Machine {
    /// Tailscale's interface is in zone FedoraServer; firewalld knows every tailnet service.
    fn new(zones: &[&str]) -> Machine {
        let machine = Machine(tempfile::tempdir().unwrap());
        for (program, script) in [
            ("firewall-cmd", FIREWALL_CMD),
            ("mios-toml-get", "#!/bin/sh\n[ \"$1\" = --section ] && exec cat \"$FAKE/toml/$2\"\ncat \"$FAKE/toml/$1.$2\" 2>/dev/null || echo \"$3\"\n"),
            ("ip", "#!/bin/sh\necho 'default via 172.25.112.1 dev eth0 proto kernel onlink'\n"),
            ("systemd-detect-virt", "#!/bin/sh\ncat \"$FAKE/virt\"\n! grep -qx none \"$FAKE/virt\"\n"),
            ("wslinfo", "#!/bin/sh\necho nat\n"),
        ] {
            stand_in(&machine.path("bin"), program, script);
        }
        machine.put("virt", "none\n");
        machine.put("interface-tailscale0", "FedoraServer\n");
        for (key, value) in setting(&["firewall"]).as_table().unwrap() {
            let value = serde_json::to_string(value).unwrap();
            machine.put(&format!("toml/firewall.{key}"), &value);
        }
        machine.put("toml/remote.rdp", r#"{"enabled": true}"#);
        for (key, value) in setting(&["ports"]).as_table().unwrap() {
            machine.put(&format!("toml/ports.{key}"), &format!("{value}\n"));
        }
        for service in list(&["firewall", "tailnet_services"]) {
            machine.put(&format!("services/{service}"), "");
        }
        for zone in zones {
            for kind in ["ports", "services", "rich"] {
                machine.put(&format!("zones/{zone}/{kind}"), "");
            }
        }
        machine
    }
    fn path(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }
    fn put(&self, path: &str, text: &str) {
        write(&self.path(path), text);
    }
    fn lines(&self, path: &str) -> Vec<String> {
        sorted(read(self.path(path)).lines().map(String::from).collect())
    }
    fn no_tailnet_zone(self) -> Machine {
        fs::remove_file(self.path("interface-tailscale0")).unwrap();
        self
    }
    /// What the run said.
    fn open(&self) -> Outcome<String> {
        let done = run("bash")
            .args(["usr/libexec/mios/mios-rdp", "services-firewall"])
            .path_first(&self.path("bin"))
            .env("MIOS_TOML_GET", self.path("bin/mios-toml-get"))
            .env("MIOS_MIOSD_BIN", miosd_in(&self.path("bin")))
            .env("FAKE", self.0.path())
            .done()?;
        match done.code {
            0 => Ok(done.err),
            code => Err(format!("exit {code}: {}", done.err).into()),
        }
    }
}
fn rich(cidr: &str, service: &str) -> String {
    let family = if cidr.contains(':') { "ipv6" } else { "ipv4" };
    format!(r#"rule family="{family}" source address="{cidr}" service name="{service}" accept"#)
}
/// The service holding MiOS's own ports, and every other tailnet-only one.
fn tailnet_services() -> Vec<&'static str> {
    let mut services = list(&["firewall", "tailnet_services"]);
    services.push("mios-services");
    services
}

/// Settings with a route of every kind; `; ` stands for a new line.
const SERVE: &str = r#"
[network]; loopback = "127.0.0.1"
[ports]; tailnet_https = 443; portal_tailnet = 8730; agent_share = 8790; forge_ssh = 8422
mcp_gateway = 8710; cockpit = 8110; code_server = 8900
[security.operator_tier]; values = []; toggles = []
[tailscale.serve]; enabled = true
[tailscale.serve.routes.portal]; enabled = true; proto = "https"; front_door = true; path = "/"; upstream = "portal_tailnet"
[tailscale.serve.routes.agent_share]; enabled = true; proto = "https"; front_door = true; path = "/share/"; upstream = "agent_share"
[tailscale.serve.routes.mcp_gateway]; enabled = true; proto = "https"; path = "/mcp/"; upstream = "mcp_gateway"; target_path = "/mcp"
[tailscale.serve.routes.cockpit]; enabled = true; proto = "https"; upstream = "cockpit"; tls = true
[tailscale.serve.routes.code_server]; enabled = false; proto = "https"; upstream = "code_server"
[tailscale.serve.routes.forge_ssh]; enabled = true; proto = "tcp"; upstream = "forge_ssh"
"#;
/// The routes the program must make of [`SERVE`].
const PLAN: [(&str, &str); 5] = [
    ("https:443:/", "http://127.0.0.1:8730"),
    ("https:443:/share/", "http://127.0.0.1:8790"),
    ("https:8110:/", "https+insecure://127.0.0.1:8110"),
    ("https:8710:/mcp/", "http://127.0.0.1:8710/mcp"),
    ("tcp:8422:", "tcp://127.0.0.1:8422"),
];

/// Fails unless the `serve --bg` lines make exactly the plan. An https line without a path is a node port, not a route.
fn makes_the_plan(log: &str) -> Check {
    let line =
        regex::Regex::new(r"(?m)\bserve --bg --(https|tcp)=(\d+)(?: --set-path=(\S+))? (\S+)$")?;
    let routes: BTreeSet<_> = line
        .captures_iter(log)
        .filter(|route| route.get(3).is_some() || &route[1] == "tcp")
        .map(|route| {
            let path = route.get(3).map_or("", |path| path.as_str());
            let at = format!("{}:{}:{path}", &route[1], &route[2]);
            (at, route[4].to_string())
        })
        .collect();
    assert_eq!(routes, PLAN.map(|(at, to)| (at.into(), to.into())).into());
    lacks(log, &["8900", "reset"])
}

/// A tailnet node whose tailscale logs its calls and shows `live` as what is served now.
struct Node(tempfile::TempDir);
impl Node {
    fn new() -> Node {
        let node = Node(tempfile::tempdir().unwrap());
        let tailscale = r#"#!/bin/sh
echo "$*" >> "$FAKE/log"
case " $* " in
*" serve status --json "*) cat "$FAKE/live" ;;
*" status "*) echo "$FAKE_STATUS" ;;
esac
"#;
        for name in ["tailscale", "tailscale.exe"] {
            stand_in(&node.path("bin"), name, tailscale);
        }
        stand_in(&node.path("bin"), "wsl.exe", "#!/bin/sh\nexit 1\n");
        node.settings(SERVE);
        write(&node.path("live"), "{}");
        node
    }
    fn path(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }
    fn settings(&self, text: &str) {
        write(&self.path("vendor.toml"), &text.replace("; ", "\n"));
    }
    fn command(&self, run: Run, status: &str) -> Run {
        run.path_first(&self.path("bin"))
            .env("FAKE", self.0.path())
            .env("FAKE_STATUS", status)
    }
}
fn code_only(script: &str) -> String {
    let script = regex::Regex::new("(?s)<#.*?#>")
        .unwrap()
        .replace_all(script, "");
    let code = script
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'));
    code.collect::<Vec<_>>().join("\n")
}

/// The vendor and host settings are those in `dir`, not this machine's.
fn with_settings(run: Run, dir: &Path) -> Run {
    run.env("MIOS_VENDOR_TOML", dir.join("vendor.toml"))
        .env("MIOS_VENDOR_TOML_D", dir.join("vendor.d"))
        .env("MIOS_HOST_TOML", dir.join("host.toml"))
        .env("MIOS_HOST_TOML_D", dir.join("host.d"))
}

/// A guard run whose nft only logs its calls, over the vendor, host and operator settings in `dir`.
fn guard(dir: &Path, args: &[&str]) -> Run {
    let nft = "#!/bin/sh\necho \"$*\" >> \"$FAKE/log\"\n[ \"$1\" != -f ] || cat > /dev/null\n";
    stand_in(&dir.join("bin"), "nft", nft);
    with_settings(miosd("vpn_killswitch.py"), dir)
        .args(args)
        .path_first(&dir.join("bin"))
        .env("FAKE", dir)
}
const GUARD_OFF: &str = "[network.vpn]\nkillswitch = false\ninterface = \"wgtest0\"\n";
const GUARD_ON: &str = "[network.vpn]\nkillswitch = true\n";
fn guard_settings(vpn: &str) -> String {
    let policy = |key| setting(&["security", "operator_tier", key]);
    let (values, toggles) = (policy("values"), policy("toggles"));
    format!("[identity]\nusername = \"op\"\n[security.operator_tier]\nvalues = {values}\ntoggles = {toggles}\n{vpn}")
}

/// The elements of an XML file with their attributes, without the words. Panics on a file that is no
/// XML (a `--` in a comment is enough): firewalld leaves such a file out.
fn elements(xml: &str) -> BTreeSet<String> {
    let comment = Regex::new("<!--(-?[^-])*-->").unwrap();
    let tag = Regex::new(r#"<(/?)([a-z-]+)(( [a-z]+="[^"<&]*")*)(/?)>"#).unwrap();
    let xml = xml.trim_start_matches("<?xml version=\"1.0\" encoding=\"utf-8\"?>");
    let xml = comment.replace_all(xml, "");
    let (mut open, mut all) = (Vec::new(), BTreeSet::new());
    let words = tag.replace_all(&xml, |one: &Captures| {
        let name = one[2].to_owned();
        if &one[1] == "/" {
            assert_eq!(open.pop(), Some(name));
            return "";
        }
        if !["short", "description"].contains(&&*name) {
            all.insert(name.clone() + &one[3]);
        }
        open.extend(one[5].is_empty().then_some(name));
        ""
    });
    assert!(open.is_empty(), "{open:?}");
    assert!(!words.contains(['<', '>', '&']), "{words}");
    all
}

pub(super) const CASES: &[Case] = &[
    (
        "cluster pods get out, and in only to the kubelet and DNS",
        || {
            let word = |name: &str| shipped(name).as_str().unwrap().to_owned();
            let pods = text("usr/lib/firewalld/zones/mios-pods.xml");
            let out = text("usr/lib/firewalld/policies/mios-pods-out.xml");
            let port =
                |port: u16, protocol: &str| format!("port port=\"{port}\" protocol=\"{protocol}\"");
            let source = |range| format!("source address=\"{}\"", word(range));
            let zone = [
                "zone".into(),
                "forward".into(),
                port(10250, "tcp"),
                port(53, "udp"),
                port(53, "tcp"),
                source("k3s.cluster.cluster_cidr"),
                source("k3s.cluster.service_cidr"),
            ];
            // Fedora's zones for network cards. The default zone of the settings is applied nowhere, and the
            // tailnet and the container bridges sit in "trusted": pods must not reach them this way.
            let uplinks =
                "public FedoraWorkstation FedoraServer home work internal external".split(' ');
            let mut policy: BTreeSet<_> = uplinks
                .map(|zone| format!("egress-zone name=\"{zone}\""))
                .collect();
            policy.extend(
                [
                    "policy target=\"ACCEPT\"",
                    "ingress-zone name=\"mios-pods\"",
                ]
                .map(String::from),
            );
            // Nothing more is in them: a service, a rule or a port would open the host.
            assert_eq!(elements(pods), zone.into());
            assert_eq!(elements(out), policy);
            for more in [
                "<service name=\"ssh\"/>",
                "<rule/>",
                "<source-port port=\"1\" protocol=\"tcp\"/>",
            ] {
                let more = elements(&out.replace("</policy>", &format!("{more}</policy>")));
                assert_eq!(more.len(), elements(out).len() + 1, "{more:?}");
            }
            let tracked =
                files(r"^usr/lib/firewalld/(zones/mios-pods|policies/mios-pods-out)\.xml$");
            assert_eq!(tracked.len(), 2);
            // A reload of firewalld drops the containers' rules; netavark's helper puts them back.
            let preset = text("usr/lib/systemd/system-preset/90-mios.preset");
            let helper = "enable netavark-firewalld-reload.service";
            assert!(preset.lines().any(|line| line == helper));
            Ok(())
        },
    ),
    ("step 44 refuses a bad port before miosd runs", || {
        let (dir, _) = step("automation/44-firewall-ports.sh", &[]);
        let calls = dir.path().join("calls");
        let miosd = stand_in(
            dir.path(),
            "miosd",
            "#!/bin/sh\necho \"$*\" >> \"$CALLS\"\n",
        );
        let bake = |settings: &str| {
            let step = run("bash")
                .args([dir.path().join("automation/44-firewall-ports.sh")])
                .env("MIOS_MIOSD_BIN", &miosd)
                .env("CALLS", &calls);
            settings.split_whitespace().fold(step, |step, setting| {
                let (name, value) = setting.split_once('=').unwrap();
                step.env(&format!("MIOS_{name}"), value)
            })
        };
        for line in "PORTS_SSH=22 | MIOS_FIREWALL_OPEN_PORTS is not set
FIREWALL_OPEN_PORTS=ssh,bad;key PORTS_SSH=22 | invalid [ports] key 'bad;key'
FIREWALL_OPEN_PORTS=ssh | requires numeric MIOS_PORTS_SSH
FIREWALL_OPEN_PORTS=ssh PORTS_SSH=0 | MIOS_PORTS_SSH in the range
FIREWALL_OPEN_PORTS=ssh PORTS_SSH=65536 | MIOS_PORTS_SSH in the range
FIREWALL_OPEN_PORTS= FIREWALL_OPEN_UDP_PORTS=node,bad;key PORTS_NODE=8650 | invalid [ports] key 'bad;key'
FIREWALL_OPEN_PORTS= FIREWALL_OPEN_UDP_PORTS=node PORTS_NODE=0 | MIOS_PORTS_NODE in the range
FIREWALL_OPEN_PORTS= FIREWALL_OPEN_UDP_PORTS=node PORTS_NODE=65536 | MIOS_PORTS_NODE in the range"
            .lines()
        {
            let (settings, why) = line.split_once(" | ").unwrap();
            bake(settings).refused(why)?;
            assert!(!calls.exists(), "miosd ran in spite of: {why}");
        }
        bake("FIREWALL_OPEN_PORTS=ssh,cockpit PORTS_SSH=1 PORTS_COCKPIT=65535").ok()?;
        assert_eq!(read(calls), "firewall-ports\n");
        Ok(())
    }),
    ("step 45 refuses broken isolation rules", || {
        let mode = "mode     = \"observe\"";
        let (_dir, shipped) = bake_isolation(mode, mode);
        has(&shipped.ok()?, &["Container isolation rules verified"])?;
        let ports = "[\"searxng\", \"searxng_internal\"]";
        for (old, new, why) in [
            (mode, "mode = \"on\"", "observe"),
            (ports, "[\"undeclared_port\"]", "undeclared_port"),
        ] {
            let (_dir, run) = bake_isolation(old, new);
            run.refused(why)?;
        }
        // Settings that do not parse, or are gone, must not pass as settings without rules.
        for broken in [
            Some("[network.firewall.container_matrix\nrules = [\n"),
            None,
        ] {
            let (dir, run) = bake_isolation(mode, mode);
            let vendor = dir.path().join("usr/share/mios/mios.toml");
            fs::remove_file(&vendor)?;
            broken.inspect(|text| write(&vendor, text));
            run.refused("mios.toml")?;
        }
        Ok(())
    }),
    ("step 30 installs the DNS drop-ins unchanged", || {
        let out = tempfile::tempdir()?;
        run("bash")
            .args([DNS_STEP])
            .args([out.path()])
            .env("CTX", repo())
            .ok()?;
        for file in DROP_INS {
            let baked = out.path().join(file);
            assert_eq!(read(baked.clone()), text(file), "{file}");
            assert_eq!(fs::metadata(baked)?.permissions().mode() & 0o777, 0o644);
            assert_eq!(unit_values(text(file), "Resolve", "MulticastDNS"), ["yes"]);
        }
        assert_eq!(text(DROP_INS[0]), text(DROP_INS[1]));
        assert_ne!(
            fs::metadata(repo().join(DNS_STEP))?.permissions().mode() & 0o111,
            0
        );
        Ok(())
    }),
    ("step 30 refuses the mDNS port as a DNS server", || {
        let [usr, etc] = DROP_INS;
        let good =
            "DNS=127.0.0.1 ::1 2001:db8::5353 [2001:db8::5353]:53\nFallbackDNS=1.1.1.1#dns.example";
        bake_dns(usr, good).1.ok()?;
        for (file, line) in [
            (usr, "DNS=127.0.0.1:5353"),
            (usr, "DNS=1.1.1.1\nDNS=9.9.9.9 [::1]:5353"),
            (usr, "FallbackDNS=[fe80::1]:5353%eth0#x"),
            (etc, "FallbackDNS=127.0.0.1:5353%lo#mdns.local"),
        ] {
            let (dir, run) = bake_dns(file, line);
            run.refused("mDNS listener")?;
            assert!(
                !dir.path().join("out").join(file).exists(),
                "{line} was installed"
            );
        }
        Ok(())
    }),
    ("MiOS ports open on the tailnet zone alone", || {
        let machine = Machine::new(&["public", "FedoraServer", "trusted", "libvirt"]);
        let tcp = |key: &str| format!("{}/tcp", port(key));
        let plain = ["ssh", "cockpit", "open_webui", "guacamole_web", "rpc_igpu"].map(tcp);
        machine.put(
            "zones/public/ports",
            &format!("{}\n22/tcp\n", plain.join("\n")),
        );
        let lan = "ssh\nsamba\nnfs\nhigh-availability\nkubelet\nmdns\ndhcpv6-client\n";
        machine.put("zones/public/services", lan);
        machine.put("zones/libvirt/services", "cockpit\n");
        let (ssh, cockpit) = (port("ssh"), port("cockpit"));
        machine.put(
            "zones/trusted/ports",
            &format!("{}-{}/tcp\n{cockpit}/udp\n", ssh - 1, ssh + 1),
        );
        let said = machine.open()?;

        let open = list(&["firewall", "open_ports"]);
        assert!(open.contains(&"rpc_igpu") && !open.contains(&"llm_distributed"));
        let udp = list(&["firewall", "open_udp_ports"]);
        let udp = udp.iter().map(|key| format!("{}/udp", port(key)));
        let wanted: BTreeSet<_> = open.iter().map(|key| tcp(key)).chain(udp).collect();
        assert!(
            !wanted.contains(&tcp("ssh_wsl")),
            "only a WSL guest opens this one"
        );
        assert_eq!(
            machine.lines("services/mios-services"),
            Vec::from_iter(wanted)
        );
        let services = sorted(tailnet_services().into_iter().map(String::from).collect());
        assert_eq!(machine.lines("zones/FedoraServer/services"), services);
        assert_eq!(
            machine.lines("zones/public/services"),
            ["dhcpv6-client", "mdns"]
        );
        assert!(machine.lines("zones/libvirt/services").is_empty());
        assert_eq!(
            machine.lines("zones/public/ports"),
            ["22/tcp"],
            "not one of MiOS's ports"
        );
        let calls = machine.lines("log");
        assert!(
            calls.contains(&format!("--zone=trusted --remove-port={ssh}/tcp")),
            "a range holds it"
        );
        assert!(!calls.contains(&format!("--zone=trusted --remove-port={cockpit}/tcp")));
        // DNS alone is open to everyone: the LAN's clients resolve through this machine.
        let everywhere: Vec<_> = calls
            .iter()
            .filter(|call| call.starts_with("--add-port="))
            .collect();
        let dns = port("adguard_dns");
        assert_eq!(
            everywhere,
            [
                &format!("--add-port={dns}/tcp"),
                &format!("--add-port={dns}/udp")
            ]
        );
        has(
            &said,
            &[
                &format!("removed plain {ssh}/tcp from zone public"),
                &format!("{} firewalld services", services.len() - 1),
            ],
        )
    }),
    ("a further zone costs three firewall calls", || {
        let calls = |zones: &[&str]| -> Outcome<usize> {
            let machine = Machine::new(zones);
            machine.open()?;
            Ok(machine.lines("log").len())
        };
        let few = calls(&["public", "FedoraServer"])?;
        let many = calls(&["public", "FedoraServer", "z1", "z2", "z3", "z4", "z5", "z6"])?;
        assert!(
            many <= few + 6 * 3,
            "{few} calls, {many} with six more zones"
        );
        Ok(())
    }),
    ("without a tailnet zone the LAN stays out", || {
        let machine = Machine::new(&["public"]).no_tailnet_zone();
        machine.put(
            "toml/remote.rdp",
            r#"{"allow_lan": true, "lan_cidrs": ["192.168.0.0/16"]}"#,
        );
        machine.put("zones/public/services", "ssh\nsamba\n");
        let stale = [
            rich("192.168.0.0/16", "samba"),
            rich("100.64.0.0/10", "samba"),
        ];
        machine.put("zones/public/rich", &(stale.join("\n") + "\n"));
        machine.open()?;
        let rules = tailnet_services().into_iter();
        let rules = rules.flat_map(|s| [rich("100.64.0.0/10", s), rich("fd7a:115c:a1e0::/48", s)]);
        assert_eq!(machine.lines("zones/public/rich"), sorted(rules.collect()));
        assert!(machine.lines("zones/public/services").is_empty());
        Ok(())
    }),
    ("a WSL guest also lets in its Windows host", || {
        let machine = Machine::new(&["public"]).no_tailnet_zone();
        machine.put("virt", "wsl\n");
        machine.open()?;
        let host = rich("172.25.112.1/32", "mios-services");
        assert!(machine.lines("zones/public/rich").contains(&host));
        let sshd = format!("{}/tcp", port("ssh_wsl"));
        assert!(machine.lines("services/mios-services").contains(&sshd));
        Ok(())
    }),
    ("a missing service or tailnet opens nothing", || {
        let machine = Machine::new(&["public", "FedoraServer"]);
        fs::remove_dir_all(machine.path("services"))?;
        machine.put("services/ssh", "");
        has(&machine.open()?, &["firewalld has no service 'kubelet'"])?;
        assert_eq!(
            machine.lines("zones/FedoraServer/services"),
            ["mios-services", "ssh"]
        );

        let machine = Machine::new(&["public", "FedoraServer"]);
        machine.put("toml/remote.rdp", r#"{"allow_tailscale": false}"#);
        has(&machine.open()?, &["closed everywhere"])?;
        for zone in ["public", "FedoraServer"] {
            assert!(machine.lines(&format!("zones/{zone}/services")).is_empty());
            assert!(machine.lines(&format!("zones/{zone}/rich")).is_empty());
        }
        Ok(())
    }),
    ("the shipped firewall settings keep to the tailnet", || {
        let services = list(&["firewall", "tailnet_services"]);
        for service in ["ssh", "samba", "nfs", "high-availability", "kubelet"] {
            assert!(services.contains(&service), "{service}");
        }
        for lan in ["mdns", "dhcpv6-client", "mios-pxe"] {
            assert!(!services.contains(&lan), "{lan} belongs to the LAN");
        }
        let unit = text("usr/lib/systemd/system/mios-firewall-ports.service");
        let start = "/usr/libexec/mios/mios-rdp services-firewall";
        assert_eq!(unit_values(unit, "Service", "ExecStart"), [start]);
        // [network].allow_ssh is no firewall switch, so it can never open SSH to the LAN.
        lacks(&unit.to_lowercase(), &["allow_ssh"])?;
        lacks(text("usr/libexec/mios/mios-rdp"), &["allow_ssh"])
    }),
    ("Windows opens remote desktops to the tailnet only", || {
        ships(
            "firewall.windows",
            json!({
                "scope_rules": ["RemoteDesktop-UserMode-In-TCP", "RemoteDesktop-UserMode-In-UDP"],
                "disable_rules": ["RemoteDesktop-Shadow-In-TCP", "MiOS-WSL-SSH"],
            }),
        )?;
        let rollback = shipped("firewall.windows.rollback_file")
            .to_string()
            .to_lowercase();
        has(&rollback, &[r#""c:\\programdata\\mios\\"#])?;
        let windows = |key| list(&["firewall", "windows", key]);
        for key in ["rdp", "rdp_gnome", "ssh_wsl", "cpu_node", "llm_heavy"] {
            assert!(windows("expose").contains(&key), "{key} is not reachable");
            assert!(
                windows("tailnet_only").contains(&key),
                "{key} is open to the LAN"
            );
        }
        for private in ["pgvector", "searxng"] {
            assert!(!windows("expose").contains(&private), "{private}");
        }
        ships(
            "ports",
            json!({"ssh_wsl": 22, "cpu_node": 8510, "llm_heavy": 8520}),
        )?;
        // The Windows host forwards these ports itself; its installers never call tailscale serve.
        let serve = regex::Regex::new("tailscale(\\.exe)?['\"]?\\s+serve")?;
        for script in ["Get-MiOS.ps1", "build-mios.ps1"] {
            assert!(!serve.is_match(&code_only(text(script))), "{script}");
        }
        assert!(serve.is_match(&code_only("# x\n& tailscale.exe serve status")));
        Ok(())
    }),
    ("tailscale serves the portal behind its login", || {
        ships(
            "tailscale",
            json!({
                "serve.enabled": true,
                "serve.reclaim_root": true,
                "serve.defaults": {"proto": "https", "path": "/"},
                "services.enabled": true,
                "services.rdp-gnome.enabled": true,
                "services.rdp-gnome.routes": ["rdp_gnome"],
                // The native RDP server listens on the tailnet itself.
                "services.rdp": null,
            }),
        )?;
        // No proto of its own: these take the one in the defaults.
        ships(
            "tailscale.serve.routes",
            json!({
                "portal.enabled": true, "portal.require_auth": true, "portal.path": "/", "portal.proto": null,
                "guacamole.enabled": true, "guacamole.require_auth": true,
                "rdp.enabled": false, "rdp_gnome.enabled": false, "pgvector.enabled": false,
                "agent_share.enabled": false, "agent_share.proto": null,
                "ttyd_bash.enabled": false, "ttyd_bash.proto": null,
                "code_server.proto": null, "forge_http.proto": null, "forge_ssh.proto": "tcp",
            }),
        )
    }),
    ("a Linux node plans the routes of the settings", || {
        let node = Node::new();
        let status = r#"{"BackendState": "Running", "Self": {"DNSName": "node.ts.net."}}"#;
        let sync = with_settings(miosd("mios-tailscale-sync"), node.0.path())
            .args(["--dry-run"])
            .env("MIOS_USER_TOML", node.path("user.toml"));
        makes_the_plan(&node.command(sync, status).ok()?)?;
        let calls = read(node.path("log"));
        has(&calls, &["status"])?;
        lacks(&calls, &["serve --bg"])
    }),
    ("the VPN guard ships off", || {
        ships("network.vpn", json!({"killswitch": false}))?;
        let interface = setting(&["network", "vpn", "interface"]).as_str().unwrap();
        assert!(regex::Regex::new("^[A-Za-z0-9_.-]{1,15}$")?.is_match(interface));
        let toggles = list(&["security", "operator_tier", "toggles"]);
        let values = list(&["security", "operator_tier", "values"]);
        assert!(toggles.contains(&"network.vpn.killswitch"));
        assert!(![toggles, values]
            .concat()
            .contains(&"network.vpn.interface"));
        let unit = text("usr/lib/systemd/system/mios-vpn-killswitch.service");
        let program = "/usr/libexec/mios/net/vpn_killswitch.py";
        let condition = format!("{program} --condition");
        assert!(unit_values(unit, "Service", "ExecCondition").contains(&condition.as_str()));
        assert_eq!(unit_values(unit, "Service", "ExecStart"), [program]);
        assert!(
            !regex::Regex::new(r"\bwg0\b")?.is_match(unit),
            "the interface is a setting"
        );
        Ok(())
    }),
    ("the VPN guard drops what is not for the tunnel", || {
        let dir = tempfile::tempdir()?;
        let dir = dir.path();
        write(&dir.join("vendor.toml"), &guard_settings(GUARD_OFF));
        let rules = guard(dir, &["--render-only", "--peer", "203.0.113.50:51820"]).ok()?;
        let wanted = "table inet mios_vpn_guard
set local_ipv4
10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16
set local_ipv6
::1/128
chain output_mangle
meta mark set 0x100 accept
chain output_filter
policy drop;
meta mark 0x100 accept
oifname \"wgtest0\" accept
ip daddr 127.0.0.1 udp dport 53 accept
ip daddr 127.0.0.1 tcp dport 53 accept
ip daddr 203.0.113.50 udp dport 51820 accept";
        has(&rules, &wanted.lines().collect::<Vec<_>>())?;
        let other = guard(dir, &["--render-only", "--interface", "wgtest1"]).ok()?;
        has(&other, &["oifname \"wgtest1\" accept"])?;
        lacks(&other, &["wgtest0"])?;
        for (args, did) in [
            (&["--dry-run"][..], "applied"),
            (&["--dry-run", "--flush"], "flushed"),
        ] {
            let answer: Value = serde_json::from_str(&guard(dir, args).ok()?)?;
            assert_eq!(
                (&answer["status"], &answer[did]),
                (&json!("dry_run"), &json!(false))
            );
        }
        assert_eq!(read(dir.join("log")), "", "a dry run leaves nft alone");
        // Without an interface in the settings there is no guard to build.
        write(&dir.join("vendor.toml"), &guard_settings(""));
        let done = guard(dir, &["--render-only"]).done()?;
        assert_eq!(done.code, 1, "{}", done.err);
        lacks(&done.out, &["table inet"])
    }),
    ("the VPN guard starts only when switched on", || {
        let dir = tempfile::tempdir()?;
        let dir = dir.path();
        let home = dir.join("home");
        let operator = home.join(".config/mios/mios.toml");
        write(&operator, "");
        write(&dir.join("vendor.toml"), &guard_settings(GUARD_OFF));
        let asked = || {
            Outcome::Ok(
                guard(dir, &["--condition"])
                    .env("MIOS_USER_TOML", &operator)
                    .done()?
                    .code,
            )
        };
        assert_eq!(asked()?, 1, "off");
        write(&operator, GUARD_ON);
        assert_eq!(asked()?, 0, "on");
        write(&operator, "[network.vpn]\nkillswitch = \"true\"\n");
        assert_eq!(asked()?, 255, "not a switch");
        write(&operator, "");
        write(&dir.join("host.toml"), GUARD_ON);
        assert_eq!(asked()?, 0, "on for this machine");
        assert_eq!(read(dir.join("log")), "");
        guard(dir, &[]).ok()?;
        guard(dir, &["--flush"]).ok()?;
        assert_eq!(
            read(dir.join("log")),
            "-f -\ndelete table inet mios_vpn_guard\n"
        );

        // Only root looks the operator's account up; the unit runs as root.
        if run("id").args(["-u"]).ok()?.trim() != "0" {
            println!("not root: the lookup of the operator account was not checked");
            return Ok(());
        }
        fs::remove_file(dir.join("host.toml"))?;
        let passwd = format!(
            "#!/bin/sh\n[ \"$*\" = 'passwd -- op' ] && echo 'op:x:0:0::{}:/bin/sh'\n",
            home.display()
        );
        for (getent, setting, code) in [
            (&passwd[..], "", 1),
            (&passwd, GUARD_ON, 0),
            ("#!/bin/sh\nexit 2\n", GUARD_ON, 255),
        ] {
            stand_in(&dir.join("bin"), "getent", getent);
            write(&operator, setting);
            assert_eq!(
                guard(dir, &["--condition"]).done()?.code,
                code,
                "{getent}{setting}"
            );
        }
        Ok(())
    }),
];
