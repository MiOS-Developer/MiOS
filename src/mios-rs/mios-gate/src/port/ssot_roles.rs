// AI-hint: Gate that the blade role is stated once and legally: archetypes, fallbacks, role targets, aliases and no restated archetype in blade code.
// AI-related: usr/share/mios/mios.toml, usr/lib/mios/blade.sh, usr/libexec/mios/role-apply, usr/libexec/mios/mios-blade
use super::support::{at, present, repr, repr_str, ssot, strings, text_lossy, tracked, Check, Ctx};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use toml::{Table, Value};

pub const CHECKS: &[super::Named] = &[("role-ssot", role_ssot)];
pub const TOOLS: &[super::Tool] = &[];

const UNIT_DIR: &str = "usr/lib/systemd/system";

/// Both halves of the resolver twin, scanned so a private keep-list cannot bring the retired names back.
const KEEP_LISTS: [&str; 2] = [
    "usr/lib/mios/mios_toml.py",
    "tools/native/mios-ssot-walk/src/lib.rs",
];
const RETIRED_NAMES: [&str; 2] = ["MIOS_PROFILE_ROLE", "MIOS_PROFILE_FEATURES"];

/// Executable blade code: a `case "$ROLE" in hybrid)` here is a second copy of [blade.archetypes].
const BLADE_CODE: [&str; 3] = [
    "usr/lib/mios/blade.sh",
    "usr/libexec/mios/role-apply",
    "usr/libexec/mios/mios-blade",
];

type Archetypes = BTreeMap<String, Vec<String>>;

fn falsy(value: &Value) -> bool {
    match value {
        Value::String(s) => s.is_empty(),
        Value::Integer(i) => *i == 0,
        Value::Float(f) => *f == 0.0,
        Value::Boolean(b) => !b,
        Value::Array(a) => a.is_empty(),
        Value::Table(t) => t.is_empty(),
        Value::Datetime(_) => false,
    }
}

/// `str(value)`.
fn plain(value: &Value) -> String {
    value.as_str().map_or_else(|| repr(value), str::to_owned)
}

/// The trimmed text at `key`; empty when absent or falsy.
fn word(table: &Table, key: &str) -> String {
    let value = table.get(key).filter(|v| !falsy(v));
    value.map_or_else(String::new, |v| plain(v).trim().to_owned())
}

/// The table at `key`; empty when absent or falsy.
fn table(parent: &Table, key: &str) -> Result<Table, String> {
    match parent.get(key) {
        Some(Value::Table(t)) => Ok(t.clone()),
        Some(v) if !falsy(v) => Err(format!("{key} is {}, not a table", repr(v))),
        _ => Ok(Table::new()),
    }
}

/// Each name in the [blade] table `key` with its capabilities.
fn capabilities(blade: &Table, key: &str) -> Result<Archetypes, String> {
    let mut out = Archetypes::new();
    for (name, caps) in table(blade, key)? {
        let caps = match &caps {
            Value::Array(list) => list.iter().map(plain).collect(),
            Value::Table(t) => t.keys().cloned().collect(),
            Value::String(s) => vec![s.clone()],
            v if falsy(v) => Vec::new(),
            v => return Err(format!("[blade.{key}].{name} is {}, not a list", repr(v))),
        };
        let caps = caps.iter().map(|c: &String| c.trim().to_owned());
        out.insert(name, caps.filter(|c| !c.is_empty()).collect());
    }
    Ok(out)
}

fn declared(arche: &Archetypes) -> String {
    let names: Vec<_> = arche.keys().map(String::as_str).collect();
    names.join(", ")
}

fn check_type(blade: &Table, arche: &Archetypes) -> Option<String> {
    let kind = word(blade, "type");
    if kind.is_empty() {
        Some("[blade].type is empty -- the image would have no archetype".into())
    } else if arche.is_empty() {
        Some("[blade.archetypes] is empty -- the gate would pass vacuously".into())
    } else if !arche.contains_key(&kind) {
        Some(format!(
            "[blade].type is '{kind}', which is not an archetype (declared: {})",
            declared(arche)
        ))
    } else {
        None
    }
}

