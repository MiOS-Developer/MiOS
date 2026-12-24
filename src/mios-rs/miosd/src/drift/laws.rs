// AI-hint: Laws and filesystem layout enforcement checks for miosd drift runner.
// AI-related: automation/98-drift-checks.sh, usr/share/mios/mios.toml, usr/lib/mios/userenv.sh, usr/share/mios/reference/var-closure-baseline.tsv

use super::audit::{self, at, files, finish, ini, read, ssot, strings};
use super::{Check, DriftCtx, Verdict};
use std::collections::{HashMap, HashSet};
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
        // The registry is opened and checked: its existence alone proves nothing.
        let p = ctx.root.join("usr/share/mios/mios.toml");
        let text = match fs::read_to_string(&p) {
            Ok(t) => t,
            Err(e) => return Verdict::Fail(format!("mios.toml unreadable: {}", e)),
        };
        let parsed: toml::Value = match text.parse() {
            Ok(v) => v,
            Err(e) => return Verdict::Fail(format!("mios.toml did not parse: {}", e)),
        };
        let laws = parsed
            .get("laws")
            .and_then(|l| l.get("laws"))
            .and_then(|v| v.as_array());
        // An absent or empty registry is not "no violations"; it is the law
        // list having vanished.
        let laws = match laws {
            Some(a) if !a.is_empty() => a,
            _ => return Verdict::Fail("[laws].laws is absent or empty".to_string()),
        };

        let mut bad: Vec<String> = Vec::new();
        let mut seen_slugs: HashSet<String> = HashSet::new();
        let mut file_cache: HashMap<String, Option<String>> = HashMap::new();

        for (i, law) in laws.iter().enumerate() {
            let id = law.get("id").and_then(|v| v.as_integer());
            let slug = law.get("slug").and_then(|v| v.as_str()).unwrap_or("");
            let applies = law.get("applies_to").and_then(|v| v.as_str()).unwrap_or("");
            let enforced = law
                .get("enforced_by")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let label = if slug.is_empty() {
                format!("law #{}", i + 1)
            } else {
                slug.to_string()
            };

            // Dense 1..N: a gap means a law was dropped and nobody renumbered.
            if id != Some(i as i64 + 1) {
                bad.push(format!(
                    "{}: id is {:?}, expected {} (the registry must be dense 1..N)",
                    label,
                    id,
                    i + 1
                ));
            }
            if slug.is_empty() {
                bad.push(format!("{}: no slug", label));
            } else if !seen_slugs.insert(slug.to_string()) {
                bad.push(format!("{}: duplicate slug", label));
            }
            if !matches!(applies, "bootc" | "wsl" | "both") {
                bad.push(format!(
                    "{}: applies_to is {:?}, not bootc|wsl|both",
                    label, applies
                ));
            }
            if enforced.is_empty() {
                bad.push(format!("{}: no enforced_by -- the law is advisory", label));
                continue;
            }
            // enforced_by is "<file>:<symbol>[,<symbol>...]".
            let Some((file, symbols)) = enforced.split_once(':') else {
                bad.push(format!(
                    "{}: enforced_by {:?} has no <file>:<symbol> form",
                    label, enforced
                ));
                continue;
            };
            // `process:` is a real scheme, not a malformed entry: Law 15's
            // triple-check-before-acting cannot be gated, only followed. It
            // still has to SAY something, which the emptiness test above covers.
            if file == "process" {
                continue;
            }
            let body = file_cache
                .entry(file.to_string())
                .or_insert_with(|| fs::read_to_string(ctx.root.join("automation").join(file)).ok());
            let Some(body) = body else {
                bad.push(format!(
                    "{}: enforcer file automation/{} does not exist",
                    label, file
                ));
                continue;
            };
            for sym in symbols.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if !body.contains(sym) {
                    bad.push(format!(
                        "{}: enforced_by names {} but automation/{} does not contain it",
                        label, sym, file
                    ));
                }
            }
        }

        if bad.is_empty() {
            Verdict::Pass(format!(
                "{} law(s) each resolve to an enforcer that exists",
                laws.len()
            ))
        } else {
            Verdict::Fail(bad.join("; "))
        }
    }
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
            let mut paths = files(&ctx.root, "usr/share/containers/systemd")?;
            if ctx.root.join("etc/containers/systemd").exists() {
                paths.extend(files(&ctx.root, "etc/containers/systemd")?);
            }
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
                    let target = format!("usr/share/containers/systemd/{suffix}");
                    if vendor.contains(&target) {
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
            let mut paths = files(&ctx.root, "automation")?;
            paths.retain(|p| {
                !p[11..].contains('/')
                    && p.ends_with(".sh")
                    && p.as_bytes().get(11).is_some_and(u8::is_ascii_digit)
            });
            for entry in fs::read_dir(&ctx.root).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                if entry.file_type().map_err(|e| e.to_string())?.is_file()
                    && entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("Containerfile")
                {
                    paths.push(entry.file_name().to_string_lossy().into_owned());
                }
            }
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
}

