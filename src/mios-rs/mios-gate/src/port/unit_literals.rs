// AI-hint: Literal ports, addresses and leftover placeholders in units, and the values that rendered files must carry.
// AI-related: automation/98-drift-checks.sh, usr/share/mios/mios.toml, src/mios-rs/mios-gate/src/port/support.rs
use super::support::{
    at, native_bin, repr, repr_str, ssot, strings, text, toml_file, try_walk, under, walk,
};
use super::support::{executable, Check, Ctx, Walk, SSOT};
use super::tasks::lines;
use super::unit_files::{read, regex, string};
use crate::protected_refs::{continues, declares_unit_environment, directive_of, is_comment};
use mios_resolver::{emit::build_exports_map, ports::derive_ports, stack_offset_of};
use regex::{Captures, Regex};
use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Command;
use toml::Value;

pub const CHECKS: &[super::Named] = &[
    ("generated-templates", |c| or_not_run(templates(&c.root))),
    ("fetch-recorded", |c| or_not_run(fetches(&c.root))),
    ("no-residual-placeholders", |c| {
        let deployed = std::env::var("MIOS_DEPLOYED_UNITS").is_ok_and(|v| v == "1")
            || c.root.canonicalize().is_ok_and(|r| r == Path::new("/"));
        or_not_run(residual(&c.root, deployed))
    }),
    ("internal-ports-distinct", |c| {
        or_not_run(internal_ports(&c.root))
    }),
    ("unit-port-float", |c| {
        let mode = std::env::var("MIOS_UNIT_PORT_FLOAT_MODE").ok();
        or_not_run(bare_ports(&c.root, mode.filter(|m| !m.is_empty())))
    }),
    ("condition-fidelity", |c| or_not_run(conditions(c))),
    ("floated-env-backed", |c| or_not_run(floated(&c.root))),
    ("no-tailnet-ip-literal", |c| or_not_run(tailnet(c))),
];

const WHOLE: Walk = Walk {
    extra_skip: &[],
    skip_dotfiles: false,
    whole: true,
};
const UNITS: &str = "usr/lib/systemd/system";
const QUADLETS: [&str; 2] = ["usr/share/containers/systemd", "etc/containers/systemd"];

fn or_not_run(outcome: Result<Check, String>) -> Check {
    outcome.unwrap_or_else(Check::cannot_run)
}

/// The entries of the table at `dotted`; none when absent.
fn table<'a>(ssot: &'a Value, dotted: &str) -> Result<Vec<(&'a String, &'a Value)>, String> {
    match at(ssot, dotted) {
        None => Ok(Vec::new()),
        Some(Value::Table(table)) => Ok(table.iter().collect()),
        Some(_) => Err(format!("{SSOT}: [{dotted}] is not a table")),
    }
}

/// Every match of `re` in `line` for which `free` accepts the text before and after it; the
/// search resumes inside a match that it refuses.
fn guarded<'a>(re: &Regex, line: &'a str, free: fn(&str, &str) -> bool) -> Vec<Captures<'a>> {
    let (mut found, mut from) = (Vec::new(), 0);
    while let Some(c) = re.captures_at(line, from) {
        let Some(m) = c.get(0) else { break };
        if free(&line[..m.start()], &line[m.end()..]) {
            from = m.end();
            found.push(c);
        } else {
            // Both patterns start with an ASCII character.
            from = m.start() + 1;
        }
    }
    found
}

/// The entries of `dir` whose name `wanted` accepts, sorted; none when it cannot be listed.
fn listed(dir: &Path, wanted: impl Fn(&str) -> bool) -> Vec<(String, PathBuf)> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut found: Vec<_> = entries
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .filter(|(name, _)| wanted(name))
        .collect();
    found.sort();
    found
}

/// Each `generated = true` template has a generator whose own comparison agrees.
fn templates(root: &Path) -> Result<Check, String> {
    let ssot = ssot(root).map_err(|e| {
        format!("check_generated_templates could not read mios.toml [templates.*]: {e}")
    })?;
    let mut declared: Vec<_> = table(&ssot, "templates")?
        .into_iter()
        .filter(|(_, t)| t.get("generated").and_then(Value::as_bool) == Some(true))
        .collect();
    declared.sort_by_key(|(name, _)| *name);
    let (mut findings, mut agree) = (Vec::new(), Vec::new());
    for (name, template) in declared {
        let text = |key: &str| template.get(key).and_then(Value::as_str);
        let wrong = if !text("generator").is_some_and(|g| root.join(g).is_file()) {
            "generator missing or not a file".to_owned()
        } else {
            match text("generator_check").filter(|c| c.contains("{root}") && c.contains("--check"))
            {
                None => "generator_check must be a '{root}' command ending in --check".to_owned(),
                Some(command) if agrees(root, command)? => {
                    agree.push(format!("generated template '{name}' matches its generator"));
                    continue;
                }
                Some(command) => {
                    let program = command.split(' ').next().unwrap_or_default();
                    findings.push(format!("[templates.{name}] generated=true diverges from its generator ({program}); regenerate, do not hand-edit"));
                    continue;
                }
            }
        };
        findings.push(format!("[templates.{name}] generated=true: {wrong}"));
    }
    Ok(Check::of(findings, agree.join("\n")))
}

/// Whether the shell command `check` succeeds in `root`. A program that is not on PATH is looked
/// up among the MiOS programs.
fn agrees(root: &Path, check: &str) -> Result<bool, String> {
    let mut command = check.replace("{root}", &root.to_string_lossy());
    let program = check.split(' ').next().unwrap_or_default();
    let env = |name: &str| std::env::var_os(name);
    let path = env("PATH").unwrap_or_default();
    if !std::env::split_paths(&path).any(|dir| executable(&dir.join(program))) {
        if let Some(native) = native_bin(root, program, "", env, Path::new("/")) {
            command = format!("{}{}", native.display(), &command[program.len()..]);
        }
    }
    let run = Command::new("bash")
        .args(["-uo", "pipefail", "-c", &command])
        .current_dir(root)
        .output();
    run.map(|out| out.status.success())
        .map_err(|e| format!("bash could not be run: {e}"))
}

