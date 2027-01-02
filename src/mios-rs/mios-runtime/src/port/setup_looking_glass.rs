// AI-hint: Looking Glass setup: applies the [vm.looking_glass] profile to libvirt domains, writes the client config, checks and labels the shared framebuffer, starts the VM and client, and installs the matching display driver in the guest.
// AI-related: usr/libexec/mios/vfio/setup-looking-glass.py, usr/share/mios/mios.toml, usr/share/mios/windows/mios-looking-glass-idd.ps1, usr/libexec/mios/virt-apply.sh, usr/libexec/mios/xbox-repair.sh, usr/lib/systemd/system/mios-vfio-setup.service
use crate::support::{self, Finished, Json, Outcome};
use base64::{engine::general_purpose::STANDARD, Engine};
use mios_resolver::layers;
use regex::Regex;
use std::{
    collections::HashMap,
    env, fs,
    io::{ErrorKind, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use toml::{Table, Value};

pub const TOOLS: &[crate::Tool] = &[("setup-looking-glass.py", main)];

/// Used for the keys a layered SSOT leaves out; every key of [vm.looking_glass] wins over them.
const DEFAULTS: &str = r#"
domains = ["mios-xbox-current", "Xbox"]
connect = "qemu:///system"
threads_per_core = 2
topoext = true
clock_offset = "utc"
spice_listen = "127.0.0.1"
spice_port = 5930
vnc_console = true
vnc_listen = "127.0.0.1"
vnc_passwd_file = "/etc/mios/vm/vnc.passwd"
idd_exclusive = false
mirror_displays = true
spice_audio = true
spice_channel = "com.redhat.spice.0"
sound_model = "ich9"
shm_name = "looking-glass"
shm_path = "/dev/shm/looking-glass"
shm_size_mb = 128
shm_selinux_type = "svirt_tmpfs_t"
client = "/usr/bin/looking-glass-client"
client_ini = "/etc/looking-glass-client.ini"
client_auto_resize = false
client_set_guest_res = true
client_keep_aspect = true
client_egl_scale = 0
start_timeout_s = 120
serial_log = "/var/log/libvirt/qemu/{domain}-serial0.log"
build_record = "/usr/share/mios/looking-glass/build.json"
idd_downloads = "https://looking-glass.io/downloads"
idd_signer = "CN=HostFission"
guest_script = "/usr/share/mios/windows/mios-looking-glass-idd.ps1"
winrm_port = 5985
winrm_answerfile = "/var/lib/mios-build/artifacts/mios-xbox/media/autounattend.xml"
winrm_python = "/var/lib/mios-build/venv/bin/python"
"#;

/// The merged SSOT. A layer that cannot be read or does not parse is named and left out: a typing
/// error in one overlay must not keep the VM or its console from starting.
fn load_ssot() -> Outcome<Value> {
    let (merged, refused) =
        mios_resolver::resolve_merged_readable(None, false).or_else(|error| {
            eprintln!("[looking-glass] left out: {error}");
            let mut paths = layers::resolve_layer_paths(None);
            paths.retain(|path| layers::merge_readable_layer_files(&[path]).is_ok());
            let (mut merged, refused) = layers::merge_readable_layer_files(&paths)?;
            mios_resolver::ports::derive_ports(&mut merged);
            Outcome::Ok((merged, refused))
        })?;
    for layer in refused {
        eprintln!(
            "[looking-glass] {} cannot be read; left out",
            layer.display()
        );
    }
    Ok(merged)
}

/// [vm.looking_glass] over DEFAULTS, plus the guest mirror task the MiOS-Xbox setup stage registers.
fn lg_config(ssot: &Value) -> Outcome<Table> {
    let mut cfg: Table = toml::from_str(DEFAULTS)?;
    match support::at(ssot, "vm.looking_glass") {
        Some(Value::Table(section)) => cfg.extend(section.clone()),
        Some(_) => return Err("[vm.looking_glass] is not a table".into()),
        None => {}
    }
    for (key, from) in [
        ("guest_mirror_task", "mirror_task"),
        ("guest_legacy_mirror_tasks", "legacy_mirror_tasks"),
    ] {
        cfg.remove(key);
        if let Some(value) = support::at(ssot, &format!("windows.xbox.provision.{from}")) {
            cfg.insert(key.into(), value.clone());
        }
    }
    Ok(cfg)
}

fn text(cfg: &Table, key: &str) -> String {
    match cfg.get(key) {
        Some(Value::String(value)) => value.clone(),
        Some(value) => value.to_string(),
        None => String::new(),
    }
}

fn int(cfg: &Table, key: &str) -> Outcome<i64> {
    match cfg.get(key) {
        Some(Value::Integer(value)) => Ok(*value),
        Some(Value::Float(value)) => Ok(*value as i64),
        _ => Ok(text(cfg, key)
            .trim()
            .parse()
            .map_err(|_| format!("[vm.looking_glass].{key} is not a number"))?),
    }
}

fn on(cfg: &Table, key: &str) -> bool {
    match cfg.get(key) {
        Some(Value::Boolean(value)) => *value,
        Some(Value::Integer(value)) => *value != 0,
        Some(Value::String(value)) => !value.is_empty(),
        other => other.is_some(),
    }
}

fn strings(cfg: &Table, key: &str) -> Vec<String> {
    let rows = cfg.get(key).and_then(Value::as_array);
    let rows = rows.into_iter().flatten().filter_map(Value::as_str);
    rows.map(str::to_owned).collect()
}

// Domain XML: just enough of a tree to edit a domain and print it as ElementTree does.

const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// A comment is an element with an empty tag. Namespaced names are held as `{uri}local`.
#[derive(Clone, Debug, Default)]
struct El {
    tag: String,
    attrs: Vec<(String, String)>,
    text: String,
    tail: String,
    kids: Vec<El>,
}

impl El {
    fn new(tag: &str, attrs: &[(&str, &str)]) -> El {
        let mut el = El {
            tag: tag.into(),
            ..El::default()
        };
        el.reset(attrs);
        el
    }
    fn get(&self, name: &str) -> Option<&str> {
        let found = self.attrs.iter().find(|row| row.0 == name);
        found.map(|row| row.1.as_str())
    }
    fn is(&self, name: &str, value: &str) -> bool {
        self.get(name) == Some(value)
    }
    fn set(&mut self, name: &str, value: &str) {
        match self.attrs.iter_mut().find(|row| row.0 == name) {
            Some(row) => row.1 = value.into(),
            None => self.attrs.push((name.into(), value.into())),
        }
    }
    fn unset(&mut self, name: &str) {
        self.attrs.retain(|row| row.0 != name);
    }
    fn reset(&mut self, attrs: &[(&str, &str)]) {
        let own = |row: &(&str, &str)| (row.0.to_owned(), row.1.to_owned());
        self.attrs = attrs.iter().map(own).collect();
    }
    fn all<'a>(&'a self, tag: &'a str) -> impl Iterator<Item = &'a El> {
        self.kids.iter().filter(move |kid| kid.tag == tag)
    }
    fn find(&self, tag: &str) -> Option<&El> {
        self.kids.iter().find(|kid| kid.tag == tag)
    }
    fn at(&self, tag: &str) -> Option<usize> {
        self.kids.iter().position(|kid| kid.tag == tag)
    }
    fn insert(&mut self, index: usize, kid: El) -> &mut El {
        let index = index.min(self.kids.len());
        self.kids.insert(index, kid);
        &mut self.kids[index]
    }
    /// The first `tag` child, created at `index` when there is none.
    fn child(&mut self, tag: &str, index: usize) -> &mut El {
        match self.at(tag) {
            Some(found) => &mut self.kids[found],
            None => self.insert(index, El::new(tag, &[])),
        }
    }
    /// Index just after the last present child of `tags` (libvirt's element order).
    fn after(&self, tags: &str) -> usize {
        let named = |kid: &El| tags.split(' ').any(|tag| tag == kid.tag);
        self.kids.iter().rposition(named).map_or(0, |at| at + 1)
    }
    fn descendant(&self, tag: &str) -> Option<&El> {
        self.find(tag)
            .or_else(|| self.kids.iter().find_map(|kid| kid.descendant(tag)))
    }
    fn indent(&mut self, depth: usize) {
        let pad = |depth: usize| format!("\n{}", "  ".repeat(depth));
        if self.kids.is_empty() {
            if self.text.trim().is_empty() {
                self.text.clear();
            }
            return;
        }
        let last = self.kids.len() - 1;
        if self.text.trim().is_empty() {
            self.text = pad(depth + 1);
        }
        for (index, kid) in self.kids.iter_mut().enumerate() {
            if !kid.tag.is_empty() {
                kid.indent(depth + 1);
            }
            if kid.tail.trim().is_empty() {
                kid.tail = pad(if index == last { depth } else { depth + 1 });
            }
        }
    }
}

type Scope = Vec<(String, String)>;

/// The characters XML 1.0 admits; any other makes a document no other parser will read.
fn xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' '..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..)
}

fn unescape(raw: &str) -> Outcome<String> {
    let mut parts = raw.split('&');
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let (name, rest) = part.split_once(';').ok_or("bad XML entity")?;
        out.push(match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let code = name.strip_prefix('#').ok_or("undefined XML entity")?;
                let code = match code.strip_prefix('x') {
                    Some(hex) => u32::from_str_radix(hex, 16)?,
                    None => code.parse()?,
                };
                let c = char::from_u32(code).filter(|c| xml_char(*c));
                c.ok_or("bad XML character reference")?
            }
        });
        out.push_str(rest);
    }
    Ok(out)
}

fn expand(name: &str, scope: &Scope, element: bool) -> Outcome<String> {
    let (prefix, local) = name.split_once(':').unwrap_or(("", name));
    if prefix == "xml" {
        return Ok(format!("{{{XML_NS}}}{local}"));
    }
    let bound = scope.iter().rev().find(|row| row.0 == prefix);
    Ok(match bound {
        Some((_, uri)) if !uri.is_empty() && (element || !prefix.is_empty()) => {
            format!("{{{uri}}}{local}")
        }
        _ if prefix.is_empty() => local.into(),
        _ => return Err(format!("unbound XML prefix {prefix}").into()),
    })
}

