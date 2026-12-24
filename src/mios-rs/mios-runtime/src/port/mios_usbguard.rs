// AI-hint: Lists USB devices with their policy verdict, writes the USBGuard IPC access files of the owner account, and shares the owner's USBGuard approvals between their machines as lists signed with each SSH host key.
// AI-related: usr/lib/systemd/system/mios-usb-approvals.service, usr/lib/systemd/system/usbguard.service.d/10-mios-vendor-config.conf, src/mios-rs/mios-runtime/src/shared/mios_fleet_peers.rs, usr/share/mios/mios.toml
use crate::{
    shared::mios_fleet_peers::{eligible_peer, load_policy},
    support::{at, Json, Outcome},
};
use mios_resolver::{layers::resolve_tier_dirs, merge::deep_merge_table, ports::derive_ports};
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-usbguard", main)];

const RULES: &str = "/etc/usbguard/rules.conf";
const MOUNT_OPTIONS: &str = "/etc/udisks2/mount_options.conf";
const SECURITY_LOG: &str = "/var/log/mios/security_events.jsonl";
/// This machine's signed list, read by the others.
const APPROVALS: &str = "/var/lib/mios/usb-approvals/list.json";
const NAMESPACE: &str = "mios-usb-approvals";
const IPC_DIR: &str = "/etc/usbguard/IPCAccessControl.d";
const OWNER_ACL: &str = "Devices=list,modify,listen
Policy=list,modify
Parameters=list,modify
Exceptions=listen
";
const WHEEL_ACL: &str = "Devices=list,listen
Policy=list
Exceptions=listen
";
const COMMAND_LIMIT: Duration = Duration::from_secs(40);
const MAX_OUTPUT: u64 = 16 << 20;
/// Room for a thousand devices. Reading a hostile list of many megabytes would hold up the others.
const MAX_LIST: usize = 256 << 10;

const USAGE: &str = "usage: mios-usbguard [-h] [--status] [--evaluate] [--vendor VENDOR]
                     [--product PRODUCT] [--interfaces INTERFACES]
                     [--name NAME] [--rules-file RULES_FILE]
                     [--udisks-file UDISKS_FILE] [--json] [--sync-peers]
                     [--install-owner-ipc]";
const OPTIONS: &str = "
MiOS USB device policy and approvals

options:
  -h, --help                 show this help message and exit
  --status                   List connected USB devices and authorization status (default)
  --evaluate                 Evaluate arbitrary device against security policy
  --vendor VENDOR            Device Vendor ID in hex (e.g. 1050, 046d)
  --product PRODUCT          Device Product ID in hex
  --interfaces INTERFACES    Comma-separated interface classes in hex (e.g. 03,08)
  --name NAME                Device manufacturer or product description
  --rules-file RULES_FILE    Path to USBGuard rules.conf
  --udisks-file UDISKS_FILE  Path to udisks mount options
  --json                     Output results in JSON format
  --sync-peers               Share USB approvals with the owner's other machines
  --install-owner-ipc        Write account-scoped USBGuard IPC ACL files for the owner";

/// Rule to (when it was approved, the machine it was approved on; empty for this one).
type Approved = BTreeMap<String, (i64, String)>;
/// Device to when it was removed.
type Removed = BTreeMap<String, i64>;

// Unlike println!, a closed pipe does not stop a sync between changing the rules and noting it.
macro_rules! out { ($($line:tt)*) => {{ let _ = writeln!(io::stdout(), $($line)*); }} }
macro_rules! err { ($($line:tt)*) => {{ let _ = writeln!(io::stderr(), $($line)*); }} }

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.into(), value)).into())
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Verdict, rule and reason for a device; the first row that applies. `name` is its manufacturer and product.
fn policy(vendor: &str, interfaces: &[String], name: &str) -> [&'static str; 3] {
    let has = |class: &str| interfaces.iter().any(|i| i == class);
    let (vendor, name) = (vendor.to_lowercase(), name.to_lowercase());
    let made_by = |maker: &&str| name.contains(maker);
    let token = ["1050", "20a0"].contains(&vendor.as_str())
        || ["yubico", "nitrokey", "mios-usb"].iter().any(made_by);
    #[rustfmt::skip]
    let rows = [
        (has("09"), ["allow", "hub", "Authorized built-in or external USB hub"]),
        (token, ["allow", "security_token", "Authorized cryptographic hardware security token"]),
        (has("03") && has("08"), ["block", "badusb_compound", "Rejected compound HID+Storage device (BadUSB signature)"]),
        (has("03"), ["allow", "hid_input", "Authorized human interface device (keyboard/mouse)"]),
        (has("08"), ["allow", "mass_storage_readonly", "Allowed mass storage; subject to udisks2 read-only policy"]),
        (has("0b"), ["allow", "smartcard", "Authorized Smart Card security interface"]),
        // An Xbox controller is vendor-specific (ff), not HID. Never a blanket 045e or ff allow.
        (vendor == "045e" && has("ff"), ["block", "xbox_gip", "Xbox GIP controller requires an exact approved-device rule"]),
    ];
    let mut found = rows
        .into_iter()
        .filter_map(|(applies, row)| applies.then_some(row));
    let other = ["allow", "generic", "Allowed non-HID peripheral"];
    found.next().unwrap_or(other)
}

fn is_badusb(rule: &str) -> bool {
    rule == "badusb_compound"
}

fn policy_json([verdict, rule, reason]: [&str; 3]) -> Json {
    dict([
        ("verdict", text(verdict)),
        ("rule", text(rule)),
        ("reason", text(reason)),
        ("is_badusb", Json::Bool(is_badusb(rule))),
    ])
}

/// A sysfs USB entry with its verdict, as JSON and as a line. None when it is no device or cannot be read.
fn device(dir: &Path) -> Option<(Json, String)> {
    let read = |name: &str| match fs::read(dir.join(name)) {
        Ok(bytes) => Some(String::from_utf8_lossy(&bytes).trim().to_owned()),
        Err(e) if e.kind() == ErrorKind::NotFound => Some(String::new()),
        Err(_) => None,
    };
    let vendor = read("idVendor")?.to_lowercase();
    let product = read("idProduct")?.to_lowercase();
    if vendor.is_empty() || product.is_empty() {
        return None;
    }
    let (maker, name) = (read("manufacturer")?, read("product")?);
    let mut interfaces = Vec::new();
    // As in 1-7:1.0
    for interface in names(dir).iter().filter(|name| name.contains(':')) {
        interfaces.push(read(&format!("{interface}/bInterfaceClass"))?);
    }
    interfaces.retain(|class| !class.is_empty());
    let found @ [verdict, _, reason] = policy(&vendor, &interfaces, &format!("{maker} {name}"));
    let shown = verdict.to_uppercase();
    let line = format!("  - [{vendor}:{product}] {maker} {name} -> {shown} ({reason})");
    let device = dict([
        ("bus_id", text(&dir.file_name()?.to_string_lossy())),
        ("vendor_id", Json::Str(vendor)),
        ("product_id", Json::Str(product)),
        ("manufacturer", Json::Str(maker)),
        ("product", Json::Str(name)),
        ("serial", Json::Str(read("serial")?)),
        ("device_class", Json::Str(read("bDeviceClass")?)),
        ("interfaces", strings(interfaces)),
        ("policy", policy_json(found)),
    ]);
    Some((device, line))
}

fn strings(rows: Vec<String>) -> Json {
    Json::List(rows.into_iter().map(Json::Str).collect())
}

/// The sorted names in a directory; none when it is missing.
fn names(dir: &Path) -> BTreeSet<String> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    entries
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

