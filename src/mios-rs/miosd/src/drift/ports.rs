// AI-hint: Fails when a Quadlet hand-copies a [ports] value or when execution-path code or a systemd unit still names a retired or lane port.
// AI-related: mios.toml [ports] [docs].retired_ports [docs].bare_port_lane_keys [docs].bare_port_extra_banned [docs].retired_code_exemptions, usr/share/containers/systemd, usr/lib/mios/agent-pipe, usr/libexec/mios, usr/bin, usr/lib/systemd/system

use super::audit;
use super::{Check, DriftCtx, Verdict};
use regex::Regex;
use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

pub struct ContainerPortsCheck;
impl Check for ContainerPortsCheck {
    fn id(&self) -> &'static str {
        "check_container_ports"
    }
    fn describe(&self) -> &'static str {
        "Assert container port mappings match SSOT [ports] definitions"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(container_ports(ctx))
    }
}

pub struct BarePortLiteralsCheck;
impl Check for BarePortLiteralsCheck {
    fn id(&self) -> &'static str {
        "check_no_bare_port_literals"
    }
    fn describe(&self) -> &'static str {
        "Assert no bare port number literals exist outside SSOT"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(bare_port_literals(ctx))
    }
}

/// Build output, agent scratch and tool caches: never part of the shipped tree.
const SKIP_DIRS: [&str; 14] = [
    ".git",
    ".worktrees",
    ".devloop",
    ".agents",
    ".work",
    ".artifacts",
    ".cargo",
    ".rustup",
    ".venv",
    ".tmp.driveupload",
    "__pycache__",
    "node_modules",
    "target",
    "vendored",
];

