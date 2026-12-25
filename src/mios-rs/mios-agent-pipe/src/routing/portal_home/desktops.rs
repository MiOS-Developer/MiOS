// AI-hint: One host's desktop launch targets for the Portal home: what miosd remote-session and mios-rdp offer there, or a KVM device's own pages.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, usr/libexec/mios/mios-rdp, src/mios-rs/mios-agent-pipe/src/routing/portal_guacamole.rs
use std::{collections::HashSet, sync::Arc};

use futures_util::{stream, StreamExt};
use serde_json::{json, Map, Value};

use super::{
    blocking, on,
    probes::{is_device, run},
    rows, str_of, strs, text, text_or_null, tree, MAX_LIST, MAX_TEXT,
};
use crate::{
    app::App,
    portal_status, py,
    routing::portal_guacamole::{
        guacamole_bindings, guacamole_target_available, guacamole_target_roles,
        portal_desktop_href, private_browser_host_portal,
    },
};

const DESKTOPS_OBJECT: &str = "mios.portal.home.desktops";
const BROWSER_STREAM: &str = "guacamole-browser";
const TARGET_KEYS: [&str; 16] = [
    "entry",
    "label",
    "transport",
    "host",
    "session",
    "account",
    "app",
    "rdp_file",
    "rdp_file_mobile",
    "browser",
    "note",
    "warning",
    "tunnel",
    "local",
    "client_label",
    "client",
];

/// An executable path from the settings, "" when it is not one. A value that is wholly one `${MIOS_*}` reference is
/// resolved first, and the result must be an absolute path of plain text; a composed reference is refused.
pub(super) fn program(merged: &Value, value: &Value) -> String {
    let mut path = text(value, 256);
    if path.contains("${") {
        path = referred(merged, &path, 16).unwrap_or_default();
    }
    if !path.starts_with('/') || path.contains(|c: char| c.is_ascii_control()) {
        return String::new();
    }
    path
}

/// The text of the setting that `${MIOS_<TABLE>_<KEY>}` names, followed through further whole references.
fn referred(merged: &Value, reference: &str, depth: u8) -> Option<String> {
    let variable = reference.strip_prefix("${")?.strip_suffix('}')?;
    let plain = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_';
    if !variable.starts_with("MIOS_") || !variable.bytes().all(plain) {
        return None;
    }
    let value = setting(merged, "MIOS", variable)?;
    if value.contains("${") {
        return referred(merged, value, depth.checked_sub(1)?);
    }
    Some(value.to_owned())
}

/// The text whose dotted key gives this variable name: upper case, every other character an underscore.
fn setting<'a>(table: &'a Value, prefix: &str, variable: &str) -> Option<&'a str> {
    table.as_object()?.iter().find_map(|(key, value)| {
        let key = key
            .to_uppercase()
            .replace(|c: char| !c.is_ascii_alphanumeric(), "_");
        let own = format!("{prefix}_{key}");
        if own == variable {
            return value.as_str().filter(|text| !text.is_empty());
        }
        let below = variable.strip_prefix(&own)?.starts_with('_');
        below.then(|| setting(value, &own, variable))?
    })
}

/// This node and the mesh hosts the browser may ask desktops for: tailnet nodes, configured peers and the KVM devices
/// (role "device"; one off the tailnet is still listed, by name).
fn host_index(facts: &Value) -> Vec<Value> {
    let (tailnet, ssot) = (&facts["probes"]["tailnet"], &facts["ssot"]);
    let absent = |named: &Value| json!({"name": named, "dns_name": "", "os": "", "tags": [], "address": "", "self": false, "backend": ""});
    let mut me = tailnet["self"].clone();
    if !py::truthy(&me) {
        me = absent(&str_of(&facts["probes"]["host"]["host"]).into());
        me["os"] = "linux".into();
    }
    let mut out = vec![me];
    out.extend(rows(&tailnet["peers"]).iter().cloned());
    for (at, host) in out.iter_mut().enumerate() {
        host["self"] = (at == 0).into();
        host["backend"] = "".into();
    }
    for peer in rows(&ssot["peers"]) {
        let node = str_of(&peer["node"]).to_lowercase();
        let known = out
            .iter()
            .position(|h| str_of(&h["name"]).to_lowercase() == node);
        let at = known.unwrap_or_else(|| {
            out.push(absent(&peer["node"]));
            out.len() - 1
        });
        if known.is_none() {
            out[at]["address"] = peer["address"].clone();
        }
        out[at]["backend"] = peer["backend"].clone();
    }
    for device in rows(&ssot["nanokvm"]["devices"]) {
        let only = json!({"nanokvm": {"devices": [device]}});
        if !out.iter().any(|h| is_device(h, &only)) {
            out.push(absent(device));
        }
    }
    for host in &mut out {
        let device = !on(&host["self"]) && is_device(host, ssot);
        host["role"] = if device { "device" } else { "node" }.into();
    }
    out
}