/// The root element and the prefixes the document binds. A DTD is refused.
fn parse_xml(source: &str) -> Outcome<(El, Scope)> {
    let source = source.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    if !source.chars().all(xml_char) {
        return Err("XML with a control character".into());
    }
    let mut rest = source.as_str();
    let (mut root, mut known) = (None, Scope::new());
    // The open elements: node, raw name, and how much of the scope belongs to the parent.
    let (mut open, mut scope): (Vec<(El, &str, usize)>, _) = (Vec::new(), Scope::new());
    fn cut<'a>(rest: &mut &'a str, start: usize, end: &str) -> Outcome<&'a str> {
        let body = &rest[start..];
        let at = body.find(end).ok_or("XML ends inside markup")?;
        *rest = &body[at + end.len()..];
        Ok(&body[..at])
    }
    fn add(open: &mut [(El, &str, usize)], data: &str) -> Outcome<()> {
        match open.last_mut() {
            Some((top, ..)) => match top.kids.last_mut() {
                Some(kid) => kid.tail.push_str(data),
                None => top.text.push_str(data),
            },
            None if data.trim().is_empty() => {}
            None => return Err("text outside the XML root element".into()),
        }
        Ok(())
    }
    while let Some(start) = rest.find('<') {
        add(&mut open, &unescape(&rest[..start])?)?;
        rest = &rest[start..];
        if rest.starts_with("<!--") {
            let comment = El {
                text: cut(&mut rest, 4, "-->")?.into(),
                ..El::default()
            };
            if let Some((top, ..)) = open.last_mut() {
                top.kids.push(comment);
            }
        } else if rest.starts_with("<![CDATA[") {
            add(&mut open, cut(&mut rest, 9, "]]>")?)?;
        } else if rest.starts_with("<?") {
            cut(&mut rest, 2, "?>")?;
        } else if rest.starts_with("<!") {
            return Err("XML document type declarations are not accepted".into());
        } else if rest.starts_with("</") {
            let name = cut(&mut rest, 2, ">")?.trim_end();
            let (el, raw, outer) = open.pop().ok_or("unmatched XML end tag")?;
            if raw != name {
                return Err(format!("XML element <{raw}> is closed by </{name}>").into());
            }
            scope.truncate(outer);
            match open.last_mut() {
                Some((top, ..)) => top.kids.push(el),
                None => root = Some(el),
            }
        } else {
            if root.is_some() {
                return Err("more than one XML root element".into());
            }
            let ends = |c: char| c.is_whitespace() || "/>=<\"'&".contains(c);
            let word = |rest: &mut &str| -> Outcome<String> {
                let end = rest.find(ends).filter(|end| *end > 0);
                let (name, tail) = rest.split_at(end.ok_or("malformed XML tag")?);
                if !name.starts_with(|c: char| c.is_alphabetic() || "_:".contains(c)) {
                    return Err(format!("bad XML name {name}").into());
                }
                *rest = tail;
                Ok(name.into())
            };
            let outer = scope.len();
            rest = &rest[1..];
            let after_name = rest;
            let raw = &after_name[..word(&mut rest)?.len()];
            let mut attrs: Vec<(String, String)> = Vec::new();
            let closed = loop {
                let trimmed = rest.trim_start();
                if let Some(tail) = trimmed.strip_prefix("/>") {
                    rest = tail;
                    break true;
                }
                if let Some(tail) = trimmed.strip_prefix('>') {
                    rest = tail;
                    break false;
                }
                if trimmed.len() == rest.len() {
                    return Err("malformed XML tag".into());
                }
                rest = trimmed;
                let name = word(&mut rest)?;
                let value = rest.trim_start().strip_prefix('=');
                rest = value.ok_or("XML attribute without a value")?.trim_start();
                let mark = rest.chars().next().filter(|c| "\"'".contains(*c));
                let mark = mark.ok_or("unquoted XML attribute")?.to_string();
                let value = cut(&mut rest, 1, &mark)?;
                if value.contains('<') {
                    return Err("< in an XML attribute".into());
                }
                let value = unescape(&value.replace(['\n', '\t', '\r'], " "))?;
                if name == "xmlns" {
                    scope.push((String::new(), value));
                } else if let Some(prefix) = name.strip_prefix("xmlns:") {
                    known.retain(|row| row.0 != prefix && row.1 != value);
                    known.push((prefix.into(), value.clone()));
                    scope.push((prefix.into(), value));
                } else {
                    attrs.push((name, value));
                }
            };
            let mut el = El::new(&expand(raw, &scope, true)?, &[]);
            for (name, value) in attrs {
                let name = expand(&name, &scope, false)?;
                if el.get(&name).is_some() {
                    return Err(format!("duplicate XML attribute {name}").into());
                }
                el.attrs.push((name, value));
            }
            if !closed {
                // Every later walk over the tree is recursive.
                if open.len() >= 256 {
                    return Err("XML elements are nested too deeply".into());
                }
                open.push((el, raw, outer));
                continue;
            }
            scope.truncate(outer);
            match open.last_mut() {
                Some((top, ..)) => top.kids.push(el),
                None => root = Some(el),
            }
        }
    }
    add(&mut open, rest)?;
    match root {
        Some(root) if open.is_empty() => Ok((root, known)),
        _ => Err("XML ends inside an element".into()),
    }
}

/// The document text; only the namespaces it uses are declared, on the root.
fn print_xml(root: &El, known: &Scope) -> String {
    fn escape(text: &str) -> String {
        let text = text.replace('&', "&amp;").replace('<', "&lt;");
        text.replace('>', "&gt;")
    }
    fn name(full: &str, known: &Scope, used: &mut Scope) -> String {
        let Some((uri, local)) = full.strip_prefix('{').and_then(|n| n.split_once('}')) else {
            return full.into();
        };
        if uri == XML_NS {
            return format!("xml:{local}");
        }
        let bound = used.iter().chain(known).find(|row| row.1 == uri).cloned();
        let bound = bound.unwrap_or_else(|| (format!("ns{}", used.len()), uri.into()));
        let out = format!("{}:{local}", bound.0);
        if !used.contains(&bound) {
            used.push(bound);
        }
        out
    }
    fn write(el: &El, known: &Scope, used: &mut Scope) -> (String, String) {
        let tag = name(&el.tag, known, used);
        let mut rest = String::new();
        for (key, value) in &el.attrs {
            let value = escape(value).replace('"', "&quot;").replace('\r', "&#13;");
            let value = value.replace('\n', "&#10;").replace('\t', "&#09;");
            rest.push_str(&format!(" {}=\"{value}\"", name(key, known, used)));
        }
        if el.text.is_empty() && el.kids.is_empty() {
            rest.push_str(" />");
            return (tag, rest);
        }
        rest.push('>');
        rest.push_str(&escape(&el.text));
        for kid in &el.kids {
            if kid.tag.is_empty() {
                rest.push_str(&format!("<!--{}-->", kid.text));
            } else {
                let (tag, body) = write(kid, known, used);
                rest.push_str(&format!("<{tag}{body}"));
            }
            rest.push_str(&escape(&kid.tail));
        }
        rest.push_str(&format!("</{tag}>"));
        (tag, rest)
    }
    let mut used = Scope::new();
    let (tag, body) = write(root, known, &mut used);
    used.sort();
    let bind = |row: &(String, String)| format!(" xmlns:{}=\"{}\"", row.0, escape(&row.1));
    format!("<{tag}{}{body}", used.iter().map(bind).collect::<String>())
}

// The profile.

/// The cores of one socket for `vcpus` split into cores of `threads`.
fn cores(vcpus: i64, threads: i64) -> Outcome<i64> {
    if threads < 1 || vcpus < threads || vcpus % threads != 0 {
        return Err(
            format!("{vcpus} vCPUs cannot be split into cores of {threads} threads").into(),
        );
    }
    Ok(vcpus / threads)
}

fn vcpu_count(root: &El) -> Option<i64> {
    let count = root.find("vcpu")?.text.trim();
    let digits = count.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| count.parse().ok()).flatten()
}

/// [vm.looking_glass].serial_log for one domain ("" = off), only ever under /var/log/libvirt.
fn serial_log_path(cfg: &Table, domain: &str) -> Outcome<String> {
    let template = text(cfg, "serial_log");
    if template.is_empty() {
        return Ok(template);
    }
    let plain = |c: char| c.is_ascii_alphanumeric() || "_.+-".contains(c);
    if domain.is_empty() || !domain.chars().all(plain) {
        return Err(format!("domain name {domain:?} cannot name a serial log file").into());
    }
    let mut parts = Vec::new();
    let path = template.replace("{domain}", domain);
    for part in path.split('/').filter(|part| !matches!(*part, "" | ".")) {
        if part == ".." {
            parts.pop();
        } else {
            parts.push(part);
        }
    }
    let clean = format!("/{}", parts.join("/"));
    if !path.starts_with('/') || !clean.starts_with("/var/log/libvirt/") || clean.contains('{') {
        return Err(format!(
            "[vm.looking_glass].serial_log {template:?} must resolve under /var/log/libvirt/"
        )
        .into());
    }
    Ok(clean)
}

/// A server that keeps `old`'s attributes and children except the SSOT-owned `fixed` ones, its
/// socket (a listen of its own) and its <listen> children, rebuilt as one address listen.
fn graphics_from(old: Option<&El>, kind: &str, fixed: &[(&str, &str)], listen: &str) -> El {
    let mut new = El::new("graphics", &[("type", kind)]);
    for (name, value) in old.iter().flat_map(|old| &old.attrs) {
        if name != "type" && name != "socket" {
            new.set(name, value);
        }
    }
    for (name, value) in fixed {
        new.set(name, value);
    }
    let address = [("type", "address"), ("address", listen)];
    new.kids.push(El::new("listen", &address));
    let kept = old.iter().flat_map(|old| &old.kids);
    new.kids
        .extend(kept.filter(|kid| kid.tag != "listen").cloned());
    new
}

