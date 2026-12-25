// AI-hint: Read-only rollout receipt: maps the install type to its build manifest and refuses unsafe activation. It never deploys, reboots or changes voters.
// AI-related: Justfile, usr/share/mios/mios.toml, src/mios-rs/mios-gate/src/port/release_checks.rs
use super::release_checks::{instant, now_micros, stdout_within, utc};
use super::support::{json_ascii, os_error, toml_text, SSOT};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub const CHECKS: &[super::Named] = &[];
pub const TOOLS: &[super::Tool] = &[("rollout-preflight", main)];

const SCHEMA: &str = "mios.rollout-preflight.v1";
const KUBECONFIG: &str = "/etc/rancher/k3s/k3s.yaml";
/// Workload nodes can keep a stale localhost kubeconfig while the agent joins a voter API
/// recorded here.
const K3S_CONFIG: &str = "/etc/rancher/k3s/config.yaml";
const VERSIONS: &str = "mios-build-versions.tsv";
const BINARIES: &str = "usr/share/mios/artifacts/sbom/binaries.tsv";
const BOUND_IMAGES: &str = "usr/share/mios/artifacts/sbom/bound-images.tsv";
const GAMES: [&str; 3] = ["steam", "forza", "gamescope"];

fn unreadable(why: impl Display) -> String {
    format!("unreadable input: {why}")
}

fn read(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| unreadable(os_error(&e, path)))?;
    String::from_utf8(bytes).map_err(|e| unreadable(format!("{}: {e}", path.display())))
}

fn exists(path: &Path) -> Result<bool, String> {
    path.try_exists()
        .map_err(|e| unreadable(os_error(&e, path)))
}

/// The SSOT value at `dotted`; the error names the first key that is not there.
fn setting<'a>(ssot: &'a toml::Value, dotted: &str) -> Result<&'a toml::Value, String> {
    dotted.split('.').try_fold(ssot, |table, key| {
        table.get(key).ok_or_else(|| unreadable(format!("'{key}'")))
    })
}

fn setting_text<'a>(ssot: &'a toml::Value, dotted: &str) -> Result<&'a str, String> {
    let value = setting(ssot, dotted)?.as_str();
    value.ok_or_else(|| unreadable(format!("{dotted} is not text")))
}

/// `[preflight.rollout]`.
struct Rules<'a> {
    max_age: i64,
    voters: i64,
    arch: &'a str,
    kubeconfig: &'a str,
    unverified: Vec<&'a str>,
}

fn rules(ssot: &toml::Value) -> Result<Rules<'_>, String> {
    let table = setting(ssot, "preflight.rollout")?;
    let malformed = |key| unreadable(format!("[preflight.rollout].{key} is malformed"));
    for key in ["health_max_age_s", "required_voters", "expected_arch"] {
        if table.get(key).is_none() {
            return Err(format!("[preflight.rollout].{key} is missing"));
        }
    }
    let number = |key| {
        let value = table.get(key).and_then(toml::Value::as_integer);
        value.ok_or_else(|| malformed(key))
    };
    let arch = table.get("expected_arch").and_then(toml::Value::as_str);
    let kubeconfig = match table.get("kubeconfig") {
        None => "",
        Some(path) => path.as_str().ok_or_else(|| malformed("kubeconfig"))?,
    };
    let unverified = match table.get("unverified_full_revisions") {
        None => Some(Vec::new()),
        Some(list) => list
            .as_array()
            .and_then(|list| list.iter().map(toml::Value::as_str).collect()),
    };
    Ok(Rules {
        max_age: number("health_max_age_s")?,
        voters: number("required_voters")?,
        arch: arch.ok_or_else(|| malformed("expected_arch"))?,
        kubeconfig: Some(kubeconfig)
            .filter(|path| !path.is_empty())
            .unwrap_or(KUBECONFIG),
        unverified: unverified.ok_or_else(|| malformed("unverified_full_revisions"))?,
    })
}

/// The build-generated files that describe an image of `install_type`.
fn manifest_for(install_type: &str, ssot: &toml::Value) -> Result<Value, String> {
    let [console, dev, core_dev, core] = [
        "ps5.image",
        "image.dev_local_tag",
        "image.core_local_tag",
        "image.core_ref",
    ]
    .map(|key| setting_text(ssot, key));
    let (console, dev, core_dev, core) = (console?, dev?, core_dev?, core?);
    let (image, key, extra) = match install_type {
        "bootc-ps5" => (console, "bound_images", BOUND_IMAGES),
        "mutable-overlay" => ("", "source", "overlay"),
        "wsl-devcontainer" => (dev, "core_ref", core_dev),
        "optional-node" => (core, "", ""),
        other => return Err(format!("unknown install type {other}")),
    };
    let mut files = json!({"image_ref": image, "version_manifest": VERSIONS, "sbom": BINARIES});
    if !key.is_empty() {
        files[key] = extra.into();
    }
    Ok(files)
}

/// Whether Python takes the value for true.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `value[key]` as text; an absent or empty value is empty, any other kind is malformed.
fn text(value: &Value, key: &str) -> Result<String, String> {
    match &value[key] {
        Value::String(s) => Ok(s.clone()),
        other if truthy(other) => Err(unreadable(format!("{key} is not text"))),
        _ => Ok(String::new()),
    }
}

/// `value[key]` as an object; an absent or empty value is an empty one.
fn object(value: &Value, key: &str) -> Result<Value, String> {
    match &value[key] {
        found @ Value::Object(_) => Ok(found.clone()),
        other if truthy(other) => Err(unreadable(format!("{key} is not an object"))),
        _ => Ok(json!({})),
    }
}

/// `value[key]` as a whole number; an absent or empty value is 0.
fn count(value: &Value, key: &str) -> Result<i64, String> {
    let found = &value[key];
    let number = match found {
        found if !truthy(found) => Some(0),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(_) => Some(1),
        found => found.as_i64().or(found.as_f64().map(|f| f as i64)),
    };
    number.ok_or_else(|| unreadable(format!("{key} is not a whole number")))
}

fn detect_install_type(facts: &Value, ssot: &toml::Value) -> Result<&'static str, String> {
    let kernel = facts["kernel"].as_str().unwrap_or("").to_lowercase();
    if truthy(&facts["wsl"]) || kernel.contains("microsoft") || kernel.contains("wsl") {
        return Ok("wsl-devcontainer");
    }
    let hostname = facts["hostname"].as_str().unwrap_or("");
    if hostname == setting_text(ssot, "ps5.hostname")? || truthy(&facts["ps5"]) {
        return Ok("bootc-ps5");
    }
    let booted = truthy(&object(facts, "bootc")?["booted"]);
    let mutable = truthy(&facts["overlay_git"]) || truthy(&facts["mutable"]);
    Ok(if mutable && !(booted && truthy(&facts["ostree"])) {
        "mutable-overlay"
    } else {
        "optional-node"
    })
}

fn normalize_arch(value: &str) -> &str {
    match value.trim() {
        "amd64" | "x86_64" => "x86_64",
        "arm64" | "aarch64" => "aarch64",
        other => other,
    }
}

