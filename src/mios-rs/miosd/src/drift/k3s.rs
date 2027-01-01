// AI-hint: k3s fleet checks for the miosd drift runner: every shared tailnet name has one publisher and the committed front-door manifests are the SSOT's rendering; [k3s.cluster] never yields an even etcd membership or a server on a non-server disk.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_k3s_tailscale_frontdoors.rs, src/mios-rs/mios-runtime/src/port/mios_k3s_cluster_config.rs, usr/share/mios/mios.toml, automation/98-drift-checks.sh
// AI-doc: usr/share/doc/mios/adr/0031-k3s-fleet-conversion-and-tailnet-service-names.md

use super::audit::{self, Audit};
use super::{Check, DriftCtx, Verdict};
use mios_runtime::port::{
    mios_k3s_cluster_config as config, mios_k3s_tailscale_frontdoors as frontdoors,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

pub struct TailnetPublishersCheck;
impl Check for TailnetPublishersCheck {
    fn id(&self) -> &'static str {
        "check_tailnet_publishers"
    }
    fn describe(&self) -> &'static str {
        "Assert every shared tailnet name has exactly one publisher and its manifests are current"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(publishers(&ctx.root))
    }
}

pub struct K3sClusterCheck;
impl Check for K3sClusterCheck {
    fn id(&self) -> &'static str {
        "check_k3s_cluster"
    }
    fn describe(&self) -> &'static str {
        "Assert the [k3s.cluster] membership rules hold for every fleet shape"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(cluster(&ctx.root, &PROJECTOR))
    }
}

const SSOT: &str = "usr/share/mios/mios.toml";
const FRAGMENTS: &str = "usr/lib/mios/mios.d";
/// Fewer servers than this is not an etcd cluster.
const SMALLEST_CLUSTER: usize = 3;

fn all_clear(errors: Vec<String>, message: &str) -> Audit {
    if errors.is_empty() {
        Ok(message.into())
    } else {
        Err(errors.join("\n"))
    }
}

/// Only the vendor tier of the tree at `root`: no MIOS_* override and no layer of this host.
fn publishers(root: &Path) -> Audit {
    let file = root.join(SSOT);
    if !file.is_file() {
        return Err(format!("{SSOT}: not a regular file"));
    }
    let doc = frontdoors::vendor_tier(file, &root.join(FRAGMENTS)).map_err(|e| e.to_string())?;
    let (errors, files) =
        names(&doc, root).map_err(|e| format!("[k3s.tailscale_operator] does not render: {e}"))?;
    let errors = match files {
        Some(files) => committed(&files, root)?,
        None => errors,
    };
    all_clear(
        errors,
        "one publisher per name; front-door manifests equal their SSOT rendering",
    )
}

type Rendered = BTreeMap<String, String>;

/// What is wrong with the publishers, or what the front doors render to when nothing is.
fn names(doc: &Value, root: &Path) -> Result<(Vec<String>, Option<Rendered>), String> {
    let operator_on = frontdoors::is_on(&frontdoors::table_at(doc, "k3s.tailscale_operator")?);
    let records = frontdoors::table_at(doc, "k3s.tailscale_operator.services")?;
    let doors = frontdoors::frontdoors(&records)?;
    let operated: BTreeSet<&str> = doors.iter().map(|(name, _)| *name).collect();
    // The scalars beside the names are settings for all of them.
    let catalogue = frontdoors::table_at(doc, "tailscale.services")?;
    let tables = || {
        catalogue
            .iter()
            .filter_map(|(name, entry)| Some((name.as_str(), entry.as_table()?)))
    };
    let served: BTreeSet<&str> = tables()
        .filter(|(_, entry)| frontdoors::is_on(entry))
        .map(|(name, _)| name)
        .collect();
    let mut shared: BTreeSet<&str> = tables().map(|(name, _)| name).collect();
    shared.extend(&operated);

    let mut errors = Vec::new();
    if shared.is_empty() {
        errors.push(
            "[tailscale.services] declares no shared name: the check would pass over an empty set"
                .into(),
        );
    }
    for name in shared {
        match (served.contains(name), operated.contains(name)) {
            (true, true) => errors.push(format!(
                "svc:{name}: more than one publisher: per-node serve ([tailscale.services.{name}].enabled) \
                 and the operator ([k3s.tailscale_operator.services.{name}].enabled); turn one off"
            )),
            (false, false) => errors.push(format!(
                "svc:{name}: no publisher: per-node serve is off and no operator record is on"
            )),
            (false, true) if !operator_on => errors.push(format!(
                "svc:{name}: no publisher: its operator record is on but [k3s.tailscale_operator].enabled is false"
            )),
            _ => {}
        }
    }
    // Two publishers are already named above, with both switches.
    errors.extend(
        frontdoors::check_one_publisher(doc, &doors)?
            .into_iter()
            .filter(|error| !error.contains("more than one publisher")),
    );
    errors.extend(frontdoors::check_workloads(doc, &records, &doors, root)?);
    let files = errors
        .is_empty()
        .then(|| frontdoors::render(doc, root))
        .transpose()?;
    Ok((errors, files))
}

/// How the committed manifest folder differs from `files`.
fn committed(files: &Rendered, root: &Path) -> Result<Vec<String>, String> {
    let generated = frontdoors::GENERATED_REL;
    let folder = root.join(generated);
    let mut errors: Vec<String> = frontdoors::drift(files, &folder)
        .map_err(|e| format!("{generated}: {e}"))?
        .iter()
        .map(|name| {
            format!(
                "{generated}/{name} differs from the vendor tier's rendering \
                 (regenerate: mios-k3s-tailscale-frontdoors --root .)"
            )
        })
        .collect();
    // k3s applies every manifest it finds, whatever its name.
    let mut found = Vec::new();
    manifests(&folder, "", &mut found).map_err(|e| format!("{generated}: {e}"))?;
    found.sort();
    errors.extend(
        found
            .iter()
            .filter(|name| !files.contains_key(*name))
            .map(|name| {
                format!(
                    "{generated}/{name} is not rendered from [k3s.tailscale_operator]: k3s would apply it"
                )
            }),
    );
    Ok(errors)
}