/// The [remote.sessions].roles a host holds, by tag, peer backend, tailnet OS or (this node) virtualization; none means
/// the default role. The catalogue's own rule, so that the gateway can be named to the resolver.
fn catalogue_roles(catalogue: &Value, host: &Value, virt: &str) -> Vec<String> {
    let listed = |list: &Value, value: &Value| py::truthy(value) && rows(list).contains(value);
    let holds = |r: &&Value| {
        listed(&host["tags"], &r["tailscale_tag"])
            || rows(&r["tailscale_tags"])
                .iter()
                .any(|tag| rows(&host["tags"]).contains(tag))
            || listed(&r["peer_backends"], &host["backend"])
            || listed(&r["tailscale_os"], &host["os"])
            || on(&host["self"]) && listed(&r["virtualization"], &virt.into())
    };
    let roles = || {
        rows(&catalogue["roles"])
            .iter()
            .filter(|r| r["id"].is_string())
    };
    let id = |r: &Value| str_of(&r["id"]).to_owned();
    let held: Vec<_> = roles().filter(holds).map(id).collect();
    if held.is_empty() {
        return roles().filter(|r| on(&r["default"])).map(id).collect();
    }
    held
}

fn catalogue_view(catalogue: &Value) -> Value {
    let objects = |list| rows(list).iter().filter(|row| row.is_object());
    let entries: Vec<_> = objects(&catalogue["entries"])
        .map(|e| {
            let mut row = json!({"id": text(&e["id"], 64), "label": text(&e["label"], MAX_TEXT),
                                 "type": text(&e["type"], 16), "transports": strs(&e["transports"], 16)});
            if py::truthy(&e["delivery"]) {
                row["delivery"] = strs(&e["delivery"], 4).into();
            }
            row
        })
        .collect();
    let transports: Vec<_> = objects(&catalogue["transports"])
        .filter(|t| t["enabled"].as_bool() != Some(false))
        .map(|t| json!({"id": text(&t["id"], 32), "label": text(&t["label"], MAX_TEXT)}))
        .collect();
    json!({"entries": entries, "transports": transports})
}

/// A KVM device's targets: its AI Mode page and its viewer. With [nanokvm.viewer].port (the `tailscale serve` front,
/// tailnet certificate) both are on the MagicDNS name, and an embedded AI Mode is the viewer's own tab; otherwise the
/// device's self-signed https, by tailnet IPv4 address first, since KVMs often lack a MagicDNS name.
fn nanokvm_desktops(facts: &Value, host: &Value) -> Value {
    let kvm = &facts["ssot"]["nanokvm"];
    let title = Some(str_of(&kvm["title"]))
        .filter(|t| !t.is_empty())
        .unwrap_or("AI Mode");
    let named = str_of(&host["name"]);
    let dns = str_of(&host["dns_name"]).trim_end_matches('.');
    let embedded = on(&kvm["embedded"]);
    let (origin, viewer, note) = if py::truthy(&kvm["viewer_port"]) && !dns.is_empty() {
        let origin = format!("https://{dns}");
        let viewer = format!("{origin}:{}/", kvm["viewer_port"]);
        let note = if embedded {
            format!("{title} is a tab inside the NanoKVM viewer.")
        } else {
            String::new()
        };
        (origin, viewer, note)
    } else {
        let address = [str_of(&host["address"]), dns, named];
        let address = address.into_iter().find(|a| !a.is_empty()).unwrap_or("");
        let origin = if address.contains(':') {
            format!("https://[{address}]")
        } else {
            format!("https://{address}")
        };
        let note = format!(
            "{named} uses a self-signed certificate: the browser asks once to trust it for this address. \
             {title} also floats inside the NanoKVM viewer."
        );
        (origin.clone(), format!("{origin}/"), note)
    };
    let target = |label: &str, transport: &str, web: String| {
        let mut row: Map<String, Value> = TARGET_KEYS
            .iter()
            .map(|key| (key.to_string(), Value::Null))
            .collect();
        for (key, value) in [
            ("entry", "nanokvm"),
            ("label", label),
            ("transport", transport),
            ("host", named),
            ("note", &note),
            ("web", &web),
        ] {
            row.insert(key.into(), value.into());
        }
        Value::Object(row)
    };
    let mut targets = Vec::new();
    if embedded {
        targets.push(target(title, "ai-mode", viewer.clone()));
    } else if py::truthy(&kvm["port"]) {
        targets.push(target(
            title,
            "ai-mode",
            format!("{origin}:{}/", kvm["port"]),
        ));
    }
    targets.push(target("NanoKVM viewer", "viewer", viewer));
    let ids: Vec<_> = targets.iter().map(|t| &t["transport"]).collect();
    let transports: Vec<_> = targets
        .iter()
        .map(|t| json!({"id": t["transport"], "label": t["label"]}))
        .collect();
    let catalogue = json!({
        "entries": [{"id": "nanokvm", "label": "NanoKVM", "type": "graphical", "transports": ids}],
        "transports": transports,
    });
    json!({"object": DESKTOPS_OBJECT, "host": named, "state": "ok", "detail": "", "catalogue": catalogue,
           "targets": targets, "windows": null})
}