/// Root-relative files below `under`, sorted. Unlike `audit::files` a symlink to
/// a file is a subject too (systemd and exec both follow it), and a nested git
/// repository is not.
fn sources(root: &Path, under: &str) -> Result<Vec<String>, String> {
    fn visit(root: &Path, at: &str, out: &mut Vec<String>) -> Result<(), String> {
        for entry in std::fs::read_dir(root.join(at)).map_err(|e| format!("{at}: {e}"))? {
            let entry = entry.map_err(|e| format!("{at}: {e}"))?;
            // A lossy name could not be opened again and would pass as absent.
            let name = entry.file_name().into_string().map_err(|name| {
                format!("{at}/{name:?}: name is not UTF-8, so it was not scanned")
            })?;
            let path = format!("{at}/{name}");
            let kind = entry.file_type().map_err(|e| format!("{path}: {e}"))?;
            if kind.is_dir() {
                if !SKIP_DIRS.contains(&name.as_str()) && !entry.path().join(".git").exists() {
                    visit(root, &path, out)?;
                }
            } else if kind.is_file() || (kind.is_symlink() && !entry.path().is_dir()) {
                out.push(path);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    visit(root, under, &mut out)?;
    out.sort();
    Ok(out)
}

/// Invalid UTF-8 is dropped, not replaced, so a stray byte cannot split a port.
fn decode(bytes: &[u8]) -> String {
    bytes.utf8_chunks().map(|chunk| chunk.valid()).collect()
}

/// Every Unicode line boundary ends a line, so a literal behind a lone CR or a
/// form feed is not swallowed by a comment before it.
fn lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.split("\r\n")
        .flat_map(|part| {
            part.split([
                '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}',
                '\u{2029}',
            ])
        })
        .enumerate()
        .map(|(index, line)| (index + 1, line))
}

const QUADLET_DIRS: [&str; 2] = ["usr/share/containers/systemd", "etc/containers/systemd"];

/// Every active line of every `.container` Quadlet is searched for each SSOT
/// `[ports]` value. A value is SSOT-sourced only inside `${MIOS_PORT(S)_*:-N}`;
/// anywhere else it is a hand-copied literal that a retuned `[ports]` misses.
fn container_ports(ctx: &DriftCtx) -> audit::Audit {
    let config = audit::ssot(ctx)?;
    let table = audit::at(&config, "ports")?
        .as_table()
        .ok_or("SSOT ports must be a table")?;
    let ports: Vec<(&str, i64)> = table
        .iter()
        .filter(|(name, _)| name.as_str() != "stack_id")
        .filter_map(|(name, value)| value.as_integer().map(|port| (name.as_str(), port)))
        .collect();
    if ports.is_empty() {
        return Err(
            "SSOT [ports] declares no integer port, so no Quadlet literal can be recognised".into(),
        );
    }
    // `*_internal` names a container-side listening port. It may appear as the
    // container side of a mapping or in an in-container `X=N`, never as a bare
    // host-side `PublishPort=N`.
    let internal: BTreeSet<i64> = ports
        .iter()
        .filter(|(name, _)| name.ends_with("_internal"))
        .map(|(_, port)| *port)
        .collect();
    let mut patterns = Vec::with_capacity(ports.len());
    for (name, port) in &ports {
        // MIOS_PORTS_<KEY> is the canonical [ports] env name; MIOS_PORT_ is the
        // older spelling some units still use.
        let fallback = Regex::new(&format!(r"\$\{{MIOS_PORTS?_[A-Z0-9_]+:-{port}\}}"))
            .map_err(|e| e.to_string())?;
        // ASCII boundaries: a combining mark or joiner after the digits hides nothing.
        let literal = Regex::new(&format!(r"(?-u:\b){port}(?-u:\b)")).map_err(|e| e.to_string())?;
        patterns.push((*name, *port, fallback, literal));
    }
    let mut subjects = 0;
    let mut errors = Vec::new();
    for dir in QUADLET_DIRS {
        if !super::security::present(ctx, dir)? {
            continue;
        }
        for path in sources(&ctx.root, dir)? {
            if !path.ends_with(".container") {
                continue;
            }
            subjects += 1;
            let bytes = match std::fs::read(ctx.root.join(&path)) {
                Ok(bytes) => bytes,
                Err(e) => {
                    errors.push(format!(
                        "{path}: unreadable, so its ports were never compared: {e}"
                    ));
                    continue;
                }
            };
            for (number, line) in lines(&decode(&bytes)) {
                // systemd unit syntax: only a whole line starting with # or ; is a
                // comment; a mid-line # (URL fragment, `$#`) is part of the value.
                let active = line.trim();
                if active.is_empty() || active.starts_with('#') || active.starts_with(';') {
                    continue;
                }
                for (name, port, fallback, literal) in &patterns {
                    let cleaned = fallback.replace_all(active, "");
                    if !literal.is_match(&cleaned) {
                        continue;
                    }
                    let container_side = cleaned.contains(&format!(":{port}"))
                        || (cleaned.contains(&format!("={port}"))
                            && !cleaned.starts_with("PublishPort="));
                    if internal.contains(port) && container_side {
                        continue;
                    }
                    errors.push(format!(
                        "{path}:{number}: manual port literal {port} for [ports].{name}; write ${{MIOS_PORTS_{}:-{port}}} so the SSOT value reaches the unit: {active}",
                        name.to_uppercase()
                    ));
                }
            }
        }
    }
    audit::finish(
        subjects,
        errors,
        "Quadlet .container files scanned for hand-copied [ports] literals",
    )
}

const EXECUTION_PATHS: [&str; 4] = [
    "usr/lib/mios/agent-pipe",
    "usr/libexec/mios",
    "usr/bin",
    "usr/lib/systemd/system",
];
const CODE_EXTENSIONS: [&str; 3] = [".py", ".sh", ".ps1"];
const UNIT_EXTENSIONS: [&str; 6] = [
    ".service",
    ".socket",
    ".timer",
    ".path",
    ".conf",
    ".container",
];
/// The directives that can bind, dial or hand on a port.
const UNIT_DIRECTIVES: [&str; 5] = [
    "ListenStream=",
    "ExecStart=",
    "Environment=",
    "ExecStartPre=",
    "ExecStartPost=",
];
/// Fewer subjects means the root is not a MiOS tree, so a clean result would
/// certify nothing.
const MIN_EXECUTION_PATH_FILES: usize = 100;

fn port_number(value: &toml::Value, key: &str) -> Result<String, String> {
    value
        .as_integer()
        .filter(|port| *port > 0)
        .map(|port| port.to_string())
        .ok_or_else(|| format!("SSOT {key} holds a non-port entry"))
}

/// The numbers no execution path may spell out: the retired registry, the extra
/// numbers without a [ports] home, and the current value of each lane key, so a
/// moved lane moves its ban.
fn banned_ports(config: &toml::Value) -> Result<Vec<String>, String> {
    let mut banned = BTreeSet::new();
    for key in ["docs.retired_ports", "docs.bare_port_extra_banned"] {
        let entries = audit::at(config, key)?
            .as_array()
            .ok_or_else(|| format!("SSOT {key} must be an array"))?;
        for entry in entries {
            banned.insert(port_number(entry, key)?);
        }
    }
    let ports = audit::at(config, "ports")?;
    for lane in audit::strings(config, "docs.bare_port_lane_keys")? {
        let value = ports.get(&lane).ok_or_else(|| {
            format!("SSOT docs.bare_port_lane_keys names {lane}, which [ports] does not declare")
        })?;
        banned.insert(port_number(value, &format!("ports.{lane}"))?);
    }
    Ok(banned.into_iter().collect())
}

/// Retired local-lane ports (Law 5) must not survive in execution-path code or
/// systemd units. Exemptions are the itemised `[docs].retired_code_exemptions`
/// paths (exact match). Docstrings, comments and echo/usage text are prose, not
/// execution, and stay exempt.
fn bare_port_literals(ctx: &DriftCtx) -> audit::Audit {
    let config = audit::ssot(ctx)?;
    let retired = banned_ports(&config)?;
    if retired.is_empty() {
        return Err("SSOT names no retired or lane port, so none can be detected".into());
    }
    let exempt: BTreeSet<String> = audit::strings(&config, "docs.retired_code_exemptions")?
        .into_iter()
        .collect();
    let python = audit::at(&config, "drift.lint.python")?
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("Invalid SSOT drift.lint.python")?;
    let absent: Vec<_> = EXECUTION_PATHS
        .iter()
        .filter(|dir| !ctx.root.join(dir).is_dir())
        .map(|dir| format!("{dir}: execution-path root is absent, so nothing there was scanned"))
        .collect();
    if !absent.is_empty() {
        return Err(absent.join("\n"));
    }
    let mut subjects = Vec::new();
    for dir in EXECUTION_PATHS {
        for path in sources(&ctx.root, dir)? {
            let name = path.rsplit('/').next().unwrap_or_default();
            let source = CODE_EXTENSIONS
                .iter()
                .chain(&UNIT_EXTENSIONS)
                .any(|ext| name.ends_with(ext));
            // A dangling link points at a path of the installed system; where the
            // target is in this tree it is scanned under its own name.
            if source
                && !name.starts_with("test_")
                && !exempt.contains(&path)
                && ctx.root.join(&path).exists()
            {
                subjects.push(path);
            }
        }
    }
    if subjects.len() < MIN_EXECUTION_PATH_FILES {
        return Err(format!(
            "only {} execution-path file(s) under {} -- the corpus is wrong, so an empty result is not a pass",
            subjects.len(),
            EXECUTION_PATHS.join(", ")
        ));
    }
    let python_subjects: Vec<&str> = subjects
        .iter()
        .map(String::as_str)
        .filter(|p| p.ends_with(".py"))
        .collect();
    let mut parsed = python_constants(python, &ctx.root, &python_subjects)?.into_iter();
    let fallback = Regex::new(r"\$\{[A-Za-z0-9_]+:-[0-9]+\}").map_err(|e| e.to_string())?;
    let mut errors = BTreeSet::new();
    for path in &subjects {
        let bytes = std::fs::read(ctx.root.join(path)).map_err(|e| format!("{path}: {e}"))?;
        let text = decode(&bytes);
        if UNIT_EXTENSIONS.iter().any(|ext| path.ends_with(ext)) {
            for (number, line) in lines(&text) {
                let line = line.trim();
                if !UNIT_DIRECTIVES.iter().any(|d| line.starts_with(d)) {
                    continue;
                }
                for port in retired_in(&fallback.replace_all(line, ""), &retired) {
                    errors.insert(format!("{path}:{number}: retired port {port} in unit directive; write ${{MIOS_PORTS_<KEY>:-N}} with its [ports] successor key instead"));
                }
            }
            continue;
        }
        let constants = if path.ends_with(".py") {
            parsed
                .next()
                .ok_or_else(|| format!("{path}: Python AST receipt is missing"))?
                .constants
        } else {
            None
        };
        if let Some(constants) = constants {
            for (line, value) in constants {
                for port in retired_in(&value, &retired) {
                    let shown: String = value.chars().take(80).collect();
                    errors.insert(format!("{path}:{line}: retired port {port} in constant {shown:?}; read its [ports] successor key instead"));
                }
            }
            continue;
        }
        // Shell/PowerShell, or Python that does not parse.
        let prose: &[&str] = if path.ends_with(".py") {
            &["#", "'''", "\"\"\""]
        } else {
            &["#", "//", "Write-Host", "echo", "help", "usage"]
        };
        for (number, line) in lines(&text) {
            if prose.iter().any(|prefix| line.trim().starts_with(prefix)) {
                continue;
            }
            // Only # opens a comment here; splitting on // too hid http://host:PORT.
            let code = line.split('#').next().unwrap_or_default();
            for port in retired_in(code, &retired) {
                errors.insert(format!("{path}:{number}: retired port {port} in code; read its [ports] successor key instead"));
            }
        }
    }
    let mut errors: Vec<_> = errors.into_iter().collect();
    if !errors.is_empty() {
        errors.push("fix: replace each with its [ports] key, or register a cleanup/fixture file in [docs].retired_code_exemptions".into());
    }
    audit::finish(
        subjects.len(),
        errors,
        &format!(
            "execution-path file(s) scanned for {} retired port(s)",
            retired.len()
        ),
    )
}

/// Ports from `retired` occurring in `text` as a whole number. Anchored on digit
/// boundaries: a substring test would also fire on 114340 or a 5-digit suffix.
fn retired_in<'a>(text: &str, retired: &'a [String]) -> Vec<&'a str> {
    retired
        .iter()
        .filter(|port| {
            text.match_indices(port.as_str()).any(|(at, _)| {
                let before = text[..at].chars().next_back();
                let after = text[at + port.len()..].chars().next();
                !before.is_some_and(|c| c.is_ascii_digit())
                    && !after.is_some_and(|c| c.is_ascii_digit())
            })
        })
        .map(String::as_str)
        .collect()
}