/// `source` with the profile applied (idempotent). `password` None keeps the VNC console's own,
/// "" removes it.
fn apply_profile(
    source: &str,
    cfg: &Table,
    vcpus: Option<i64>,
    password: Option<&str>,
) -> Outcome<String> {
    const BEFORE_VCPU: &str = "name uuid title description metadata memory currentMemory";
    const BEFORE_CPU: &str = "vcpu vcpus iothreads cputune numatune resource sysinfo os features";
    let (mut root, known) = parse_xml(source)?;
    if root.tag != "domain" {
        return Err("not a libvirt <domain> document".into());
    }
    let threads = int(cfg, "threads_per_core")?;

    if let Some(count) = vcpus {
        if root.find("vcpu").is_none() {
            let at = root.after(BEFORE_VCPU);
            root.insert(at, El::new("vcpu", &[("placement", "static")]));
        }
        root.child("vcpu", 0).text = count.to_string();
    }
    let count = vcpu_count(&root).ok_or("domain has no <vcpu> count and none was given")?;
    let cores = cores(count, threads)?.to_string();

    let at = root.after(BEFORE_VCPU).max(root.after(BEFORE_CPU));
    let cpu = root.child("cpu", at);
    cpu.set("mode", "host-passthrough");
    cpu.unset("match");
    cpu.kids.retain(|kid| kid.tag != "model");
    let topology = cpu.child("topology", 0);
    let clusters = topology.get("clusters").is_some();
    topology.reset(&[("sockets", "1"), ("dies", "1")]);
    if clusters {
        topology.set("clusters", "1");
    }
    topology.set("cores", &cores);
    topology.set("threads", &threads.to_string());
    if on(cfg, "topoext") {
        let wanted = |kid: &El| kid.tag == "feature" && kid.is("name", "topoext");
        let at = cpu.kids.iter().position(wanted).unwrap_or_else(|| {
            let at = cpu.at("topology").unwrap_or(0) + 1 + cpu.all("cache").count();
            cpu.insert(at, El::new("feature", &[]));
            at.min(cpu.kids.len() - 1)
        });
        cpu.kids[at].reset(&[("policy", "require"), ("name", "topoext")]);
        let mut seen = false;
        cpu.kids
            .retain(|kid| !wanted(kid) || !std::mem::replace(&mut seen, true));
    }

    let at = root.at("cpu").unwrap_or(0) + 1;
    let clock = root.child("clock", at);
    for name in ["adjustment", "basis", "timezone"] {
        clock.unset(name);
    }
    clock.set("offset", &text(cfg, "clock_offset"));

    let domain = root.find("name").map_or("", |el| &el.text).to_owned();
    let at = root.kids.len();
    let devices = root.child("devices", at);
    let index = |devices: &El, tag: &str| devices.at(tag).unwrap_or(0);

    let listen = text(cfg, "spice_listen");
    let port = int(cfg, "spice_port")?.to_string();
    let old = |kind: &str| {
        let mut servers = devices.all("graphics");
        servers.find(|el| el.is("type", kind)).cloned()
    };
    let (old_spice, old_vnc) = (old("spice"), old("vnc"));
    let at = devices.at("graphics").unwrap_or(devices.kids.len());
    devices.kids.retain(|kid| kid.tag != "graphics");
    let fixed = [("port", &*port), ("autoport", "no"), ("listen", &*listen)];
    devices.insert(
        at,
        graphics_from(old_spice.as_ref(), "spice", &fixed, &listen),
    );

    let name = text(cfg, "spice_channel");
    let agent = |kid: &El| kid.tag == "channel" && kid.is("type", "spicevmc");
    let mut seen = false;
    devices.kids.retain(|kid| {
        if agent(kid) {
            return !std::mem::replace(&mut seen, true);
        }
        let target = kid.find("target").filter(|_| kid.tag == "channel");
        !target.is_some_and(|target| target.is("name", &name))
    });
    if !seen {
        let at = index(devices, "graphics");
        devices.insert(at, El::new("channel", &[("type", "spicevmc")]));
    }
    if let Some(channel) = devices.kids.iter_mut().find(|kid| agent(kid)) {
        let target = [("type", "virtio"), ("name", &*name)];
        channel.child("target", 0).reset(&target);
    }

    if devices.find("sound").is_none() {
        let model = text(cfg, "sound_model");
        let at = index(devices, "graphics") + 1;
        devices.insert(at, El::new("sound", &[("model", &*model)]));
    }
    let audio_id = devices.find("audio").and_then(|el| el.get("id"));
    let audio_id = audio_id.unwrap_or("1").to_owned();
    let backend = on(cfg, "spice_audio");
    let backend = if backend { "spice" } else { "none" };
    let at = devices.after("sound");
    let audio = devices.child("audio", at);
    audio.kids.clear();
    audio.reset(&[("id", &*audio_id), ("type", backend)]);
    let mut seen = false;
    devices
        .kids
        .retain(|kid| kid.tag != "audio" || !std::mem::replace(&mut seen, true));
    for sound in devices.kids.iter_mut().filter(|kid| kid.tag == "sound") {
        if sound.find("audio").is_some() {
            sound.child("audio", 0).reset(&[("id", &*audio_id)]);
        }
    }

    let name = text(cfg, "shm_name");
    let framebuffer = |kid: &El| kid.tag == "shmem" && kid.is("name", &name);
    if !devices.kids.iter().any(framebuffer) {
        devices.kids.push(El::new("shmem", &[("name", &*name)]));
    }
    if let Some(shmem) = devices.kids.iter_mut().find(|kid| framebuffer(kid)) {
        shmem.child("model", 0).reset(&[("type", "ivshmem-plain")]);
        let size = shmem.child("size", 1);
        size.reset(&[("unit", "M")]);
        size.text = int(cfg, "shm_size_mb")?.to_string();
    }

    if on(cfg, "vnc_console") {
        let listen = text(cfg, "vnc_listen");
        let mut fixed = vec![("listen", &*listen)];
        // A VNC port the operator pinned stays, unless it is the SPICE port.
        let pinned = old_vnc.as_ref().filter(|old| !old.is("autoport", "yes"));
        let pinned = pinned.and_then(|old| old.get("port"));
        if pinned.is_none_or(|pin| ["", "-1", &*port].contains(&pin)) {
            fixed.extend([("port", "-1"), ("autoport", "yes")]);
        }
        let mut vnc = graphics_from(old_vnc.as_ref(), "vnc", &fixed, &listen);
        match password {
            Some("") => vnc.unset("passwd"),
            Some(password) => vnc.set("passwd", password),
            None => {}
        }
        let at = index(devices, "graphics") + 1;
        devices.insert(at, vnc);
    }

    let log = serial_log_path(cfg, &domain)?;
    if !log.is_empty() {
        let console = |kid: &El| {
            let kind = kid.get("type").unwrap_or_default();
            kid.tag == "serial" && ["pty", "file", "unix"].contains(&kind)
        };
        if !devices.kids.iter().any(console) {
            let mut serial = El::new("serial", &[("type", "pty")]);
            let target = [("type", "isa-serial"), ("port", "0")];
            serial.kids.push(El::new("target", &target));
            devices.kids.push(serial);
        }
        if let Some(serial) = devices.kids.iter_mut().find(|kid| console(kid)) {
            serial.kids.retain(|kid| kid.tag != "log");
            let at = serial.at("source").map_or(0, |source| source + 1);
            serial.insert(at, El::new("log", &[("file", &*log), ("append", "on")]));
        }
    }

    root.indent(0);
    let declared = source.trim_start().starts_with("<?xml");
    let head = if declared {
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"
    } else {
        ""
    };
    Ok(format!("{head}{}\n", print_xml(&root, &known)))
}

/// What keeps `source` from matching the profile. `password` None leaves the VNC password unchecked.
fn profile_problems(
    source: &str,
    cfg: &Table,
    vcpus: Option<i64>,
    password: Option<&str>,
) -> Outcome<Vec<String>> {
    let (root, _) = parse_xml(source)?;
    let mut bad = Vec::new();
    let none = El::default();
    let devices = root.find("devices").unwrap_or(&none);
    let cpu = root.find("cpu").unwrap_or(&none);

    let have = vcpu_count(&root);
    if let Some(want) = vcpus.filter(|want| have != Some(*want)) {
        let have = have.map_or("None".into(), |count| count.to_string());
        bad.push(format!("<vcpu> is {have}, SSOT says {want}"));
    }
    let threads = int(cfg, "threads_per_core")?;
    let split = cores(have.unwrap_or(0), threads);
    if let Err(error) = &split {
        bad.push(error.to_string());
    }
    if !cpu.is("mode", "host-passthrough") {
        bad.push("cpu mode is not host-passthrough".into());
    }
    if let Ok(cores) = split {
        let want = [
            ("sockets", 1),
            ("dies", 1),
            ("cores", cores),
            ("threads", threads),
        ];
        let topology = cpu.find("topology").unwrap_or(&none);
        if !want
            .iter()
            .all(|row| topology.is(row.0, &row.1.to_string()))
        {
            let want = want.map(|row| format!("'{}': {}", row.0, row.1)).join(", ");
            bad.push(format!("cpu topology is not {{{want}}}"));
        }
    }
    let required = |el: &El| el.is("name", "topoext") && el.is("policy", "require");
    if on(cfg, "topoext") && !cpu.all("feature").any(required) {
        bad.push("cpu lacks <feature policy='require' name='topoext'/>".into());
    }
    let offset = text(cfg, "clock_offset");
    if !root
        .find("clock")
        .is_some_and(|el| el.is("offset", &offset))
    {
        bad.push(format!("clock offset is not {offset}"));
    }

    let servers = |kind: &'static str| -> Vec<&El> {
        let servers = devices.all("graphics");
        servers.filter(|el| el.is("type", kind)).collect()
    };
    let (spices, vncs) = (servers("spice"), servers("vnc"));
    let port = int(cfg, "spice_port")?.to_string();
    let listen = text(cfg, "spice_listen");
    match spices[..] {
        [spice] => {
            let fixed = spice.is("port", &port) && spice.is("autoport", "no");
            if !fixed || !spice.is("listen", &listen) {
                bad.push(format!("SPICE is not on {listen}:{port} with autoport=no"));
            }
        }
        _ => bad.push("graphics does not have exactly one SPICE server".into()),
    }
    if on(cfg, "vnc_console") {
        let listen = text(cfg, "vnc_listen");
        if vncs.len() != 1 || !vncs[0].is("listen", &listen) {
            bad.push(format!("expected one VNC console on {listen}"));
        }
        if let [vnc] = vncs[..] {
            if !vnc.is("autoport", "yes") && vnc.is("port", &port) {
                bad.push("VNC console is pinned to the SPICE port".into());
            }
            if password.is_some_and(|want| vnc.get("passwd").unwrap_or_default() != want) {
                bad.push(
                    "VNC console password does not match [vm.looking_glass].vnc_passwd_file".into(),
                );
            }
        }
    } else if !vncs.is_empty() {
        bad.push("VNC console present but [vm.looking_glass] vnc_console is false".into());
    }
    if devices.all("graphics").count() != spices.len() + vncs.len() {
        bad.push("unexpected graphics types besides SPICE/VNC".into());
    }

    let name = text(cfg, "spice_channel");
    let channels = devices
        .all("channel")
        .filter(|el| el.is("type", "spicevmc"));
    let channels: Vec<_> = channels.collect();
    let named = |el: &&El| el.find("target").is_some_and(|el| el.is("name", &name));
    if channels.len() != 1 || !channels.iter().all(named) {
        let found = channels.len();
        bad.push(format!(
            "expected exactly one spicevmc channel {name}, found {found}"
        ));
    }
    let backend = on(cfg, "spice_audio");
    let backend = if backend { "spice" } else { "none" };
    let audio: Vec<_> = devices.all("audio").collect();
    if audio.len() != 1 || !audio[0].is("type", backend) {
        bad.push(format!("audio backend is not a single type={backend}"));
    }
    if devices.find("sound").is_none() {
        bad.push("no sound device".into());
    }

    let name = text(cfg, "shm_name");
    let size = int(cfg, "shm_size_mb")?.to_string();
    let shmem = devices.all("shmem").filter(|el| el.is("name", &name));
    match shmem.collect::<Vec<_>>()[..] {
        [shmem] => {
            let plain = |el: &El| el.is("type", "ivshmem-plain");
            let sized = |el: &El| el.is("unit", "M") && el.text.trim() == size;
            if !shmem.find("model").is_some_and(plain) || !shmem.find("size").is_some_and(sized) {
                bad.push(format!("shmem is not ivshmem-plain {size}M"));
            }
        }
        _ => bad.push(format!("no <shmem name='{name}'>")),
    }

    let log = serial_log_path(cfg, root.find("name").map_or("", |el| &el.text))?;
    let mut logs = devices.all("serial").flat_map(|serial| serial.all("log"));
    if !log.is_empty() && !logs.any(|el| el.is("file", &log)) {
        bad.push(format!(
            "no host serial log: <serial> lacks <log file='{log}'/> ([vm.looking_glass].serial_log)"
        ));
    }
    Ok(bad)
}

// Client configuration and files.

type Section = (&'static str, Vec<(&'static str, String)>);

fn client_options(cfg: &Table) -> Outcome<Vec<Section>> {
    let yes = |on: bool| if on { "yes" } else { "no" }.to_owned();
    let follow = on(cfg, "client_set_guest_res");
    // The client refuses to start with both resize modes; the guest that follows the window wins.
    let resize = on(cfg, "client_auto_resize") && !follow;
    Ok(vec![
        ("app", vec![("shmFile", text(cfg, "shm_path"))]),
        (
            "win",
            vec![
                ("autoResize", yes(resize)),
                ("setGuestRes", yes(follow)),
                ("keepAspect", yes(on(cfg, "client_keep_aspect"))),
            ],
        ),
        (
            "egl",
            vec![("scale", int(cfg, "client_egl_scale")?.to_string())],
        ),
        (
            "spice",
            vec![
                ("enable", yes(true)),
                ("host", text(cfg, "spice_listen")),
                ("port", int(cfg, "spice_port")?.to_string()),
                ("audio", yes(on(cfg, "spice_audio"))),
            ],
        ),
    ])
}

fn client_args(cfg: &Table) -> Outcome<Vec<String>> {
    let sections = client_options(cfg)?;
    let args = sections.iter().flat_map(|(section, rows)| {
        rows.iter()
            .map(move |(key, value)| format!("{section}:{key}={value}"))
    });
    Ok(args.collect())
}

fn client_ini(cfg: &Table) -> Outcome<String> {
    let mut out = "; Generated from mios.toml [vm.looking_glass] by \
                   /usr/libexec/mios/vfio/setup-looking-glass.py --write-client-ini.\n\
                   ; Edit the SSOT, not this file.\n"
        .to_owned();
    for (section, rows) in client_options(cfg)? {
        out.push_str(&format!("\n[{section}]\n"));
        for (key, value) in rows {
            out.push_str(&format!("{key}={value}\n"));
        }
    }
    Ok(out)
}

