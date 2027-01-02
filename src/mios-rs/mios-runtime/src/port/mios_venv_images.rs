// AI-hint: Checks, builds and runs the one container image that all services of [k3s.venv_images.services.*] share; each service keeps the command of its host unit.
// AI-related: usr/share/mios/mios.toml, usr/share/mios/k3s/venv-services/Containerfile, usr/share/mios/k3s/README.md
use super::mios_portal_icons::shell_words;
use crate::support::{at, http, repr, Outcome};
use mios_resolver::emit_shell::shlex_quote;
use regex::Regex;
use std::{
    collections::BTreeSet,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use toml::{Table, Value};

pub const TOOLS: &[crate::Tool] = &[("mios-venv-images", main)];

const TARGET: &str = "venv-services";
const USAGE: &str = "\
Usage:
  mios-venv-images check [--root DIR] [--service NAME]
  mios-venv-images build [--root DIR] [--service NAME] [--dry-run]
  mios-venv-images run --service NAME [--root DIR] [--dry-run]
  mios-venv-images verify-v1 --service NAME --host-url URL --image-url URL [--root DIR]";
/// The interpreters a unit may start; the base image holds them.
const PYTHONS: [&str; 2] = ["/usr/bin/python3", "/usr/lib/mios/agents/.venv/bin/python3"];

#[derive(Default)]
struct Call {
    command: String,
    root: PathBuf,
    service: String,
    dry_run: bool,
    host_url: String,
    image_url: String,
}

fn call(args: &[String]) -> Result<Call, String> {
    let mut call = Call {
        command: args[0].clone(),
        root: "/".into(),
        ..Call::default()
    };
    if !["check", "build", "run", "verify-v1"].contains(&args[0].as_str()) {
        return Err(format!("unknown subcommand: {}", args[0]));
    }
    let mut rest = args[1..].iter();
    while let Some(arg) = rest.next() {
        let (name, given) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        if arg == "--dry-run" {
            call.dry_run = true;
            continue;
        }
        if !["--root", "--service", "--host-url", "--image-url"].contains(&name) {
            return Err(format!("unrecognized argument: {arg}"));
        }
        let value = given.or_else(|| rest.next().cloned());
        let value = value.ok_or_else(|| format!("{name} needs a value"))?;
        match name {
            "--root" => call.root = value.into(),
            "--service" => call.service = value,
            "--host-url" => call.host_url = value,
            _ => call.image_url = value,
        }
    }
    let command = call.command.as_str();
    if matches!(command, "run" | "verify-v1") && call.service.is_empty() {
        return Err(format!("{command} requires --service"));
    }
    if call.dry_run && !matches!(command, "run" | "build") {
        return Err("--dry-run requires build or run".into());
    }
    Ok(call)
}

fn main(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{USAGE}");
        return 0;
    }
    let call = match call(args) {
        Ok(call) => call,
        Err(why) => {
            eprintln!("mios-venv-images: {why}\n{USAGE}");
            return 2;
        }
    };
    act(&call).unwrap_or_else(|why| {
        eprintln!("no image: {why}");
        1
    })
}

fn act(call: &Call) -> Outcome<i32> {
    let root = call.root.canonicalize();
    let root = root.map_err(|e| format!("{}: {e}", call.root.display()))?;
    let plan = Plan::read(&root, &call.service)?;
    let words = match call.command.as_str() {
        "check" => {
            let count = plan.services()?.len();
            println!("[mios-venv-images] check OK: {count} service(s), one image, target {TARGET}");
            return Ok(0);
        }
        "verify-v1" => return plan.verify(call),
        "build" => plan.build(&root),
        _ => plan.run(&call.service)?,
    };
    if call.dry_run {
        let words: Vec<_> = words.iter().map(|word| shlex_quote(word)).collect();
        println!("{}", words.join(" "));
        return Ok(0);
    }
    let done = Command::new(&words[0]).args(&words[1..]).status();
    let done = done.map_err(|e| format!("cannot execute {} plan: {e}", call.command))?;
    if !done.success() {
        eprintln!("no image: {} plan failed with {done}", call.command);
    }
    Ok(done.code().unwrap_or(1))
}

/// The settings after every check passed.
struct Plan {
    settings: Value,
    containerfile: PathBuf,
    base: String,
    image: String,
    user: String,
}

/// Text that is set and not empty.
fn word<'a>(table: &'a Value, path: &str) -> Option<&'a str> {
    at(table, path)?
        .as_str()
        .filter(|text| !text.trim().is_empty())
}

