// AI-hint: The MiOS-Xbox in-guest conformance probe, host side: asks the guest over WinRM (read-only) about every spec item, checks the VM's host side, and reports named findings; it also judges a recorded answer offline.
// AI-related: usr/share/mios/windows/xbox/mios-xbox-probe.ps1, tools/native/mios-install/src/xbox/items.rs, tools/native/mios-install/src/xbox/winrm.rs, usr/share/mios/mios.toml
use super::{
    accounts::operator_home,
    base::{self, write_atomic},
    items::{
        items_from_spec, load_spec, reg_deny_hits, spec_deny_findings, value_equal, Finding,
        SpecError,
    },
    spec::render_layers,
    value::{repr, Value},
    winrm::{PowerShell, Session},
    worker::worker_credentials,
};
use crate::dict;
use base64::{engine::general_purpose::STANDARD, Engine};
use mios_runtime::support::{self, quiet_pipe, Outcome};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::Read,
    net::{TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    time::Duration,
};

pub const TOOLS: &[mios_runtime::Tool] = &[("probe.py", main)];

const PROBE_SCHEMA: &str = "mios-xbox-probe/1";
const REPORT_SCHEMA: &str = "mios-xbox-probe-report/1";
const GUEST_SCRIPT: &str = "usr/share/mios/windows/xbox/mios-xbox-probe.ps1";
const CONNECT: &str = "qemu:///system";
/// What the guest may learn about an item: where to look, never a value, hash or credential.
const REQUEST_KEYS: &[&str] = &[
    "id",
    "kind",
    "scope",
    "path",
    "name",
    "type",
    "inf",
    "service",
    "installer",
    "task",
    "record",
    "groups",
    "state",
    "legacy_tasks",
    "host_service",
];

fn refuse<T>(why: impl Into<String>) -> Result<T, SpecError> {
    Err(SpecError(why.into()))
}