fn parent(path: &Path) -> &Path {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    dir.unwrap_or(Path::new("."))
}

/// `content` flushed to disk in a temporary file beside `path`, removed unless it is published.
fn staged(path: &Path, content: &str, mode: u32) -> std::io::Result<tempfile::NamedTempFile> {
    let mut file = tempfile::Builder::new()
        .prefix(".lg-")
        .tempfile_in(parent(path))?;
    file.write_all(content.as_bytes())?;
    let handle = file.as_file();
    handle.set_permissions(fs::Permissions::from_mode(mode))?;
    handle.sync_all()?;
    Ok(file)
}

fn sync_dir(path: &Path) {
    let _ = fs::File::open(parent(path)).and_then(|dir| dir.sync_all());
}

fn write_atomic(path: &Path, content: &str, mode: u32) -> Outcome<()> {
    let named = |error: std::io::Error| format!("{}: {error}", path.display());
    fs::create_dir_all(parent(path)).map_err(named)?;
    let file = staged(path, content, mode).map_err(named)?;
    file.persist(path).map_err(|error| named(error.error))?;
    sync_dir(path);
    Ok(())
}

/// VNC authentication keys DES with the password, so only 8 characters count.
const VNC_PASSWD_MAX: usize = 8;

fn trusted_owner(meta: &fs::Metadata) -> bool {
    // SAFETY: geteuid has no preconditions.
    meta.uid() == 0 || meta.uid() == unsafe { libc::geteuid() }
}

fn random_password() -> std::io::Result<String> {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut source = fs::File::open("/dev/urandom")?;
    let mut out = String::new();
    while out.len() < VNC_PASSWD_MAX {
        let mut byte = [0];
        source.read_exact(&mut byte)?;
        let index = usize::from(byte[0]);
        // Bytes past the last whole multiple would favour the first letters.
        if index < 256 - 256 % ALPHABET.len() {
            out.push(char::from(ALPHABET[index % ALPHABET.len()]));
        }
    }
    Ok(out)
}

/// The VNC console password from the owner-only file the SSOT names: "" when the console or the
/// password is off, None when this account cannot read or create it. A missing file is generated.
fn vnc_password(cfg: &Table, create: bool) -> Outcome<Option<String>> {
    let name = text(cfg, "vnc_passwd_file");
    if !on(cfg, "vnc_console") || name.is_empty() {
        return Ok(Some(String::new()));
    }
    let path = Path::new(&name);
    // O_NONBLOCK: a FIFO is refused below instead of hanging the open.
    let opened = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let mut file = match opened {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return if create {
                generate_password(cfg, path)
            } else {
                Ok(None)
            };
        }
        Err(error) if error.kind() == ErrorKind::PermissionDenied => return Ok(None),
        Err(error) => return Err(format!("refusing VNC password file {name}: {error}").into()),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || !trusted_owner(&meta) {
        return Err(format!(
            "{name} is not a regular file owned by root or this user; refusing it"
        )
        .into());
    }
    if meta.mode() & 0o077 != 0 {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    let mut content = Vec::new();
    file.read_to_end(&mut content)?;
    let password = content.trim_ascii();
    if !(1..=VNC_PASSWD_MAX).contains(&password.len()) || !password.iter().all(u8::is_ascii_graphic)
    {
        return Err(format!(
            "{name} must hold 1-{VNC_PASSWD_MAX} printable ASCII characters \
             (VNC authentication ignores anything longer)"
        )
        .into());
    }
    Ok(Some(password.iter().copied().map(char::from).collect()))
}

fn generate_password(cfg: &Table, path: &Path) -> Outcome<Option<String>> {
    let dir = parent(path);
    let prepare = || -> std::io::Result<_> {
        if !dir.is_dir() {
            fs::create_dir_all(parent(dir))?;
            match fs::DirBuilder::new().mode(0o700).create(dir) {
                Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
                _ => {}
            }
        }
        let meta = fs::metadata(dir)?;
        if !trusted_owner(&meta) || meta.mode() & 0o022 != 0 {
            return Ok(None);
        }
        let password = random_password()?;
        let file = staged(path, &format!("{password}\n"), 0o600)?;
        Ok(Some((password, file)))
    };
    let (password, file) = match prepare() {
        Ok(Some(ready)) => ready,
        Ok(None) => {
            return Err(format!(
                "{} is not owned by root/us or is group/other-writable; \
                 refusing to keep the VNC password there",
                dir.display()
            )
            .into())
        }
        Err(error) if error.kind() == ErrorKind::PermissionDenied => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", dir.display()).into()),
    };
    // A hard link publishes the whole file or fails because another run won.
    match fs::hard_link(file.path(), path) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => return vnc_password(cfg, false),
        other => other?,
    }
    drop(file);
    sync_dir(path);
    eprintln!(
        "[looking-glass] generated the VNC console password in {} (0600)",
        path.display()
    );
    Ok(Some(password))
}

// Framebuffer size.

/// MiB the guest display driver needs for one mode: three frames of 256-byte aligned rows plus
/// 4 MiB, rounded up to a power of two (upstream's "Determining memory").
fn idd_required_mb(width: i64, height: i64) -> i64 {
    let pitch = (width * 4 + 255) / 256 * 256;
    let need = pitch * height * 3 + (4 << 20);
    let mib = (need + (1 << 20) - 1) >> 20;
    u64::try_from(mib).map_or(1, |mib| mib.next_power_of_two() as i64)
}

/// Every compositor output in physical pixels, the largest mode a fullscreen client asks for.
fn host_modes() -> Vec<Json> {
    let read = || -> Option<Vec<Json>> {
        let limit = Some(Duration::from_secs(5));
        let done = support::run(&["hyprctl", "monitors", "-j"], None, limit).ok()?;
        let Json::List(rows) = Json::parse(&String::from_utf8_lossy(&done.stdout)).ok()? else {
            return None;
        };
        let mode = |row: &Json| {
            let size = |key: &str| match row.get(key) {
                Some(Json::Float(value)) => Some(Json::Int(*value as i64)),
                other => other.filter(|v| matches!(v, Json::Int(_))).cloned(),
            };
            let name = row.get("name").cloned().unwrap_or(Json::Null);
            let scale = row.get("scale").cloned().unwrap_or(Json::Int(1));
            Some(Json::Dict(vec![
                ("name".into(), name),
                ("width".into(), size("width")?),
                ("height".into(), size("height")?),
                ("scale".into(), scale),
            ]))
        };
        rows.iter().map(mode).collect()
    };
    read().unwrap_or_default()
}

/// The configured size, the size the modes need, and the report.
fn shm_check(cfg: &Table, modes: Vec<Json>) -> Outcome<(i64, i64, Json)> {
    let side = |mode: &Json, key: &str| match mode.get(key) {
        Some(Json::Int(value)) => *value,
        _ => 0,
    };
    let need = modes
        .iter()
        .map(|mode| idd_required_mb(side(mode, "width"), side(mode, "height")));
    let need = need.max().unwrap_or(0);
    let have = int(cfg, "shm_size_mb")?;
    let report = Json::Dict(vec![
        ("shm_size_mb".into(), Json::Int(have)),
        ("required_mb".into(), Json::Int(need)),
        ("modes".into(), Json::List(modes)),
        ("ok".into(), Json::Bool(have >= need)),
    ]);
    Ok((have, need, report))
}

// Guest display driver.

/// The upstream commit the installed client was built from.
fn client_commit(cfg: &Table) -> Outcome<String> {
    let record = fs::read_to_string(text(cfg, "build_record")).unwrap_or_default();
    let record = Json::parse(&record).unwrap_or(Json::Null);
    let commit = record.get("commit").and_then(Json::as_str);
    let hex =
        |sha: &&str| sha.len() == 40 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if let Some(sha) = commit.filter(hex) {
        return Ok(sha.into());
    }
    let limit = Some(Duration::from_secs(10));
    let done = support::run(&[&text(cfg, "client"), "--version"], None, limit);
    let out = done.map_or(Vec::new(), |done| done.stdout);
    let version = Regex::new(r"Looking Glass \(B\d+[^)]*-g([0-9a-f]{7,})\+?\)")?;
    let found = version
        .captures(&String::from_utf8_lossy(&out))
        .map(|m| m[1].to_owned());
    Ok(found.ok_or(
        "the client's upstream commit is unknown (no build record, release build); \
         rebuild it with automation/69-bake-lookingglass-client.sh",
    )?)
}

/// curl, because the answer needed from the second request is its redirect target, not its body.
fn curl(url: &str, more: &[&str]) -> Outcome<String> {
    let mut argv = vec!["curl", "-q", "-sSf", "--proto", "=http,https"];
    argv.extend(["--connect-timeout", "30", "--speed-limit", "1"]);
    argv.extend(["--speed-time", "30", "-A", "MiOS setup-looking-glass"]);
    argv.extend(more);
    argv.extend(["--url", url]);
    let done = support::run(&argv, None, None).map_err(|error| format!("curl: {error}"))?;
    if done.code != 0 {
        let reason = String::from_utf8_lossy(&done.stderr);
        return Err(format!("{url}: {}", reason.trim()).into());
    }
    Ok(String::from_utf8_lossy(&done.stdout).into_owned())
}

struct Plan {
    commit: String,
    version: String,
    url: String,
    sha256: String,
    signer: String,
}

impl Plan {
    fn json(&self) -> String {
        let row = |key: &str, value: &str| (key.to_owned(), Json::Str(value.into()));
        Json::Dict(vec![
            row("commit", &self.commit),
            row("version", &self.version),
            row("url", &self.url),
            row("sha256", &self.sha256),
            row("signer", &self.signer),
        ])
        .dumps(false, true)
    }
}

/// The published driver build of the client's commit, with the SHA-256 its redirect carries.
fn idd_plan(cfg: &Table) -> Outcome<Plan> {
    let commit = client_commit(cfg)?;
    let base = text(cfg, "idd_downloads");
    let page = curl(&base, &["-L", "--max-redirs", "10"])?;
    let build = Regex::new(r"/artifact/(B\d+[\w.]*-\d+-([0-9a-f]{7,40}))/idd")?;
    let builds = build.captures_iter(&page).filter(|m| {
        let hash = &m[2];
        commit.starts_with(hash) || hash.starts_with(&commit)
    });
    let version = builds.map(|m| m[1].to_owned()).min().ok_or_else(|| {
        format!(
            "no signed upstream IDD build for commit {commit} on {base} (yet); \
             the client and guest must come from the same commit"
        )
    })?;
    let host = base.find("://").map_or(0, |at| at + 3);
    let origin = base[host..]
        .find('/')
        .map_or(&*base, |at| &base[..host + at]);
    let url = format!("{origin}/artifact/{version}/idd");
    let target = curl(&url, &["-o", "/dev/null", "-w", "%{redirect_url}"])?;
    let digest = Regex::new(r"/artifact/file/idd/([0-9a-f]{64})/")?;
    let sha256 = digest
        .captures(&target)
        .map(|m| m[1].to_owned())
        .ok_or_else(|| format!("{url} did not publish a SHA-256 (redirect: {target:?})"))?;
    Ok(Plan {
        commit,
        version,
        url,
        sha256,
        signer: text(cfg, "idd_signer"),
    })
}

/// The guest script's directory-securing function, without its comments.
fn protect_dir_function(script: &str) -> Outcome<String> {
    let block = Regex::new(r"(?ms)^# BEGIN Protect-MiOSDir.*?$(.*?)^# END Protect-MiOSDir")?;
    let block = block
        .captures(script)
        .ok_or("guest script lacks the Protect-MiOSDir block")?;
    let lines = block[1]
        .lines()
        .map(|line| line.split("   # ").next().unwrap_or_default().trim())
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    Ok(lines.collect::<Vec<_>>().join("\n"))
}