/// A command: a list of words, or one line that a shell would split into them.
fn command(value: Option<&Value>, place: &str) -> Result<Vec<String>, String> {
    let words = match value {
        Some(Value::Array(list)) => list
            .iter()
            .map(|word| Some(word.as_str()?.to_owned()).filter(|word| !word.is_empty()))
            .collect(),
        Some(Value::String(line)) => shell_words(line),
        _ => None,
    };
    words
        .filter(|words: &Vec<String>| !words.is_empty())
        .ok_or_else(|| format!("{place}: missing or invalid runtime command"))
}

/// Every line of the Containerfile that `pattern` finds, by its first group.
fn found(text: &str, pattern: &str) -> Outcome<Vec<String>> {
    let pattern = Regex::new(pattern)?;
    let lines = pattern.captures_iter(text);
    Ok(lines.map(|line| line[1].trim_end().to_owned()).collect())
}

/// Whether a COPY of the Containerfile puts `path` of the checkout at the same place in the image.
fn copied(copies: &[(String, String)], path: &str) -> bool {
    let relative = path.trim_start_matches('/');
    copies.iter().any(|(from, to)| {
        let from = from.trim_start_matches("./").trim_end_matches('/');
        let to = to.trim_end_matches('/');
        match relative.strip_prefix(from) {
            Some("") => to == path,
            Some(below) => below.starts_with('/') && format!("{to}{below}") == path,
            None => false,
        }
    })
}

/// Whether this command is a link to miosd, which the base image brings along with its links.
fn built_in(root: &Path, command: &str) -> bool {
    let target = std::fs::read_link(root.join(command.trim_start_matches('/')));
    let name = command.rsplit('/').next().unwrap_or_default();
    target.is_ok_and(|target| target.ends_with("miosd")) && crate::find(name).is_some()
}

/// A program of [build.native.categories], which the core image already carries; no source tree holds it.
fn native(settings: &Value, command: &str) -> bool {
    let Some((folder, name)) = command.rsplit_once('/') else {
        return false;
    };
    let categories = at(settings, "build.native.categories").and_then(Value::as_table);
    categories.into_iter().flat_map(Table::values).any(|group| {
        word(group, "install_dir") == Some(folder)
            && group
                .get("binaries")
                .and_then(Value::as_array)
                .is_some_and(|all| all.iter().any(|one| one.as_str() == Some(name)))
    })
}

impl Plan {
    fn read(root: &Path, only: &str) -> Outcome<Plan> {
        let settings = root.join("usr/share/mios/mios.toml");
        let containerfile = root.join("usr/share/mios/k3s/venv-services/Containerfile");
        let read = |path: &Path| {
            std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
        };
        let parsed: Result<Value, _> = read(&settings)?.parse();
        let settings = parsed.map_err(|e| format!("{}: {e}", settings.display()))?;
        let text = read(&containerfile)?;
        let need = |key: &str| {
            let path = format!("k3s.venv_images.{key}");
            word(&settings, &path)
                .map(str::to_owned)
                .ok_or_else(|| format!("{path} missing or invalid"))
        };
        let name = Regex::new("^[A-Za-z0-9][A-Za-z0-9._:/-]*$")?;
        let base_key = need("base")?;
        let base = word(&settings, &base_key).filter(|image| name.is_match(image));
        let base = base.ok_or_else(|| {
            format!("k3s.venv_images.base '{base_key}' does not resolve to an image")
        })?;
        let user = need("user")?;
        if !Regex::new("^[a-z_][a-z0-9_-]*$")?.is_match(&user) || user == "root" {
            return Err("k3s.venv_images.user must name the unprivileged host account".into());
        }
        let image = need("image")?;
        let (registry, tag) = (need("registry")?, need("tag")?);
        if !name.is_match(&image) {
            return Err("k3s.venv_images.image missing or invalid".into());
        }
        let place = format!("{}/", registry.trim_end_matches('/'));
        if !image.starts_with(&place) || !image.ends_with(&format!(":{tag}")) {
            return Err("k3s.venv_images.image conflicts with registry/tag".into());
        }
        let plan = Plan {
            base: base.to_owned(),
            settings: settings.clone(),
            containerfile,
            image,
            user,
        };
        plan.check_containerfile(&text)?;
        let problems = plan.problems(root, &text, only)?;
        if !problems.is_empty() {
            return Err(problems.join("\n").into());
        }
        Ok(plan)
    }

