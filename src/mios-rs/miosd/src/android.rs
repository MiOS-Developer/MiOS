// AI-hint: `miosd android <op>`: drives an Android phone over ADB (devices, connect, screenshot, ui, tap, swipe, type, key, open, install, logs, shell) for the android_* verbs. Settings come from [android.adb]; it never pairs, and the one thing it changes by itself is the memory limit of [android.adb].vm_app. Exit codes are the EXIT_* constants.
// AI-related: usr/share/mios/mios.toml, usr/libexec/mios/mios-launcher-daemon, usr/lib/mios/agent-pipe/mios_pipe/context/template.py
// AI-functions: run, Config, Adb, parse_devices, parse_mdns, remote_quote, input_text_command, parse_ui, find_element

use clap::{Args, Subcommand};
use serde::Serialize;
use serde_json::json;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const EXIT_FAILED: i32 = 1;
pub const EXIT_NO_DEVICE: i32 = 3;
pub const EXIT_UNAUTHORIZED: i32 = 4;
pub const EXIT_OFFLINE: i32 = 5;
pub const EXIT_SEVERAL_DEVICES: i32 = 6;
pub const EXIT_NOT_ONE_ELEMENT: i32 = 7;
pub const EXIT_TIMEOUT: i32 = 124;
pub const EXIT_NO_ADB: i32 = 127;

const TLS_SERVICE: &str = "_adb-tls-connect._tcp";
const PLAIN_SERVICE: &str = "_adb._tcp";
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
/// The chunk every complete PNG ends with; a capture cut short lacks it.
const PNG_END: &[u8] = b"\0\0\0\0IEND\xaeB`\x82";

const AUTHORIZE: &str = "unlock the phone and accept \"Allow USB debugging\" (tick \"Always allow from this computer\"); if no prompt shows, turn wireless or USB debugging off and on in Developer options";
const WAKE: &str = "unlock the phone, check that it is on this network or plugged in and that wireless or USB debugging is still on in Developer options, then run connect again";

#[derive(Debug, Args)]
pub struct AndroidArgs {
    /// The phone: adb serial, address without a port, or hardware serial
    #[arg(long, global = true)]
    serial: Option<String>,
    #[command(subcommand)]
    op: AndroidCommand,
}

