// AI-hint: Build steps for repositories, Quadlets, ports, services, signing policy.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_build_step.rs, automation/06-enable-external-repos.sh, automation/34-render-quadlets.sh, automation/35-render-ports.sh, automation/36-ceph-k3s.sh
use super::Step;
use crate::{
    port::mios_portal_icons::shell_words,
    support::{at, Json, Outcome},
};
use serde_json::json;
use std::{fs, io::ErrorKind, path::Path};
use toml::Value;

pub const STEPS: &[Step] = &[
    ("nohc-ports", |args| end(nohc_ports(args))),
    ("quadlet-port", |args| end(quadlet_port(args))),
    ("render-admission", |args| end(render_admission(args))),
    ("rpm-gpg-policy", |args| end(rpm_gpg_policy(args))),
];

fn end(done: Outcome<()>) -> i32 {
    match done {
        Ok(()) => 0,
        Err(why) => {
            eprintln!("{why}");
            1
        }
    }
}

/// A file's text with plain line ends.
fn read(path: impl AsRef<Path>) -> Outcome<String> {
    let path = path.as_ref();
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(text.replace("\r\n", "\n"))
}
fn need<'a>(table: &'a Value, path: &str) -> Outcome<&'a Value> {
    Ok(at(table, path).ok_or_else(|| format!("{path} is not set"))?)
}
fn word<'a>(table: &'a Value, path: &str) -> Outcome<&'a str> {
    let value = need(table, path)?.as_str();
    Ok(value.ok_or_else(|| format!("{path} is not text"))?)
}
/// The words of a list.
fn words<'a>(table: &'a Value, path: &str) -> Outcome<Vec<&'a str>> {
    let list = need(table, path)?.as_array();
    let list: Option<_> = list.and_then(|list| list.iter().map(Value::as_str).collect());
    Ok(list.ok_or_else(|| format!("{path} is not a list of words"))?)
}
fn on(table: &Value, path: &str, unset: bool) -> bool {
    at(table, path).map_or(unset, |v| {
        !["false", "0", "\"\""].contains(&v.to_string().as_str())
    })
}

/// SETTINGS DIR [1]: no .repo file in DIR switches a signature check off, but for the repositories
/// [security.rpm] allows. A breach is an error if that table, or the 1, enforces it, else a warning.
fn rpm_gpg_policy(args: &[String]) -> Outcome<()> {
    let [settings, dir, force @ ..] = args else {
        return Err("usage: rpm-gpg-policy SETTINGS DIR [1]".into());
    };
    let settings: Value = read(settings)?.parse()?;
    if !on(&settings, "security.rpm.require_gpgcheck", true) {
        return Ok(());
    }
    let checks = ["gpgcheck", "repo_gpgcheck"];
    let mut allowed = [vec![], vec![]];
    for (list, check) in allowed.iter_mut().zip(checks) {
        let path = format!("security.rpm.{check}_allow");
        if at(&settings, &path).is_some() {
            *list = words(&settings, &path)?;
        }
    }
    let enforce =
        on(&settings, "security.rpm.enforce", false) || force.first().is_some_and(|f| f == "1");
    let mut files = fs::read_dir(dir)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<Outcome<Vec<_>>>()?;
    files.retain(|name| name.ends_with(".repo") && !name.starts_with('.'));
    files.sort();
    let mut broken = false;
    for file in files {
        // Each repository with the last value of either check, as dnf takes them.
        let mut repos: Vec<(String, [String; 2])> = Vec::new();
        let (mut current, mut bare) = (None, None);
        for line in read(Path::new(dir).join(&file))?.lines().map(str::trim) {
            if let (true, Some(close)) = (line.starts_with('['), line.rfind(']')) {
                let id = &line[1..close];
                current = repos.iter().position(|repo| repo.0 == id).or_else(|| {
                    repos.push((id.into(), Default::default()));
                    Some(repos.len() - 1)
                });
                bare = None;
            } else if let (Some((key, value)), Some(repo)) = (line.split_once(['=', ':']), current)
            {
                let key = key.trim().to_lowercase();
                bare = checks.iter().position(|check| *check == key);
                if let Some(check) = bare {
                    repos[repo].1[check] = value.trim().into();
                }
            } else if let (Some(check), Some(repo)) = (bare, current) {
                // A value may stand on the line after its key.
                if repos[repo].1[check].is_empty() && !line.starts_with(['#', ';']) {
                    repos[repo].1[check] = line.into();
                }
            }
        }
        for (id, values) in repos {
            for (check, value) in values.iter().enumerate() {
                let fits =
                    |name: &&str| id == *name || (name.ends_with('-') && id.starts_with(name));
                if value == "0" && !allowed[check].iter().any(fits) {
                    let level = if enforce { "ERROR" } else { "WARN" };
                    println!(
                        "{level}: rpm-gpg policy violation: {file}[{id}] {}=0",
                        checks[check]
                    );
                    broken = true;
                }
            }
        }
    }
    if broken && enforce {
        return Err(
            "a repository switches off a signature check that [security.rpm] requires".into(),
        );
    }
    Ok(())
}