impl ClosureReads {
    fn new() -> Result<Self, String> {
        Ok(Self {
            python: closure_regex(r#"environSPACE*\[SPACE*["']NAME["']SPACE*\]"#)?,
            shell: closure_regex(r"\$(\{?)NAMEEDGE")?,
            supplied: closure_regex(
                r"EDGENAME\+?=|\$\{NAME:?[=-]|\b(?:read|local|declare|readonly|typeset|unset)\b[^\n;|&]*?\bNAMEEDGE",
            )?,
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
            if CLOSURE_EMITTERS.iter().any(|e| path.ends_with(e))
                || !(name == "Justfile"
                    || name == ".env.mios"
                    || CLOSURE_SUFFIXES.iter().any(|s| name.ends_with(s)))
            {
                continue;
            }
            // A dangling link is skipped; a FIFO would block.
            let file = directory.join(name);
            if !fs::metadata(&file).is_ok_and(|m| m.is_file()) {
                continue;
            }
            let Ok(bytes) = fs::read(&file) else {
                continue;
            };
            scanned += 1;
            let text = closure_decode(&bytes);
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
            "{name}: stale closure ledger entry; remove it and lower ceiling in {CLOSURE_LEDGER}"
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

#[cfg(test)]
mod var_closure_tests {
    use super::*;
    use std::path::Path;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn put(root: &Path, path: &str, body: impl AsRef<[u8]>) -> std::io::Result<()> {
        let path = root.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, body)
    }

    /// One fixture per rule, each with the side that IS a reference
    /// and the side that is not. `public_host` toggles the empty-value rule.
    fn fixture(root: &Path, public_host: &str) -> std::io::Result<()> {
        put(
            root,
            "usr/share/mios/mios.toml",
            format!(
                "[laws.projection_registry]\nsurfaces = [\n  {{ output = \"etc/mios/fixture.env\" }},\n  {{ output = \"usr/share/mios/absent.env, etc/mios/second.env\" }},\n]\n\n[identity]\nusername = \"mios\"\n\n[portal]\npublic_host = \"{public_host}\"\n"
            ),
        )?;
        put(
            root,
            "usr/lib/mios/userenv.sh",
            "eval \"$(mios-resolver --emit=shell)\"\nexport MIOS_USERENV_ONLY=\"1\"\n# export MIOS_COMMENTED_EXPORT=1\n",
        )?;
        put(
            root,
            "etc/mios/fixture.env",
            "export MIOS_FROM_ENV=1\nMIOS_SECOND_FROM_ENV = 2\n",
        )?;
        put(root, "etc/mios/second.env", "MIOS_FROM_SECOND_SURFACE=1\n")?;
        put(
            root,
            "automation/rules.sh",
            concat!(
                "x_MIOS_PART=\"${TARGET_ROOT}/var/lib/$MIOS_PART\"\n",
                "export MIOS_AGENT_DEFAULT=\"${MIOS_AGENT_DEFAULT:-hermes}\"\n",
                "echo \"$MIOS_AGENT_DEFAULT ${MIOS_OPTIONAL:-} $MIOS_OPTIONAL\"\n",
                "read -r MIOS_TYPED; echo \"$MIOS_TYPED\"\n",
                "echo \"$MIOS_PG_BIND_ADDR $MIOS_USERENV_ONLY $MIOS_COMMENTED_EXPORT\"\n",
                "echo \"$MIOS_FROM_ENV $MIOS_SECOND_FROM_ENV $MIOS_FROM_SECOND_SURFACE\"\n",
                "echo \"$MIOS_IDENTITY_ANYTHING $MIOS_ROOT $MIOS_PUBLIC_HOST\"\n",
                "echo \"${MIOS_STEM_}$n $MIOS_MIXED_case $MIOS_SOURCED ${MIOS_SOURCED_DEFAULT}\"\n",
                "echo ${MIOS_GUARD-} ${MIOS_WHEN_SET:+y} x$MIOS_GLUED x${MIOS_BRACED} ${MIOS_CUT%/}\n",
                "[[ $MIOS_COMPARED == y ]]\n",
                "curl \"http://example.invalid/$MIOS_AFTER_URL\"\n",
                "echo \"$MIOS_BEFORE_HASH\" # $MIOS_IN_HASH_COMMENT\n",
            ),
        )?;
        put(
            root,
            "automation/lib/common.sh",
            ": \"${MIOS_SOURCED_DEFAULT:=/x}\"\nexport MIOS_SOURCED=1\necho $MIOS_IN_LIBRARY\n",
        )?;
        put(
            root,
            "usr/lib/mios/reads.py",
            concat!(
                "a = os.environ[\"MIOS_PY_HARD\"]\n",
                "b = os.environ [ 'MIOS_PY_COMPARED' ] == 'y'\n",
                "os.environ[\"MIOS_PY_SET\"] = '1'\n",
                "c = os.environ.get(\"MIOS_PY_SOFT\") or os.getenv('MIOS_PY_SOFT')\n",
                "d = '$MIOS_PY_TEXT'  # os.environ[\"MIOS_PY_COMMENT\"]\n",
            ),
        )?;
        put(
            root,
            "automation/tests/deeper/case.sh",
            "echo ${MIOS_NESTED_TESTS_DIR}\n",
        )?;
        for skipped in [
            "tests/top.sh",
            "usr/fixtures/x.sh",
            "automation/test-unit.sh",
            "automation/x-negatives.sh",
            "Get-Any.ps1",
            ".github/workflows/ci.yml",
            "targets/build.sh",
            "vendor/nested/x.sh",
            "docs/design/note.sh",
            "notes/README.md",
            "copy/usr/lib/mios/userenv.sh",
        ] {
            put(root, skipped, "echo $MIOS_OUT_OF_SCOPE\n")?;
        }
        put(
            root,
            "automation/unit_test.py",
            "os.environ['MIOS_IN_TEST']\n",
        )?;
        put(root, "vendor/nested/.git", "gitdir: elsewhere\n")?;
        put(root, "docs/design/_design.md", "design\n")?;
        put(root, "docs/design/deeper/more.sh", "$MIOS_DESIGN_DEEPER\n")?;
        put(root, "docs/_design.md", "design\n")?;
        put(root, "docs/top.sh", "$MIOS_DOCS_TOP\n")?;
        put(root, ".env.mios", "MIOS_DOTENV_SET=$MIOS_DOTENV_SOURCE\n")?;
        put(
            root,
            "automation/cr.sh",
            "a=1\r# $MIOS_CR_COMMENT\rb=$MIOS_AFTER_CR\r",
        )?;
        put(root, "automation/bytes.sh", b"x=$MIOS_SPL\xffIT\n")?;
        Ok(())
    }

    fn expected(public_host: &str) -> Vec<&'static str> {
        let mut names = vec![
            "MIOS_AFTER_CR",
            "MIOS_AFTER_URL",
            "MIOS_BEFORE_HASH",
            "MIOS_BRACED",
            "MIOS_COMMENTED_EXPORT",
            "MIOS_CUT",
            "MIOS_DESIGN_DEEPER",
            "MIOS_DOCS_TOP",
            "MIOS_DOTENV_SOURCE",
            "MIOS_PART",
            "MIOS_PY_COMPARED",
            "MIOS_PY_HARD",
            "MIOS_SPLIT",
        ];
        if public_host.is_empty() {
            names.push("MIOS_PUBLIC_HOST");
        }
        names.sort_unstable();
        names
    }

    fn ledger(root: &Path, names: &[&str], ceiling: &str) -> std::io::Result<()> {
        let rows: String = names.iter().map(|n| format!("{n}\tsample:1\n")).collect();
        put(
            root,
            CLOSURE_LEDGER,
            format!("# header\n#!ceiling {ceiling}\n# name\tsample location\n{rows}"),
        )
    }

    fn found(root: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let ctx = DriftCtx::new(root.into(), false);
        let policy = ssot(&ctx)?;
        let reads = ClosureReads::new()?;
        let emitted = closure_emitted(&ctx, &policy, &reads)?;
        let (missing, _) = closure_referenced(root, &emitted, &policy, &reads)?;
        Ok(missing.into_keys().collect())
    }

    #[test]
    fn closure_set_follows_every_rule() -> TestResult {
        for public_host in ["", "portal.example.invalid"] {
            let temp = tempfile::tempdir()?;
            fixture(temp.path(), public_host)?;
            assert_eq!(
                found(temp.path())?,
                expected(public_host),
                "public_host={public_host:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn closure_scope_comes_from_the_ssot() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join(".claude/target/checkout");
        put(
            &root,
            "usr/share/mios/mios.toml",
            "[identity]\nusername = \"mios\"\n[drift.var_closure]\ntest_dirs = [\"lab\"]\ntest_file_globs = [\"probe-[0-9]?.sh\"]\nskip_file_globs = []\n",
        )?;
        put(&root, "usr/lib/mios/userenv.sh", "export MIOS_SET=1\n")?;
        put(&root, "lab/a.sh", "$MIOS_LAB\n")?;
        put(&root, "tests/a.sh", "$MIOS_TESTS\n")?;
        put(&root, "probe-1x.sh", "$MIOS_PROBE\n")?;
        put(&root, "probe-xx.sh", "$MIOS_NOT_PROBE\n")?;
        put(&root, "a.ps1", "$MIOS_WINDOWS\n")?;
        assert_eq!(found(&root)?, ["MIOS_NOT_PROBE", "MIOS_TESTS"]);
        Ok(())
    }

    /// A linked file is read; a linked directory is
    /// not descended into; a dangling link is skipped.
    #[cfg(unix)]
    #[test]
    fn closure_links_follow_files_not_directories() -> TestResult {
        let temp = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        fixture(temp.path(), "set")?;
        put(outside.path(), "x.sh", "echo $MIOS_THROUGH_DIR_LINK\n")?;
        put(outside.path(), "y.sh", "echo $MIOS_THROUGH_FILE_LINK\n")?;
        std::os::unix::fs::symlink(outside.path(), temp.path().join("linked"))?;
        std::os::unix::fs::symlink(
            outside.path().join("y.sh"),
            temp.path().join("automation/linked.sh"),
        )?;
        std::os::unix::fs::symlink(
            "/nonexistent/zz.sh",
            temp.path().join("automation/dangling.sh"),
        )?;
        let mut want = expected("set");
        want.push("MIOS_THROUGH_FILE_LINK");
        want.sort_unstable();
        assert_eq!(found(temp.path())?, want);
        Ok(())
    }

    #[test]
    fn closure_exact_ledger_passes_and_every_drift_fails() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fixture(root, "")?;
        let want = expected("");
        let count = want.len().to_string();
        let run = || VarClosureCheck.run(&DriftCtx::new(root.into(), false));

        ledger(root, &want, &count)?;
        let verdict = run();
        assert!(
            matches!(verdict, Verdict::Pass(ref m) if m.contains("14 referenced-but-unemitted")),
            "{verdict}"
        );

        ledger(root, &want[1..], &(want.len() - 1).to_string())?;
        assert!(matches!(run(), Verdict::Fail(ref m)
            if m.contains("automation/cr.sh:3: MIOS_AFTER_CR referenced but not emitted")));

        let mut extra = want.clone();
        extra.push("MIOS_GONE");
        ledger(root, &extra, &extra.len().to_string())?;
        assert!(
            matches!(run(), Verdict::Fail(ref m) if m.contains("MIOS_GONE: stale closure ledger entry"))
        );

        ledger(root, &want, "15")?;
        assert!(matches!(run(), Verdict::Fail(ref m)
            if m.contains("holds 14 name row(s) but declares #!ceiling 15") && m.contains("found 14")));

        let mut doubled = want.clone();
        doubled.push(want[0]);
        ledger(root, &doubled, &count)?;
        assert!(matches!(run(), Verdict::Fail(ref m) if m.contains("holds 15 name row(s)")));

        ledger(root, &want, "none")?;
        assert!(matches!(run(), Verdict::Fail(ref m) if m.contains("carries no #!ceiling")));
        Ok(())
    }

    #[test]
    fn closure_fails_closed_without_subjects_or_emitter() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fixture(root, "")?;
        for dir in [
            "automation",
            "docs",
            "notes",
            "tests",
            "targets",
            "vendor",
            "copy",
            ".github",
            "usr/lib/mios/reads.py",
            "usr/fixtures",
        ] {
            let path = root.join(dir);
            if path.is_dir() {
                fs::remove_dir_all(path)?;
            } else {
                fs::remove_file(path)?;
            }
        }
        fs::remove_file(root.join(".env.mios"))?;
        ledger(root, &[], "0")?;
        let run = || VarClosureCheck.run(&DriftCtx::new(root.into(), false));
        let verdict = run();
        assert!(
            matches!(verdict, Verdict::Fail(ref m) if m.contains("no subjects examined")),
            "{verdict}"
        );

        put(root, "automation/ok.sh", "echo $MIOS_IDENTITY_USERNAME\n")?;
        let verdict = run();
        assert!(matches!(verdict, Verdict::Pass(_)), "{verdict}");
        fs::remove_file(root.join("usr/lib/mios/userenv.sh"))?;
        assert!(matches!(run(), Verdict::Fail(ref m) if m.contains("usr/lib/mios/userenv.sh")));
        put(root, "usr/lib/mios/userenv.sh", "export MIOS_SET=1\n")?;
        fs::remove_file(root.join(CLOSURE_LEDGER))?;
        assert!(matches!(run(), Verdict::Fail(ref m) if m.contains("var-closure-baseline.tsv")));
        Ok(())
    }

    #[test]
    fn closure_reads_names_as_env_prints_them() -> TestResult {
        let names = closure_env_names("A=MIOS_NO\nMIOS_B=it's\nMIOS_HIDDEN=1 x\nMIOS_C=\n")?;
        let mut names: Vec<_> = names.into_iter().collect();
        names.sort();
        assert_eq!(names, ["MIOS_B", "MIOS_C", "MIOS_HIDDEN"]);
        // A mixed-case name must not leave the prefix MIOS_X_ behind.
        assert!(closure_env_names("MIOS_X_low=")?.is_empty());
        Ok(())
    }

    #[test]
    fn closure_refuses_a_malformed_projection_registry() -> TestResult {
        let temp = tempfile::tempdir()?;
        fixture(temp.path(), "set")?;
        put(
            temp.path(),
            "usr/share/mios/mios.toml",
            "[laws.projection_registry]\nsurfaces = 3\n",
        )?;
        let error = found(temp.path()).unwrap_err().to_string();
        assert!(error.contains("surfaces must be an array"), "{error}");
        Ok(())
    }

    #[test]
    fn closure_needs_a_userenv_that_loads_the_projection() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let userenv = "usr/lib/mios/userenv.sh";
        fixture(root, "set")?;
        assert!(!found(root)?.contains(&"MIOS_PUBLIC_HOST".to_owned()));
        for broken in [
            "export MIOS_USERENV_ONLY=1\n",
            "export MIOS_USERENV_ONLY=1\neval \"$(mios-resolver --emit=other)\"\n",
            "export MIOS_USERENV_ONLY=1\nif (\neval \"$(mios-resolver --emit=shell)\"\n",
        ] {
            put(root, userenv, broken)?;
            assert!(
                found(root)?.contains(&"MIOS_PUBLIC_HOST".to_owned()),
                "{broken}"
            );
        }
        for silent in ["", "exit 1\n"] {
            put(root, userenv, silent)?;
            let error = found(root).unwrap_err().to_string();
            assert!(error.contains("exported no MIOS_* variable"), "{error}");
        }
        Ok(())
    }

    #[test]
    fn closure_assignment_rule_needs_a_word_boundary() {
        assert!(closure_assigned("export X MIOS_A=1", "MIOS_A"));
        assert!(closure_assigned("MIOS_A =\"${MIOS_A:-d}\"", "MIOS_A"));
        assert!(!closure_assigned("VAR_MIOS_A=1", "MIOS_A"));
        assert!(!closure_assigned("MIOS_AB=1 $MIOS_A", "MIOS_A"));
        assert!(!closure_assigned("x=\"${MIOS_A:-}\"", "MIOS_A"));
    }
}

#[cfg(test)]
mod empty_subject_tests {
    use super::*;
    use std::path::Path;

    fn put(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn passes(check: &dyn Check, root: &Path) -> bool {
        matches!(
            check.run(&DriftCtx::new(root.into(), false)),
            Verdict::Pass(_)
        )
    }

    #[test]
    fn zero_byte_build_scripts_are_not_scanned_subjects() {
        let temp = tempfile::tempdir().unwrap();
        put(temp.path(), "automation/10-a.sh", "");
        put(temp.path(), "Containerfile", "");
        assert!(!passes(&NoMkdirInVarCheck, temp.path()));
        put(temp.path(), "automation/10-a.sh", "echo ok\n");
        assert!(passes(&NoMkdirInVarCheck, temp.path()));
    }

    fn failure(check: &dyn Check, root: &Path) -> String {
        match check.run(&DriftCtx::new(root.into(), false)) {
            Verdict::Fail(message) => message,
            other => other.to_string(),
        }
    }

    #[test]
    fn council_keys_need_a_policy_and_a_consumer_of_our_own() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let toml = "usr/share/mios/mios.toml";
        let policy = "[agent_pipe.council]\ndiversity_gate = false\ndiversity_threshold = 0.9\naggregator_bypass = false\naggregator_bypass_threshold = 0.9\n";
        let pipe = "usr/lib/mios/agent-pipe";
        put(root, toml, policy);
        std::fs::create_dir_all(root.join(pipe)).unwrap();
        std::fs::write(
            root.join(pipe).join("council.py"),
            b"# caf\xe9\nKEYS = ('diversity_gate', 'aggregator_bypass_threshold')\n",
        )
        .unwrap();
        let threshold = "agent_pipe.council.diversity_threshold: missing policy or source consumer";
        assert_eq!(failure(&CouncilGateSSOTCheck, root), threshold);
        for foreign in ["vendored/a.py", "tests/a.py", "nested/deep/a.py"] {
            put(
                root,
                &format!("{pipe}/{foreign}"),
                "'diversity_threshold'\n",
            );
            put(root, &format!("{pipe}/nested/.git"), "gitdir: elsewhere\n");
            assert_eq!(failure(&CouncilGateSSOTCheck, root), threshold, "{foreign}");
        }
        put(root, &format!("{pipe}/b.py"), "'diversity_threshold'\n");
        assert!(passes(&CouncilGateSSOTCheck, root));

        put(root, toml, &policy.replace("diversity_gate = false\n", ""));
        assert_eq!(
            failure(&CouncilGateSSOTCheck, root),
            "agent_pipe.council.diversity_gate: missing policy or source consumer"
        );
        put(root, toml, "[agent_pipe]\nx = 1\n");
        assert_eq!(
            failure(&CouncilGateSSOTCheck, root),
            "SSOT agent_pipe.council is missing"
        );
    }

    #[test]
    fn tracked_etc_files_may_not_shadow_a_vendor_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let git = |args: &[&str]| {
            let done = std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .status()
                .unwrap();
            assert!(done.success());
        };
        git(&["init", "-q"]);
        // Exempt, drop-in and vendor-less paths; one of them is not text.
        for path in ["mios/a.conf", "x.d/a.conf", "a.dropin"] {
            put(root, &format!("etc/{path}"), "");
            put(root, &format!("usr/share/{path}"), "");
        }
        put(root, "etc/alone.bin", "");
        std::fs::write(root.join("etc/alone.bin"), b"\xff\xfe").unwrap();
        git(&["add", "-A"]);
        // Untracked: not ours to judge.
        put(root, "etc/late.conf", "");
        put(root, "usr/lib/late.conf", "");
        let verdict = failure(&UsrOverEtcCheck, root);
        assert!(passes(&UsrOverEtcCheck, root), "{verdict}");

        put(root, "etc/gone.conf", "");
        put(root, "usr/share/gone.conf", "");
        git(&["add", "-A"]);
        // The index decides, also for a file deleted from the worktree.
        std::fs::remove_file(root.join("etc/gone.conf")).unwrap();
        assert_eq!(
            failure(&UsrOverEtcCheck, root),
            "etc/gone.conf shadows usr/share/gone.conf\netc/late.conf shadows usr/lib/late.conf"
        );
    }
}