#[derive(Debug, Subcommand)]
pub enum AndroidCommand {
    /// Attached phones and the wireless debugging endpoints announced on this network
    Devices,
    /// Connect with the key the phone already trusts: HOST[:PORT], else [android.adb].hosts, else every announced endpoint; a plugged-in phone counts as connected
    Connect { endpoint: Option<String> },
    /// Save the screen as a PNG
    Screenshot { path: PathBuf },
    /// The visible elements with their centre coordinates
    Ui {
        /// Only elements whose text, description or id contains this
        #[arg(long, allow_hyphen_values = true)]
        filter: Option<String>,
    },
    /// Tap X Y, or the one element with this exact text/description or resource id
    Tap {
        x: Option<i64>,
        y: Option<i64>,
        #[arg(long, allow_hyphen_values = true)]
        text: Option<String>,
        #[arg(long)]
        id: Option<String>,
    },
    /// Swipe from X1 Y1 to X2 Y2
    Swipe {
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
        /// Milliseconds the finger takes (the phone's own default when left out)
        #[arg(long)]
        ms: Option<u32>,
    },
    /// Type printable ASCII into the focused field
    Type { text: String },
    /// Press a key: BACK, HOME, ENTER, KEYCODE_* or a key number
    Key { key: String },
    /// Open an http(s) URL or start an installed app by package name
    Open { target: String },
    /// Install or update an app from an APK file on this machine
    Install { apk: PathBuf },
    /// The newest log lines, at most [android.adb].log_max_lines
    Logs {
        #[arg(long)]
        package: Option<String>,
        #[arg(long)]
        lines: Option<usize>,
    },
    /// Run a program on the phone: shell -- PROGRAM ARGS, each argument kept as given (a pipeline: sh -c 'a | b')
    Shell {
        #[arg(required = true, last = true)]
        args: Vec<String>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub code: i32,
    pub message: String,
}

fn fail<T>(code: i32, message: impl Into<String>) -> Result<T, Failure> {
    Err(Failure {
        code,
        message: message.into(),
    })
}

type Outcome<T> = Result<T, Failure>;

/// [android.adb].
#[derive(Debug, Clone)]
pub struct Config {
    pub binary: String,
    pub serial: String,
    pub hosts: Vec<String>,
    pub vm_app: String,
    pub timeout: Duration,
    pub operation_timeout: Duration,
    pub install_timeout: Duration,
    pub log_max_lines: usize,
    pub output_max_chars: usize,
}

impl Config {
    pub fn from_ssot(doc: &toml::Value) -> Result<Self, String> {
        let table = doc
            .get("android")
            .and_then(|v| v.get("adb"))
            .ok_or("mios.toml has no [android.adb]")?;
        let bad = |key: &str| format!("mios.toml [android.adb].{key} is missing or not usable");
        let text = |key: &str| table.get(key).and_then(|v| v.as_str());
        let positive = |key: &str| {
            table
                .get(key)
                .and_then(|v| v.as_integer())
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
                .ok_or_else(|| bad(key))
        };
        Ok(Config {
            binary: text("binary")
                .filter(|b| !b.trim().is_empty())
                .ok_or_else(|| bad("binary"))?
                .to_owned(),
            serial: text("serial").ok_or_else(|| bad("serial"))?.trim().into(),
            hosts: table
                .get("hosts")
                .and_then(|v| v.as_array())
                .and_then(|a| a.iter().map(|h| h.as_str().map(str::to_owned)).collect())
                .ok_or_else(|| bad("hosts"))?,
            vm_app: text("vm_app")
                .map(str::trim)
                .filter(|a| a.is_empty() || package_name(a))
                .ok_or_else(|| bad("vm_app"))?
                .into(),
            timeout: Duration::from_secs(positive("timeout_s")?.into()),
            operation_timeout: Duration::from_secs(positive("operation_timeout_s")?.into()),
            install_timeout: Duration::from_secs(positive("install_timeout_s")?.into()),
            log_max_lines: positive("log_max_lines")? as usize,
            output_max_chars: positive("output_max_chars")? as usize,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Device {
    pub serial: String,
    pub state: String,
    pub model: String,
    pub transport: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Endpoint {
    pub name: String,
    pub service: String,
    pub endpoint: String,
}

impl Endpoint {
    /// Whether `serial` is this service's announced name, under which adb lists a phone it connected to by itself.
    fn is_name(&self, serial: &str) -> bool {
        serial.trim_end_matches('.') == format!("{}.{}", self.name, self.service)
    }
}

/// `adb devices -l`: "SERIAL<pad>STATE key:value ...". A state may hold spaces ("no permissions (...)").
pub fn parse_devices(text: &str) -> Vec<Device> {
    text.lines()
        .filter(|l| !l.starts_with('*') && !l.starts_with("List of devices"))
        .filter_map(|line| {
            let (serial, rest) = line.trim_end().split_once(char::is_whitespace)?;
            let mut state = Vec::new();
            let mut model = String::new();
            let mut usb = false;
            for word in rest.split_whitespace() {
                match word.split_once(':') {
                    Some(("model", v)) => model = v.replace('_', " "),
                    Some(("usb", _)) => usb = true,
                    Some(("product" | "device" | "transport_id", _)) => {}
                    _ => state.push(word),
                }
            }
            let transport = if usb {
                "usb"
            } else if serial.starts_with("emulator-") {
                "emulator"
            } else if serial.contains(':') || serial.contains("._adb") {
                "wireless"
            } else {
                "usb"
            };
            (!serial.is_empty() && !state.is_empty()).then(|| Device {
                serial: serial.into(),
                state: state.join(" "),
                model,
                transport,
            })
        })
        .collect()
}

/// `adb mdns services`: "NAME\tSERVICE\tHOST:PORT". The header line and anything else has no such shape.
pub fn parse_mdns(text: &str) -> Vec<Endpoint> {
    text.lines()
        .filter_map(|line| {
            let mut f = line.split_whitespace();
            let (name, service, endpoint) = (f.next()?, f.next()?, f.next()?);
            let service = service.trim_end_matches('.');
            let known = [TLS_SERVICE, PLAIN_SERVICE].contains(&service);
            (known && endpoint.contains(':')).then(|| Endpoint {
                name: name.into(),
                service: service.into(),
                endpoint: endpoint.into(),
            })
        })
        .collect()
}

fn host_of(endpoint: &str) -> &str {
    endpoint.rsplit_once(':').map_or(endpoint, |(host, _)| host)
}

/// One word for the phone's shell. `adb shell` joins its arguments with spaces and lets that shell
/// read the result, so everything beyond plain name characters is single-quoted.
pub fn remote_quote(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./:,+@".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        word.into()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// The remote command that types `text`. Android's `input text` turns %s into a space, so spaces are
/// sent as %s and a literal "%s" is typed in two calls, split between its two characters.
pub fn input_text_command(text: &str) -> Outcome<String> {
    if text.is_empty() {
        return fail(EXIT_FAILED, "there is no text to type");
    }
    if let Some(c) = text.chars().find(|c| !(' '..='~').contains(c)) {
        return fail(
            EXIT_FAILED,
            format!(
                "nothing was typed: {c:?} is not printable ASCII and the phone's input command cannot type it; send Enter or Tab with the key operation, and other scripts with the phone's own keyboard"
            ),
        );
    }
    let calls: Vec<String> = text
        .replace("%s", "%\0s")
        .split('\0')
        .map(|part| format!("input text {}", remote_quote(&part.replace(' ', "%s"))))
        .collect();
    Ok(calls.join(" && "))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Element {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub desc: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub class: String,
    pub clickable: bool,
    pub x: i64,
    pub y: i64,
}

fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest.find(';').and_then(|end| {
            let name = &rest[1..end];
            let c = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                _ => {
                    let number = name.strip_prefix('#')?;
                    let code = match number.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => number.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, end + 1))
        });
        let (c, used) = decoded.unwrap_or(('&', 1));
        out.push(c);
        rest = &rest[used..];
    }
    out.push_str(rest);
    out
}

/// The attributes of one start tag, and what follows it. A '>' inside a quoted value does not end it.
fn attributes(mut rest: &str) -> Option<(Vec<(&str, String)>, &str)> {
    let mut out = Vec::new();
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("/>").or_else(|| rest.strip_prefix('>')) {
            return Some((out, after));
        }
        let (name, after) = rest.split_once('=')?;
        let quote = after.chars().next().filter(|c| "\"'".contains(*c))?;
        let (value, after) = after[1..].split_once(quote)?;
        out.push((name.trim(), unescape(value)));
        rest = after;
    }
}

fn centre(bounds: &str) -> Option<(i64, i64)> {
    let n: Vec<i64> = bounds
        .split(['[', ']', ','])
        .filter(|p| !p.is_empty())
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    match n[..] {
        [l, t, r, b] if r > l && b > t => Some(((l + r) / 2, (t + b) / 2)),
        _ => None,
    }
}

/// The elements of a `uiautomator dump` a person could see or tap: they have an area on the screen
/// and a text, description or id, or they are clickable.
pub fn parse_ui(xml: &str) -> Outcome<Vec<Element>> {
    let Some(mut rest) = xml.find("<hierarchy").map(|at| &xml[at..]) else {
        return fail(
            EXIT_FAILED,
            format!("the phone gave no screen description: {}", first_line(xml)),
        );
    };
    if !rest.contains("</hierarchy>") {
        return fail(EXIT_FAILED, "the phone's screen description is cut short");
    }
    let mut out = Vec::new();
    while let Some(at) = rest.find("<node") {
        let Some((attrs, after)) = attributes(&rest[at + "<node".len()..]) else {
            return fail(
                EXIT_FAILED,
                "the phone's screen description is not valid XML",
            );
        };
        rest = after;
        let get = |key: &str| {
            attrs
                .iter()
                .find(|(k, _)| *k == key)
                .map_or("", |(_, v)| v.as_str())
        };
        let Some((x, y)) = centre(get("bounds")) else {
            continue;
        };
        let element = Element {
            text: get("text").into(),
            desc: get("content-desc").into(),
            id: get("resource-id").into(),
            class: get("class").rsplit('.').next().unwrap_or_default().into(),
            clickable: get("clickable") == "true",
            x,
            y,
        };
        let named = !(element.text.is_empty() && element.desc.is_empty() && element.id.is_empty());
        if named || element.clickable {
            out.push(element);
        }
    }
    Ok(out)
}

/// The one element with this exact text or description and/or resource id (full, or after ":id/").
pub fn find_element(
    elements: &[Element],
    text: Option<&str>,
    id: Option<&str>,
) -> Outcome<Element> {
    let found: Vec<&Element> = elements
        .iter()
        .filter(|e| {
            text.is_none_or(|t| e.text == t || e.desc == t)
                && id.is_none_or(|i| {
                    e.id == i || e.id.split_once(":id/").is_some_and(|(_, short)| short == i)
                })
        })
        .collect();
    match found[..] {
        [one] => Ok(one.clone()),
        [] => fail(
            EXIT_NOT_ONE_ELEMENT,
            "nothing was tapped: no element on the screen has exactly that text or id; list them with ui",
        ),
        _ => {
            let places: Vec<String> = found
                .iter()
                .map(|e| format!("{} at {} {}", e.class, e.x, e.y))
                .collect();
            fail(
                EXIT_NOT_ONE_ELEMENT,
                format!(
                    "nothing was tapped: {} elements match ({}); tap one by its coordinates",
                    found.len(),
                    places.join(", ")
                ),
            )
        }
    }
}

fn first_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("(no output)")
}

/// The uid of exactly this package, for the phone's first user: "package:NAME uid:10174,1010174".
fn package_uid(list: &str, name: &str) -> Option<u32> {
    list.lines().find_map(|line| {
        let (package, uids) = line.trim().strip_prefix("package:")?.split_once(" uid:")?;
        (package == name)
            .then(|| uids.split(',').next()?.trim().parse().ok())
            .flatten()
    })
}

fn package_name(name: &str) -> bool {
    let part = |p: &str| {
        p.starts_with(|c: char| c.is_ascii_alphabetic())
            && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    name.contains('.') && name.split('.').all(part)
}

fn web_url(target: &str) -> bool {
    let rest = target.split_once("://").and_then(|(scheme, rest)| {
        ["http", "https"]
            .contains(&scheme.to_ascii_lowercase().as_str())
            .then_some(rest)
    });
    rest.is_some_and(|r| !r.is_empty() && !r.starts_with('/'))
        && !target.contains(|c: char| c.is_whitespace() || c.is_control())
}

struct Output {
    code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Output {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// What went wrong, in the tool's own words.
    fn complaint(&self) -> String {
        let err = String::from_utf8_lossy(&self.stderr);
        let text = if err.trim().is_empty() {
            self.text()
        } else {
            err.into_owned()
        };
        first_line(&text).to_owned()
    }
}

pub struct Adb<'a> {
    config: &'a Config,
    wanted: Option<String>,
    /// When the whole operation has to be over: its callers wait for no more than a minute.
    deadline: Instant,
}

impl<'a> Adb<'a> {
    pub fn new(config: &'a Config, serial: Option<&str>) -> Self {
        let wanted = serial
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(Some(config.serial.as_str()).filter(|s| !s.is_empty()));
        Adb {
            config,
            wanted: wanted.map(str::to_owned),
            deadline: Instant::now() + config.operation_timeout,
        }
    }

    fn call(&self, args: &[&str]) -> Outcome<Output> {
        let end = Instant::now() + self.config.timeout;
        self.call_until(args, end.min(self.deadline))
    }

    /// One adb call. Arguments go to it as given, never through a host shell.
    fn call_until(&self, args: &[&str], deadline: Instant) -> Outcome<Output> {
        let began = Instant::now();
        let op = args.iter().find(|a| !a.starts_with('-')).unwrap_or(&"");
        if began >= deadline {
            return fail(
                EXIT_TIMEOUT,
                format!(
                    "no time was left for adb {op}: the whole operation may take {} s; {WAKE}",
                    self.config.operation_timeout.as_secs()
                ),
            );
        }
        let binary = &self.config.binary;
        let mut child = Command::new(binary)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| match e.kind() {
                ErrorKind::NotFound => Failure {
                    code: EXIT_NO_ADB,
                    message: format!(
                        "{binary} is not installed here (package android-tools, [packages.android])"
                    ),
                },
                _ => Failure {
                    code: EXIT_FAILED,
                    message: format!("{binary}: {e}"),
                },
            })?;
        let stdout = drain(child.stdout.take());
        let stderr = drain(child.stderr.take());
        let finished = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                _ => break None,
            }
        };
        // An adb server this call started can hold the pipes open, so reading ends at the deadline too.
        let left = || deadline.saturating_duration_since(Instant::now());
        let done = finished.and_then(|status| {
            Some(Output {
                code: status.code().unwrap_or(EXIT_FAILED),
                stdout: stdout.recv_timeout(left()).ok()?,
                stderr: stderr.recv_timeout(left()).ok()?,
            })
        });
        done.map_or_else(
            || {
                // Already gone is fine: only a child that still runs has to be ended and reaped.
                let _ = child.kill();
                let _ = child.wait();
                fail(
                    EXIT_TIMEOUT,
                    format!(
                        "adb {op} gave no answer in {:.0} s; {WAKE}",
                        began.elapsed().as_secs_f32()
                    ),
                )
            },
            Ok,
        )
    }

    fn list(&self) -> Outcome<Vec<Device>> {
        let out = self.call(&["devices", "-l"])?;
        if out.code != 0 {
            return fail(EXIT_FAILED, format!("adb devices: {}", out.complaint()));
        }
        Ok(parse_devices(&out.text()))
    }

    /// Discovery is a convenience: an adb built without it, or a network that hides it, means none.
    fn discover(&self) -> Vec<Endpoint> {
        match self.call(&["mdns", "services"]) {
            Ok(out) if out.code == 0 => parse_mdns(&out.text()),
            Ok(out) => {
                eprintln!("[miosd] android: no discovery: {}", out.complaint());
                Vec::new()
            }
            Err(e) => {
                eprintln!("[miosd] android: no discovery: {}", e.message);
                Vec::new()
            }
        }
    }

    /// The serial adb knows the phone by. `wanted` may be that serial, the phone's address with or without
    /// its port, or its hardware serial: a wireless port changes, so a setting can name the phone without it.
    fn select(&self) -> Outcome<String> {
        let devices = self.list()?;
        let Some(wanted) = &self.wanted else {
            return self.only(&devices);
        };
        if let Some(d) = devices.iter().find(|d| d.serial == *wanted) {
            return usable(d);
        }
        let found = self.discover();
        let prefix = format!("adb-{wanted}-");
        let theirs = |d: &&Device| {
            (d.serial.contains(':') && host_of(&d.serial) == wanted)
                || d.serial.starts_with(&prefix)
                || found
                    .iter()
                    .any(|e| e.name.starts_with(&prefix) && e.endpoint == d.serial)
                || found.iter().any(|e| {
                    e.is_name(&d.serial)
                        && (host_of(&e.endpoint) == wanted || e.endpoint == *wanted)
                })
        };
        let mut same: Vec<&Device> = devices.iter().filter(theirs).collect();
        same.sort_by_key(|d| d.state != "device");
        match same.first() {
            Some(d) => usable(d),
            None => fail(
                EXIT_NO_DEVICE,
                format!(
                    "phone {wanted} is not attached (attached: {}); run connect",
                    serials(&devices)
                ),
            ),
        }
    }