/// Every manifest under `folder` by relative path; a link counts as a file, as it does for k3s.
fn manifests(folder: &Path, prefix: &str, found: &mut Vec<String>) -> std::io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
        if entry.file_type()?.is_dir() {
            manifests(&entry.path(), &format!("{name}/"), found)?;
        } else if [".yaml", ".yml", ".json"]
            .iter()
            .any(|extension| name.ends_with(extension))
        {
            found.push(name);
        }
    }
    Ok(())
}

/// The two rules under test. The gate runs the projector's own; a test plants a broken one.
struct Rules {
    section: fn(&Table) -> Result<Table, String>,
    quorum: fn(usize, usize) -> usize,
}

const PROJECTOR: Rules = Rules {
    section: config::cluster_section,
    quorum: config::quorum,
};

/// One host of an imagined fleet, under the SSOT's own disk-class policy.
struct Host<'a> {
    machines: &'a [String],
    local: &'a str,
    role: &'a str,
    storage: &'a [(&'a str, &'a str)],
    servers: usize,
}

impl Host<'_> {
    fn start(&self, rules: &Rules, policy: &Table) -> Result<Table, String> {
        (rules.section)(&self.k3s(policy))
    }

    fn k3s(&self, policy: &Table) -> Table {
        let mut cluster = policy.clone();
        // Whether the machine running this check holds etcd data must not decide the outcome.
        cluster.remove("etcd_member_dir");
        cluster.insert("role".into(), self.role.into());
        cluster.insert("servers".into(), Value::Integer(self.servers as i64));
        let classes = self
            .storage
            .iter()
            .map(|(name, class)| (name.to_string(), Value::from(*class)));
        cluster.insert("storage".into(), Value::Table(classes.collect()));
        Table::from_iter([
            ("machines".into(), Value::from(self.machines.to_vec())),
            ("agents".into(), Value::Array(Vec::new())),
            ("machine_name".into(), self.local.into()),
            ("cluster".into(), Value::Table(cluster)),
        ])
    }
}

fn is_set(value: Option<&Value>) -> bool {
    match value {
        None => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(rows)) => !rows.is_empty(),
        Some(Value::Table(rows)) => !rows.is_empty(),
        Some(_) => true,
    }
}

fn cluster(root: &Path, rules: &Rules) -> Audit {
    let mut layers: Vec<PathBuf> = vec![root.join(SSOT)];
    layers.extend(mios_resolver::layers::fragments(&root.join(FRAGMENTS)));
    let doc = config::merge(&layers)?;
    config::plan(&doc).map_err(|e| format!("{SSOT} [k3s.cluster] does not render: {e}"))?;
    let k3s = doc.get("k3s").and_then(Value::as_table);
    let policy = k3s
        .and_then(|k3s| k3s.get("cluster"))
        .and_then(Value::as_table);
    let (Some(k3s), Some(policy)) = (k3s, policy) else {
        return Err(format!("{SSOT} has no [k3s.cluster] table"));
    };
    let classes = |key: &str| -> BTreeSet<&str> {
        policy
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect()
    };
    let (known, allowed) = (classes("storage_classes"), classes("server_storage"));
    let weak: Vec<&str> = known.difference(&allowed).copied().collect();
    let full = policy
        .get("servers")
        .and_then(Value::as_integer)
        .and_then(|count| usize::try_from(count).ok())
        .ok_or("[k3s.cluster].servers is not a count")?;

    let mut errors = Vec::new();
    if ["machines", "machine_name"]
        .iter()
        .any(|key| is_set(k3s.get(*key)))
        || ["storage", "role"]
            .iter()
            .any(|key| is_set(policy.get(*key)))
    {
        errors.push("the vendor tier names a machine, a role or a disk: [k3s] membership is set per host in /etc/mios/mios.toml".into());
    }
    if weak.is_empty() {
        errors.push("[k3s.cluster].storage_classes holds no class outside server_storage: nothing is ever refused as a server".into());
    }
    if full < SMALLEST_CLUSTER {
        errors.push(format!(
            "[k3s.cluster].servers = {full}: fewer than three servers is not an etcd cluster"
        ));
    }
    // A rule can hold at one size only, so the next odd size is tried as well.
    for servers in [full, full + 2] {
        errors.extend(fleets(rules, policy, weak.first().copied(), servers));
    }
    errors.extend(refusals(rules, policy, &weak, full));
    all_clear(
        errors,
        "one odd etcd membership per fleet shape; non-server disk classes refused as servers",
    )
}

/// Every fleet up to twice a full membership, with every number of machines on a `weak` disk.
fn fleets(rules: &Rules, policy: &Table, weak: Option<&str>, servers: usize) -> Vec<String> {
    let mut errors = Vec::new();
    for size in 1..=2 * servers {
        let machines: Vec<String> = (0..size).map(|n| format!("m{n}")).collect();
        for down in 0..weak.map_or(1, |_| size) {
            let storage: Vec<(&str, &str)> = machines[..down]
                .iter()
                .filter_map(|name| Some((name.as_str(), weak?)))
                .collect();
            // A machine is a voter when it may start as a server.
            let voters: Vec<&str> = machines
                .iter()
                .map(String::as_str)
                .filter(|local| {
                    let host = Host {
                        machines: &machines,
                        local,
                        role: config::SERVER_ROLES[1],
                        storage: &storage,
                        servers,
                    };
                    host.start(rules, policy).is_ok()
                })
                .collect();
            let eligible = size - down;
            let want = (rules.quorum)(eligible, servers);
            let top = eligible.min(servers);
            if voters.len() != want || want.is_multiple_of(2) || want > top || want + 2 <= top {
                errors.push(format!(
                    "a fleet of {size} machines with {down} ineligible ({eligible} eligible), sized for {servers} \
                     servers, runs {} ({}); the rule is the largest odd count <= {top}: an odd count, never two",
                    voters.len(),
                    voters.join(", ")
                ));
            }
        }
    }
    errors
}