/// Every build step that fetches over the network records what it got, or is exempt for a reason.
fn fetches(root: &Path) -> Result<Check, String> {
    let ssot = ssot(root)?;
    let fetch = regex(r"(?:^|[^\w-])(?:scurl|curl|wget|mios_fetch_verified)\s")?;
    let record = regex(r"mios_record_resolved|record_version|binaries\.tsv")?;
    let exemptions = table(&ssot, "security.binary_fetch_exempt")?;
    let exempt = |step: &str| exemptions.iter().find(|(n, _)| *n == step);
    let mut findings = Vec::new();
    let numbered = regex(r"^[0-9]{2}-.*\.sh$")?;
    let steps = listed(&root.join("automation"), |name| {
        numbered.is_match(name) && !name.starts_with("98-")
    });
    for (step, path) in &steps {
        let mut code = lines(&read(path)?);
        code.retain(|l| !l.trim_start().starts_with('#'));
        let code = code.join("\n");
        let (fetches, records) = (fetch.is_match(&code), record.is_match(&code));
        let wrong = match exempt(step) {
            Some((_, why)) if string(why).trim().is_empty() => "exempt entry has no reason",
            Some(_) if records => "exempt but records; remove the exempt entry",
            Some(_) if !fetches => "exempt but has no fetch site; remove the entry",
            None if fetches && !records => {
                "fetches over the network with no record_version/mios_record_resolved"
            }
            _ => continue,
        };
        findings.push(format!("{step}: {wrong}"));
    }
    for (name, _) in &exemptions {
        if !steps.iter().any(|(step, _)| step == *name) {
            findings.push(format!(
                "{name}: exempt entry names a step that does not exist"
            ));
        }
    }
    Ok(Check::of(
        findings,
        "every automation fetch records a binaries.tsv/version row or is SSOT-exempt",
    ))
}

/// No `${MIOS_*}` that neither the renderer nor systemd fills in is left in a unit.
fn residual(root: &Path, deployed: bool) -> Result<Check, String> {
    let path = root.join(SSOT);
    if !path.is_file() {
        return Err(format!("{}: missing SSOT", path.display()));
    }
    let mut ssot = ssot(root)?;
    derive_ports(&mut ssot);
    let exports = build_exports_map(&ssot, stack_offset_of(&ssot));
    let rendered = strings(&ssot, "build.quadlet_render.extensions");
    let mut runtime = strings(&ssot, "build.quadlet_render.runtime_ref_directives");
    if runtime.is_empty() {
        let exec = ["", "Pre", "Post"].map(|s| format!("ExecStart{s}"));
        let rest = ["ExecStop", "ExecStopPost", "ExecReload", "ExecCondition"];
        runtime = exec.into_iter().chain(rest.map(str::to_owned)).collect();
    }
    let marker = at(&ssot, "build.quadlet_render.generated_marker").and_then(Value::as_str);
    let marker = marker
        .filter(|m| !m.is_empty())
        .unwrap_or("DO NOT EDIT -- regenerate via");
    let placeholder = regex(r"\$\{(MIOS_[A-Za-z0-9_]+)(:-[^}]*)?\}")?;

    let (mut findings, mut scanned) = (Vec::new(), 0);
    for dir in [UNITS].into_iter().chain(QUADLETS) {
        let base = root.join(dir);
        if !base.is_dir() {
            continue;
        }
        let quadlets = dir != UNITS;
        for path in try_walk(&base, WHOLE)?.iter().filter(|p| p.is_file()) {
            let Ok(body) = text(path) else { continue };
            scanned += 1;
            let body = lines(&body);
            let generated = body.iter().take(5).any(|l| l.contains(marker));
            let has_environment = declares_unit_environment(&body.join("\n"));
            let extension = path.extension().map_or("".into(), |e| e.to_string_lossy());
            let mut at_runtime = false;
            for (n, line) in body.iter().enumerate() {
                if is_comment(line) {
                    continue;
                }
                let directive = directive_of(line).unwrap_or_default();
                at_runtime |= has_environment && runtime.iter().any(|d| d == directive);
                // `$${` is the shell's own reference, escaped for systemd.
                for found in guarded(&placeholder, line, |before, _| !before.ends_with('$')) {
                    let name = &found[1];
                    // systemd expands the bare form, never a default.
                    if at_runtime && found.get(2).is_none() {
                        continue;
                    }
                    let renders = rendered.iter().any(|r| *r == extension);
                    // Phase 34 has yet to render these: a unit's source, and a generated Quadlet.
                    if !deployed && quadlets == generated && renders && exports.contains_key(name) {
                        continue;
                    }
                    let why = if deployed {
                        "unrendered placeholder in deployed unit tree".to_owned()
                    } else if quadlets || generated {
                        "residual placeholder in rendered/generated Quadlet unit".to_owned()
                    } else if !renders {
                        let extension = Some(&*extension).filter(|e| !e.is_empty());
                        format!(
                            "extension .{} is not in [build.quadlet_render].extensions",
                            extension.unwrap_or("<none>")
                        )
                    } else {
                        format!("{name} is not exported by the SSOT")
                    };
                    findings.push(format!(
                        "{}:{}: residual placeholder {} ({why})",
                        under(path, root),
                        n + 1,
                        &found[0]
                    ));
                }
                at_runtime &= continues(line);
            }
        }
    }
    Ok(Check::of(findings, format!("no residual un-allowlisted ${{MIOS_*}} placeholders ({scanned} unit/Quadlet files checked)")))
}

/// Every pair names two declared TCP ports, and no internal port equals its published sibling.
fn internal_ports(root: &Path) -> Result<Check, String> {
    let ssot = ssot(root)?;
    let Some(ports) = ssot.get("ports").and_then(Value::as_table) else {
        let missing = "[ports] is missing or not a table in mios.toml".to_owned();
        return Ok(Check::of(vec![missing], ""));
    };
    let pairs = ports.get("internal_pairs").and_then(Value::as_table);
    let mut pairs: Vec<_> = pairs.into_iter().flatten().collect();
    pairs.sort_by_key(|(internal, _)| *internal);
    let mut findings = Vec::new();
    if pairs.is_empty() {
        findings.push("[ports.internal_pairs] is missing or empty in mios.toml".to_owned());
    }
    for (internal, published) in &pairs {
        if internal.trim().is_empty() {
            findings.push(format!(
                "[ports.internal_pairs] has invalid internal key {}: expected nonempty string",
                repr_str(internal)
            ));
            continue;
        }
        let Some(published) = published.as_str().filter(|name| !name.trim().is_empty()) else {
            findings.push(format!("[ports.internal_pairs].{internal} has invalid published sibling {}: expected nonempty string", repr(published)));
            continue;
        };
        let Some(outer) = ports.get(published) else {
            findings.push(format!(
                "[ports].{published} (published sibling of {internal}) is not defined"
            ));
            continue;
        };
        let Some(inner) = ports.get(*internal) else {
            findings.push(format!(
                "[ports].{internal} (internal sibling of {published}) is not defined"
            ));
            continue;
        };
        let mut valid = true;
        for (name, port) in [(internal.as_str(), inner), (published, outer)] {
            if !port.as_integer().is_some_and(|n| (1..=65535).contains(&n)) {
                valid = false;
                findings.push(format!(
                    "[ports].{name} = {} is not a valid TCP port",
                    repr(port)
                ));
            }
        }
        if valid && inner == outer {
            findings.push(format!(
                "[ports].{internal} = {} equals its published sibling {published}",
                repr(inner)
            ));
        }
    }
    let summary = format!("{} internal/published pairs distinct", pairs.len());
    Ok(Check::of(findings, summary))
}