    fn only(&self, devices: &[Device]) -> Outcome<String> {
        let mut ready: Vec<&Device> = devices.iter().filter(|d| d.state == "device").collect();
        if ready.len() > 1 {
            // adb lists a phone it connected to by itself under its announced name as well.
            let found = self.discover();
            let named = |d: &Device| {
                found.iter().any(|e| {
                    e.is_name(&d.serial)
                        && devices
                            .iter()
                            .any(|o| o.state == "device" && o.serial == e.endpoint)
                })
            };
            ready.retain(|d| !named(d));
        }
        match ready[..] {
            [one] => Ok(one.serial.clone()),
            [] => match devices {
                [] => fail(
                    EXIT_NO_DEVICE,
                    "no phone is attached; run connect, or plug it in with USB debugging on",
                ),
                _ => {
                    let first = devices
                        .iter()
                        .find(|d| d.state == "unauthorized")
                        .unwrap_or(&devices[0]);
                    usable(first)
                }
            },
            _ => fail(
                EXIT_SEVERAL_DEVICES,
                format!(
                    "several phones are attached ({}); name one with serial, or set [android.adb].serial",
                    serials(devices)
                ),
            ),
        }
    }

    /// A call to one phone. Losing the phone since it was listed gives the same codes as finding it lost.
    fn phone(&self, serial: &str, args: &[&str]) -> Outcome<Output> {
        let out = self.call(&[&["-s", serial], args].concat())?;
        lost(serial, &out).map_or(Ok(out), Err)
    }

    /// A command line for the phone's shell; the caller has quoted it. Fails when it fails.
    fn remote(&self, serial: &str, command: &str) -> Outcome<Output> {
        let out = self.phone(serial, &["shell", command])?;
        if out.code != 0 {
            return fail(
                EXIT_FAILED,
                format!("the phone refused it: {}", out.complaint()),
            );
        }
        Ok(out)
    }

    fn connect(&self, endpoint: Option<&str>) -> Outcome<serde_json::Value> {
        let found = self.discover();
        let named: Vec<&str> = match endpoint {
            Some(e) => vec![e],
            None => self.config.hosts.iter().map(String::as_str).collect(),
        };
        let mut targets: Vec<String> = Vec::new();
        for name in &named {
            if name.is_empty()
                || name.starts_with('-')
                || name.contains(|c: char| c.is_whitespace() || c.is_control())
            {
                return fail(EXIT_FAILED, format!("{name:?} is not HOST or HOST:PORT"));
            }
            targets.push(if name.contains(':') {
                (*name).to_owned()
            } else {
                announced(&found, |e| host_of(&e.endpoint) == *name)
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| (*name).to_owned())
            });
        }
        if named.is_empty() {
            targets = announced(&found, |_| true);
        }
        // A phone that is plugged in, or connected already, needs no connecting: it counts as connected.
        let mut connected: Vec<Device> = Vec::new();
        if endpoint.is_none() {
            connected = self.list()?;
            connected.retain(|d| d.state == "device");
        }
        if targets.is_empty() && connected.is_empty() {
            return fail(
                EXIT_NO_DEVICE,
                "no phone is plugged in or announces wireless debugging here; give HOST:PORT (Developer options, Wireless debugging shows it) or set [android.adb].hosts",
            );
        }
        let mut failures = Vec::new();
        // All at once: one silent address must not use up the time of the phone that answers.
        let results: Vec<Outcome<Device>> = std::thread::scope(|scope| {
            let running: Vec<_> = targets
                .iter()
                .map(|t| scope.spawn(|| self.connect_one(t)))
                .collect();
            running
                .into_iter()
                .map(|r| {
                    r.join()
                        .unwrap_or_else(|_| fail(EXIT_FAILED, "connecting stopped unexpectedly"))
                })
                .collect()
        });
        for result in results {
            match result {
                Ok(device) if connected.contains(&device) => {}
                Ok(device) => connected.push(device),
                Err(e) if e.code == EXIT_NO_ADB => return Err(e),
                Err(e) => failures.push(e),
            }
        }
        for e in &failures {
            if !connected.is_empty() {
                eprintln!("[miosd] android: {}", e.message);
            }
        }
        for device in &connected {
            self.lift_vm_limit(&device.serial);
        }
        match (connected.is_empty(), failures.into_iter().next()) {
            (true, Some(e)) => Err(e),
            _ => Ok(json!({ "connected": connected })),
        }
    }

    /// Android halves an app's memory limit when it leaves the screen. A virtual machine larger than
    /// that is then reclaimed without end and hangs until the phone restarts. The exemption takes one
    /// app and is lost when the phone restarts, so it is asked for again each time. A phone without
    /// the app, or an Android without the limiter, needs none: that is said and nothing fails.
    fn lift_vm_limit(&self, serial: &str) {
        let app = &self.config.vm_app;
        if app.is_empty() {
            return;
        }
        let lifted = self
            .remote(serial, &format!("cmd package list packages -U {app}"))
            .map(|out| package_uid(&out.text(), app))
            .and_then(|uid| match uid {
                Some(uid) => self
                    .remote(serial, &format!("am memory-limiter ignore {uid}"))
                    .map(|_| ()),
                None => Ok(()),
            });
        if let Err(e) = lifted {
            eprintln!(
                "[miosd] android: {serial}: the memory limit of {app} stays: {}",
                e.message
            );
        }
    }

    fn connect_one(&self, target: &str) -> Outcome<Device> {
        let out = self.call(&["connect", target])?;
        // adb connect ends with 0 also when it failed; only its words tell.
        let said = format!("{}\n{}", out.text(), String::from_utf8_lossy(&out.stderr));
        let serial = said.lines().find_map(|l| {
            l.trim()
                .strip_prefix("already ")
                .unwrap_or(l.trim())
                .strip_prefix("connected to ")
                .map(str::to_owned)
        });
        let Some(serial) = serial else {
            if said.contains("authenticate") || said.contains("unauthorized") {
                return fail(
                    EXIT_UNAUTHORIZED,
                    format!("{target} does not trust this computer's key: {AUTHORIZE}"),
                );
            }
            return fail(
                EXIT_NO_DEVICE,
                format!("{target}: {}; {WAKE}", first_line(&said)),
            );
        };
        let Some(device) = self.list()?.into_iter().find(|d| d.serial == serial) else {
            return fail(
                EXIT_NO_DEVICE,
                format!("{serial} connected and went away; {WAKE}"),
            );
        };
        usable(&device).map(|_| device)
    }

    fn screenshot(&self, path: &Path) -> Outcome<serde_json::Value> {
        let path = std::path::absolute(path).map_err(|e| Failure {
            code: EXIT_FAILED,
            message: format!("{}: {e}", path.display()),
        })?;
        replaceable(&path)?;
        let serial = self.select()?;
        let out = self.phone(&serial, &["exec-out", "screencap -p 2>/dev/null"])?;
        let png = &out.stdout;
        if !png.starts_with(PNG_SIGNATURE) {
            let said = if out.stderr.trim_ascii().is_empty() {
                &png[..png.len().min(200)]
            } else {
                &out.stderr
            };
            return fail(
                EXIT_FAILED,
                format!(
                    "the phone sent no PNG but {} bytes: {}",
                    png.len(),
                    first_line(&String::from_utf8_lossy(said))
                ),
            );
        }
        if !png.ends_with(PNG_END) {
            return fail(
                EXIT_FAILED,
                "the screenshot is cut short; nothing was saved",
            );
        }
        save(&path, png).map_err(|e| Failure {
            code: EXIT_FAILED,
            message: format!("{}: {e}", path.display()),
        })?;
        Ok(json!({ "serial": serial, "path": path, "bytes": png.len() }))
    }

    fn elements(&self, serial: &str) -> Outcome<Vec<Element>> {
        // uiautomator only writes files; this one lives for the length of the call.
        let out = self.remote(
            serial,
            "f=/data/local/tmp/mios-ui.$$.xml; uiautomator dump \"$f\" >&2 && cat \"$f\"; r=$?; rm -f \"$f\"; exit $r",
        )?;
        parse_ui(&out.text())
    }

    fn tap(
        &self,
        point: (Option<i64>, Option<i64>),
        text: Option<&str>,
        id: Option<&str>,
    ) -> Outcome<serde_json::Value> {
        let (text, id) = (text.filter(|t| !t.is_empty()), id.filter(|i| !i.is_empty()));
        // A tool call may fill in a coordinate it does not use: negative means none.
        let point = (point.0.filter(|n| *n >= 0), point.1.filter(|n| *n >= 0));
        let by_name = text.is_some() || id.is_some();
        let target = match point {
            (Some(x), Some(y)) if !by_name => Some((x, y)),
            (None, None) if by_name => None,
            _ => {
                return fail(
                    EXIT_FAILED,
                    "nothing was tapped: give either x and y, or the element's text or id",
                )
            }
        };
        let serial = self.select()?;
        let (x, y) = match target {
            Some(p) => p,
            None => {
                let e = find_element(&self.elements(&serial)?, text, id)?;
                (e.x, e.y)
            }
        };
        self.remote(&serial, &format!("input tap {x} {y}"))?;
        Ok(json!({ "serial": serial, "tapped": [x, y] }))
    }

