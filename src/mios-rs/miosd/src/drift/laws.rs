// AI-hint: Laws and filesystem layout enforcement checks for miosd drift runner.
// AI-related: automation/98-drift-checks.sh, usr/share/mios/mios.toml, usr/lib/mios/userenv.sh, usr/share/mios/reference/var-closure-baseline.tsv

use super::audit::{self, at, files, finish, ini, read, ssot, strings};
use super::{Check, DriftCtx, Verdict};
use std::collections::HashSet;
use std::fs;

pub struct LawEnforcersCheck;
impl Check for LawEnforcersCheck {
    fn id(&self) -> &'static str {
        "check_law_enforcers"
    }
    fn describe(&self) -> &'static str {
        "Assert all laws in mios.toml have valid enforced_by target declarations"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(law_enforcers(ctx))
    }
}

/// The part of a script that can run: whole-comment lines and everything after
/// the first top-level `exit 0` are dropped.
fn live_text(script: &str) -> String {
    script
        .lines()
        .take_while(|line| *line != "exit 0")
        .filter(|line| !line.trim_start().starts_with('#'))
        .flat_map(|line| [line, "\n"])
        .collect()
}

/// The name a line defines as a shell function: `name() {` at column zero.
fn defined_name(line: &str) -> Option<&str> {
    let (name, rest) = line.split_once("()")?;
    let body = rest.trim_start().strip_prefix('{')?;
    let opens = body
        .chars()
        .next()
        .is_none_or(|c| c.is_whitespace() || c == ';');
    let name = name.trim_end();
    (opens && !name.is_empty() && !name.contains(char::is_whitespace)).then_some(name)
}

/// Whether the one top-level main() starts `name` exactly once, bare or through
/// `_run_check`. None when the script has no main().
fn registered_in_main(live: &str, name: &str) -> Option<bool> {
    let (mut mains, mut calls, mut inside, mut closed) = (0, 0, false, false);
    for line in live.lines() {
        let line = line.split('#').next().unwrap_or("").trim_end();
        match line {
            "main() {" => {
                mains += 1;
                inside = true;
            }
            "}" if inside => {
                inside = false;
                closed = true;
            }
            _ if inside => {
                let line = line.trim_start();
                let call = line
                    .strip_prefix("_run_check")
                    .filter(|rest| rest.starts_with(char::is_whitespace))
                    .map_or(line, str::trim_start);
                let ends = |rest: &str| {
                    rest.is_empty() || [";", "||", "&&"].iter().any(|s| rest.starts_with(s))
                };
                if call
                    .strip_prefix(name)
                    .is_some_and(|rest| ends(rest.trim_start()))
                {
                    calls += 1;
                }
            }
            _ => {}
        }
    }
    (mains > 0).then_some(mains == 1 && closed && !inside && calls == 1)
}

/// The registry's rows are dense, unique and scoped, and every enforced_by
/// target is live: a function the drift script defines and its main() starts
/// once, or text the postcheck can run. A comment, or anything after the
/// script's closing `exit 0`, enforces nothing.
fn law_enforcers(ctx: &DriftCtx) -> audit::Audit {
    const DRIFT: &str = "98-drift-checks.sh";
    const POST: &str = "99-postcheck.sh";
    let policy = ssot(ctx)?;
    let laws = at(&policy, "laws.laws")?
        .as_array()
        .filter(|laws| !laws.is_empty())
        .ok_or("SSOT laws.laws is empty or not an array")?;
    let drift = read(&ctx.root, &format!("automation/{DRIFT}"))?;
    let post = read(&ctx.root, &format!("automation/{POST}"))?;
    let gate = live_text(&drift);
    let defined: HashSet<&str> = gate.lines().filter_map(defined_name).collect();
    let live = live_text(&post);
    // A small test tree may have no main(); a full checkout, known by its crate workspace, must.
    let full_tree = ctx.root.join("src/mios-rs/Cargo.toml").is_file();
    let native = super::Registry::new();

    let mut errors = Vec::new();
    let mut seen_slugs = HashSet::new();
    for (index, law) in laws.iter().enumerate() {
        let number = index + 1;
        let text = |key: &str| law.get(key).and_then(toml::Value::as_str).unwrap_or("");
        let (slug, applies, enforced) = (text("slug"), text("applies_to"), text("enforced_by"));
        let label = if slug.is_empty() {
            format!("law #{number}")
        } else {
            slug.to_owned()
        };
        let mut bad = |fault: String| errors.push(format!("{label}: {fault}"));

        // Dense 1..N: a gap means a law was dropped and nobody renumbered.
        let id = law.get("id").and_then(toml::Value::as_integer);
        if id.and_then(|id| usize::try_from(id).ok()) != Some(number) {
            bad(format!(
                "id is {id:?}, expected {number} (the registry must be dense 1..N)"
            ));
        }
        if slug.is_empty() {
            bad("no slug".into());
        } else if !seen_slugs.insert(slug) {
            bad("duplicate slug".into());
        }
        if !matches!(applies, "bootc" | "wsl" | "both") {
            bad(format!("applies_to is {applies:?}, not bootc|wsl|both"));
        }
        if enforced.trim().is_empty() {
            bad("no enforced_by -- the law is advisory".into());
        }
        // "<file>:<symbol>[,<symbol>...]": a symbol without a file is in the last one named.
        let mut file = "";
        for target in enforced.split(',').map(str::trim) {
            let name = match target.split_once(':') {
                Some((named, name)) => {
                    file = named.trim();
                    name.trim()
                }
                None => target,
            };
            match file {
                _ if target.is_empty() => {}
                "" => bad(format!(
                    "enforced_by {target:?} has no <file>:<symbol> form"
                )),
                _ if name.is_empty() => bad(format!("enforced_by {target:?} names no enforcer")),
                // Some laws can only be followed, not gated; that is declared, not assumed.
                "process" => {}
                DRIFT if !defined.contains(name) => bad(format!(
                    "enforced_by names {name} but automation/{DRIFT} does not define it"
                )),
                DRIFT => match registered_in_main(&gate, name) {
                    Some(false) => bad(format!(
                        "enforced_by names {name} but main() of automation/{DRIFT} does not start it exactly once"
                    )),
                    None if full_tree => bad(format!(
                        "enforced_by names {name} but automation/{DRIFT} has no top-level main() to start it"
                    )),
                    _ => {}
                },
                // The postcheck runs a native check through its "<id>:<slug>:" row.
                POST if !live.contains(name)
                    && !(live.contains(&format!("\"{number}:{slug}:"))
                        && native.checks.iter().any(|check| check.id() == name)) =>
                {
                    let alibi = if post.contains(name) {
                        ", only in a comment or after its exit 0"
                    } else {
                        ""
                    };
                    bad(format!(
                        "enforced_by names {name} but automation/{POST} does not run it{alibi}"
                    ));
                }
                POST => {}
                other => bad(format!(
                    "enforcer kind {other:?} cannot be verified; use {DRIFT}, {POST} or process"
                )),
            }
        }
    }
    finish(laws.len(), errors, "laws that name a live enforcer")
}

pub struct QuadletPrivilegeCheck;
impl Check for QuadletPrivilegeCheck {
    fn id(&self) -> &'static str {
        "check_quadlet_privilege"
    }
    fn describe(&self) -> &'static str {
        "Assert root quadlet privilege whitelist matches committed roster"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict((|| {
            let policy = ssot(ctx)?;
            let root = strings(&policy, "security.privileged_quadlets.root")?;
            let exempt = strings(&policy, "security.privileged_quadlets.no_group_delegate")?;
            // Units of another user that carry more than the default; never a pass to run as root.
            let elevated = match at(&policy, "security.privileged_quadlets.elevated") {
                Ok(_) => strings(&policy, "security.privileged_quadlets.elevated")?,
                Err(_) => Vec::new(),
            };
            let mut paths = files(&ctx.root, "usr/share/containers/systemd")?;
            if ctx.root.join("etc/containers/systemd").exists() {
                paths.extend(files(&ctx.root, "etc/containers/systemd")?);
            }
            let privileged_flag = regex::Regex::new(r"(?m)^\s*PodmanArgs=.*--privileged(\s|$)")
                .map_err(|e| e.to_string())?;
            let mut errors = Vec::new();
            let mut count = 0;
            for path in paths.iter().filter(|p| p.ends_with(".container")) {
                count += 1;
                let name = path.rsplit('/').next().unwrap_or(path);
                let body = read(&ctx.root, path)?;
                let user = ini(&body, "Container", "User")
                    .or_else(|| ini(&body, "Service", "User"))
                    .unwrap_or_default();
                let is_root = matches!(user.as_str(), "" | "root" | "0");
                if is_root && !root.iter().any(|s| s == name) {
                    errors.push(format!(
                        "{path}: User={user} runs as root without a roster entry"
                    ));
                }
                let label = ini(&body, "Container", "SecurityLabelDisable");
                let privileged =
                    privileged_flag.is_match(&body) || label.as_deref() == Some("true");
                let listed = root.iter().chain(&elevated).any(|s| s == name);
                if !is_root && privileged && !listed {
                    errors.push(format!(
                        "{path}: --privileged or SecurityLabelDisable=true without a roster entry"
                    ));
                }
                if !exempt.iter().any(|s| s == name) {
                    if !is_root
                        && ini(&body, "Container", "Group")
                            .or_else(|| ini(&body, "Service", "Group"))
                            .filter(|s| !s.is_empty())
                            .is_none()
                    {
                        errors.push(format!("{path}: non-root User requires Group="));
                    }
                    if ini(&body, "Service", "Delegate").as_deref() != Some("yes") {
                        errors.push(format!("{path}: missing Delegate=yes"));
                    }
                }
            }
            finish(count, errors, "Quadlet privilege roster")
        })())
    }
}