fn cut(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

fn build_request(items: &[Value]) -> Result<Value, SpecError> {
    let mut users = items.iter().filter(|item| item["kind"].text() == "user");
    let user = users
        .clone()
        .find(|user| user["role"].text() == "desktop")
        .or_else(|| users.find(|user| user["autologon"].truthy()));
    let Some(user) = user else {
        return refuse("spec has no desktop user");
    };
    let located = items.iter().map(|item| {
        let keys = REQUEST_KEYS.iter();
        keys.filter_map(|key| Some((*key, item.get(key)?)))
            .collect::<Value>()
    });
    Ok(
        dict! {"schema" => "mios-xbox-probe-request/1", "desktop_user" => &user["name"], "items" => located.collect::<Vec<_>>()},
    )
}

// ---- judging an answer, live or recorded ----

type Findings = Vec<Finding>;

fn add(found: &mut Findings, id: impl Into<String>, detail: impl Into<String>) {
    found.push(Finding::new(id, detail, ""));
}

/// The rows of a list; anything else that is not empty is one row, so a malformed answer is reported, not passed over.
fn each(value: &Value) -> &[Value] {
    match value.as_list() {
        Some(rows) => rows,
        None if value.truthy() => std::slice::from_ref(value),
        None => &[],
    }
}

fn is_done(entry: &Value) -> bool {
    ["installed", "current"].contains(&entry["status"].text())
}

fn check_gpu(item: &Value, seen: &Value, answer: &Value, found: &mut Findings) -> Outcome<()> {
    let listed = |key: &str, id: &str| {
        let ids = item[key].rows().iter();
        ids.clone().any(|v| v.text().eq_ignore_ascii_case(id))
    };
    if !seen["present"].truthy() {
        let id = format!("missing:{}", item["id"]);
        add(found, id, "the GPU post-setup step left no record");
        return Ok(());
    }
    let pci = Regex::new(r"PCI\\VEN_([0-9A-Fa-f]{4})&DEV_([0-9A-Fa-f]{4})")?;
    let gpus: Vec<_> = answer["display"]
        .rows()
        .iter()
        .filter_map(|shown| {
            let ids = pci.captures(shown["device_id"].text())?;
            Some((ids[1].to_uppercase(), ids[2].to_uppercase(), shown))
        })
        .filter(|(vendor, ..)| {
            !listed("skip_vendor_ids", vendor)
                && (!item["vendor_ids"].truthy() || listed("vendor_ids", vendor))
        })
        .collect();
    let record = &seen["record"];
    let status = record.get("status").map(Value::to_string);
    let status = status.unwrap_or_default();
    if status != "ok" && status != "no-gpu" {
        let status = if status.is_empty() { "<none>" } else { &status };
        add(
            found,
            "gpu.step-failed",
            format!("GPU step status {status}"),
        );
    }
    let devices = record["devices"].rows();
    if gpus.is_empty() {
        const ID: &str = "gpu.unexpected-install";
        if devices.iter().any(is_done) {
            let why = "a vendor driver was installed but no supported GPU is present";
            add(found, ID, why);
        }
        if status == "ok" && !devices.is_empty() {
            add(found, ID, "record lists devices although none is present");
        }
        return Ok(());
    }
    if status == "no-gpu" {
        let why = "a supported GPU is present but the step recorded no-gpu";
        add(found, "gpu.not-installed", why);
    }
    for (vendor, device, shown) in gpus {
        let gpu = format!("{vendor}:{device}");
        let entry = devices.iter().find(|entry| {
            entry["vendor_id"].text().eq_ignore_ascii_case(&vendor)
                && entry["device_id"].text().eq_ignore_ascii_case(&device)
        });
        let Some(entry) = entry else {
            let why = format!("{gpu} has no entry in the GPU step record");
            add(found, "gpu.not-installed", why);
            continue;
        };
        if !is_done(entry) {
            let why = format!("{gpu} step status {}", entry["status"]);
            add(found, "gpu.not-installed", why);
        }
        if !entry["version"].truthy() {
            let why = format!("{gpu} has no recorded upstream version");
            add(found, "gpu.version-unrecorded", why);
        }
        let (recorded, runs) = (&entry["installed_driver_version"], &shown["version"]);
        if recorded.truthy() && recorded.to_string() != runs.to_string() {
            let why = format!("{gpu} runs {runs}, record says {recorded}");
            add(found, "gpu.driver-mismatch", why);
        }
    }
    Ok(())
}

/// Whether the PCI device an item needs is present, and the evidence. None when the item names no device or the guest
/// could not list its PCI functions: then nothing is waived.
fn device_present(item: &Value, answer: &Value) -> (Option<bool>, String) {
    let (device, wanted) = (&item["device"], item["device_pci"].rows());
    let (true, false, Some(functions)) = (
        device.truthy(),
        wanted.is_empty(),
        answer["pci_present"].as_list(),
    ) else {
        return (None, String::new());
    };
    let upper = |id: &Value| {
        let id = id.to_string().to_uppercase();
        let (vendor, device) = id.split_once(':').unwrap_or((&id, ""));
        (vendor.to_owned(), device.to_owned())
    };
    for (vendor, product) in wanted.iter().map(upper) {
        let matches = |function: &&Value| {
            let (v, p) = upper(function);
            v == vendor && (product == "*" || p == product)
        };
        if let Some(function) = functions.iter().find(matches) {
            return (Some(true), format!("{device} present ({function})"));
        }
    }
    let wanted: Vec<_> = wanted
        .iter()
        .map(|w| w.to_string().to_uppercase())
        .collect();
    let why = format!(
        "no {device} device (PCI {} absent among {} present functions)",
        wanted.join("|"),
        functions.len()
    );
    (Some(false), why)
}

fn check_looking_glass(
    item: &Value,
    seen: &Value,
    present: Option<bool>,
    why: &str,
    found: &mut Findings,
) {
    let id = &item["id"];
    let (task, service, idd) = (&seen["task"], &seen["host_service"], seen["idd"].truthy());
    let enabled = task["present"].truthy() && task["state"].text() != "Disabled";
    for old in each(&seen["legacy_tasks"]) {
        let why = format!("earlier display mirror task {old} is still registered");
        add(found, "looking_glass.legacy-mirror-task", why);
    }
    if idd && service["present"].truthy() && service["start"].text() != "Disabled" {
        let (name, start) = (&item["host_service"], &service["start"]);
        let why = format!("the IDD and the legacy host service {name} ({start})");
        add(found, "looking_glass.two-servers", why);
    }
    if present == Some(false) {
        if idd {
            let why = format!("the Looking Glass IDD is installed: {why}");
            add(found, "looking_glass.idd-without-ivshmem", why);
        }
        if enabled {
            let (name, state) = (&item["task"], &task["state"]);
            let why = format!("display mirror task {name} is enabled ({state}): {why}");
            add(found, "looking_glass.mirror-without-ivshmem", why);
        }
        return;
    }
    if present.is_none() {
        let id = format!("probe.device-unknown:{id}");
        add(found, id, "present PCI devices were not reported");
    }
    if !idd {
        let why = match why {
            "" => "device applicability is unknown",
            why => why,
        };
        let why = format!("{why} but the Looking Glass IDD is not installed");
        add(found, format!("missing:{id}"), why);
    }
    if item.get("mirror_required").is_none_or(Value::truthy) && !enabled {
        let name = &item["task"];
        let why = format!("required display mirror task {name} is absent or disabled");
        add(found, format!("missing:{id}.task"), why);
    }
}

/// Returns whether the account's password stays unproven.
fn check_user(item: &Value, seen: &Value, answer: &Value, found: &mut Findings) -> bool {
    let (id, name) = (&item["id"], item["name"].to_string());
    let same_account = |other: &str| other.to_lowercase() == name.to_lowercase();
    if !seen["present"].truthy() {
        let why = format!("account {name} does not exist");
        add(found, format!("users.missing:{id}"), why);
        return false;
    }
    if item["role"].text() != "desktop" {
        return false;
    }
    if !seen["enabled"].truthy() {
        let id = format!("users.disabled:{id}");
        add(found, id, "desktop account is disabled");
    }
    let groups = item["groups"].rows().iter();
    let absent: Vec<_> = groups
        .filter(|group| !seen["groups"].rows().contains(group))
        .map(Value::to_string)
        .collect();
    if !absent.is_empty() {
        let why = format!("not a member of {}", absent.join(", "));
        add(found, format!("users.groups:{id}"), why);
    }
    let logon = &answer["autologon"];
    let held = &logon["password_sha256"];
    if item["autologon"].truthy() {
        let user = logon["default_user"].text().rsplit('\\').next();
        if logon["auto_admin_logon"].to_string() != "1" || !user.is_some_and(same_account) {
            let why = "Winlogon does not sign the desktop account in automatically";
            add(found, "users.autologon", why);
        }
        if item["persistent"].truthy() && ![Value::Null, "".into()].contains(&logon["logon_count"])
        {
            let why = "AutoLogonCount is set (autologon expires)";
            add(found, "users.autologon-persistent", why);
        }
        // A one-off build password is replaced when the machine joins, so only a password the SSOT names can say
        // what Winlogon must hold.
        if !item["one_off"].truthy() && held.truthy() && *held != item["password_sha256"] {
            let why = "Winlogon DefaultPassword does not equal the SSOT value";
            add(found, format!("users.password:{id}"), why);
        }
    }
    let signed_in = &answer["auth_user"];
    signed_in.truthy() && !same_account(&signed_in.to_string()) && !held.truthy()
}

/// Add what is wrong with one item. The status and detail are returned when they are not pass or fail with the findings.
fn check(
    item: &Value,
    seen: &Value,
    answer: &Value,
    found: &mut Findings,
) -> Outcome<Option<(&'static str, String)>> {
    let (id, name) = (&item["id"], &item["name"]);
    let missing = || format!("missing:{id}");
    let off_spec = || format!("off-spec:{id}");
    let present = seen["present"].truthy();
    match item["kind"].text() {
        "reg" => {
            let value = &seen["value"];
            let kind = seen.get("type").unwrap_or(&item["type"]).to_string();
            if item["absent"].truthy() {
                if present {
                    add(found, off_spec(), format!("{name} must be absent"));
                }
            } else if !present {
                let why = format!("{name} under {} is not set in the guest", item["path"]);
                add(found, missing(), why);
            } else if !value_equal(item, value) {
                let want = match &item["kv_field"] {
                    field if field.truthy() => repr(&format!("{field}={}", item["value"])),
                    _ => item["value"].repr(),
                };
                let why = format!("{name}={}, spec {want}", value.repr());
                add(found, off_spec(), why);
            }
            if present {
                for rule in reg_deny_hits(item["scope"].text(), &name.to_string(), &kind, value) {
                    let why = format!("legacy value {name}={} live in the guest", value.repr());
                    add(found, rule, why);
                }
            }
        }
        "feature" => {
            let state = seen.get("state").map(Value::to_string);
            let state = state.unwrap_or_else(|| "Absent".into());
            let on = state == "Enabled";
            match item["state"].text() {
                "conditional" if answer["nested_virt"].truthy() && !on => {
                    let why = format!("{name} {state} although the VM exposes virtualization");
                    add(found, missing(), why);
                }
                "enabled" if !on => {
                    add(
                        found,
                        missing(),
                        format!("optional feature {name} is {state}"),
                    );
                }
                "disabled" if on => {
                    add(
                        found,
                        off_spec(),
                        format!("optional feature {name} is Enabled"),
                    );
                }
                _ => {}
            }
        }
        "capability" if seen["state"].text() != "Installed" => {
            add(
                found,
                missing(),
                format!("capability {name} is {}", seen["state"]),
            );
        }
        "driver" if !present => {
            add(
                found,
                missing(),
                format!("driver {}.inf is not installed", item["inf"]),
            );
        }
        "guest_tool" => {
            let (service, state) = (&item["service"], &seen["service"]);
            let installed = state["present"].truthy();
            let running = installed && state["status"].text() == "Running";
            let (device, evidence) = device_present(item, answer);
            let unwanted = item["install"] == Value::Bool(false);
            if device == Some(false) || unwanted {
                let why = if device == Some(false) {
                    evidence
                } else {
                    "not installed by the SSOT (one Looking Glass server per IVSHMEM device)".into()
                };
                if !running {
                    return Ok(Some(("not-applicable", why)));
                }
                let id = format!("guest_tools.running-not-applicable:{id}");
                add(found, id, format!("service {service} runs although {why}"));
            } else if !service.truthy() {
                let why = "installer-only guest tool; covered by its services";
                return Ok(Some(("skipped", why.into())));
            } else if !installed {
                add(
                    found,
                    missing(),
                    format!("service {service} is not installed"),
                );
            } else if !running {
                let id = format!("guest_tools.not-running:{id}");
                add(
                    found,
                    id,
                    format!("service {service} is {}", state["status"]),
                );
            }
        }
        "looking_glass" => {
            let (device, why) = device_present(item, answer);
            check_looking_glass(item, seen, device, &why, found);
            if device == Some(false) && found.is_empty() {
                return Ok(Some(("not-applicable", why)));
            }
        }
        "component" | "file_hash" => {
            let (path, want) = (&item["path"], &item["sha256"]);
            let same = |got: &Value| got.text().to_lowercase() == want.to_string().to_lowercase();
            if !present {
                add(found, missing(), format!("{path} is not in the guest"));
            } else if want.truthy() && !same(&seen["sha256"]) {
                let why = format!("{path} sha256 differs from the spec source");
                add(found, off_spec(), why);
            }
            for (key, what, state) in [
                ("task", "scheduled task", "registered"),
                ("service", "service", "installed"),
            ] {
                if item[key].truthy() && !seen[key]["present"].truthy() {
                    let why = format!("{what} {} is not {state}", item[key]);
                    add(found, format!("missing:{id}.{key}"), why);
                }
            }
        }
        "build_family" => {
            let branch = match &answer["branch"] {
                branch if branch.truthy() => branch.to_string(),
                _ => "<none>".into(),
            };
            let mut families = item["families"]
                .as_dict()
                .into_iter()
                .flat_map(|f| f.items());
            let family = families.find(|row| row.0.to_lowercase() == branch.to_lowercase());
            let Some((family, assets)) = family else {
                let why = format!("guest BuildBranch {branch} has no Start layout assets");
                add(found, "start.family-mismatch", why);
                return Ok(None);
            };
            let want = &assets["start2_sha256"];
            if !want.truthy() {
                let why = "start2.bin of this family is not captured";
                add(found, format!("missing:start.layout_assets.{family}"), why);
            } else if seen["sha256"] != *want {
                let why = format!("desktop user's start2.bin is not the {family} asset");
                add(found, "off-spec:start.start2_bin", why);
            }
        }
        "user" if check_user(item, seen, answer, found) => {
            let status = if found.is_empty() { "pass" } else { "fail" };
            let why = "password not proven (probe authenticated as another account)";
            return Ok(Some((status, why.into())));
        }
        "rid500" if present && seen["enabled"].truthy() => {
            let why = "the built-in Administrator (RID 500) is still enabled";
            add(found, "users.rid500-enabled", why);
        }
        "computer_name" => {
            let want = cut(&item["value"].to_string().to_uppercase(), 15);
            let got = &seen["value"];
            if got.text().to_uppercase() != want {
                let why = format!("computer name {}, spec {}", got.repr(), repr(&want));
                add(found, off_spec(), why);
            }
        }
        "appx" if present != item.get("present").is_none_or(Value::truthy) => {
            add(
                found,
                missing(),
                format!("Appx package {name} is not provisioned"),
            );
        }
        "gpu_step" => check_gpu(item, seen, answer, found)?,
        _ => {}
    }
    Ok(None)
}

fn host_findings(host: &Value, found: &mut Findings) {
    let mut checks: Vec<_> = host.as_dict().into_iter().flat_map(|h| h.items()).collect();
    checks.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, check) in checks.into_iter().filter(|check| !check.1["ok"].truthy()) {
        let detail = check.get("detail").map(Value::to_string);
        let detail = detail.unwrap_or_else(|| "failed".into());
        add(found, format!("host.{name}"), cut(&detail, 200));
    }
}