/// PowerShell commands that stage the guest script and run it with the plan bound. WinRM passes
/// each through one bounded command line, so the script travels in chunks.
fn guest_commands(cfg: &Table, plan: &Plan) -> Outcome<Vec<String>> {
    const STAGE: &str = r"$env:ProgramData + '\MiOS\looking-glass\mios-looking-glass-idd.b64'";
    const CHUNK: usize = 2000;
    if !on(cfg, "guest_mirror_task") {
        return Err("[windows.xbox.provision].mirror_task is not set: \
                    the guest display-mirror task has no SSOT path"
            .into());
    }
    let path = text(cfg, "guest_script");
    let script = fs::read_to_string(&path).map_err(|error| format!("{path}: {error}"))?;
    let script = script.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    // The directory is admin-only before anything is written: %ProgramData% lets a standard user
    // create it first and swap the staged script before the elevated run.
    let mut commands = vec![format!(
        "{}\n$ErrorActionPreference = 'Stop'; \
         Protect-MiOSDir (Join-Path $env:ProgramData 'MiOS') $true $false; \
         $f = {STAGE}; Protect-MiOSDir (Split-Path $f); \
         Set-Content -NoNewline -Encoding ascii -Path $f -Value ''",
        protect_dir_function(&script)?
    )];
    let blob = STANDARD.encode(&script);
    for at in (0..blob.len()).step_by(CHUNK) {
        let part = &blob[at..blob.len().min(at + CHUNK)];
        commands.push(format!(
            "Add-Content -NoNewline -Encoding ascii -Path ({STAGE}) -Value '{part}'"
        ));
    }
    let quote = |value: &str| format!("'{}'", value.replace('\'', "''"));
    let legacy = strings(cfg, "guest_legacy_mirror_tasks");
    let legacy: Vec<_> = legacy.iter().map(|task| quote(task)).collect();
    commands.push(format!(
        "$s = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String([IO.File]::ReadAllText({STAGE}))); \
         & ([scriptblock]::Create($s)) -Url {} -Sha256 {} -Version {} -Signer {} \
         -ExclusiveMonitor {} -MirrorDisplays {} -MirrorTask {} -LegacyMirrorTasks @({})",
        quote(&plan.url),
        quote(&plan.sha256),
        quote(&plan.version),
        quote(&plan.signer),
        i32::from(on(cfg, "idd_exclusive")),
        i32::from(on(cfg, "mirror_displays")),
        quote(&text(cfg, "guest_mirror_task")),
        legacy.join(", ")
    ));
    Ok(commands)
}

fn env_or(name: &str, cfg: &Table, key: &str) -> String {
    let set = env::var(name).ok().filter(|value| !value.is_empty());
    set.unwrap_or_else(|| text(cfg, key))
}

/// The guest login is the SSOT credential rendered into the answer file; only the file's place
/// can be overridden.
fn winrm_credentials(cfg: &Table) -> Outcome<(String, String)> {
    let mut path = PathBuf::from(env_or("LG_ANSWERFILE", cfg, "winrm_answerfile"));
    if !path.is_file() {
        let wanted = path.file_name().unwrap_or_default().to_ascii_lowercase();
        let files = fs::read_dir(parent(&path)).into_iter().flatten().flatten();
        let mut files = files.map(|entry| entry.path());
        let same = |p: &PathBuf| {
            p.file_name()
                .is_some_and(|n| n.to_ascii_lowercase() == wanted)
        };
        path = files.find(same).unwrap_or(path);
    }
    let shown = path.display();
    let source = fs::read_to_string(&path).map_err(|error| format!("{shown}: {error}"))?;
    let (root, _) = parse_xml(&source).map_err(|error| format!("{shown}: {error}"))?;
    let tag = |name: &str| format!("{{urn:schemas-microsoft-com:unattend}}{name}");
    let account = root.descendant(&tag("LocalAccount")).ok_or_else(|| {
        format!("no LocalAccount in {shown}; render the answer file from the SSOT credential")
    })?;
    let field = |names: &[&str]| {
        let found = names
            .iter()
            .try_fold(account, |el, name| el.find(&tag(name)));
        found.map_or(String::new(), |el| el.text.clone())
    };
    let mut password = field(&["Password", "Value"]);
    if field(&["Password", "PlainText"]).to_lowercase() == "false" {
        // The decoder's own message would quote the value.
        let decoded = STANDARD.decode(password.trim()).ok();
        let units = decoded.map(|bytes| {
            let units = bytes
                .chunks(2)
                .map(|c| u16::from_le_bytes([c[0], *c.get(1).unwrap_or(&0)]));
            units.collect::<Vec<_>>()
        });
        let plain = units.and_then(|units| String::from_utf16(&units).ok());
        password = plain
            .and_then(|plain| plain.strip_suffix("Password").map(str::to_owned))
            .ok_or("unsupported answer-file password encoding")?;
    }
    Ok((field(&["Name"]), password))
}

fn winrm_endpoint(cfg: &Table, domain: &str) -> Outcome<String> {
    if let Some(set) = env::var("LG_WINRM_ENDPOINT").ok().filter(|v| !v.is_empty()) {
        return Ok(set);
    }
    let address = Regex::new(r"ipv4\s+(\d+\.\d+\.\d+\.\d+)")?;
    for source in ["lease", "arp", "agent"] {
        let done = virsh_any(cfg, &["domifaddr", domain, "--source", source])?;
        if let Some(found) = address.captures(&String::from_utf8_lossy(&done.stdout)) {
            let port = int(cfg, "winrm_port")?;
            return Ok(format!("http://{}:{port}/wsman", &found[1]));
        }
    }
    Err(format!("no IPv4 address for {domain}; set LG_WINRM_ENDPOINT").into())
}

/// WinRM needs NTLM message encryption, which the guest-provisioning interpreter's library has.
/// The login arrives on stdin and is never printed.
const WINRM_BRIDGE: &str = r#"
import json, sys
job = json.load(sys.stdin)
try:
    import winrm
except ImportError:
    sys.exit("[looking-glass] pywinrm is not available (set LG_WINRM_PYTHON to an interpreter that has it)")
try:
    session = winrm.Session(job["endpoint"], auth=(job["user"], job["password"]), transport="ntlm",
                            operation_timeout_sec=60, read_timeout_sec=90)
    for command in job["commands"]:
        result = session.run_ps(command)
        sys.stdout.write(result.std_out.decode(errors="replace"))
        sys.stdout.flush()
        if result.status_code:
            sys.stderr.write(result.std_err.decode(errors="replace"))
            sys.exit(int(result.status_code))
except Exception as error:
    detail = f"{type(error).__name__}: {error}"
    sys.exit("[looking-glass] WinRM " + (detail.replace(job["password"], "<redacted>") if job["password"] else detail))
"#;

/// Install the driver build of the client's commit in the running guest; the guest script skips a
/// version that is already installed.
fn provision_guest(cfg: &Table, domain: &str, dry_run: bool) -> Outcome<i32> {
    let plan = idd_plan(cfg)?;
    println!(
        "[looking-glass] client commit {} -> IDD {} {} sha256 {}",
        plan.commit, plan.version, plan.url, plan.sha256
    );
    let commands = guest_commands(cfg, &plan)?;
    if dry_run {
        println!("{}", plan.json());
        return Ok(0);
    }
    if domain_state(cfg, domain)? != "running" {
        return Err(format!("{domain} is not running").into());
    }
    let endpoint = winrm_endpoint(cfg, domain)?;
    let (user, password) = winrm_credentials(cfg)?;
    let job = serde_json::json!({
        "endpoint": endpoint, "user": user, "password": password, "commands": commands,
    });
    let named = env_or("LG_WINRM_PYTHON", cfg, "winrm_python");
    let python = which(&named).map_or("python3".into(), |path| path.display().to_string());
    let mut bridge = Command::new(&python);
    bridge
        .args(["-I", "-c", WINRM_BRIDGE])
        .stdin(std::process::Stdio::piped());
    // Stopping this tool stops the guest commands too.
    // SAFETY: prctl is async-signal-safe and touches no memory.
    unsafe {
        bridge.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let mut child = bridge
        .spawn()
        .map_err(|error| format!("{python}: {error}"))?;
    if let Some(mut pipe) = child.stdin.take() {
        // An interpreter that died early is reported by its exit status.
        let _ = pipe.write_all(job.to_string().as_bytes());
    }
    Ok(child.wait()?.code().unwrap_or(1))
}

// Commands on this host.

/// The executable `name` is, or that PATH finds.
fn which(name: &str) -> Option<PathBuf> {
    let runs = |path: &PathBuf| {
        fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
    };
    let path = env::var_os("PATH").unwrap_or_default();
    // Joining an absolute name replaces the directory.
    env::split_paths(&path).map(|dir| dir.join(name)).find(runs)
}

fn checked(argv: &[&str]) -> Outcome<()> {
    let status = Command::new(argv[0]).args(&argv[1..]).status();
    match status.map_err(|error| format!("{}: {error}", argv[0]))? {
        status if status.success() => Ok(()),
        status => Err(format!("{}: {status}", argv.join(" ")).into()),
    }
}

/// Give the framebuffer's path the type QEMU may map when the policy lacks it, and relabel it.
fn ensure_selinux(cfg: &Table, dry_run: bool) -> Outcome<Vec<String>> {
    let (path, want) = (text(cfg, "shm_path"), text(cfg, "shm_selinux_type"));
    if which("matchpathcon").is_none() || !Path::new("/sys/fs/selinux").is_dir() {
        return Ok(vec!["selinux: not enabled, nothing to do".into()]);
    }
    let mut done = Vec::new();
    let current = support::run(&["matchpathcon", "-n", &path], None, None)?.stdout;
    let current = String::from_utf8_lossy(&current);
    let current = current.trim();
    if !current.contains(&format!(":{want}:")) {
        let was = if current.is_empty() { "none" } else { current };
        done.push(format!(
            "semanage fcontext -a -t {want} {path} (policy default was {was})"
        ));
        if !dry_run {
            checked(&["semanage", "fcontext", "-a", "-t", &want, &path])?;
        }
    }
    if Path::new(&path).exists() {
        done.push(format!("restorecon {path}"));
        if !dry_run {
            checked(&["restorecon", &path])?;
        }
    }
    Ok(done)
}

fn virsh_any(cfg: &Table, args: &[&str]) -> Outcome<Finished> {
    let connect = text(cfg, "connect");
    let argv = [&["virsh", "-c", &*connect], args].concat();
    Ok(support::run(&argv, None, None).map_err(|error| format!("virsh: {error}"))?)
}

fn virsh(cfg: &Table, args: &[&str]) -> Outcome<String> {
    let done = virsh_any(cfg, args)?;
    if done.code != 0 {
        let reason = String::from_utf8_lossy(&done.stderr);
        return Err(format!("virsh {}: {}", args.join(" "), reason.trim()).into());
    }
    Ok(String::from_utf8(done.stdout)?)
}

fn pick_domain(cfg: &Table, asked: &str) -> Outcome<String> {
    if !asked.is_empty() {
        return Ok(asked.into());
    }
    let defined = virsh(cfg, &["list", "--all", "--name"])?;
    let wanted = strings(cfg, "domains");
    let mut found = wanted
        .iter()
        .filter(|name| defined.split_whitespace().any(|have| have == *name));
    Ok(found.next().cloned().ok_or_else(|| {
        let connect = text(cfg, "connect");
        format!("none of [vm.looking_glass].domains {wanted:?} is defined in {connect}")
    })?)
}

fn domain_state(cfg: &Table, domain: &str) -> Outcome<String> {
    Ok(virsh(cfg, &["domstate", domain])?.trim().into())
}

fn apply_domain(
    cfg: &Table,
    domain: &str,
    out_dir: Option<&str>,
    vcpus: Option<i64>,
    dry_run: bool,
) -> Outcome<i32> {
    let dump = ["dumpxml", "--inactive", "--security-info", domain];
    let state = domain_state(cfg, domain)?;
    let current = virsh(cfg, &dump)?;
    let password = vnc_password(cfg, !dry_run)?;
    let password = password.as_deref();
    let new = apply_profile(&current, cfg, vcpus, password)?;
    let problems = profile_problems(&current, cfg, vcpus, password)?;
    let dir = match out_dir.filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => tempfile::Builder::new()
            .prefix("mios-lg-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()?
            .keep(),
    };
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let before = dir.join(format!("{domain}.{stamp}.before.xml"));
    let after = dir.join(format!("{domain}.{stamp}.xml"));
    // Both may carry the console password.
    write_atomic(&before, &current, 0o600)?;
    write_atomic(&after, &new, 0o600)?;
    let (before, after) = (before.display().to_string(), after.display().to_string());
    if which("virt-xml-validate").is_some() {
        let done = support::run(&["virt-xml-validate", &after, "domain"], None, None)?;
        if done.code != 0 {
            return Err(format!(
                "{after} fails virt-xml-validate:\n{}{}",
                String::from_utf8_lossy(&done.stdout),
                String::from_utf8_lossy(&done.stderr)
            )
            .into());
        }
    }
    if problems.is_empty() {
        println!("[looking-glass] {domain} already matches [vm.looking_glass]; rendered {after}");
        return Ok(0);
    }
    for problem in problems {
        println!("[looking-glass] {domain}: {problem}");
    }
    if dry_run {
        println!("[looking-glass] dry run: rendered {after} (before: {before}), not defined");
        return Ok(0);
    }
    if state != "shut off" {
        eprintln!(
            "[looking-glass] {domain} is '{state}': shut it down cleanly first; \
             the live definition was left untouched (rendered {after})"
        );
        return Ok(3);
    }
    virsh(cfg, &["define", &after])?;
    let left = profile_problems(&virsh(cfg, &dump)?, cfg, vcpus, password)?;
    if !left.is_empty() {
        let left = left.join("; ");
        eprintln!("[looking-glass] {domain} redefined but still differs: {left}");
        return Ok(1);
    }
    println!("[looking-glass] {domain} redefined from {after} (previous definition: {before})");
    Ok(0)
}

fn notify(summary: &str, body: &str) {
    if which("notify-send").is_some() {
        let _ = Command::new("notify-send")
            .args(["-a", "MiOS-Xbox", summary, body])
            .status();
    }
}

/// Start the VM when it is not running, wait for its framebuffer, then become the client.
fn launch(cfg: &Table, domain: &str, dry_run: bool) -> Outcome<i32> {
    let client = text(cfg, "client");
    let args = client_args(cfg)?;
    if dry_run {
        let argv = std::iter::once(&client).chain(&args);
        let argv = argv.map(|arg| Json::Str(arg.clone())).collect();
        let row = Json::Dict(vec![
            ("domain".into(), Json::Str(domain.into())),
            ("client".into(), Json::List(argv)),
        ]);
        println!("{}", row.dumps(false, true));
        return Ok(0);
    }
    if on(cfg, "client_set_guest_res") {
        let (have, need, _) = shm_check(cfg, host_modes())?;
        if have < need {
            notify(
                "MiOS-Xbox: IVSHMEM too small",
                &format!(
                    "[vm.looking_glass].shm_size_mb={have} but a fullscreen guest mode \
                     needs {need} MiB; larger modes will be refused"
                ),
            );
        }
    }
    if domain_state(cfg, domain)? != "running" {
        let done = virsh_any(cfg, &["start", domain])?;
        if done.code != 0 {
            let reason = String::from_utf8_lossy(&done.stderr);
            eprint!("{reason}");
            notify(
                &format!("MiOS-Xbox: could not start {domain}"),
                reason.trim(),
            );
            return Ok(done.code);
        }
    }
    let shm = text(cfg, "shm_path");
    let limit = text(cfg, "start_timeout_s").parse::<f64>()?.max(0.0);
    let deadline = Instant::now() + Duration::try_from_secs_f64(limit)?;
    while !Path::new(&shm).exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(500));
    }
    let error = Command::new(&client).args(&args).exec();
    Err(format!("{client}: {error}").into())
}