/// etcd membership is the quorum fact; a workload label naming a node a voter is not.
fn count_voters(nodes: &[Value]) -> Result<Value, String> {
    let mut names = Vec::new();
    let mut count = 0;
    for node in nodes {
        if node["metadata"]["labels"]["node-role.kubernetes.io/etcd"] != "true" {
            continue;
        }
        count += 1;
        let conditions = node["status"]["conditions"].as_array();
        if conditions
            .into_iter()
            .flatten()
            .any(|c| c["type"] == "Ready" && c["status"] == "True")
        {
            let name = node["metadata"].get("name");
            names.push(name.ok_or_else(|| unreadable("'name'"))?.clone());
        }
    }
    Ok(json!({"ready": names.len(), "count": count, "names": names}))
}

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_sha(text: &str) -> bool {
    is_hex(text, 40)
}

fn is_digest(text: &str) -> bool {
    text.strip_prefix("sha256:").is_some_and(|d| is_hex(d, 64))
}

fn sha_or_empty(text: &str) -> &str {
    Some(text.trim()).filter(|t| is_sha(t)).unwrap_or("")
}

/// The `status` object of what `bootc status` printed; empty when there is none.
fn parse_bootc_status(raw: &str) -> Value {
    let printed: Option<Value> = serde_json::from_str(raw).ok();
    let status = printed.map(|p| p["status"].clone());
    status.filter(Value::is_object).unwrap_or_else(|| json!({}))
}

/// The digest of a deployment slot; empty when it names none.
fn slot_digest(slot: &Value) -> &str {
    let digest = slot["image"]["imageDigest"].as_str();
    digest.filter(|d| is_digest(d)).unwrap_or("")
}

/// A distinct previous slot or revision, never one inferred from HEAD.
fn rollback_from_probe(bootc: &Value, overlay: &str, previous: &str) -> Value {
    let slot = &bootc["rollback"];
    if truthy(&bootc["booted"]) {
        return json!({"available": !slot_digest(slot).is_empty(), "bootc": slot, "source": "bootc"});
    }
    let (overlay, previous) = (sha_or_empty(overlay), sha_or_empty(previous));
    if !overlay.is_empty() && !previous.is_empty() && overlay != previous {
        return json!({"available": true, "bootc": null, "source": "overlay-git",
            "previous_revision": previous, "previous_revision_confirmed": true});
    }
    json!({"available": false, "bootc": slot, "source": "none"})
}

/// Why the runtime health cannot be relied on.
fn health_refusals(facts: &Value, health: &Value, max_age: i64) -> Result<Vec<String>, String> {
    let mut refusals = Vec::new();
    if truthy(&health["checked_at"]) {
        let now = if truthy(&facts["now"]) {
            facts["now"].as_str().and_then(instant)
        } else {
            Some(now_micros().map_err(unreadable)?)
        };
        let checked = health["checked_at"].as_str().and_then(instant);
        let age = now.zip(checked).map(|(now, checked)| now - checked);
        if age.is_none_or(|age| age > max_age.saturating_mul(1_000_000)) {
            refusals.push("stale health".into());
        }
    } else {
        refusals.push("stale health: missing probe timestamp".into());
    }
    if health["ready"] != true {
        refusals.push("stale health: runtime probe failed".into());
    }
    Ok(refusals)
}

/// Why activation could break the two-voter quorum.
fn quorum_refusals(facts: &Value, voters: &Value, required: i64) -> Result<Vec<String>, String> {
    let mut refusals = Vec::new();
    let ready = count(voters, "ready")?;
    if ready < required {
        refusals.push(format!(
            "two-voter quorum: {ready} ready voters, need {required}"
        ));
    }
    if truthy(&voters["membership_change"]) {
        refusals.push("two-voter quorum: membership must not change".into());
    }
    let members = match count(voters, "count")? {
        0 => ready,
        members => members,
    };
    if members == 2 && truthy(&facts["would_restart_voter"]) {
        refusals.push("two-voter quorum: voter restart is not eligible".into());
    }
    Ok(refusals)
}

/// The receipt for activating `manifest` on the host `facts` describe, or why there is none.
fn evaluate(
    facts: &Value,
    manifest: &Value,
    ssot: &toml::Value,
    expected: &str,
) -> Result<Value, String> {
    let rules = rules(ssot)?;
    if !facts.is_object() {
        return Err(unreadable("facts must be a JSON object"));
    }
    if !manifest.is_object() {
        return Err("manifest must be a JSON object".into());
    }
    let mut refusals: Vec<String> = Vec::new();
    let mut refuse = |why: &str| refusals.push(why.to_owned());

    let mut install_type = text(facts, "install_type")?;
    if install_type.is_empty() {
        install_type = detect_install_type(facts, ssot)?.to_owned();
    }
    let expected_manifest = manifest_for(&install_type, ssot)?;
    let overlay = install_type == "mutable-overlay";

    let host_arch = text(facts, "architecture")?;
    let host_arch = normalize_arch(&host_arch);
    let want_arch = normalize_arch(rules.arch);
    if !host_arch.is_empty() && host_arch != want_arch {
        refuse(&format!(
            "wrong host architecture: {host_arch} != {want_arch}"
        ));
    }
    let arch = text(manifest, "architecture")?;
    let arch = normalize_arch(&arch);
    if !arch.is_empty() && !host_arch.is_empty() && arch != host_arch {
        refuse(&format!(
            "artifact architecture {arch} does not match host {host_arch}"
        ));
    }
    let compatible = &manifest["compatible_install_types"];
    let listed = compatible
        .as_array()
        .is_some_and(|types| types.iter().any(|t| *t == install_type.as_str()));
    if truthy(compatible) && !listed {
        refuse(&format!(
            "stale or incompatible artifact for {install_type}"
        ));
    }

    let mut source = text(manifest, "source_revision")?;
    let running = text(facts, "running_revision")?;
    // Overlay and WSL receipts have no signed image manifest: the observed overlay revision
    // names their source.
    if source.is_empty() && (overlay || install_type == "wsl-devcontainer") && is_sha(&running) {
        source.clone_from(&running);
    }
    if !is_sha(expected) {
        refuse("expected source revision is not a full git SHA");
    } else if source != expected {
        refuse("stale or incompatible artifact: source revision mismatch");
    }
    let image_revision = text(manifest, "image_revision")?;
    if [&source, &image_revision]
        .iter()
        .any(|revision| rules.unverified.contains(&revision.as_str()))
    {
        refuse("unverified Full candidate is not a signed release");
    }

    let digest = text(manifest, "image_digest")?;
    let bootc = object(facts, "bootc")?;
    let probed = slot_digest(&bootc["booted"]);
    let supplied = text(facts, "live_image_digest")?;
    if !supplied.is_empty() && (!is_digest(&supplied) || (!probed.is_empty() && supplied != probed))
    {
        refuse("inconsistent or malformed booted digest receipt");
    }
    let live = if probed.is_empty() { &supplied } else { probed };
    let staged = slot_digest(&bootc["staged"]);
    let bootc_target = install_type == "bootc-ps5" || truthy(&bootc["booted"]);
    let phase = if bootc_target && !bootc["staged"].is_null() {
        "staged-candidate"
    } else if live.is_empty() {
        "unobserved"
    } else {
        "postboot-live"
    };
    // Signature metadata is a declaration: no key is verified here, and none grants authority
    // to deploy.
    let signed = manifest["signed"] == true && truthy(&manifest["signature"]);
    if !overlay || truthy(&manifest["image_ref"]) {
        if !is_digest(&digest) {
            refuse("missing signed digest");
        }
        if !signed {
            refuse("missing signatures");
        }
    }
    if phase == "staged-candidate" {
        if !is_digest(live) {
            refuse("staged candidate: missing booted digest");
        }
        if staged.is_empty() {
            refuse("staged candidate: missing or malformed staged digest");
        } else if digest != staged {
            refuse("stale or incompatible artifact: staged digest differs");
        }
    } else if !digest.is_empty() && !live.is_empty() && digest != live {
        refuse("stale or incompatible artifact: live digest differs");
    } else if bootc_target && live.is_empty() {
        refuse("bootc image receipt: missing booted digest");
    }

    let components = object(manifest, "components")?;
    let revisions: BTreeSet<String> = components
        .as_object()
        .into_iter()
        .flat_map(Map::values)
        .map(|row| &row["source_revision"])
        .filter(|revision| !revision.is_null() && **revision != "")
        .map(|revision| {
            revision
                .as_str()
                .map_or(revision.to_string(), str::to_owned)
        })
        .collect();
    if revisions.len() > 1 {
        refuse("mixed source hashes");
    }
    if !source.is_empty() && revisions.iter().any(|revision| *revision != source) {
        refuse("mixed source hashes");
    }
    // Live component hashes say nothing about a staged candidate.
    let observed = object(
        facts,
        if phase == "staged-candidate" {
            "staged_component_hashes"
        } else {
            "component_hashes"
        },
    )?;
    let hashes = object(manifest, "component_hashes")?;
    for (name, hash) in hashes.as_object().into_iter().flatten() {
        let got = &observed[name.as_str()];
        if truthy(got) && got != hash {
            refuse(&format!("mixed source hashes: {name}"));
        }
    }
    if !running.is_empty()
        && !source.is_empty()
        && running != source
        && truthy(&facts["require_running_match"])
    {
        refuse("stale or incompatible artifact: running revision differs");
    }

    let rollback = object(facts, "rollback")?;
    let available = truthy(&rollback["available"]);
    if install_type == "bootc-ps5" && !available {
        refuse("deployment rollback is unavailable");
    }
    if overlay {
        let mut previous = text(&rollback, "previous_revision")?;
        if previous.is_empty() {
            previous = text(facts, "previous_revision")?;
        }
        let (previous, current) = (sha_or_empty(&previous), sha_or_empty(&running));
        if !available
            || rollback["previous_revision_confirmed"] != true
            || previous.is_empty()
            || current.is_empty()
            || previous == current
        {
            refuse("deployment rollback is unavailable: distinct previous revision not confirmed");
        }
    }
    if truthy(&bootc["unread"]) {
        refuse("deployment status is unavailable: bootc status could not be read");
    }

    let health = object(facts, "health")?;
    refusals.extend(health_refusals(facts, &health, rules.max_age)?);
    match &facts["active_game"] {
        Value::Bool(true) => refusals.push("active game".into()),
        Value::Bool(false) => {}
        _ => {
            let required = &facts["require_game_probe"];
            if required.is_null() || truthy(required) {
                refusals.push("active game: probe unavailable".into());
            }
        }
    }
    let voters = object(facts, "voters")?;
    refusals.extend(quorum_refusals(facts, &voters, rules.voters)?);

    Ok(json!({
        "schema": SCHEMA,
        "dry_run": true,
        "apply": false,
        "host": facts["hostname"],
        "install_type": install_type,
        "manifest_map": expected_manifest,
        "expected_revision": expected,
        "source_revision": source,
        "running_revision": running,
        "image_digest": digest,
        "live_image_digest": live,
        "staged_image_digest": staged,
        "image_receipt_phase": phase,
        "signature_declared": signed,
        "release_authority_verified": false,
        "activation_authorized": false,
        "architecture": host_arch,
        "eligible": refusals.is_empty(),
        "refusals": refusals,
        "activation": "deferred-to-coordination",
        "voters": voters,
        "rollback": rollback,
        "health": health,
    }))
}