pub struct CouncilGateSSOTCheck;
impl Check for CouncilGateSSOTCheck {
    fn id(&self) -> &'static str {
        "check_council_gate_ssot"
    }
    fn describe(&self) -> &'static str {
        "Assert council gate configuration matches SSOT"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict((|| {
            let policy = ssot(ctx)?;
            let council = at(&policy, "agent_pipe.council")?;
            let paths = files(&ctx.root, "usr/lib/mios/agent-pipe")?;
            let mut code = String::new();
            let mut count = 0;
            for path in paths.iter().filter(|p| {
                p.ends_with(".py")
                    && !p.contains("/tests/")
                    && !p.rsplit('/').next().unwrap_or("").starts_with("test_")
                    && !foreign_source(&ctx.root, p)
            }) {
                count += 1;
                let bytes = fs::read(ctx.root.join(path)).map_err(|e| format!("{path}: {e}"))?;
                code.push_str(&closure_decode(&bytes));
                code.push('\n');
            }
            let errors = [
                "diversity_gate",
                "diversity_threshold",
                "aggregator_bypass",
                "aggregator_bypass_threshold",
            ]
            .iter()
            .filter(|key| council.get(**key).is_none() || !code.contains(**key))
            .map(|key| format!("agent_pipe.council.{key}: missing policy or source consumer"))
            .collect();
            finish(count, errors, "council policy consumer audit")
        })())
    }
}

/// A copy of someone else's code under the agent-pipe tree: a vendored or
/// scratch directory, or a nested checkout. A key read only there has no
/// consumer of ours.
fn foreign_source(root: &std::path::Path, path: &str) -> bool {
    const SKIPPED: [&str; 8] = [
        ".agents",
        ".work",
        ".artifacts",
        ".cargo",
        ".rustup",
        ".tmp.driveupload",
        "vendored",
        ".git",
    ];
    std::path::Path::new(path)
        .ancestors()
        .skip(1)
        .take_while(|dir| !dir.ends_with("usr/lib/mios/agent-pipe"))
        .any(|dir| {
            dir.file_name()
                .is_some_and(|name| SKIPPED.iter().any(|skip| name == *skip))
                || root.join(dir).join(".git").exists()
        })
}

pub struct UsrOverEtcCheck;
impl Check for UsrOverEtcCheck {
    fn id(&self) -> &'static str {
        "check_usr_over_etc"
    }
    fn describe(&self) -> &'static str {
        "Assert /usr defaults take precedence over /etc in vendor config"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict((|| {
            let paths = audit::tracked(ctx)?;
            let mut errors = Vec::new();
            for path in paths.iter().filter(|p| p.starts_with("etc/")) {
                if [
                    "etc/containers/",
                    "etc/wsl.conf",
                    "etc/wsl-distribution.conf",
                    "etc/cockpit/",
                    "etc/greenboot/",
                    "etc/mios/",
                    "etc/skel/",
                    "etc/profile.d/",
                ]
                .iter()
                .any(|p| path.starts_with(p))
                    || path.contains(".d/")
                    || path.rsplit('/').next().unwrap_or("").contains(".d")
                {
                    continue;
                }
                for base in ["usr/share", "usr/lib"] {
                    let vendor = format!("{base}/{}", &path[4..]);
                    if ctx.root.join(&vendor).is_file() {
                        errors.push(format!("{path} shadows {vendor}"));
                    }
                }
            }
            finish(paths.len(), errors, "tracked /etc vendor shadow audit")
        })())
    }
}

pub struct EtcDuplicatesCheck;
impl Check for EtcDuplicatesCheck {
    fn id(&self) -> &'static str {
        "check_etc_duplicates"
    }
    fn describe(&self) -> &'static str {
        "Assert no duplicate file declarations in /etc tree"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict((|| {
            let vendor = files(&ctx.root, "usr/share/containers/systemd")?;
            let mut errors = Vec::new();
            if ctx.root.join("etc/containers/systemd").exists() {
                for path in files(&ctx.root, "etc/containers/systemd")? {
                    if ![".container", ".pod", ".network", ".volume"]
                        .iter()
                        .any(|ext| path.ends_with(ext))
                    {
                        continue;
                    }
                    let suffix = path.trim_start_matches("etc/containers/systemd/");
                    // A unit is named by its file, so a subdirectory does not make it another.
                    let name = path.rsplit('/').next().unwrap_or(suffix);
                    if let Some(target) = [suffix, name]
                        .iter()
                        .map(|unit| format!("usr/share/containers/systemd/{unit}"))
                        .find(|target| vendor.contains(target))
                    {
                        errors.push(format!("{path} shadows generated {target}"));
                    }
                }
            }
            finish(vendor.len(), errors, "Quadlet duplicate audit")
        })())
    }
}

pub struct NoMkdirInVarCheck;
impl Check for NoMkdirInVarCheck {
    fn id(&self) -> &'static str {
        "check_no_mkdir_in_var"
    }
    fn describe(&self) -> &'static str {
        "Assert scripts do not invoke explicit mkdir in /var"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict((|| {
            let mut paths = Vec::new();
            for (dir, prefix) in [("automation", "automation/"), ("", "")] {
                let failed = |e: std::io::Error| format!("{prefix}: {e}");
                for entry in fs::read_dir(ctx.root.join(dir)).map_err(failed)? {
                    let entry = entry.map_err(failed)?;
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let step = if dir.is_empty() {
                        name.starts_with("Containerfile")
                    } else {
                        name.ends_with(".sh") && name.starts_with(|c: char| c.is_ascii_digit())
                    };
                    // A link is read through; a dangling one fails below.
                    if step && !entry.path().is_dir() {
                        paths.push(format!("{prefix}{name}"));
                    }
                }
            }
            paths.sort();
            let pattern =
                regex::Regex::new(r#"\bmkdir[^;&|#]*[\s'\"]/var/"#).map_err(|e| e.to_string())?;
            let (mut examined, mut errors) = (0, Vec::new());
            for path in &paths {
                let body = read(&ctx.root, path)?;
                // A zero-byte script has nothing to scan: not a subject.
                if body.is_empty() {
                    continue;
                }
                examined += 1;
                for (line, text) in body.lines().enumerate() {
                    if !text.trim_start().starts_with('#') && pattern.is_match(text) {
                        errors.push(format!(
                            "{path}:{}: imperative /var mkdir; declare tmpfiles instead",
                            line + 1
                        ));
                    }
                }
            }
            finish(examined, errors, "numbered build /var mkdir audit")
        })())
    }
}

/// Every MIOS_* a Linux consumer reads with no default must be a name the SSOT
/// cascade emits. Scope comes from [drift.var_closure]; the ledger is exact.
pub struct VarClosureCheck;
impl Check for VarClosureCheck {
    fn id(&self) -> &'static str {
        "check_var_closure"
    }
    fn describe(&self) -> &'static str {
        "Assert every referenced MIOS_* variable is emitted by the SSOT cascade or on the exact var-closure ledger"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict((|| {
            let policy = ssot(ctx)?;
            let reads = ClosureReads::new()?;
            let emitted = closure_emitted(ctx, &policy, &reads)?;
            let (missing, scanned) = closure_referenced(&ctx.root, &emitted, &policy, &reads)?;
            closure_ratchet(ctx, &missing, scanned)
        })())
    }
}

const CLOSURE_LEDGER: &str = "usr/share/mios/reference/var-closure-baseline.tsv";
const CLOSURE_DIRECTIVES: [&str; 12] = [
    "MIOS_APPLY_CLASS",
    "MIOS_SUBSTRATE",
    "MIOS_ROOT",
    "MIOS_VENDOR_TOML",
    "MIOS_HOST_TOML",
    "MIOS_USER_TOML",
    "MIOS_VENDOR_TOML_D",
    "MIOS_HOST_TOML_D",
    "MIOS_USER_TOML_D",
    "MIOS_CONFIG_DIR",
    "MIOS_TOML_ROOT",
    "MIOS_TOML",
];
// Matched as suffixes of the root-relative path, so a copy of an emitter
// anywhere in the tree is excluded too.
const CLOSURE_EMITTERS: [&str; 13] = [
    "usr/lib/mios/userenv.sh",
    "tools/lib/userenv.sh",
    "usr/libexec/mios/system-sync-env.sh",
    "usr/share/mios/names.generated.txt",
    "usr/share/doc/mios/reference/naming-unification.md",
    "automation/lib/globals.sh",
    "automation/lib/globals.ps1",
    "automation/lib/paths.sh",
    "automation/lib/common.sh",
    "tools/render-globals.py",
    "tools/render-ports.py",
    "usr/share/mios/mios.toml",
    "Justfile",
];
const CLOSURE_SUFFIXES: [&str; 11] = [
    ".container",
    ".service",
    ".timer",
    ".py",
    ".sh",
    ".toml",
    ".ps1",
    ".psm1",
    ".yaml",
    ".yml",
    ".tmpl",
];
// Bash libraries every phase sources: what they default or export for their
// callers is emitted.
const CLOSURE_SOURCED: [&str; 2] = ["automation/lib/paths.sh", "automation/lib/common.sh"];
// Substrings of the root-relative directory path, not path components:
// "/.git" also prunes .github, "/target" also prunes targets/.
const CLOSURE_PRUNE: [&str; 8] = [
    "/.git",
    "/.venv",
    "/node_modules",
    "/target",
    "/.claude",
    "/.agents",
    "/.gemini",
    "/.system_generated",
];