/// One result per item, and every finding.
pub(super) fn evaluate(
    items: &[Value],
    answer: &Value,
    host: &Value,
) -> Outcome<(Vec<Value>, Findings)> {
    if answer["schema"].text() != PROBE_SCHEMA {
        refuse(format!("not a {PROBE_SCHEMA} document"))?;
    }
    let mut results = Vec::new();
    let mut findings = spec_deny_findings(items);
    if host.truthy() && host.as_dict().is_none() {
        refuse("the host checks are not an object")?;
    }
    if answer["display"].truthy() && answer["display"].as_list().is_none() {
        let why = "the guest's display devices are not a list";
        add(&mut findings, "probe.error", why);
    }
    for error in each(&answer["errors"]) {
        add(&mut findings, "probe.error", cut(&error.to_string(), 200));
    }
    for item in items {
        let (id, kind) = (&item["id"], &item["kind"]);
        let mut found = Vec::new();
        let seen = &answer["observations"][id.text()];
        let special = if kind.text() == "theme" {
            let why = "answer-file Themes element: verified by the image gate; its effect is checked as identity.* values";
            Some(("skipped", why.into()))
        } else if *seen == Value::Null {
            let id = format!("probe.no-observation:{id}");
            add(&mut found, id, "the guest returned nothing for this item");
            None
        } else if seen.as_dict().is_none() {
            let why = "the guest's observation is not an object";
            add(&mut found, format!("probe.error:{id}"), why);
            None
        } else if seen["error"].truthy() {
            let why = cut(&seen["error"].to_string(), 200);
            add(&mut found, format!("probe.error:{id}"), why);
            None
        } else {
            check(item, seen, answer, &mut found)?
        };
        let (status, detail) = special.unwrap_or_else(|| {
            let ids: Vec<_> = found.iter().map(|finding| finding.id.as_str()).collect();
            let status = if ids.is_empty() { "pass" } else { "fail" };
            (status, ids.join("; "))
        });
        results.push(dict! {"id" => id, "kind" => kind, "status" => status, "detail" => detail});
        findings.append(&mut found);
    }
    host_findings(host, &mut findings);
    Ok((results, findings))
}

// ---- the VM's host side, read-only ----

/// Runs a command with a limit in seconds: its exit code, stdout and stderr.
type Run<'a> = dyn Fn(&[&str], u64) -> (i32, String, String) + 'a;

/// The exit code, stdout and stderr; 127 and the reason when the command cannot run or takes too long.
fn command(argv: &[&str], seconds: u64) -> (i32, String, String) {
    match support::run(argv, None, Some(Duration::from_secs(seconds))) {
        Ok(done) if done.timed_out => {
            let why = format!("{} timed out after {seconds} seconds", argv[0]);
            (127, String::new(), why)
        }
        Ok(done) => {
            let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
            (done.code, text(&done.stdout), text(&done.stderr))
        }
        Err(e) => (127, String::new(), format!("{}: {e}", argv[0])),
    }
}

fn tcp_open(host: &str, port: i64, limit: Duration) -> bool {
    let Ok(port) = u16::try_from(port) else {
        return false;
    };
    (host, port).to_socket_addrs().is_ok_and(|mut addresses| {
        addresses.any(|address| TcpStream::connect_timeout(&address, limit).is_ok())
    })
}

fn host_checks(
    domain: Option<&str>,
    ports: &[i64],
    shm: Option<&str>,
    shm_size: Option<i64>,
    connect: &str,
    run: &Run<'_>,
) -> Value {
    let mut out = Value::dict();
    let mut set = |name: String, ok: bool, detail: String| {
        if let Some(out) = out.as_dict_mut() {
            out.insert(name, dict! {"ok" => ok, "detail" => detail});
        }
    };
    if let Some(domain) = domain {
        let ping = r#"{"execute":"guest-ping"}"#;
        let argv = ["virsh", "-c", connect, "qemu-agent-command", domain, ping];
        let (code, said, error) = run(&argv, 30);
        let said = said + &error;
        let detail = match said.trim() {
            "" => format!("rc={code}"),
            said => cut(said, 200),
        };
        let ok = code == 0 && said.contains("\"return\"");
        set("guest-ping".into(), ok, detail);
    }
    for port in ports {
        let ok = tcp_open("127.0.0.1", *port, Duration::from_secs(3));
        let detail = format!("nothing listens on 127.0.0.1:{port}");
        set(format!("port-{port}"), ok, detail);
    }
    if let Some(shm) = shm {
        let (ok, detail) = match fs::metadata(shm) {
            Ok(meta) => {
                let (size, want) = (meta.len(), Value::from(shm_size));
                let ok = shm_size.is_none_or(|want| u64::try_from(want) == Ok(size));
                (ok, format!("{shm} is {size} bytes, want {want}"))
            }
            Err(e) => {
                let why = e.to_string();
                let why = why.split(" (os error").next().unwrap_or_default();
                (false, format!("{shm}: {why}"))
            }
        };
        set("shm".into(), ok, detail);
    }
    out
}

/// The IPv4 address libvirt leased to the domain.
fn leased_address(domain: &str) -> Outcome<Option<String>> {
    let argv = [
        "virsh",
        "-c",
        CONNECT,
        "domifaddr",
        domain,
        "--source",
        "lease",
    ];
    let (_, listed, _) = command(&argv, 10);
    let address = Regex::new(r"ipv4\s+([0-9]+\.[0-9]+\.[0-9]+\.[0-9]+)")?;
    Ok(address.captures(&listed).map(|found| found[1].to_owned()))
}

// ---- WinRM ----

/// The WinRM account and password: the separate elevation admin when the spec has one, since WinRM refuses the
/// standard desktop user, else the desktop account. `answer_file` names the answer file another guest was installed
/// from and takes its first administrator instead.
pub fn credentials(doc: &Value, answer_file: Option<&str>) -> Result<(String, String), SpecError> {
    if let Some(file) = answer_file {
        return worker_credentials("base-answer-file", file).map_err(|e| SpecError(e.0));
    }
    if doc["projection"].text() == "guest" {
        return refuse(
            "the guest projection carries no credentials: probe with the full rendered spec",
        );
    }
    for role in ["admin", "desktop"] {
        let user = &doc["users"][role];
        if user["name"].truthy() && user["password"].truthy() {
            if user["one_off"].truthy() && doc["in_memory"].truthy() {
                return refuse(format!(
                    "users.{role}: the image's passwords are one-off ones made by its build, so a spec rendered now \
                     does not know them: probe with that build's xbox-spec.json (--spec)"
                ));
            }
            return Ok((user["name"].to_string(), user["password"].to_string()));
        }
    }
    refuse("users.admin / users.desktop: no SSOT credentials in the rendered spec (render it with render_spec.py)")
}

/// [windows.xbox.probe] of the rendered spec.
#[derive(Debug, PartialEq)]
pub struct Settings {
    pub winrm_port: u16,
    pub transport: String,
    pub operation_timeout_s: u64,
    pub read_timeout_s: u64,
    pub connect_timeout: Duration,
}

/// Every key is required; there is no built-in fallback.
pub fn probe_settings(doc: &Value) -> Result<Settings, SpecError> {
    fn number<T: std::str::FromStr>(doc: &Value, key: &str) -> Result<T, SpecError> {
        let text = required(doc, key)?;
        text.parse()
            .map_err(|_| SpecError(format!("windows.xbox.probe.{key} is not usable: {text}")))
    }
    fn required(doc: &Value, key: &str) -> Result<String, SpecError> {
        match &doc["spec"]["probe"][key] {
            value if value.truthy() => Ok(value.to_string()),
            _ => refuse(format!("windows.xbox.probe.{key} missing")),
        }
    }
    let mut settings = Settings {
        winrm_port: number(doc, "winrm_port")?,
        transport: required(doc, "transport")?,
        operation_timeout_s: number(doc, "operation_timeout_s")?,
        read_timeout_s: number(doc, "read_timeout_s")?,
        connect_timeout: Duration::ZERO,
    };
    settings.connect_timeout = Duration::try_from_secs_f64(number(doc, "connect_timeout_s")?)
        .map_err(|e| SpecError(format!("windows.xbox.probe.connect_timeout_s: {e}")))?;
    if settings.read_timeout_s <= settings.operation_timeout_s {
        return refuse("windows.xbox.probe.read_timeout_s must exceed operation_timeout_s");
    }
    Ok(settings)
}

/// The commands that put the probe and its request in the account's TEMP, in pieces a Windows command line can carry,
/// and the one that runs and removes them.
fn guest_commands(script: &str, request: &Value, tag: &str) -> (Vec<String>, String) {
    const PIECE: usize = 2000;
    const WRITE: &str = "-NoNewline -Encoding ascii -Path";
    let stage = format!("(Join-Path $env:TEMP 'mios-xbox-probe-{tag}.b64')");
    let mut commands = vec![format!(
        "$ErrorActionPreference='Stop'; Set-Content {WRITE} {stage} -Value ''"
    )];
    // The checked-out script may have CRLF line ends; the guest gets plain ones.
    let script = script.replace("\r\n", "\n");
    for (path, text) in [
        (stage.clone(), &script),
        (
            format!("({stage} + '.req')"),
            &request.json().dumps(false, true),
        ),
    ] {
        let mut rest = &*STANDARD.encode(text);
        while !rest.is_empty() {
            let (piece, after) = rest.split_at(rest.len().min(PIECE));
            commands.push(format!("Add-Content {WRITE} {path} -Value '{piece}'"));
            rest = after;
        }
    }
    let run = format!(
        "$f = {stage}; try {{ $s = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String([IO.File]::ReadAllText($f))); \
         & ([scriptblock]::Create($s)) -RequestB64 ([IO.File]::ReadAllText($f + '.req')) }} \
         finally {{ Remove-Item -LiteralPath $f, ($f + '.req') -Force -ErrorAction SilentlyContinue }}"
    );
    (commands, run)
}