/// No systemd unit names a [ports] value as a literal; only in mode "hard" is one a failure.
fn bare_ports(root: &Path, mode: Option<String>) -> Result<Check, String> {
    let ssot = ssot(root)?;
    let declared = || at(&ssot, "security.unit_port_float.mode").map(string);
    let mode = mode.or_else(declared).unwrap_or("soft".into());
    let ports: BTreeSet<_> = table(&ssot, "ports")?
        .into_iter()
        .filter_map(|(_, port)| port.as_integer())
        .filter(|port| *port >= 1024)
        .map(|port| port.to_string())
        .collect();
    let exempt = strings(&ssot, "security.nohc_allowlist.exempt_patterns");
    // The look-ahead those patterns end in, which this engine does not have.
    let exempt = exempt.iter().map(|p| match p.strip_suffix("(?![0-9])") {
        Some(port) => regex(&format!("(?:{port})(?:[^0-9]|$)")),
        None => regex(p),
    });
    let exempt = exempt.collect::<Result<Vec<_>, _>>()?;
    let setting = regex(r"^(Listen(?:Stream|Datagram)|Exec\w+|Environment)\s*=(.*)$")?;
    let address = regex(r"(?:(?:localhost|127\.0\.0\.1)?:)(\d+)")?;
    let mut bare = Vec::new();
    for extension in [".service", ".socket", ".timer", ".path"] {
        let units = listed(&root.join(UNITS), |name| {
            name.ends_with(extension) && !name.starts_with('.')
        });
        for (_, path) in units {
            for (n, line) in read(&path)?.lines().enumerate() {
                let Some(set) = setting.captures(line.trim()) else {
                    continue;
                };
                let value = &set[2];
                let named = address.captures_iter(value).filter(|a| {
                    (4..=5).contains(&a[1].chars().count())
                        && !exempt.iter().any(|e| e.is_match(&a[0]))
                });
                let mut named: Vec<_> = named.map(|a| a[1].to_owned()).collect();
                if set[1].starts_with("Listen") {
                    named.push(value.trim().to_owned());
                }
                if let Some(port) = named.iter().find(|p| ports.contains(*p)) {
                    bare.push(format!(
                        "{}:{}: bare port {port} -- write it ${{MIOS_PORT_*}}",
                        under(&path, root),
                        n + 1
                    ));
                }
            }
        }
    }
    let summary = format!("unit-port-float mode={mode} bare={}", bare.len());
    if mode == "hard" && !bare.is_empty() {
        bare.push(summary);
        return Ok(Check::of(bare, ""));
    }
    Ok(Check {
        notes: bare,
        ..Check::pass(summary)
    })
}

/// The Condition*/Assert* lines of the shipped units and of what the SSOT renders are the same.
/// Operands: `[SHIPPED [RENDERED]]`, two directories of units.
fn conditions(ctx: &Ctx) -> Result<Check, String> {
    let gate = regex(r"^\s*((?:Condition|Assert)[A-Za-z]+)\s*=\s*(.*?)\s*$")?;
    let gates = |unit: &str| {
        let lines = unit.lines().filter_map(|l| gate.captures(l));
        let mut gates: Vec<_> = lines.map(|g| format!("{}={}", &g[1], &g[2])).collect();
        gates.sort();
        gates
    };
    let shipped = ctx.args.first();
    let shipped = shipped.map_or_else(|| ctx.root.join(UNITS), PathBuf::from);
    let rendered: Vec<(String, String)> = if let Some(dir) = ctx.args.get(1).map(Path::new) {
        let files = walk(dir, WHOLE).into_iter().filter(|f| f.is_file());
        let units = files.map(|f| Ok((under(&f, dir), read(&f)?)));
        let mut units = units.collect::<Result<Vec<_>, String>>()?;
        units.sort();
        units
    } else {
        let units = mios_unit_gen::render_units(&text(&ctx.root.join(SSOT))?);
        let units = units.map_err(|e| format!("the units cannot be rendered: {e}"))?;
        units.into_iter().collect()
    };
    let (mut findings, mut checked) = (Vec::new(), 0);
    for (name, unit) in &rendered {
        let path = shipped.join(name);
        if !path.is_file() {
            continue;
        }
        checked += 1;
        let (ours, theirs) = (gates(&read(&path)?), gates(unit));
        for (verb, from, to) in [("drops", &ours, &theirs), ("adds", &theirs, &ours)] {
            let lone = from.iter().filter(|line| !to.contains(line));
            findings.extend(lone.map(|line| format!("{name}: generated unit {verb} {line}")));
        }
    }
    if checked == 0 {
        findings.push("no shipped unit is rendered, so nothing was compared".to_owned());
    }
    Ok(Check::of(
        findings,
        format!("{checked} units checked, every Condition*/Assert* line identical"),
    ))
}

/// Every `${MIOS_*}` a unit leaves to systemd is a name the resolver emits, in a unit that reads
/// the file it is emitted to.
fn floated(root: &Path) -> Result<Check, String> {
    const BASELINE: &str = "usr/share/mios/reference/env-baseline.txt";
    let baseline = root.join(BASELINE);
    if !baseline.is_file() {
        return Err(format!(
            "{BASELINE} is absent, so no floated name can be looked up"
        ));
    }
    let baseline = lines(&text(&baseline)?);
    let emitted: BTreeSet<_> = baseline
        .iter()
        .filter_map(|l| Some(l.split_once('=')?.0))
        .collect();
    let backed = regex(r"^EnvironmentFile=-?/etc/mios/(userenv\.sh|install\.env)\s*$")?;
    let name = regex(r"\$\{(MIOS_[A-Z0-9_]+)[^}]*\}|\$(MIOS_[A-Z0-9_]+)")?;
    let expanded = regex(r"^(Exec\w*|Environment|Listen\w+|Label|PublishPort|Annotation)=")?;
    let (mut findings, mut seen) = (Vec::new(), false);
    for dir in [UNITS, QUADLETS[0], "etc/systemd/system"] {
        let base = root.join(dir);
        if !base.is_dir() {
            continue;
        }
        let mut units = try_walk(&base, WHOLE)?;
        units.sort();
        for path in units {
            let extension = path.extension().and_then(|e| e.to_str());
            let unit = matches!(
                extension,
                Some("service" | "socket" | "container" | "timer" | "path")
            );
            if !unit || !path.is_file() {
                continue;
            }
            seen = true;
            let body = lines(&read(&path)?);
            let settings: Vec<_> = body.iter().map(|l| l.trim()).collect();
            let names: BTreeSet<_> = settings
                .iter()
                .filter(|l| expanded.is_match(l))
                .flat_map(|l| name.captures_iter(l))
                .filter_map(|c| c.get(1).or(c.get(2)))
                .map(|m| m.as_str())
                .collect();
            let path = under(&path, root);
            if !names.is_empty() && !settings.iter().any(|l| backed.is_match(l)) {
                let names: Vec<_> = names.iter().copied().collect();
                findings.push(format!(
                    "{path} floats {} without EnvironmentFile=-/etc/mios/userenv.sh",
                    names.join(",")
                ));
            }
            let unknown = names.difference(&emitted);
            findings
                .extend(unknown.map(|n| format!("{path} floats {n} not produced by the resolver")));
        }
    }
    if !seen {
        findings.push("no unit file found, so nothing was verified".to_owned());
    }
    Ok(Check::of(
        findings,
        "all floated MIOS_* are produced and backed",
    ))
}