/// Add an event to the log the database reads in. A log that cannot be written stops nothing.
fn log_event(log: &Path, event: &str, details: Json) {
    let record = dict([
        ("event_type", text(event)),
        ("subsystem", text("usbguard")),
        ("timestamp", Json::Float(now())),
        ("details", details),
    ]);
    if let Some(folder) = log.parent().filter(|folder| !folder.exists()) {
        let _ = fs::DirBuilder::new()
            .recursive(true)
            .mode(0o750)
            .create(folder);
    }
    if let Ok(mut file) = fs::OpenOptions::new().append(true).create(true).open(log) {
        let _ = file.write_all((record.dumps(false, true) + "\n").as_bytes());
    }
}

/// What a command printed. An exit status other than 0 is ErrorKind::Other.
///
/// A killed command can leave a child behind that still holds the pipe, so the reader is not waited for.
fn run(argv: &[&str], input: &str) -> io::Result<String> {
    run_within(COMMAND_LIMIT, argv, input)
}

fn run_within(limit: Duration, argv: &[&str], input: &str) -> io::Result<String> {
    let deadline = Instant::now() + limit;
    let failed = |kind, how: &str| Err(io::Error::new(kind, format!("{} {how}", argv[0])));
    let mut child = Command::new(argv[0])
        .args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let (feed, pipe) = (child.stdin.take(), child.stdout.take());
    let input = input.to_owned();
    std::thread::spawn(move || feed.map(|mut feed| feed.write_all(input.as_bytes())));
    let (send, output) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = pipe.map(|pipe| pipe.take(MAX_OUTPUT + 1).read_to_end(&mut bytes));
        send.send(read.transpose().map(|_| bytes))
    });
    let output = output.recv_timeout(limit).ok();
    // A command can close its output long before it ends.
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None if output.is_none() || Instant::now() >= deadline => {
                child.kill()?;
                child.wait()?;
                return failed(ErrorKind::TimedOut, "did not finish in time");
            }
            None => std::thread::sleep(Duration::from_millis(1)),
        }
    };
    let Some(output) = output else {
        return failed(ErrorKind::TimedOut, "did not finish in time");
    };
    let output = output?;
    if output.len() as u64 > MAX_OUTPUT {
        return failed(ErrorKind::InvalidData, "printed too much");
    }
    if !status.success() {
        return failed(ErrorKind::Other, &format!("failed: {status}"));
    }
    String::from_utf8(output).or_else(|_| failed(ErrorKind::InvalidData, "did not print UTF-8"))
}

/// The settings root wrote; the user's own are never read. A layer that is there but broken is an error.
///
/// Not `resolve_below_user`: it also refuses a malformed colour or port, and USBGuard does not start
/// when --install-owner-ipc fails.
fn root_config() -> Outcome<toml::Value> {
    let (vendor, vendor_d, host, host_d, ..) = resolve_tier_dirs(None);
    let mut layers = Vec::new();
    for (file, dir) in [(vendor, vendor_d), (host, host_d)] {
        let mut fragments = names(&dir);
        fragments.retain(|name| name.ends_with(".toml") && !name.starts_with('.'));
        layers.push(file);
        layers.extend(fragments.iter().map(|name| dir.join(name)));
    }
    merge_strict(&layers)
}

fn merge_strict(layers: &[PathBuf]) -> Outcome<toml::Value> {
    let mut merged = toml::Table::new();
    for path in layers.iter().filter(|p| p.symlink_metadata().is_ok()) {
        let broken = |why: &str| format!("{}: {why}", path.display());
        if !path.is_file() {
            return Err(broken("not a regular file").into());
        }
        let body = fs::read(path).map_err(|e| broken(&e.to_string()))?;
        // Without the parser's words: a layer can hold secrets.
        let layer = std::str::from_utf8(&body)
            .ok()
            .and_then(|body| body.parse().ok());
        deep_merge_table(
            &mut merged,
            layer.ok_or_else(|| broken("does not parse as TOML"))?,
        );
    }
    if merged.is_empty() {
        return Err("no vendor/host mios.toml layer could be read".into());
    }
    let mut merged = toml::Value::Table(merged);
    derive_ports(&mut merged);
    Ok(merged)
}

fn setting<'a>(config: &'a toml::Value, name: &str) -> Outcome<&'a str> {
    let value = at(config, name).and_then(toml::Value::as_str);
    value.ok_or_else(|| format!("{name} is not set").into())
}

/// Matches a rule as `usbguard list-rules` prints it for one device that can move to another machine.
fn one_device() -> Outcome<Regex> {
    let quoted = r##""(?:[ !#-\[\]-~]|\\[ -~])*""##;
    Ok(Regex::new(&format!(
        r##"\Aallow (id [0-9a-f]{{4}}:[0-9a-f]{{4}} serial {quoted})(?: name {quoted})?( hash "[A-Za-z0-9+/]{{43}}=")(?: parent-hash {quoted})?(?: via-port {quoted})?(?: with-interface (?:[a-z-]+ )?(?:\{{[^}}]*\}}|\S+))?(?: with-connect-type "(?:hotplug|unknown)")?\z"##
    ))?)
}

/// The rule reduced to id, serial and hash, or None when it is not for exactly one device.
///
/// Nothing about the port: the same device is "hotplug" in one machine and "unknown" behind a hub of the next.
fn exact(one_device: &Regex, rule: &str) -> Option<String> {
    let found = one_device.captures(rule)?;
    Some(format!("allow {}{}", &found[1], &found[2]))
}

/// The id and serial of an exact rule. A removal counts for every hash of the device.
fn id_and_serial(rule: &str) -> &str {
    let rule = rule.strip_prefix("allow ").unwrap_or(rule);
    rule.rsplit_once(" hash ").map_or("", |(device, _)| device)
}

fn parse_list(list: &Json) -> Outcome<(Approved, Removed)> {
    let rows = |key: &str| match list.get(key) {
        Some(Json::Dict(rows)) => Ok(rows.iter()),
        _ => Err(format!("the list has no {key} table")),
    };
    let (mut approved, mut removed) = (Approved::new(), Removed::new());
    for (rule, entry) in rows("approved")? {
        let Json::List(entry) = entry else {
            return Err("an approval is not a list".into());
        };
        let [Json::Int(when), Json::Str(source)] = &entry[..] else {
            return Err("an approval is not a time and a machine".into());
        };
        approved.insert(rule.clone(), (*when, source.clone()));
    }
    for (device, when) in rows("removed")? {
        let Json::Int(when) = when else {
            return Err("a removal has no time".into());
        };
        removed.insert(device.clone(), *when);
    }
    Ok((approved, removed))
}

struct Machine<'a> {
    config: &'a toml::Value,
    trusted_tags: BTreeSet<String>,
    approvals: &'a Path,
    /// The group that may read the approvals.
    readers: u32,
    log: &'a Path,
    now: i64,
    run: &'a dyn Fn(&[&str], &str) -> io::Result<String>,
}