// Command line.

/// Option, its values (`[X]` may be left out) and its help.
const OPTIONS: &[(&str, &str, &str)] = &[
    ("--verify", "", "Verify IVSHMEM device node and permissions."),
    ("--generate", "", "Generate libvirt domain IVSHMEM XML snippet."),
    ("--generate-qemu", "", "Generate raw QEMU command-line argument snippet."),
    ("--mock", "", "Run verification in mock/synthetic mode."),
    ("--json", "", "Output results in JSON format."),
    ("--size-mb", "MB", "Framebuffer size in MB (default: [vm.looking_glass].shm_size_mb)."),
    ("--shm-path", "PATH", "IVSHMEM memory file (default: [vm.looking_glass].shm_path)."),
    ("--device-node", "PATH", "Path to kvmfr character device."),
    ("--render", "IN OUT", "Apply the profile to a domain XML file (OUT may equal IN; '-' is stdout)."),
    ("--check", "XML", "Exit 1 and list what keeps XML from matching the profile."),
    ("--vcpus", "N", "vCPU count to set: a number, or 'template' for [vm.win11].vcpus."),
    ("--apply-domain", "[DOMAIN]", "Patch and redefine a shut-off libvirt domain (default: first of [vm.looking_glass].domains)."),
    ("--out-dir", "DIR", "Where --apply-domain keeps the before/after XML."),
    ("--dry-run", "", "Render/report only; change nothing."),
    ("--write-client-ini", "[PATH]", "Write the client config (default: [vm.looking_glass].client_ini)."),
    ("--client-args", "", "Print the looking-glass-client arguments."),
    ("--ensure-selinux", "", "Label the /dev/shm framebuffer (fcontext + restorecon)."),
    ("--launch", "[DOMAIN]", "Start the VM if needed and run the Looking Glass client."),
    ("--shm-check", "", "Exit 1 when shm_size_mb cannot hold the largest host output mode."),
    ("--idd-plan", "", "Print the upstream IDD build (URL, SHA-256) matching the client's commit."),
    ("--provision-guest", "[DOMAIN]", "Install that IDD in the running Windows guest over WinRM."),
];

fn help() {
    println!("usage: setup-looking-glass.py [options]\n");
    println!("MiOS Looking Glass shared memory, domain profile and launcher.\n");
    for (name, values, about) in OPTIONS {
        println!("  {:<28} {about}", format!("{name} {values}"));
    }
}

type Options = HashMap<&'static str, Vec<String>>;

/// argparse's rules: `--opt=value`, unique prefixes, the last use wins, no positionals.
fn options(args: &[String]) -> Result<Options, String> {
    let mut out = Options::new();
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        let (asked, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let like = |row: &&(&str, &str, &str)| asked.len() > 2 && row.0.starts_with(asked);
        let exact = OPTIONS.iter().find(|row| row.0 == asked);
        let (name, values, _) = match exact {
            Some(row) => row,
            None => match OPTIONS.iter().filter(like).collect::<Vec<_>>()[..] {
                [row] => row,
                [] => return Err(format!("unrecognized arguments: {arg}")),
                _ => return Err(format!("ambiguous option: {asked}")),
            },
        };
        let most = values.split_whitespace().count();
        let mut given: Vec<String> = inline.into_iter().collect();
        let more = |next: &&String| !next.starts_with('-') || *next == "-";
        while given.len() < most && (most > 1 || arg == asked) {
            match args.next_if(more) {
                Some(value) => given.push(value.clone()),
                None => break,
            }
        }
        let least = if values.starts_with('[') { 0 } else { most };
        if !(least..=most).contains(&given.len()) {
            return Err(format!("argument {name}: expected {most} argument(s)"));
        }
        if *name == "--size-mb" && given[0].trim().parse::<i64>().is_err() {
            return Err(format!(
                "argument {name}: invalid int value: {:?}",
                given[0]
            ));
        }
        out.insert(name, given);
    }
    Ok(out)
}

fn main(args: &[String]) -> i32 {
    let asks = |arg: &String| arg == "-h" || arg == "--help";
    let provisions = args.iter().any(|arg| arg.starts_with("--p"));
    if !provisions {
        // Provisioning writes to a child's stdin, whose early exit must not end this process.
        support::quiet_pipe();
    }
    if args.iter().any(asks) {
        help();
        return 0;
    }
    let options = match options(args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("setup-looking-glass.py: error: {error}");
            return 2;
        }
    };
    run(&options).unwrap_or_else(|error| {
        eprintln!("[looking-glass] {error}");
        1
    })
}