/// No address of the tailnet's 100.64.0.0/10 but those the SSOT names. Operand: `[TOML]`.
fn tailnet(ctx: &Ctx) -> Result<Check, String> {
    let toml = ctx.args.first();
    let toml = toml.map_or_else(|| ctx.root.join(SSOT), PathBuf::from);
    let ssot = toml_file(&toml)?;
    let mut declared = strings(&ssot, "network.tailnet_literal_allow");
    let own = at(&ssot, "network.win_tailscale_ip").and_then(Value::as_str);
    declared.extend(own.map(|ip| ip.trim().to_owned()));
    let toml = toml.canonicalize().ok();
    let address = regex(r"100(?:\.[0-9]{1,3}){3}")?;
    let skip = regex(concat!(
        r"(^|/)(test[-_][^/]*|[^/]*[-_]test\.[a-z]+|manifest\.json)$",
        r"|\.md$|/reference/|/tests?/"
    ))?;
    let mut findings = Vec::new();
    for top in ["automation", "usr", "etc"] {
        for path in walk(&ctx.root.join(top), WHOLE) {
            let rel = under(&path, &ctx.root);
            if skip.is_match(&rel) || !path.is_file() || path.canonicalize().ok() == toml {
                continue;
            }
            let Ok(body) = text(&path) else { continue };
            for (n, line) in lines(&body).iter().enumerate() {
                for found in guarded(&address, line, stands_alone) {
                    let ip = &found[0];
                    let inside = ip
                        .parse::<Ipv4Addr>()
                        .is_ok_and(|a| a.octets()[1] & 0xc0 == 64);
                    if inside && !declared.iter().any(|d| d == ip) {
                        findings.push(format!("{rel}:{}: tailnet literal {ip} is not [network].win_tailscale_ip or tailnet_literal_allow", n + 1));
                    }
                }
            }
        }
    }
    Ok(Check::of(
        findings,
        "every tailnet literal is SSOT-declared",
    ))
}

/// An address that is no part of a longer number and no CIDR range.
fn stands_alone(before: &str, after: &str) -> bool {
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    let mut after = after.chars();
    let next = after.next();
    !before.ends_with(|c: char| c.is_ascii_digit() || c == '.')
        && !digit(next)
        && !(matches!(next, Some('.' | '/')) && digit(after.next()))
}

#[cfg(test)]
mod tests {
    use super::super::data_safety::planted::{verify, Do::*, Row};
    use super::*;

    const STEP: &str = "automation/12-get.sh";
    const SERVICE: &str = "usr/lib/systemd/system/a.service";
    const SOCKET: &str = "usr/lib/systemd/system/a.socket";
    const CONTAINER: &str = "usr/share/containers/systemd/a.container";
    const BASELINE: &str = "usr/share/mios/reference/env-baseline.txt";
    const TREE: [(&str, &str); 7] = [
        (
            SSOT,
            r#"[ports]
web = 8120
web_internal = 3000
small = 80
own = 8720
[ports.internal_pairs]
web_internal = "web"
[build.quadlet_render]
extensions = ["service", "container"]
[security.unit_port_float]
mode = "hard"
[security.nohc_allowlist]
exempt_patterns = ["0\\.0\\.0\\.0", ":8720(?![0-9])"]
[security.binary_fetch_exempt]
"20-page.sh" = "a page, no binary"
[network]
win_tailscale_ip = " 100.64.7.7 "
tailnet_literal_allow = ["100.100.100.100"]
[templates.made]
generated = true
generator = "made.rs"
generator_check = "test -d {root} -a --check"
[units."a.service".Unit]
Description = "a"
ConditionVirtualization = "wsl"
"#,
        ),
        ("made.rs", ""),
        (
            STEP,
            "curl -o x https://example.invalid/x\nrecord_version x 1\n",
        ),
        (
            "automation/20-page.sh",
            "wget https://example.invalid/page\n",
        ),
        (
            SERVICE,
            "[Unit]\nDescription=a\nConditionVirtualization=wsl\n",
        ),
        (CONTAINER, "[Container]\nImage=x\n"),
        (BASELINE, "MIOS_PORTS_WEB=8120\n# comment\n"),
    ];
    const ABSENT: &str =
        "cannot run: <root>/usr/share/mios/mios.toml: No such file or directory (os error 2)";
    const NOT_TOML: &str = "cannot run: <root>/usr/share/mios/mios.toml: *";