/// The hardware sniff demotes to [blade].fallback or, to keep gpu-serving, [blade].wsl_gpu_fallback,
/// which may cost the guest nothing the plain fallback grants.
fn check_fallbacks(data: &Table, blade: &Table, arche: &Archetypes) -> Result<Vec<String>, String> {
    let mut found = Vec::new();
    let fallback = word(blade, "fallback");
    if !fallback.is_empty() && !arche.contains_key(&fallback) {
        found.push(format!(
            "[blade].fallback is '{fallback}', which is not an archetype (declared: {})",
            declared(arche)
        ));
    }
    let gpu = word(blade, "wsl_gpu_fallback");
    if gpu.is_empty() {
        return Ok(found);
    }
    if fallback.is_empty() {
        found.push("[blade].wsl_gpu_fallback is set but [blade].fallback is empty -- with no fallback the sniff never demotes, so the GPU exemption would be dead".into());
    }
    let Some(granted) = arche.get(&gpu) else {
        found.push(format!(
            "[blade].wsl_gpu_fallback is '{gpu}', which is not an archetype (declared: {})",
            declared(arche)
        ));
        return Ok(found);
    };
    if !granted.iter().any(|c| c == "gpu-serving") {
        found.push(format!("[blade].wsl_gpu_fallback '{gpu}' does not grant gpu-serving -- the exemption exists to keep the GPU lanes"));
    }
    let lost: BTreeSet<_> = arche.get(&fallback).into_iter().flatten().collect();
    let lost: Vec<_> = lost
        .into_iter()
        .filter(|c| !granted.contains(c))
        .cloned()
        .collect();
    if !lost.is_empty() {
        found.push(format!("[blade].wsl_gpu_fallback '{gpu}' drops {}, which [blade].fallback '{fallback}' grants -- a GPU must never shrink the service plane", lost.join(", ")));
    }
    // The sniff proves the GPU with the heavy engine's WSL transport keys.
    let wsl = table(&table(data, "llamacpp")?, "heavy_wsl")?;
    for key in ["device_node", "lib_dir", "libcuda"] {
        if word(&wsl, key).is_empty() {
            found.push(format!("[blade].wsl_gpu_fallback is set but [llamacpp.heavy_wsl].{key} is empty -- the sniff can never prove a GPU"));
        }
    }
    Ok(found)
}

fn check_targets(root: &Path, arche: &Archetypes) -> Vec<String> {
    let mut found = Vec::new();
    for name in arche.keys() {
        let legal = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        if name.is_empty() || name.starts_with('-') || !name.chars().all(legal) {
            found.push(format!(
                "archetype '{name}' is not a legal unit-name stem -- it derives mios-{name}.target"
            ));
        }
        let unit = format!("mios-{name}.target");
        if !root.join(UNIT_DIR).join(&unit).is_file() {
            found.push(format!("archetype '{name}' derives {unit}, which is not a shipped unit -- role-apply would set-default a target that does not exist"));
        }
    }
    found
}

/// The reverse of the blade coverage check: every granted capability is required by some unit.
fn check_consumed(blade: &Table, arche: &Archetypes) -> Result<Vec<String>, String> {
    let required = [
        capabilities(blade, "requires")?,
        capabilities(blade, "any_of")?,
    ];
    let required: BTreeSet<_> = required.iter().flat_map(|t| t.values().flatten()).collect();
    let granted: BTreeSet<_> = arche.values().flatten().collect();
    let unused = granted.difference(&required);
    Ok(unused.map(|cap| format!("capability '{cap}' is granted by an archetype but required by NO unit -- an archetype that grants only it is a duplicate of one that grants nothing")).collect())
}