#[derive(serde::Deserialize)]
struct PythonConstants {
    /// None when the file has no readable syntax tree; the caller then text-scans it.
    constants: Option<Vec<(usize, String)>>,
}

/// One isolated interpreter (`-I -B`, temp cwd) parses every file and returns,
/// per file in request order, its non-docstring constants that contain a digit.
/// Python only parses; which ports count, and the verdict, stay in Rust.
fn python_constants(
    python: &str,
    root: &Path,
    paths: &[&str],
) -> Result<Vec<PythonConstants>, String> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let parser = "import ast,json,sys\nout=[]\nfor p in sys.stdin.buffer.read().decode().split('\\0'):\n    try:\n        t=ast.parse(open(p,'rb').read().decode('utf-8','ignore'),p)\n        d={id(n.body[0].value) for n in ast.walk(t) if isinstance(n,(ast.Module,ast.FunctionDef,ast.AsyncFunctionDef,ast.ClassDef)) and n.body and isinstance(n.body[0],ast.Expr) and isinstance(n.body[0].value,ast.Constant) and isinstance(n.body[0].value.value,str)}\n        c=[[n.lineno,str(n.value)] for n in ast.walk(t) if isinstance(n,ast.Constant) and id(n) not in d]\n    except OSError:\n        raise\n    except Exception:\n        out.append({'constants':None});continue\n    out.append({'constants':[[l,v.encode('utf-8','replace').decode()] for l,v in c if any(x.isdigit() for x in v)]})\nprint(json.dumps(out))\n";
    let request = paths
        .iter()
        .map(|path| root.join(path).to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\0");
    let mut child = Command::new(python)
        .args(["-I", "-B", "-c", parser])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Python syntax parser {python}: {e}"))?;
    child
        .stdin
        .take()
        .ok_or("Python syntax parser stdin unavailable")?
        .write_all(request.as_bytes())
        .map_err(|e| format!("Python syntax parser request: {e}"))?;
    let output = child
        .wait_with_output()
        .map_err(|e| format!("Python syntax parser: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "Python AST {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let parsed: Vec<PythonConstants> = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("Invalid Python AST receipt: {e}"))?;
    if parsed.len() != paths.len() {
        return Err(format!(
            "Python AST receipt covers {} of {} file(s)",
            parsed.len(),
            paths.len()
        ));
    }
    Ok(parsed)
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::modules::table::*;
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;

    const TOML: &str = "usr/share/mios/mios.toml";
    const PORTS: &str = "[ports]\nstack_id = 0\nforge_http = 8400\npgvector = 8600\npgvector_internal = 5432\nunbound = []\n[ports.categories.forge]\nbase = 8400\n";
    const UNIT: &str = "usr/share/containers/systemd/mios-forge.container";
    const CLEAN: &str = "[Container]\n# PublishPort=8400:8400 is documentation\n; 8600 too\nEnvironment=HTTP_PORT=${MIOS_PORTS_FORGE_HTTP:-8400}\nLabel=url=http://localhost:${MIOS_PORT_FORGE_HTTP:-8400}/\nPublishPort=127.0.0.1:${MIOS_PORTS_PGVECTOR:-8600}:5432\nEnvironment=PORT=5432\nExec=serve --threads 84000\n";
    const DOCS: &str = "[ports]\nigpu = 11436\n[docs]\nretired_ports = [11434, 3030]\nbare_port_lane_keys = ['igpu']\nbare_port_extra_banned = [11451]\nretired_code_exemptions = [\"usr/libexec/mios/Cleanup.ps1\"]\n[drift.lint]\npython = 'python3'\n";
    const LANE: &str = "usr/lib/mios/agent-pipe/mios_lane.py";

    fn literal(at: &str, port: u32, key: &str, line: &str) -> String {
        let name = key.to_uppercase();
        format!("{at}: manual port literal {port} for [ports].{key}; write ${{MIOS_PORTS_{name}:-{port}}} so the SSOT value reaches the unit: {line}")
    }

    fn quadlet_rows() -> Vec<Row> {
        let label = "Quadlet .container files scanned for hand-copied [ports] literals";
        let clean = format!("[PASS] {label}: 1 subject(s) examined");
        let added = |line: &str| vec![file(UNIT, format!("{CLEAN}{line}\n"))];
        let ninth =
            |port, key, line| format!("[FAIL] {}", literal(&format!("{UNIT}:9"), port, key, line));
        let etc = "etc/containers/systemd";
        let odd = [
            literal(
                &format!("{etc}/forge.container:1"),
                8400,
                "forge_http",
                "PublishPort=8400:80",
            ),
            format!("{etc}/gone.container: unreadable, so its ports were never compared: *"),
            literal(
                &format!("{etc}/joiner.container:1"),
                8600,
                "pgvector",
                "PublishPort=8600\u{200d}",
            ),
            literal(
                &format!("{etc}/latin.container:2"),
                8600,
                "pgvector",
                "PublishPort=8600",
            ),
            literal(
                &format!("{etc}/users/a.container:1"),
                8600,
                "pgvector",
                "Environment=P=8600",
            ),
        ];
        vec![
            row("fallbacks, internal ports, comments and an .image unit", vec![], clean.clone()),
            row("no SSOT", vec![gone(TOML)], format!("[FAIL] {TOML}: *")),
            row("no Quadlet", vec![gone(UNIT)], format!("[FAIL] {label}: no subjects examined")),
            row("a host port copied by hand", added("PublishPort=8400:8400"), ninth(8400, "forge_http", "PublishPort=8400:8400")),
            row("an internal port published bare", added("PublishPort=5432"), ninth(5432, "pgvector_internal", "PublishPort=5432")),
            row("a literal after a mid-line #", added("Label=x=http://h/#/${MIOS_PORTS_X:-1}:8600"), ninth(8600, "pgvector", "Label=x=http://h/#/${MIOS_PORTS_X:-1}:8600")),
            row("the fallback on both sides", added("PublishPort=127.0.0.1:${MIOS_PORTS_PGVECTOR:-8600}:${MIOS_PORTS_PGVECTOR:-8600}"), clean),
            row("no port to look for", vec![file(TOML, "[ports]\nstack_id = 0\n")], "[FAIL] SSOT [ports] declares no integer port, so no Quadlet literal can be recognised"),
            row(
                "links, odd bytes and a user unit in /etc",
                vec![
                    file("usr/share/forge", "PublishPort=8400:80\n\u{e9}\n"),
                    link(format!("{etc}/forge.container"), "../../../usr/share/forge"),
                    link(format!("{etc}/gone.container"), "/no-such-file"),
                    file(format!("{etc}/latin.container"), b"# \xe9\nPublishPort=8600\n"),
                    file(format!("{etc}/joiner.container"), "PublishPort=8600\u{200d}\n"),
                    file(format!("{etc}/users/a.container"), "Environment=P=8600\n"),
                ],
                format!("[FAIL] {}", odd.join("\n")),
            ),
            row(
                "the tracked Quadlet directory is gone",
                vec![file(format!("{etc}/a.container"), ""), git(), gone("usr/share/containers/systemd")],
                "[FAIL] usr/share/containers/systemd: tracked directory is missing from the tree; restore it",
            ),
        ]
    }

    /// Each source kind that may name a port without running with it.
    fn corpus() -> Vec<Plant> {
        let mut plants: Vec<_> = (0..MIN_EXECUTION_PATH_FILES)
            .map(|n| {
                file(
                    format!("usr/bin/tool{n}.sh"),
                    "#!/bin/sh\nexec mios \"$@\"\n",
                )
            })
            .collect();
        plants.extend([
            file(TOML, DOCS),
            file(LANE, "\"\"\"Was :11434 before the cutover.\"\"\"\nimport os\n# localhost:11434\nPORT = os.environ['MIOS_PORTS_LLM_LIGHT']\nSIZE = 114340\n"),
            file("usr/lib/mios/agent-pipe/test_mios_lane.py", "URL = 'http://h:11434/v1'\n"),
            file("usr/libexec/mios/Cleanup.ps1", "netsh delete port 3030\n"),
            file("usr/libexec/mios/mios-verb", "curl http://localhost:11434/\n"),
            file("usr/lib/systemd/system/mios-lane.service", "[Unit]\nDescription=was :11434\n[Service]\n# ExecStart=x :3030\nEnvironment=HINTS=${MIOS_PORTS_IGPU:-11436}\nExecStart=/usr/bin/lane 86400\n"),
            file("usr/libexec/mios/notes.sh", "echo 'was :3030'\n# :11434\n"),
        ]);
        plants
    }

    fn retired_rows() -> Vec<Row> {
        let clean = |n: usize| {
            format!("[PASS] execution-path file(s) scanned for 4 retired port(s): {n} subject(s) examined")
        };
        let fail = |finding: String| {
            format!("[FAIL] {finding}\nfix: replace each with its [ports] key, or register a cleanup/fixture file in [docs].retired_code_exemptions")
        };
        let code = |at: &str, port: u32| {
            fail(format!(
                "{at}: retired port {port} in code; read its [ports] successor key instead"
            ))
        };
        let constant = |at: &str, port: u32, shown: &str| {
            fail(format!("{at}: retired port {port} in constant {shown:?}; read its [ports] successor key instead"))
        };
        let unit = |at: &str, port: u32| {
            fail(format!("{at}: retired port {port} in unit directive; write ${{MIOS_PORTS_<KEY>:-N}} with its [ports] successor key instead"))
        };
        let policy = |from: &str, to: &str| file(TOML, DOCS.replace(from, to));
        let empty = DOCS
            .replace("[11434, 3030]", "[]")
            .replace("['igpu']", "[]")
            .replace("[11451]", "[]");
        let lane = |port: &str| file("usr/bin/lane.sh", format!("curl http://h:{port}/v1\n"));
        // Python refuses to print an integer this long, so the text is scanned.
        let huge = format!("A = 0x{}\nB = 11434\n", "f".repeat(9000));
        let undecodable = PathBuf::from("usr/bin").join(OsStr::from_bytes(b"lane\xff.sh"));
        vec![
            row("prose, tests, the register and longer numbers", vec![], clean(103)),
            row("a cleanup script off the register", vec![policy("\"usr/libexec/mios/Cleanup.ps1\"", "")], code("usr/libexec/mios/Cleanup.ps1:1", 3030)),
            row("a Python constant below a docstring", vec![file(LANE, "def lane():\n    \"\"\"Docstring :11434.\"\"\"\n    return 'http://127.0.0.1:11434/v1'\n")], constant(&format!("{LANE}:3"), 11434, "http://127.0.0.1:11434/v1")),
            row("class and async docstrings", vec![file(LANE, "class A:\n    ':11434'\nasync def b():\n    ':11434'\n")], clean(103)),
            row("Python that does not parse", vec![file(LANE, "def broken(:\n    URL = 'http://h:3030/' # 11434\n")], code(&format!("{LANE}:2"), 3030)),
            row("prose in Python that does not parse", vec![file(LANE, "def broken(:\n# 11434\n''' 11434\n\"\"\" 11434\n")], clean(103)),
            row("a URL in PowerShell", vec![file("usr/libexec/mios/Lan.ps1", "$p = 'http://localhost:3030/' // not a comment\n")], code("usr/libexec/mios/Lan.ps1:1", 3030)),
            row("each prose prefix", vec![file("usr/libexec/mios/Lan.ps1", "# 3030\n// 3030\nWrite-Host 3030\n echo 3030\nhelp 3030\nusage: 3030\n")], clean(104)),
            row("test_ inside a name is not a test", vec![file("usr/libexec/mios/latest_ports.sh", "PORT=11434\n")], code("usr/libexec/mios/latest_ports.sh:1", 11434)),
            row("a shell URL", vec![file("usr/libexec/mios/planted.sh", "URL=http://localhost:3030/v1\n")], code("usr/libexec/mios/planted.sh:1", 3030)),
            row("a socket", vec![file("usr/lib/systemd/system/a.socket", "[Socket]\nListenStream=127.0.0.1:11434\n")], unit("usr/lib/systemd/system/a.socket:2", 11434)),
            row("a drop-in, one port wired and one not", vec![file("usr/lib/systemd/system/a.service.d/10.conf", "Environment=A=${MIOS_PORTS_IGPU:-11436} B=http://h:11436/\n")], unit("usr/lib/systemd/system/a.service.d/10.conf:1", 11436)),
            row("a lane port", vec![lane("11436")], code("usr/bin/lane.sh:1", 11436)),
            row("a port with no [ports] home", vec![file("usr/libexec/mios/extra.py", "PORT = 11451\n")], constant("usr/libexec/mios/extra.py:1", 11451, "11451")),
            // A lone surrogate is legal in a Python string but not in JSON.
            row("a lone surrogate", vec![file("usr/libexec/mios/surrogate.py", "R = '[\\ud800-\\udfff]{1,3}'\nB = '\\ud800 11434'\n")], constant("usr/libexec/mios/surrogate.py:2", 11434, "? 11434")),
            row("an unprintable integer", vec![file("usr/libexec/mios/huge.py", huge)], code("usr/libexec/mios/huge.py:2", 11434)),
            row("a lone CR and an invalid byte", vec![file("usr/libexec/mios/venv/cr.sh", b"# note\rPORT=114\xff34\n")], code("usr/libexec/mios/venv/cr.sh:2", 11434)),
            row("longer numbers", vec![file("usr/bin/a.sh", "A=114340 B=211434\n")], clean(104)),
            row("a longer number before the port", vec![file("usr/bin/a.sh", "A=211434 B=11434\n")], code("usr/bin/a.sh:1", 11434)),
            row("vendored code", vec![file("usr/bin/vendored/x.sh", "PORT=11434\n")], clean(103)),
            row("a number no lane uses", vec![lane("12999")], clean(104)),
            row("the lane moved there", vec![lane("12999"), policy("igpu = 11436", "igpu = 12999")], code("usr/bin/lane.sh:1", 12999)),
            row("the lane moved away", vec![lane("11436"), policy("igpu = 11436", "igpu = 12999")], clean(104)),
            row("a lane [ports] lacks", vec![policy("['igpu']", "['no_such_lane']")], "[FAIL] SSOT docs.bare_port_lane_keys names no_such_lane, which [ports] does not declare"),
            row("no lane list", vec![policy("bare_port_lane_keys", "other")], "[FAIL] SSOT docs.bare_port_lane_keys is missing"),
            row("no extra list", vec![policy("bare_port_extra_banned", "other")], "[FAIL] SSOT docs.bare_port_extra_banned is missing"),
            row("a retired port that is not a number", vec![policy("[11434, 3030]", "['x']")], "[FAIL] SSOT docs.retired_ports holds a non-port entry"),
            row("an empty ban", vec![file(TOML, empty)], "[FAIL] SSOT names no retired or lane port, so none can be detected"),
            row("no interpreter named", vec![policy("'python3'", "''")], "[FAIL] Invalid SSOT drift.lint.python"),
            row("no SSOT", vec![gone(TOML)], format!("[FAIL] {TOML}: *")),
            row("an execution path is gone", vec![gone("usr/bin")], "[FAIL] usr/bin: execution-path root is absent, so nothing there was scanned"),
            row("too few files", vec![dir("usr/bin")], "[FAIL] only 3 execution-path file(s) under usr/lib/mios/agent-pipe, usr/libexec/mios, usr/bin, usr/lib/systemd/system -- the corpus is wrong, so an empty result is not a pass"),
            row("a link to an installed path", vec![link("usr/bin/dangling.sh", "/nonexistent/lane.sh")], clean(103)),
            row("a link to a source elsewhere", vec![file("usr/share/lane", "PORT=11434\n"), link("usr/bin/linked.sh", "../share/lane")], code("usr/bin/linked.sh:1", 11434)),
            row("a name that is not UTF-8", vec![file(undecodable, "PORT=11434\n")], "[FAIL] usr/bin/*: name is not UTF-8, so it was not scanned"),
        ]
    }

    #[test]
    fn port_checks_report_exactly_the_planted_literals() {
        let quadlets = vec![
            file(TOML, PORTS),
            file(UNIT, CLEAN),
            file(
                "usr/share/containers/systemd/mios-forge.image",
                "Image=x:8400\n",
            ),
        ];
        assert_rows(vec![
            (&ContainerPortsCheck, quadlets, quadlet_rows()),
            (&BarePortLiteralsCheck, corpus(), retired_rows()),
        ]);
        // The shipped policy bans the port of the internal GPU's lane too.
        let checkout = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let shipped: toml::Value = toml::from_str(&audit::read(&checkout, TOML).unwrap()).unwrap();
        let lanes = audit::strings(&shipped, "docs.bare_port_lane_keys").unwrap();
        assert!(lanes.iter().any(|lane| lane == "igpu"), "{lanes:?}");
    }
}