fn run_guest(session: &dyn PowerShell, request: &Value) -> Outcome<Value> {
    let path = base::tree().join(GUEST_SCRIPT);
    let script = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut tag = [0u8; 6];
    fs::File::open("/dev/urandom")?.read_exact(&mut tag)?;
    let tag: String = tag.iter().map(|byte| format!("{byte:02x}")).collect();
    let call = |step: &str, command: &str| -> Outcome<String> {
        let reply = session
            .run_ps(command)
            .map_err(|e| format!("{:?}: {e}", e.kind))?;
        if reply.status_code != 0 {
            let error = cut(&String::from_utf8_lossy(&reply.std_err), 300);
            return Err(format!("{step} failed rc={}: {error}", reply.status_code).into());
        }
        Ok(String::from_utf8_lossy(&reply.std_out).into_owned())
    };
    let (staging, run) = guest_commands(&script, request, &tag);
    for command in staging {
        call("staging", &command)?;
    }
    let said = call("probe", &run)?;
    let answer = said.lines().rev().find(|line| line.starts_with('{'));
    Value::parse_json(answer.ok_or("the guest printed no JSON answer")?.trim())
}

// ---- which spec ----

/// The layered SSOT rendered in memory. Under sudo the user layer is the invoking operator's, not root's.
fn default_spec() -> Outcome<Value> {
    let set = |name: &str| env::var_os(name).is_some_and(|value| !value.is_empty());
    // SAFETY: geteuid takes nothing and cannot fail.
    if unsafe { libc::geteuid() } == 0 && set("SUDO_USER") && !set("MIOS_USER_TOML") {
        let own = operator_home().join(".config/mios");
        env::set_var("MIOS_USER_TOML", own.join("mios.toml"));
        if env::var_os("MIOS_USER_TOML_D").is_none() {
            env::set_var("MIOS_USER_TOML_D", own.join("mios.d"));
        }
    }
    let rendered = render_layers(Some(&base::layer_paths()));
    let mut doc = rendered.map_err(|e| match e.downcast::<base::SpecError>() {
        Ok(e) => SpecError(format!("rendering the SSOT failed: {e}")).into(),
        Err(e) => e,
    })?;
    if let Some(doc) = doc.as_dict_mut() {
        doc.insert("in_memory", true);
    }
    Ok(doc)
}

/// Stand-ins below `root` for every component source and Start asset that `spec` names.
pub(super) fn fixture_tree(root: &Path, spec: &Value) -> Outcome<()> {
    let put = |rel: &str, data: &[u8]| -> Outcome<()> {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap_or(&path))?;
        Ok(fs::write(path, data)?)
    };
    let shipped = spec["components"]["ship"].rows().iter();
    let sources = shipped
        .filter(|component| component["kind"].text() != "native")
        .map(|component| &component["source"])
        .chain([&spec["drivers"]["gpu_step"]]);
    for source in sources.filter_map(Value::as_str).filter(|s| !s.is_empty()) {
        put(source, format!("fixture source {source}\n").as_bytes())?;
    }
    let layouts = spec["start"]["layout_assets"].as_dict();
    for (family, assets) in layouts.into_iter().flat_map(|rows| rows.items()) {
        put(assets["start2"].text(), &Sha256::digest(family).repeat(8))?;
    }
    Ok(())
}

/// The recorded test spec below `root`, with the items its stand-in tree gives.
fn fixture(root: &Path) -> Outcome<(Value, Vec<Value>)> {
    let path = root.join("tests/fixtures/mios-xbox/xbox-spec.fixture.json");
    let doc = load_spec(&path.to_string_lossy())?;
    let tree = tempfile::Builder::new()
        .prefix("mios-xbox-probe-fixture.")
        .tempdir()?;
    fixture_tree(tree.path(), &doc["spec"])?;
    let items = items_from_spec(&doc, Some(tree.path()))?;
    Ok((doc, items))
}

// ---- reports and the command line ----

fn write_report(
    path: Option<&str>,
    rows: &[(&str, Value)],
    results: &[Value],
    found: &Findings,
) -> Outcome<()> {
    let Some(path) = path else { return Ok(()) };
    let mut report = dict! {"schema" => REPORT_SCHEMA};
    if let Some(report) = report.as_dict_mut() {
        for (key, value) in rows {
            report.insert(*key, value);
        }
        report.insert("items", results.to_vec());
        let found: Vec<_> = found.iter().map(Finding::as_dict).collect();
        report.insert("findings", found);
    }
    write_json(path, &report)
}

fn write_json(path: &str, data: &Value) -> Outcome<()> {
    write_atomic(Path::new(path), &data.json().pretty(2, false, true))
        .map_err(|e| format!("{path}: {e}").into())
}

fn finish(results: &[Value], found: &Findings, report: Option<&str>) -> Outcome<i32> {
    let ok = found.is_empty();
    write_report(report, &[("ok", ok.into())], results, found)?;
    let count = |status: &str| {
        results
            .iter()
            .filter(|r| r["status"].text() == status)
            .count()
    };
    for finding in found {
        println!("FINDING {finding}");
    }
    for row in results
        .iter()
        .filter(|r| r["status"].text() == "not-applicable")
    {
        println!("NOT-APPLICABLE {}: {}", row["id"], row["detail"]);
    }
    println!(
        "probe: {} pass, {} not applicable, {} fail, {} skipped, {} findings -> {}",
        count("pass"),
        count("not-applicable"),
        count("fail"),
        count("skipped"),
        found.len(),
        if ok { "CONFORMING" } else { "NON-CONFORMING" }
    );
    Ok(i32::from(!ok))
}

/// Nothing was observed, so nothing passes.
fn unreachable(items: &[Value], why: &str, host: &Value, report: Option<&str>) -> Outcome<i32> {
    let results: Vec<_> = items
        .iter()
        .map(|item| {
            dict! {"id" => &item["id"], "kind" => &item["kind"], "status" => "fail", "detail" => "guest unreachable"}
        })
        .collect();
    let mut found = spec_deny_findings(items);
    add(&mut found, "probe.unreachable", cut(why, 300));
    host_findings(host, &mut found);
    let state = [("ok", false.into()), ("reachable", false.into())];
    write_report(report, &state, &results, &found)?;
    for finding in &found {
        println!("FINDING {finding}");
    }
    let why = cut(why, 200);
    println!("probe: guest UNREACHABLE -> NON-CONFORMING (fail closed): {why}");
    Ok(2)
}

const USAGE: &str = "\
usage: probe.py [-h] [--root ROOT] request  [--spec JSON | --fixture]
       probe.py [-h] [--root ROOT] evaluate [--spec JSON | --fixture]
                --recorded JSON [--host JSON] [--report JSON]
       probe.py [-h] [--root ROOT] run      [--spec JSON | --fixture]
                [--endpoint URL | --address IP | --domain NAME]
                [--auth-from-answer-file XML] [--host-from-ssot] [--port N ...]
                [--shm PATH] [--shm-size BYTES] [--save JSON] [--report JSON]";
const HELP: &str = "\
MiOS-Xbox in-guest conformance probe. Exit 0 = conforming, 1 = findings,
2 = unreachable (fail closed), usage or spec error.

  request               print the request the guest receives (no secrets)
  evaluate              judge a recorded answer (the default with --recorded)
  run                   ask the guest over WinRM (the default)

options:
  -h, --help            show this help message and exit
  --root ROOT           the MiOS tree component hashes are taken from
  --spec JSON           a rendered xbox-spec.json (default: render the layered
                        SSOT in memory)
  --fixture             the recorded TEST fixture spec (offline tests only)
  --recorded JSON       the guest's recorded answer
  --host JSON           recorded host checks
  --endpoint URL        WinRM URL (default:
                        http://<address>:<[windows.xbox.probe].winrm_port>/wsman)
  --address IP          guest IPv4 address
  --domain NAME         libvirt domain (default: [windows.xbox.vm].name)
  --auth-from-answer-file XML
                        explicit opt-in: authenticate with the first
                        Administrators account of this answer file (a guest
                        installed from another answer file)
  --host-from-ssot      host checks from [vm.looking_glass] and
                        [windows.xbox.vm].name
  --port N              a host port that must accept connections; repeatable
  --shm PATH            a host shared-memory file that must exist
  --shm-size BYTES      its size
  --save JSON           keep the guest's answer
  --report JSON         write the results and findings";

#[derive(Debug, Default)]
struct Args<'a> {
    command: &'a str,
    root: Option<&'a str>,
    fixture: bool,
    host_from_ssot: bool,
    /// The options that take a value, in the order given.
    values: Vec<(&'a str, &'a str)>,
    ports: Vec<i64>,
    shm_size: Option<i64>,
}

