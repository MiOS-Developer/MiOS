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
        if !ctx.root.join(dir).is_dir() {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(root: &Path, path: &str, text: &str) -> Result<(), Box<dyn std::error::Error>> {
        let path = root.join(path);
        fs::create_dir_all(path.parent().ok_or("no parent")?)?;
        fs::write(path, text)?;
        Ok(())
    }

    const PORTS: &str = "[ports]\nstack_id = 0\nforge_http = 8400\npgvector = 8600\npgvector_internal = 5432\nunbound = []\n[ports.categories.forge]\nbase = 8400\n";

    #[test]
    fn quadlet_literals_fail_and_ssot_fallbacks_internal_ports_and_comments_pass(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let ctx = DriftCtx::new(root.into(), false);
        assert!(container_ports(&ctx).is_err_and(|e| e.contains("mios.toml")));
        write(root, "usr/share/mios/mios.toml", PORTS)?;
        assert!(container_ports(&ctx).is_err_and(|e| e.contains("no subjects")));
        let unit = "usr/share/containers/systemd/mios-forge.container";
        let clean = "[Container]\n# PublishPort=8400:8400 is documentation\n; 8600 too\nEnvironment=HTTP_PORT=${MIOS_PORTS_FORGE_HTTP:-8400}\nLabel=url=http://localhost:${MIOS_PORT_FORGE_HTTP:-8400}/\nPublishPort=127.0.0.1:${MIOS_PORTS_PGVECTOR:-8600}:5432\nEnvironment=PORT=5432\nExec=serve --threads 84000\n";
        write(root, unit, clean)?;
        write(
            root,
            "usr/share/containers/systemd/mios-forge.image",
            "Image=x:8400\n",
        )?;
        assert!(container_ports(&ctx)?.contains(": 1 subject"));
        write(root, unit, &format!("{clean}PublishPort=8400:8400\n"))?;
        assert!(container_ports(&ctx).is_err_and(|e| e.contains(&format!(
            "{unit}:9: manual port literal 8400 for [ports].forge_http"
        ))));
        write(root, unit, &format!("{clean}PublishPort=5432\n"))?;
        assert!(container_ports(&ctx).is_err_and(
            |e| e.contains(":9: manual port literal 5432 for [ports].pgvector_internal")
        ));
        write(
            root,
            unit,
            &format!("{clean}Label=x=http://h/#/${{MIOS_PORTS_X:-1}}:8600\n"),
        )?;
        assert!(container_ports(&ctx)
            .is_err_and(|e| e.contains(":9: manual port literal 8600 for [ports].pgvector;")));
        write(root, "usr/share/mios/mios.toml", "[ports]\nstack_id = 0\n")?;
        assert!(container_ports(&ctx).is_err_and(|e| e.contains("no integer port")));
        Ok(())
    }

    const DOCS: &str = "[ports]\nigpu = 11436\n[docs]\nretired_ports = [11434, 3030]\nbare_port_lane_keys = ['igpu']\nbare_port_extra_banned = [11451]\nretired_code_exemptions = [\"usr/libexec/mios/Cleanup.ps1\"]\n[drift.lint]\npython = 'python3'\n";

    fn corpus(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
        write(root, "usr/share/mios/mios.toml", DOCS)?;
        for index in 0..MIN_EXECUTION_PATH_FILES {
            write(
                root,
                &format!("usr/bin/tool{index}.sh"),
                "#!/bin/sh\nexec mios \"$@\"\n",
            )?;
        }
        write(root, "usr/lib/mios/agent-pipe/mios_lane.py", "\"\"\"Was :11434 before the cutover.\"\"\"\nimport os\n# localhost:11434\nPORT = os.environ['MIOS_PORTS_LLM_LIGHT']\nSIZE = 114340\n")?;
        write(
            root,
            "usr/lib/mios/agent-pipe/test_mios_lane.py",
            "URL = 'http://h:11434/v1'\n",
        )?;
        write(
            root,
            "usr/libexec/mios/Cleanup.ps1",
            "netsh delete port 3030\n",
        )?;
        write(
            root,
            "usr/libexec/mios/mios-verb",
            "curl http://localhost:11434/\n",
        )?;
        write(
            root,
            "usr/lib/systemd/system/mios-lane.service",
            "[Unit]\nDescription=was :11434\n[Service]\n# ExecStart=x :3030\nEnvironment=HINTS=${MIOS_PORTS_IGPU:-11436}\nExecStart=/usr/bin/lane 86400\n",
        )?;
        write(
            root,
            "usr/libexec/mios/notes.sh",
            "echo 'was :3030'\n# :11434\n",
        )?;
        Ok(())
    }

    #[test]
    fn retired_ports_in_code_fail_while_prose_tests_and_register_pass(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let ctx = DriftCtx::new(root.into(), false);
        corpus(root)?;
        let pass = bare_port_literals(&ctx)?;
        assert!(pass.contains("4 retired port(s): 103 subject"), "{pass}");
        write(
            root,
            "usr/share/mios/mios.toml",
            &DOCS.replace("\"usr/libexec/mios/Cleanup.ps1\"", ""),
        )?;
        assert!(bare_port_literals(&ctx).is_err_and(
            |e| e.contains("usr/libexec/mios/Cleanup.ps1:1: retired port 3030 in code")
        ));
        corpus(root)?;
        write(root, "usr/lib/mios/agent-pipe/mios_lane.py", "def lane():\n    \"\"\"Docstring :11434.\"\"\"\n    return 'http://127.0.0.1:11434/v1'\n")?;
        assert!(bare_port_literals(&ctx).is_err_and(|e| e
            .contains("usr/lib/mios/agent-pipe/mios_lane.py:3: retired port 11434 in constant")));
        write(
            root,
            "usr/lib/mios/agent-pipe/mios_lane.py",
            "def broken(:\n    URL = 'http://h:3030/' # 11434\n",
        )?;
        let parse_fallback = bare_port_literals(&ctx).err().unwrap_or_default();
        assert!(
            parse_fallback.contains("mios_lane.py:2: retired port 3030 in code")
                && !parse_fallback.contains("11434"),
            "{parse_fallback}"
        );
        corpus(root)?;
        write(
            root,
            "usr/libexec/mios/Lan.ps1",
            "$p = 'http://localhost:3030/' // not a comment\n",
        )?;
        assert!(bare_port_literals(&ctx)
            .is_err_and(|e| e.contains("usr/libexec/mios/Lan.ps1:1: retired port 3030 in code")));
        fs::remove_file(root.join("usr/libexec/mios/Lan.ps1"))?;
        write(root, "usr/libexec/mios/latest_ports.sh", "PORT=11434\n")?;
        assert!(bare_port_literals(&ctx)
            .is_err_and(|e| e.contains("latest_ports.sh:1: retired port 11434")));
        fs::remove_file(root.join("usr/libexec/mios/latest_ports.sh"))?;
        fs::remove_dir_all(root.join("usr/bin"))?;
        assert!(bare_port_literals(&ctx)
            .is_err_and(|e| e.contains("usr/bin: execution-path root is absent")));
        fs::create_dir_all(root.join("usr/bin"))?;
        assert!(
            bare_port_literals(&ctx).is_err_and(|e| e.contains("only 3 execution-path file(s)"))
        );
        Ok(())
    }

    /// One planted file per case; each must be the only finding.
    fn planted(path: &str, text: &[u8]) -> Result<String, Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        corpus(root)?;
        write(root, path, "")?;
        fs::write(root.join(path), text)?;
        Ok(bare_port_literals(&DriftCtx::new(root.into(), false))
            .err()
            .unwrap_or_default())
    }

    #[test]
    fn units_lane_ports_and_odd_encodings_are_scanned() -> Result<(), Box<dyn std::error::Error>> {
        // Python refuses to print an integer this long, so the text is scanned.
        let huge = format!("A = 0x{}\nB = 11434\n", "f".repeat(9000)).into_bytes();
        for (path, text, finding) in [
            (
                "usr/lib/systemd/system/a.socket",
                &b"[Socket]\nListenStream=127.0.0.1:11434\n"[..],
                "a.socket:2: retired port 11434 in unit directive",
            ),
            (
                "usr/lib/systemd/system/a.service.d/10.conf",
                b"Environment=A=${MIOS_PORTS_IGPU:-11436} B=http://h:11436/\n",
                "10.conf:1: retired port 11436 in unit directive",
            ),
            (
                "usr/libexec/mios/lane.sh",
                b"curl http://h:11436/v1\n",
                "lane.sh:1: retired port 11436 in code",
            ),
            (
                "usr/libexec/mios/extra.py",
                b"PORT = 11451\n",
                "extra.py:1: retired port 11451 in constant",
            ),
            // A lone surrogate is legal in a Python string but not in JSON.
            (
                "usr/libexec/mios/surrogate.py",
                b"R = '[\\ud800-\\udfff]{1,3}'\nB = '\\ud800 11434'\n",
                "surrogate.py:2: retired port 11434 in constant",
            ),
            (
                "usr/libexec/mios/huge.py",
                &huge,
                "huge.py:2: retired port 11434 in code",
            ),
            (
                "usr/libexec/mios/venv/cr.sh",
                b"# note\rPORT=114\xff34\n",
                "cr.sh:2: retired port 11434 in code",
            ),
        ] {
            let errors = planted(path, text)?;
            assert!(errors.contains(finding), "{path}: {errors}");
            assert_eq!(errors.lines().count(), 2, "{errors}");
        }
        assert_eq!(planted("usr/bin/vendored/x.sh", b"PORT=11434\n")?, "");
        Ok(())
    }

    #[test]
    fn the_ban_follows_the_lane_and_a_broken_registry_fails(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let ctx = DriftCtx::new(root.into(), false);
        corpus(root)?;
        write(root, "usr/bin/lane.sh", "curl http://h:12999/v1\n")?;
        assert!(bare_port_literals(&ctx).is_ok());
        let toml = "usr/share/mios/mios.toml";
        write(root, toml, &DOCS.replace("igpu = 11436", "igpu = 12999"))?;
        assert!(bare_port_literals(&ctx)
            .is_err_and(|e| e.contains("usr/bin/lane.sh:1: retired port 12999")));
        for (from, to, finding) in [
            ("['igpu']", "['no_such_lane']", "names no_such_lane"),
            (
                "bare_port_lane_keys",
                "other",
                "bare_port_lane_keys is missing",
            ),
            (
                "bare_port_extra_banned",
                "other",
                "bare_port_extra_banned is missing",
            ),
            ("[11434, 3030]", "['x']", "retired_ports holds a non-port"),
        ] {
            write(root, toml, &DOCS.replace(from, to))?;
            let error = bare_port_literals(&ctx).err().unwrap_or_default();
            assert!(error.contains(finding), "{error}");
        }
        let empty = DOCS
            .replace("[11434, 3030]", "[]")
            .replace("['igpu']", "[]")
            .replace("[11451]", "[]");
        write(root, toml, &empty)?;
        assert!(bare_port_literals(&ctx).is_err_and(|e| e.contains("names no retired")));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn linked_sources_are_scanned() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let ctx = DriftCtx::new(root.into(), false);
        corpus(root)?;
        write(root, "usr/share/lane", "PORT=11434\n")?;
        symlink("/nonexistent/lane.sh", root.join("usr/bin/dangling.sh"))?;
        assert!(bare_port_literals(&ctx).is_ok());
        symlink("../share/lane", root.join("usr/bin/linked.sh"))?;
        assert!(bare_port_literals(&ctx)
            .is_err_and(|e| e.contains("usr/bin/linked.sh:1: retired port 11434")));

        write(root, "usr/share/mios/mios.toml", PORTS)?;
        write(root, "usr/share/forge", "PublishPort=8400:80\n\u{e9}\n")?;
        let units = root.join("etc/containers/systemd");
        fs::create_dir_all(&units)?;
        symlink("../../../usr/share/forge", units.join("forge.container"))?;
        symlink("/nonexistent", units.join("gone.container"))?;
        fs::write(units.join("latin.container"), b"# \xe9\nPublishPort=8600\n")?;
        fs::write(units.join("joiner.container"), "PublishPort=8600\u{200d}\n")?;
        let errors = container_ports(&ctx).err().unwrap_or_default();
        for finding in [
            "forge.container:1: manual port literal 8400",
            "gone.container: unreadable",
            "latin.container:2: manual port literal 8600",
            "joiner.container:1: manual port literal 8600",
        ] {
            assert!(errors.contains(finding), "{finding}: {errors}");
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_source_with_an_undecodable_name_fails() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::ffi::OsStrExt;
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        corpus(root)?;
        let name = std::ffi::OsStr::from_bytes(b"lane\xff.sh");
        fs::write(root.join("usr/bin").join(name), "PORT=11434\n")?;
        assert!(bare_port_literals(&DriftCtx::new(root.into(), false))
            .is_err_and(|e| e.contains("name is not UTF-8")));
        Ok(())
    }

    #[test]
    fn retired_port_match_is_digit_anchored() {
        let retired = vec!["11434".to_owned()];
        assert_eq!(retired_in("http://h:11434/v1", &retired), vec!["11434"]);
        assert!(retired_in("114340 and 211434", &retired).is_empty());
        assert_eq!(retired_in("211434 then 11434", &retired), vec!["11434"]);
    }

    /// The registered check, not only the helper: the corpus is a Pass and a
    /// planted retired port in code is a Fail through `Check::run`.
    #[test]
    fn bare_port_literals_check_passes_the_corpus_and_fails_a_planted_retired_port(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        corpus(root)?;
        let ctx = DriftCtx::new(root.into(), false);
        let verdict = BarePortLiteralsCheck.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Pass(ref t) if t.contains("4 retired port(s): 103 subject")),
            "{verdict:?}"
        );
        write(
            root,
            "usr/libexec/mios/planted.sh",
            "URL=http://localhost:3030/v1\n",
        )?;
        let verdict = BarePortLiteralsCheck.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Fail(ref t) if t.contains("usr/libexec/mios/planted.sh:1: retired port 3030")),
            "{verdict:?}"
        );
        Ok(())
    }
}