/// The stdout of a command given this many seconds, whatever its exit status.
type Run<'a> = &'a dyn Fn(&[&str], u64) -> io::Result<Vec<u8>>;

/// What the probes ask of the machine they run on.
struct Host<'a> {
    run: Run<'a>,
    /// Whether the API server at a URL accepts connections.
    reach: &'a dyn Fn(&str) -> Result<bool, String>,
}

impl Host<'_> {
    /// What a command printed. One that cannot run says nothing, which its caller must refuse.
    fn said(&self, args: &[&str], seconds: u64) -> Result<String, String> {
        let bytes = (self.run)(args, seconds).unwrap_or_default();
        String::from_utf8(bytes).map_err(unreadable)
    }
}

fn run(args: &[&str], seconds: u64) -> io::Result<Vec<u8>> {
    let (program, rest) = args.split_first().ok_or(io::ErrorKind::InvalidInput)?;
    let limit = Duration::from_secs(seconds);
    stdout_within(Command::new(program).args(rest), limit).map(|(_, bytes)| bytes)
}

/// The host and port of an API server URL; None when it names no host.
fn authority(server: &str) -> Result<Option<(String, u16)>, String> {
    let Some((scheme, rest)) = server.split_once("://") else {
        return Ok(None);
    };
    let netloc = rest.split(['/', '?', '#']).next().unwrap_or("");
    let place = netloc.rsplit_once('@').map_or(netloc, |(_, place)| place);
    let (host, port) = match place.strip_prefix('[').and_then(|p| p.split_once(']')) {
        Some((host, port)) => (host, port.trim_start_matches(':')),
        None => place.split_once(':').unwrap_or((place, "")),
    };
    let port = match port {
        "" if scheme.eq_ignore_ascii_case("https") => 443,
        "" => 80,
        port => port
            .parse()
            .map_err(|_| unreadable(format!("API server port {port:?} is not a port")))?,
    };
    Ok((!host.is_empty()).then(|| (host.to_owned(), port)))
}

fn api_reachable(server: &str) -> Result<bool, String> {
    let Some(place) = authority(server)? else {
        return Ok(false);
    };
    let limit = Duration::from_millis(1500);
    let addresses = place.to_socket_addrs().into_iter().flatten();
    Ok({ addresses }.any(|a| TcpStream::connect_timeout(&a, limit).is_ok()))
}

/// The status bootc prints, asked again as root when it says nothing. Empty where bootc is not
/// installed; None where it is but could not be read.
fn probe_bootc(host: &Host) -> Result<Option<Value>, String> {
    let ask = ["bootc", "status", "--format", "json"];
    let first = (host.run)(&ask, 15);
    if first
        .as_ref()
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    {
        return Ok(Some(json!({})));
    }
    let first = String::from_utf8(first.unwrap_or_default()).map_err(unreadable)?;
    let status = parse_bootc_status(&first);
    if truthy(&status) {
        return Ok(Some(status));
    }
    let as_root = host.said(&[&["sudo", "-n"], &ask[..]].concat(), 15)?;
    Ok(Some(parse_bootc_status(&as_root)).filter(truthy))
}

/// The `server:` of a k3s YAML file only root can read; empty when it names none.
fn server_in(host: &Host, path: &str) -> Result<String, String> {
    let pattern = "^[[:space:]]*server:";
    let found = host.said(&["sudo", "-n", "grep", "-E", pattern, path], 4)?;
    let server = found.lines().find_map(|line| line.split_once("server:"));
    let server = server.map_or("", |(_, server)| server.trim());
    Ok(server.trim_matches('"').trim_matches('\'').to_owned())
}