    fn check_containerfile(&self, text: &str) -> Outcome<()> {
        let fail = |why: &str| Err(format!("{}: {why}", self.containerfile.display()).into());
        let args = found(text, r"(?mi)^\s*(ARG\s+BASE_IMAGE\b.*)$")?;
        if args.len() != 1 || args[0].contains('=') {
            return fail("ARG BASE_IMAGE must be required and have no default");
        }
        let stages = found(text, r"(?mi)^[ \t]*FROM[ \t]+(.+)$")?;
        let wanted = ["${BASE_IMAGE}", "AS", TARGET];
        if stages.len() != 1 || !stages[0].split_whitespace().eq(wanted) {
            return fail("expected one venv-services target using BASE_IMAGE");
        }
        let users = found(text, r"(?mi)^[ \t]*USER[ \t]+(\S+)[ \t]*$")?;
        if users.last() != Some(&self.user) {
            return fail("final USER must match k3s.venv_images.user");
        }
        for key in ["ENTRYPOINT", "CMD"] {
            if found(text, &format!(r"(?mi)^\s*{key}\s+(.+?)\s*$"))? != ["[]"] {
                return fail(&format!(
                    "shared image must clear inherited {key} with {key} []"
                ));
            }
        }
        Ok(())
    }

    fn services(&self) -> Outcome<&Table> {
        let services = at(&self.settings, "k3s.venv_images.services").and_then(Value::as_table);
        let services = services.filter(|services| !services.is_empty());
        Ok(services.ok_or("k3s.venv_images.services missing or empty")?)
    }

    /// What is wrong with the services, one text each.
    fn problems(&self, root: &Path, text: &str, only: &str) -> Outcome<Vec<String>> {
        let services = self.services()?;
        let required = at(&self.settings, "k3s.venv_images.required_services");
        let required: Option<Vec<&str>> = required
            .and_then(Value::as_array)
            .and_then(|list| list.iter().map(Value::as_str).collect());
        let required = required
            .filter(|list| !list.is_empty() && list.iter().all(|name| !name.is_empty()))
            .ok_or("k3s.venv_images.required_services missing or invalid")?;
        let wanted: BTreeSet<_> = required.iter().copied().collect();
        if wanted.len() != required.len() {
            return Err("k3s.venv_images.required_services contains duplicate names".into());
        }
        let declared: BTreeSet<_> = services.keys().map(String::as_str).collect();
        let mut wrong: Vec<String> = Vec::new();
        for name in wanted.difference(&declared) {
            wrong.push(format!(
                "required service '{name}' is missing from services"
            ));
        }
        if !only.is_empty() && !declared.contains(only) {
            wrong.push(format!(
                "{only}: not declared in [k3s.venv_images.services]"
            ));
        }
        for name in declared.difference(&wanted) {
            wrong.push(format!("{name}: not in required_services"));
        }
        for table in ["ports", "units"] {
            if !self.settings.get(table).is_some_and(Value::is_table) {
                wrong.push(format!("[{table}] is missing or invalid"));
            }
        }
        let copy = Regex::new(r"(?mi)^\s*COPY\s+(\S+)\s+(\S+)\s*$")?;
        let copies: Vec<_> = copy
            .captures_iter(text)
            .map(|line| (line[1].to_owned(), line[2].to_owned()))
            .collect();
        let valid = Regex::new("^[A-Za-z0-9][A-Za-z0-9._-]*$")?;
        for (name, service) in services {
            if !valid.is_match(name) {
                wrong.push(format!("{}: invalid service name", repr(name)?));
            } else if !service.is_table() {
                wrong.push(format!("{name}: service definition is not a table"));
            } else {
                let found = self.service_problems(root, service, &copies);
                wrong.extend(found.into_iter().map(|why| format!("{name}: {why}")));
            }
        }
        Ok(wrong)
    }