    #[test]
    fn each_planted_fault_is_named_exactly() {
        const MADE: &str = "generated-templates";
        const FETCH: &str = "fetch-recorded";
        const LEFT: &str = "no-residual-placeholders";
        const PAIRS: &str = "internal-ports-distinct";
        const BARE: &str = "unit-port-float";
        const GATES: &str = "condition-fidelity";
        const FLOAT: &str = "floated-env-backed";
        const TAILNET: &str = "no-tailnet-ip-literal";
        const FETCH_OK: &[&str] = &[
            "clean: every automation fetch records a binaries.tsv/version row or is SSOT-exempt",
        ];
        const LEFT_OK: &[&str] =
            &["clean: no residual un-allowlisted ${MIOS_*} placeholders (2 unit/Quadlet files checked)"];
        const BARE_OK: &[&str] = &["clean: unit-port-float mode=hard bare=0"];
        const GATES_OK: &[&str] =
            &["clean: 1 units checked, every Condition*/Assert* line identical"];
        const FLOAT_OK: &[&str] = &["clean: all floated MIOS_* are produced and backed"];
        const TAILNET_OK: &[&str] = &["clean: every tailnet literal is SSOT-declared"];
        const DIRS: [&str; 2] = ["<root>/shipped", "<root>/rendered"];

        let rows: &[Row] = &[
            ("a generator that agrees", MADE, &[], &["clean: generated template 'made' matches its generator"]),
            (
                "a generator that does not agree",
                MADE,
                &[Swap(SSOT, "test -d", "test -f")],
                &["[templates.made] generated=true diverges from its generator (test); regenerate, do not hand-edit"],
            ),
            (
                "a generator that cannot be started",
                MADE,
                &[Swap(SSOT, "test -d", "mios-no-such-program -d")],
                &["[templates.made] generated=true diverges from its generator (mios-no-such-program); regenerate, do not hand-edit"],
            ),
            (
                "no generator file",
                MADE,
                &[Without("made.rs")],
                &["[templates.made] generated=true: generator missing or not a file"],
            ),
            (
                "no generator named",
                MADE,
                &[Swap(SSOT, "generator = ", "maker = ")],
                &["[templates.made] generated=true: generator missing or not a file"],
            ),
            (
                "a command without the root",
                MADE,
                &[Swap(SSOT, "{root}", ".")],
                &["[templates.made] generated=true: generator_check must be a '{root}' command ending in --check"],
            ),
            (
                "a command without --check",
                MADE,
                &[Swap(SSOT, "--check", "")],
                &["[templates.made] generated=true: generator_check must be a '{root}' command ending in --check"],
            ),
            (
                "templates that are not generated, or no table",
                MADE,
                &[
                    Swap(SSOT, "generated = true", "generated = false"),
                    Append(SSOT, "[templates]\nplain = 1\n"),
                ],
                &["clean: "],
            ),
            (
                "templates in name order",
                MADE,
                &[Append(SSOT, "[templates.last]\ngenerated = true\n[templates.early]\ngenerated = true\n")],
                &[
                    "[templates.early] generated=true: generator missing or not a file",
                    "[templates.last] generated=true: generator missing or not a file",
                ],
            ),
            (
                "no SSOT",
                MADE,
                &[Without(SSOT)],
                &["cannot run: check_generated_templates could not read mios.toml [templates.*]: *"],
            ),
            ("recorded and exempt fetches", FETCH, &[], FETCH_OK),
            (
                "a fetch nothing records",
                FETCH,
                &[Swap(STEP, "record_version", "echo")],
                &["12-get.sh: fetches over the network with no record_version/mios_record_resolved"],
            ),
            (
                "each fetching program",
                FETCH,
                &[
                    Write("automation/13-a.sh", "x=$(scurl a)"),
                    Write("automation/14-b.sh", "wget\ta"),
                    Write("automation/15-c.sh", "mios_fetch_verified a b"),
                ],
                &[
                    "13-a.sh: fetches over the network with no record_version/mios_record_resolved",
                    "14-b.sh: fetches over the network with no record_version/mios_record_resolved",
                    "15-c.sh: fetches over the network with no record_version/mios_record_resolved",
                ],
            ),
            (
                "each way to record",
                FETCH,
                &[
                    Write("automation/13-a.sh", "curl a\nmios_record_resolved a"),
                    Write("automation/14-b.sh", "curl a\necho >>binaries.tsv"),
                ],
                FETCH_OK,
            ),
            (
                "a record that is a comment",
                FETCH,
                &[Swap(STEP, "record_version", "  # record_version")],
                &["12-get.sh: fetches over the network with no record_version/mios_record_resolved"],
            ),
            (
                "no fetch: a comment, longer words, the gate, a step without a number",
                FETCH,
                &[
                    Write("automation/13-a.sh", "# curl a\nlibcurl a\ncurl-config\nx-curl a\n"),
                    Write("automation/98-gate.sh", "curl a\n"),
                    Write("automation/get.sh", "curl a\n"),
                ],
                FETCH_OK,
            ),
            (
                "an exemption without a reason",
                FETCH,
                &[Swap(SSOT, "a page, no binary", " ")],
                &["20-page.sh: exempt entry has no reason"],
            ),
            (
                "an exempt step that records",
                FETCH,
                &[Append("automation/20-page.sh", "record_version page 1\n")],
                &["20-page.sh: exempt but records; remove the exempt entry"],
            ),
            (
                "an exempt step that fetches nothing",
                FETCH,
                &[Write("automation/20-page.sh", "true\n")],
                &["20-page.sh: exempt but has no fetch site; remove the entry"],
            ),
            (
                "an exemption for no step",
                FETCH,
                &[Without("automation/20-page.sh")],
                &["20-page.sh: exempt entry names a step that does not exist"],
            ),
            (
                "a step that cannot be read",
                FETCH,
                &[Write("automation/13-a.sh/x", "")],
                &["cannot run: <root>/automation/13-a.sh: *"],
            ),
            ("no SSOT", FETCH, &[Without(SSOT)], &[ABSENT]),
            (
                "exemptions that are no table",
                FETCH,
                &[Swap(SSOT, "[security.binary_fetch_exempt]", "[security]\nbinary_fetch_exempt = 1\n[other]")],
                &["cannot run: usr/share/mios/mios.toml: [security.binary_fetch_exempt] is not a table"],
            ),
            ("no placeholder", LEFT, &[], LEFT_OK),
            (
                "a name the SSOT does not have, with and without a default",
                LEFT,
                &[Append(SERVICE, "[Service]\nEnvironment=A=${MIOS_NO_A:-1}${MIOS_NO_B}\n")],
                &[
                    "usr/lib/systemd/system/a.service:5: residual placeholder ${MIOS_NO_A:-1} (MIOS_NO_A is not exported by the SSOT)",
                    "usr/lib/systemd/system/a.service:5: residual placeholder ${MIOS_NO_B} (MIOS_NO_B is not exported by the SSOT)",
                ],
            ),
            (
                "what a unit may keep: a rendered name, a shell reference, a comment, a continued runtime reference",
                LEFT,
                &[Append(
                    SERVICE,
                    "Documentation=${MIOS_PORTS_WEB}\n[Service]\nEnvironment=A=1\n; ${MIOS_NO_A}\nExecStart=x $${MIOS_NO_A} \\\n  ${MIOS_NO_B}\nExecStop=${MIOS_NO_B}\n",
                )],
                LEFT_OK,
            ),
            (
                "a runtime reference with a default, without an environment, or on another directive",
                LEFT,
                &[
                    Append(SERVICE, "[Service]\nEnvironmentFile=/a\nExecStart=${MIOS_NO_A:-1}\nUser=${MIOS_NO_B}\n"),
                    Write("usr/lib/systemd/system/b.service", "[Unit]\nEnvironment=A=1\n[Service]\nExecStart=${MIOS_NO_C}\n"),
                ],
                &[
                    "usr/lib/systemd/system/a.service:6: residual placeholder ${MIOS_NO_A:-1} (MIOS_NO_A is not exported by the SSOT)",
                    "usr/lib/systemd/system/a.service:7: residual placeholder ${MIOS_NO_B} (MIOS_NO_B is not exported by the SSOT)",
                    "usr/lib/systemd/system/b.service:4: residual placeholder ${MIOS_NO_C} (MIOS_NO_C is not exported by the SSOT)",
                ],
            ),
            (
                "a comment that a carriage return ends",
                LEFT,
                &[Append(SERVICE, "# note\rUser=${MIOS_NO_A}\n")],
                &["usr/lib/systemd/system/a.service:5: residual placeholder ${MIOS_NO_A} (MIOS_NO_A is not exported by the SSOT)"],
            ),
            (
                "the runtime directives the SSOT names",
                LEFT,
                &[
                    Swap(SSOT, "extensions =", "runtime_ref_directives = [\"User\"]\nextensions ="),
                    Append(SERVICE, "[Service]\nEnvironment=A=1\nUser=${MIOS_NO_A}\nExecStart=${MIOS_NO_B}\n"),
                ],
                &["usr/lib/systemd/system/a.service:7: residual placeholder ${MIOS_NO_B} (MIOS_NO_B is not exported by the SSOT)"],
            ),
            (
                "a file that phase 34 does not render",
                LEFT,
                &[
                    Write("usr/lib/systemd/system/a.d/b.timer", "A=${MIOS_PORTS_WEB}\n"),
                    Write("usr/lib/systemd/system/plain", "A=${MIOS_PORTS_WEB}\n"),
                ],
                &[
                    "usr/lib/systemd/system/plain:1: residual placeholder ${MIOS_PORTS_WEB} (extension .<none> is not in [build.quadlet_render].extensions)",
                    "usr/lib/systemd/system/a.d/b.timer:1: residual placeholder ${MIOS_PORTS_WEB} (extension .timer is not in [build.quadlet_render].extensions)",
                ],
            ),
            (
                "a rendered Quadlet, and a unit source marked as generated",
                LEFT,
                &[
                    Append(CONTAINER, "PublishPort=${MIOS_PORTS_WEB}\n"),
                    Write("etc/containers/systemd/b.container", "Image=${MIOS_PORTS_WEB}\n"),
                    Append(SERVICE, "# DO NOT EDIT -- regenerate via x\nA=${MIOS_PORTS_WEB}\n"),
                ],
                &[
                    "usr/lib/systemd/system/a.service:5: residual placeholder ${MIOS_PORTS_WEB} (residual placeholder in rendered/generated Quadlet unit)",
                    "usr/share/containers/systemd/a.container:3: residual placeholder ${MIOS_PORTS_WEB} (residual placeholder in rendered/generated Quadlet unit)",
                    "etc/containers/systemd/b.container:1: residual placeholder ${MIOS_PORTS_WEB} (residual placeholder in rendered/generated Quadlet unit)",
                ],
            ),
            (
                "a generated Quadlet waits for phase 34, under the marker the SSOT names",
                LEFT,
                &[
                    Swap(SSOT, "extensions =", "generated_marker = \"MADE\"\nextensions ="),
                    Write(CONTAINER, "# MADE\nPublishPort=${MIOS_PORTS_WEB}\n"),
                ],
                LEFT_OK,
            ),
            (
                "no SSOT",
                LEFT,
                &[Without(SSOT)],
                &["cannot run: <root>/usr/share/mios/mios.toml: missing SSOT"],
            ),
            ("an SSOT that is no TOML", LEFT, &[Write(SSOT, "=")], &[NOT_TOML]),
            ("distinct ports", PAIRS, &[], &["clean: 1 internal/published pairs distinct"]),
            (
                "an internal port equal to its published one",
                PAIRS,
                &[Swap(SSOT, "3000", "8120")],
                &["[ports].web_internal = 8120 equals its published sibling web"],
            ),
            (
                "ports that are no TCP port",
                PAIRS,
                &[Swap(SSOT, "web = 8120\nweb_internal = 3000", "web = 65536\nweb_internal = 8120.0")],
                &["[ports].web_internal = 8120.0 is not a valid TCP port", "[ports].web = 65536 is not a valid TCP port"],
            ),
            (
                "names that are no name",
                PAIRS,
                &[Swap(SSOT, "web_internal = \"web\"", "\" \" = \"web\"\nweb_internal = 7\nsmall = \" \"")],
                &[
                    "[ports.internal_pairs] has invalid internal key ' ': expected nonempty string",
                    "[ports.internal_pairs].small has invalid published sibling ' ': expected nonempty string",
                    "[ports.internal_pairs].web_internal has invalid published sibling 7: expected nonempty string",
                ],
            ),
            (
                "a published port that is not declared",
                PAIRS,
                &[Swap(SSOT, "= \"web\"", "= \"gone\"")],
                &["[ports].gone (published sibling of web_internal) is not defined"],
            ),
            (
                "an internal port that is not declared",
                PAIRS,
                &[Swap(SSOT, "web_internal = 3000", "")],
                &["[ports].web_internal (internal sibling of web) is not defined"],
            ),
            (
                "an empty map",
                PAIRS,
                &[Swap(SSOT, "web_internal = \"web\"", "")],
                &["[ports.internal_pairs] is missing or empty in mios.toml"],
            ),
            (
                "no map",
                PAIRS,
                &[Swap(SSOT, "[ports.internal_pairs]", "[other]")],
                &["[ports.internal_pairs] is missing or empty in mios.toml"],
            ),
            (
                "no ports",
                PAIRS,
                &[Write(SSOT, "ports = 7\n")],
                &["[ports] is missing or not a table in mios.toml"],
            ),
            ("no SSOT", PAIRS, &[Without(SSOT)], &[ABSENT]),
            ("no bare port", BARE, &[], BARE_OK),
            (
                "a bare port in each kind of setting and unit",
                BARE,
                &[
                    Append(SERVICE, "ExecStart=x --bind 0.0.0.0:8120 :8120\n Environment = U=http://127.0.0.1:8120/\n"),
                    Write(SOCKET, "ListenStream=8120\nListenDatagram=[::]:8120\n"),
                    Write("usr/lib/systemd/system/a.timer", "ExecX=localhost:8120\n"),
                    Write("usr/lib/systemd/system/a.path", "ExecX=:8120\n"),
                ],
                &[
                    "usr/lib/systemd/system/a.service:4: bare port 8120 -- write it ${MIOS_PORT_*}",
                    "usr/lib/systemd/system/a.service:5: bare port 8120 -- write it ${MIOS_PORT_*}",
                    "usr/lib/systemd/system/a.socket:1: bare port 8120 -- write it ${MIOS_PORT_*}",
                    "usr/lib/systemd/system/a.socket:2: bare port 8120 -- write it ${MIOS_PORT_*}",
                    "usr/lib/systemd/system/a.timer:1: bare port 8120 -- write it ${MIOS_PORT_*}",
                    "usr/lib/systemd/system/a.path:1: bare port 8120 -- write it ${MIOS_PORT_*}",
                    "unit-port-float mode=hard bare=6",
                ],
            ),
            (
                "no bare port: floated, unknown, longer, below 1024, exempt, a comment, another setting, another file",
                BARE,
                &[
                    Append(SERVICE, "ExecStart=x :${MIOS_PORT_WEB} :4999 :81200 :812000 :80 :8720\n# ExecStart=:8120\nDescription=:8120\nEnvironment=8120\n"),
                    Write("usr/lib/systemd/system/a.mount", "ExecX=:8120\n"),
                    Write("usr/lib/systemd/system/a.d/b.service", "ExecX=:8120\n"),
                ],
                BARE_OK,
            ),
            (
                "an exemption of a shorter port",
                BARE,
                &[
                    Swap(SSOT, ":8720(", ":872("),
                    Append(SERVICE, "ExecStart=:8720\n"),
                ],
                &[
                    "usr/lib/systemd/system/a.service:4: bare port 8720 -- write it ${MIOS_PORT_*}",
                    "unit-port-float mode=hard bare=1",
                ],
            ),
            (
                "an exempt address does not excuse a listener",
                BARE,
                &[Write(SOCKET, "ListenStream=8720\n")],
                &[
                    "usr/lib/systemd/system/a.socket:1: bare port 8720 -- write it ${MIOS_PORT_*}",
                    "unit-port-float mode=hard bare=1",
                ],
            ),
            (
                "mode soft tells and passes",
                BARE,
                &[Swap(SSOT, "\"hard\"", "\"soft\""), Write(SOCKET, "ListenStream=8120\n")],
                &[
                    "usr/lib/systemd/system/a.socket:1: bare port 8120 -- write it ${MIOS_PORT_*}",
                    "clean: unit-port-float mode=soft bare=1",
                ],
            ),
            (
                "soft is the default",
                BARE,
                &[Swap(SSOT, "mode = \"hard\"", "")],
                &["clean: unit-port-float mode=soft bare=0"],
            ),
            (
                "a unit that cannot be read",
                BARE,
                &[Write("usr/lib/systemd/system/b.service/x", "")],
                &["cannot run: <root>/usr/lib/systemd/system/b.service: *"],
            ),
            (
                "an exemption that is no pattern",
                BARE,
                &[Swap(SSOT, "8720(?!", "8720(?=")],
                &["cannot run: regex parse error*"],
            ),
            ("no SSOT", BARE, &[Without(SSOT)], &[ABSENT]),
            ("the shipped unit has the rendered lines", GATES, &[], GATES_OK),
            (
                "the shipped unit has another value",
                GATES,
                &[Swap(SERVICE, "=wsl", "=!wsl")],
                &[
                    "a.service: generated unit drops ConditionVirtualization=!wsl",
                    "a.service: generated unit adds ConditionVirtualization=wsl",
                ],
            ),
            (
                "two directories, compared by line without order or outer space",
                GATES,
                &[
                    Args(&DIRS),
                    Write("shipped/a.service.d/b.conf", "ConditionPathExists=/a\nAssertHost = x \n"),
                    Write("rendered/a.service.d/b.conf", " AssertHost=x\nConditionPathExists=/a\n"),
                    Write("rendered/new.service", "ConditionHost=y\n"),
                ],
                GATES_OK,
            ),
            (
                "another operator, and a line of its own",
                GATES,
                &[
                    Args(&DIRS),
                    Write("shipped/a.service", "ConditionPathExistsGlob=/a/*\n#ConditionHost=x\n"),
                    Write("rendered/a.service", "ConditionPathExists=/a/*\nAssertHost=x\n"),
                ],
                &[
                    "a.service: generated unit drops ConditionPathExistsGlob=/a/*",
                    "a.service: generated unit adds AssertHost=x",
                    "a.service: generated unit adds ConditionPathExists=/a/*",
                ],
            ),
            ("no SSOT", GATES, &[Without(SSOT)], &[ABSENT]),
            (
                "an SSOT whose units cannot be rendered",
                GATES,
                &[Write(SSOT, "units = 1")],
                &["cannot run: the units cannot be rendered: *"],
            ),
            (
                "no unit on both sides",
                GATES,
                &[Without(SERVICE)],
                &["no shipped unit is rendered, so nothing was compared"],
            ),
            (
                "an escaped unit name",
                GATES,
                &[
                    Args(&DIRS),
                    Write("shipped/a\\x2db.mount", "ConditionHost=x\n"),
                    Write("rendered/a\\x2db.mount", ""),
                ],
                &["a\\x2db.mount: generated unit drops ConditionHost=x"],
            ),
            ("nothing floated", FLOAT, &[], FLOAT_OK),
            (
                "a floated name that is emitted and backed",
                FLOAT,
                &[
                    Append(SERVICE, "EnvironmentFile=-/etc/mios/userenv.sh\nExecStart=${MIOS_PORTS_WEB:-1} $MIOS_PORTS_WEB\n"),
                    Write(SOCKET, "EnvironmentFile=/etc/mios/install.env\nListenStream=${MIOS_PORTS_WEB}\n"),
                ],
                FLOAT_OK,
            ),
            (
                "a floated name without the file, in each kind of setting and unit",
                FLOAT,
                &[
                    Append(CONTAINER, "Label=${MIOS_PORTS_WEB}\n"),
                    Write("usr/share/containers/systemd/users/b.container", "PublishPort=${MIOS_PORTS_WEB}\nAnnotation=$MIOS_PORTS_WEB\n"),
                    Append(SERVICE, "EnvironmentFile=/etc/mios/other.env\nExecStartPre=${MIOS_PORTS_WEB}\n"),
                    Write(SOCKET, "ListenStream=${MIOS_PORTS_WEB}\n"),
                    Write("etc/systemd/system/c.timer", "Environment=${MIOS_PORTS_WEB}\n"),
                    Write("etc/systemd/system/c.path", "ExecX=${MIOS_PORTS_WEB}\n"),
                ],
                &[
                    "usr/lib/systemd/system/a.service floats MIOS_PORTS_WEB without EnvironmentFile=-/etc/mios/userenv.sh",
                    "usr/lib/systemd/system/a.socket floats MIOS_PORTS_WEB without EnvironmentFile=-/etc/mios/userenv.sh",
                    "usr/share/containers/systemd/a.container floats MIOS_PORTS_WEB without EnvironmentFile=-/etc/mios/userenv.sh",
                    "usr/share/containers/systemd/users/b.container floats MIOS_PORTS_WEB without EnvironmentFile=-/etc/mios/userenv.sh",
                    "etc/systemd/system/c.path floats MIOS_PORTS_WEB without EnvironmentFile=-/etc/mios/userenv.sh",
                    "etc/systemd/system/c.timer floats MIOS_PORTS_WEB without EnvironmentFile=-/etc/mios/userenv.sh",
                ],
            ),
            (
                "names the resolver does not emit",
                FLOAT,
                &[Append(SERVICE, "ExecStart=${MIOS_B} ${MIOS_A}\n")],
                &[
                    "usr/lib/systemd/system/a.service floats MIOS_A,MIOS_B without EnvironmentFile=-/etc/mios/userenv.sh",
                    "usr/lib/systemd/system/a.service floats MIOS_A not produced by the resolver",
                    "usr/lib/systemd/system/a.service floats MIOS_B not produced by the resolver",
                ],
            ),
            (
                "no floated name: another setting, a comment, another file",
                FLOAT,
                &[
                    Append(SERVICE, "User=${MIOS_A}\n#ExecStart=${MIOS_A}\n"),
                    Write("usr/lib/systemd/system/a.mount", "ExecX=${MIOS_A}\n"),
                ],
                FLOAT_OK,
            ),
            (
                "no unit",
                FLOAT,
                &[Without(SERVICE), Without(CONTAINER)],
                &["no unit file found, so nothing was verified"],
            ),
            (
                "no baseline",
                FLOAT,
                &[Without(BASELINE)],
                &["cannot run: usr/share/mios/reference/env-baseline.txt is absent, so no floated name can be looked up"],
            ),
            (
                "the addresses the SSOT names, in the SSOT too",
                TAILNET,
                &[
                    Write("usr/a.sh", "a=100.64.7.7 b=100.100.100.100\n"),
                    Append(SSOT, "# 100.64.9.9\n"),
                ],
                TAILNET_OK,
            ),
            (
                "any other address, wherever the line has it",
                TAILNET,
                &[
                    Write("automation/a.sh", "x\nip=100.79.3.50 100.79.3.51.\n"),
                    Write("etc/b", "100.127.255.255:80"),
                    Write("usr/lib/target/vendored/c", "http://100.64.0.0/x\n"),
                ],
                &[
                    "automation/a.sh:2: tailnet literal 100.79.3.50 is not [network].win_tailscale_ip or tailnet_literal_allow",
                    "automation/a.sh:2: tailnet literal 100.79.3.51 is not [network].win_tailscale_ip or tailnet_literal_allow",
                    "usr/lib/target/vendored/c:1: tailnet literal 100.64.0.0 is not [network].win_tailscale_ip or tailnet_literal_allow",
                    "etc/b:1: tailnet literal 100.127.255.255 is not [network].win_tailscale_ip or tailnet_literal_allow",
                ],
            ),
            (
                "line numbers after a carriage return and a form feed",
                TAILNET,
                &[Write("usr/a", "x\ry\x0c100.64.9.9\n")],
                &["usr/a:3: tailnet literal 100.64.9.9 is not [network].win_tailscale_ip or tailnet_literal_allow"],
            ),
            (
                "no address of the range: a CIDR, outside it, part of a longer number, no address",
                TAILNET,
                &[Write("usr/a", "100.64.0.0/10 100.128.0.1 100.63.0.1 1100.64.0.5 1.100.64.0.5 100.64.0.1.2 100.64.0.1234 100.64.0.999 100.64.0.01\n")],
                TAILNET_OK,
            ),
            (
                "files that may hold one",
                TAILNET,
                &[
                    Write("usr/test_a.py", "100.64.9.9"),
                    Write("usr/a_test.go", "100.64.9.9"),
                    Write("usr/manifest.json", "100.64.9.9"),
                    Write("usr/a.md", "100.64.9.9"),
                    Write("usr/reference/a", "100.64.9.9"),
                    Write("usr/tests/a", "100.64.9.9"),
                    Write("tools/a", "100.64.9.9"),
                ],
                TAILNET_OK,
            ),
            (
                "the SSOT of another tree",
                TAILNET,
                &[
                    Args(&["<root>/other.toml"]),
                    Write("other.toml", "[network]\nwin_tailscale_ip = \"100.64.1.1\"\n"),
                    Write("usr/a", "100.64.1.1\n"),
                ],
                &[
                    "usr/share/mios/mios.toml:*",
                    "usr/share/mios/mios.toml:*",
                ],
            ),
            ("no SSOT", TAILNET, &[Without(SSOT)], &[ABSENT]),
        ];
        verify(CHECKS, &TREE, rows);
    }