impl Machine<'_> {
    fn ssh_port(&self) -> Outcome<i64> {
        let port = at(self.config, "ports.ssh").and_then(toml::Value::as_integer);
        port.ok_or_else(|| "ports.ssh is not set".into())
    }

    /// The signed list of another machine, read with the login's mesh SSH key.
    fn read_peer(&self, address: &str) -> Outcome<String> {
        let known_hosts = setting(self.config, "terminal.sessions.known_hosts_file")?;
        let known_hosts = format!("GlobalKnownHostsFile={known_hosts}");
        let login = setting(self.config, "identity.username")?;
        let key = setting(self.config, "terminal.sessions.mesh_identity_file")?;
        let (port, command) = (self.ssh_port()?.to_string(), format!("cat {APPROVALS}"));
        #[rustfmt::skip]
        let argv = [
            "runuser", "-u", login, "--", "ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8",
            "-o", "StrictHostKeyChecking=yes", "-o", &known_hosts, "-o", "UserKnownHostsFile=/dev/null",
            "-p", &port, "-i", key, address, &command,
        ];
        Ok((self.run)(&argv, "")?)
    }

    /// What a machine approved and removed. The list must be recent and signed with the SSH host key
    /// this machine knows it by.
    fn checked(&self, name: &str, address: &str, signed: &str) -> Outcome<(Approved, Removed)> {
        if signed.len() > MAX_LIST {
            return Err("the list is too long".into());
        }
        let envelope = Json::parse(signed)?;
        let part = |key: &str| {
            let part = envelope.get(key).and_then(Json::as_str);
            part.ok_or_else(|| format!("the list has no {key}"))
        };
        let (payload, signature) = (part("payload")?, part("signature")?);
        let keygen = |argv: &[&str], input: &str| -> Outcome<String> {
            (self.run)(argv, input).map_err(|e| match e.kind() {
                ErrorKind::Other => "not signed with the SSH host key of this machine".into(),
                _ => e.into(),
            })
        };
        let host = format!("[{address}]:{}", self.ssh_port()?);
        let known_hosts = setting(self.config, "terminal.sessions.known_hosts_file")?;
        let mut signers = String::new();
        for line in keygen(&["ssh-keygen", "-F", &host, "-f", known_hosts], "")?.lines() {
            let words: Vec<&str> = line.split_whitespace().collect();
            if let (false, [_, kind, key, ..]) = (line.starts_with(['#', '@']), &words[..]) {
                signers.push_str(&format!("{name} {kind} {key}\n"));
            }
        }
        let folder = tempfile::tempdir()?;
        let file = |name: &str, body: &str| -> Outcome<String> {
            let path = folder.path().join(name);
            fs::write(&path, body)?;
            Ok(path.to_string_lossy().into_owned())
        };
        let (signers, signature) = (file("signers", &signers)?, file("signature", signature)?);
        #[rustfmt::skip]
        let argv = [
            "ssh-keygen", "-Y", "verify", "-f", &signers, "-I", name, "-n", NAMESPACE, "-s", &signature,
        ];
        keygen(&argv, payload)?;

        let theirs = Json::parse(payload)?;
        let Some(Json::Int(time)) = theirs.get("time") else {
            return Err("the list has no time".into());
        };
        let max_age = at(self.config, "security.usb_approvals.max_age_s")
            .and_then(toml::Value::as_integer)
            .and_then(|age| u64::try_from(age).ok())
            .ok_or("security.usb_approvals.max_age_s is not set")?;
        if self.now.abs_diff(*time) > max_age {
            return Err("signed too long ago".into());
        }
        // A machine speaks only for what was approved on it, but passes on every removal it knows.
        let (mut approved, removed) = parse_list(&theirs)?;
        approved.retain(|_, (_, source)| source.is_empty());
        Ok((approved, removed))
    }

    fn refuse(&self, machine: &str, reason: &str) {
        let reason: String = reason.chars().take(300).collect();
        err!("[mios-usbguard] refused USB approvals of {machine}: {reason}");
        let details = dict([("machine", text(machine)), ("reason", Json::Str(reason))]);
        log_event(self.log, "usb_approval_refused", details);
    }

    /// The checked lists of the owner's machines that are named in [security.usb_approvals] and online.
    fn peer_lists(&self) -> Outcome<Vec<(String, Approved, Removed)>> {
        let status = Json::parse(&(self.run)(&["tailscale", "status", "--json"], "")?)?;
        let own = status.get("Self").ok_or("tailscale names no own machine")?;
        let dns_name = |node: &Json| -> Outcome<(String, String)> {
            let name = node.get("DNSName").and_then(Json::as_str);
            let name = name.ok_or("tailscale lists a machine without DNSName")?;
            let (host, tailnet) = name.split_once('.').unwrap_or((name, ""));
            Ok((host.into(), tailnet.into()))
        };
        let own_tailnet = dns_name(own)?.1;
        let machines = at(self.config, "security.usb_approvals.machines")
            .and_then(toml::Value::as_array)
            .ok_or("security.usb_approvals.machines is not set")?;
        let peers = match status.get("Peer") {
            Some(Json::Dict(peers)) => &peers[..],
            _ => &[],
        };
        let mut lists = Vec::new();
        for (_, peer) in peers {
            let (name, tailnet) = dns_name(peer)?;
            let named = machines.iter().any(|m| m.as_str() == Some(&name));
            let owned = tailnet == own_tailnet && eligible_peer(own, peer, &self.trusted_tags);
            let on = peer.get("Online") == Some(&Json::Bool(true))
                && peer.get("OS").and_then(Json::as_str) == Some("linux");
            if !on || !(named || owned) {
                continue;
            }
            let list = if !owned {
                Err("not in this tailnet or not the owner's".into())
            } else if !named {
                Err("not named in [security.usb_approvals].machines".into())
            } else {
                self.peer_list(&name, peer)
            };
            match list {
                Ok((approved, removed)) => lists.push((name, approved, removed)),
                // InvalidData is what the machine sent; any other I/O error is about reaching it.
                Err(e) => match e.downcast_ref::<io::Error>().map(io::Error::kind) {
                    None | Some(ErrorKind::InvalidData) => self.refuse(&name, &e.to_string()),
                    _ => err!("[mios-usbguard] {name} has no list or cannot be reached"),
                },
            }
        }
        Ok(lists)
    }

    fn peer_list(&self, name: &str, peer: &Json) -> Outcome<(Approved, Removed)> {
        let addresses = match peer.get("TailscaleIPs") {
            Some(Json::List(addresses)) => &addresses[..],
            _ => &[],
        };
        let mut addresses = addresses.iter().filter_map(Json::as_str);
        let address = addresses.find(|address| address.contains('.'));
        let address = address.ok_or("it has no IPv4 address in the tailnet")?;
        self.checked(name, address, &self.read_peer(address)?)
    }

    fn last_list(&self) -> Outcome<(Approved, Removed)> {
        let envelope = Json::parse(&fs::read_to_string(self.approvals)?)?;
        let payload = envelope.get("payload").and_then(Json::as_str);
        parse_list(&Json::parse(payload.ok_or("no payload")?)?)
    }

    /// Note what was approved or removed here since the last run, take over the signed lists of the other
    /// machines, and sign the own list again. The newest decision about a device wins, and a removal wins a tie.
    fn sync(&self) -> Outcome<()> {
        let one_device = one_device()?;
        let printed = (self.run)(&["usbguard", "list-rules"], "")?;
        let listed: Vec<(&str, &str)> = printed
            .lines()
            .filter_map(|line| line.trim_start().split_once(": "))
            .filter(|(number, _)| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
            .collect();
        let blocked: BTreeSet<&str> = listed
            .iter()
            .filter(|(_, rule)| rule.starts_with("block id ") || rule.starts_with("reject id "))
            .filter_map(|(_, rule)| rule.split_whitespace().nth(2))
            .collect();
        let mut here: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        for (number, rule) in &listed {
            if let Some(rule) = exact(&one_device, rule) {
                here.entry(rule).or_default().push(number);
            }
        }

        // Without a list of its own, what is approved here is older than any removal elsewhere.
        let (mut approved, mut removed, since) = match self.last_list() {
            Ok((approved, removed)) => (approved, removed, self.now),
            Err(_) => Default::default(),
        };
        if !approved.is_empty() && listed.is_empty() {
            // MiOS ships rules, and a crash can leave an empty file.
            return Err("USBGuard has no rules at all. That does not count as removing every device: restore its rules first.".into());
        }
        let known: BTreeSet<&str> = here.keys().map(|rule| id_and_serial(rule)).collect();
        // Never older than the decision it changes, whatever the clocks of the machines say.
        approved.retain(|rule, (when, _)| {
            let device = id_and_serial(rule);
            // A known device only got a new rule: its hash is another one on a slower port.
            if !here.contains_key(rule) && !known.contains(device) {
                let at = removed.entry(device.into()).or_default();
                *at = self.now.max(*when).max(*at);
            }
            here.contains_key(rule)
        });
        for rule in here.keys() {
            let last = removed.get(id_and_serial(rule)).copied().unwrap_or(-1);
            approved
                .entry(rule.clone())
                .or_insert_with(|| (since.max(last.saturating_add(1)), String::new()));
        }

        let lists = self.peer_lists()?;
        for (device, when) in lists.iter().flat_map(|(_, _, removed)| removed) {
            let at = removed.entry(device.clone()).or_default();
            *at = (*at).max(*when);
        }
        let removed_at = |rule: &str| removed.get(id_and_serial(rule)).copied().unwrap_or(-1);
        for (rule, numbers) in &here {
            if approved[rule].0 > removed_at(rule) {
                continue;
            }
            for number in numbers {
                (self.run)(&["usbguard", "remove-rule", number], "")?;
            }
            approved.remove(rule);
            out!("[mios-usbguard] removed: {}", id_and_serial(rule));
        }
        for (name, theirs, _) in &lists {
            for (rule, (when, _)) in theirs {
                if exact(&one_device, rule).as_ref() != Some(rule) {
                    let reason = format!("not a rule for exactly one device: {rule:?}");
                    self.refuse(name, &reason);
                    continue;
                }
                let device = id_and_serial(rule);
                let is_blocked = device
                    .split(' ')
                    .nth(1)
                    .is_some_and(|id| blocked.contains(id));
                if approved.contains_key(rule) || *when <= removed_at(rule) || is_blocked {
                    continue;
                }
                match (self.run)(&["usbguard", "append-rule", rule], "") {
                    Ok(_) => {}
                    Err(e) if e.kind() == ErrorKind::TimedOut => return Err(e.into()),
                    Err(_) => {
                        self.refuse(name, &format!("USBGuard does not take the rule: {rule:?}"));
                        continue;
                    }
                }
                approved.insert(rule.clone(), (*when, name.clone()));
                out!("[mios-usbguard] approved as on {name}: {device}");
            }
        }
        self.sign(approved, removed)
    }

    fn sign(&self, approved: Approved, removed: Removed) -> Outcome<()> {
        let approved = approved
            .into_iter()
            .map(|(rule, (when, from))| (rule, Json::List(vec![Json::Int(when), Json::Str(from)])));
        let removed = removed.into_iter().map(|(d, when)| (d, Json::Int(when)));
        let payload = dict([
            ("time", Json::Int(self.now)),
            ("approved", Json::Dict(approved.collect())),
            ("removed", Json::Dict(removed.collect())),
        ])
        .dumps(true, true);
        let key = setting(self.config, "ssh.host_ca.host_key_file")?;
        let key = key.strip_suffix(".pub").unwrap_or(key);
        let argv = ["ssh-keygen", "-Y", "sign", "-f", key, "-n", NAMESPACE];
        let signature = (self.run)(&argv, &payload)?;
        let envelope = dict([
            ("payload", Json::Str(payload)),
            ("signature", Json::Str(signature)),
        ]);
        // The other machines read it as the owner's login, so that login's group must be able to.
        write_atomic(
            self.approvals,
            &envelope.dumps(false, true),
            0o640,
            Some(self.readers),
        )
    }
}