/// The kubectl commands to try in order, and the API server the first of them asks.
fn kubectl(host: &Host, kubeconfig: &str) -> Result<(Vec<Vec<String>>, String), String> {
    let owned = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
    let direct = ["sudo", "-n", "kubectl", "--kubeconfig", kubeconfig];
    let k3s = owned(&["sudo", "-n", "k3s", "kubectl"]);
    let server = server_in(host, kubeconfig)?;
    if server.is_empty() || (host.reach)(&server)? {
        return Ok((vec![owned(&direct), k3s], server));
    }
    let agent = server_in(host, K3S_CONFIG)?;
    if agent.is_empty() {
        return Ok((vec![k3s], server));
    }
    let mut commands = vec![k3s];
    if (host.reach)(&agent)? {
        commands.insert(0, owned(&[&direct[..], &["--server", &agent]].concat()));
    }
    Ok((commands, agent))
}

/// The facts of the machine this runs on, read without changing it.
fn collect(ssot: &toml::Value, host: &Host) -> Result<Value, String> {
    let version = Path::new("/proc/version");
    let kernel = if exists(version)? {
        let bytes = std::fs::read(version).map_err(|e| unreadable(os_error(&e, version)))?;
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        String::new()
    };
    let uname = host.said(&["uname", "-n", "-m"], 8)?;
    let (hostname, machine) = uname
        .trim()
        .split_once(' ')
        .ok_or_else(|| unreadable("uname did not name this host and its architecture"))?;
    let status = probe_bootc(host)?;
    let unread = status.is_none();
    let bootc = status.unwrap_or_default();
    let booted = &bootc["booted"];
    let live = slot_digest(booted);

    let revision = |name| host.said(&["git", "-C", "/", "rev-parse", name], 8);
    let (head, previous) = (revision("HEAD")?, revision("HEAD~1")?);
    let (head, previous) = (sha_or_empty(&head), sha_or_empty(&previous));

    let marker = setting_text(ssot, "gaming.offload.active_marker")?;
    let game = if exists(Path::new(marker))? {
        json!(true)
    } else {
        let running = host.said(&["ps", "-eo", "comm="], 8)?;
        // This process is always listed, so an empty list was not read.
        match running.trim() {
            "" => Value::Null,
            running => json!(running.split_whitespace().any(|name| GAMES.contains(&name))),
        }
    };

    let kubeconfig = rules(ssot)?.kubeconfig;
    let (commands, server) = kubectl(host, kubeconfig)?;
    let ask = |args: &[&str], seconds| {
        for command in &commands {
            let command = command.iter().map(String::as_str);
            let command: Vec<_> = command.chain(args.iter().copied()).collect();
            let said = host.said(&command, seconds)?;
            if !said.trim().is_empty() {
                return Ok::<String, String>(said);
            }
        }
        Ok(String::new())
    };
    let nodes: Value =
        serde_json::from_str(&ask(&["get", "nodes", "-o", "json"], 12)?).unwrap_or_default();
    let voters = count_voters(nodes["items"].as_array().map_or(&[], Vec::as_slice))?;
    let readyz = ask(&["get", "--raw", "/readyz"], 8)?;
    let or = |text: &str, other: &str| (if text.is_empty() { other } else { text }).to_owned();

    Ok(json!({
        "hostname": hostname,
        "architecture": normalize_arch(machine),
        "kernel": kernel,
        "wsl": kernel.to_lowercase().contains("microsoft"),
        "ps5": hostname == setting_text(ssot, "ps5.hostname")?
            || exists(Path::new("/usr/lib/ps5-boot"))?,
        "bootc": {"booted": booted, "staged": bootc["staged"], "unread": unread},
        "ostree": exists(Path::new("/ostree/repo"))?,
        "overlay_git": !head.is_empty(),
        "mutable": !truthy(booted),
        "running_revision": head,
        "previous_revision": previous,
        "live_image_digest": live,
        "rollback": rollback_from_probe(&bootc, head, previous),
        "active_game": game,
        "voters": voters,
        "health": {
            "ready": readyz.trim() == "ok",
            "checked_at": utc(now_micros().map_err(unreadable)?),
            "readyz": or(readyz.trim(), "unavailable"),
            "kubeconfig": kubeconfig,
            "api_server": or(&server, "unread"),
        },
    }))
}

fn read_json(path: &Path) -> Result<Value, String> {
    serde_json::from_str(&read(path)?).map_err(|e| unreadable(format!("{}: {e}", path.display())))
}

/// The build manifest at `path`; without one, the unsigned component hashes the tree ships.
fn load_manifest(path: Option<&Path>, root: &Path) -> Result<Value, String> {
    if let Some(path) = path {
        return read_json(path);
    }
    let binaries = root.join(BINARIES);
    let mut hashes = Map::new();
    if exists(&binaries)? {
        for line in read(&binaries)?.lines() {
            let columns: Vec<_> = line.split('\t').collect();
            if let [component, _, hash, ..] = columns[..] {
                hashes.insert(component.to_owned(), hash.into());
            }
        }
    }
    Ok(json!({ "component_hashes": hashes }))
}

/// The value with the keys of every object in order.
fn sorted(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(sorted).collect(),
        Value::Object(map) => {
            let keys: BTreeMap<_, _> = map.iter().collect();
            let rows = keys.into_iter().map(|(k, v)| (k.clone(), sorted(v)));
            Value::Object(rows.collect())
        }
        other => other.clone(),
    }
}

#[derive(Default, Debug, PartialEq)]
struct Options {
    root: Option<PathBuf>,
    expected: Option<String>,
    manifest: Option<PathBuf>,
    facts: Option<PathBuf>,
    collect: bool,
    apply: bool,
    help: bool,
}

const FLAGS: [&str; 7] = [
    "--root",
    "--expect-revision",
    "--manifest",
    "--facts",
    "--collect",
    "--apply",
    "--help",
];

/// The options given, or what is wrong with them. A long one may be shortened while it stays
/// unique.
fn options(args: &[String]) -> Result<Options, String> {
    let mut given = Options::default();
    let mut unknown: Vec<&str> = Vec::new();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if arg == "--" {
            unknown.extend(args.by_ref());
            break;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
        let name = if name == "-h" { "--help" } else { name };
        let fits = |flag: &&str| name.starts_with("--") && flag.starts_with(name);
        let flag = match FLAGS.into_iter().filter(fits).collect::<Vec<_>>()[..] {
            [flag] => flag,
            [] => {
                unknown.push(arg);
                continue;
            }
            ref several => {
                return Err(format!(
                    "ambiguous option: {arg} could match {}",
                    several.join(", ")
                ));
            }
        };
        let switch = match flag {
            "--collect" => Some(&mut given.collect),
            "--apply" => Some(&mut given.apply),
            "--help" => Some(&mut given.help),
            _ => None,
        };
        if let Some(switch) = switch {
            if let Some(value) = inline {
                return Err(format!(
                    "argument {flag}: ignored explicit argument '{value}'"
                ));
            }
            *switch = true;
            if given.help {
                return Ok(given);
            }
            continue;
        }
        let value = match inline {
            Some(value) => Some(value),
            None => args.next().filter(|v| !v.starts_with('-') || *v == "-"),
        };
        let value = value.ok_or_else(|| format!("argument {flag}: expected one argument"))?;
        match flag {
            "--root" => given.root = Some(value.into()),
            "--expect-revision" => given.expected = Some(value.to_owned()),
            "--manifest" => given.manifest = Some(value.into()),
            _ => given.facts = Some(value.into()),
        }
    }
    if given.expected.is_none() {
        return Err("the following arguments are required: --expect-revision".into());
    }
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    Ok(given)
}