impl<'a> Args<'a> {
    fn get(&self, name: &str) -> Option<&'a str> {
        let given = self.values.iter().rev().find(|row| row.0 == name);
        given.map(|row| row.1).filter(|value| !value.is_empty())
    }
    fn parse(args: &'a [String]) -> Result<Self, String> {
        const COMMANDS: [&str; 3] = ["request", "evaluate", "run"];
        let mut out = Args::default();
        if !args.iter().any(|arg| COMMANDS.contains(&arg.as_str())) {
            let recorded = args.iter().any(|arg| arg.starts_with("--recorded"));
            out.command = if recorded { "evaluate" } else { "run" };
        }
        let mut rest = args.iter().map(String::as_str).peekable();
        while let Some(arg) = rest.next() {
            let (name, given) = match arg.split_once('=') {
                Some((name, value)) if name.starts_with("--") => (name, Some(value)),
                _ => (arg, None),
            };
            let takes_value = match (out.command, name) {
                ("", command) if COMMANDS.contains(&command) => {
                    out.command = command;
                    continue;
                }
                ("", "--root") => true,
                ("", _) => return Err(format!("unrecognized arguments: {arg}")),
                (_, "--fixture") | ("run", "--host-from-ssot") => false,
                (_, "--spec")
                | ("evaluate" | "run", "--report")
                | ("evaluate", "--recorded" | "--host")
                | (
                    "run",
                    "--endpoint"
                    | "--address"
                    | "--domain"
                    | "--auth-from-answer-file"
                    | "--port"
                    | "--shm"
                    | "--shm-size"
                    | "--save",
                ) => true,
                _ => return Err(format!("unrecognized arguments: {arg}")),
            };
            if !takes_value {
                if given.is_some() {
                    return Err(format!("argument {name}: ignored explicit argument"));
                }
                out.fixture |= name == "--fixture";
                out.host_from_ssot |= name == "--host-from-ssot";
                continue;
            }
            let value = given
                .or_else(|| rest.next_if(|next| !next.starts_with('-')))
                .ok_or_else(|| format!("argument {name}: expected one argument"))?;
            let number = || {
                let parsed = value.parse::<i64>();
                parsed.map_err(|_| format!("argument {name}: invalid int value: {}", repr(value)))
            };
            match name {
                "--root" => out.root = Some(value),
                "--port" => out.ports.push(number()?),
                "--shm-size" => out.shm_size = Some(number()?),
                _ => out.values.push((name, value)),
            }
        }
        if out.fixture && out.values.iter().any(|row| row.0 == "--spec") {
            return Err("argument --fixture: not allowed with argument --spec".into());
        }
        if out.command == "evaluate" && !out.values.iter().any(|row| row.0 == "--recorded") {
            return Err("the following arguments are required: --recorded".into());
        }
        Ok(out)
    }
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{USAGE}\n\n{HELP}");
        return 0;
    }
    let args = match Args::parse(args) {
        Ok(args) => args,
        Err(why) => {
            eprintln!("{USAGE}\nprobe.py: error: {why}");
            return 2;
        }
    };
    act(&args).unwrap_or_else(|e| {
        let kind = if e.is::<SpecError>() {
            "spec error: "
        } else {
            ""
        };
        eprintln!("probe: {kind}{e}");
        2
    })
}

fn act(args: &Args) -> Outcome<i32> {
    let root = args.root.map_or_else(base::tree, PathBuf::from);
    let (doc, items) = if args.fixture {
        fixture(&root)?
    } else {
        let doc = args.get("--spec").map_or_else(default_spec, load_spec)?;
        let items = items_from_spec(&doc, Some(&root))?;
        (doc, items)
    };
    let read = |path: &str| -> Outcome<Value> {
        let text = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
        Value::parse_json(&text).map_err(|e| format!("{path}: {e}").into())
    };
    match args.command {
        "request" => {
            println!("{}", build_request(&items)?.json().pretty(2, false, true));
            Ok(0)
        }
        "evaluate" => {
            let answer = read(args.get("--recorded").unwrap_or_default())?;
            let host = args.get("--host").map_or(Ok(Value::Null), read)?;
            let (results, found) = evaluate(&items, &answer, &host)?;
            finish(&results, &found, args.get("--report"))
        }
        _ => run(args, &doc, &items),
    }
}

/// The VM of [windows.xbox.vm], then the ports, shared memory, its size and the libvirt connection of
/// [vm.looking_glass]; what `args` names wins.
fn ssot_host<'a>(
    args: &Args<'a>,
    doc: &'a Value,
    merged: &'a Value,
) -> (
    Option<&'a str>,
    Vec<i64>,
    Option<&'a str>,
    Option<i64>,
    &'a str,
) {
    let glass = merged.at("vm.looking_glass").unwrap_or(&Value::Null);
    let number = |key: &str| glass[key].as_int().filter(|n| *n != 0);
    let ports = match &args.ports[..] {
        [] => number("spice_port").into_iter().collect(),
        ports => ports.to_vec(),
    };
    let size = args.shm_size.filter(|size| *size != 0);
    (
        args.get("--domain").or(doc["spec"]["vm"]["name"].as_str()),
        ports,
        glass["shm_path"].as_str().filter(|path| !path.is_empty()),
        size.or_else(|| number("shm_size_mb").map(|mb| mb.saturating_mul(1 << 20))),
        glass["connect"].as_str().unwrap_or(CONNECT),
    )
}

fn run(args: &Args, doc: &Value, items: &[Value]) -> Outcome<i32> {
    let report = args.get("--report");
    let settings = probe_settings(doc)?;
    let address = args.get("--address");
    let named = doc["spec"]["vm"]["name"].as_str();
    let direct = args.get("--endpoint").is_some() || address.is_some();
    let domain = args.get("--domain").or(named.filter(|_| !direct));
    let shm = args.get("--shm");
    let host = if args.host_from_ssot {
        let merged = base::load_merged(None)?;
        let (domain, ports, own_shm, size, connect) = ssot_host(args, doc, &merged);
        let shm = shm.or(own_shm);
        host_checks(domain, &ports, shm, size, connect, &command)
    } else if !args.ports.is_empty() || shm.is_some() {
        host_checks(domain, &args.ports, shm, args.shm_size, CONNECT, &command)
    } else {
        Value::Null
    };
    let endpoint = match args.get("--endpoint") {
        Some(endpoint) => endpoint.to_owned(),
        None => {
            let leased = match (address, domain) {
                (None, Some(domain)) => leased_address(domain)?,
                _ => None,
            };
            let Some(address) = address.or(leased.as_deref()) else {
                let why = format!("no IPv4 address for domain {}", Value::from(domain));
                return unreachable(items, &why, &host, report);
            };
            format!("http://{address}:{}/wsman", settings.winrm_port)
        }
    };
    let url = Regex::new(r"^http(s?)://([^/:]+)(?::([0-9]+))?/")?;
    let Some(url) = url.captures(&endpoint) else {
        return Ok(refuse(format!("bad WinRM endpoint {}", repr(&endpoint)))?);
    };
    let port = match url.get(3) {
        Some(port) => port.as_str().parse()?,
        None if url[1].is_empty() => 80,
        None => 443,
    };
    if !tcp_open(&url[2], port, settings.connect_timeout) {
        let why = format!("nothing answers on {}:{port} (WinRM)", &url[2]);
        return unreachable(items, &why, &host, report);
    }
    let (user, password) = credentials(doc, args.get("--auth-from-answer-file"))?;
    let request = build_request(items)?;
    let (operation, read) = (settings.operation_timeout_s, settings.read_timeout_s);
    let transport = &settings.transport;
    let answer = Session::new(&endpoint, &user, &password, transport, operation, read)
        .map_err(|e| format!("{:?}: {e}", e.kind).into())
        .and_then(|session| run_guest(&session, &request));
    let answer = match answer {
        Ok(answer) => answer,
        Err(e) => {
            let why = cut(&e.to_string().replace(&password, "<redacted>"), 200);
            let why = format!("WinRM {endpoint} as {user}: {why}");
            return unreachable(items, &why, &host, report);
        }
    };
    if let Some(path) = args.get("--save") {
        write_json(path, &answer)?;
    }
    let (results, found) = evaluate(items, &answer, &host)?;
    finish(&results, &found, report)
}

#[cfg(test)]
mod tests {
    use super::super::{
        items,
        setup_script::render_setup_script,
        spec::guest_projection,
        testing::{
            assert_parses, at_mut, fixture_root, fixture_spec, ids, live, program, put_json,
            recorded, repo, set, Case,
        },
        winrm::{self, Kind, Reply},
    };
    use super::*;
    use std::{cell::RefCell, collections::BTreeSet};