    #[test]
    fn a_deployed_tree_keeps_no_placeholder_and_a_named_mode_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for (rel, body) in [
            (SSOT, TREE[0].1),
            (
                SERVICE,
                "[Service]\nUser=${MIOS_PORTS_WEB}\nExecStart=:8120\n",
            ),
        ] {
            std::fs::create_dir_all(root.join(rel).parent().unwrap()).unwrap();
            std::fs::write(root.join(rel), body).unwrap();
        }
        let left = residual(root, true).unwrap().findings;
        assert_eq!(left, ["usr/lib/systemd/system/a.service:2: residual placeholder ${MIOS_PORTS_WEB} (unrendered placeholder in deployed unit tree)"]);
        assert_eq!(residual(root, false).unwrap().findings, [""; 0]);
        let soft = bare_ports(root, Some("soft".into())).unwrap();
        assert_eq!((soft.findings.len(), soft.notes.len()), (0, 1));
    }

    #[test]
    fn a_file_that_is_no_text_is_passed_over() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("usr/share/mios")).unwrap();
        std::fs::create_dir_all(root.join(UNITS)).unwrap();
        std::fs::write(root.join(SSOT), TREE[0].1).unwrap();
        std::fs::write(root.join(SERVICE), b"\xff${MIOS_NO_A} 100.64.9.9\n").unwrap();
        let clean =
            "no residual un-allowlisted ${MIOS_*} placeholders (0 unit/Quadlet files checked)";
        assert_eq!(residual(root, false).unwrap().summary, clean);
        let args = Vec::new();
        let found = tailnet(&Ctx {
            root: root.to_owned(),
            args,
        })
        .unwrap();
        assert_eq!(found.findings, [""; 0]);
    }
}
