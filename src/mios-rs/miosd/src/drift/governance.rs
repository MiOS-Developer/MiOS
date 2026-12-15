// AI-hint: Governance and language policy checks for miosd drift runner.
// AI-related: usr/share/mios/mios.toml [laws.target_languages]

use super::audit::{self, files, finish, read, ssot, strings};
use super::{Check, DriftCtx, Verdict};

pub struct TargetLanguagesCheck;
impl Check for TargetLanguagesCheck {
    fn id(&self) -> &'static str {
        "check_target_languages"
    }
    fn describe(&self) -> &'static str {
        "Assert codebase strictly adheres to Law 14 target language domain mapping"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict((|| {
            let policy = ssot(ctx)?;
            let allowed = strings(&policy, "laws.target_languages.grandfathered_cs")?;
            let domains = language_domains(&policy)?;
            let mut paths = audit::tracked(ctx)?;
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&ctx.root)
                .args(["ls-files", "--others", "--exclude-standard", "-z"])
                .output()
                .map_err(|e| e.to_string())?;
            if !output.status.success() {
                return Err(format!(
                    "git untracked census {}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            paths.extend(
                String::from_utf8(output.stdout)
                    .map_err(|e| e.to_string())?
                    .split('\0')
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            );
            let mut errors: Vec<String> = paths
                .iter()
                .filter(|p| {
                    !p.starts_with("tools/mios-portal-app/")
                        && ([".bat", ".cmd", ".go", ".cpp", ".cxx", ".cc"]
                            .iter()
                            .any(|ext| p.ends_with(ext) && !in_domain(&domains, p, ext))
                            || (p.ends_with(".cs") && !allowed.contains(p)))
                })
                .map(|p| {
                    format!("{p}: non-target language outside the grandfather roster and every [laws.target_languages.domains] glob")
                })
                .collect();
            for p in &paths {
                if p.starts_with("src/mios-portal/") {
                    let ext = p.rsplit('.').next();
                    let is_allowed = matches!(ext, Some("patch" | "js" | "css" | "ftl" | "json" | "cfg" | "mozconfig"))
                        || p.ends_with("/mozconfig");
                    if !is_allowed {
                        errors.push(format!("{p}: not an allowed file type in product tree (patch/js/css/ftl only)"));
                    }
                }
            }
            finish(paths.len(), errors, "Law 14 language audit")
        })())
    }
}

/// One `[laws.target_languages.domains.<name>]` rule: the source extensions of
/// its allowed language and the repo-relative globs it covers.
struct LanguageDomain {
    extensions: Vec<String>,
    globs: Vec<String>,
}

fn language_domains(policy: &toml::Value) -> Result<Vec<LanguageDomain>, String> {
    let Some(table) = policy
        .get("laws")
        .and_then(|v| v.get("target_languages"))
        .and_then(|v| v.get("domains"))
    else {
        return Ok(Vec::new());
    };
    let table = table
        .as_table()
        .ok_or("SSOT laws.target_languages.domains must be a table")?;
    table
        .iter()
        .map(|(name, rule)| {
            let key = format!("laws.target_languages.domains.{name}");
            if rule.get("language").and_then(toml::Value::as_str).is_none() {
                return Err(format!(
                    "SSOT {key}.language must name the allowed language"
                ));
            }
            let domain = LanguageDomain {
                extensions: strings(policy, &format!("{key}.extensions"))?,
                globs: strings(policy, &format!("{key}.globs"))?,
            };
            if domain.extensions.is_empty() || domain.globs.is_empty() {
                return Err(format!("SSOT {key} must name extensions and globs"));
            }
            Ok(domain)
        })
        .collect()
}

fn in_domain(domains: &[LanguageDomain], path: &str, ext: &str) -> bool {
    domains.iter().any(|d| {
        d.extensions.iter().any(|e| e == ext) && d.globs.iter().any(|g| glob_match(g, path))
    })
}

/// Shell-pattern match where `*` spans any run of characters including `/`
/// and `?` one character: the semantics of the bash twin's `case` pattern.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

pub struct LintIsFinalCheck;
impl Check for LintIsFinalCheck {
    fn id(&self) -> &'static str {
        "check_lint_is_final"
    }
    fn describe(&self) -> &'static str {
        "Assert lint enforcement is non-bypassable"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict((|| {
            let paths = files(&ctx.root, "")?;
            let label =
                regex::Regex::new(r#"(?i)^LABEL\s+.*containers\.bootc=[\"']?1(?:[\"']|\s|$)"#)
                    .map_err(|e| e.to_string())?;
            let mut count = 0;
            let mut errors = Vec::new();
            for path in paths
                .iter()
                .filter(|p| !p.contains('/') && p.starts_with("Containerfile"))
            {
                let body = read(&ctx.root, path)?;
                let lines: Vec<_> = body
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.starts_with('#'))
                    .collect();
                let bootc = lines.iter().any(|s| label.is_match(s));
                if bootc {
                    count += 1;
                    if lines.last().copied() != Some("RUN bootc container lint") {
                        errors.push(format!(
                            "{path}: final instruction must be RUN bootc container lint"
                        ));
                    }
                } else if lines.iter().any(|s| s.contains("RUN bootc container lint")) {
                    errors.push(format!(
                        "{path}: non-bootc image invokes bootc container lint"
                    ));
                }
            }
            finish(count, errors, "bootc final lint instruction")
        })())
    }
}