fn check_aliases(aliases: &BTreeMap<String, String>, arche: &Archetypes) -> Vec<String> {
    let mut found = Vec::new();
    for (legacy, target) in aliases {
        if !arche.contains_key(target) {
            found.push(format!(
                "[blade.role_aliases].{legacy} points at '{target}', which is not an archetype"
            ));
        }
        if arche.contains_key(legacy) {
            found.push(format!("[blade.role_aliases].{legacy} shadows an archetype of the same name -- one spelling, one meaning (Law 9)"));
        }
    }
    found
}

/// A file as text with every line ending read as a newline.
fn read(path: &Path) -> io::Result<String> {
    text_lossy(path).map(|t| t.replace("\r\n", "\n").replace('\r', "\n"))
}

fn unread(name: &str, why: &io::Error) -> String {
    format!("{name} could not be read ({why}), so it was never checked")
}

/// Role targets are reached by `systemctl start`, not isolation, so a missing edge leaves the old
/// role active.
fn check_conflicts(root: &Path, arche: &Archetypes) -> Vec<String> {
    let targets: BTreeSet<_> = arche.keys().map(|n| format!("mios-{n}.target")).collect();
    let mut found = Vec::new();
    if targets.len() < 2 {
        return found;
    }
    for unit in &targets {
        // A missing or unreadable unit is reported by check_targets or check_unit_aliases.
        let Ok(body) = read(&root.join(UNIT_DIR).join(unit)) else {
            continue;
        };
        let line = body.lines().find_map(|l| l.strip_prefix("Conflicts="));
        let have: BTreeSet<_> = line.unwrap_or_default().split_whitespace().collect();
        let want: BTreeSet<_> = targets
            .iter()
            .filter(|t| *t != unit)
            .map(String::as_str)
            .collect();
        let list = |a: &BTreeSet<&str>, b: &BTreeSet<&str>| {
            let only: Vec<_> = a.difference(b).copied().collect();
            only.join(", ")
        };
        let (missing, stray) = (list(&want, &have), list(&have, &want));
        if !missing.is_empty() {
            found.push(format!("{unit} does not conflict with {missing} -- switching away from it would leave it active"));
        }
        if !stray.is_empty() {
            found.push(format!(
                "{unit} conflicts with {stray}, which is not a role target"
            ));
        }
    }
    found
}

/// systemd cannot install an Alias= whose suffix is not its unit's, leaving no [Install] at all.
fn check_unit_aliases(root: &Path) -> Result<Vec<String>, String> {
    let dir = root.join(UNIT_DIR);
    let mut found = Vec::new();
    if !dir.is_dir() {
        return Ok(found);
    }
    let names: io::Result<BTreeSet<_>> =
        std::fs::read_dir(&dir).and_then(|entries| entries.map(|e| Ok(e?.file_name())).collect());
    for file in names.map_err(|e| format!("{}: {e}", dir.display()))? {
        let (path, name) = (dir.join(&file), file.to_string_lossy());
        let Some((_, suffix)) = name.rsplit_once('.').filter(|_| path.is_file()) else {
            continue;
        };
        let body = match read(&path) {
            Ok(body) => body,
            Err(e) => {
                found.push(unread(&name, &e));
                continue;
            }
        };
        let aliases = body.lines().filter_map(|l| l.strip_prefix("Alias="));
        for alias in aliases.flat_map(str::split_whitespace) {
            if !alias.strip_suffix(suffix).is_some_and(|a| a.ends_with('.')) {
                found.push(format!("{name} declares Alias={alias} -- an alias must carry the same suffix (.{suffix}) as its unit, so systemd cannot install it"));
            }
        }
    }
    Ok(found)
}