fn receipt(given: &Options, host: &Host) -> Result<Value, String> {
    if given.apply {
        return Err("rollout preflight is dry-run only; activation stays with coordination".into());
    }
    let root = given.root.as_deref().unwrap_or(Path::new("."));
    let ssot = toml_text(&read(&root.join(SSOT))?).map_err(unreadable)?;
    rules(&ssot)?;
    let facts = match &given.facts {
        Some(path) => read_json(path)?,
        None if given.collect => collect(&ssot, host)?,
        None => return Err("provide --facts or --collect".into()),
    };
    let manifest = load_manifest(given.manifest.as_deref(), root)?;
    let expected = given.expected.as_deref().unwrap_or_default();
    evaluate(&facts, &manifest, &ssot, expected)
}

/// What is printed, and the exit status: 0 eligible, 1 refused, 2 no receipt.
fn answer(given: &Options, host: &Host) -> (String, i32) {
    let receipt = receipt(given, host).and_then(|receipt| {
        let eligible = receipt["eligible"] == true;
        let json = serde_json::to_string_pretty(&sorted(&receipt)).map_err(unreadable)?;
        Ok((json_ascii(&json), i32::from(!eligible)))
    });
    receipt.unwrap_or_else(|why| {
        let why = json_ascii(&json!(why).to_string());
        let json = format!(
            "{{\n  \"schema\": \"{SCHEMA}\",\n  \"dry_run\": true,\n  \"apply\": false,\n  \"eligible\": false,\n  \"refusals\": [\n    {why}\n  ]\n}}"
        );
        (json, 2)
    })
}