fn write_atomic(path: &Path, body: &str, mode: u32, group: Option<u32>) -> Outcome<()> {
    let folder = path.parent().ok_or("the file has no folder")?;
    fs::create_dir_all(folder)?;
    let mut file = tempfile::Builder::new()
        .prefix(".mios-write.")
        .suffix(".tmp")
        .tempfile_in(folder)?;
    file.write_all(body.as_bytes())?;
    if group.is_some() {
        std::os::unix::fs::fchown(file.as_file(), None, group)?;
    }
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(fs::File::open(folder)?.sync_all()?)
}

/// Let only root and the owner account change USBGuard policy; wheel may list and listen.
fn install_owner_ipc(config: impl FnOnce() -> Outcome<toml::Value>, folder: &Path) -> Outcome<()> {
    if folder.as_os_str().is_empty() {
        return Err("MIOS_USBGUARD_IPC_DIR is empty".into());
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(folder)?;
    // USBGuard refuses to start, and then every device is allowed, unless each file here is 0600. Git and the image
    // deliver the shipped ones as 0644. First, so that it also holds when the owner's name cannot be read.
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o600))?;
        }
    }
    let config = config()?;
    let owner = setting(&config, "identity.username").unwrap_or_default();
    // The name becomes a file name.
    if !Regex::new(r"\A[a-z_][a-z0-9_-]*\$?\z")?.is_match(owner) {
        return Err("[identity].username is missing or not a local account name".into());
    }
    for (name, acl) in [
        ("root", OWNER_ACL),
        (owner, OWNER_ACL),
        (":wheel", WHEEL_ACL),
    ] {
        write_atomic(&folder.join(name), acl, 0o600, None)?;
    }
    Ok(())
}

fn sync_peers() -> Outcome<()> {
    let config = root_config()?;
    let owner = setting(&config, "identity.username")?;
    Machine {
        config: &config,
        readers: crate::shared::mios_credentials::account(owner)
            .ok_or_else(|| format!("the owner's account {owner:?} is absent"))?
            .gid,
        trusted_tags: load_policy()?,
        approvals: Path::new(APPROVALS),
        log: Path::new(SECURITY_LOG),
        now: now() as i64,
        run: &run,
    }
    .sync()
}

fn main(args: &[String]) -> i32 {
    let wrong = |problem: &str| {
        err!("{USAGE}\nmios-usbguard: error: {problem}");
        2
    };
    let mut given: BTreeMap<&str, &str> = BTreeMap::new();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        let (name, value) = arg
            .split_once('=')
            .map_or((arg, None), |(name, value)| (name, Some(value)));
        match name {
            "-h" | "--help" => {
                out!("{USAGE}\n{OPTIONS}");
                return 0;
            }
            "--status" | "--evaluate" | "--json" | "--sync-peers" | "--install-owner-ipc"
                if value.is_none() =>
            {
                given.insert(name, "");
            }
            "--vendor" | "--product" | "--interfaces" | "--name" | "--rules-file"
            | "--udisks-file" => {
                match value.or_else(|| args.next().filter(|v| !v.starts_with('-'))) {
                    Some(value) => given.insert(name, value),
                    None => return wrong(&format!("argument {name}: expected one argument")),
                };
            }
            _ => return wrong(&format!("unrecognized arguments: {arg}")),
        }
    }
    let is_set = |name: &str| given.contains_key(name);
    let value = |name: &str, default| given.get(name).copied().unwrap_or(default);
    let ipc = is_set("--install-owner-ipc");
    if ipc || is_set("--sync-peers") {
        let folder = || std::env::var_os("MIOS_USBGUARD_IPC_DIR").unwrap_or(IPC_DIR.into());
        let done = match ipc {
            true => install_owner_ipc(root_config, Path::new(&folder())),
            false => sync_peers(),
        };
        if let Err(e) = done {
            err!("[mios-usbguard] {e}");
            return 1;
        }
    } else if is_set("--evaluate") {
        let [vendor, product, interfaces, name] =
            ["--vendor", "--product", "--interfaces", "--name"].map(|name| value(name, ""));
        return evaluate(vendor, product, interfaces, name, is_set("--json"));
    } else {
        let options = value("--udisks-file", MOUNT_OPTIONS);
        status(value("--rules-file", RULES), options, is_set("--json"));
    }
    0
}