/// UNIT WANT: the Quadlet sets one numeric service port, as the word after WANT (--port) in Exec= or as
/// Environment=WANTnumber (PORT=).
fn quadlet_port(args: &[String]) -> Outcome<()> {
    let [unit, want] = args else {
        return Err("usage: quadlet-port UNIT --option|NAME=".into());
    };
    let ports = || {
        let (mut inside, mut found) = (false, Vec::new());
        for line in fs::read_to_string(unit).ok()?.lines().map(str::trim) {
            if line.starts_with('[') {
                inside = line == "[Container]";
            } else if !inside {
                continue;
            } else if want.starts_with('-') {
                let argv = shell_words(line.strip_prefix("Exec=").unwrap_or_default())?;
                for (i, _) in argv.iter().enumerate().filter(|(_, arg)| *arg == want) {
                    found.push(argv.get(i + 1)?.clone());
                }
            } else {
                let set = shell_words(line.strip_prefix("Environment=").unwrap_or_default())?;
                found.extend(
                    set.iter()
                        .filter_map(|pair| pair.strip_prefix(want))
                        .map(String::from),
                );
            }
        }
        Some(found)
    };
    let number = |port: &String| {
        (1..=5).contains(&port.len())
            && port.bytes().all(|c| c.is_ascii_digit())
            && port.parse::<u16>().is_ok_and(|port| port > 0)
    };
    match ports() {
        Some(found) if found.len() == 1 && number(&found[0]) => Ok(()),
        _ => Err(format!(
            "{unit}: final Quadlet must set exactly one numeric service port (1–65535)"
        )
        .into()),
    }
}

/// print|check|write SETTINGS: the block of [security.nohc_allowlist] that is made from [ports].
fn nohc_ports(args: &[String]) -> Outcome<()> {
    let [mode, path] = args else {
        return Err("usage: nohc-ports print|check|write SETTINGS".into());
    };
    let text = read(path)?;
    let settings: Value = text.parse()?;
    let ports = need(&settings, "ports")?;
    let (mut lines, mut missing) = (Vec::new(), Vec::new());
    for key in words(&settings, "security.nohc_allowlist.loopback_port_keys")? {
        match ports.get(key).and_then(Value::as_integer) {
            Some(port) => {
                let line = format!("    \":{port}(?![0-9])\",\n");
                if !lines.contains(&line) {
                    lines.push(line);
                }
            }
            None => missing.push(key),
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "nohc: loopback_port_keys not in [ports]: {}",
            missing.join(", ")
        )
        .into());
    }
    let block = regex::Regex::new(
        r"(?s)    # BEGIN GENERATED nohc-ports[^\n]*\n(.*?)    # END GENERATED nohc-ports",
    )?;
    let old = block.captures(&text).and_then(|found| found.get(1));
    let old = old
        .ok_or_else(|| format!("nohc: BEGIN/END GENERATED nohc-ports markers missing in {path}"))?;
    let new = lines.concat();
    match mode.as_str() {
        "print" => print!("{new}"),
        "check" if old.as_str() == new => println!("nohc: exempt_patterns match [ports]"),
        "check" => {
            return Err("nohc: exempt_patterns drift; run 35-render-ports.sh --nohc-write".into())
        }
        "write" => fs::write(
            path,
            [&text[..old.start()], &new, &text[old.end()..]].concat(),
        )?,
        _ => return Err(format!("nohc: no mode {mode}").into()),
    }
    Ok(())
}