/// `\s` of the scan: White_Space plus the four ASCII separators U+001C..U+001F.
const CLOSURE_SPACE: &str = r"[\s\x1C-\x1F]";
fn closure_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// A variable name ends on an alphanumeric: a trailing `_` is an interpolation
/// stem (MIOS_PORT_$n), never a name.
const CLOSURE_NAME: &str = r"(MIOS_[A-Z0-9_]*[A-Z0-9])";

const CLOSURE_BREAKS: [char; 10] = [
    '\n', '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}',
];

/// Invalid UTF-8 is DROPPED, not replaced, so it cannot split a name the way
/// U+FFFD would; every newline convention reads as '\n'.
fn closure_decode(bytes: &[u8]) -> String {
    let text: String = bytes.utf8_chunks().map(|chunk| chunk.valid()).collect();
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// NAME, SPACE and EDGE spelled out in the closure patterns. EDGE is the ASCII
/// word boundary: beside a name it means "no [A-Za-z0-9_] here".
fn closure_regex(pattern: &str) -> Result<regex::Regex, String> {
    let pattern = pattern
        .replace("NAME", CLOSURE_NAME)
        .replace("SPACE", CLOSURE_SPACE)
        .replace("EDGE", r"(?-u:\b)");
    regex::Regex::new(&pattern).map_err(|e| e.to_string())
}

struct ClosureReads {
    python: regex::Regex,
    shell: regex::Regex,
    supplied: regex::Regex,
    handed: regex::Regex,
}

impl ClosureReads {
    fn new() -> Result<Self, String> {
        Ok(Self {
            python: closure_regex(r#"environSPACE*\[SPACE*["']NAME["']SPACE*\]"#)?,
            shell: closure_regex(r"\$(\{?)NAMEEDGE")?,
            supplied: closure_regex(
                r"EDGENAME\+?=|\$\{NAME:?[=-]|\b(?:read|local|declare|readonly|typeset|unset)\b[^\n;|&]*?\bNAMEEDGE",
            )?,
            handed: closure_regex(r#"\.env\(SPACE*"NAME""#)?,
        })
    }

    /// Names a shell file assigns, defaults or reads in itself.
    fn supplied(&self, text: &str) -> HashSet<String> {
        self.supplied
            .captures_iter(text)
            .filter_map(|found| {
                let name = (1..=3).find_map(|group| found.get(group))?;
                let expansion = found.get(1).is_some() && text[..name.start()].ends_with('$');
                (!expansion).then(|| name.as_str().to_owned())
            })
            .collect()
    }

    /// Names this line reads with no default: environ["X"] in Python (a get()
    /// or getenv() carries one), $X or ${X} elsewhere (${X:-d} carries one).
    fn hard<'a>(&self, code: &'a str, is_python: bool) -> Vec<&'a str> {
        let rule = if is_python { &self.python } else { &self.shell };
        rule.captures_iter(code)
            .filter_map(|found| {
                let whole = found.get(0)?;
                let rest = &code[whole.end()..];
                if is_python {
                    let assigned = rest
                        .trim_start_matches(closure_space)
                        .strip_prefix('=')
                        .is_some_and(|value| !value.is_empty() && !value.starts_with('='));
                    return (!assigned).then_some(found.get(1)?.as_str());
                }
                let joined = code[..whole.start()].ends_with(closure_word);
                let read = (!joined && !rest.starts_with([':', '=', '+', '-']))
                    || (&found[1] == "{" && rest.starts_with('}'));
                read.then_some(found.get(2)?.as_str())
            })
            .collect()
    }
}

fn closure_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// [drift.var_closure]: what is out of scope. An absent or empty list keeps
/// the built-in one.
struct ClosureScope {
    test_dirs: Vec<String>,
    test_files: Vec<Vec<char>>,
    skip_files: Vec<Vec<char>>,
}

impl ClosureScope {
    fn new(policy: &toml::Value) -> Self {
        let list = |key: &str, default: &[&str]| -> Vec<String> {
            match at(policy, &format!("drift.var_closure.{key}"))
                .ok()
                .and_then(toml::Value::as_array)
            {
                Some(found) if !found.is_empty() => found
                    .iter()
                    .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
                    .collect(),
                _ => default.iter().map(|s| (*s).to_owned()).collect(),
            }
        };
        let globs = |key: &str, default: &[&str]| -> Vec<Vec<char>> {
            list(key, default)
                .iter()
                .map(|glob| glob.chars().collect())
                .collect()
        };
        Self {
            test_dirs: list("test_dirs", &["tests", "test", "fixtures"]),
            test_files: globs(
                "test_file_globs",
                &[
                    "test_*.py",
                    "*_test.py",
                    "test-*.sh",
                    "*-negatives.sh",
                    "38-ssot-lint.sh",
                ],
            ),
            skip_files: globs("skip_file_globs", &["*.ps1", "*.psm1"]),
        }
    }

    fn skips(&self, name: &str) -> bool {
        let name: Vec<char> = name.chars().collect();
        self.test_files
            .iter()
            .chain(&self.skip_files)
            .any(|glob| closure_glob(glob, &name))
    }
}

/// Case-sensitive file-name glob: `*`, `?`, `[set]` and `[!set]`.
fn closure_glob(glob: &[char], name: &[char]) -> bool {
    let Some((first, rest)) = glob.split_first() else {
        return name.is_empty();
    };
    if *first == '*' {
        return (0..=name.len()).any(|skip| closure_glob(rest, &name[skip..]));
    }
    let Some((letter, tail)) = name.split_first() else {
        return false;
    };
    if *first == '[' {
        let negated = rest.first() == Some(&'!');
        let set = &rest[usize::from(negated)..];
        // A ']' in first place is a member; an unclosed '[' is itself.
        if let Some(end) = set.iter().skip(1).position(|c| *c == ']') {
            let (mut members, after) = (&set[..=end], &set[end + 2..]);
            let mut hit = false;
            while let Some((low, more)) = members.split_first() {
                members = more;
                let mut high = low;
                if let ['-', top, more @ ..] = members {
                    high = top;
                    members = more;
                }
                hit |= (low..=high).contains(&letter);
            }
            return hit != negated && closure_glob(after, tail);
        }
    }
    (*first == '?' || first == letter) && closure_glob(rest, tail)
}

/// What `. userenv.sh` leaves in the environment when the vendor file is the
/// only tier, never the tree's etc/mios tiers. A key whose value is empty is
/// not exported: declared-but-empty does not close a reference.
fn closure_emitted(
    ctx: &DriftCtx,
    policy: &toml::Value,
    reads: &ClosureReads,
) -> Result<HashSet<String>, String> {
    let mut merged = policy.clone();
    mios_resolver::ports::derive_ports(&mut merged);
    let shell = mios_resolver::emit_shell::emit_shell(
        &merged,
        mios_resolver::stack_offset_of(&merged),
        None,
    );
    let mut emitted = closure_sourced(ctx, &shell)?;
    for key in policy.as_table().ok_or("SSOT is not a table")?.keys() {
        emitted.insert(format!(
            "MIOS_{}_",
            key.to_uppercase().replace(['-', '.'], "_")
        ));
    }
    // A consumer that sources a tracked .env projection gets its names
    // without the resolver cascade.
    let assignment = closure_regex(r"^SPACE*(?:exportSPACE+)?(MIOS_[A-Z0-9_]+)SPACE*=")?;
    let surfaces = match at(policy, "laws.projection_registry.surfaces") {
        Ok(found) => found
            .as_array()
            .ok_or("SSOT laws.projection_registry.surfaces must be an array")?
            .as_slice(),
        Err(_) => &[],
    };
    for surface in surfaces {
        for output in surface
            .get("output")
            .and_then(toml::Value::as_str)
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|output| output.ends_with(".env"))
        {
            if !ctx.root.join(output).is_file() {
                continue;
            }
            let bytes = fs::read(ctx.root.join(output)).map_err(|e| format!("{output}: {e}"))?;
            for line in closure_decode(&bytes).split('\n') {
                if let Some(found) = assignment.captures(line) {
                    emitted.insert(found[1].to_owned());
                }
            }
        }
    }
    for library in CLOSURE_SOURCED {
        if ctx.root.join(library).is_file() {
            let bytes = fs::read(ctx.root.join(library)).map_err(|e| format!("{library}: {e}"))?;
            emitted.extend(reads.supplied(&closure_decode(&bytes)));
        }
    }
    Ok(emitted)
}