/// [profile].role was a second spelling of the archetype that nothing read; it may come back only
/// as a legal alias of [blade].type.
fn check_profile_retired(root: &Path, data: &Value, arche: &Archetypes) -> Vec<String> {
    let mut found = Vec::new();
    let profile = data.get("profile").and_then(Value::as_table);
    for (profile, key) in profile
        .into_iter()
        .flat_map(|p| p.keys().map(move |k| (p, k)))
    {
        match key.to_lowercase().as_str() {
            "role" => {
                let role = word(profile, key);
                if !arche.contains_key(&role) {
                    found.push(format!("[profile].{key} is '{role}', which is not a legal [blade].type (declared: {})", declared(arche)));
                }
            }
            "features" => found.push(format!("[profile].{key} is retired -- blade capabilities are a closed set; grant one with `mios blade add-capability`")),
            _ => {}
        }
    }
    let keep = strings(data, "generation.walk.emit_keep");
    for name in RETIRED_NAMES
        .iter()
        .filter(|n| keep.iter().any(|k| k == *n))
    {
        found.push(format!("[generation.walk].emit_keep still lists {name} -- the retired [profile] keys must not be resurrected by a keep-list"));
    }
    for rel in KEEP_LISTS {
        match read(&root.join(rel)) {
            Ok(body) => {
                for name in RETIRED_NAMES.iter().filter(|n| body.contains(**n)) {
                    found.push(format!("{rel} still references {name} -- the retired [profile] keys must not be resurrected by a keep-list"));
                }
            }
            // A deleted twin has no private keep-list left.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => found.push(unread(rel, &e)),
        }
    }
    found
}

/// The blade code may not restate [blade.archetypes]: the floor is the generated karg and the
/// demotion target is [blade].fallback, so no literal is permitted.
fn check_no_hardcoded_roles(root: &Path, arche: &Archetypes) -> Result<Vec<String>, regex::Error> {
    let mut literals = Vec::new();
    for name in arche.keys() {
        // After `.` it is a member or key access, not a role.
        let bare = format!(r"(?:^|[^.])\b{}\b", regex::escape(name));
        literals.push((name, Regex::new(&bare)?));
    }
    let heredoc = Regex::new(r"<<-?'?([A-Za-z_][A-Za-z0-9_]*)'?")?;
    let remote_role = Regex::new(r"(?:^|[^.])[A-Za-z0-9_]-remote-desktop\b")?;
    let here = tracked(root, &BLADE_CODE).unwrap_or_default();
    let mut found = Vec::new();
    for rel in BLADE_CODE {
        let path = root.join(rel);
        let body = match read(&path) {
            Ok(body) => body,
            Err(e) => {
                // Absent and never tracked is a tree without this file, which has nothing to check.
                if here.iter().any(|t| t == rel) {
                    let text = e.to_string();
                    let why = text.split(" (os error").next().unwrap_or_default();
                    let code = e.raw_os_error().unwrap_or_default();
                    let at = repr_str(&path.to_string_lossy());
                    found.push(format!("{rel}: blade code listed in BLADE_CODE is TRACKED but could not be read ([Errno {code}] {why}: {at}), so it was never checked for a restated archetype"));
                } else if path.exists() {
                    found.push(unread(rel, &e));
                } else if let Err(why) = present(root, &path) {
                    found.push(why);
                }
                continue;
            }
        };
        let mut until: Option<&str> = None;
        for (num, line) in body.lines().enumerate() {
            // A heredoc body is not shell control flow: the embedded program that reads
            // [blade.archetypes] necessarily names config keys.
            if let Some(end) = until {
                if line.trim() == end {
                    until = None;
                }
                continue;
            }
            until = heredoc
                .captures(line)
                .and_then(|c| c.get(1))
                .map(|m| m.as_str());
            if until.is_some() {
                continue;
            }
            let code = line.split('#').next().unwrap_or_default();
            for (name, bare) in &literals {
                // Standalone `remote-desktop` is a generator subcommand; `x-remote-desktop` is a role.
                let spelled = if *name == "desktop" {
                    remote_role.is_match(code)
                        || bare.is_match(&code.replace("remote-desktop", "remote-_"))
                } else {
                    bare.is_match(code)
                };
                if spelled {
                    found.push(format!("{rel}:{} spells the archetype '{name}' as a literal -- the archetype table is [blade.archetypes], not code (Law 7)", num + 1));
                }
            }
        }
    }
    Ok(found)
}