    fn service_problems(
        &self,
        root: &Path,
        service: &Value,
        copies: &[(String, String)],
    ) -> Vec<String> {
        let mut wrong = Vec::new();
        let image = service.get("image");
        if image.is_some_and(|image| image.as_str() != Some(&self.image)) {
            wrong.push(format!(
                "image override conflicts with shared image '{}'",
                self.image
            ));
        }
        let unit = word(service, "unit").unwrap_or_default();
        if unit.is_empty() {
            wrong.push("missing host unit definition".into());
        }
        let host = self.settings.get("units");
        let host = host.and_then(|units| units.get(unit)?.get("Service"));
        let started = host.and_then(|host| host.get("ExecStart"));
        let account = host.and_then(|host| word(host, "User"));
        if started.is_some() && account != Some(&self.user) {
            wrong.push(format!("host unit {unit} must run as {}", self.user));
        }
        let mut kept = |words: Result<Vec<String>, String>| {
            words.unwrap_or_else(|why| {
                wrong.push(why);
                Vec::new()
            })
        };
        let words = kept(command(service.get("exec"), "exec"));
        let host_words = match started {
            Some(_) => kept(command(started, &format!("{unit}.Service.ExecStart"))),
            None => kept(Err(format!("host unit {unit} has no Service.ExecStart"))),
        };
        if !words.is_empty() && !host_words.is_empty() && words != host_words {
            wrong.push(format!("exec does not match {unit}.Service.ExecStart"));
        }
        let key = word(service, "port_key").unwrap_or_default();
        let port = self.settings.get("ports").and_then(|ports| ports.get(key));
        let port = port.and_then(Value::as_integer);
        if !port.is_some_and(|port| (1..=65535).contains(&port)) {
            wrong.push(format!("missing or invalid host port key '{key}'"));
        }
        if self.check_path(service).is_none() {
            wrong.push("missing or invalid check_path".into());
        }
        let Some((program, args)) = words.split_first() else {
            return wrong;
        };
        let place = |path: &str| root.join(path.trim_start_matches('/'));
        if !program.starts_with('/') {
            wrong.push(format!(
                "runtime command must be an absolute path: '{program}'"
            ));
        } else if !PYTHONS.contains(&program.as_str())
            && !built_in(root, program)
            && !native(&self.settings, program)
        {
            let file = std::fs::metadata(place(program));
            if !file.is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0) {
                wrong.push(format!(
                    "missing or non-executable source runtime command {program}"
                ));
            } else if !copied(copies, program) {
                wrong.push(format!(
                    "Containerfile does not copy runtime command {program}"
                ));
            }
        }
        for arg in args.iter().filter(|arg| arg.starts_with('/')) {
            if !place(arg).is_file() {
                wrong.push(format!("missing source entrypoint {arg}"));
            } else if !copied(copies, arg) {
                wrong.push(format!("Containerfile does not copy entrypoint {arg}"));
            }
        }
        wrong
    }

    /// The path that answers when this service is up: its own, else the shared one.
    fn check_path<'a>(&'a self, service: &'a Value) -> Option<&'a str> {
        let shared = at(&self.settings, "k3s.venv_images.check_path");
        let path = service.get("check_path").or(shared)?.as_str()?;
        path.starts_with('/').then_some(path)
    }

    fn build(&self, root: &Path) -> Vec<String> {
        let base = format!("BASE_IMAGE={}", self.base);
        let file = self.containerfile.display().to_string();
        let root = root.display().to_string();
        [
            "podman",
            "build",
            "--pull=never",
            "--build-arg",
            &base,
            "--target",
            TARGET,
            "-t",
            &self.image,
            "-f",
            &file,
            &root,
        ]
        .map(str::to_owned)
        .to_vec()
    }

    fn run(&self, name: &str) -> Outcome<Vec<String>> {
        let service = &self.services()?[name];
        let unit = word(service, "unit").unwrap_or_default();
        let mut words = ["podman", "run", "--rm", "--pull=never", "--user"]
            .map(str::to_owned)
            .to_vec();
        words.push(self.user.clone());
        let folder = self.settings["units"][unit]["Service"].get("WorkingDirectory");
        if let Some(folder) = folder.and_then(Value::as_str) {
            words.extend(["--workdir".into(), folder.to_owned()]);
        }
        words.push(self.image.clone());
        words.extend(command(service.get("exec"), name)?);
        Ok(words)
    }

    /// Whether the host's service and the container's give the same answer.
    fn verify(&self, call: &Call) -> Outcome<i32> {
        let host = call.host_url.trim_end_matches('/');
        let image = call.image_url.trim_end_matches('/');
        let refused = if host.is_empty() || image.is_empty() {
            "requires --service, --host-url and --image-url"
        } else if host == image {
            "requires distinct host and image URLs"
        } else {
            ""
        };
        if !refused.is_empty() {
            eprintln!("no image: verify-v1 {refused}");
            return Ok(2);
        }
        let name = &call.service;
        let path = self.check_path(&self.services()?[name]);
        let path = path.unwrap_or_default();
        let fetch = |url: &str| -> Outcome<serde_json::Value> {
            let url = format!("{url}{path}");
            let reply = http("GET", &url, &[], None, Duration::from_secs(10))?;
            if !(200..300).contains(&reply.status) {
                return Err(format!("{url} answers {}", reply.status).into());
            }
            Ok(serde_json::from_slice(&reply.body)?)
        };
        let failed = |e| format!("verify-v1 request failed: {e}");
        if fetch(host).map_err(failed)? != fetch(image).map_err(failed)? {
            eprintln!("[mios-venv-images] verify-v1 MISMATCH for {name} at {path}");
            return Ok(1);
        }
        println!("[mios-venv-images] verify-v1 OK for {name} at {path}");
        Ok(0)
    }
}