/// Prints a dry-run rollout receipt. Never applies an image, overlay or reboot.
fn main(args: &[String]) -> i32 {
    const USAGE: &str = "usage: rollout-preflight [-h] [--root ROOT] --expect-revision EXPECT_REVISION [--manifest MANIFEST] [--facts FACTS] [--collect]";
    let given = match options(args) {
        Ok(given) => given,
        Err(why) => {
            eprintln!("{USAGE}\nrollout-preflight: error: {why}");
            return 2;
        }
    };
    if given.help {
        println!("{USAGE}\n\nEmit a dry-run rollout receipt. Never applies an image, overlay or reboot.\n\n  --root ROOT      the checkout to read (default: the current directory)\n  --facts FACTS    optional collected facts JSON\n  --collect        read-only local probes");
        return 0;
    }
    let host = Host {
        run: &run,
        reach: &api_reachable,
    };
    let (receipt, status) = answer(&given, &host);
    println!("{receipt}");
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::port::support::fixture::{differs, none_differ};

    const NOW: &str = "2026-12-23T18:00:00Z";
    const API: &str = "https://api.example.invalid:8450";

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
    }

    fn shipped() -> toml::Value {
        crate::port::support::ssot(&root()).unwrap()
    }

    fn sha(c: &str) -> String {
        c.repeat(40)
    }

    fn digest(c: &str) -> String {
        format!("sha256:{}", c.repeat(64))
    }

    fn slot(c: &str) -> Value {
        json!({"image": {"imageDigest": digest(c)}})
    }

    /// `base` with the fields of `over` in place of its own.
    fn with(mut base: Value, over: &Value) -> Value {
        for (key, value) in over.as_object().unwrap() {
            base[key.as_str()] = value.clone();
        }
        base
    }

    fn good_facts() -> Value {
        json!({
            "hostname": "mios-ps5", "architecture": "x86_64", "kernel": "Linux ps5", "ps5": true,
            "install_type": "bootc-ps5", "now": NOW, "running_revision": sha("a"),
            "live_image_digest": digest("b"), "rollback": {"available": true}, "active_game": false,
            "voters": {"ready": 2, "count": 2, "names": ["one", "two"]},
            "health": {"ready": true, "checked_at": "2026-12-23T17:58:00Z"},
            "component_hashes": {"cosign": "c"},
        })
    }

    fn good_manifest() -> Value {
        json!({
            "source_revision": sha("a"), "architecture": "amd64", "image_ref": "localhost/image",
            "image_digest": digest("b"), "signed": true, "signature": {"present": true},
            "compatible_install_types": ["bootc-ps5"],
            "components": {"kernel": {"source_revision": sha("a")}, "cosign": {"source_revision": sha("a")}},
            "component_hashes": {"cosign": "c"},
        })
    }

    /// The case, the facts and the manifest changed in a good pair, fields the receipt must show,
    /// the refusals wanted.
    type Row<'a> = (&'a str, Value, Value, Value, &'a [&'a str]);

    #[test]
    fn a_receipt_is_eligible_only_when_nothing_refuses_it() {
        const REVISION: &str = "stale or incompatible artifact: source revision mismatch";
        const MIXED: &str = "mixed source hashes";
        const HASH: &str = "mixed source hashes: cosign";
        const DIGEST: &str = "missing signed digest";
        const UNSIGNED: &str = "missing signatures";
        const STALE: &str = "stale health";
        const PROBE: &str = "active game: probe unavailable";
        const NO_SLOT: &str = "deployment rollback is unavailable";
        const NO_PREVIOUS: &str =
            "deployment rollback is unavailable: distinct previous revision not confirmed";
        const RESTART: &str = "two-voter quorum: voter restart is not eligible";
        let ssot = shipped();
        let unverified = rules(&ssot).unwrap().unverified[0];
        let none = || json!({});
        let old = digest("d");
        let staged = || json!({"booted": slot("d"), "staged": slot("b")});
        let over = |more: Value| with(json!({"bootc": staged(), "live_image_digest": old}), &more);
        let overlay = |rollback: Value| json!({"install_type": "mutable-overlay", "live_image_digest": "", "rollback": rollback});
        let overlay_art = || {
            json!({"image_ref": "", "image_digest": "", "signed": false,
                "compatible_install_types": ["mutable-overlay"]})
        };
        let health = |ready: Value, at: &str| json!({"health": {"ready": ready, "checked_at": at}});
        let fresh = "2026-12-23T17:59:00Z";
        let observed = "b018d1dce15d187f67d182f0665f2cfdda927fcb";
        let rows: &[Row] = &[
            (
                "a clean signed receipt",
                none(),
                none(),
                json!({"image_receipt_phase": "postboot-live", "source_revision": sha("a"), "architecture": "x86_64", "host": "mios-ps5"}),
                &[],
            ),
            (
                "an artifact of another revision",
                none(),
                json!({"source_revision": sha("b")}),
                none(),
                &[REVISION, MIXED],
            ),
            (
                "an artifact for other install types",
                none(),
                json!({"compatible_install_types": ["wsl-devcontainer"]}),
                none(),
                &["stale or incompatible artifact for bootc-ps5"],
            ),
            (
                "a revision expected that is no SHA",
                none(),
                none(),
                json!({"expected_revision": "main"}),
                &["expected source revision is not a full git SHA"],
            ),
            (
                "a candidate that is no release",
                none(),
                json!({"source_revision": unverified, "components": {}}),
                json!({"expected_revision": unverified}),
                &["unverified Full candidate is not a signed release"],
            ),
            (
                "an image built from such a candidate",
                none(),
                json!({"image_revision": unverified}),
                none(),
                &["unverified Full candidate is not a signed release"],
            ),
            (
                "components of two revisions",
                none(),
                json!({"components": {"kernel": {"source_revision": sha("b")}, "cosign": {"source_revision": sha("a")}}}),
                none(),
                &[MIXED, MIXED],
            ),
            (
                "a live component that differs",
                json!({"component_hashes": {"cosign": "e"}}),
                none(),
                none(),
                &[HASH],
            ),
            (
                "another running revision, when it must match",
                json!({"running_revision": sha("b"), "require_running_match": true}),
                none(),
                none(),
                &["stale or incompatible artifact: running revision differs"],
            ),
            (
                "a host of another architecture",
                json!({"architecture": "arm64"}),
                none(),
                none(),
                &[
                    "wrong host architecture: aarch64 != x86_64",
                    "artifact architecture x86_64 does not match host aarch64",
                ],
            ),
            (
                "an artifact of another architecture",
                none(),
                json!({"architecture": "aarch64"}),
                none(),
                &["artifact architecture aarch64 does not match host x86_64"],
            ),
            (
                "an unsigned artifact",
                none(),
                json!({"signed": false, "signature": null}),
                json!({"signature_declared": false}),
                &[UNSIGNED],
            ),
            (
                "a signature in words",
                none(),
                json!({"signed": "yes"}),
                none(),
                &[UNSIGNED],
            ),
            (
                "an artifact without a digest",
                none(),
                json!({"image_digest": ""}),
                none(),
                &[DIGEST],
            ),
            (
                "health checked too long ago",
                health(json!(true), "2026-12-23T16:00:00Z"),
                none(),
                none(),
                &[STALE],
            ),
            (
                "health without a time zone",
                health(json!(true), "2026-12-23T17:59:00"),
                none(),
                none(),
                &[STALE],
            ),
            (
                "health never checked",
                health(json!(true), ""),
                none(),
                none(),
                &["stale health: missing probe timestamp"],
            ),
            (
                "a host that is not ready",
                health(json!(false), fresh),
                none(),
                none(),
                &["stale health: runtime probe failed"],
            ),
            (
                "health judged by this machine's clock",
                json!({"now": null}),
                none(),
                none(),
                &[STALE],
            ),
            (
                "an active game",
                json!({"active_game": true}),
                none(),
                none(),
                &["active game"],
            ),
            (
                "a game probe that did not answer",
                json!({"active_game": null}),
                none(),
                none(),
                &[PROBE],
            ),
            (
                "a game probe answering in words",
                json!({"active_game": "no"}),
                none(),
                none(),
                &[PROBE],
            ),
            (
                "a game probe nobody needs",
                json!({"active_game": null, "require_game_probe": false}),
                none(),
                none(),
                &[],
            ),
            (
                "one voter ready",
                json!({"voters": {"ready": 1, "count": 2}}),
                none(),
                none(),
                &["two-voter quorum: 1 ready voters, need 2"],
            ),
            (
                "no voter seen",
                json!({"voters": null}),
                none(),
                json!({"voters": {}}),
                &["two-voter quorum: 0 ready voters, need 2"],
            ),
            (
                "a change of voters",
                json!({"voters": {"ready": 2, "count": 2, "membership_change": true}}),
                none(),
                none(),
                &["two-voter quorum: membership must not change"],
            ),
            (
                "a voter to restart",
                json!({"would_restart_voter": true}),
                none(),
                none(),
                &[RESTART],
            ),
            (
                "a voter to restart, uncounted",
                json!({"would_restart_voter": true, "voters": {"ready": 2}}),
                none(),
                none(),
                &[RESTART],
            ),
            (
                "a voter to restart, counted in other number forms",
                json!({"would_restart_voter": true, "voters": {"ready": "2", "count": 2.0}}),
                none(),
                none(),
                &[RESTART],
            ),
            (
                "a voter to restart, of three",
                json!({"would_restart_voter": true, "voters": {"ready": 3, "count": 3}}),
                none(),
                none(),
                &[],
            ),
            (
                "a live digest that differs",
                json!({"live_image_digest": digest("f")}),
                none(),
                none(),
                &["stale or incompatible artifact: live digest differs"],
            ),
            (
                "no booted digest",
                json!({"live_image_digest": ""}),
                none(),
                json!({"image_receipt_phase": "unobserved"}),
                &["bootc image receipt: missing booted digest"],
            ),
            (
                "a booted slot after the reboot",
                json!({"bootc": {"booted": slot("b"), "staged": null}}),
                none(),
                json!({"image_receipt_phase": "postboot-live", "staged_image_digest": ""}),
                &[],
            ),
            (
                "a booted slot the receipt contradicts",
                json!({"bootc": {"booted": slot("b")}, "live_image_digest": digest("f")}),
                none(),
                none(),
                &["inconsistent or malformed booted digest receipt"],
            ),
            (
                "bootc that could not be read",
                json!({"bootc": {"unread": true}}),
                none(),
                none(),
                &["deployment status is unavailable: bootc status could not be read"],
            ),
            (
                "a staged candidate over an old one",
                over(json!({"component_hashes": {"cosign": "f"}})),
                none(),
                json!({"image_receipt_phase": "staged-candidate", "live_image_digest": old, "staged_image_digest": digest("b"), "signature_declared": true}),
                &[],
            ),
            (
                "a staged component that differs",
                over(json!({"staged_component_hashes": {"cosign": "f"}})),
                none(),
                none(),
                &[HASH],
            ),
            (
                "a staged candidate and a voter to restart",
                over(json!({"would_restart_voter": true})),
                none(),
                none(),
                &[RESTART],
            ),
            (
                "a staged candidate without rollback",
                over(json!({"rollback": {"available": false}})),
                none(),
                none(),
                &[NO_SLOT],
            ),
            (
                "another image staged",
                json!({"bootc": {"booted": slot("b"), "staged": slot("f")}}),
                none(),
                none(),
                &["stale or incompatible artifact: staged digest differs"],
            ),
            (
                "a tag staged",
                json!({"bootc": {"booted": slot("b"), "staged": {"image": {"imageDigest": "latest"}}}}),
                none(),
                none(),
                &["staged candidate: missing or malformed staged digest"],
            ),
            (
                "an image staged over an unknown one",
                json!({"bootc": {"staged": slot("b")}, "live_image_digest": ""}),
                none(),
                none(),
                &["staged candidate: missing booted digest"],
            ),
            (
                "a bootc host with no slot to return to",
                json!({"rollback": rollback_from_probe(&json!({"booted": slot("b"), "rollback": null}), "", "")}),
                none(),
                none(),
                &[NO_SLOT],
            ),
            (
                "an overlay rollback nobody confirmed",
                overlay(json!({"available": true})),
                overlay_art(),
                none(),
                &[NO_PREVIOUS],
            ),
            (
                "an overlay rollback to the same revision",
                overlay(
                    json!({"available": true, "previous_revision": sha("a"), "previous_revision_confirmed": true}),
                ),
                overlay_art(),
                none(),
                &[NO_PREVIOUS],
            ),
            (
                "an overlay with a previous revision",
                overlay(rollback_from_probe(&none(), &sha("a"), &sha("c"))),
                overlay_art(),
                json!({"image_receipt_phase": "unobserved"}),
                &[],
            ),
            (
                "an overlay without a manifest names the running revision",
                json!({"hostname": "node", "install_type": "mutable-overlay", "running_revision": observed, "previous_revision": sha("c")}),
                json!({"source_revision": "", "architecture": "", "image_ref": "", "image_digest": "", "signed": false, "signature": null, "compatible_install_types": null, "components": {}, "component_hashes": {}}),
                json!({"source_revision": observed, "running_revision": observed}),
                &[REVISION, NO_PREVIOUS],
            ),
        ];
        let failed = rows.iter().filter_map(|(name, facts, art, fields, want)| {
            let facts = with(good_facts(), facts);
            let art = with(good_manifest(), art);
            let expected = fields["expected_revision"]
                .as_str()
                .map_or(sha("a"), str::to_owned);
            let receipt = evaluate(&facts, &art, &ssot, &expected).unwrap();
            let mut fields = with(
                fields.clone(),
                &json!({"eligible": want.is_empty(),
                "dry_run": true, "apply": false, "activation": "deferred-to-coordination",
                "release_authority_verified": false, "activation_authorized": false}),
            );
            let shown = fields.as_object_mut().unwrap();
            shown.retain(|key, value| receipt[key.as_str()] != *value);
            let refusals = receipt["refusals"].as_array().unwrap().iter();
            let mut got: Vec<_> = refusals.map(|r| r.as_str().unwrap().to_owned()).collect();
            got.extend(shown.keys().map(|key| format!("{key} is {}", receipt[key])));
            differs(name, &got, want)
        });
        none_differ(failed.collect());
    }

    /// The case, the answer, the answer wanted.
    type Asked<'a> = (&'a str, String, &'a str);

    fn why<T: std::fmt::Debug>(answer: Result<T, String>) -> String {
        answer.map_or_else(|why| why, |found| format!("{found:?}"))
    }

    #[test]
    fn the_host_is_read_or_the_receipt_refuses() {
        let ssot = shipped();
        let image = |key: &str| setting_text(&ssot, key).unwrap().to_owned();
        let kind = |facts: Value| detect_install_type(&facts, &ssot).unwrap().to_owned();
        let files = |kind: &str, key: &str| manifest_for(kind, &ssot).unwrap()[key].to_string();
        let slots = |booted: Value| {
            let back = rollback_from_probe(&booted, "", "");
            format!("{} {}", back["available"], back["source"])
        };
        let overlay = |head: &str, previous: &str| {
            rollback_from_probe(&json!({}), head, previous)["available"].to_string()
        };
        let node = |name: &str, label: &str, ready: &str| {
            json!({"metadata": {"name": name, "labels": {label: "true"}},
                "status": {"conditions": [{"type": "Ready", "status": ready}]}})
        };
        const ETCD: &str = "node-role.kubernetes.io/etcd";
        let nodes = json!({"items": [node("one", ETCD, "True"), node("two", ETCD, "True"),
            node("three", ETCD, "False"), node("four", "mios.dev/voter", "True")]});

        // A host whose commands answer from `said`; what none of its rows names cannot be run.
        type Said<'a> = &'a [(&'a str, &'a str)];
        let ran = |said: Said, args: &[&str]| {
            let line = args.join(" ");
            let row = said.iter().find(|(start, _)| line.starts_with(start));
            row.map(|(_, out)| out.as_bytes().to_vec())
                .ok_or(io::Error::from(io::ErrorKind::NotFound))
        };
        let reach = |server: &str| Ok(server == API);
        let commands = |said: Said| {
            let host = Host {
                run: &|args, _| ran(said, args),
                reach: &reach,
            };
            let (commands, server) = kubectl(&host, KUBECONFIG).unwrap();
            let commands: Vec<_> = commands.iter().map(|c| c.join(" ")).collect();
            format!("{} ({server})", commands.join("; "))
        };
        let bootc = |said: Said| {
            let host = Host {
                run: &|args, _| ran(said, args),
                reach: &reach,
            };
            format!(
                "{:?}",
                probe_bootc(&host).unwrap().map(|s| s["booted"].to_string())
            )
        };
        const OWN: &str = "sudo -n grep -E ^[[:space:]]*server: /etc/rancher/k3s/k3s.yaml";
        const JOINED: &str = "sudo -n grep -E ^[[:space:]]*server: /etc/rancher/k3s/config.yaml";
        const LOCAL: &str = "    server: https://127.0.0.1:6443\n";
        const VOTER: &str = "server: 'https://api.example.invalid:8450'\n";
        const BOOTED: &str = "{\"status\": {\"booted\": 1}}";

        // The refusals of a receipt collected from a mutable overlay with a named architecture.
        let nodes_json = nodes.to_string();
        let full: &[(&str, &str)] = &[
            ("uname", "node x86_64\n"),
            (
                "git -C / rev-parse HEAD~1",
                "cccccccccccccccccccccccccccccccccccccccc\n",
            ),
            (
                "git -C / rev-parse HEAD",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n",
            ),
            ("ps", "init\nps\n"),
            ("sudo -n k3s kubectl get nodes", &nodes_json),
            ("sudo -n k3s kubectl get --raw", "ok"),
        ];
        let mut idle = ssot.clone();
        idle["gaming"]["offload"]["active_marker"] = "/no/such/marker".into();
        let collected = |silent: &str, extra: Said| {
            let said: Vec<_> = extra
                .iter()
                .chain(full)
                .filter(|(c, _)| *c != silent)
                .copied()
                .collect();
            let host = Host {
                run: &|args, _| ran(&said, args),
                reach: &reach,
            };
            let receipt = collect(&idle, &host).and_then(|mut facts| {
                facts["install_type"] = json!("mutable-overlay");
                evaluate(&facts, &json!({}), &idle, &sha("a"))
            });
            receipt.map_or_else(|why| why, |r| r["refusals"].to_string())
        };

        let tmp = tempfile::tempdir().unwrap();
        let file = |name: &str, body: &str| {
            let path = tmp.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
            path.to_str().unwrap().to_owned()
        };
        let facts = file("facts.json", &good_facts().to_string());
        let art = file("manifest.json", &good_manifest().to_string());
        let list = file("list.json", "[]");
        file(
            "tree/usr/share/mios/mios.toml",
            "[preflight.rollout]\nhealth_max_age_s = 300\n",
        );
        file("broken/usr/share/mios/mios.toml", "[preflight");
        let shipped_root = root();
        let shipped_root = shipped_root.to_str().unwrap();
        let cli = |root: &str, more: &[&str]| {
            let root = root.replace("<tmp>", tmp.path().to_str().unwrap());
            let revision = sha("a");
            let args = [&["--root", &root, "--expect-revision", &revision], more].concat();
            let args: Vec<_> = args.into_iter().map(str::to_owned).collect();
            let host = Host {
                run: &|args, _| ran(&[], args),
                reach: &reach,
            };
            let (printed, status) = answer(&options(&args).unwrap(), &host);
            let printed: Value = serde_json::from_str(&printed).unwrap();
            let printed = printed["refusals"].to_string();
            format!(
                "{status} {}",
                printed.replace(tmp.path().to_str().unwrap(), "<tmp>")
            )
        };
        let parsed = |args: &str| {
            let args: Vec<_> = args.split_whitespace().map(str::to_owned).collect();
            options(&args).map_or_else(
                |why| why,
                |o| format!("{:?} {:?} {} {}", o.expected, o.facts, o.collect, o.help),
            )
        };

        let rows: &[Asked] = &[
            ("type: the console", kind(good_facts()), "bootc-ps5"),
            ("type: an overlay", kind(json!({"hostname": "node", "mutable": true, "overlay_git": true, "kernel": "fc45"})), "mutable-overlay"),
            ("type: WSL by its kernel", kind(json!({"hostname": "node", "kernel": "microsoft-standard-WSL2"})), "wsl-devcontainer"),
            ("type: an image that is booted", kind(json!({"hostname": "node", "mutable": true, "ostree": true, "bootc": {"booted": {"a": 1}}})), "optional-node"),
            ("type: nothing known", kind(json!({})), "optional-node"),
            ("files: the console", files("bootc-ps5", "image_ref"), &json!(image("ps5.image")).to_string()),
            ("files: WSL", files("wsl-devcontainer", "image_ref"), &json!(image("image.dev_local_tag")).to_string()),
            ("files: a node", files("optional-node", "image_ref"), &json!(image("image.core_ref")).to_string()),
            ("files: an overlay", files("mutable-overlay", "source"), "\"overlay\""),
            ("files: another type", why(manifest_for("other", &ssot)), "unknown install type other"),
            ("rollback: no slot", slots(json!({"booted": {"imageDigest": digest("b")}, "rollback": null})), "false \"bootc\""),
            ("rollback: a slot", slots(json!({"booted": slot("b"), "rollback": slot("d")})), "true \"bootc\""),
            ("rollback: neither", slots(json!({})), "false \"none\""),
            ("rollback: a previous revision", overlay(&sha("b"), &sha("c")), "true"),
            ("rollback: no previous revision", overlay(&sha("a"), ""), "false"),
            ("rollback: the same revision", overlay(&sha("a"), &sha("a")), "false"),
            ("rollback: no running revision", overlay("", &sha("c")), "false"),
            ("status: an error", parse_bootc_status("error: must be root").to_string(), "{}"),
            ("status: a list", parse_bootc_status("[\"not\", \"an\", \"object\"]").to_string(), "{}"),
            ("status: a word", parse_bootc_status("{\"status\":\"booted\"}").to_string(), "{}"),
            ("status: a digest", slot_digest(&parse_bootc_status(&json!({"status": {"booted": slot("b"), "rollback": null}}).to_string())["booted"]).to_owned(), &digest("b")),
            ("bootc: not installed", bootc(&[]), "Some(\"null\")"),
            ("bootc: read", bootc(&[("bootc", BOOTED)]), "Some(\"1\")"),
            ("bootc: read as root", bootc(&[("bootc", "denied"), ("sudo -n bootc", BOOTED)]), "Some(\"1\")"),
            ("bootc: unread", bootc(&[("bootc", "denied")]), "None"),
            ("voters: etcd members only", why(count_voters(nodes["items"].as_array().unwrap()).map(|v| ["count", "names", "ready"].map(|k| v[k].to_string()))), "[\"3\", \"[\\\"one\\\",\\\"two\\\"]\", \"2\"]"),
            ("architecture", normalize_arch(" amd64\n").to_owned(), "x86_64"),
            ("kubeconfig: shipped", rules(&ssot).unwrap().kubeconfig.to_owned(), KUBECONFIG),
            ("kubectl: a kubeconfig without a server", commands(&[]), "sudo -n kubectl --kubeconfig /etc/rancher/k3s/k3s.yaml; sudo -n k3s kubectl ()"),
            ("kubectl: a server that answers", commands(&[(OWN, VOTER)]), "sudo -n kubectl --kubeconfig /etc/rancher/k3s/k3s.yaml; sudo -n k3s kubectl (https://api.example.invalid:8450)"),
            ("kubectl: the agent's server instead", commands(&[(OWN, LOCAL), (JOINED, VOTER)]), "sudo -n kubectl --kubeconfig /etc/rancher/k3s/k3s.yaml --server https://api.example.invalid:8450; sudo -n k3s kubectl (https://api.example.invalid:8450)"),
            ("kubectl: no server answers", commands(&[(OWN, LOCAL)]), "sudo -n k3s kubectl (https://127.0.0.1:6443)"),
            ("API: a port", why(authority(API)), "Some((\"api.example.invalid\", 8450))"),
            ("API: none given", why(authority("https://user@[::1]/x")), "Some((\"::1\", 443))"),
            ("API: no host", why(authority("127.0.0.1:6443")), "None"),
            ("API: a port in words", why(authority("http://a:b")), "unreadable input: API server port \"b\" is not a port"),
            ("collected: all read", collected("", &[]), "[]"),
            ("collected: a game", collected("", &[("ps", "init\nsteam\n")]), "[\"active game\"]"),
            ("collected: no process list", collected("ps", &[]), "[\"active game: probe unavailable\"]"),
            ("collected: bootc unread", collected("", &[("bootc", "")]), "[\"deployment status is unavailable: bootc status could not be read\"]"),
            ("collected: no nodes", collected("sudo -n k3s kubectl get nodes", &[]), "[\"two-voter quorum: 0 ready voters, need 2\"]"),
            ("collected: no health", collected("sudo -n k3s kubectl get --raw", &[]), "[\"stale health: runtime probe failed\"]"),
            ("collected: no host name", collected("uname", &[]), "unreadable input: uname did not name this host and its architecture"),
            ("command line: an eligible receipt", cli(shipped_root, &["--facts", &facts, "--manifest", &art]), "0 []"),
            ("command line: apply", cli(shipped_root, &["--facts", &facts, "--manifest", &art, "--apply"]), "2 [\"rollout preflight is dry-run only; activation stays with coordination\"]"),
            ("command line: no facts", cli(shipped_root, &[]), "2 [\"provide --facts or --collect\"]"),
            ("command line: facts that are a list", cli(shipped_root, &["--facts", &list, "--manifest", &art]), "2 [\"unreadable input: facts must be a JSON object\"]"),
            ("command line: a manifest that is a list", cli(shipped_root, &["--facts", &facts, "--manifest", &list]), "2 [\"manifest must be a JSON object\"]"),
            ("command line: no manifest there", cli(shipped_root, &["--facts", &facts, "--manifest", "/no/such"]), "2 [\"unreadable input: [Errno 2] No such file or directory: '/no/such'\"]"),
            ("command line: no SSOT", cli("/no/such", &["--collect"]), "2 [\"unreadable input: [Errno 2] No such file or directory: '/no/such/usr/share/mios/mios.toml'\"]"),
            ("command line: an SSOT without the rules", cli("<tmp>/tree", &["--collect"]), "2 [\"[preflight.rollout].required_voters is missing\"]"),
            ("command line: an SSOT that does not parse", cli("<tmp>/broken", &["--collect"]), "2 [\"unreadable input: TOML parse error*"),
            ("options: shortened", parsed("--exp=x --fac y --col"), "Some(\"x\") Some(\"y\") true false"),
            ("options: help", parsed("-h"), "None None false true"),
            ("options: no revision", parsed("--collect"), "the following arguments are required: --expect-revision"),
            ("options: a value missing", parsed("--expect-revision --collect"), "argument --expect-revision: expected one argument"),
            ("options: a value too many", parsed("--collect=x"), "argument --collect: ignored explicit argument 'x'"),
            ("options: unknown", parsed("--expect-revision x --deploy now"), "unrecognized arguments: --deploy now"),
            ("time: as this program writes it", ["2026-12-23T18:00:00Z", "2024-02-29T23:59:59Z", "2100-03-01T00:00:00Z", "1970-01-01T00:00:00Z"].map(|t| utc(instant(t).unwrap())).join(" "), "2026-12-23T18:00:00Z 2024-02-29T23:59:59Z 2100-03-01T00:00:00Z 1970-01-01T00:00:00Z"),
            ("text: as Python escapes it", json_ascii("\u{e9}\u{1f600}\u{7f}\n"), "\\u00e9\\ud83d\\ude00\\u007f\n"),
        ];
        let failed = rows
            .iter()
            .filter_map(|(name, got, want)| differs(name, std::slice::from_ref(got), &[*want]));
        none_differ(failed.collect());
    }
}