fn examine(root: &Path) -> Result<Check, String> {
    let data = ssot(root)?;
    let top = data.as_table().ok_or("mios.toml is not a table")?;
    let blade = table(top, "blade")?;
    let arche = capabilities(&blade, "archetypes")?;
    let aliases = table(&blade, "role_aliases")?;
    let aliases = aliases.iter().map(|(k, v)| (k.clone(), plain(v))).collect();

    let mut found: Vec<String> = check_type(&blade, &arche).into_iter().collect();
    found.extend(check_fallbacks(top, &blade, &arche)?);
    found.extend(check_targets(root, &arche));
    found.extend(check_consumed(&blade, &arche)?);
    found.extend(check_aliases(&aliases, &arche));
    found.extend(check_conflicts(root, &arche));
    found.extend(check_unit_aliases(root)?);
    found.extend(check_profile_retired(root, &data, &arche));
    found.extend(check_no_hardcoded_roles(root, &arche).map_err(|e| e.to_string())?);

    let seats: Vec<_> = arche
        .iter()
        .filter(|(_, caps)| caps.is_empty())
        .map(|(n, _)| n.as_str())
        .collect();
    let seats = if seats.is_empty() {
        "none".to_owned()
    } else {
        seats.join(", ")
    };
    Ok(Check::of(found, format!(
        "{} archetype(s), each with a shipped target and a complete conflict graph; {} alias(es); seat(s): {seats}; [blade].type={}",
        arche.len(),
        aliases.len(),
        at(&data, "blade.type").map(plain).unwrap_or_default(),
    )))
}

fn role_ssot(ctx: &Ctx) -> Check {
    examine(&ctx.root).unwrap_or_else(Check::cannot_run)
}

#[cfg(test)]
mod tests {
    use super::super::ssot_nodes::fixture::{shipped, Table, CLEAN, DIR, GONE};
    use super::*;

    const SSOT_TEXT: &str = r#"
[blade]
type = "hybrid"
fallback = "headless"
wsl_gpu_fallback = "hybrid"
[blade.archetypes]
hybrid = ["gpu-serving", "svc"]
headless = ["svc"]
desktop = []
[blade.role_aliases]
k3s = "hybrid"
[blade.requires]
engine = ["gpu-serving"]
[blade.any_of]
web = ["svc"]
[llamacpp.heavy_wsl]
device_node = "/dev/dxg"
lib_dir = "/usr/lib/wsl"
libcuda = "libcuda.so.1"
"#;
    const HYBRID: &str = "usr/lib/systemd/system/mios-hybrid.target";
    const HEADLESS: &str = "usr/lib/systemd/system/mios-headless.target";
    const DESKTOP: &str = "usr/lib/systemd/system/mios-desktop.target";
    /// Mentions of every archetype that are not roles, and three targets that conflict pairwise.
    const FILES: [(&str, &str); 4] = [
        (HYBRID, "[Unit]\nConflicts=mios-headless.target mios-desktop.target\n[Install]\nAlias=mios-x.target\n"),
        (HEADLESS, "[Unit]\nConflicts=mios-hybrid.target mios-desktop.target\n"),
        (DESKTOP, "[Unit]\nConflicts=mios-headless.target mios-hybrid.target\n"),
        (
            BLADE_CODE[0],
            "x=$(gen remote-desktop) # hybrid\n\"$gen\" remote-desktop provisioners --root /\necho a.hybrid [ai].headless\npython3 - <<'PY'\nheadless\nPY\n",
        ),
    ];

    fn literal(at: &str, role: &str) -> String {
        format!("{at} spells the archetype '{role}' as a literal -- the archetype table is [blade.archetypes], not code (Law 7)")
    }