fn evaluate(vendor: &str, product: &str, interfaces: &str, name: &str, json: bool) -> i32 {
    let interfaces = interfaces.split(',').map(|i| i.trim().to_owned());
    let interfaces: Vec<String> = interfaces.filter(|i| !i.is_empty()).collect();
    let found @ [verdict, rule, reason] = policy(vendor, &interfaces, name);
    let badusb = is_badusb(rule);
    if badusb {
        let details = dict([
            ("vendor_id", text(vendor)),
            ("product_id", text(product)),
            ("interfaces", strings(interfaces)),
            ("reason", text(reason)),
        ]);
        log_event(Path::new(SECURITY_LOG), "badusb_blocked", details);
    }
    if json {
        out!("{}", policy_json(found).pretty(2, false, true));
    } else {
        let shown = verdict.to_uppercase();
        out!("Device [{vendor}:{product}] Verdict: {shown}");
        out!("Reason: {reason} (BadUSB={})", yes(badusb));
    }
    i32::from(verdict == "block")
}

fn yes(on: bool) -> &'static str {
    ["False", "True"][usize::from(on)]
}

fn status(rules: &str, options: &str, json: bool) {
    let root = Path::new("/sys/bus/usb/devices");
    let found = names(root);
    let found = found.iter().filter_map(|name| device(&root.join(name)));
    let (devices, lines): (Vec<Json>, Vec<String>) = found.unzip();
    let (has_rules, has_options) = (Path::new(rules).is_file(), Path::new(options).is_file());
    let count = devices.len();
    if json {
        let answer = dict([
            ("status", text("success")),
            ("rules_file", text(rules)),
            ("rules_present", Json::Bool(has_rules)),
            ("udisks_file", text(options)),
            ("udisks_present", Json::Bool(has_options)),
            ("devices_count", Json::Int(count as i64)),
            ("devices", Json::List(devices)),
        ]);
        out!("{}", answer.pretty(2, false, true));
        return;
    }
    let (has_rules, has_options) = (yes(has_rules), yes(has_options));
    out!("[mios-usbguard] USBGuard rules: {rules} (exists={has_rules})");
    out!("[mios-usbguard] Udisks2 options: {options} (exists={has_options})");
    out!("[mios-usbguard] Connected Devices ({count}):");
    for line in lines {
        out!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A group other than the writer's own, where the test may give a file away.
    fn readers() -> u32 {
        // SAFETY: both calls have no preconditions and cannot fail.
        match unsafe { (libc::geteuid(), libc::getegid()) } {
            (0, _) => 12,
            (_, own) => own,
        }
    }

    const GENERAL: &str = "allow with-interface match-all { 03:*:* }";
    const DEVICE: &str =
        r#"allow id 1111:0001 serial "S1" hash "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=""#;
    /// As `usbguard allow-device -p` writes it; the name must not be mistaken for attributes.
    const NATIVE: &str = r#"allow id 1111:0001 serial "S1" name "x serial \"S2\" hash " hash "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=" parent-hash "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=" via-port "1-7" with-interface { 01:01:20 03:00:00 } with-connect-type "hotplug""#;

    #[test]
    fn devices_are_judged_rules_reduced_and_commands_bounded() {
        for (vendor, classes, name, want) in [
            ("046d", "03,08", "x", "block badusb_compound"),
            ("046d", "09,03,08", "x", "allow hub"),
            ("20A0", "03,08", "", "allow security_token"),
            ("046d", "03,08", "A YubiCo key", "allow security_token"),
            ("046d", "03,0b", "", "allow hid_input"),
            ("046d", "08,0b", "", "allow mass_storage_readonly"),
            ("046d", "0b", "", "allow smartcard"),
            ("046d", "", "", "allow generic"),
            ("045E", "ff", "Controller", "block xbox_gip"),
            ("045e", "ff,03", "", "allow hid_input"),
            ("045e", "ff,03,08", "", "block badusb_compound"),
            ("045e", "FF", "", "allow generic"),
            ("046d", "ff", "", "allow generic"),
        ] {
            let split: Vec<String> = classes.split(',').map(String::from).collect();
            let [verdict, rule, _] = policy(vendor, &split, name);
            let got = format!("{verdict} {rule}");
            assert_eq!(got, want, "{vendor} {classes} {name}");
            let badusb = policy_json(policy(vendor, &split, name)).get("is_badusb")
                == Some(&Json::Bool(true));
            assert_eq!(badusb, want.ends_with("badusb_compound"), "{want}");
        }

        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("1-7");
        for (name, body) in [
            ("1-7:1.0/bInterfaceClass", "03\n"),
            ("1-7:1.1/bInterfaceClass", "08\n"),
            ("1-7:1.2/bInterfaceClass", "\n"),
            ("1-7:1.3/other", ""),
            ("idVendor", "046D\n"),
            ("manufacturer", "Müller \n"),
            ("product", "Stick\n"),
            ("bDeviceClass", "00\n"),
        ] {
            fs::create_dir_all(dir.join(name).parent().unwrap()).unwrap();
            fs::write(dir.join(name), body).unwrap();
        }
        assert_eq!(device(&dir), None, "no idProduct");
        fs::write(dir.join("idProduct"), "C52B\n").unwrap();
        let (json, line) = device(&dir).unwrap();
        assert_eq!(
            json.dumps(false, true),
            r#"{"bus_id": "1-7", "vendor_id": "046d", "product_id": "c52b", "manufacturer": "M\u00fcller", "product": "Stick", "serial": "", "device_class": "00", "interfaces": ["03", "08"], "policy": {"verdict": "block", "rule": "badusb_compound", "reason": "Rejected compound HID+Storage device (BadUSB signature)", "is_badusb": true}}"#
        );
        assert_eq!(
            line,
            "  - [046d:c52b] Müller Stick -> BLOCK (Rejected compound HID+Storage device (BadUSB signature))"
        );

        let one_device = one_device().unwrap();
        for (rule, want) in [
            (DEVICE.into(), Some(DEVICE)),
            (NATIVE.into(), Some(DEVICE)),
            (NATIVE.replace("hotplug", "unknown"), Some(DEVICE)),
            (
                NATIVE.replace("01:01:20 03:00:00", "ff:47:d0 ff:47:d0"),
                Some(DEVICE),
            ),
            ("allow with-interface match-all { ff:47:d0 }".into(), None),
            (GENERAL.into(), None),
            ("allow id 1111:0002".into(), None),
            (
                "allow id 1111:0003 with-interface match-all { 01:*:* }".into(),
                None,
            ),
            (r#"allow id 1111:0004 serial "S""#.into(), None),
            (NATIVE.replace("hotplug", "hardwired"), None),
            (NATIVE.replace("hotplug", "not used"), None),
            (DEVICE.replace("allow", "block"), None),
            (DEVICE.replace("1111:0001", "*:*"), None),
            (format!("{DEVICE} if true"), None),
            (format!("{DEVICE}\nallow"), None),
            (format!("{DEVICE}\n"), None),
        ] {
            assert_eq!(exact(&one_device, &rule).as_deref(), want, "{rule}");
        }
        assert_eq!(id_and_serial(DEVICE), r#"id 1111:0001 serial "S1""#);

        let layers = ["low.toml", "high.toml"].map(|name| root.path().join(name));
        assert!(merge_strict(&layers).is_err(), "no layer");
        let low = "[identity]\nusername = 'low'\n[ports.categories.a]\nbase = 8\nmembers = ['ssh']";
        fs::write(&layers[0], low).unwrap();
        for (high, want) in [
            ("[identity]\nusername = 'high'", Ok("high")),
            ("[identity]\nusername = ''", Ok("low")),
            (
                "[colors]\nbg = 'red'\n[ports]\nssh = 'x'\nother = 0",
                Ok("low"),
            ),
            ("password = 'hunter2", Err("does not parse as TOML")),
        ] {
            fs::write(&layers[1], high).unwrap();
            let got = merge_strict(&layers).map_err(|e| e.to_string());
            if let Ok(config) = &got {
                assert_eq!(at(config, "ports.ssh"), Some(&toml::Value::Integer(8)));
            }
            let got = got.map(|c| setting(&c, "identity.username").unwrap().to_owned());
            let named = |why| format!("{}: {why}", layers[1].display());
            assert_eq!(got, want.map(String::from).map_err(named), "{high}");
        }
        fs::remove_file(&layers[1]).unwrap();
        std::os::unix::fs::symlink("/no/such", &layers[1]).unwrap();
        assert!(merge_strict(&layers).is_err(), "a dangling link");

        let ipc = root.path().join("new/ipc");
        for (config, folder) in [
            ("identity.other = 1", ipc.as_path()),
            ("identity.username = 5", &ipc),
            ("identity.username = ''", &ipc),
            ("identity.username = '../owner'", &ipc),
            ("identity.username = 'Owner'", &ipc),
            ("identity.username = \"owner\\n\"", &ipc),
            ("identity.username = 'owner'", Path::new("")),
            ("identity.username = 'owner'", &dir.join("idVendor")),
        ] {
            let config = toml::Value::Table(config.parse().unwrap());
            fs::create_dir_all(&ipc).unwrap();
            fs::write(ipc.join("root"), "old").unwrap();
            fs::set_permissions(ipc.join("root"), fs::Permissions::from_mode(0o644)).unwrap();
            assert!(
                install_owner_ipc(|| Ok(config.clone()), folder).is_err(),
                "{config}"
            );
            // The shipped files are closed to others even so, and nothing else changes.
            let mode = fs::metadata(ipc.join("root")).unwrap().permissions().mode() & 0o7777;
            assert_eq!(mode, if folder == ipc { 0o600 } else { 0o644 }, "{config}");
            assert_eq!(names(&ipc), ["root".to_owned()].into(), "{config}");
        }
        let config = toml::Value::Table("identity.username = 'own-er$'".parse().unwrap());
        install_owner_ipc(|| Ok(config), &ipc).unwrap();
        assert_eq!(
            names(&ipc),
            [":wheel", "own-er$", "root"].map(String::from).into()
        );
        for (name, want) in [
            ("root", "Devices=list,modify,listen\nPolicy=list,modify\nParameters=list,modify\nExceptions=listen\n"),
            ("own-er$", "Devices=list,modify,listen\nPolicy=list,modify\nParameters=list,modify\nExceptions=listen\n"),
            (":wheel", "Devices=list,listen\nPolicy=list\nExceptions=listen\n"),
        ] {
            let mode = fs::metadata(ipc.join(name)).unwrap().permissions().mode() & 0o7777;
            let got = fs::read_to_string(ipc.join(name)).unwrap();
            assert_eq!((&*got, mode), (want, 0o600), "{name}");
        }

        let start = Instant::now();
        for (argv, want) in [
            (&["sh", "-c", "cat; echo out"][..], Ok("inout\n")),
            (&["sh", "-c", "exit 1"], Err(ErrorKind::Other)),
            (&["/no/such"], Err(ErrorKind::NotFound)),
            (&["printf", r"\377"], Err(ErrorKind::InvalidData)),
            (&["sh", "-c", "exec sleep 20"], Err(ErrorKind::TimedOut)),
            (
                &["sh", "-c", "exec >&-; exec sleep 20"],
                Err(ErrorKind::TimedOut),
            ),
            (&["sh", "-c", "sleep 20 & exit 0"], Err(ErrorKind::TimedOut)),
        ] {
            let limit = match want {
                Err(ErrorKind::TimedOut) => Duration::from_millis(300),
                _ => COMMAND_LIMIT,
            };
            let got = run_within(limit, argv, "in").map_err(|e| e.kind());
            assert_eq!(got, want.map(String::from), "{argv:?}");
        }
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    /// Three machines with real SSH host keys. USBGuard, the tailnet and the way between them are simulated.
    struct Fleet<'a> {
        /// The host keys and known_hosts.
        keys: &'a Path,
        /// The lists and the log.
        dir: tempfile::TempDir,
        now: i64,
        off: Vec<&'static str>,
        named: &'static str,
        /// What tailscale says of mios-a.
        node_a: String,
        rules: BTreeMap<&'static str, RefCell<BTreeMap<u32, String>>>,
    }

    const NODE_A: &str =
        r#""DNSName": "mios-a.example.ts.net.", "Tags": ["tag:mios-blade"], "UserID": 9"#;
    const MACHINES: [&str; 3] = ["mios-a", "mios-b", "mios-c"];
    const NAMED: &str = r#"["mios-a", "mios-b", "mios-c"]"#;

    impl<'a> Fleet<'a> {
        fn new(keys: &'a Path) -> Self {
            let rules = || RefCell::new(BTreeMap::from([(1, GENERAL.to_owned())]));
            Fleet {
                keys,
                dir: tempfile::tempdir().unwrap(),
                now: 1_800_000_000,
                off: vec![],
                named: NAMED,
                node_a: NODE_A.into(),
                rules: MACHINES.map(|name| (name, rules())).into(),
            }
        }

        fn list(&self, name: &str) -> std::path::PathBuf {
            self.dir.path().join(format!("{name}.json"))
        }

        fn node(&self, name: &str) -> String {
            let number = MACHINES.iter().position(|n| *n == name).unwrap();
            let on = !self.off.contains(&name);
            let node = match name {
                "mios-a" => self.node_a.clone(),
                _ => NODE_A.replace("mios-a", name),
            };
            format!(
                r#"{{{node}, "OS": "linux", "Online": {on}, "TailscaleIPs": ["fd7a::1", "100.64.0.{number}"]}}"#
            )
        }

        fn command(&self, name: &str, argv: &[&str], input: &str) -> io::Result<String> {
            let mut rules = self.rules[name].borrow_mut();
            match argv {
                ["ssh-keygen", ..] => return run(argv, input),
                ["usbguard", "list-rules"] => {
                    return Ok(rules
                        .iter()
                        .map(|(n, rule)| format!("{n}: {rule}\n"))
                        .collect());
                }
                ["usbguard", "append-rule", rule] => {
                    let next = rules.keys().max().unwrap() + 1;
                    rules.insert(next, rule.to_string());
                }
                ["usbguard", "remove-rule", number] => {
                    rules.remove(&number.parse().unwrap()).unwrap();
                }
                ["tailscale", ..] => {
                    let peers = MACHINES.iter().filter(|peer| **peer != name);
                    let peers: Vec<_> = peers
                        .map(|peer| format!(r#""{peer}": {}"#, self.node(peer)))
                        .collect();
                    let (own, peers) = (self.node(name), peers.join(", "));
                    return Ok(format!(r#"{{"Self": {own}, "Peer": {{{peers}}}}}"#));
                }
                ["runuser", "-u", "user", "--", "ssh", .., address, _] => {
                    let number: usize = address.rsplit('.').next().unwrap().parse().unwrap();
                    return fs::read_to_string(self.list(MACHINES[number]));
                }
                _ => panic!("{argv:?}"),
            }
            Ok(String::new())
        }

        fn try_sync(&mut self, name: &str) -> Outcome<()> {
            self.now += 60;
            let keys = self.keys.display();
            let config = format!(
                "identity.username = 'user'\nports.ssh = 8100\n\
                 security.usb_approvals = {{ machines = {}, max_age_s = 3600 }}\n\
                 ssh.host_ca.host_key_file = '{keys}/{name}.pub'\n\
                 terminal.sessions = {{ known_hosts_file = '{keys}/known_hosts', mesh_identity_file = '~/k' }}",
                self.named
            );
            Machine {
                config: &toml::Value::Table(config.parse().unwrap()),
                trusted_tags: ["tag:mios-blade".to_owned()].into(),
                approvals: &self.list(name),
                readers: readers(),
                log: &self.dir.path().join("log/events.jsonl"),
                now: self.now,
                run: &|argv, input| self.command(name, argv, input),
            }
            .sync()
        }

        /// One run on each machine, in this order.
        fn sync(&mut self, names: &str) {
            for name in names.chars() {
                self.try_sync(&format!("mios-{name}")).unwrap();
            }
        }

        fn set(&self, name: &str, number: u32, rule: &str) {
            self.rules[name].borrow_mut().insert(number, rule.into());
        }

        fn remove(&self, name: &str, number: u32) {
            self.rules[name].borrow_mut().remove(&number);
        }

        /// The rules each machine has besides the general one.
        fn has(&self) -> [Vec<String>; 3] {
            MACHINES.map(|name| {
                self.rules[name]
                    .borrow()
                    .values()
                    .skip(1)
                    .cloned()
                    .collect()
            })
        }

        /// The machines refused since the last call.
        fn refused(&self) -> Vec<String> {
            let log = self.dir.path().join("log/events.jsonl");
            let written = fs::read_to_string(&log).unwrap_or_default();
            let _ = fs::remove_file(log);
            let events = written.lines().map(|line| Json::parse(line).unwrap());
            events
                .map(|event| {
                    let kind = event.get("event_type").and_then(Json::as_str);
                    assert_eq!(kind, Some("usb_approval_refused"));
                    let machine = event.get("details").unwrap().get("machine").unwrap();
                    machine.as_str().unwrap().to_owned()
                })
                .collect()
        }

        /// A list made `age` seconds ago: an approved rule with its time and machine, and when DEVICE
        /// was removed.
        fn payload(
            &self,
            age: i64,
            approved: Option<(&str, i64, &str)>,
            removed: Option<i64>,
        ) -> String {
            let entry = |when, from| Json::List(vec![Json::Int(when), text(from)]);
            let approved = approved.map(|(rule, when, from)| (rule.to_owned(), entry(when, from)));
            let removed = removed.map(|at| (id_and_serial(DEVICE).to_owned(), Json::Int(at)));
            dict([
                ("time", Json::Int(self.now - age)),
                ("approved", Json::Dict(approved.into_iter().collect())),
                ("removed", Json::Dict(removed.into_iter().collect())),
            ])
            .dumps(true, true)
        }

        /// Replace the list of mios-a.
        fn write_list(&self, signer: &str, payload: &str) {
            let key = self.keys.join(signer).display().to_string();
            let argv = ["ssh-keygen", "-Y", "sign", "-f", &key, "-n", NAMESPACE];
            let signature = Json::Str(run(&argv, payload).unwrap());
            let envelope = dict([("payload", text(payload)), ("signature", signature)]);
            fs::write(self.list("mios-a"), envelope.dumps(false, true)).unwrap();
        }
    }

    #[test]
    fn sync_shares_approvals_and_removals_between_machines() {
        let scratch = tempfile::tempdir().unwrap();
        let keys = scratch.path();
        let mut known_hosts = String::new();
        for (number, name) in MACHINES.iter().enumerate() {
            let key = keys.join(name).display().to_string();
            let argv = ["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", ""];
            run(&[&argv[..], &["-f", &key]].concat(), "").unwrap();
            let public = fs::read_to_string(key + ".pub").unwrap();
            known_hosts.push_str(&format!("[100.64.0.{number}]:8100 {public}"));
        }
        fs::write(keys.join("known_hosts"), &known_hosts).unwrap();

        let mut fleet = Fleet::new(keys);
        let device = || vec![DEVICE.to_owned()];

        // An approval becomes one exact rule on the others, and a removal counts everywhere.
        fleet.set("mios-a", 2, NATIVE);
        fleet.sync("abcab");
        assert_eq!(fleet.has(), [vec![NATIVE.to_owned()], device(), device()]);
        let written = fs::metadata(fleet.list("mios-a")).unwrap();
        use std::os::unix::fs::MetadataExt;
        assert_eq!((written.mode() & 0o7777, written.gid()), (0o640, readers()));
        fleet.remove("mios-b", 2);
        fleet.sync("bc");
        fleet.off = vec!["mios-b"]; // the third one passes the removal on
        fleet.sync("a");
        assert!(fleet.has().iter().all(Vec::is_empty));
        fleet.off.clear();
        fleet.set("mios-c", 9, DEVICE);
        fleet.sync("cab");
        assert_eq!(fleet.has(), [device(), device(), device()]);
        assert_eq!(fleet.refused(), [""; 0]);

        // It counts for every machine that approved the device.
        fleet = Fleet::new(keys);
        fleet.set("mios-a", 2, NATIVE);
        fleet.set("mios-c", 2, &NATIVE.replace("hotplug", "unknown"));
        fleet.sync("abc");
        assert_eq!(fleet.has()[1], [DEVICE]);
        fleet.remove("mios-b", 2);
        fleet.sync("bcab");
        assert!(fleet.has().iter().all(Vec::is_empty));

        // An approval comes only from the machine it was made on.
        fleet = Fleet::new(keys);
        fleet.set("mios-a", 2, DEVICE);
        fleet.sync("ab");
        fleet.off = vec!["mios-a"];
        fleet.sync("c");
        assert_eq!(fleet.has()[1..], [device(), vec![]]);
        fleet.off.clear();
        fleet.sync("c");
        assert_eq!(fleet.has()[2], [DEVICE]);

        // An empty rules file removes nothing anywhere.
        fleet = Fleet::new(keys);
        fleet.set("mios-a", 2, DEVICE);
        fleet.sync("ab");
        let before = fs::read(fleet.list("mios-b")).unwrap();
        let kept = fleet.rules["mios-b"].take();
        let e = fleet.try_sync("mios-b").unwrap_err().to_string();
        assert!(e.starts_with("USBGuard has no rules at all."), "{e}");
        assert_eq!(fs::read(fleet.list("mios-b")).unwrap(), before);
        fleet.sync("a");
        assert_eq!(fleet.has()[0], [DEVICE]);
        fleet.rules["mios-b"].replace(kept);
        fleet.sync("ba");
        assert_eq!(fleet.has()[..2], [[DEVICE], [DEVICE]]);

        // A new hash removes nothing, and a blocked device stays blocked.
        fleet = Fleet::new(keys);
        let other = DEVICE.replace("AAAA", "BBBB");
        fleet.set("mios-a", 2, DEVICE);
        fleet.set("mios-c", 2, "block id 1111:0001");
        fleet.sync("ab");
        fleet.remove("mios-b", 2);
        fleet.set("mios-b", 3, &other);
        fleet.sync("bacb");
        let [a, mut b, c] = fleet.has();
        b.sort();
        assert_eq!(a, [DEVICE, &other]);
        assert_eq!(b, [DEVICE, &other]);
        assert_eq!(c, ["block id 1111:0001"]);

        // What the owner does on mios-b, then the approval and the removal mios-a lists: does a run
        // leave mios-b with the device? Each row starts from the one before.
        fleet = Fleet::new(keys);
        let now = fleet.now;
        for (case, owner, approved, removed, kept) in [
            ("passed on", "", Some((now, "mios-c")), None, false),
            ("a tie", "", Some((5, "")), Some(5), false),
            ("newer", "", Some((6, "")), Some(5), true),
            ("a tie removes it again", "", None, Some(6), false),
            // The clock of mios-a is ahead; what the owner does on mios-b still counts.
            ("clock ahead", "", None, Some(now + 900), false),
            ("approved anew", "approves", None, Some(now + 900), true),
            ("newer again", "", Some((now + 2000, "")), None, true),
            ("removed", "removes", Some((now + 901, "")), None, false),
            ("newest", "", Some((now + 3000, "")), None, true),
            ("again", "removes", Some((now + 3000, "")), None, false),
        ] {
            match owner {
                "approves" => fleet.set("mios-b", 2, DEVICE),
                "removes" => fleet.remove("mios-b", 2),
                _ => {}
            }
            let approved = approved.map(|(when, from)| (DEVICE, when, from));
            fleet.write_list("mios-a", &fleet.payload(0, approved, removed));
            fleet.sync("b");
            assert_eq!(!fleet.has()[1].is_empty(), kept, "{case}");
        }

        // Only named machines of this owner and tailnet count.
        fleet = Fleet::new(keys);
        fleet.set("mios-a", 2, DEVICE);
        fleet.sync("a");
        for (from, to, named) in [
            ("example", "other", NAMED),
            ("tag:mios-blade", "tag:mios", NAMED),
            (
                r#"["tag:mios-blade"], "UserID": 9"#,
                r#"null, "UserID": 8"#,
                NAMED,
            ),
            ("mios-a", "mios-a", r#"["mios-b", "mios-c"]"#),
        ] {
            (fleet.node_a, fleet.named) = (NODE_A.replace(from, to), named);
            fleet.sync("b");
            assert_eq!(fleet.refused(), ["mios-a"], "{to} {named}");
            assert!(fleet.has()[1].is_empty(), "{to} {named}");
        }

        // Unsigned, old, broken and general lists are refused, and the others still count.
        fleet = Fleet::new(keys);
        fleet.set("mios-c", 2, &DEVICE.replace("S1", "C"));
        fleet.sync("cb");
        let now = fleet.now;
        let list = |rule: &str, age: i64| fleet.payload(age, Some((rule, now, "")), None);
        let good = list(DEVICE, 0);
        let infinite =
            format!(r#"{{"time": {now}, "approved": {{}}, "removed": {{"d": Infinity}}}}"#);
        for (signer, payload) in [
            ("mios-c", good.clone()),
            ("mios-a", list(DEVICE, 7200)),
            ("mios-a", list(DEVICE, -7200)),
            ("mios-a", list("allow id 1111:0001", 0)),
            ("mios-a", list(NATIVE, 0)),
            ("mios-a", "[]".into()),
            ("mios-a", " ".repeat(MAX_LIST)),
            ("mios-a", "[".repeat(100_000)),
            ("mios-a", infinite),
        ] {
            fleet.write_list(signer, &payload);
            fleet.sync("b");
            assert_eq!(fleet.refused(), ["mios-a"], "{signer} {payload:.200}");
            assert_eq!(
                fleet.has()[1],
                [DEVICE.replace("S1", "C")],
                "{payload:.200}"
            );
        }
        fleet.write_list("mios-a", &good);
        let path = fleet.list("mios-a");
        let good = fs::read_to_string(&path).unwrap();
        for (case, list, want) in [
            ("tampered", good.replace("S1", "S2"), (1, 1)),
            ("good", good, (0, 2)),
        ] {
            fs::write(&path, list).unwrap();
            fleet.sync("b");
            let got = (fleet.refused().len(), fleet.has()[1].len());
            assert_eq!(got, want, "{case}");
        }

        // The machines of a fleet are updated one at a time, so this program must write the same list
        // as the Python one and take a list that one signed.
        const RULE: &str = r#"allow id 1111:0001 serial "S\"1" hash "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=""#;
        const PAYLOAD: &str = r#"{"approved": {"allow id 1111:0001 serial \"S\\\"1\" hash \"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\"": [0, ""]}, "removed": {}, "time": 1800000000}"#;
        const SIGNATURE: &str = "-----BEGIN SSH SIGNATURE-----\nU1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgaPomPddYwbeNllZLsS+OFnXUUW\nJozn1LIJk8cRyKiwEAAAASbWlvcy11c2ItYXBwcm92YWxzAAAAAAAAAAZzaGE1MTIAAABT\nAAAAC3NzaC1lZDI1NTE5AAAAQA5RpOXXOGcGyceB5MpnVMTGC/wzWhbDOOqXOXqYSG5snt\nAR3nBuKefzifaxRwCd8DW6/qmj+UdTO2YZKgsspgQ=\n-----END SSH SIGNATURE-----\n";
        const KEY: &str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGj6Jj3XWMG3jZZWS7EvjhZ11FFiaM59SyCZPHEciosB";
        fleet = Fleet::new(keys);
        fleet.set("mios-a", 2, RULE);
        fleet.now -= 60;
        fleet.sync("a");
        let written = Json::parse(&fs::read_to_string(fleet.list("mios-a")).unwrap()).unwrap();
        assert_eq!(written.get("payload"), Some(&text(PAYLOAD)));

        let (_, others) = known_hosts.split_once('\n').unwrap();
        let known_hosts = format!("[100.64.0.0]:8100 {KEY}\n{others}");
        fs::write(keys.join("known_hosts"), known_hosts).unwrap();
        let envelope = dict([("payload", text(PAYLOAD)), ("signature", text(SIGNATURE))]);
        fs::write(fleet.list("mios-a"), envelope.dumps(false, true)).unwrap();
        fleet.sync("b");
        assert_eq!(fleet.refused(), [""; 0]);
        assert_eq!(fleet.has()[1], [RULE]);
    }

    #[test]
    fn from_test_new_machine() {
        let scratch = tempfile::tempdir().unwrap();
        let keys = scratch.path();
        let known_hosts = MACHINES.iter().enumerate().map(|(number, name)| {
            let key = keys.join(name).display().to_string();
            let argv = ["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", &key];
            run(&argv, "").unwrap();
            let public = fs::read_to_string(key + ".pub").unwrap();
            format!("[100.64.0.{number}]:8100 {public}")
        });
        let known_hosts: String = known_hosts.collect();
        fs::write(keys.join("known_hosts"), known_hosts).unwrap();

        // A new hash at one machine: mios-b gets the first approval back from mios-a.
        let mut fleet = Fleet::new(keys);
        let other = DEVICE.replace("AAAA", "BBBB");
        fleet.set("mios-a", 2, DEVICE);
        fleet.sync("ab");
        fleet.rules["mios-b"].borrow_mut().remove(&2);
        fleet.set("mios-b", 3, &other);
        fleet.sync("bab");
        let [a, b, _] = fleet.has();
        assert_eq!(
            (a, b),
            (
                vec![DEVICE.into(), other.clone()],
                vec![other, DEVICE.into()]
            )
        );

        // A refused list, and a good one that is new in the same pass.
        for (signer, payload) in [("mios-c", "{}"), ("mios-a", "[]"), ("mios-a", "{")] {
            let mut fleet = Fleet::new(keys);
            fleet.set("mios-c", 2, DEVICE);
            fleet.sync("c");
            fleet.write_list(signer, payload);
            fleet.sync("b");
            assert_eq!(fleet.refused(), ["mios-a"], "{signer} {payload}");
            assert_eq!(fleet.has()[1], [DEVICE], "{signer} {payload}");
        }
    }
}