/// SETTINGS ROOT [OUT]: the k3s admission policy of [security.sigstore], from the keys below ROOT. Switched off
/// it removes what it wrote; with a key missing it writes nothing, never a policy that lets everything in.
fn render_admission(args: &[String]) -> Outcome<()> {
    let [settings, root, out @ ..] = args else {
        return Err("usage: render-admission SETTINGS ROOT [OUT]".into());
    };
    let settings: Value = read(settings)?.parse()?;
    let signing = need(&settings, "security.sigstore")?;
    let empty = Value::Table(Default::default());
    let policy = signing.get("admission").unwrap_or(&empty);
    let out = out
        .first()
        .map(String::as_str)
        .filter(|out| !out.is_empty());
    let out = out.map_or_else(|| word(policy, "output_dir"), Ok);
    let names = ["policy.yaml", "kyverno-helmchart.yaml"];
    if !on(policy, "enabled", false) {
        for file in out
            .iter()
            .flat_map(|out| names.map(|name| Path::new(out).join(name)))
        {
            match fs::remove_file(file) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        println!("admission: disabled, nothing rendered");
        return Ok(());
    }
    let out = out?;
    let mut rules = Vec::new();
    for scope in signing
        .get("scopes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if scope.get("type").and_then(Value::as_str) != Some("sigstoreSigned") {
            continue;
        }
        let mut entries = Vec::new();
        for key in words(scope, "key_paths")? {
            let file = format!("{}{key}", root.trim_end_matches('/'));
            if !Path::new(&file).is_file() {
                return Err(format!("admission: key {key} missing; refusing to render").into());
            }
            entries.push(json!({"keys": {"publicKeys": read(file)?.trim()}}));
        }
        let signers = json!([{"count": 1, "entries": entries}]);
        let proofs = words(policy, "attestation_types")?;
        let proofs = proofs
            .iter()
            .map(|kind| json!({"type": kind, "attestors": signers}));
        let scope = word(scope, "scope")?;
        rules.push(json!({
            "name": format!("verify-{}", scope.replace(['/', '.'], "-")),
            "match": {"any": [{"resources": {"kinds": ["Pod"]}}]},
            "verifyImages": [{
                "imageReferences": [format!("{scope}/*")], "mutateDigest": true, "verifyDigest": true,
                "required": true, "attestors": signers, "attestations": proofs.collect::<Vec<_>>(),
            }],
        }));
    }
    if rules.is_empty() {
        return Err("admission: no sigstoreSigned scope to enforce".into());
    }
    let count = rules.len();
    let documents = [
        json!({
            "apiVersion": "kyverno.io/v1", "kind": "ClusterPolicy", "metadata": {"name": need(policy, "policy_name")?},
            "spec": {
                "validationFailureAction": need(policy, "failure_action")?, "background": false,
                "webhookTimeoutSeconds": 30, "rules": rules,
            },
        }),
        json!({
            "apiVersion": "helm.cattle.io/v1", "kind": "HelmChart",
            "metadata": {"name": "kyverno", "namespace": "kube-system"},
            "spec": {
                "repo": need(policy, "kyverno_repo")?, "chart": need(policy, "kyverno_chart")?,
                "version": need(policy, "kyverno_version")?,
                "targetNamespace": need(policy, "kyverno_namespace")?, "createNamespace": true,
            },
        }),
    ];
    fs::create_dir_all(out)?;
    for (name, document) in names.iter().zip(documents) {
        let text = serde_json::from_value::<Json>(document)?.pretty(2, false, true);
        let head = "# Rendered by automation/36-ceph-k3s.sh from [security.sigstore.admission]; do not edit.";
        fs::write(Path::new(out).join(name), format!("{head}\n{text}\n"))?;
    }
    println!("admission: rendered {count} rule(s) to {out}");
    Ok(())
}