/// Sources the tree's userenv.sh in bash and lists the MIOS_* names it exports.
/// Its mios-resolver is a function that hands over `shell`, the projection made
/// in this process, so a userenv.sh that no longer loads it is caught.
fn closure_sourced(ctx: &DriftCtx, shell: &str) -> Result<HashSet<String>, String> {
    use std::io::Write;
    const FILE: &str = "usr/lib/mios/userenv.sh";
    const SOURCE: &str =
        r#"mios-resolver() { [ "$*" = --emit=shell ] && cat; }; . "$0" >/dev/null; env"#;
    read(&ctx.root, FILE)?;
    let root = fs::canonicalize(&ctx.root).map_err(|e| format!("{}: {e}", ctx.root.display()))?;
    let failed = |e: std::io::Error| format!("bash: {FILE}: {e}");
    let mut child = std::process::Command::new("bash")
        .arg("-c")
        .arg(SOURCE)
        .arg(root.join(FILE))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("MIOS_VENDOR_TOML", root.join("usr/share/mios/mios.toml"))
        .envs(["MIOS_HOST_TOML", "MIOS_USER_TOML"].map(|tier| (tier, "/dev/null")))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(failed)?;
    let stdin = child.stdin.take();
    let output = std::thread::scope(|scope| {
        // A file that never asks for the projection closes the pipe early.
        scope.spawn(move || stdin.map(|mut pipe| pipe.write_all(shell.as_bytes())));
        child.wait_with_output()
    })
    .map_err(failed)?;
    let names = closure_env_names(&closure_decode(&output.stdout))?;
    // The tiers set above are not its exports.
    if !output.status.success()
        || names
            .iter()
            .all(|name| CLOSURE_DIRECTIVES.contains(&name.as_str()))
    {
        return Err(format!(
            "{FILE}: sourcing it exported no MIOS_* variable ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(names)
}

/// The names `env` shows: it prints NAME=VALUE raw, so a value line that
/// starts with MIOS_ reads as a variable of its own.
fn closure_env_names(printed: &str) -> Result<HashSet<String>, String> {
    let name = closure_regex("^NAMEEDGE")?;
    Ok(printed
        .split(CLOSURE_BREAKS)
        .filter_map(|line| name.find(line.split('=').next()?))
        .map(|hit| hit.as_str().to_owned())
        .collect())
}

/// The names a native program puts in the environment of a child it starts:
/// `.env("X", ..)` outside the file's own tests.
fn closure_handed(reads: &ClosureReads, text: &str) -> HashSet<String> {
    let code = text.split("\n#[cfg(test)]").next().unwrap_or("");
    let found = reads.handed.captures_iter(code);
    found.map(|name| name[1].to_owned()).collect()
}

/// Walks the tree as it is on disk, untracked files included. Returns each
/// referenced-but-unemitted name with its first location, and the number of
/// files read.
fn closure_referenced(
    root: &std::path::Path,
    emitted: &HashSet<String>,
    policy: &toml::Value,
    reads: &ClosureReads,
) -> Result<(std::collections::BTreeMap<String, String>, usize), String> {
    let scope = ClosureScope::new(policy);
    let prefixes: Vec<&str> = emitted
        .iter()
        .filter(|name| name.ends_with('_'))
        .map(String::as_str)
        .collect();
    let mut missing = std::collections::BTreeMap::new();
    let mut handed = HashSet::new();
    let mut scanned = 0;
    let mut pending = vec![(root.to_path_buf(), String::new())];
    while let Some((directory, relative)) = pending.pop() {
        // Relative, so a checkout that itself lives under .claude/ or target/
        // is still scanned.
        let walked = format!("/{relative}");
        if CLOSURE_PRUNE.iter().any(|p| walked.contains(p)) {
            continue;
        }
        let mut dirs = Vec::new();
        let mut names = Vec::new();
        // An unreadable directory hides every reference under it: a failure.
        for entry in
            fs::read_dir(&directory).map_err(|e| format!("{}: {e}", directory.display()))?
        {
            let entry = entry.map_err(|e| format!("{}: {e}", directory.display()))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            // A linked directory is a directory, but is not descended into.
            if fs::metadata(entry.path()).is_ok_and(|m| m.is_dir()) {
                let link = entry.file_type().is_ok_and(|t| t.is_symlink());
                dirs.push((name, link));
            } else {
                names.push(name);
            }
        }
        dirs.sort();
        names.sort();
        // A .git below the root marks a nested checkout: another repo's source.
        if !relative.is_empty()
            && (dirs.iter().any(|(n, _)| n == ".git") || names.iter().any(|n| n == ".git"))
        {
            continue;
        }
        let join = |name: &str| {
            if relative.is_empty() {
                name.to_owned()
            } else {
                format!("{relative}/{name}")
            }
        };
        for (name, link) in dirs.iter().rev() {
            if !link {
                pending.push((directory.join(name), join(name)));
            }
        }
        // A design doc excludes its own directory's files, not the subdirectories.
        if relative.starts_with("docs/") && names.iter().any(|n| n == "_design.md") {
            continue;
        }
        if relative
            .split('/')
            .any(|part| scope.test_dirs.iter().any(|dir| dir == part))
        {
            continue;
        }
        for name in &names {
            if scope.skips(name) {
                continue;
            }
            let path = join(name);
            let is_rust = name.ends_with(".rs");
            if CLOSURE_EMITTERS.iter().any(|e| path.ends_with(e))
                || !(is_rust
                    || name == "Justfile"
                    || name == ".env.mios"
                    || CLOSURE_SUFFIXES.iter().any(|s| name.ends_with(s)))
            {
                continue;
            }
            // A dangling link has no text and a FIFO would block. Any other
            // unreadable file hides its references: a failure.
            let file = directory.join(name);
            match fs::metadata(&file) {
                Ok(meta) if meta.is_file() => {}
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("{path}: {e}")),
            }
            let bytes = fs::read(&file).map_err(|e| format!("{path}: {e}"))?;
            scanned += 1;
            let text = closure_decode(&bytes);
            if is_rust {
                handed.extend(closure_handed(reads, &text));
                continue;
            }
            let is_python = name.ends_with(".py");
            let own = if is_python {
                HashSet::new()
            } else {
                reads.supplied(&text)
            };
            for (number, line) in text.split(CLOSURE_BREAKS).enumerate() {
                let code = line.split('#').next().unwrap_or("");
                for name in reads.hard(code, is_python) {
                    if CLOSURE_DIRECTIVES.contains(&name)
                        || own.contains(name)
                        || emitted.contains(name)
                        || prefixes.iter().any(|p| name.starts_with(p))
                        || closure_assigned(code, name)
                    {
                        continue;
                    }
                    missing
                        .entry(name.to_owned())
                        .or_insert_with(|| format!("{path}:{}", number + 1));
                }
            }
        }
    }
    missing.retain(|name, _| !handed.contains(name));
    Ok((missing, scanned))
}

/// An assignment ANYWHERE on the line exempts every occurrence on it, so
/// `$MIOS_A == x` reads as one: the test spells `"$MIOS_A" = x`.
fn closure_assigned(code: &str, name: &str) -> bool {
    // Every start offset, overlaps included, as a regex search tries them.
    let mut from = 0;
    while let Some(offset) = code[from..].find(name) {
        let at = from + offset;
        let bounded = code[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !closure_word(c));
        if bounded
            && code[at + name.len()..]
                .trim_start_matches(closure_space)
                .starts_with('=')
        {
            return true;
        }
        // name starts with the one-byte 'M', so at + 1 is a char boundary.
        from = at + 1;
    }
    false
}

/// check_var_closure's verdict: the ledger names exactly the found set and
/// #!ceiling equals both its row count and the found count.
fn closure_ratchet(
    ctx: &DriftCtx,
    missing: &std::collections::BTreeMap<String, String>,
    scanned: usize,
) -> audit::Audit {
    let ledger = read(&ctx.root, CLOSURE_LEDGER)?;
    // sed -n 's/^#!ceiling \([0-9]*\).*/\1/p' | head -1: the FIRST such line
    // decides, and its leading digits are the number.
    let digits: String = ledger
        .lines()
        .find_map(|line| line.strip_prefix("#!ceiling "))
        .unwrap_or("")
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    let ceiling: usize = digits.parse().map_err(|_| {
        format!(
            "{CLOSURE_LEDGER}: carries no #!ceiling <n> -- an unbounded ledger is not a ratchet"
        )
    })?;
    let rows: Vec<&str> = ledger
        .lines()
        .filter(|line| line.starts_with("MIOS_"))
        .map(|line| line.split('\t').next().unwrap_or(line))
        .collect();
    let declared: HashSet<&str> = rows.iter().copied().collect();
    let mut errors = Vec::new();
    for (name, source) in missing {
        if !declared.contains(name.as_str()) {
            errors.push(format!(
                "{source}: {name} referenced but not emitted or on closure ledger -- emit it from the SSOT cascade or stop referencing it"
            ));
        }
    }
    let mut stale: Vec<&&str> = declared
        .iter()
        .filter(|name| !missing.contains_key(**name))
        .collect();
    stale.sort();
    for name in stale {
        errors.push(format!(
            "{name} is no longer found; remove it from {CLOSURE_LEDGER} and lower its ceiling"
        ));
    }
    if rows.len() != ceiling {
        errors.push(format!(
            "{CLOSURE_LEDGER}: holds {} name row(s) but declares #!ceiling {ceiling}",
            rows.len()
        ));
    }
    if missing.len() != ceiling {
        errors.push(format!(
            "var closure exact ratchet: found {} referenced-but-unemitted name(s) against #!ceiling {ceiling}",
            missing.len()
        ));
    }
    finish(scanned, errors, "MIOS_* variable closure").map(|done| {
        format!(
            "{done}; {} referenced-but-unemitted name(s), all on the ledger (ceiling {ceiling})",
            missing.len()
        )
    })
}

/// The one table the law, boot, converge and postcheck tests run on.
#[cfg(all(test, unix))]
pub(super) mod table {
    use super::super::{Check, DriftCtx, Verdict};
    use std::error::Error;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::path::Path;
    use std::process::Command;

    pub const SSOT: &str = "usr/share/mios/mios.toml";

    /// One planted change; later edits see earlier ones.
    #[derive(Clone, Copy)]
    pub enum Edit<'a> {
        Put(&'a str, &'a str),
        Bytes(&'a str, &'a [u8]),
        /// Replaces text that must be there: a plant that changes nothing is an error.
        Sub(&'a str, &'a str, &'a str),
        Gone(&'a str),
        Dir(&'a str),
        /// Link path, then its target as written.
        Link(&'a str, &'a str),
        Mode(&'a str, u32),
        Git(&'a [&'a str]),
    }
    use Edit::*;

    /// Case name, the change planted on the base tree, and the outcome: a
    /// fragment of the pass message, or one fragment per finding line, in order.
    pub type Row<'a> = (&'a str, &'a [Edit<'a>], Result<&'a str, &'a [&'a str]>);

    fn plant(root: &Path, edit: Edit) -> Result<(), Box<dyn Error>> {
        let make = |path: &str| -> Result<std::path::PathBuf, Box<dyn Error>> {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().ok_or("no parent")?)?;
            Ok(path)
        };
        match edit {
            Put(path, body) => std::fs::write(make(path)?, body)?,
            Bytes(path, body) => std::fs::write(make(path)?, body)?,
            Sub(path, from, to) => {
                let text = std::fs::read_to_string(root.join(path))?;
                if !text.contains(from) {
                    return Err(format!("{path} does not hold {from:?}").into());
                }
                std::fs::write(root.join(path), text.replace(from, to))?;
            }
            Gone(path) if root.join(path).is_dir() => std::fs::remove_dir_all(root.join(path))?,
            Gone(path) => std::fs::remove_file(root.join(path))?,
            Dir(path) => std::fs::create_dir_all(root.join(path))?,
            Link(path, target) => symlink(target, make(path)?)?,
            Mode(path, mode) => {
                std::fs::set_permissions(root.join(path), std::fs::Permissions::from_mode(mode))?
            }
            Git(args) => {
                let done = Command::new("git")
                    .arg("-C")
                    .arg(root)
                    .args(args)
                    .output()?;
                if !done.status.success() {
                    return Err(String::from_utf8_lossy(&done.stderr).into());
                }
            }
        }
        Ok(())
    }

    fn judge(check: &dyn Check, base: &[Edit], row: &Row) -> Result<(), Box<dyn Error>> {
        let temp = tempfile::tempdir()?;
        // Under names the scans prune: only the path below the root may count.
        let root = temp.path().join(".claude/target/checkout");
        std::fs::create_dir_all(&root)?;
        for edit in base.iter().chain(row.1) {
            plant(&root, *edit)?;
        }
        let mut ctx = DriftCtx::new(root.clone(), false);
        ctx.tool_dir = Some(root.join("tools"));
        let verdict = check.run(&ctx);
        let met = match (&verdict, row.2) {
            (Verdict::Pass(got), Ok(want)) => got.contains(want),
            (Verdict::Fail(got), Err(want)) => {
                got.lines().count() == want.len()
                    && got
                        .lines()
                        .zip(want)
                        .all(|(line, want)| line.contains(want))
            }
            _ => false,
        };
        if met {
            Ok(())
        } else {
            Err(format!("wanted {:?}, got {verdict}", row.2).into())
        }
    }

    /// Runs every row on its own fresh tree and names each one that failed.
    pub fn run(tables: &[(&dyn Check, &[Edit], &[Row])]) {
        let mut failed = Vec::new();
        for (check, base, rows) in tables {
            for row in *rows {
                if let Err(why) = judge(*check, base, row) {
                    failed.push(format!("{} / {}: {why}", check.id(), row.0));
                }
            }
        }
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::table::{run, Edit::*, SSOT};
    use super::*;

    const GATE: &str = "automation/98-drift-checks.sh";
    const POST: &str = "automation/99-postcheck.sh";
    const UNITS: &str = "usr/share/containers/systemd";
    const PIPE: &str = "usr/lib/mios/agent-pipe/council.py";
    const USERENV: &str = "usr/lib/mios/userenv.sh";
    const PROBE: &str = "automation/x.sh";

    #[test]
    fn every_law_check_names_each_plant() {
        let laws = [
            Put(SSOT, concat!(
                "[laws]\nlaws = [\n",
                "  { id = 1, slug = \"ONE\", applies_to = \"both\", enforced_by = \"98-drift-checks.sh:check_a,check_b\" },\n",
                "  { id = 2, slug = \"TWO\", applies_to = \"wsl\", enforced_by = \"99-postcheck.sh:MARKER\" },\n",
                "  { id = 3, slug = \"THREE\", applies_to = \"bootc\", enforced_by = \"99-postcheck.sh:check_bound_images\" },\n",
                "  { id = 4, slug = \"FOUR\", applies_to = \"both\", enforced_by = \"process:reviewed, by hand\" },\n",
                "]\n",
            )),
            Put(GATE, "check_a() {\n    check_called\n}\ncheck_b () {\n    :\n}\nmain() {\n    _run_check check_a\n    check_b || true # last\n}\n"),
            Put(POST, "if x; then\n    exit 0\nfi\nlog \"MARKER\"\nrun \"3:THREE:coverage\"\n# IN_COMMENT check_bound_images\nexit 0\nAFTER_EXIT\n"),
        ];
        let quadlets = [
            Put(SSOT, "[security.privileged_quadlets]\nroot = [\"r.container\"]\nno_group_delegate = [\"free.container\"]\n"),
            Put("usr/share/containers/systemd/a.container", "[Container]\nUser=9\nGroup=9\n[Service]\nDelegate=yes\n"),
            Put("usr/share/containers/systemd/r.container", "[Service]\nDelegate=yes\n"),
            Put("usr/share/containers/systemd/users/free.container", "[Container]\nUser=9\n"),
        ];
        const ELEVATED: super::table::Edit =
            Sub(SSOT, "no_group", "elevated = [\"a.container\"]\nno_group");
        let policy = "[agent_pipe.council]\ndiversity_gate = false\ndiversity_threshold = 0.9\naggregator_bypass = false\naggregator_bypass_threshold = 0.9\n";
        let council = [
            Put(SSOT, policy),
            Bytes(
                PIPE,
                b"# caf\xe9\nKEYS = ('diversity_gate', 'aggregator_bypass_threshold')\n",
            ),
        ];
        let threshold: &[&str] =
            &["agent_pipe.council.diversity_threshold: missing policy or source consumer"];
        let read_by = |path| Put(path, "'diversity_threshold'\n");
        // Exempt, drop-in and vendor-less paths; one of them is not text.
        let etc = [
            Git(&["init", "-q"]),
            Put("etc/mios/a.conf", ""),
            Put("usr/share/mios/a.conf", ""),
            Put("etc/x.d/a.conf", ""),
            Put("usr/share/x.d/a.conf", ""),
            Put("etc/a.dropin", ""),
            Put("usr/share/a.dropin", ""),
            Bytes("etc/alone.bin", b"\xff\xfe"),
            Git(&["add", "-A"]),
        ];
        let track = Git(&["add", "-A"]);
        let duplicates = [
            Put("usr/share/containers/systemd/a.container", ""),
            Put("usr/share/containers/systemd/a.pod", ""),
            Put("usr/share/containers/systemd/a.network", ""),
            Put("usr/share/containers/systemd/a.volume", ""),
            Put("usr/share/containers/systemd/users/u.container", ""),
        ];
        let steps = [
            Put("automation/10-a.sh", "echo ok\n"),
            Put("Containerfile", ""),
        ];

        run(&[
            (&LawEnforcersCheck, &laws, &[
                ("every kind of live enforcer", &[], Ok("laws that name a live enforcer: 4 subject")),
                ("two files in one list", &[Sub(SSOT, "check_a,check_b", "check_a,99-postcheck.sh:MARKER")], Ok("4 subject")),
                ("undefined gate function", &[Sub(SSOT, ":check_a,", ":check_ghost,")], Err(&["ONE: enforced_by names check_ghost but automation/98-drift-checks.sh does not define it"])),
                ("undefined second enforcer", &[Sub(SSOT, ",check_b", ",check_ghost")], Err(&["ONE: enforced_by names check_ghost but"])),
                ("a call is not a definition", &[Sub(SSOT, "check_a,", "check_called,")], Err(&["ONE: enforced_by names check_called but"])),
                ("an indented definition", &[Sub(GATE, "check_b () {", " check_b () {")], Err(&["ONE: enforced_by names check_b but automation/98-drift-checks.sh does not define it"])),
                ("a definition with no body", &[Sub(GATE, "check_b () {", "check_b () :")], Err(&["does not define it"])),
                ("a definition after exit 0", &[Sub(GATE, "check_b () {", "exit 0\ncheck_b () {")], Err(&["does not define it"])),
                ("main() does not start it", &[Sub(GATE, "    _run_check check_a\n", "")], Err(&["ONE: enforced_by names check_a but main() of automation/98-drift-checks.sh does not start it exactly once"])),
                ("main() starts it in a comment", &[Sub(GATE, "    _run_check check_a", "    # _run_check check_a")], Err(&["does not start it exactly once"])),
                ("main() starts it twice", &[Sub(GATE, "    _run_check check_a\n", "    _run_check check_a\n    check_a\n")], Err(&["does not start it exactly once"])),
                ("main() starts one with a longer name", &[Sub(GATE, "    _run_check check_a", "    _run_check check_a_more")], Err(&["does not start it exactly once"])),
                ("main() that never closes", &[Sub(GATE, "# last\n}\n", "# last\n")], Err(&["check_a but main()", "check_b but main()"])),
                ("no main() in a small tree", &[Put(GATE, "check_a() {\n    :\n}\ncheck_b() {\n    :\n}\n")], Ok("4 subject")),
                ("no main() in a full tree", &[Put(GATE, "check_a() {\n    :\n}\ncheck_b() {\n    :\n}\n"), Put("src/mios-rs/Cargo.toml", "")], Err(&["check_a but automation/98-drift-checks.sh has no top-level main()", "check_b but"])),
                ("marker nowhere", &[Sub(SSOT, "MARKER", "NOWHERE")], Err(&["TWO: enforced_by names NOWHERE but automation/99-postcheck.sh does not run it"])),
                ("marker in a comment", &[Sub(SSOT, "MARKER", "IN_COMMENT")], Err(&["TWO: enforced_by names IN_COMMENT but automation/99-postcheck.sh does not run it, only in a comment or after its exit 0"])),
                ("marker after exit 0", &[Sub(SSOT, "MARKER", "AFTER_EXIT")], Err(&["does not run it, only in a comment or after its exit 0"])),
                ("native check no row dispatches", &[Sub(POST, "3:THREE:", "2:TWO:")], Err(&["THREE: enforced_by names check_bound_images but"])),
                ("dispatched check that is not registered", &[Sub(SSOT, "check_bound_images", "check_ghost")], Err(&["THREE: enforced_by names check_ghost but"])),
                ("unknown enforcer kind", &[Sub(SSOT, "98-drift", "97-drift")], Err(&["ONE: enforcer kind \"97-drift-checks.sh\" cannot be verified", "ONE: enforcer kind \"97-drift-checks.sh\" cannot be verified"])),
                ("no file", &[Sub(SSOT, "99-postcheck.sh:MARKER", "MARKER")], Err(&["TWO: enforced_by \"MARKER\" has no <file>:<symbol> form"])),
                ("no symbol", &[Sub(SSOT, ":MARKER", ":")], Err(&["TWO: enforced_by \"99-postcheck.sh:\" names no enforcer"])),
                ("a process that says nothing", &[Sub(SSOT, "process:reviewed, by hand", "process:")], Err(&["FOUR: enforced_by \"process:\" names no enforcer"])),
                ("no enforced_by", &[Sub(SSOT, "99-postcheck.sh:MARKER", "")], Err(&["TWO: no enforced_by -- the law is advisory"])),
                ("gap in the ids", &[Sub(SSOT, "id = 4", "id = 5")], Err(&["FOUR: id is Some(5), expected 4"])),
                ("duplicate slug", &[Sub(SSOT, "\"FOUR\"", "\"ONE\"")], Err(&["ONE: duplicate slug"])),
                ("no slug", &[Sub(SSOT, "\"FOUR\"", "\"\"")], Err(&["law #4: no slug"])),
                ("unknown applies_to", &[Sub(SSOT, "\"wsl\"", "\"mars\"")], Err(&["TWO: applies_to is \"mars\", not bootc|wsl|both"])),
                ("empty registry", &[Put(SSOT, "[laws]\nlaws = []\n")], Err(&["SSOT laws.laws is empty"])),
                ("no registry", &[Put(SSOT, "[x]\n")], Err(&["SSOT laws.laws is missing"])),
                ("SSOT that is not TOML", &[Put(SSOT, "= 1")], Err(&["mios.toml: TOML parse error", "", "", "", ""])),
                ("no SSOT", &[Gone(SSOT)], Err(&["usr/share/mios/mios.toml: No such file"])),
                ("no gate script", &[Gone(GATE)], Err(&["automation/98-drift-checks.sh: No such file"])),
                ("no postcheck script", &[Gone(POST)], Err(&["automation/99-postcheck.sh: No such file"])),
            ]),
            (&QuadletPrivilegeCheck, &quadlets, &[
                ("listed root, exempt and complete units", &[], Ok("Quadlet privilege roster: 3 subject")),
                ("user and group under [Service]", &[Put("usr/share/containers/systemd/s.container", "[Service]\nUser=9\nGroup=9\nDelegate=yes\n")], Ok("4 subject")),
                ("unlisted User=root in etc", &[Put("etc/containers/systemd/evil.container", "[Container]\nUser=root\n[Service]\nDelegate=yes\n")], Err(&["etc/containers/systemd/evil.container: User=root runs as root without a roster entry"])),
                ("no User=, and Delegate= outside [Service]", &[Put("etc/containers/systemd/evil.container", "[Container]\nImage=x\nDelegate=yes\n")], Err(&["etc/containers/systemd/evil.container: User= runs as root without a roster entry", "evil.container: missing Delegate=yes"])),
                ("User=0 in users/", &[Sub("usr/share/containers/systemd/users/free.container", "User=9", "User=0")], Err(&["users/free.container: User=0 runs as root"])),
                ("empty roster is a policy", &[Sub(SSOT, "\"r.container\"", "")], Err(&["r.container: User= runs as root"])),
                ("no Group=", &[Sub("usr/share/containers/systemd/a.container", "Group=9\n", "")], Err(&["a.container: non-root User requires Group="])),
                ("empty Group=", &[Sub("usr/share/containers/systemd/a.container", "Group=9", "Group=")], Err(&["a.container: non-root User requires Group="])),
                ("Delegate=no", &[Sub("usr/share/containers/systemd/a.container", "=yes", "=no")], Err(&["a.container: missing Delegate=yes"])),
                ("--privileged under another user", &[Sub("usr/share/containers/systemd/a.container", "Group=9\n", "Group=9\nPodmanArgs=--pull=never --privileged\n")], Err(&["a.container: --privileged or SecurityLabelDisable=true without a roster entry"])),
                ("no SELinux label under another user", &[Sub("usr/share/containers/systemd/a.container", "Group=9\n", "Group=9\nSecurityLabelDisable = true\n")], Err(&["a.container: --privileged or SecurityLabelDisable=true without a roster entry"])),
                ("privileged and listed", &[Sub("usr/share/containers/systemd/a.container", "Group=9\n", "Group=9\nPodmanArgs=--privileged\n"), Sub(SSOT, "\"r.container\"", "\"r.container\", \"a.container\"")], Ok("3 subject")),
                ("no SELinux label, listed as elevated", &[Sub("usr/share/containers/systemd/a.container", "Group=9\n", "Group=9\nSecurityLabelDisable=true\n"), ELEVATED], Ok("3 subject")),
                ("no SELinux label, another unit elevated", &[Sub("usr/share/containers/systemd/users/free.container", "User=9\n", "User=9\nSecurityLabelDisable=true\n"), ELEVATED], Err(&["free.container: --privileged or SecurityLabelDisable=true without a roster entry"])),
                ("root, listed only as elevated", &[Sub("usr/share/containers/systemd/a.container", "User=9", "User=0"), ELEVATED], Err(&["a.container: User=0 runs as root without a roster entry"])),
                ("another option and a kept label", &[Sub("usr/share/containers/systemd/a.container", "Group=9\n", "Group=9\nPodmanArgs=--privileged-not\nSecurityLabelDisable=false\n")], Ok("3 subject")),
                ("no roster", &[Put(SSOT, "[security]\n")], Err(&["SSOT security.privileged_quadlets.root is missing"])),
                ("no SSOT", &[Gone(SSOT)], Err(&["mios.toml: No such file"])),
                ("no Quadlets", &[Gone(UNITS), Dir(UNITS)], Err(&["no subjects examined"])),
                ("no Quadlet directory", &[Gone(UNITS)], Err(&["required source directory usr/share/containers/systemd is missing"])),
            ]),
            (&CouncilGateSSOTCheck, &council, &[
                ("a key no source reads", &[], Err(threshold)),
                ("read only in vendored code", &[read_by("usr/lib/mios/agent-pipe/vendored/a.py")], Err(threshold)),
                ("read only in a test directory", &[read_by("usr/lib/mios/agent-pipe/tests/a.py")], Err(threshold)),
                ("read only in a test file", &[read_by("usr/lib/mios/agent-pipe/test_a.py")], Err(threshold)),
                ("read only in a nested checkout", &[read_by("usr/lib/mios/agent-pipe/nested/deep/a.py"), Put("usr/lib/mios/agent-pipe/nested/.git", "gitdir: elsewhere\n")], Err(threshold)),
                ("every key read", &[read_by("usr/lib/mios/agent-pipe/b.py")], Ok("council policy consumer audit: 2 subject")),
                ("key gone from the policy", &[read_by("usr/lib/mios/agent-pipe/b.py"), Sub(SSOT, "diversity_gate = false\n", "")], Err(&["agent_pipe.council.diversity_gate: missing policy or source consumer"])),
                ("key commented out", &[read_by("usr/lib/mios/agent-pipe/b.py"), Sub(SSOT, "diversity_threshold", "# diversity_threshold")], Err(threshold)),
                ("no council table", &[Put(SSOT, "[agent_pipe]\nx = 1\n")], Err(&["SSOT agent_pipe.council is missing"])),
                ("no SSOT", &[Gone(SSOT)], Err(&["mios.toml: No such file"])),
                ("no source", &[Gone(PIPE)], Err(&["no subjects examined"])),
                ("no source directory", &[Gone("usr/lib/mios/agent-pipe")], Err(&["required source directory usr/lib/mios/agent-pipe is missing"])),
            ]),
            (&UsrOverEtcCheck, &etc, &[
                ("exempt, drop-in and vendor-less files", &[], Ok("tracked /etc vendor shadow audit: 7 subject")),
                ("untracked file", &[Put("etc/late.conf", ""), Put("usr/lib/late.conf", "")], Ok("7 subject")),
                ("nothing under etc", &[Git(&["rm", "-rqf", "etc"])], Ok("3 subject")),
                ("shadows of usr/lib and usr/share", &[Put("etc/fontconfig/conf.avail/30.conf", ""), Put("usr/share/fontconfig/conf.avail/30.conf", ""), Put("etc/late.conf", ""), Put("usr/lib/late.conf", ""), track], Err(&["etc/fontconfig/conf.avail/30.conf shadows usr/share/fontconfig/conf.avail/30.conf", "etc/late.conf shadows usr/lib/late.conf"])),
                // The index decides, also for a file deleted from the worktree.
                ("shadow deleted but still tracked", &[Put("etc/gone.conf", ""), Put("usr/share/gone.conf", ""), track, Gone("etc/gone.conf")], Err(&["etc/gone.conf shadows usr/share/gone.conf"])),
                ("nothing tracked", &[Git(&["rm", "-rqf", "."])], Err(&["git ls-files returned no subjects"])),
                ("not a checkout", &[Gone(".git")], Err(&["git ls-files exit status: 128: fatal: not a git repository"])),
            ]),
            (&EtcDuplicatesCheck, &duplicates, &[
                ("no etc units", &[], Ok("Quadlet duplicate audit: 5 subject")),
                ("another unit, and a file that is no unit", &[Put("etc/containers/systemd/b.container", ""), Put("etc/containers/systemd/a.conf", ""), Put("usr/share/containers/systemd/a.conf", "")], Ok("6 subject")),
                ("every shadowing kind", &[Put("etc/containers/systemd/a.container", ""), Put("etc/containers/systemd/a.network", ""), Put("etc/containers/systemd/a.pod", ""), Put("etc/containers/systemd/a.volume", "")], Err(&["etc/containers/systemd/a.container shadows generated usr/share/containers/systemd/a.container", "a.network", "a.pod", "a.volume"])),
                ("same unit from a subdirectory", &[Put("etc/containers/systemd/sub/a.container", "")], Err(&["etc/containers/systemd/sub/a.container shadows generated usr/share/containers/systemd/a.container"])),
                ("same user unit", &[Put("etc/containers/systemd/users/u.container", "")], Err(&["users/u.container shadows generated usr/share/containers/systemd/users/u.container"])),
                ("no generated units", &[Gone(UNITS), Dir(UNITS)], Err(&["no subjects examined"])),
                ("no generated directory", &[Gone(UNITS)], Err(&["required source directory usr/share/containers/systemd is missing"])),
            ]),
            (&NoMkdirInVarCheck, &steps, &[
                // A zero-byte file has nothing to scan, so it is no subject.
                ("clean step", &[], Ok("numbered build /var mkdir audit: 1 subject")),
                ("only zero-byte files", &[Put("automation/10-a.sh", "")], Err(&["no subjects examined"])),
                ("out of scope or not a /var mkdir", &[Put("automation/lib/20-b.sh", "mkdir /var/x\n"), Put("automation/b.sh", "mkdir /var/x\n"), Put("automation/10-a.sh", "  # mkdir /var/x\nmkdir /usr/x; ls /var/x\nmkdir \"${R}/var/x\"\n")], Ok("1 subject")),
                ("plain, quoted and in a Containerfile", &[Put("automation/10-a.sh", "\nmkdir -p /var/log/x\nmkdir -p '/var/a' \"/var/b\"\n"), Put("Containerfile", "RUN mkdir -p /usr/x /var/x\n"), Put("Containerfile.other", "RUN mkdir /var/x\n")], Err(&["Containerfile:1: imperative /var mkdir; declare tmpfiles instead", "Containerfile.other:1:", "automation/10-a.sh:2:", "automation/10-a.sh:3:"])),
                ("through a link", &[Put("lib/y.sh", "mkdir /var/x\n"), Link("automation/20-b.sh", "../lib/y.sh")], Err(&["automation/20-b.sh:1: imperative"])),
                ("dangling link", &[Link("automation/20-b.sh", "gone.sh")], Err(&["automation/20-b.sh: No such file"])),
                ("no automation", &[Gone("automation")], Err(&["automation/: No such file"])),
            ]),
        ]);
    }

    /// The tree the closure rows change: every name it reads is emitted.
    const CLOSED: [super::table::Edit; 7] = [
        Put(SSOT, "[laws.projection_registry]\nsurfaces = [\n  { output = \"etc/mios/fixture.env\" },\n  { output = \"usr/share/mios/absent.env, etc/mios/second.env\" },\n]\n\n[identity]\nusername = \"mios\"\n\n[portal]\npublic_host = \"portal.example.invalid\"\n"),
        Put(USERENV, "eval \"$(mios-resolver --emit=shell)\"\nexport MIOS_USERENV_ONLY=\"1\"\n# export MIOS_COMMENTED_EXPORT=1\n"),
        Put("etc/mios/fixture.env", "export MIOS_FROM_ENV=1\nMIOS_SECOND_FROM_ENV = 2\n"),
        Put("etc/mios/second.env", "MIOS_FROM_SECOND_SURFACE=1\n"),
        Put("automation/lib/common.sh", ": \"${MIOS_SOURCED_DEFAULT:=/x}\"\nexport MIOS_SOURCED=1\necho $MIOS_IN_LIBRARY\n"),
        Put("automation/ok.sh", "echo $MIOS_IDENTITY_USERNAME $MIOS_PUBLIC_HOST\n"),
        Put(CLOSURE_LEDGER, "# header\n#!ceiling 0\n# name\tsample location\n"),
    ];

    #[test]
    fn the_closure_finds_exactly_the_unemitted_names() -> Result<(), Box<dyn std::error::Error>> {
        let out = "echo $MIOS_OUT_OF_SCOPE\n";
        // Each rule with the side that is a reference and the side that is not.
        let rules = [
            Sub(SSOT, "portal.example.invalid", ""),
            Put("automation/ok.sh", concat!(
                "x_MIOS_PART=\"${TARGET_ROOT}/var/lib/$MIOS_PART\"\n",
                "export MIOS_AGENT_DEFAULT=\"${MIOS_AGENT_DEFAULT:-hermes}\"\n",
                "echo \"$MIOS_AGENT_DEFAULT ${MIOS_OPTIONAL:-} $MIOS_OPTIONAL\"\n",
                "read -r MIOS_TYPED; echo \"$MIOS_TYPED\"; : \"${MIOS_SELF:=/x}\"; echo \"$MIOS_SELF\"\n",
                "echo \"$MIOS_PG_BIND_ADDR $MIOS_USERENV_ONLY $MIOS_COMMENTED_EXPORT\"\n",
                "echo \"$MIOS_FROM_ENV $MIOS_SECOND_FROM_ENV $MIOS_FROM_SECOND_SURFACE\"\n",
                "echo \"$MIOS_IDENTITY_ANYTHING $MIOS_ROOT $MIOS_PUBLIC_HOST\"\n",
                "echo \"${MIOS_STEM_}$n $MIOS_MIXED_case $MIOS_DRIVE__x $MIOS_SOURCED ${MIOS_SOURCED_DEFAULT}\"\n",
                "echo ${MIOS_GUARD-} ${MIOS_WHEN_SET:+y} x$MIOS_GLUED x${MIOS_BRACED} ${MIOS_CUT%/}\n",
                "[[ $MIOS_COMPARED == y ]]\n",
                "curl \"http://example.invalid/$MIOS_AFTER_URL\"\n",
                "echo \"$MIOS_BEFORE_HASH\" # $MIOS_IN_HASH_COMMENT\n",
            )),
            Put("usr/lib/mios/reads.py", concat!(
                "a = os.environ[\"MIOS_PY_HARD\"]\n",
                "b = os.environ [ 'MIOS_PY_COMPARED' ] == 'y'\n",
                "os.environ[\"MIOS_PY_SET\"] = '1'\n",
                "c = os.environ.get(\"MIOS_PY_SOFT\") or os.getenv('MIOS_PY_SOFT')\n",
                "d = '$MIOS_PY_TEXT'  # os.environ[\"MIOS_PY_COMMENT\"]\n",
                "e = _cfg_num(T, \"MIOS_PY_READER\", \"head\", 0.5) + os.environ.get(\"MIOS_PY_KNOB\", \"3\")\n",
            )),
            Put("tools/x.sh", "echo \"${MIOS_IN_TOOLS}\"\n"),
            Put("usr/libexec/mios/x.sh", "echo \"${MIOS_IN_LIBEXEC}\"\n"),
            Put("automation/tests/deeper/case.sh", "echo ${MIOS_NESTED_TESTS_DIR}\n"),
            Put("tests/top.sh", out),
            Put("usr/fixtures/x.sh", out),
            Put("automation/test-unit.sh", out),
            Put("automation/x-negatives.sh", out),
            Put("automation/38-ssot-lint.sh", out),
            Put("automation/unit_test.py", "os.environ['MIOS_IN_TEST']\n"),
            Put("usr/lib/mios/test_x.py", "os.environ['MIOS_IN_TEST']\n"),
            Put("Get-Any.ps1", out),
            Put("Any.psm1", out),
            Put(".github/workflows/ci.yml", out),
            Put("targets/build.sh", out),
            Put("notes/README.md", out),
            Put("copy/usr/lib/mios/userenv.sh", out),
            Put("vendor/nested/x.sh", out),
            Put("vendor/nested/.git", "gitdir: elsewhere\n"),
            Put("docs/design/note.sh", out),
            Put("docs/design/_design.md", "design\n"),
            Put("docs/design/deeper/more.sh", "$MIOS_DESIGN_DEEPER\n"),
            Put("docs/_design.md", "design\n"),
            Put("docs/top.sh", "$MIOS_DOCS_TOP\n"),
            Put(".env.mios", "MIOS_DOTENV_SET=$MIOS_DOTENV_SOURCE\n"),
            Put("automation/cr.sh", "a=1\r# $MIOS_CR_COMMENT\rb=$MIOS_AFTER_CR\r"),
            Bytes("automation/bytes.sh", b"x=$MIOS_SPL\xffIT\n"),
        ];
        let probe = Put(PROBE, "echo $MIOS_A\necho $MIOS_B\n");
        let ledger = |text| Put(CLOSURE_LEDGER, text);
        let unloaded: &[&str] = &[
            "automation/ok.sh:1: MIOS_PUBLIC_HOST referenced but not emitted",
            "found 1 referenced-but-unemitted name(s) against #!ceiling 0",
        ];
        let silent: &[&str] = &["usr/lib/mios/userenv.sh: sourcing it exported no MIOS_* variable"];

        run(&[(&VarClosureCheck, &CLOSED, &[
            ("closed tree", &[], Ok("0 referenced-but-unemitted name(s), all on the ledger (ceiling 0)")),
            ("every rule", &rules, Err(&[
                "automation/cr.sh:3: MIOS_AFTER_CR referenced but not emitted or on closure ledger",
                "automation/ok.sh:11: MIOS_AFTER_URL ",
                "automation/ok.sh:12: MIOS_BEFORE_HASH ",
                "automation/ok.sh:9: MIOS_BRACED ",
                "automation/ok.sh:5: MIOS_COMMENTED_EXPORT ",
                "automation/ok.sh:9: MIOS_CUT ",
                "docs/design/deeper/more.sh:1: MIOS_DESIGN_DEEPER ",
                "docs/top.sh:1: MIOS_DOCS_TOP ",
                ".env.mios:1: MIOS_DOTENV_SOURCE ",
                "usr/libexec/mios/x.sh:1: MIOS_IN_LIBEXEC ",
                "tools/x.sh:1: MIOS_IN_TOOLS ",
                "automation/ok.sh:1: MIOS_PART ",
                "automation/ok.sh:7: MIOS_PUBLIC_HOST ",
                "usr/lib/mios/reads.py:2: MIOS_PY_COMPARED ",
                "usr/lib/mios/reads.py:1: MIOS_PY_HARD ",
                "automation/bytes.sh:1: MIOS_SPLIT ",
                "found 16 referenced-but-unemitted name(s) against #!ceiling 0",
            ])),
            ("an SSOT section emits its prefix", &[probe, Sub(SSOT, "[identity]", "[a]\nx = 1\n[b]\nx = 1\n[identity]"), Put(PROBE, "echo $MIOS_A_X $MIOS_B_X\n")], Ok("ceiling 0")),
            ("scope from the SSOT", &[
                Sub(SSOT, "[identity]", "[drift.var_closure]\ntest_dirs = [\"lab\"]\ntest_file_globs = [\"probe-[0-9]?.sh\"]\nskip_file_globs = []\n[identity]"),
                Put("lab/a.sh", "$MIOS_LAB\n"),
                Put("tests/a.sh", "$MIOS_TESTS\n"),
                Put("probe-1x.sh", "$MIOS_PROBE\n"),
                Put("probe-xx.sh", "$MIOS_NOT_PROBE\n"),
                Put("a.ps1", "$MIOS_WINDOWS\n"),
            ], Err(&["probe-xx.sh:1: MIOS_NOT_PROBE ", "tests/a.sh:1: MIOS_TESTS ", "found 2"])),
            ("a native program hands a name to the child it starts", &[
                Put(PROBE, "echo $MIOS_A\necho $MIOS_B\necho $MIOS_C\n"),
                Put("tools/a.rs", "fn main() {\n    run.env(\"MIOS_A\", \"1\").env(\"OTHER\", \"MIOS_B\");\n}\n#[cfg(test)]\nmod tests { fn t() { run.env(\"MIOS_B\", \"1\"); } }\n"),
                Put("tools/tests/b.rs", "fn t() { run.env(\"MIOS_C\", \"1\"); }\n"),
            ], Err(&[": MIOS_B referenced", ": MIOS_C referenced", "found 2"])),
            // A linked file is read, a linked directory is not entered.
            ("links", &[
                Put(".git/x.sh", "echo $MIOS_THROUGH_DIR_LINK\n"),
                Put(".git/y.sh", "echo $MIOS_THROUGH_FILE_LINK\n"),
                Link("linked", ".git"),
                Link("automation/linked.sh", "../.git/y.sh"),
                Link("automation/dangling.sh", "gone/zz.sh"),
            ], Err(&["automation/linked.sh:1: MIOS_THROUGH_FILE_LINK ", "found 1"])),
            ("a link that never ends", &[Link("automation/loop.sh", "loop.sh")], Err(&["automation/loop.sh: "])),
            ("a file that cannot be read", &[Link("automation/mem.sh", "/proc/self/mem")], Err(&["automation/mem.sh: "])),
            ("exact ledger", &[probe, ledger("#!ceiling 2\nMIOS_A\tx:1\nMIOS_B\tx:2\n")], Ok("2 referenced-but-unemitted name(s), all on the ledger (ceiling 2)")),
            ("name dropped from the ledger", &[probe, ledger("#!ceiling 1\nMIOS_B\tx:2\n")], Err(&["automation/x.sh:1: MIOS_A referenced but not emitted", "found 2 referenced-but-unemitted name(s) against #!ceiling 1"])),
            ("stale ledger entry", &[probe, ledger("#!ceiling 3\nMIOS_A\tx:1\nMIOS_B\tx:2\nMIOS_GONE\tx:3\n")], Err(&["MIOS_GONE is no longer found", "found 2"])),
            ("ceiling above the ledger", &[probe, ledger("#!ceiling 3\nMIOS_A\tx:1\nMIOS_B\tx:2\n")], Err(&["holds 2 name row(s) but declares #!ceiling 3", "found 2"])),
            ("doubled ledger entry", &[probe, ledger("#!ceiling 2\nMIOS_A\tx:1\nMIOS_A\tx:1\nMIOS_B\tx:2\n")], Err(&["holds 3 name row(s) but declares #!ceiling 2"])),
            ("ceiling that is no number", &[ledger("#!ceiling none\n")], Err(&["carries no #!ceiling <n>"])),
            ("no ceiling", &[ledger("# header\n")], Err(&["carries no #!ceiling <n>"])),
            ("no ledger", &[Gone(CLOSURE_LEDGER)], Err(&["var-closure-baseline.tsv: No such file"])),
            ("nothing to read", &[Gone("automation/ok.sh")], Err(&["no subjects examined"])),
            ("userenv without the projection", &[Put(USERENV, "export MIOS_USERENV_ONLY=1\n")], Err(unloaded)),
            ("userenv that asks for another emit", &[Put(USERENV, "export MIOS_USERENV_ONLY=1\neval \"$(mios-resolver --emit=other)\"\n")], Err(unloaded)),
            ("userenv with a syntax error", &[Put(USERENV, "export MIOS_USERENV_ONLY=1\nif (\neval \"$(mios-resolver --emit=shell)\"\n")], Err(unloaded)),
            ("empty userenv", &[Put(USERENV, "")], Err(silent)),
            ("userenv that exits", &[Put(USERENV, "exit 1\n")], Err(silent)),
            ("no userenv", &[Gone(USERENV)], Err(&["usr/lib/mios/userenv.sh: No such file"])),
            ("malformed projection registry", &[Put(SSOT, "[laws.projection_registry]\nsurfaces = 3\n")], Err(&["surfaces must be an array"])),
            ("SSOT that is not TOML", &[Put(SSOT, "= 1")], Err(&["mios.toml: TOML parse error", "", "", "", ""])),
            ("no SSOT", &[Gone(SSOT)], Err(&["mios.toml: No such file"])),
        ])]);

        let mut failed = Vec::new();
        // Names as env prints them; a mixed-case one leaves no prefix behind.
        for (printed, want) in [
            (
                "A=MIOS_NO\nMIOS_B=it's\nMIOS_HIDDEN=1 x\nMIOS_C=\n",
                &["MIOS_B", "MIOS_C", "MIOS_HIDDEN"][..],
            ),
            ("MIOS_X_low=", &[]),
        ] {
            let mut names: Vec<_> = closure_env_names(printed)?.into_iter().collect();
            names.sort();
            if names != want {
                failed.push(format!("env {printed:?}: {names:?}"));
            }
        }
        for (code, assigned) in [
            ("export X MIOS_A=1", true),
            ("MIOS_A =\"${MIOS_A:-d}\"", true),
            ("VAR_MIOS_A=1", false),
            ("MIOS_AB=1 $MIOS_A", false),
            ("x=\"${MIOS_A:-}\"", false),
        ] {
            if closure_assigned(code, "MIOS_A") != assigned {
                failed.push(format!("assigned {code:?}: not {assigned}"));
            }
        }
        // The shipped ledger is drained: a new name is emitted, not recorded.
        let checkout = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let shipped = read(&checkout, CLOSURE_LEDGER)?;
        if !shipped.lines().any(|line| line == "#!ceiling 0")
            || shipped.lines().any(|line| line.starts_with("MIOS_"))
        {
            failed.push(format!("{CLOSURE_LEDGER} is not drained"));
        }
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
        Ok(())
    }
}