/// A disk that cannot hold etcd is refused by name, whether or not the fleet has a roster.
fn refusals(rules: &Rules, policy: &Table, weak: &[&str], servers: usize) -> Vec<String> {
    let mut errors = Vec::new();
    let roster = ["a".to_owned(), "b".to_owned()];
    for class in weak {
        for role in config::SERVER_ROLES {
            for (machines, shape) in [
                (&roster[..], "with a roster"),
                (&[][..], "without a roster"),
            ] {
                let host = Host {
                    machines,
                    local: "b",
                    role,
                    storage: &[("b", *class)],
                    servers,
                };
                match host.start(rules, policy) {
                    Ok(_) => {
                        errors.push(format!("a {class} machine was accepted as {role} {shape}"))
                    }
                    Err(why) if !why.contains(&format!("b ({class}) refused as a server")) => {
                        errors.push(format!(
                            "a {class} machine as {role} {shape} was refused without naming it: {why}"
                        ));
                    }
                    Err(_) => {}
                }
            }
        }
    }
    if let Some(class) = weak.first() {
        let unnamed = Host {
            machines: &[],
            local: "",
            role: config::SERVER_ROLES[1],
            storage: &[("b", *class)],
            servers,
        };
        if unnamed.start(rules, policy).is_ok() {
            errors.push("a server role was accepted while [k3s.cluster.storage] has entries and [k3s].machine_name is empty".into());
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use std::os::unix::fs::symlink;

    const FIXTURE: &str = r#"
[ports]
open_webui = 8200
[k3s]
machines = []
agents = []
machine_name = ""
node_ip = ""
[k3s.cluster]
role = ""
server_url = ""
token_file = "/etc/rancher/k3s/cluster-token"
storage_classes = ["nvme", "ssd", "hdd", "usb-storage"]
server_storage = ["nvme", "ssd"]
unlisted_storage = "ssd"
servers = 3
etcd_member_dir = "/"
[k3s.cluster.storage]
[k3s.manifests]
output_dir = "workloads"
namespace = "mios"
[k3s.workloads.open-webui]
tailscale_service = "open-webui"
port_key = "open_webui"
[tailscale.services]
clients = ["autogroup:owner"]
portal = { enabled = true }
open-webui = { enabled = true }
[k3s.tailscale_operator]
enabled = false
repo = "https://charts.example"
chart = "tailscale-operator"
version = "1.106.4"
namespace = "tailscale"
operator_tags = ["tag:k8s-operator"]
proxygroup = "mios-frontdoor"
replicas = 2
tags = ["tag:mios-blade"]
oauth_secret_dir = "/etc/rancher/k3s/oauth"
[k3s.tailscale_operator.services.open-webui]
enabled = false
workload = "open-webui"
port_key = "open_webui"
"#;

    type Edits = &'static [(&'static str, &'static str)];

    /// `doc` with each dotted key set to a TOML value, or removed when the value is empty.
    fn edited(mut doc: Table, edits: Edits) -> Table {
        for (dotted, value) in edits {
            let (parents, key) = dotted.rsplit_once('.').unwrap_or(("", dotted));
            let mut table = &mut doc;
            for parent in parents.split('.').filter(|parent| !parent.is_empty()) {
                table = table
                    .entry(parent)
                    .or_insert_with(|| Value::Table(Table::new()))
                    .as_table_mut()
                    .unwrap();
            }
            if value.is_empty() {
                assert!(table.remove(key).is_some(), "{dotted} was not there");
            } else {
                let mut parsed: Table = format!("v = {value}").parse().unwrap();
                table.insert(key.into(), parsed.remove("v").unwrap());
            }
        }
        doc
    }

    fn fixture(edits: Edits) -> Table {
        edited(FIXTURE.parse().unwrap(), edits)
    }

    fn lines(audit: Audit, root: &Path) -> Vec<String> {
        let (mark, text) = match audit {
            Ok(text) => ("ok: ", text),
            Err(text) => ("", text),
        };
        let root = format!("{}/", root.display());
        text.lines()
            .map(|line| format!("{mark}{}", line.replace(&root, "")))
            .collect()
    }

    /// Names every row whose outcome was not the one wanted.
    fn report(failed: Vec<String>) {
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }

    const CLEAR: &str =
        "ok: one publisher per name; front-door manifests equal their SSOT rendering";
    const ODD: &str =
        "ok: one odd etcd membership per fleet shape; non-server disk classes refused as servers";
    const FOLDER: &str = "usr/share/mios/k3s-manifests/generated/tailscale";
    const OPERATOR: &str = "k3s.tailscale_operator.enabled";
    const RECORD: &str = "k3s.tailscale_operator.services.open-webui.enabled";
    const SERVE: &str = "tailscale.services.open-webui.enabled";
    /// The operator publishes the name instead of per-node serve.
    const TAKEN: Edits = &[(OPERATOR, "true"), (RECORD, "true"), (SERVE, "false")];
    const MEMBER: &str = "the vendor tier names a machine, a role or a disk: [k3s] membership is set per host in /etc/mios/mios.toml";
    const ANY: fn(&Path) = |_| {};

    fn write_rendering(root: &Path) {
        let doc = Value::Table(fixture(TAKEN));
        for (name, text) in frontdoors::render(&doc, root).unwrap() {
            fs::write(root.join(FOLDER).join(name), text).unwrap();
        }
    }

    #[test]
    fn plants_are_named() {
        type Run = fn(&Path) -> Audit;
        const TAILNET: Run = publishers;
        const CLUSTER: Run = |root| cluster(root, &PROJECTOR);
        const ODD_COUNT: &str = "usr/share/mios/mios.toml [k3s.cluster] does not render: [k3s.cluster].servers must be an odd positive integer: an even etcd membership adds no fault tolerance";
        const NO_CLASSES: &str = "usr/share/mios/mios.toml [k3s.cluster] does not render: [k3s.cluster].storage_classes must be a non-empty list of disk classes";
        const NO_SERVER_CLASSES: &str = "usr/share/mios/mios.toml [k3s.cluster] does not render: [k3s.cluster].server_storage must be a non-empty list of disk classes";
        const UNLISTED: &str = "usr/share/mios/mios.toml [k3s.cluster] does not render: [k3s.cluster].unlisted_storage must be one of storage_classes";
        // (name, check, SSOT edits, tree edits, exact findings)
        type Row = (&'static str, Run, Edits, fn(&Path), &'static [&'static str]);
        let rows: &[Row] = &[
            ("per-node serve publishes", TAILNET, &[], ANY, &[CLEAR]),
            ("the operator publishes", TAILNET, TAKEN, write_rendering, &[CLEAR]),
            (
                "two publishers",
                TAILNET,
                &[(RECORD, "true")],
                ANY,
                &["svc:open-webui: more than one publisher: per-node serve ([tailscale.services.open-webui].enabled) and the operator ([k3s.tailscale_operator.services.open-webui].enabled); turn one off"],
            ),
            (
                "no publisher",
                TAILNET,
                &[(SERVE, "false")],
                ANY,
                &["svc:open-webui: no publisher: per-node serve is off and no operator record is on"],
            ),
            (
                "a record of an operator that is off",
                TAILNET,
                &[(RECORD, "true"), (SERVE, "false")],
                ANY,
                &["svc:open-webui: no publisher: its operator record is on but [k3s.tailscale_operator].enabled is false"],
            ),
            (
                "no shared name",
                TAILNET,
                &[("tailscale.services.portal", ""), ("tailscale.services.open-webui", "")],
                ANY,
                &["[tailscale.services] declares no shared name: the check would pass over an empty set"],
            ),
            (
                "a name outside the catalogue",
                TAILNET,
                &[(OPERATOR, "true"), ("k3s.tailscale_operator.services.other", "{ enabled = true, workload = 'x', port = 80 }")],
                ANY,
                &[
                    "svc:other: not in the [tailscale.services] catalogue (at most 10 names)",
                    "svc:other: [k3s.tailscale_operator.services.other] points at no [k3s.workloads] record (workload = 'x')",
                ],
            ),
            (
                "a name with no rendered workload",
                TAILNET,
                TAKEN,
                |root| fs::remove_file(root.join("workloads/open-webui.yaml")).unwrap(),
                &["svc:open-webui: workload open-webui has no rendered manifest (workloads/open-webui.yaml): the name would have no backend"],
            ),
            (
                "a workload that serves another name on another port",
                TAILNET,
                &[
                    (OPERATOR, "true"),
                    (RECORD, "true"),
                    (SERVE, "false"),
                    ("k3s.workloads.open-webui.tailscale_service", "'portal'"),
                    ("k3s.workloads.open-webui.port_key", "'portal'"),
                ],
                ANY,
                &[
                    "svc:open-webui: [k3s.workloads.open-webui].tailscale_service is 'portal', not this name",
                    "svc:open-webui: [k3s.tailscale_operator.services.open-webui] port is not [ports].portal, the port workload open-webui serves",
                ],
            ),
            (
                "another namespace, record off",
                TAILNET,
                &[("k3s.tailscale_operator.services.open-webui.namespace", "'other'")],
                ANY,
                &["svc:open-webui: [k3s.tailscale_operator.services.open-webui].namespace is 'other' but workloads are rendered into [k3s.manifests].namespace = 'mios'; a front door reaches only its own namespace (leave namespace out)"],
            ),
            (
                "one replica",
                TAILNET,
                &[(OPERATOR, "true"), ("k3s.tailscale_operator.replicas", "1")],
                ANY,
                &["[k3s.tailscale_operator] does not render: [k3s.tailscale_operator].replicas must be an integer >= 2 (an HA ProxyGroup)"],
            ),
            (
                "a pasted secret, operator off",
                TAILNET,
                &[("k3s.tailscale_operator.client_secret", "'hush'")],
                ANY,
                &["[k3s.tailscale_operator] does not render: [k3s.tailscale_operator] has unknown keys: client_secret"],
            ),
            (
                "a catalogue that is no table",
                TAILNET,
                &[("tailscale.services", "'x'")],
                ANY,
                &["[k3s.tailscale_operator] does not render: [tailscale.services] must be a table"],
            ),
            (
                "front doors never written",
                TAILNET,
                TAKEN,
                ANY,
                &[
                    "usr/share/mios/k3s-manifests/generated/tailscale/mios-tailscale-operator.yaml differs from the vendor tier's rendering (regenerate: mios-k3s-tailscale-frontdoors --root .)",
                    "usr/share/mios/k3s-manifests/generated/tailscale/mios-tailscale-proxygroup.yaml differs from the vendor tier's rendering (regenerate: mios-k3s-tailscale-frontdoors --root .)",
                    "usr/share/mios/k3s-manifests/generated/tailscale/mios-tailscale-svc-open-webui.yaml differs from the vendor tier's rendering (regenerate: mios-k3s-tailscale-frontdoors --root .)",
                ],
            ),
            (
                "a front door edited by hand",
                TAILNET,
                TAKEN,
                |root| {
                    write_rendering(root);
                    fs::write(root.join(FOLDER).join("mios-tailscale-proxygroup.yaml"), "# hand edit\n").unwrap();
                },
                &["usr/share/mios/k3s-manifests/generated/tailscale/mios-tailscale-proxygroup.yaml differs from the vendor tier's rendering (regenerate: mios-k3s-tailscale-frontdoors --root .)"],
            ),
            (
                "a front door written by hand",
                TAILNET,
                &[],
                |root| fs::write(root.join(FOLDER).join("mios-tailscale-by-hand.yaml"), "kind: Namespace\n").unwrap(),
                &[
                    "usr/share/mios/k3s-manifests/generated/tailscale/mios-tailscale-by-hand.yaml differs from the vendor tier's rendering (regenerate: mios-k3s-tailscale-frontdoors --root .)",
                    "usr/share/mios/k3s-manifests/generated/tailscale/mios-tailscale-by-hand.yaml is not rendered from [k3s.tailscale_operator]: k3s would apply it",
                ],
            ),
            (
                "manifests under any name, nested or linked",
                TAILNET,
                &[],
                |root| {
                    let folder = root.join(FOLDER);
                    fs::create_dir(folder.join("target")).unwrap();
                    fs::write(folder.join("target/b.json"), "{}").unwrap();
                    fs::write(folder.join("notes.txt"), "").unwrap();
                    symlink("/no-such-file", folder.join("a.yml")).unwrap();
                },
                &[
                    "usr/share/mios/k3s-manifests/generated/tailscale/a.yml is not rendered from [k3s.tailscale_operator]: k3s would apply it",
                    "usr/share/mios/k3s-manifests/generated/tailscale/target/b.json is not rendered from [k3s.tailscale_operator]: k3s would apply it",
                ],
            ),
            (
                "no manifest folder",
                TAILNET,
                &[],
                |root| fs::remove_dir_all(root.join(FOLDER)).unwrap(),
                &["usr/share/mios/k3s-manifests/generated/tailscale: No such file or directory (os error 2)"],
            ),
            (
                "tailnet: a fragment turns serve off",
                TAILNET,
                &[],
                |root| fragment(root, "[tailscale.services.portal]\nenabled = false\n"),
                &["svc:portal: no publisher: per-node serve is off and no operator record is on"],
            ),
            (
                "tailnet: no SSOT",
                TAILNET,
                &[],
                |root| fs::remove_file(root.join(SSOT)).unwrap(),
                &["usr/share/mios/mios.toml: not a regular file"],
            ),
            ("the vendor policy", CLUSTER, &[], ANY, &[ODD]),
            (
                "a slow disk as a server",
                CLUSTER,
                &[
                    ("k3s.machines", "['negblade', 'b', 'c']"),
                    ("k3s.machine_name", "'negblade'"),
                    ("k3s.cluster.role", "'server'"),
                    ("k3s.cluster.storage.negblade", "'hdd'"),
                ],
                ANY,
                &["usr/share/mios/mios.toml [k3s.cluster] does not render: negblade (hdd) refused as a server: storage class not in [\"nvme\", \"ssd\"]"],
            ),
            ("the vendor names this machine", CLUSTER, &[("k3s.machine_name", "'a'")], ANY, &[MEMBER]),
            ("the vendor names a role", CLUSTER, &[("k3s.cluster.role", "'server-init'")], ANY, &[MEMBER]),
            ("the vendor names a disk", CLUSTER, &[("k3s.cluster.storage.a", "'ssd'")], ANY, &[MEMBER]),
            (
                "the vendor names a fleet",
                CLUSTER,
                &[
                    ("k3s.machines", "['a']"),
                    ("k3s.machine_name", "'a'"),
                    ("k3s.cluster.role", "'server-init'"),
                ],
                ANY,
                &[MEMBER],
            ),
            (
                "a fragment names a role",
                CLUSTER,
                &[],
                |root| fragment(root, "[k3s.cluster]\nrole = 'server-init'\n"),
                &[MEMBER],
            ),
            (
                "every class may serve",
                CLUSTER,
                &[("k3s.cluster.storage_classes", "['nvme', 'ssd']")],
                ANY,
                &["[k3s.cluster].storage_classes holds no class outside server_storage: nothing is ever refused as a server"],
            ),
            (
                "one server",
                CLUSTER,
                &[("k3s.cluster.servers", "1")],
                ANY,
                &["[k3s.cluster].servers = 1: fewer than three servers is not an etcd cluster"],
            ),
            ("an even count", CLUSTER, &[("k3s.cluster.servers", "4")], ANY, &[ODD_COUNT]),
            ("no servers", CLUSTER, &[("k3s.cluster.servers", "0")], ANY, &[ODD_COUNT]),
            ("servers unset", CLUSTER, &[("k3s.cluster.servers", "")], ANY, &[ODD_COUNT]),
            ("an unknown default class", CLUSTER, &[("k3s.cluster.unlisted_storage", "'tape'")], ANY, &[UNLISTED]),
            ("default class unset", CLUSTER, &[("k3s.cluster.unlisted_storage", "")], ANY, &[UNLISTED]),
            (
                "an unknown server class",
                CLUSTER,
                &[("k3s.cluster.server_storage", "['nvme', 'ssd', 'tape']")],
                ANY,
                &["usr/share/mios/mios.toml [k3s.cluster] does not render: [k3s.cluster].server_storage names a class outside storage_classes"],
            ),
            ("server classes unset", CLUSTER, &[("k3s.cluster.server_storage", "")], ANY, &[NO_SERVER_CLASSES]),
            ("no classes", CLUSTER, &[("k3s.cluster.storage_classes", "[]")], ANY, &[NO_CLASSES]),
            ("classes unset", CLUSTER, &[("k3s.cluster.storage_classes", "")], ANY, &[NO_CLASSES]),
            ("no [k3s]", CLUSTER, &[("k3s", "")], ANY, &[NO_CLASSES]),
            (
                "agents that are no list",
                CLUSTER,
                &[("k3s.machines", "['a']"), ("k3s.agents", "'a'")],
                ANY,
                &["usr/share/mios/mios.toml [k3s.cluster] does not render: expected lists of nonempty machine names"],
            ),
            (
                "cluster: no SSOT",
                CLUSTER,
                &[],
                |root| fs::remove_file(root.join(SSOT)).unwrap(),
                &["usr/share/mios/mios.toml: not a regular file"],
            ),
            (
                "cluster: an SSOT that does not parse",
                CLUSTER,
                &[],
                |root| fs::write(root.join(SSOT), "x = = 1").unwrap(),
                &["usr/share/mios/mios.toml: does not parse as TOML"],
            ),
        ];
        let mut failed = Vec::new();
        for (name, run, edits, plant, want) in rows {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            fs::create_dir_all(root.join(FOLDER)).unwrap();
            fs::write(root.join(FOLDER).join("README.md"), "").unwrap();
            fs::create_dir(root.join("workloads")).unwrap();
            fs::write(root.join("workloads/open-webui.yaml"), "").unwrap();
            fs::write(root.join(SSOT), fixture(edits).to_string()).unwrap();
            plant(root);
            let got = lines(run(root), root);
            if got != *want {
                failed.push(format!("{name}: wanted {want:#?}, got {got:#?}"));
            }
        }
        // The parser words its own message: only that the file fails the check is fixed.
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(FOLDER)).unwrap();
        fs::write(dir.path().join(SSOT), "x = = 1").unwrap();
        match publishers(dir.path()) {
            Err(why) if why.contains("mios.toml") => {}
            got => failed.push(format!("tailnet: an SSOT that does not parse: got {got:?}")),
        }
        report(failed);
    }

    fn fragment(root: &Path, text: &str) {
        fs::create_dir_all(root.join(FRAGMENTS)).unwrap();
        fs::write(root.join(FRAGMENTS).join("50-test.toml"), text).unwrap();
    }

    /// The gate against broken rules, and the shipped rules against single hosts.
    #[test]
    fn membership_rules_are_told_apart() {
        fn eligible(k3s: &Table) -> (Vec<&str>, usize) {
            let storage = k3s["cluster"]["storage"].as_table().unwrap();
            let machines = k3s["machines"].as_array().unwrap().iter();
            let on_ssd = machines
                .filter_map(Value::as_str)
                .filter(|name| !storage.contains_key(*name));
            let servers = k3s["cluster"]["servers"].as_integer().unwrap();
            (on_ssd.collect(), usize::try_from(servers).unwrap())
        }
        /// The first `count` eligible machines of a fleet are servers; a refusal is the projector's.
        fn first(k3s: &Table, count: fn(usize, usize) -> usize) -> Result<Table, String> {
            let (names, servers) = eligible(k3s);
            match k3s["machine_name"].as_str() {
                Some(local) if local.starts_with('m') => names[..count(names.len(), servers)]
                    .contains(&local)
                    .then(|| k3s.clone())
                    .ok_or_else(|| "not a voter".into()),
                _ => config::cluster_section(k3s),
            }
        }
        const ROSTER_ONLY: Rules = Rules {
            section: |k3s| match k3s["machines"].as_array() {
                Some(rows) if rows.is_empty() => Ok(k3s.clone()),
                _ => config::cluster_section(k3s),
            },
            quorum: config::quorum,
        };
        const UNNAMED: Rules = Rules {
            section: |k3s| config::cluster_section(k3s).map_err(|_| "no".into()),
            quorum: config::quorum,
        };
        const EVEN: Rules = Rules {
            section: |k3s| first(k3s, usize::min),
            quorum: usize::min,
        };
        const ONE_OR_FULL: Rules = Rules {
            section: |k3s| first(k3s, |n, servers| if n < servers { 1 } else { servers }),
            quorum: |n, servers| if n < servers { 1 } else { servers },
        };
        const UNCAPPED: Rules = Rules {
            section: |k3s| first(k3s, |n, _| n - (1 - n % 2)),
            quorum: |n, _| n - (1 - n % 2),
        };
        const DISAGREE: Rules = Rules {
            section: |k3s| first(k3s, |_, _| 1),
            quorum: config::quorum,
        };
        // (name, rules, how many findings, those that must be among them)
        type Row = (&'static str, Rules, usize, &'static [&'static str]);
        let broken: &[Row] = &[
            ("the projector's own rules", PROJECTOR, 0, &[]),
            (
                "an even membership",
                EVEN,
                5 + 9 + 7,
                &[
                    "a fleet of 3 machines with 1 ineligible (2 eligible), sized for 3 servers, runs 2 (m1, m2); the rule is the largest odd count <= 2: an odd count, never two",
                    "a fleet of 5 machines with 1 ineligible (4 eligible), sized for 5 servers, runs 4 (m1, m2, m3, m4); the rule is the largest odd count <= 4: an odd count, never two",
                ],
            ),
            (
                "a rule that holds at three servers only",
                ONE_OR_FULL,
                8 + 7,
                &["a fleet of 4 machines with 0 ineligible (4 eligible), sized for 5 servers, runs 1 (m0); the rule is the largest odd count <= 4: an odd count, never two"],
            ),
            (
                "more servers than the SSOT's count",
                UNCAPPED,
                2 + 1 + 4 + 3 + 2 + 1,
                &["a fleet of 5 machines with 0 ineligible (5 eligible), sized for 3 servers, runs 5 (m0, m1, m2, m3, m4); the rule is the largest odd count <= 3: an odd count, never two"],
            ),
            (
                "voters that are not the stated count",
                DISAGREE,
                4 + 3 + 2 + 1 + 8 + 7 + 6 + 5 + 4 + 3 + 2 + 1,
                &["a fleet of 3 machines with 0 ineligible (3 eligible), sized for 3 servers, runs 1 (m0); the rule is the largest odd count <= 3: an odd count, never two"],
            ),
            (
                "a refusal that needs a roster",
                ROSTER_ONLY,
                5,
                &[
                    "a hdd machine was accepted as server-init without a roster",
                    "a hdd machine was accepted as server without a roster",
                    "a usb-storage machine was accepted as server-init without a roster",
                    "a usb-storage machine was accepted as server without a roster",
                    "a server role was accepted while [k3s.cluster.storage] has entries and [k3s].machine_name is empty",
                ],
            ),
            (
                "a refusal that does not say why",
                UNNAMED,
                8,
                &[
                    "a hdd machine as server-init with a roster was refused without naming it: no",
                    "a usb-storage machine as server without a roster was refused without naming it: no",
                ],
            ),
        ];
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("usr/share/mios")).unwrap();
        fs::write(dir.path().join(SSOT), FIXTURE).unwrap();
        let mut failed = Vec::new();
        for (name, rules, count, want) in broken {
            let got = match cluster(dir.path(), rules) {
                Ok(_) => Vec::new(),
                Err(text) => text.lines().map(str::to_owned).collect::<Vec<_>>(),
            };
            if got.len() != *count || want.iter().any(|line| !got.iter().any(|g| g == line)) {
                failed.push(format!(
                    "{name}: wanted {count} with {want:#?}, got {}: {got:#?}",
                    got.len()
                ));
            }
        }

        const INIT: &str = "server-init";
        const FULL: &[&str] = &["a", "b", "c"];
        const FOUR: &[&str] = &["a", "b", "c", "wsl"];
        // (name, machines, agents, this machine, role asked for, disks, role or refusal)
        type Seat = (
            &'static str,
            &'static [&'static str],
            &'static [&'static str],
            &'static str,
            &'static str,
            &'static [(&'static str, &'static str)],
            Result<&'static str, &'static str>,
        );
        let runs_one = Err("this fleet of 3 machines runs 1 server(s): b");
        let seats: &[Seat] = &[
            ("full fleet, first", FULL, &[], "a", INIT, &[], Ok(INIT)),
            (
                "full fleet, second",
                FULL,
                &[],
                "b",
                "server",
                &[],
                Ok("server"),
            ),
            (
                "full fleet, third",
                FULL,
                &[],
                "c",
                "server",
                &[],
                Ok("server"),
            ),
            (
                "only the first inits",
                FULL,
                &[],
                "b",
                INIT,
                &[],
                Err("voter requires an explicit compatible server role"),
            ),
            (
                "past the full count",
                &["a", "b", "c", "d"],
                &[],
                "d",
                "",
                &[],
                Ok("agent"),
            ),
            (
                "past the full count, as a server",
                &["a", "b", "c", "d"],
                &[],
                "d",
                "server",
                &[],
                Err("runs 3 server(s): a, b, c"),
            ),
            (
                "a slow disk makes room",
                &["a", "b", "c", "d"],
                &[],
                "d",
                "server",
                &[("a", "hdd")],
                Ok("server"),
            ),
            (
                "two machines, second",
                &["a", "b"],
                &[],
                "b",
                "",
                &[],
                Ok("agent"),
            ),
            (
                "two machines, second as a server",
                &["a", "b"],
                &[],
                "b",
                "server",
                &[],
                Err("fleet of 2 machines runs 1 server(s): a"),
            ),
            (
                "one of three on a slow disk, first left",
                FULL,
                &[],
                "b",
                INIT,
                &[("a", "hdd")],
                Ok(INIT),
            ),
            (
                "one of three on a slow disk, second left",
                FULL,
                &[],
                "c",
                "",
                &[("a", "hdd")],
                Ok("agent"),
            ),
            (
                "one of three on a slow disk, second as a server",
                FULL,
                &[],
                "c",
                "server",
                &[("a", "hdd")],
                runs_one,
            ),
            (
                "one of three on usb, second as a server",
                FULL,
                &[],
                "c",
                "server",
                &[("a", "usb-storage")],
                runs_one,
            ),
            (
                "one of three an agent, second as a server",
                FULL,
                &["a"],
                "c",
                "server",
                &[],
                runs_one,
            ),
            (
                "an agent beside a full fleet",
                FOUR,
                &["wsl"],
                "wsl",
                "",
                &[],
                Ok("agent"),
            ),
            (
                "an agent as a server",
                FOUR,
                &["wsl"],
                "wsl",
                "server",
                &[],
                Err("runs 3 server(s): a, b, c"),
            ),
            (
                "a voter beside an agent",
                FOUR,
                &["wsl"],
                "b",
                "server",
                &[],
                Ok("server"),
            ),
            (
                "a slow disk with a roster",
                &["a", "b"],
                &[],
                "b",
                "server",
                &[("b", "hdd")],
                Err("b (hdd) refused as a server"),
            ),
            (
                "a slow disk with a roster, no role",
                &["a", "b"],
                &[],
                "b",
                "",
                &[("b", "usb-storage")],
                Ok("agent"),
            ),
            (
                "a server disk with a roster",
                &["a", "b"],
                &[],
                "a",
                INIT,
                &[("a", "nvme")],
                Ok(INIT),
            ),
            (
                "a slow disk as an agent, no roster",
                &[],
                &[],
                "b",
                "agent",
                &[("b", "hdd")],
                Ok("agent"),
            ),
            (
                "a server disk, no roster",
                &[],
                &[],
                "a",
                "server",
                &[("a", "nvme")],
                Ok("server"),
            ),
            ("nothing declared", &[], &[], "", INIT, &[], Ok(INIT)),
            (
                "an unnamed host beside declared disks",
                &[],
                &[],
                "",
                "server",
                &[("b", "hdd")],
                Err("[k3s].machine_name is not set"),
            ),
            (
                "no eligible machine",
                &["a", "b"],
                &[],
                "a",
                INIT,
                &[("a", "hdd"), ("b", "hdd")],
                Err("no eligible server among 2 machines"),
            ),
            (
                "every machine an agent",
                &["a"],
                &["a"],
                "a",
                "",
                &[],
                Err("no eligible server"),
            ),
            (
                "an agent outside the roster",
                &["a"],
                &["b"],
                "a",
                INIT,
                &[],
                Err("agents contains an unknown machine"),
            ),
            (
                "a machine twice",
                &["a", "a"],
                &[],
                "a",
                INIT,
                &[],
                Err("duplicate machine name"),
            ),
            (
                "a disk outside the roster",
                &["a", "b"],
                &[],
                "a",
                INIT,
                &[("stranger", "ssd")],
                Err("names a machine outside [k3s].machines"),
            ),
            (
                "an unknown disk class",
                &["a"],
                &[],
                "a",
                INIT,
                &[("a", "tape")],
                Err("must map machine names to one of"),
            ),
        ];
        let policy = fixture(&[]);
        for (name, machines, agents, local, role, storage, want) in seats {
            let machines: Vec<String> = machines.iter().map(|name| name.to_string()).collect();
            let host = Host {
                machines: &machines,
                local,
                role,
                storage,
                servers: 3,
            };
            let mut k3s = host.k3s(policy["k3s"]["cluster"].as_table().unwrap());
            k3s.insert("agents".into(), Value::from(agents.to_vec()));
            let got = config::cluster_section(&k3s)
                .map(|section| section["role"].as_str().unwrap_or_default().to_owned());
            let right = match (&got, want) {
                (Ok(got), Ok(want)) => got == want,
                (Err(got), Err(want)) => got.contains(want),
                _ => false,
            };
            if !right {
                failed.push(format!("{name}: wanted {want:?}, got {got:?}"));
            }
        }
        report(failed);
    }

    /// The tree this crate is built from: its settings, and the units that run the projectors.
    #[test]
    fn the_shipped_tree_holds() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .unwrap();
        let ssot: Table = fs::read_to_string(root.join(SSOT))
            .unwrap()
            .parse()
            .unwrap();
        let mut failed = Vec::new();
        for (name, got, want) in [
            ("publishers", publishers(root), CLEAR),
            ("cluster", cluster(root, &PROJECTOR), ODD),
        ] {
            let got = lines(got, root);
            if got != [want] {
                failed.push(format!("{name}: {got:#?}"));
            }
        }

        let shipped = Value::Table(ssot.clone());
        // Vendor defaults of the operator, and its place in the projection registry.
        for (dotted, want) in [
            ("k3s.tailscale_operator.enabled", "false"),
            ("k3s.tailscale_operator.replicas", "2"),
            ("k3s.tailscale_operator.tags", "[\"tag:mios-blade\"]"),
            (
                "k3s.cluster.etcd_member_dir",
                "\"/var/lib/rancher/k3s/server/db/etcd/member\"",
            ),
        ] {
            let got = audit::at(&shipped, dotted).map(ToString::to_string);
            if got.as_deref() != Ok(want) {
                failed.push(format!("{dotted}: wanted {want}, got {got:?}"));
            }
        }
        let tool = "usr/libexec/mios/mios-k3s-tailscale-frontdoors";
        let rows = |table: &Value| table.as_array().cloned().unwrap_or_default();
        let checks: Vec<Value> = rows(&ssot["laws"]["projection_registry"]["surfaces"])
            .iter()
            .filter(|row| row.get("generator").and_then(Value::as_str) == Some(tool))
            .map(|row| row["check"].clone())
            .collect();
        if checks != [Value::from(TailnetPublishersCheck.id())] {
            failed.push(format!("projection registry: {checks:?}"));
        }
        let steps = rows(&ssot["generation"]["sync"]["steps"]);
        let runs_tool = |step: &Value| {
            step.get("calls").is_some_and(|calls| {
                rows(calls)
                    .iter()
                    .any(|call| call.to_string().contains("mios-k3s-tailscale-frontdoors"))
            })
        };
        let sync: Vec<usize> = (0..steps.len())
            .filter(|at| runs_tool(&steps[*at]))
            .collect();
        let workloads = steps
            .iter()
            .position(|step| step["id"].as_str() == Some("k3s.workloads"));
        match (workloads, &sync[..]) {
            (Some(before), [at]) if before < *at => {
                let args = steps[*at]["calls"][0]["args"].to_string();
                if args != "[\"run\", \"mios-k3s-tailscale-frontdoors\", \"--root\", \"{root}\"]" {
                    failed.push(format!(
                        "the sync step reads more than the vendor tier: {args}"
                    ));
                }
            }
            got => failed.push(format!("sync order, workloads first: {got:?}")),
        }

        // The shipped settings render once the operator takes the one name it has a record for.
        let mut doc = Value::Table(edited(ssot.clone(), TAKEN));
        mios_resolver::ports::derive_ports(&mut doc);
        match frontdoors::render(&doc, root) {
            Ok(files) => {
                let port = format!("number: {}\n", doc["ports"]["open_webui"]);
                for (file, line) in [
                    ("mios-tailscale-operator.yaml", "kind: HelmChart\n"),
                    ("mios-tailscale-operator.yaml", "path: \"/etc/rancher/k3s/"),
                    ("mios-tailscale-proxygroup.yaml", "replicas: 2\n"),
                    ("mios-tailscale-proxygroup.yaml", "- \"tag:mios-blade\"\n"),
                    (
                        "mios-tailscale-svc-open-webui.yaml",
                        "proxy-group: \"mios-frontdoor\"\n",
                    ),
                    (
                        "mios-tailscale-svc-open-webui.yaml",
                        "namespace: \"mios\"\n",
                    ),
                    ("mios-tailscale-svc-open-webui.yaml", port.as_str()),
                ] {
                    if !files.get(file).is_some_and(|text| text.contains(line)) {
                        failed.push(format!("operator on: {file} lacks {line:?}"));
                    }
                }
                if files.len() != 3 || files.values().any(|text| text.contains("clientSecret")) {
                    failed.push(format!("operator on: {files:#?}"));
                }
            }
            Err(why) => failed.push(format!("operator on: {why}")),
        }

        const SERVER: &str = "usr/lib/systemd/system/k3s.service";
        const AGENT: &str = "usr/lib/systemd/system/k3s-agent.service";
        // The unit itself is generated at build time; its renderer's tests hold it to this file.
        const QUADLET: &str =
            "tools/native/mios-render-quadlets/tests/snapshots/mios-k3s.container.snap";
        const ONESHOT: &str = "usr/lib/systemd/system/mios-k3s-cluster-config.service";
        const PRESET: &str = "usr/lib/systemd/system-preset/90-mios.preset";
        const PROJECT: &str = "ExecStartPre=/usr/libexec/mios/mios-k3s-cluster-config";
        const SERVER_ONLY: &str = "ConditionPathExists=!/etc/rancher/k3s/mios-agent-role";
        for (file, line) in [
            (SERVER, PROJECT),
            (SERVER, SERVER_ONLY),
            (QUADLET, PROJECT),
            (QUADLET, SERVER_ONLY),
            (QUADLET, "Volume=/etc/rancher/k3s:/etc/rancher/k3s:z"),
            (AGENT, PROJECT),
            (
                AGENT,
                "ConditionPathExists=/etc/rancher/k3s/mios-agent-role",
            ),
            (AGENT, "ExecStart=/usr/bin/k3s agent"),
            (AGENT, "WantedBy=multi-user.target"),
            (ONESHOT, "Type=oneshot"),
            (
                ONESHOT,
                "ExecStart=/usr/libexec/mios/mios-k3s-cluster-config",
            ),
            (PRESET, "enable k3s-agent.service"),
        ] {
            let text = fs::read_to_string(root.join(file)).unwrap();
            if !text.lines().any(|row| row.trim_end() == line) {
                failed.push(format!("{file} lacks {line}"));
            }
        }
        for (file, start, unwanted) in [
            (AGENT, "ExecStart=", " server"),
            (PRESET, "disable ", "k3s-agent.service"),
        ] {
            let text = fs::read_to_string(root.join(file)).unwrap();
            let bad = |row: &str| {
                row.strip_prefix(start)
                    .is_some_and(|r| r.contains(unwanted))
            };
            if text.lines().any(bad) {
                failed.push(format!("{file} has {start}...{unwanted}"));
            }
        }
        // The marker must be written before a unit's conditions are read.
        for (file, key) in [SERVER, AGENT, QUADLET]
            .into_iter()
            .flat_map(|file| [(file, "Wants="), (file, "After=")])
        {
            let text = fs::read_to_string(root.join(file)).unwrap();
            let named = |row: &str| {
                row.strip_prefix(key).is_some_and(|units| {
                    units
                        .split_whitespace()
                        .any(|unit| unit == "mios-k3s-cluster-config.service")
                })
            };
            if !text.lines().any(named) {
                failed.push(format!("{file}: {key} does not name the projector's unit"));
            }
        }
        report(failed);
    }
}