    fn open(&self, target: &str) -> Outcome<serde_json::Value> {
        let start = |serial: &str, rest: &str| {
            let out = self.remote(serial, &format!("am start {rest}"))?;
            // am start ends with 0 also when nothing could be opened.
            let said = format!("{}\n{}", out.text(), String::from_utf8_lossy(&out.stderr));
            match said.lines().find(|l| l.trim_start().starts_with("Error")) {
                Some(line) => fail(EXIT_FAILED, format!("not opened: {}", line.trim())),
                None => Ok(()),
            }
        };
        if web_url(target) {
            let serial = self.select()?;
            start(
                &serial,
                &format!("-a android.intent.action.VIEW -d {}", remote_quote(target)),
            )?;
            return Ok(json!({ "serial": serial, "opened": target }));
        }
        if !package_name(target) {
            return fail(
                EXIT_FAILED,
                format!("{target:?} is neither an http(s) URL nor a package name such as com.android.chrome"),
            );
        }
        let serial = self.select()?;
        let out = self.remote(
            &serial,
            &format!("cmd package resolve-activity --brief -a android.intent.action.MAIN -c android.intent.category.LAUNCHER {target}"),
        )?;
        let text = out.text();
        let Some(activity) = text
            .lines()
            .map(str::trim)
            .find(|l| l.split_once('/').is_some_and(|(p, _)| p == target))
        else {
            return fail(
                EXIT_FAILED,
                format!("{target} is not installed or has no screen to open"),
            );
        };
        if target == self.config.vm_app {
            self.lift_vm_limit(&serial);
        }
        start(&serial, &format!("-n {}", remote_quote(activity)))?;
        Ok(json!({ "serial": serial, "opened": activity }))
    }

    fn install(&self, apk: &Path) -> Outcome<serde_json::Value> {
        let unusable = |why: String| Failure {
            code: EXIT_FAILED,
            message: format!("{}: {why}", apk.display()),
        };
        // An absolute path also cannot be taken for an option.
        let path = std::fs::canonicalize(apk).map_err(|e| unusable(e.to_string()))?;
        let mut magic = [0; 4];
        std::fs::File::open(&path)
            .and_then(|mut f| f.read_exact(&mut magic))
            .map_err(|e| unusable(e.to_string()))?;
        if &magic != b"PK\x03\x04" {
            return Err(unusable("this is not an APK file".into()));
        }
        let Some(file) = path.to_str() else {
            return Err(unusable("the path is not valid UTF-8".into()));
        };
        let serial = self.select()?;
        let out = self.call_until(
            &["-s", &serial, "install", "-r", file],
            Instant::now() + self.config.install_timeout,
        )?;
        if let Some(e) = lost(&serial, &out) {
            return Err(e);
        }
        if out.code != 0 || !out.text().lines().any(|l| l.trim() == "Success") {
            return fail(EXIT_FAILED, format!("not installed: {}", out.complaint()));
        }
        Ok(json!({ "serial": serial, "installed": path }))
    }

    fn logs(&self, package: Option<&str>, lines: Option<usize>) -> Outcome<String> {
        let max = self.config.log_max_lines;
        let lines = lines.filter(|n| *n > 0).unwrap_or(max).min(max);
        let package = package.filter(|p| !p.is_empty());
        if let Some(p) = package.filter(|p| !package_name(p)) {
            return fail(EXIT_FAILED, format!("{p:?} is not a package name"));
        }
        let serial = self.select()?;
        let mut command = format!("logcat -d -v time -t {lines}");
        if let Some(p) = package {
            let out = self.phone(&serial, &["shell", &format!("pidof -s {p}")])?;
            let pid: u32 = match out.text().trim().parse() {
                Ok(pid) => pid,
                Err(_) => return fail(EXIT_FAILED, format!("{p} is not running on the phone")),
            };
            command.push_str(&format!(" --pid={pid}"));
        }
        let text = self.remote(&serial, &command)?.text();
        let room = self.config.output_max_chars;
        let newest = text.lines().rev().take(lines);
        let newest: Vec<String> = newest.map(|l| shorten(l, room / 2)).collect();
        let mut used = 0;
        let fits = newest.iter().take_while(|l| {
            used += l.chars().count() + 1;
            used <= room
        });
        let mut out: Vec<String> = fits.cloned().collect();
        let left_out = newest.len() - out.len();
        out.reverse();
        if left_out > 0 {
            out.insert(0, format!("({left_out} older lines left out)"));
        }
        Ok(out.join("\n"))
    }

    fn ui(&self, filter: Option<&str>) -> Outcome<serde_json::Value> {
        let serial = self.select()?;
        let mut elements = self.elements(&serial)?;
        if let Some(f) = filter.filter(|f| !f.is_empty()).map(str::to_lowercase) {
            elements.retain(|e| {
                [&e.text, &e.desc, &e.id]
                    .iter()
                    .any(|v| v.to_lowercase().contains(&f))
            });
        }
        let (kept, left_out, shortened) = fitting(elements, self.config.output_max_chars);
        let mut out = json!({ "serial": serial, "elements": kept });
        if left_out > 0 {
            out["left_out"] = json!(left_out);
        }
        if left_out > 0 || shortened {
            out["hint"] = json!("too long to show in full: long texts end in ... and left_out counts missing elements; use filter to see fewer elements with more of their text");
        }
        Ok(out)
    }

    fn devices(&self) -> Outcome<serde_json::Value> {
        let devices = self.list()?;
        let rows: Vec<serde_json::Value> = devices
            .iter()
            .map(|d| {
                let mut row = json!(d);
                match d.state.as_str() {
                    "unauthorized" => row["to_do"] = json!(AUTHORIZE),
                    "offline" => row["to_do"] = json!(WAKE),
                    _ => {}
                }
                row
            })
            .collect();
        Ok(json!({ "devices": rows, "wireless": self.discover() }))
    }
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            // What arrived before a read error is still what adb said.
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = tx.send(bytes);
    });
    rx
}

fn shorten(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}...", &text[..at]),
        None => text.to_owned(),
    }
}

/// The elements that fit in `max` characters, how many do not, and whether texts were shortened. One
/// long text takes a share of the room, so the buttons around it stay in the list.
fn fitting(mut elements: Vec<Element>, max: usize) -> (Vec<Element>, usize, bool) {
    let size = |e: &Element| json!(e).to_string().chars().count() + 1;
    let mut shortened = false;
    if elements.iter().map(size).sum::<usize>() > max {
        let share = max / (2 * elements.len().clamp(1, 10));
        for value in elements.iter_mut().flat_map(|e| [&mut e.text, &mut e.desc]) {
            let short = shorten(value, share);
            shortened |= short != *value;
            *value = short;
        }
    }
    let all = elements.len();
    let mut used = 0;
    elements.retain(|e| {
        let fits = used + size(e) <= max;
        used += if fits { size(e) } else { 0 };
        fits
    });
    let left_out = all - elements.len();
    (elements, left_out, shortened)
}

/// The failure when adb itself says that the phone went away or stopped trusting this computer.
fn lost(serial: &str, out: &Output) -> Option<Failure> {
    if out.code == 0 {
        return None;
    }
    let gone = format!("device '{serial}' not found");
    String::from_utf8_lossy(&out.stderr).lines().find_map(|l| {
        let said = l.strip_prefix("error: ").or(l.strip_prefix("adb: "))?;
        let state = if said.contains("device unauthorized") {
            "unauthorized"
        } else if said.contains("device offline") {
            "offline"
        } else if said.contains(&gone) || said.contains("no devices/emulators found") {
            return fail::<()>(EXIT_NO_DEVICE, format!("phone {serial} went away: {WAKE}")).err();
        } else {
            return None;
        };
        in_state(serial, state).err()
    })
}