fn run(options: &Options) -> Outcome<i32> {
    let has = |name: &str| options.contains_key(name);
    let value = |name: &str| {
        options
            .get(name)
            .map(|v| v.first().map_or("", String::as_str))
    };
    let number = |name: &str| -> Outcome<Option<i64>> {
        let parse = |v: &str| {
            v.trim()
                .parse()
                .map_err(|_| format!("{name}: {v:?} is not a number"))
        };
        Ok(value(name).map(parse).transpose()?)
    };
    let ssot = load_ssot()?;
    let mut cfg = lg_config(&ssot)?;
    let size = number("--size-mb")?;
    if let Some(size) = size.filter(|size| *size != 0) {
        cfg.insert("shm_size_mb".into(), Value::Integer(size));
    }
    if let Some(path) = value("--shm-path").filter(|path| !path.is_empty()) {
        cfg.insert("shm_path".into(), Value::String(path.into()));
    }
    let vcpus = match value("--vcpus") {
        Some("template") => {
            let mut guest = Table::from_iter([("vcpus".to_owned(), Value::Integer(12))]);
            if let Some(set) = support::at(&ssot, "vm.win11.vcpus") {
                guest.insert("vcpus".into(), set.clone());
            }
            Some(int(&guest, "vcpus").map_err(|_| "[vm.win11].vcpus is not a number")?)
        }
        Some("") => None,
        _ => number("--vcpus")?,
    };
    let dry_run = has("--dry-run");
    let read = |path: &str| fs::read_to_string(path).map_err(|error| format!("{path}: {error}"));

    if let Some([from, to]) = options.get("--render").map(Vec::as_slice) {
        let password = vnc_password(&cfg, !dry_run)?;
        let out = apply_profile(&read(from)?, &cfg, vcpus, password.as_deref())?;
        if to == "-" {
            print!("{out}");
        } else {
            // A rendered domain with the console password is as secret as the password file.
            let secret = out.contains("passwd=\"");
            let mode = if secret {
                0o600
            } else {
                fs::metadata(from)?.mode() & 0o777
            };
            write_atomic(Path::new(to), &out, mode)?;
        }
        return Ok(0);
    }
    if let Some(path) = value("--check").filter(|path| !path.is_empty()) {
        let problems = profile_problems(&read(path)?, &cfg, vcpus, None)?;
        for problem in &problems {
            println!("[looking-glass] {path}: {problem}");
        }
        return Ok(i32::from(!problems.is_empty()));
    }
    if let Some(domain) = value("--apply-domain") {
        let domain = pick_domain(&cfg, domain)?;
        return apply_domain(&cfg, &domain, value("--out-dir"), vcpus, dry_run);
    }
    if let Some(path) = value("--write-client-ini") {
        let ini = client_ini(&cfg)?;
        if dry_run {
            print!("{ini}");
        } else {
            let standard = text(&cfg, "client_ini");
            let path = if path.is_empty() { &standard } else { path };
            write_atomic(Path::new(path), &ini, 0o644)?;
            println!("[looking-glass] wrote {path}");
        }
        if !has("--ensure-selinux") {
            return Ok(0);
        }
    }
    if has("--ensure-selinux") {
        for line in ensure_selinux(&cfg, dry_run)? {
            println!("[looking-glass] {line}");
        }
        if !has("--verify") {
            return Ok(0);
        }
    }
    if has("--client-args") {
        println!("{}", client_args(&cfg)?.join(" "));
        return Ok(0);
    }
    if let Some(domain) = value("--launch") {
        return launch(&cfg, &pick_domain(&cfg, domain)?, dry_run);
    }
    if has("--shm-check") {
        let (have, need, report) = shm_check(&cfg, host_modes())?;
        println!("{}", report.dumps(false, true));
        return Ok(i32::from(have < need));
    }
    if has("--idd-plan") {
        println!("{}", idd_plan(&cfg)?.json());
        return Ok(0);
    }
    if let Some(domain) = value("--provision-guest") {
        return provision_guest(&cfg, &pick_domain(&cfg, domain)?, dry_run);
    }

    let mib = int(&cfg, "shm_size_mb")?;
    let shm = text(&cfg, "shm_path");
    let node = value("--device-node").unwrap_or("/dev/kvmfr0");
    let row = |key: &str, value: Json| (key.to_owned(), value);
    let word = |value: &str| Json::Str(value.into());
    let show = |rows| println!("{}", Json::Dict(rows).pretty(2, false, true));
    if has("--generate") {
        let xml = format!(
            "<shmem name=\"looking-glass\">\n  <model type=\"ivshmem-plain\"/>\n  \
             <size unit=\"M\">{mib}</size>\n</shmem>"
        );
        if has("--json") {
            show(vec![row("xml", word(&xml)), row("size_mb", Json::Int(mib))]);
        } else {
            println!("{xml}");
        }
        return Ok(0);
    }
    if has("--generate-qemu") {
        let backing = if Path::new(node).exists() { node } else { &shm };
        let line = format!(
            "-object memory-backend-file,id=shmmem-looking-glass,mem-path={backing},\
             size={},share=yes -device ivshmem-plain,id=shmem0,memdev=shmmem-looking-glass",
            mib << 20
        );
        if has("--json") {
            let size = size.map_or(Json::Null, Json::Int);
            show(vec![row("cmdline", word(&line)), row("size_mb", size)]);
        } else {
            println!("{line}");
        }
        return Ok(0);
    }
    if has("--verify") || options.is_empty() {
        let mock = has("--mock");
        let pass =
            |path: &str| mock || fs::metadata(path).is_ok_and(|meta| meta.mode() & 0o777 == 0o660);
        let grade = |ok: bool| if ok { "pass" } else { "fail" };
        let (shm_ok, node_ok) = (pass(&shm), pass(node));
        let ok = shm_ok || node_ok;
        if has("--json") {
            show(vec![
                row("status", word(grade(ok))),
                row("mock", Json::Bool(mock)),
                row("size_mb", Json::Int(mib)),
                row("shm_path", word(&shm)),
                row("device_node", word(node)),
                row(
                    "checks",
                    Json::Dict(vec![
                        row("shm_allocation", word(grade(shm_ok))),
                        row("kvmfr_device", word(grade(node_ok))),
                    ]),
                ),
            ]);
        } else {
            println!(
                "[looking-glass-setup] Status: {} (mock={})",
                grade(ok).to_uppercase(),
                if mock { "True" } else { "False" }
            );
            println!("  - Size: {mib} MB");
            println!("  - SHM ({shm}): {}", grade(shm_ok));
            println!("  - KVMFR ({node}): {}", grade(node_ok));
        }
        return Ok(i32::from(!ok));
    }
    help();
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DRIFTED: &str = "<domain type='kvm'>
  <name>mios-xbox-current</name>
  <metadata>
    <os:libosinfo xmlns:os=\"http://libosinfo.org/1.0\"><os:os id=\"win/11\"/></os:libosinfo>
  </metadata>
  <!-- eight threads -->
  <vcpu placement='static'>8</vcpu>
  <cpu mode='host-passthrough' check='none'>
    <topology sockets='1' dies='1' clusters='1' cores='8' threads='1'/>
  </cpu>
  <clock offset='localtime'><timer name='hpet' present='no'/></clock>
  <devices>
    <channel type='spicevmc'><target type='virtio' name='com.redhat.spice.0'/></channel>
    <channel type='spicevmc'><target type='virtio' name='com.redhat.spice.0'/></channel>
    <graphics type='vnc' port='5999' autoport='no' keymap='de' socket='/tmp/x'><listen type='address'/><audio id='1'/></graphics>
    <graphics type='egl-headless'/>
    <audio id='1' type='none'/>
  </devices>
</domain>
";

    /// The Python program's `--render` of DRIFTED with `[vm.looking_glass]` at its defaults.
    const RENDERED: &str = r#"<domain xmlns:os="http://libosinfo.org/1.0" type="kvm">
  <name>mios-xbox-current</name>
  <metadata>
    <os:libosinfo>
      <os:os id="win/11" />
    </os:libosinfo>
  </metadata>
  <!-- eight threads -->
  <vcpu placement="static">8</vcpu>
  <cpu mode="host-passthrough" check="none">
    <topology sockets="1" dies="1" clusters="1" cores="4" threads="2" />
    <feature policy="require" name="topoext" />
  </cpu>
  <clock offset="utc">
    <timer name="hpet" present="no" />
  </clock>
  <devices>
    <channel type="spicevmc">
      <target type="virtio" name="com.redhat.spice.0" />
    </channel>
    <graphics type="spice" port="5930" autoport="no" listen="127.0.0.1">
      <listen type="address" address="127.0.0.1" />
    </graphics>
    <graphics type="vnc" port="5999" autoport="no" keymap="de" listen="127.0.0.1" passwd="s3cret">
      <listen type="address" address="127.0.0.1" />
      <audio id="1" />
    </graphics>
    <sound model="ich9" />
    <audio id="1" type="spice" />
    <shmem name="looking-glass">
      <model type="ivshmem-plain" />
      <size unit="M">128</size>
    </shmem>
    <serial type="pty">
      <log file="/var/log/libvirt/qemu/mios-xbox-current-serial0.log" append="on" />
      <target type="isa-serial" port="0" />
    </serial>
  </devices>
</domain>
"#;

    fn config(extra: &str) -> Table {
        let ssot = format!("[vm.looking_glass]\n{extra}\n[windows.xbox.provision]\nmirror_task = 'MiOS\\Mirror'\nlegacy_mirror_tasks = [\"it's\"]");
        lg_config(&toml::from_str(&ssot).unwrap()).unwrap()
    }

    #[test]
    fn domain_client_and_options_follow_the_profile() {
        let cfg = config("");
        let problems = |xml: &str| profile_problems(xml, &cfg, None, Some("s3cret")).unwrap();
        assert_eq!(problems(DRIFTED), ["cpu topology is not {'sockets': 1, 'dies': 1, 'cores': 4, 'threads': 2}", "cpu lacks <feature policy='require' name='topoext'/>", "clock offset is not utc", "graphics does not have exactly one SPICE server", "expected one VNC console on 127.0.0.1", "VNC console password does not match [vm.looking_glass].vnc_passwd_file", "unexpected graphics types besides SPICE/VNC", "expected exactly one spicevmc channel com.redhat.spice.0, found 2", "audio backend is not a single type=spice", "no sound device", "no <shmem name='looking-glass'>", "no host serial log: <serial> lacks <log file='/var/log/libvirt/qemu/mios-xbox-current-serial0.log'/> ([vm.looking_glass].serial_log)"]);
        assert!(problems(RENDERED).is_empty(), "{:?}", problems(RENDERED));
        let apply = |xml: &str, vcpus, password| {
            apply_profile(xml, &cfg, vcpus, password).map_err(|error| error.to_string())
        };
        for (xml, password) in [(DRIFTED, Some("s3cret")), (RENDERED, None)] {
            assert_eq!(
                apply(xml, None, password).unwrap(),
                RENDERED,
                "{password:?}"
            );
        }
        let deep = format!("{}{}", "<a>".repeat(9999), "</a>".repeat(9999));
        let too_deep = "XML elements are nested too deeply";
        let odd = "7 vCPUs cannot be split into cores of 2 threads";
        let foreign = "not a libvirt <domain> document";
        for (xml, vcpus, why) in [
            (DRIFTED, Some(7), odd),
            (&deep[..], None, too_deep),
            ("<foo/>", None, foreign),
        ] {
            assert_eq!(apply(xml, vcpus, None), Err(why.to_owned()), "{vcpus:?}");
        }
        let cleared = apply(RENDERED, None, Some("")).unwrap();
        assert!(!cleared.contains("passwd="));
        for xml in [
            "<domain><name></domain>",
            "<domain a='1' a='2'/>",
            "<domain/><domain/>",
            "<domain>&#1;</domain>",
            "<domain>\u{1}</domain>",
            "<domain><1/></domain>",
            "<!DOCTYPE d [<!ENTITY x 'y'>]><domain/>",
            "<domain>&x;</domain>",
            "<x:domain/>",
            "<domain",
            "",
        ] {
            assert!(parse_xml(xml).is_err(), "{xml}");
        }
        let outside = config("serial_log = '/var/log/libvirt/../{domain}.log'");
        for (cfg, domain) in [(&outside, "a"), (&cfg, "../a")] {
            assert!(
                serial_log_path(cfg, domain).is_err(),
                "serial log of {domain}"
            );
        }

        // Upstream's framebuffer sizes in MiB.
        for (width, height, size) in [
            (1920, 1080, 32),
            (2560, 1440, 64),
            (3440, 1440, 64),
            (3840, 2160, 128),
            (5120, 2880, 256),
        ] {
            assert_eq!(idd_required_mb(width, height), size, "{width}x{height}");
        }
        assert_eq!(
            client_args(&config("client_auto_resize = true"))
                .unwrap()
                .join(" "),
            "app:shmFile=/dev/shm/looking-glass win:autoResize=no win:setGuestRes=yes \
             win:keepAspect=yes egl:scale=0 spice:enable=yes spice:host=127.0.0.1 \
             spice:port=5930 spice:audio=yes"
        );

        let parse = |line: &str| options(&line.split(' ').map(str::to_owned).collect::<Vec<_>>());
        assert_eq!(
            parse("--render a - --vcpus=6").unwrap()["--render"],
            ["a", "-"]
        );
        assert!(parse("--launch --dry-run").unwrap()["--launch"].is_empty());
        assert!(parse("--shm-p x").unwrap().contains_key("--shm-path"));
        for bad in "--gen|--render a|--bogus|x|--json=1|--size-mb q".split('|') {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn graphics_keep_what_the_profile_does_not_own() {
        let domain = |spice: &str, vnc: &str| {
            format!(
                "<domain type='kvm'><name>a</name><vcpu>8</vcpu><devices>\
                 <graphics type='spice' {spice} keymap='de' passwd='pw' defaultMode='secure'>\
                 <listen type='address' address='0.0.0.0'/><image compression='off'/>\
                 <streaming mode='filter'/></graphics>\
                 <graphics type='vnc' {vnc} listen='0.0.0.0' sharePolicy='force-shared'>\
                 <listen type='address' address='0.0.0.0'/></graphics></devices></domain>"
            )
        };
        let spice = "<graphics type=\"spice\" port=\"5930\" autoport=\"no\" listen=\"127.0.0.1\" \
                     keymap=\"de\" passwd=\"pw\" defaultMode=\"secure\">\n      \
                     <listen type=\"address\" address=\"127.0.0.1\" />\n      \
                     <image compression=\"off\" />\n      <streaming mode=\"filter\" />\n    </graphics>";
        let vnc = |port: &str| {
            format!(
                "<graphics type=\"vnc\" {port} listen=\"127.0.0.1\" sharePolicy=\"force-shared\">\n      \
                 <listen type=\"address\" address=\"127.0.0.1\" />\n    </graphics>"
            )
        };
        let automatic = "port='-1' autoport='yes'";
        let anywhere = "port='5900' autoport='yes' listen='0.0.0.0'";
        let off_port = "SPICE is not on 127.0.0.1:5930 with autoport=no";
        let clash = "VNC console is pinned to the SPICE port";
        let unwanted = "VNC console present but [vm.looking_glass] vnc_console is false";
        for (old_spice, old_vnc, extra, problem, new_vnc) in [
            (
                anywhere,
                automatic,
                "",
                off_port,
                Some("port=\"-1\" autoport=\"yes\""),
            ),
            (
                "port='5900' autoport='no' listen='127.0.0.1'",
                "port='5999' autoport='no'",
                "",
                off_port,
                Some("port=\"5999\" autoport=\"no\""),
            ),
            (
                anywhere,
                "port='5930' autoport='no'",
                "",
                clash,
                Some("port=\"-1\" autoport=\"yes\""),
            ),
            (anywhere, automatic, "vnc_console = false", unwanted, None),
        ] {
            let (cfg, old) = (config(extra), domain(old_spice, old_vnc));
            let problems = profile_problems(&old, &cfg, None, None).unwrap();
            assert!(problems.iter().any(|one| one == problem), "{problems:?}");
            let new = apply_profile(&old, &cfg, None, None).unwrap();
            assert!(new.contains(spice), "{new}");
            assert_eq!(new.contains("type=\"vnc\""), new_vnc.is_some(), "{new}");
            assert!(new_vnc.is_none_or(|port| new.contains(&vnc(port))), "{new}");
            assert!(profile_problems(&new, &cfg, None, None).unwrap().is_empty());
            assert_eq!(apply_profile(&new, &cfg, None, None).unwrap(), new);
        }
    }

    #[test]
    fn written_files_and_the_driver_plan_use_the_configured_places() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path();
        let (path, link) = (root.join("vm/vnc.passwd"), root.join("link"));
        let password = |path: &Path, create| {
            let cfg = config(&format!("vnc_passwd_file = '{}'", path.display()));
            vnc_password(&cfg, create).map_err(|error| error.to_string())
        };
        let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
        let set_mode =
            |path: &Path, mode| fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
        assert_eq!(password(&path, false), Ok(None));
        let generated = password(&path, true).unwrap().unwrap();
        assert_eq!(generated.len(), VNC_PASSWD_MAX);
        assert_eq!((mode(&path), mode(parent(&path))), (0o600, 0o700));
        assert_eq!(fs::read_dir(parent(&path)).unwrap().count(), 1);
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{generated}\n"));
        set_mode(&path, 0o644);
        assert_eq!(password(&path, true), Ok(Some(generated)));
        assert_eq!(mode(&path), 0o600);
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(password(&link, true).is_err(), "a symlink");
        fs::write(&path, "123456789\n").unwrap();
        assert!(!password(&path, true).unwrap_err().contains("123456789"));
        fs::remove_file(&path).unwrap();
        set_mode(parent(&path), 0o777);
        assert!(
            password(&path, true).is_err(),
            "a directory anyone can write"
        );
        for off in ["vnc_console = false", "vnc_passwd_file = ''"] {
            let none = vnc_password(&config(off), true).unwrap();
            assert_eq!(none, Some(String::new()), "{off}");
        }

        // Runs that race to generate the password agree on one.
        let raced = root.join("race/vm/vnc.passwd");
        let cfg = config(&format!("vnc_passwd_file = '{}'", raced.display()));
        let start = std::sync::Barrier::new(8);
        let run = || {
            start.wait();
            vnc_password(&cfg, true).unwrap().unwrap()
        };
        let found: Vec<String> = std::thread::scope(|scope| {
            let runs = [(); 8].map(|()| scope.spawn(run));
            runs.map(|run| run.join().unwrap()).into()
        });
        let kept = fs::read_to_string(&raced).unwrap();
        assert!(found.iter().all(|one| *one == kept.trim()), "{found:?}");
        assert_eq!(fs::read_dir(parent(&raced)).unwrap().count(), 1);

        // A file that cannot be flushed is not published.
        let xml = root.join("flush/x.xml");
        write_atomic(&xml, "old\n", 0o600).unwrap();
        let failed = std::thread::scope(|scope| {
            let run = scope.spawn(|| {
                // This thread's fsync calls fail from here on.
                let step = |code: u32, jf, k: u32| libc::sock_filter {
                    code: code as u16,
                    jt: 0,
                    jf,
                    k,
                };
                let refuse = libc::SECCOMP_RET_ERRNO | libc::EIO as u32;
                let mut steps = [
                    step(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0),
                    step(libc::BPF_JMP | libc::BPF_JEQ, 1, libc::SYS_fsync as u32),
                    step(libc::BPF_RET, 0, refuse),
                    step(libc::BPF_RET, 0, libc::SECCOMP_RET_ALLOW),
                ];
                let program = libc::sock_fprog {
                    len: steps.len() as u16,
                    filter: steps.as_mut_ptr(),
                };
                // SAFETY: the kernel copies the program; both settings end with this thread.
                unsafe {
                    assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
                    let mode = libc::SECCOMP_MODE_FILTER;
                    assert_eq!(libc::prctl(libc::PR_SET_SECCOMP, mode, &program), 0);
                }
                write_atomic(&xml, "new\n", 0o600).is_err()
            });
            run.join().unwrap()
        });
        assert!(failed, "a refused fsync");
        assert_eq!(fs::read_to_string(&xml).unwrap(), "old\n");
        assert_eq!(fs::read_dir(parent(&xml)).unwrap().count(), 1);

        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let digest = "ab".repeat(32);
        let target = format!("Location: /artifact/file/idd/{digest}/x.zip");
        let worker = std::thread::spawn(move || {
            for request in server.incoming_requests().take(3) {
                let page = "/artifact/B7-828-aaaaaaaa/idd /artifact/B7-829-cdba29f2/idd";
                let reply = tiny_http::Response::from_string(page);
                let reply = match request.url() {
                    "/downloads" => reply,
                    _ => reply
                        .with_status_code(302)
                        .with_header(target.parse::<tiny_http::Header>().unwrap()),
                };
                request.respond(reply).unwrap();
            }
        });
        let script = "\u{feff}param()\n# BEGIN Protect-MiOSDir (x)\n# why\nfunction Protect-MiOSDir {\n    1   # one\n}\n# END Protect-MiOSDir\n";
        fs::write(root.join("idd.ps1"), script).unwrap();
        let built_from = |sha: &str| {
            fs::write(
                root.join("build.json"),
                format!("{{\"commit\": \"{sha}\"}}"),
            )
            .unwrap();
            config(&format!(
                "build_record = '{0}/build.json'\nidd_downloads = '{base}/downloads'\nguest_script = '{0}/idd.ps1'",
                root.display()
            ))
        };
        let known = format!("cdba29f2f6{}", "0".repeat(30));
        let mut cfg = built_from(&known);
        let plan = idd_plan(&cfg).unwrap();
        assert_eq!(
            plan.json(),
            format!(
                "{{\"commit\": \"{known}\", \"version\": \"B7-829-cdba29f2\", \
                 \"url\": \"{base}/artifact/B7-829-cdba29f2/idd\", \"sha256\": \"{digest}\", \
                 \"signer\": \"CN=HostFission\"}}"
            )
        );
        let missing = idd_plan(&built_from(&"b".repeat(40)))
            .err()
            .unwrap()
            .to_string();
        assert!(
            missing.contains("no signed upstream IDD build"),
            "{missing}"
        );
        worker.join().unwrap();

        let commands = guest_commands(&cfg, &plan).unwrap();
        assert_eq!(commands.len(), 3);
        assert!(commands[0].starts_with("function Protect-MiOSDir {\n1\n}\n$ErrorActionPreference"));
        assert!(commands[2].ends_with(
            "-ExclusiveMonitor 0 -MirrorDisplays 1 -MirrorTask 'MiOS\\Mirror' -LegacyMirrorTasks @('it''s')"
        ));
        cfg.remove("guest_mirror_task");
        assert!(guest_commands(&cfg, &plan).is_err());

        let shipped = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/windows/mios-looking-glass-idd.ps1"
        );
        let cfg = config(&format!("guest_script = '{shipped}'"));
        let commands = guest_commands(&cfg, &plan).unwrap();
        // WinRM passes each as UTF-16 base64 on one cmd.exe line of at most 8191 characters.
        assert!(commands.iter().all(|command| command.len() < 2800));
        let bound = format!("-Sha256 '{}'", plan.sha256);
        assert!(commands[commands.len() - 1].contains(&bound));
        // The staging directory is secured before the first write into it.
        let first = &commands[0];
        assert!(first.contains("function Protect-MiOSDir"));
        assert!(first.find("Protect-MiOSDir (Split-Path $f)") < first.find("Set-Content"));
        assert!(first.contains("Protect-MiOSDir (Split-Path $f)"));
        assert!(!first.contains("New-Item -ItemType Directory -Force -Path (Split-Path $f)"));
        if which("pwsh").is_some() {
            const PARSE: &str = "$e = $null; [void][Management.Automation.Language.Parser]::ParseInput([Console]::In.ReadToEnd(), [ref]$null, [ref]$e); exit $e.Count";
            let argv = ["pwsh", "-NoProfile", "-Command", PARSE];
            let limit = Some(Duration::from_secs(60));
            let done = support::run(&argv, Some(first.as_bytes()), limit).unwrap();
            assert_eq!(done.code, 0);
        }
    }

    #[test]
    fn the_size_is_taken_as_configured_and_only_a_mock_passes_without_devices() {
        if let Ok(line) = std::env::var("MIOS_TEST_RUN_MAIN") {
            let args: Vec<_> = line.split(' ').map(str::to_owned).collect();
            std::process::exit(main(&args));
        }
        let home = tempfile::tempdir().unwrap();
        let ssot = home.path().join("mios.toml");
        let asked = |config: &str, line: &str| {
            fs::write(&ssot, config).unwrap();
            let done = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("port::setup_looking_glass::tests::the_size_is_taken_as_configured_and_only_a_mock_passes_without_devices")
                .env_clear()
                .env("HOME", home.path())
                .env("MIOS_TOML_ROOT", home.path())
                .env("MIOS_VENDOR_TOML", &ssot)
                .env("MIOS_TEST_RUN_MAIN", line)
                .output()
                .unwrap();
            let out = String::from_utf8_lossy(&done.stdout).into_owned();
            (done.status.code(), out)
        };
        for size in [16, 32, 64, 128, 256, 512, 1024, 0, -64, 33] {
            let config = format!("[vm.looking_glass]\nshm_size_mb = {size}\n");
            let (code, out) = asked(&config, "--generate");
            let xml = format!("<shmem name=\"looking-glass\">\n  <model type=\"ivshmem-plain\"/>\n  <size unit=\"M\">{size}</size>\n</shmem>\n");
            assert!(code == Some(0) && out.ends_with(&xml), "{size}: {out}");
        }
        let verify = "--verify --json --shm-path /no/shm --device-node /no/kvmfr";
        for (mock, code, grade) in [(" --mock", 0, "pass"), ("", 1, "fail")] {
            let (found, out) = asked("", &format!("{verify}{mock}"));
            assert_eq!(found, Some(code), "{out}");
            for key in ["status", "shm_allocation", "kvmfr_device"] {
                assert!(out.contains(&format!("\"{key}\": \"{grade}\"")), "{out}");
            }
        }
    }
}