    #[test]
    fn recorded_guests_are_told_apart() {
        let (_, items) = fixture(&repo()).unwrap();
        let (results, found) = evaluate(&items, &recorded("conforming"), &Value::Null).unwrap();
        assert_eq!((results.len(), ids(&found)), (234, vec![]));
        let host = dict! {"port-1" => dict! {"ok" => false}, "shm" => dict! {"ok" => true}};
        let legacy = recorded("legacy");
        let known: BTreeSet<_> = legacy["observations"].as_dict().unwrap().keys().collect();
        let own: BTreeSet<_> = items.iter().map(|item| item["id"].text()).collect();
        assert_eq!(known, own);
        let (results, found) = evaluate(&items, &legacy, &host).unwrap();
        let failed = results.iter().filter(|row| row["status"].text() == "fail");
        assert_eq!((failed.count(), found.len()), (108, 113));
        for id in [
            "off-spec:reg.preferences.taskbar_align",
            "deny.TaskbarAl=0",
            "deny.SearchboxTaskbarMode=1",
            "missing:guest_tools.qemu_ga",
            "missing:guest_tools.spice_vdagent",
            "missing:drivers.virtio_win.viostor",
            "missing:components.mios-wallpaperd",
            "missing:store_hydrate.Microsoft.GamingServices",
            "users.missing:users.desktop",
            "users.rid500-enabled",
            "missing:gpu.post_setup",
            "off-spec:start.start2_bin",
            "host.port-1",
        ] {
            assert!(ids(&found).contains(&id), "{id}");
        }
        let line = "off-spec:users.computer_name: computer name 'MIOS-XBOX', spec 'MIOS-XBOX-FIX'";
        assert!(found.iter().any(|finding| finding.to_string() == line));
        for bad in [Value::dict(), dict! {"schema" => "other"}] {
            assert!(evaluate(&items, &bad, &Value::Null).is_err());
        }

        let dir = tempfile::tempdir().unwrap();
        let doc = fixture_spec();
        let password = doc["users"]["desktop"]["password"].text();
        let tree = fixture_root(dir.path(), &doc);
        let spec = put_json(dir.path(), "spec.json", &doc);
        let report = dir.path().join("report.json");
        for (name, code) in [("conforming", 0), ("legacy", 1)] {
            let answer = put_json(dir.path(), "answer.json", &recorded(name));
            let [tree, spec, answer, report] =
                [&tree, &spec, &answer, &report].map(|path| path.to_str().unwrap());
            let args = [
                "--root",
                tree,
                "evaluate",
                "--spec",
                spec,
                "--recorded",
                answer,
                "--report",
                report,
            ];
            let test = "xbox::probe::tests::recorded_guests_are_told_apart";
            let (got, said) = program(test, main, &args);
            assert_eq!(got, code, "{said}");
            assert!(said.contains(" findings -> ") && !said.contains(password));
            let report = fs::read_to_string(report).unwrap();
            assert!(report.contains("\"ok\"") && !report.contains(password));
        }
    }