fn serials(devices: &[Device]) -> String {
    if devices.is_empty() {
        return "none".into();
    }
    devices
        .iter()
        .map(|d| format!("{} {}", d.serial, d.state))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The endpoints to connect to: the encrypted service, and the plain one only where a host has no other.
fn announced(found: &[Endpoint], wanted: impl Fn(&Endpoint) -> bool) -> Vec<String> {
    let secure = |host: &str| {
        found
            .iter()
            .any(|e| e.service == TLS_SERVICE && host_of(&e.endpoint) == host)
    };
    found
        .iter()
        .filter(|e| wanted(e))
        .filter(|e| e.service == TLS_SERVICE || !secure(host_of(&e.endpoint)))
        .map(|e| e.endpoint.clone())
        .collect()
}

fn usable(device: &Device) -> Outcome<String> {
    in_state(&device.serial, &device.state)
}

fn in_state(serial: &str, state: &str) -> Outcome<String> {
    match state {
        "device" => Ok(serial.to_owned()),
        "unauthorized" => fail(
            EXIT_UNAUTHORIZED,
            format!("{serial} is unauthorized: {AUTHORIZE}"),
        ),
        "offline" => fail(EXIT_OFFLINE, format!("{serial} is offline: {WAKE}")),
        state => fail(EXIT_FAILED, format!("{serial} is not usable: {state}")),
    }
}

/// A screenshot may replace an earlier PNG, never another kind of file.
fn replaceable(path: &Path) -> Outcome<()> {
    let refuse = |why: &str| fail(EXIT_FAILED, format!("{}: {why}", path.display()));
    let mut head = Vec::new();
    match std::fs::File::open(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => refuse(&e.to_string()),
        Ok(file) => match file.take(PNG_SIGNATURE.len() as u64).read_to_end(&mut head) {
            Err(e) => refuse(&e.to_string()),
            Ok(_) if head == PNG_SIGNATURE => Ok(()),
            Ok(_) => refuse("a file that is not a PNG is already there; choose another name"),
        },
    }
}

fn save(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut name = path
        .file_name()
        .ok_or_else(|| std::io::Error::from(ErrorKind::InvalidInput))?
        .to_owned();
    name.push(format!(".{}.part", std::process::id()));
    let part = path.with_file_name(name);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)
        .and_then(|mut f| f.write_all(bytes))
        .and_then(|()| std::fs::rename(&part, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    written
}

/// What the operation prints, and the exit code: 0, except for a program run by `shell`.
fn answer(adb: &Adb, command: &AndroidCommand) -> Outcome<(String, i32)> {
    let done = |serial: String, what: &str| json!({ "serial": serial, "done": what });
    let value = match command {
        AndroidCommand::Devices => adb.devices()?,
        AndroidCommand::Connect { endpoint } => {
            adb.connect(endpoint.as_deref().filter(|e| !e.is_empty()))?
        }
        AndroidCommand::Screenshot { path } => adb.screenshot(path)?,
        AndroidCommand::Ui { filter } => adb.ui(filter.as_deref())?,
        AndroidCommand::Tap { x, y, text, id } => {
            adb.tap((*x, *y), text.as_deref(), id.as_deref())?
        }
        AndroidCommand::Swipe { x1, y1, x2, y2, ms } => {
            let serial = adb.select()?;
            let ms = ms.map(|n| format!(" {n}")).unwrap_or_default();
            adb.remote(&serial, &format!("input swipe {x1} {y1} {x2} {y2}{ms}"))?;
            done(serial, "swipe")
        }
        AndroidCommand::Type { text } => {
            let command = input_text_command(text)?;
            let serial = adb.select()?;
            adb.remote(&serial, &command)?;
            done(serial, "type")
        }
        AndroidCommand::Key { key } => {
            let key = key.trim().to_ascii_uppercase();
            if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return fail(EXIT_FAILED, format!("{key:?} is not a key name or number"));
            }
            let number = key.chars().all(|c| c.is_ascii_digit());
            // KEYCODE_0..9 are the digit keys, so a lone number means the key's code, as in Android itself.
            let key = if number || key.starts_with("KEYCODE_") {
                key
            } else {
                format!("KEYCODE_{key}")
            };
            let serial = adb.select()?;
            adb.remote(&serial, &format!("input keyevent {key}"))?;
            done(serial, &key)
        }
        AndroidCommand::Open { target } => adb.open(target)?,
        AndroidCommand::Install { apk } => adb.install(apk)?,
        AndroidCommand::Logs { package, lines } => {
            return Ok((adb.logs(package.as_deref(), *lines)?, 0));
        }
        AndroidCommand::Shell { args } => {
            let serial = adb.select()?;
            let command: Vec<String> = args.iter().map(|a| remote_quote(a)).collect();
            let out = adb.phone(&serial, &["shell", &command.join(" ")])?;
            eprint!("{}", String::from_utf8_lossy(&out.stderr));
            return Ok((out.text(), out.code));
        }
    };
    Ok((value.to_string(), 0))
}

/// `miosd android …`. Returns the process exit code.
pub fn run(args: &AndroidArgs) -> i32 {
    let config = mios_resolver::resolve_merged(None, false)
        .map_err(|e| e.to_string())
        .and_then(|doc| Config::from_ssot(&doc));
    let config = match config {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[miosd] android: {e}");
            return EXIT_FAILED;
        }
    };
    match answer(&Adb::new(&config, args.serial.as_deref()), &args.op) {
        Ok((text, code)) => {
            print!("{text}{}", if text.ends_with('\n') { "" } else { "\n" });
            code
        }
        Err(e) => {
            eprintln!("[miosd] android: {}", e.message);
            e.code
        }
    }
}