/// The JSON a program printed; None when it failed or printed something else.
fn answer((code, said): (i32, Vec<u8>)) -> Option<Value> {
    (code == 0)
        .then_some(said)
        .and_then(|said| portal_status::parse(&said))
        .filter(Value::is_object)
}

async fn run_owned(argv: Vec<String>, timeout: f64) -> (i32, Vec<u8>) {
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    run(&argv, timeout).await
}

/// One host's desktop targets: every graphical and ide [remote.sessions] entry and transport that `miosd remote-session
/// resolve` offers there, and `mios-rdp windows-sessions` on a Windows host. None when the mesh has no such host.
pub(super) async fn desktop_facts(
    app: &Arc<App>,
    facts: &Value,
    host_name: &str,
    merged: &Value,
    timeout: f64,
) -> Option<Value> {
    let hosts = host_index(facts);
    let want = host_name.to_lowercase();
    let host = hosts.iter().find(|h| {
        let dns = str_of(&h["dns_name"]).to_lowercase();
        str_of(&h["name"]).to_lowercase() == want || dns.split('.').next() == Some(&want)
    })?;
    if host["role"] == "device" {
        return Some(nanokvm_desktops(facts, host));
    }
    let mut out = json!({"object": DESKTOPS_OBJECT, "host": host["name"], "state": "ok", "detail": "", "catalogue": null,
                         "targets": [], "windows": null});
    let miosd = program(merged, &merged["terminal"]["sessions"]["program"]);
    let root = tree(app).to_string_lossy().into_owned();
    let mut catalogue = None;
    if !miosd.is_empty() {
        catalogue = answer(
            run(
                &[&miosd, "remote-session", "catalogue", "--root", &root],
                timeout,
            )
            .await,
        );
    }
    if let Some(catalogue) = catalogue {
        out["catalogue"] = catalogue_view(&catalogue);
        let (_, virt) = run(&["systemd-detect-virt"], timeout).await;
        let virt = String::from_utf8_lossy(&virt).trim().to_owned();
        let me = &hosts[0];
        let mut address = str_of(&host["address"]);
        if address.is_empty() && on(&host["self"]) {
            address = str_of(&facts["request"]["host"]);
        }
        let named = str_of(&host["name"]);
        let mut base: Vec<String> = [
            &miosd,
            "remote-session",
            "resolve",
            "--root",
            &root,
            "--host",
            named,
            "--host-name",
            named,
            "--dns-name",
            str_of(&host["dns_name"]),
            "--address",
            address,
            "--gateway-name",
            str_of(&me["name"]),
            "--gateway-dns-name",
            str_of(&me["dns_name"]),
        ]
        .map(str::to_owned)
        .into();
        let gateway = catalogue_roles(&catalogue, me, &virt).into_iter();
        base.extend(gateway.flat_map(|role| ["--gateway-role".into(), role]));
        let roles = catalogue_roles(&catalogue, host, &virt);
        let browser_roles = guacamole_target_roles(&catalogue, host, &roles);
        let jobs = resolve_jobs(&base, &out["catalogue"], &roles, &browser_roles);
        out["targets"] = targets(app, facts, host, merged, jobs, timeout)
            .await
            .into();
    } else {
        out["detail"] = "the [remote.sessions] catalogue is not available here".into();
    }
    let backend = str_of(&host["backend"]);
    if str_of(&host["os"]).to_lowercase() == "windows"
        || ["windows-interop", "native-windows"].contains(&backend)
    {
        out["windows"] = windows_sessions(app, host, timeout).await.into();
    }
    if rows(&out["targets"]).is_empty() && out["windows"].is_null() {
        out["state"] = "unavailable".into();
    }
    Some(out)
}