    #[test]
    fn role_ssot_rows() {
        let mut table = Table::default();
        let mut row =
            |case: &str, edits: &[(&str, &str)], files: &[(&str, &str)], want: &[&str]| {
                let mut toml = SSOT_TEXT.to_owned();
                for (from, to) in edits {
                    assert!(toml.contains(from), "{case}: no {from}");
                    toml = toml.replacen(from, to, 1);
                }
                table.row(case, role_ssot, &toml, &[&FILES, files].concat(), want);
            };
        let no_archetype = "is not an archetype (declared: desktop, headless, hybrid)";
        let keep = "the retired [profile] keys must not be resurrected by a keep-list";
        let no_gpu = |key: &str| {
            format!("[blade].wsl_gpu_fallback is set but [llamacpp.heavy_wsl].{key} is empty -- the sniff can never prove a GPU")
        };

        row("a role stated once", &[], &[], &[
            "clean: 3 archetype(s), each with a shipped target and a complete conflict graph; 1 alias(es); seat(s): desktop; [blade].type=hybrid",
        ]);
        let (gpu, plain) = ("wsl_gpu_fallback = \"hybrid\"", "\nfallback = \"headless\"");
        for (case, from, to, want) in [
            ("no type", "type = \"hybrid\"", "type = \" \"", "[blade].type is empty -- the image would have no archetype".to_owned()),
            ("an unknown type", "type = \"hybrid\"", "type = \"developer\"", format!("[blade].type is 'developer', which {no_archetype}")),
            ("an unknown fallback", plain, "\nfallback = \"x\"", format!("[blade].fallback is 'x', which {no_archetype}")),
            ("no fallback", plain, "", "[blade].wsl_gpu_fallback is set but [blade].fallback is empty -- with no fallback the sniff never demotes, so the GPU exemption would be dead".to_owned()),
            ("an unknown GPU fallback", gpu, "wsl_gpu_fallback = \"x\"", format!("[blade].wsl_gpu_fallback is 'x', which {no_archetype}")),
            ("a GPU fallback without the service plane", "[\"gpu-serving\", \"svc\"]", "[\"gpu-serving\"]", "[blade].wsl_gpu_fallback 'hybrid' drops svc, which [blade].fallback 'headless' grants -- a GPU must never shrink the service plane".to_owned()),
            ("no GPU library directory", "/usr/lib/wsl", " ", no_gpu("lib_dir")),
            ("a decorative capability", "\"svc\"]\nheadless", "\"svc\", \"shiny\"]\nheadless", "capability 'shiny' is granted by an archetype but required by NO unit -- an archetype that grants only it is a duplicate of one that grants nothing".to_owned()),
            ("an alias to nothing", "k3s = \"hybrid\"", "k3s = \"nope\"", "[blade.role_aliases].k3s points at 'nope', which is not an archetype".to_owned()),
            ("an alias that shadows", "k3s = ", "headless = ", "[blade.role_aliases].headless shadows an archetype of the same name -- one spelling, one meaning (Law 9)".to_owned()),
            ("an illegal profile role", "[llamacpp", "[profile]\nrole = \"developer\"\n[llamacpp", "[profile].role is 'developer', which is not a legal [blade].type (declared: desktop, headless, hybrid)".to_owned()),
            ("profile features", "[llamacpp", "[profile]\nfeatures = [\"ai\"]\n[llamacpp", "[profile].features is retired -- blade capabilities are a closed set; grant one with `mios blade add-capability`".to_owned()),
            ("a retired name in the SSOT keep-list", "[llamacpp", "[generation.walk]\nemit_keep = [\"MIOS_AI_ENDPOINT\", \"MIOS_PROFILE_FEATURES\"]\n[llamacpp", format!("[generation.walk].emit_keep still lists MIOS_PROFILE_FEATURES -- {keep}")),
        ] {
            row(case, &[(from, to)], &[], &[&want]);
        }
        for (case, from, to) in [
            ("no GPU exemption", gpu, "wsl_gpu_fallback = \"\""),
            (
                "a legal profile role",
                "[llamacpp",
                "[profile]\nrole = \"hybrid\"\n[llamacpp",
            ),
            (
                "a keep-list of live names",
                "[llamacpp",
                "[generation.walk]\nemit_keep = [\"MIOS_AI_ENDPOINT\"]\n[llamacpp",
            ),
        ] {
            row(case, &[(from, to)], &[], CLEAN);
        }
        row(
            "an unknown fallback and no GPU exemption",
            &[(plain, "\nfallback = \"x\""), (gpu, "")],
            &[],
            &[&format!("[blade].fallback is 'x', which {no_archetype}")],
        );
        row(
            "only the GPU device declared",
            &[
                ("lib_dir = \"/usr/lib/wsl\"", ""),
                ("libcuda = \"libcuda.so.1\"", ""),
            ],
            &[],
            &[&no_gpu("lib_dir"), &no_gpu("libcuda")],
        );
        row(
            "a name that is no unit stem",
            &[("desktop = []", "desktop = []\nB = []")],
            &[],
            &[
                "archetype 'B' is not a legal unit-name stem -- it derives mios-B.target",
                "archetype 'B' derives mios-B.target, which is not a shipped unit -- role-apply would set-default a target that does not exist",
                "mios-desktop.target does not conflict with mios-B.target -- switching away from it would leave it active",
                "mios-headless.target does not conflict with mios-B.target -- switching away from it would leave it active",
                "mios-hybrid.target does not conflict with mios-B.target -- switching away from it would leave it active",
            ],
        );
        row(
            "every declaration illegal at once",
            &[
                ("type = \"hybrid\"", "type = \"developer\""),
                (gpu, "wsl_gpu_fallback = \"desktop\""),
                ("k3s = \"hybrid\"", "hybrid = \"nope\""),
                ("web = [\"svc\"]", ""),
                ("/usr/lib/wsl", " "),
                ("[llamacpp", "[profile]\nRole = \"developer\"\nfeatures = []\n[generation.walk]\nemit_keep = [\"MIOS_PROFILE_ROLE\"]\n[llamacpp"),
            ],
            &[],
            &[
                &format!("[blade].type is 'developer', which {no_archetype}"),
                "[blade].wsl_gpu_fallback 'desktop' does not grant gpu-serving -- the exemption exists to keep the GPU lanes",
                "[blade].wsl_gpu_fallback 'desktop' drops svc, which [blade].fallback 'headless' grants -- a GPU must never shrink the service plane",
                &no_gpu("lib_dir"),
                "capability 'svc' is granted by an archetype but required by NO unit -- an archetype that grants only it is a duplicate of one that grants nothing",
                "[blade.role_aliases].hybrid points at 'nope', which is not an archetype",
                "[blade.role_aliases].hybrid shadows an archetype of the same name -- one spelling, one meaning (Law 9)",
                "[profile].Role is 'developer', which is not a legal [blade].type (declared: desktop, headless, hybrid)",
                "[profile].features is retired -- blade capabilities are a closed set; grant one with `mios blade add-capability`",
                &format!("[generation.walk].emit_keep still lists MIOS_PROFILE_ROLE -- {keep}"),
            ],
        );

        let alone = "mios-hybrid.target does not conflict with mios-desktop.target, mios-headless.target -- switching away from it would leave it active";
        row(
            "a target that conflicts with nothing",
            &[],
            &[(HYBRID, "[Unit]\n")],
            &[alone],
        );
        row("an empty target", &[], &[(HYBRID, "")], &[alone]);
        row(
            "broken units, a private keep-list and restated roles",
            &[],
            &[
                (HYBRID, "Conflicts=mios-headless.target rescue.target\r\nAlias=default.target.mios-hybrid\n"),
                (DESKTOP, GONE),
                (BLADE_CODE[1], "case $R in\nhybrid) x=remote-desktop ;;\nk-remote-desktop) ;;\nx) desktop ;;\n"),
                (KEEP_LISTS[0], "KEEP = {'MIOS_PROFILE_FEATURES'}\n"),
                (KEEP_LISTS[1], "MIOS_PROFILE_ROLE"),
            ],
            &[
                "archetype 'desktop' derives mios-desktop.target, which is not a shipped unit -- role-apply would set-default a target that does not exist",
                "mios-hybrid.target does not conflict with mios-desktop.target -- switching away from it would leave it active",
                "mios-hybrid.target conflicts with rescue.target, which is not a role target",
                "mios-hybrid.target declares Alias=default.target.mios-hybrid -- an alias must carry the same suffix (.target) as its unit, so systemd cannot install it",
                &format!("{} still references MIOS_PROFILE_FEATURES -- {keep}", KEEP_LISTS[0]),
                &format!("{} still references MIOS_PROFILE_ROLE -- {keep}", KEEP_LISTS[1]),
                &literal("usr/libexec/mios/role-apply:2", "hybrid"),
                &literal("usr/libexec/mios/role-apply:3", "desktop"),
                &literal("usr/libexec/mios/role-apply:4", "desktop"),
            ],
        );
        for (code, line, role) in [
            (
                "case \"$ROLE\" in\n  desktop) TARGET=x ;;\nesac\n",
                2,
                "desktop",
            ),
            (
                "python3 - <<'PY'\nprint('x')\nPY\ncase $R in\n  headless) T=x ;;\nesac\n",
                5,
                "headless",
            ),
            ("cat <<-EOF\nx\n\tEOF\nheadless\n", 4, "headless"),
            ("systemctl start mios-desktop.target\n", 1, "desktop"),
            ("echo remote-headless\n", 1, "headless"),
            ("echo remote-hybrid\n", 1, "hybrid"),
            ("echo foo-remote-desktop\n", 1, "desktop"),
        ] {
            let want = literal(&format!("{}:{line}", BLADE_CODE[0]), role);
            row(code, &[], &[(BLADE_CODE[0], code)], &[&want]);
        }

        row(
            "blade code and a keep-list that cannot be read",
            &[],
            &[(BLADE_CODE[2], DIR), (KEEP_LISTS[1], DIR)],
            &[
                &format!(
                    "{} could not be read (Is a directory (os error 21)), so it was never checked",
                    KEEP_LISTS[1]
                ),
                &format!(
                    "{} could not be read (Is a directory (os error 21)), so it was never checked",
                    BLADE_CODE[2]
                ),
            ],
        );
        row(
            "tracked blade code that is gone",
            &[],
            &[(BLADE_CODE[1], GONE)],
            &[&format!("{0}: blade code listed in BLADE_CODE is TRACKED but could not be read ([Errno 2] No such file or directory: '<root>/{0}'), so it was never checked for a restated archetype", BLADE_CODE[1])],
        );

        for (toml, want) in [
            ("[blade]\ntype = \"hybrid\"\n", "[blade.archetypes] is empty -- the gate would pass vacuously"),
            ("blade = 3\n", "cannot run: blade is 3, not a table"),
            ("[blade]\narchetypes = 3\n", "cannot run: archetypes is 3, not a table"),
            ("[blade]\narchetypes.a = 3\n", "cannot run: [blade.archetypes].a is 3, not a list"),
            ("blade = { type = 'desktop', archetypes.desktop = [] }", "clean: 1 archetype(s), each with a shipped target and a complete conflict graph; 0 alias(es); seat(s): desktop; [blade].type=desktop"),
            (GONE, "cannot run: <root>/usr/share/mios/mios.toml: No such file or directory (os error 2)"),
        ] {
            table.row(toml, role_ssot, toml, &FILES[..3], &[want]);
        }
        table.finish();
    }

    #[test]
    fn shipped_declarations() {
        let (_, data) = shipped();
        let mut table = Table::default();
        let blade = data["blade"].as_table().unwrap();
        let arche = capabilities(blade, "archetypes").unwrap();
        let seats: Vec<_> = arche.iter().filter(|(_, c)| c.is_empty()).collect();
        table.same(
            "the only seat",
            seats,
            vec![(&"endpoint".to_owned(), &Vec::new())],
        );
        for (key, want) in [("fallback", false), ("wsl_gpu_fallback", true)] {
            let granted = &arche[&word(blade, key)];
            table.same(key, granted.iter().any(|c| c == "gpu-serving"), want);
        }
        table.same("one WSL GPU table", at(&data, "gpu.wsl"), None);
        table.finish();
    }
}