#[cfg(unix)]
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const ATTACHED: &str = "192.0.2.17:40001    device product:example model:Example_Phone device:example transport_id:1\n";
    const MDNS: &str = "List of discovered mdns services\nadb-0A1B2C3D4E5F6G-aBcD12\t_adb-tls-connect._tcp\t192.0.2.17:40001\nadb-0A1B2C3D4E5F6G-aBcD12\t_adb._tcp\t192.0.2.17:5555\n";
    const SCREEN: &str = r#"<?xml version='1.0' encoding='UTF-8' standalone='yes' ?><hierarchy rotation="0"><node index="0" text="" resource-id="" class="android.widget.FrameLayout" content-desc="" clickable="false" bounds="[0,0][1440,3120]"><node text="Save &amp; close &gt; &#128512;" resource-id="com.x:id/save" class="android.widget.Button" content-desc="" clickable="true" bounds="[100,200][300,400]" /><node text="Twice" resource-id="" class="android.widget.TextView" content-desc="" clickable="false" bounds="[0,0][10,10]" /><node text="Twice" resource-id="" class="android.widget.TextView" content-desc="" clickable="false" bounds="[0,20][10,40]" /><node text="hidden" resource-id="" class="android.view.View" content-desc="a > b" clickable="true" bounds="[5,5][5,5]" /><node text="" resource-id="" class="android.view.View" content-desc="a > b" clickable="true" bounds="[-10,0][20,8]" /></node></hierarchy>"#;

    /// A stand-in adb. It appends each call to `calls` as one JSON-free line of [bracketed] arguments
    /// and answers from files. `shell` runs its joined arguments in a real shell whose `input`, `am`
    /// and other phone programs record what reached them, so quoting is proved and not assumed.
    struct Phone {
        dir: tempfile::TempDir,
    }

    impl Phone {
        fn new(devices: &str) -> Self {
            let phone = Phone {
                dir: tempfile::tempdir().unwrap(),
            };
            phone.answer("devices", devices);
            phone.answer("mdns", MDNS);
            phone.answer("connect", "connected to 192.0.2.17:40001\n");
            phone.answer("install", "Performing Streamed Install\nSuccess\n");
            phone.program(
                "adb",
                r#"for a in "$@"; do printf '[%s]' "$a" >> "$D/calls"; done; echo >> "$D/calls"
[ "$1" = -s ] && shift 2
op=$1; shift
case $op in
  shell|exec-out) c=$(printf %s "$*" | sed "s#/data/local/tmp#$D#g"); PATH="$D/phone:$PATH" exec sh -c "$c" ;;
  *) cat "$D/$op" ;;
esac"#,
            );
            fs::create_dir(phone.dir.path().join("phone")).unwrap();
            for name in [
                "input",
                "am",
                "logcat",
                "pidof",
                "cmd",
                "show",
                "uiautomator",
                "screencap",
            ] {
                phone.on_phone(name, "");
            }
            phone
        }

        fn answer(&self, name: &str, text: impl AsRef<[u8]>) {
            fs::write(self.dir.path().join(name), text).unwrap();
        }

        /// Written by a child process, so no test thread ever holds the program open for writing
        /// while another forks: that would make running it fail with "text file busy".
        fn program(&self, name: &str, body: &str) {
            let dir = self.dir.path();
            let text = format!("#!/bin/sh\nD='{}'\n{body}\n", dir.display());
            let status = Command::new("sh")
                .args(["-c", r#"printf %s "$2" > "$1" && chmod 755 "$1""#, "sh"])
                .arg(dir.join(name))
                .arg(text)
                .status()
                .unwrap();
            assert!(status.success());
        }

        fn on_phone(&self, name: &str, body: &str) {
            self.program(
                &format!("phone/{name}"),
                &format!(
                    "printf '{name}' >> \"$D/phone.log\"; for a in \"$@\"; do printf '[%s]' \"$a\" >> \"$D/phone.log\"; done; echo >> \"$D/phone.log\"\n{body}"
                ),
            );
        }

        fn screen(&self, xml: &str) {
            self.answer("screen.xml", xml);
            // The real tool talks on stdout and is given a path on the phone.
            self.on_phone(
                "uiautomator",
                r#"cp "$D/screen.xml" "$2" 2>/dev/null; echo "UI hierchary dumped to: $2""#,
            );
        }

        fn config(&self) -> Config {
            Config {
                binary: self.dir.path().join("adb").display().to_string(),
                serial: String::new(),
                hosts: Vec::new(),
                vm_app: "com.example.vm".into(),
                timeout: Duration::from_secs(20),
                operation_timeout: Duration::from_secs(60),
                install_timeout: Duration::from_secs(20),
                log_max_lines: 5,
                output_max_chars: 5000,
            }
        }

        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.dir.path().join(name)).unwrap_or_default()
        }

        fn run(&self, serial: Option<&str>, args: &[&str]) -> Outcome<(String, i32)> {
            answer(&Adb::new(&self.config(), serial), &parse(args).unwrap())
        }
    }

    fn parse(args: &[&str]) -> Result<AndroidCommand, clap::Error> {
        let cli = AndroidArgs::augment_args(clap::Command::new("android").no_binary_name(true));
        let matches = cli.try_get_matches_from(args)?;
        Ok(<AndroidArgs as clap::FromArgMatches>::from_arg_matches(&matches)?.op)
    }

    fn code(result: Outcome<(String, i32)>) -> i32 {
        result.unwrap_err().code
    }

    #[test]
    fn the_shipped_settings_load() {
        let text = include_str!("../../../../usr/share/mios/mios.toml");
        let mut doc: toml::Value = toml::from_str(text).unwrap();
        let c = Config::from_ssot(&doc).unwrap();
        assert_eq!((c.binary.as_str(), c.serial.as_str()), ("adb", ""));
        assert!(c.hosts.is_empty());
        // agent-pipe and the MCP server each wait 60 s for a tool.
        assert!(c.timeout < c.operation_timeout && c.operation_timeout < Duration::from_secs(60));
        // Negative control: no silent default for a missing or zero limit.
        doc["android"]["adb"]["timeout_s"] = toml::Value::Integer(0);
        assert!(Config::from_ssot(&doc).unwrap_err().contains("timeout_s"));
    }

    /// Every [verbs.android_*].cmd, with each placeholder filled, is a command line this program takes.
    #[test]
    fn the_shipped_tools_call_this_program() {
        let text = include_str!("../../../../usr/share/mios/mios.toml");
        let doc: toml::Value = toml::from_str(text).unwrap();
        let flag = regex::Regex::new(r"\{\w+\?(--\w+)\}").unwrap();
        let value = regex::Regex::new(r"\{\w+[!*]\}").unwrap();
        let mut seen = 0;
        for (name, verb) in doc["verbs"].as_table().unwrap() {
            let Some(op) = name.strip_prefix("android_") else {
                continue;
            };
            let cmd = verb["cmd"].as_str().unwrap();
            let filled = value
                .replace_all(&flag.replace_all(cmd, " $1 1"), " 1 ")
                .into_owned();
            assert!(!filled.contains('{'), "{filled}");
            let argv: Vec<&str> = filled.split_whitespace().collect();
            assert_eq!(argv[..3], ["/usr/libexec/mios/miosd", "android", op]);
            parse(&argv[2..]).unwrap_or_else(|e| panic!("{name}: {e}"));
            let wrong = [&argv[2..3], &["--no-such-option", "1"], &argv[3..]].concat();
            assert!(parse(&wrong).is_err(), "{name}");
            seen += 1;
        }
        assert_eq!(seen, 12);
    }

    #[test]
    fn device_and_discovery_lists_parse() {
        let text = format!("* daemon started successfully\nList of devices attached\n{ATTACHED}0A1B2C3D4E5F6G       unauthorized usb:1-2 transport_id:4\nX1   no permissions (missing udev rules? user is in the plugdev group); see [http://x] usb:3-1\n\n");
        let d = parse_devices(&text);
        assert_eq!(d.len(), 3);
        assert_eq!(d[0].serial, "192.0.2.17:40001");
        assert_eq!(
            (d[0].state.as_str(), d[0].model.as_str()),
            ("device", "Example Phone")
        );
        assert_eq!(d[0].transport, "wireless");
        assert_eq!(
            (d[1].state.as_str(), d[1].transport),
            ("unauthorized", "usb")
        );
        assert!(d[2].state.starts_with("no permissions"));
        let m = parse_mdns(MDNS);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].endpoint, "192.0.2.17:40001");
        // The plain endpoint is skipped where the host also offers the encrypted one.
        assert_eq!(announced(&m, |_| true), ["192.0.2.17:40001"]);
    }

    #[test]
    fn devices_reports_the_phone_and_what_to_do() {
        let phone = Phone::new(&format!("{ATTACHED}ABC\toffline\n"));
        let (text, _) = phone.run(None, &["devices"]).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["devices"][0]["model"], "Example Phone");
        assert!(v["devices"][0].get("to_do").is_none());
        assert!(v["devices"][1]["to_do"]
            .as_str()
            .unwrap()
            .contains("unlock"));
        assert_eq!(v["wireless"][0]["endpoint"], "192.0.2.17:40001");
    }

    #[test]
    fn the_state_of_the_phone_decides_the_exit_code() {
        for (devices, want) in [
            ("List of devices attached\n\n", EXIT_NO_DEVICE),
            ("A\tunauthorized\n", EXIT_UNAUTHORIZED),
            ("A\toffline\n", EXIT_OFFLINE),
            ("A\tdevice\nB\tdevice\n", EXIT_SEVERAL_DEVICES),
            ("A\trecovery\n", EXIT_FAILED),
        ] {
            let phone = Phone::new(devices);
            assert_eq!(code(phone.run(None, &["key", "home"])), want, "{devices}");
            assert_eq!(
                phone.read("phone.log"),
                "",
                "nothing reached a phone: {devices}"
            );
        }
        let e = Phone::new("A\tunauthorized\n").run(Some("A"), &["key", "home"]);
        assert!(e.unwrap_err().message.contains("Allow USB debugging"));
    }

    #[test]
    fn a_serial_picks_the_phone() {
        let phone = Phone::new(&format!("A\tdevice\n{ATTACHED}B\toffline\n"));
        // By adb serial, by address without the changing port, and by hardware serial.
        for (name, serial) in [
            ("A", "A"),
            ("192.0.2.17", "192.0.2.17:40001"),
            ("0A1B2C3D4E5F6G", "192.0.2.17:40001"),
        ] {
            phone.run(Some(name), &["key", "home"]).unwrap();
            let calls = phone.read("calls");
            let want = format!("[-s][{serial}][shell][input keyevent KEYCODE_HOME]");
            assert_eq!(calls.lines().last(), Some(want.as_str()));
        }
        assert_eq!(code(phone.run(Some("B"), &["key", "home"])), EXIT_OFFLINE);
        assert_eq!(code(phone.run(Some("C"), &["key", "home"])), EXIT_NO_DEVICE);
        // The setting is the default and the flag wins over it.
        let mut config = phone.config();
        config.serial = "A".into();
        assert_eq!(Adb::new(&config, None).select().unwrap(), "A");
        assert_eq!(Adb::new(&config, Some("")).select().unwrap(), "A");
        assert_eq!(
            Adb::new(&config, Some("B")).select().unwrap_err().code,
            EXIT_OFFLINE
        );
    }

    #[test]
    fn an_address_picks_a_phone_listed_by_its_announced_name() {
        let name = "adb-0A1B2C3D4E5F6G-aBcD12._adb-tls-connect._tcp";
        for listed in [name.to_owned(), format!("{name}.")] {
            let phone = Phone::new(&format!("A\tdevice\n{listed}\tdevice\n"));
            for wanted in ["192.0.2.17", "192.0.2.17:40001", "0A1B2C3D4E5F6G"] {
                let config = phone.config();
                let found = Adb::new(&config, Some(wanted)).select();
                assert_eq!(found.unwrap(), listed, "{wanted}");
            }
            // Negative control: another address, a stale port, and no announcement to go by.
            for wanted in ["192.0.2.1", "192.0.2.17:40002"] {
                let e = phone.run(Some(wanted), &["key", "home"]);
                assert_eq!(code(e), EXIT_NO_DEVICE, "{wanted}");
            }
            phone.answer("mdns", "");
            let e = phone.run(Some("192.0.2.17"), &["key", "home"]);
            assert_eq!(code(e), EXIT_NO_DEVICE);
        }
    }

    #[test]
    fn a_phone_lost_after_the_list_keeps_its_exit_code() {
        let phone = Phone::new("A\tdevice\n");
        let apk = phone.dir.path().join("x.apk");
        fs::write(&apk, b"PK\x03\x04rest").unwrap();
        let png = phone.dir.path().join("x.png");
        let ops = [
            &["ui"][..],
            &["shell", "--", "ls"],
            &["key", "home"],
            &["logs", "--package", "com.x.app"],
            &["install", apk.to_str().unwrap()],
            &["screenshot", png.to_str().unwrap()],
        ];
        for (said, want) in [
            ("error: device unauthorized.", EXIT_UNAUTHORIZED),
            ("adb: device offline", EXIT_OFFLINE),
            ("error: device 'A' not found", EXIT_NO_DEVICE),
        ] {
            phone.program(
                "adb",
                &format!(
                    r#"[ "$1" = devices ] && exec cat "$D/devices"; echo "{said}" >&2; exit 1"#
                ),
            );
            for args in ops {
                let e = phone.run(None, args).unwrap_err();
                assert_eq!(e.code, want, "{args:?}: {}", e.message);
                assert!(e.message.contains("unlock the phone"), "{}", e.message);
            }
        }
        // Negative control: another complaint, and a program on the phone that only fails.
        phone.program(
            "adb",
            r#"[ "$1" = devices ] && exec cat "$D/devices"; echo "error: closed" >&2; exit 1"#,
        );
        assert_eq!(code(phone.run(None, &["ui"])), EXIT_FAILED);
        assert_eq!(phone.run(None, &["shell", "--", "ls"]).unwrap().1, 1);
        // A screenshot passes adb's own words on.
        let e = phone.run(None, ops[5]).unwrap_err();
        assert!(e.message.contains("error: closed"), "{}", e.message);
    }

    #[test]
    fn silent_addresses_do_not_hold_up_the_phone_that_answers() {
        let phone = Phone::new(ATTACHED);
        phone.program(
            "adb",
            r#"[ "$1" = connect ] || exec cat "$D/$1"
case $2 in 192.0.2.17:*) cat "$D/connect" ;; *) exec sleep 30 ;; esac"#,
        );
        let mut config = phone.config();
        config.timeout = Duration::from_secs(2);
        phone.answer("devices", "");
        config.hosts = (1..5).map(|n| format!("192.0.2.{n}:5555")).collect();
        let began = Instant::now();
        assert_eq!(
            Adb::new(&config, None).connect(None).unwrap_err().code,
            EXIT_TIMEOUT
        );
        phone.answer("devices", ATTACHED);
        config.hosts.push("192.0.2.17:40001".into());
        let v = Adb::new(&config, None).connect(None).unwrap();
        assert_eq!(v["connected"][0]["serial"], "192.0.2.17:40001");
        // One after another, the two rounds take 16 s.
        assert!(began.elapsed() < Duration::from_secs(10));
        // The limit of the whole operation also cuts a single call short.
        config.timeout = Duration::from_secs(20);
        config.operation_timeout = Duration::from_millis(500);
        let began = Instant::now();
        let adb = Adb::new(&config, None);
        assert_eq!(
            adb.call(&["connect", "192.0.2.1"]).err().unwrap().code,
            EXIT_TIMEOUT
        );
        let e = adb.call(&["devices"]).err().unwrap();
        assert!(e.message.contains("no time was left"), "{}", e.message);
        assert!(began.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_long_text_does_not_hide_the_buttons() {
        let phone = Phone::new("A\tdevice\n");
        let node = |text: &str, y: u32| {
            format!(
                r#"<node text="{text}" resource-id="" class="a.B" content-desc="" clickable="true" bounds="[0,{y}][100,{}]" />"#,
                y + 10
            )
        };
        let long = "terms \u{e9} ".repeat(800);
        let page = |nodes: &str| format!("<hierarchy>{nodes}</hierarchy>");
        phone.screen(&page(
            &(node(&long, 0) + &node("Accept", 20) + &node("Cancel", 40)),
        ));
        let (text, _) = phone.run(None, &["ui"]).unwrap();
        assert!(text.chars().count() < 6000);
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        let e = v["elements"].as_array().unwrap();
        assert_eq!(e.len(), 3);
        assert!(e[0]["text"].as_str().unwrap().ends_with("..."));
        assert_eq!(
            (&e[1]["text"], &e[2]["text"]),
            (&json!("Accept"), &json!("Cancel"))
        );
        assert!(v["hint"].as_str().unwrap().contains("filter"));
        // A filter finds what the shortened list no longer shows, and an ordinary screen has no hint.
        phone.screen(&page(
            &(node(&format!("{long}end"), 0) + &node("Accept", 20)),
        ));
        let (text, _) = phone.run(None, &["ui", "--filter", "end"]).unwrap();
        assert_eq!(text.matches("\"class\"").count(), 1);
        phone.screen(&page(&node("Accept", 20)));
        assert!(!phone.run(None, &["ui"]).unwrap().0.contains("hint"));
        // An element that does not fit even so is skipped and counted, not the ones after it.
        let wide = format!(
            r#"<node text="" resource-id="{long}" class="a.B" content-desc="" clickable="true" bounds="[0,0][9,9]" />"#
        );
        phone.screen(&page(&(wide + &node("Accept", 20))));
        let v = Adb::new(&phone.config(), None).ui(None).unwrap();
        assert_eq!(
            (&v["elements"][0]["text"], &v["left_out"]),
            (&json!("Accept"), &json!(1))
        );
    }

    #[test]
    fn one_phone_listed_twice_is_one_phone() {
        let twice = format!("{ATTACHED}adb-0A1B2C3D4E5F6G-aBcD12._adb-tls-connect._tcp\tdevice\n");
        let phone = Phone::new(&twice);
        phone.run(None, &["key", "3"]).unwrap();
        assert!(phone
            .read("calls")
            .contains("[-s][192.0.2.17:40001][shell][input keyevent 3]"));
        // Negative control: without the announcement they may be two phones.
        phone.answer("mdns", "");
        assert_eq!(code(phone.run(None, &["key", "3"])), EXIT_SEVERAL_DEVICES);
    }

    #[test]
    fn a_silent_adb_ends_at_the_timeout() {
        let phone = Phone::new("A\tdevice\n");
        phone.program("adb", "exec sleep 30");
        let mut config = phone.config();
        config.timeout = Duration::from_millis(300);
        let began = Instant::now();
        let e = Adb::new(&config, None).select().unwrap_err();
        assert_eq!(e.code, EXIT_TIMEOUT);
        assert!(began.elapsed() < Duration::from_secs(10));
        config.binary = phone.dir.path().join("absent").display().to_string();
        assert_eq!(
            Adb::new(&config, None).select().unwrap_err().code,
            EXIT_NO_ADB
        );
    }

    /// What Android's InputShellCommand.sendText makes of its one argument.
    fn android_types(arg: &str) -> String {
        arg.replace("%s", " ")
    }

    #[test]
    fn typed_text_arrives_unchanged() {
        let phone = Phone::new("A\tdevice\n");
        for text in [
            "hello world",
            r#"it's "quoted" & piped | done; $HOME $(id) `id` \ * ? ~ # ! < >"#,
            "100% sure, 50%s, %%s % s %",
            "-d 1",
            " ",
        ] {
            phone.answer("phone.log", "");
            phone.run(None, &["type", "--", text]).unwrap();
            let log = phone.read("phone.log");
            let typed: String = log
                .lines()
                .map(|l| {
                    l.strip_prefix("input[text][")
                        .unwrap()
                        .strip_suffix(']')
                        .unwrap()
                })
                .map(android_types)
                .collect();
            assert_eq!(typed, text);
        }
        // Negative control: the same text without quoting does not survive the phone's shell.
        phone.answer("phone.log", "");
        let config = phone.config();
        let _ = Adb::new(&config, None).remote("A", "input text it;am start x");
        assert_eq!(phone.read("phone.log"), "input[text][it]\nam[start][x]\n");
    }

    #[test]
    fn text_the_phone_cannot_type_is_refused() {
        let phone = Phone::new("A\tdevice\n");
        for text in ["caf\u{e9}", "\u{1f600}", "two\nlines", ""] {
            assert_eq!(code(phone.run(None, &["type", text])), EXIT_FAILED);
        }
        assert_eq!(phone.read("calls"), "");
    }

    #[test]
    fn the_screen_becomes_a_short_list() {
        let phone = Phone::new("A\tdevice\n");
        phone.screen(SCREEN);
        let (text, _) = phone.run(None, &["ui"]).unwrap();
        let left = fs::read_dir(phone.dir.path()).unwrap().flatten();
        let left = left.filter(|e| e.file_name().to_string_lossy().starts_with("mios-ui"));
        assert_eq!(left.count(), 0, "the dump stays on the phone");
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        let e = v["elements"].as_array().unwrap();
        assert_eq!(
            e.len(),
            4,
            "neither the bare layout nor the element without area: {text}"
        );
        assert_eq!(
            e[0],
            json!({"text": "Save & close > \u{1f600}", "id": "com.x:id/save", "class": "Button", "clickable": true, "x": 200, "y": 300})
        );
        assert_eq!((&e[3]["desc"], &e[3]["x"]), (&json!("a > b"), &json!(5)));
        let (text, _) = phone.run(None, &["ui", "--filter", "SAVE"]).unwrap();
        assert_eq!(text.matches("class").count(), 1);
        let mut config = phone.config();
        config.output_max_chars = 120;
        let v = Adb::new(&config, None).ui(None).unwrap();
        assert_eq!(
            (v["elements"].as_array().unwrap().len(), &v["left_out"]),
            (1, &json!(3))
        );
        phone.screen("ERROR: could not get idle state.");
        let e = phone.run(None, &["ui"]).unwrap_err();
        assert!(e.message.contains("idle state"), "{}", e.message);
        assert!(parse_ui("<hierarchy><node text=\"a").is_err());
    }

    #[test]
    fn tap_needs_exactly_one_target() {
        let phone = Phone::new("A\tdevice\n");
        phone.screen(SCREEN);
        let taps = || {
            let log = phone.read("phone.log");
            log.lines()
                .filter(|l| l.starts_with("input"))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        for args in [
            &["tap", "--text", "Twice"][..],
            &["tap", "--text", "Sav"],
            &["tap", "--id", "save", "--text", "Twice"],
        ] {
            assert_eq!(
                code(phone.run(None, args)),
                EXIT_NOT_ONE_ELEMENT,
                "{args:?}"
            );
        }
        for args in [
            &["tap"][..],
            &["tap", "5"],
            &["tap", "--text", "Twice", "--", "5", "5"],
        ] {
            assert_eq!(code(phone.run(None, args)), EXIT_FAILED, "{args:?}");
        }
        assert!(taps().is_empty(), "a refused tap touched the phone");
        phone.run(None, &["tap", "--id", "save"]).unwrap();
        phone
            .run(None, &["tap", "--text", "a > b", "--", "-1", "-1"])
            .unwrap();
        phone.run(None, &["tap", "7", "9"]).unwrap();
        phone
            .run(None, &["swipe", "1", "2", "3", "4", "--ms", "500"])
            .unwrap();
        assert_eq!(
            taps(),
            [
                "input[tap][200][300]",
                "input[tap][5][4]",
                "input[tap][7][9]",
                "input[swipe][1][2][3][4][500]"
            ]
        );
    }

    #[test]
    fn a_screenshot_is_a_whole_png_or_nothing() {
        let phone = Phone::new("A\tdevice\n");
        let out = phone.dir.path().join("shot.png");
        let shot = || phone.run(None, &["screenshot", out.to_str().unwrap()]);
        phone.on_phone("screencap", r#"cat "$D/png""#);
        let whole = [PNG_SIGNATURE, b"\r\n\0\xff body", PNG_END].concat();
        phone.answer("png", "Error: no display");
        assert_eq!(code(shot()), EXIT_FAILED);
        phone.answer("png", &whole[..whole.len() - 3]);
        assert_eq!(code(shot()), EXIT_FAILED);
        assert!(!out.exists());
        phone.answer("png", &whole);
        shot().unwrap();
        shot().unwrap();
        assert_eq!(fs::read(&out).unwrap(), whole);
        fs::write(&out, "notes").unwrap();
        assert_eq!(code(shot()), EXIT_FAILED);
        assert_eq!(fs::read(&out).unwrap(), b"notes");
    }

    #[test]
    fn open_starts_a_url_or_an_installed_app() {
        let phone = Phone::new("A\tdevice\n");
        let url = "https://example.org/?a=1&b='x';$(id)";
        phone.run(None, &["open", url]).unwrap();
        let want = format!("am[start][-a][android.intent.action.VIEW][-d][{url}]\n");
        assert_eq!(phone.read("phone.log"), want);
        for bad in [
            "file:///sdcard/x",
            "intent://x",
            "https://",
            "com.x; reboot",
            "chrome",
            "http://a b",
        ] {
            assert_eq!(code(phone.run(None, &["open", bad])), EXIT_FAILED, "{bad}");
        }
        assert_eq!(
            phone.read("phone.log"),
            want,
            "a refused target reached the phone"
        );
        assert_eq!(
            code(phone.run(None, &["open", "com.x.app"])),
            EXIT_FAILED,
            "not installed"
        );
        phone.on_phone("cmd", "echo priority=0; echo 'com.x.app/.Main$Alias'");
        phone.run(None, &["open", "com.x.app"]).unwrap();
        assert!(phone
            .read("phone.log")
            .ends_with("am[start][-n][com.x.app/.Main$Alias]\n"));
        phone.on_phone(
            "am",
            "echo 'Error: Activity not started, unable to resolve Intent'",
        );
        assert_eq!(code(phone.run(None, &["open", url])), EXIT_FAILED);
    }

    #[test]
    fn connect_uses_the_announced_port_and_reads_the_answer() {
        let phone = Phone::new(ATTACHED);
        // Nothing named, an address without its port, and an exact endpoint.
        for args in [
            &["connect"][..],
            &["connect", "192.0.2.17"],
            &["connect", "192.0.2.17:40001"],
        ] {
            phone.answer("calls", "");
            let (text, _) = phone.run(None, args).unwrap();
            assert!(text.contains("Example Phone"));
            let calls = phone.read("calls");
            assert!(calls.contains("[connect][192.0.2.17:40001]\n"), "{calls}");
            assert!(
                !calls.contains("pair") && !calls.contains(":5555"),
                "{calls}"
            );
        }
        // adb ends with 0 in all of these.
        phone.answer("devices", "");
        phone.answer("connect", "failed to authenticate to 192.0.2.17:40001\n");
        assert_eq!(code(phone.run(None, &["connect"])), EXIT_UNAUTHORIZED);
        phone.answer(
            "connect",
            "failed to connect to '10.0.0.9:1': Connection refused\n",
        );
        assert_eq!(
            code(phone.run(None, &["connect", "10.0.0.9:1"])),
            EXIT_NO_DEVICE
        );
        phone.answer("connect", "already connected to 192.0.2.17:40001\n");
        phone.answer("devices", "192.0.2.17:40001\toffline\n");
        assert_eq!(code(phone.run(None, &["connect"])), EXIT_OFFLINE);
        phone.answer("mdns", "");
        phone.answer("calls", "");
        assert_eq!(code(phone.run(None, &["connect"])), EXIT_NO_DEVICE);
        assert!(
            !phone.read("calls").contains("connect"),
            "nothing announced, nothing tried"
        );
        // The hosts setting is used where discovery finds nothing.
        let mut config = phone.config();
        config.hosts = vec!["192.0.2.17:40001".into()];
        phone.answer("devices", ATTACHED);
        Adb::new(&config, None).connect(None).unwrap();
        assert_eq!(code(phone.run(None, &["connect", "--", "-x"])), EXIT_FAILED);
    }

    const PACKAGES: &str = r#"[ "$2" = list ] && printf 'package:com.example.vm.extra uid:10009\npackage:com.example.vm uid:10174,1010174\n' || printf '%s/.Main\n' "$8""#;

    #[test]
    fn connect_and_open_lift_the_memory_limit_of_the_vm_app_only() {
        const LIFTED: &str = "am[memory-limiter][ignore][10174]\n";
        let phone = Phone::new(ATTACHED);
        phone.on_phone("cmd", PACKAGES);
        phone.run(None, &["connect"]).unwrap();
        assert!(phone.read("phone.log").ends_with(LIFTED));

        phone.answer("phone.log", "");
        phone.run(None, &["open", "com.example.vm"]).unwrap();
        let want = format!("{LIFTED}am[start][-n][com.example.vm/.Main]\n");
        assert!(phone.read("phone.log").ends_with(&want), "before the start");

        phone.answer("phone.log", "");
        phone.run(None, &["open", "com.example.other"]).unwrap();
        assert!(!phone.read("phone.log").contains("memory-limiter"));

        let mut config = phone.config();
        config.vm_app.clear();
        phone.answer("phone.log", "");
        Adb::new(&config, None).connect(None).unwrap();
        assert_eq!(phone.read("phone.log"), "");
    }

    #[test]
    fn a_plugged_in_phone_counts_as_connected() {
        let phone = Phone::new("0A1B2C3D4E5F6G\tdevice usb:1-2\n");
        phone.on_phone("cmd", PACKAGES);
        phone.answer("connect", "cannot connect to 192.0.2.17:40001: refused\n");
        for mdns in [MDNS, ""] {
            phone.answer("mdns", mdns);
            phone.answer("phone.log", "");
            let (text, _) = phone.run(None, &["connect"]).unwrap();
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(v["connected"][0]["transport"], "usb");
            assert!(phone.read("phone.log").contains("memory-limiter"));
        }
        // An address that was asked for by name is still reported as unreachable.
        let asked = phone.run(None, &["connect", "192.0.2.17:40001"]);
        assert_eq!(code(asked), EXIT_NO_DEVICE);
    }

    #[test]
    fn a_phone_without_the_vm_app_or_the_limiter_still_connects() {
        let phone = Phone::new(ATTACHED);
        phone.on_phone("cmd", "echo package:com.example.vm.extra uid:10009");
        phone.run(None, &["connect"]).unwrap();
        assert!(!phone.read("phone.log").contains("am["));
        phone.on_phone("cmd", PACKAGES);
        phone.on_phone("am", "echo 'Error: unknown command' >&2; exit 255");
        phone.run(None, &["connect"]).unwrap();
        assert!(phone.read("phone.log").contains("memory-limiter"));
        assert_eq!(package_uid("package:a.b uid:x\n", "a.b"), None);
    }

    #[test]
    fn install_takes_an_apk_only() {
        let phone = Phone::new("A\tdevice\n");
        let apk = phone.dir.path().join("a b.apk");
        fs::write(&apk, b"PK\x03\x04rest").unwrap();
        let path = fs::canonicalize(&apk).unwrap();
        let args = ["install", apk.to_str().unwrap()];
        phone.run(None, &args).unwrap();
        assert!(phone
            .read("calls")
            .contains(&format!("[-s][A][install][-r][{}]\n", path.display())));
        phone.answer("install", "Failure [INSTALL_FAILED_OLDER_SDK]\n");
        let e = phone.run(None, &args).unwrap_err();
        assert!(e.message.contains("OLDER_SDK"));
        phone.answer("calls", "");
        fs::write(&apk, b"plain text").unwrap();
        assert_eq!(code(phone.run(None, &args)), EXIT_FAILED);
        assert_eq!(phone.read("calls"), "");
    }

    #[test]
    fn logs_stay_within_their_limits() {
        let phone = Phone::new("A\tdevice\n");
        phone.on_phone("logcat", "for i in 1 2 3 4 5 6 7 8; do echo line$i; done");
        let (text, _) = phone.run(None, &["logs", "--lines", "900"]).unwrap();
        assert_eq!(text, "line4\nline5\nline6\nline7\nline8");
        assert_eq!(phone.read("phone.log"), "logcat[-d][-v][time][-t][5]\n");
        let mut config = phone.config();
        config.output_max_chars = 12;
        let text = Adb::new(&config, None).logs(None, None).unwrap();
        assert_eq!(text, "(3 older lines left out)\nline7\nline8");
        phone.on_phone("logcat", "echo old; printf '%09000d\\n' 7");
        let (text, _) = phone.run(None, &["logs"]).unwrap();
        assert!(text.starts_with("old\n000") && text.ends_with("..."));
        assert_eq!(
            code(phone.run(None, &["logs", "--package", "com.x.app"])),
            EXIT_FAILED,
            "not running"
        );
        phone.on_phone("pidof", "echo 4711");
        phone
            .run(None, &["logs", "--package", "com.x.app", "--lines", "2"])
            .unwrap();
        assert!(phone
            .read("phone.log")
            .ends_with("logcat[-d][-v][time][-t][2][--pid=4711]\n"));
        assert_eq!(
            code(phone.run(None, &["logs", "--package", "a.b;id"])),
            EXIT_FAILED
        );
    }

    #[test]
    fn shell_keeps_every_argument_and_the_exit_code() {
        let phone = Phone::new("A\tdevice\n");
        phone
            .run(
                None,
                &[
                    "shell", "--", "show", "a b", "$HOME", "x;y", "", "-n", "it's",
                ],
            )
            .unwrap();
        assert_eq!(
            phone.read("phone.log"),
            "show[a b][$HOME][x;y][][-n][it's]\n"
        );
        let (text, code) = phone
            .run(
                None,
                &["shell", "--", "sh", "-c", "echo out | tr o O; exit 9"],
            )
            .unwrap();
        assert_eq!((text.as_str(), code), ("Out\n", 9));
    }
}