/// The `miosd remote-session resolve` command of each entry and transport, ending in the transport.
fn resolve_jobs(
    base: &[String],
    view: &Value,
    roles: &[String],
    browser_roles: &[String],
) -> Vec<Vec<String>> {
    let mut jobs = Vec::new();
    for entry in rows(&view["entries"])
        .iter()
        .filter(|e| e["type"] == "graphical" || e["type"] == "ide")
    {
        for transport in rows(&entry["transports"]).iter().map(str_of) {
            let roles = if transport == BROWSER_STREAM {
                browser_roles
            } else {
                roles
            };
            if transport == BROWSER_STREAM && roles.is_empty() {
                continue;
            }
            let mut argv = base.to_vec();
            argv.extend(
                roles
                    .iter()
                    .flat_map(|role| ["--role".into(), role.clone()]),
            );
            argv.extend(
                ["--entry", str_of(&entry["id"]), "--transport", transport].map(str::to_owned),
            );
            jobs.push(argv);
        }
    }
    jobs
}

async fn targets(
    app: &Arc<App>,
    facts: &Value,
    host: &Value,
    merged: &Value,
    jobs: Vec<Vec<String>>,
    timeout: f64,
) -> Vec<Value> {
    let mut bindings = HashSet::new();
    if jobs.iter().any(|argv| {
        argv.last()
            .is_some_and(|transport| transport == BROWSER_STREAM)
    }) {
        let (app, merged) = (app.clone(), merged.clone());
        bindings = blocking(move || guacamole_bindings(&app, &merged, "/run")).await;
    }
    let answers = stream::iter(jobs.into_iter().map(|argv| run_owned(argv, timeout))).buffered(6);
    let answers: Vec<_> = answers.collect().await;
    let answers = answers.into_iter().filter_map(answer);
    answers
        .filter_map(|t| target_row(&t, facts, host, &bindings))
        .collect()
}

/// What the page gets of one resolved target; None for a stream this machine's Guacamole has no connection for.
fn target_row(
    t: &Value,
    facts: &Value,
    host: &Value,
    bindings: &HashSet<(String, String)>,
) -> Option<Value> {
    let host_portal = private_browser_host_portal(t, host, facts);
    if host_portal.is_empty() && !guacamole_target_available(t, bindings) {
        return None;
    }
    let kept = |key: &str| {
        if t[key].is_string() {
            text(&t[key], 4000).into()
        } else {
            Value::Null
        }
    };
    let mut row: Map<String, Value> = TARGET_KEYS
        .iter()
        .map(|key| (key.to_string(), kept(key)))
        .collect();
    let page = Some(host_portal)
        .filter(|page| !page.is_empty())
        .unwrap_or_else(|| portal_desktop_href(t));
    if !page.is_empty() {
        row.insert("browser".into(), page.into());
    }
    // How to open a client the page cannot launch rides in the note.
    let help = text(&t["help"], 4000);
    if !help.is_empty() {
        let note = str_of(&row["note"]);
        let note = if note.is_empty() {
            help
        } else {
            format!("{note} {help}")
        };
        row.insert("note".into(), note.into());
    }
    Some(row.into())
}

/// `mios-rdp windows-sessions` for a Windows host, each RDP option with its generated .rdp text.
async fn windows_sessions(app: &App, host: &Value, timeout: f64) -> Option<Value> {
    let tool = tree(app).join("usr/libexec/mios/mios-rdp");
    let tool = tool.to_string_lossy();
    let dns = str_of(&host["dns_name"]);
    let named = if dns.is_empty() {
        str_of(&host["name"])
    } else {
        dns
    };
    let ask = [&*tool, "windows-sessions", "--host", named];
    let doc = answer(run(&ask, timeout).await).filter(|doc| doc["options"].is_array())?;
    let mut options = Vec::new();
    for o in rows(&doc["options"])
        .iter()
        .take(MAX_LIST)
        .filter(|o| o.is_object())
    {
        let mut row = Map::new();
        for key in [
            "id",
            "label",
            "transport",
            "address",
            "uri",
            "user",
            "warning",
        ] {
            if o[key].is_string() {
                row.insert(key.into(), text(&o[key], 2000).into());
            }
        }
        for key in ["default", "reconnects", "explicit"] {
            row.insert(key.into(), on(&o[key]).into());
        }
        row.insert("disconnects".into(), text_or_null(&o["disconnects"], 64));
        let id = text(&o["id"], 2000);
        if o["transport"] == "rdp" && !id.is_empty() {
            let (code, file) = run(&[&ask[..], &["--rdp-file", &id]].concat(), timeout).await;
            if code == 0 && !file.is_empty() {
                let file = String::from_utf8_lossy(&file);
                row.insert("rdp_file".into(), py::head(&file, 4000).into());
            }
        }
        options.push(Value::Object(row));
    }
    Some(
        json!({"host": text(&doc["host"], 253), "console_user": text_or_null(&doc["console_user"], 64),
                "probed": on(&doc["probed"]), "options": options}),
    )
}

#[cfg(test)]
mod tests;