    /// Change one thing a conforming guest said, and only that is found.
    #[test]
    fn each_deviation_of_a_guest_is_named() {
        let (doc, items) = fixture(&repo()).unwrap();
        let sha = |text: &str| format!("{:?}", format!("{:x}", Sha256::digest(text)));
        let own = sha(doc["users"]["desktop"]["password"].text());
        let other = sha("not-the-ssot-value");
        let fse = "reg.xbox.feature_overrides.xbox_fse_";
        let fse = items
            .iter()
            .map(|item| item["id"].text())
            .find(|id| id.starts_with(fse));
        let fse = fse.unwrap();
        let fse_missing = format!("missing:{fse}");
        let zeros = format!(r#"{{"present": true, "sha256": "{}"}}"#, "0".repeat(64));
        let no_gpu = r#"{"schema": 1, "status": "no-gpu", "devices": [], "skipped": []}"#;
        let virtual_display = recorded("conforming")["display"].rows()[1]
            .json()
            .dumps(false, true);
        let virtual_display = format!("[{virtual_display}]");
        // An item ("" for the answer itself), a path in it ("" for all of it) and the new value.
        type Change<'a> = (&'a str, &'a str, &'a str);
        const GPU: &str = "gpu.post_setup";
        let cases: &[(&[Change], &str)] = &[
            (
                &[(
                    "reg.preferences.taskbar_align",
                    "",
                    r#"{"present": true, "type": "dword", "value": 0}"#,
                )],
                "off-spec:reg.preferences.taskbar_align deny.TaskbarAl=0",
            ),
            (&[(fse, "", r#"{"present": false}"#)], &fse_missing),
            (
                &[(
                    "features.Microsoft-Hyper-V-All",
                    "",
                    r#"{"state": "Enabled"}"#,
                )],
                "off-spec:features.Microsoft-Hyper-V-All",
            ),
            (
                &[
                    (
                        "features.VirtualMachinePlatform",
                        "",
                        r#"{"state": "Disabled"}"#,
                    ),
                    ("", "nested_virt", "true"),
                ],
                "missing:features.VirtualMachinePlatform",
            ),
            (
                &[(
                    "guest_tools.qemu_ga",
                    "",
                    r#"{"service": {"present": true, "status": "Stopped"}}"#,
                )],
                "guest_tools.not-running:guest_tools.qemu_ga",
            ),
            (
                &[("components.Set-MiOSWallpaper", "", &zeros)],
                "off-spec:components.Set-MiOSWallpaper",
            ),
            (
                &[(
                    "gpu.script",
                    "",
                    r#"{"present": true, "task": {"present": false}}"#,
                )],
                "off-spec:gpu.script missing:gpu.script.task",
            ),
            (
                &[("", "autologon.default_user", r#""user""#)],
                "users.autologon",
            ),
            (
                &[("", "autologon.password_sha256", &other)],
                "users.password:users.desktop",
            ),
            (&[("", "autologon.password_sha256", &own)], ""),
            (
                &[("", "autologon.logon_count", "1")],
                "users.autologon-persistent",
            ),
            (
                &[
                    (GPU, "record.status", r#""failed""#),
                    (GPU, "record.devices.0.status", r#""failed""#),
                ],
                "gpu.step-failed gpu.not-installed",
            ),
            (
                &[(
                    GPU,
                    "record.devices.0.installed_driver_version",
                    r#""31.0.15.1111""#,
                )],
                "gpu.driver-mismatch",
            ),
            (
                &[("", "display", &virtual_display), (GPU, "record", no_gpu)],
                "",
            ),
            (
                &[("", "display", &virtual_display)],
                "gpu.unexpected-install gpu.unexpected-install",
            ),
            (
                &[(GPU, "record", no_gpu)],
                "gpu.not-installed gpu.not-installed",
            ),
            (
                &[("", "branch", r#""fixture_unknown_release""#)],
                "start.family-mismatch",
            ),
            (
                &[(
                    "drivers.virtio_win.netkvm",
                    "",
                    r#"{"error": "Get-WindowsDriver failed"}"#,
                )],
                "probe.error:drivers.virtio_win.netkvm",
            ),
            (
                &[("users.rid500", "", "null")],
                "probe.no-observation:users.rid500",
            ),
        ];
        for (changes, want) in cases {
            let mut answer = recorded("conforming");
            for (item, path, value) in *changes {
                let value = Value::parse_json(value).unwrap();
                let mut node = &mut answer;
                if !item.is_empty() {
                    let rows = at_mut(node, "observations").as_dict_mut().unwrap();
                    node = rows.get_mut(item).unwrap();
                }
                match path.is_empty() {
                    true => *node = value,
                    false => set(node, path, value),
                }
            }
            let (_, found) = evaluate(&items, &answer, &Value::Null).unwrap();
            assert_eq!(ids(&found).join(" "), *want, "{changes:?}");
        }
    }

    #[test]
    fn the_host_answers_for_the_agent_the_ports_and_the_shared_memory() {
        let dir = tempfile::tempdir().unwrap();
        let shm = dir.path().join("shm");
        fs::File::create(&shm).unwrap().set_len(128 << 20).unwrap();
        let [open, closed] = [(); 2].map(|()| std::net::TcpListener::bind("127.0.0.1:0").unwrap());
        let [up, down] = [&open, &closed].map(|port| i64::from(port.local_addr().unwrap().port()));
        drop(closed);
        let (_, items) = fixture(&repo()).unwrap();
        let judge = |ports: &[i64], size: i64, reply: (i32, &str)| {
            let run = |argv: &[&str], _: u64| {
                let ping = r#"{"execute":"guest-ping"}"#;
                let want = ["virsh", "-c", CONNECT, "qemu-agent-command", "vm", ping];
                assert_eq!(argv, want);
                (reply.0, reply.1.to_owned(), String::new())
            };
            let host = host_checks(Some("vm"), ports, shm.to_str(), Some(size), CONNECT, &run);
            let (_, found) = evaluate(&items, &recorded("conforming"), &host).unwrap();
            (host.as_dict().unwrap().len(), ids(&found).join(" "))
        };
        assert_eq!(
            judge(&[up, down], 128 << 20, (0, r#"{"return":{}}"#)),
            (4, format!("host.port-{down}"))
        );
        let silent = (1, "error: Guest agent is not responding");
        assert_eq!(
            judge(&[], 64 << 20, silent),
            (2, "host.guest-ping host.shm".into())
        );
    }

    #[test]
    fn the_guest_script_answers_every_item_and_only_reads() {
        let path = repo().join(GUEST_SCRIPT);
        let text = fs::read_to_string(&path).unwrap();
        for (kind, _) in items::KINDS.iter().filter(|kind| kind.0 != "file_hash") {
            assert!(text.contains(&format!("'{kind}'")), "no branch for {kind}");
        }
        let code = text
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'));
        let code: Vec<_> = code.collect();
        for writes in [
            "Set-ItemProperty",
            "New-ItemProperty",
            "Remove-Item",
            "New-Item ",
            "Set-Content",
            "Add-Content",
            "Enable-WindowsOptionalFeature",
            "Disable-WindowsOptionalFeature",
            "Set-Service",
            "Start-Service",
            "Stop-Service",
            "Restart-",
            "reg.exe add",
            "reg.exe delete",
            "reg add",
            "reg delete",
            "Set-LocalUser",
            "Enable-LocalUser",
            "Disable-LocalUser",
            "Register-ScheduledTask",
            "Out-File",
        ] {
            let found = code.iter().find(|line| line.contains(writes));
            assert_eq!(found, None, "{writes}");
        }
        // Of the AutoLogon password only the hash leaves the guest.
        assert!(text.contains("password_sha256") && text.contains("$dp = $null"));
        let leaked = Regex::new(r"default_password\s*=\s*\$dp\b").unwrap();
        assert!(!leaked.is_match(&text));
        assert_parses(&path);
    }

    #[test]
    fn a_malformed_answer_never_conforms() {
        let (_, items) = fixture(&repo()).unwrap();
        let judge = |key: &str, value: Value| {
            let mut answer = recorded("conforming");
            answer.as_dict_mut().unwrap().insert(key, value);
            let (_, found) = evaluate(&items, &answer, &Value::Null).unwrap();
            ids(&found).join(" ")
        };
        assert_eq!(judge("errors", "lost".into()), "probe.error");
        assert!(judge("display", dict! {"a" => 1}).contains("probe.error"));
        let mut seen = recorded("conforming")["observations"].clone();
        let rows = seen.as_dict_mut().unwrap();
        rows.insert("users.rid500", "x");
        assert_eq!(judge("observations", seen), "probe.error:users.rid500");
        let host = Value::from(vec!["x"]);
        assert!(evaluate(&items, &recorded("conforming"), &host).is_err());
    }

    #[test]
    fn a_device_that_is_absent_waives_its_tools_and_an_unknown_one_does_not() {
        let item = dict! {"id" => "lg", "kind" => "looking_glass", "device" => "IVSHMEM", "device_pci" => vec!["1af4:1110"], "task" => "T"};
        let judge = |pci: Value, idd: bool| {
            let answer = dict! {"schema" => PROBE_SCHEMA, "pci_present" => pci, "observations" => dict! {"lg" => dict! {"idd" => idd}}};
            let items = std::slice::from_ref(&item);
            let (rows, found) = evaluate(items, &answer, &Value::Null).unwrap();
            (rows[0]["status"].text().to_owned(), ids(&found).join(" "))
        };
        let other = Value::from(vec!["8086:1234"]);
        assert_eq!(judge(other.clone(), false).0, "not-applicable");
        assert_eq!(judge(other, true).1, "looking_glass.idd-without-ivshmem");
        let here = vec!["1AF4:1110"].into();
        assert_eq!(judge(here, true).1, "missing:lg.task");
        let unknown = "probe.device-unknown:lg missing:lg missing:lg.task";
        assert_eq!(judge(Value::Null, false).1, unknown);
    }

    #[test]
    fn only_a_password_the_settings_name_must_still_be_there() {
        for (one_off, want) in [(true, ""), (false, "users.password:users.desktop")] {
            let item = dict! {
                "id" => "users.desktop", "kind" => "user", "role" => "desktop", "name" => "kabu", "autologon" => true,
                "groups" => Vec::<Value>::new(), "password_sha256" => "built", "one_off" => one_off,
            };
            let user =
                dict! {"present" => true, "enabled" => true, "groups" => Vec::<Value>::new()};
            let logon = dict! {"auto_admin_logon" => "1", "default_user" => "kabu", "password_sha256" => "joined"};
            let answer = dict! {"schema" => PROBE_SCHEMA, "observations" => dict! {"users.desktop" => user}, "autologon" => logon};
            let (_, found) = evaluate(&[item], &answer, &Value::Null).unwrap();
            assert_eq!(ids(&found).join(" "), want);
        }
    }

    #[test]
    fn credentials_are_the_admins_and_never_leave_in_a_request() {
        let user = |name: &str| dict! {"name" => name, "password" => "secret", "one_off" => true};
        let users = dict! {"desktop" => user("user"), "admin" => user("admin")};
        let mut doc = dict! {"users" => users};
        let admin = ("admin".to_owned(), "secret".to_owned());
        assert_eq!(credentials(&doc, None), Ok(admin));
        let desktop = |row| dict! {"users" => dict! {"desktop" => row}};
        assert_eq!(credentials(&desktop(user("user")), None).unwrap().0, "user");
        let why = credentials(&desktop(dict! {"name" => "user"}), None).unwrap_err();
        assert!(why.0.contains("no SSOT credentials"));
        doc.as_dict_mut().unwrap().insert("in_memory", true);
        let why = credentials(&doc, None).unwrap_err().0;
        assert!(why.contains("one-off") && !why.contains("secret"));
        let guest = guest_projection(&doc);
        assert!(credentials(&guest, None).is_err());
        let (doc, items) = fixture(&repo()).unwrap();
        let password = doc["users"]["desktop"]["password"].text();
        let own = ("mios-fixture".to_owned(), password.to_owned());
        assert_eq!(credentials(&doc, None), Ok(own));
        let mut empty = doc.clone();
        set(&mut empty, "users.desktop.password", "");
        assert!(credentials(&empty, None).is_err());
        let request = build_request(&items).unwrap();
        assert_eq!(request["schema"].text(), "mios-xbox-probe-request/1");
        assert_eq!(request["desktop_user"].text(), "mios-fixture");
        let request = request.json().dumps(false, true);
        assert!(!request.contains(password) && !request.contains("sha256"));
        assert!(!request.contains("\"value\""));
    }

    #[test]
    fn settings_have_no_fallback() {
        let doc = |read: i64, transport: &str| {
            dict! {"spec" => dict! {"probe" => dict! {
            "winrm_port" => 5985, "transport" => transport, "operation_timeout_s" => 120,
            "read_timeout_s" => read, "connect_timeout_s" => 5}}}
        };
        let settings = probe_settings(&doc(180, "ntlm")).unwrap();
        assert_eq!(settings.connect_timeout, Duration::from_secs(5));
        let (merged, live) = live();
        let own = probe_settings(&live).unwrap();
        assert_eq!((own.winrm_port, &*own.transport), (5985, "ntlm"));
        assert!(own.read_timeout_s > own.operation_timeout_s);
        let args = Args::default();
        let (domain, ports, ..) = ssot_host(&args, &live, &merged);
        assert!(!ports.is_empty() && ports.iter().all(|port| *port > 0));
        assert_eq!(domain, live["spec"]["vm"]["name"].as_str());
        assert!(domain.is_some());
        let why = |doc| probe_settings(&doc).unwrap_err().0;
        assert_eq!(why(doc(180, "")), "windows.xbox.probe.transport missing");
        assert_eq!(why(Value::dict()), "windows.xbox.probe.winrm_port missing");
        let host = host_checks(None, &[], Some("/nonexistent/shm"), None, CONNECT, &command);
        let detail = host["shm"]["detail"].text();
        assert_eq!(detail, "/nonexistent/shm: No such file or directory");
        assert!(why(doc(120, "ntlm")).ends_with("must exceed operation_timeout_s"));
    }

    struct Guest {
        ran: RefCell<Vec<String>>,
        answer: winrm::Result<Reply>,
    }
    impl PowerShell for Guest {
        fn run_ps(&self, script: &str) -> winrm::Result<Reply> {
            self.ran.borrow_mut().push(script.to_owned());
            if script.contains("RequestB64") {
                return self.answer.clone();
            }
            Ok(Reply::default())
        }
        fn run_ps_input(&self, _: &str, _: &str) -> winrm::Result<Reply> {
            unreachable!()
        }
    }

    #[test]
    fn the_guest_gets_the_script_in_pieces_and_its_last_json_line_counts() {
        let request = dict! {"schema" => "s", "n" => "é"};
        let (staging, run) = guest_commands("\"é\"\r\n", &request, "0a1b");
        const AT: &str = "(Join-Path $env:TEMP 'mios-xbox-probe-0a1b.b64')";
        const ADD: &str = "Add-Content -NoNewline -Encoding ascii -Path";
        assert_eq!(
            staging,
            [
                format!("$ErrorActionPreference='Stop'; Set-Content -NoNewline -Encoding ascii -Path {AT} -Value ''"),
                format!("{ADD} {AT} -Value 'IsOpIgo='"),
                format!("{ADD} ({AT} + '.req') -Value 'eyJzY2hlbWEiOiAicyIsICJuIjogIlx1MDBlOSJ9'"),
            ]
        );
        assert!(run.starts_with(&format!("$f = {AT}; try {{ $s = [Text")));

        env::set_var("MIOS_ROOT", repo());
        let guest = |answer| Guest {
            ran: RefCell::default(),
            answer,
        };
        let say = |code, out: &str| Reply {
            status_code: code,
            std_out: out.into(),
            std_err: b"no".to_vec(),
        };
        let good = guest(Ok(say(0, "{old}\r\nnoise\r\n{\"a\": 1}\r\n")));
        assert_eq!(run_guest(&good, &request).unwrap(), dict! {"a" => 1});
        let ran = good.ran.borrow();
        assert!(ran.len() > 3 && ran.iter().all(|command| command.len() < 8000));
        assert!(ran.last().unwrap().contains("Remove-Item"));
        let piece = Regex::new(r"\.b64'\) -Value '([^']*)'").unwrap();
        let sent = ran.iter().filter_map(|command| piece.captures(command));
        let sent: String = sent.map(|piece| piece[1].to_owned()).collect();
        let script = fs::read_to_string(repo().join(GUEST_SCRIPT)).unwrap();
        let sent = String::from_utf8(STANDARD.decode(sent).unwrap()).unwrap();
        assert_eq!(sent, script.replace("\r\n", "\n"));
        let why = |answer| run_guest(&guest(answer), &request).unwrap_err().to_string();
        assert_eq!(why(Ok(say(3, ""))), "probe failed rc=3: no");
        assert_eq!(why(Ok(say(0, "x"))), "the guest printed no JSON answer");
        let lost = winrm::Error::new(Kind::ReadTimeout, "late");
        assert_eq!(why(Err(lost)), "ReadTimeout: late");
    }

    #[test]
    fn an_unreachable_guest_passes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let report = dir.path().join("report.json");
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/wsman", closed.local_addr().unwrap());
        drop(closed);
        let root = repo();
        let args = [
            "--fixture",
            "--endpoint",
            &endpoint,
            "--report",
            report.to_str().unwrap(),
        ];
        let args = args.map(str::to_owned);
        let mut args = Args::parse(&args).unwrap();
        args.root = root.to_str();
        assert_eq!((args.command, act(&args).unwrap()), ("run", 2));
        let report = Value::parse_json(&fs::read_to_string(report).unwrap()).unwrap();
        assert_eq!(
            [&report["reachable"], &report["ok"]],
            [&Value::Bool(false); 2]
        );
        assert!(report["items"]
            .rows()
            .iter()
            .all(|row| row["status"].text() == "fail"));
        let refused = |line: &str| {
            let args: Vec<_> = line.split(' ').map(str::to_owned).collect();
            Args::parse(&args).unwrap_err()
        };
        assert_eq!(
            refused("evaluate --port 1 --recorded x"),
            "unrecognized arguments: --port"
        );
        assert_eq!(
            refused("run --port x"),
            "argument --port: invalid int value: 'x'"
        );
        assert!(refused("evaluate").ends_with("required: --recorded"));
    }

    #[test]
    fn guest_tools_are_judged_by_the_devices_the_guest_lists() {
        let case = Case::live_payload();
        let guest = |item: &Value| ["guest_tool", "looking_glass"].contains(&item["kind"].text());
        let items: Vec<_> = case
            .items
            .iter()
            .filter(|item| guest(item))
            .cloned()
            .collect();
        let services = items
            .iter()
            .filter(|item| item["install"] != Value::Bool(false));
        let services: Vec<_> = services.map(|item| item["service"].text()).collect();
        const METAL: &[&str] = &[
            "10DE:2489",
            "1022:1480",
            "1022:1481",
            "8086:1539",
            "1987:5021",
        ];
        const VM: &[&str] = &[
            "1AF4:1000",
            "1AF4:1003",
            "1AF4:1041",
            "1AF4:105A",
            "1AF4:1110",
            "1B36:0001",
            "10DE:2489",
        ];
        let no_shm: Vec<_> = VM.iter().copied().filter(|id| *id != "1AF4:1110").collect();
        /// What the guest answers: its PCI functions, running and stopped services, and the display server's state.
        #[derive(Clone, Copy)]
        struct Seen<'a> {
            pci: Option<&'a [&'a str]>,
            running: &'a [&'a str],
            stopped: &'a str,
            idd: bool,
            task: Option<&'a str>,
            old: &'a [&'a str],
            host: bool,
        }
        let judge = |items: &[Value], seen: Seen| {
            let service = |name: &str| {
                let state = match name {
                    name if name == seen.stopped => "Stopped",
                    name if seen.running.contains(&name) => "Running",
                    _ => return dict! {"present" => false},
                };
                dict! {"present" => true, "status" => state, "start" => "Automatic"}
            };
            let rows = items.iter().map(|item| {
                let row = match (item["kind"].text(), item["service"].text()) {
                    ("guest_tool", "") => Value::dict(),
                    ("guest_tool", name) => dict! {"service" => service(name)},
                    _ => dict! {
                        "idd" => seen.idd, "legacy_tasks" => seen.old.to_vec(),
                        "task" => dict! {"present" => seen.task.is_some(), "state" => seen.task},
                        "host_service" => dict! {"present" => seen.host, "status" => "Stopped", "start" => "Automatic"},
                    },
                };
                (item["id"].text(), row)
            });
            let mut answer =
                dict! {"schema" => PROBE_SCHEMA, "observations" => rows.collect::<Value>()};
            if let (Some(pci), Some(answer)) = (seen.pci, answer.as_dict_mut()) {
                answer.insert("pci_present", pci.to_vec());
            }
            let (rows, found) = evaluate(items, &answer, &Value::Null).unwrap();
            let status = |id: &str| {
                let row = rows.iter().find(|row| row["id"].text() == id);
                row.map_or("", |row| row["status"].text()).to_owned()
            };
            let state = [
                status("looking_glass.idd"),
                status("guest_tools.qemu_ga"),
                status("guest_tools.looking_glass_host"),
            ];
            (rows, state.join(" "), ids(&found).join(" "))
        };

        let metal = Seen {
            pci: Some(METAL),
            running: &[],
            stopped: "",
            idd: false,
            task: None,
            old: &[],
            host: false,
        };
        let vm = Seen {
            pci: Some(VM),
            running: &services,
            idd: true,
            task: Some("Ready"),
            ..metal
        };
        let (rows, _, found) = judge(&items, metal);
        assert_eq!(found, "");
        for row in rows {
            assert_eq!(row["status"].text(), "not-applicable", "{}", row["id"]);
            let why = row["detail"].text();
            let absent = why.contains(" device (PCI ") && why.contains(" absent");
            assert!(absent || why.contains("not installed by the SSOT"), "{why}");
        }
        let (idle, none) = ("missing:looking_glass.idd.task", "not-applicable");
        for (seen, state, want) in [
            // One display server: the driver, so the host service is not installed.
            (vm, "pass pass", ""),
            (
                Seen { idd: false, ..vm },
                "fail pass",
                "missing:looking_glass.idd",
            ),
            (Seen { task: None, ..vm }, "fail pass", idle),
            (
                Seen {
                    task: Some("Disabled"),
                    ..vm
                },
                "fail pass",
                idle,
            ),
            (
                Seen {
                    pci: Some(&no_shm),
                    task: None,
                    ..vm
                },
                "fail pass",
                "looking_glass.idd-without-ivshmem",
            ),
            (
                Seen {
                    task: Some("Ready"),
                    ..metal
                },
                "fail not-applicable",
                "looking_glass.mirror-without-ivshmem",
            ),
            (
                Seen {
                    running: &["QEMU-GA"],
                    ..metal
                },
                "not-applicable fail",
                "guest_tools.running-not-applicable:guest_tools.qemu_ga",
            ),
            (
                Seen {
                    old: &["\\MiOS display mirror"],
                    ..vm
                },
                "fail pass",
                "looking_glass.legacy-mirror-task",
            ),
            (
                Seen { host: true, ..vm },
                "fail pass",
                "looking_glass.two-servers",
            ),
            (
                Seen {
                    stopped: "QEMU-GA",
                    ..vm
                },
                "pass fail",
                "guest_tools.not-running:guest_tools.qemu_ga",
            ),
            (
                Seen { pci: None, ..vm },
                "fail pass",
                "probe.device-unknown:looking_glass.idd",
            ),
        ] {
            let (_, got, found) = judge(&items, seen);
            assert_eq!((got, found), (format!("{state} {none}"), want.into()));
        }
        // Without a list nothing is waived.
        let (_, _, found) = judge(&items, Seen { pci: None, ..metal });
        for id in [
            "missing:guest_tools.qemu_ga",
            "probe.device-unknown:looking_glass.idd",
            "missing:looking_glass.idd",
            idle,
        ] {
            assert!(found.split(' ').any(|have| have == id), "{id}: {found}");
        }

        // The settings can do without the mirror task.
        let mut doc = case.doc.clone();
        let display = doc.as_dict_mut().unwrap().get_mut("resolved");
        let display = display
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .get_mut("vm.display_ref");
        display
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .insert("mirror_displays", false);
        let stage = render_setup_script(&doc, &case.inputs, &case.root).unwrap();
        assert!(stage.contains("-MirrorDisplays 0"));
        let part = |items: Vec<Value>| -> Vec<Value> {
            let kept = items.into_iter();
            kept.filter(|item| item["kind"].text() == "looking_glass")
                .collect()
        };
        let free = part(items_from_spec(&doc, Some(&case.root)).unwrap());
        assert_eq!(free.len(), 1);
        assert_eq!(free[0]["mirror_required"], Value::Bool(false));
        assert_eq!(part(items.clone())[0]["mirror_required"], Value::Bool(true));
        for task in [None, Some("Disabled")] {
            let (_, state, found) = judge(&free, Seen { task, ..vm });
            assert_eq!((state.trim(), &*found), ("pass", ""));
        }
    }
}
