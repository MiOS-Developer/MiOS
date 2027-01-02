// AI-hint: Governance and language policy checks for miosd drift runner.
// AI-related: usr/share/mios/mios.toml [laws.target_languages]

use super::audit::{self, finish, read, ssot, strings};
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
            let named = audit::at(&policy, "laws.target_languages.policy")?;
            if named.as_str() != Some("rust-only") {
                return Err(format!(
                    "SSOT laws.target_languages.policy is {named}, but this check enforces only \"rust-only\""
                ));
            }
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
                    [".bat", ".cmd", ".go", ".cpp", ".cxx", ".cc"]
                        .iter()
                        .any(|ext| p.ends_with(ext) && !in_domain(&domains, p, ext))
                        || (p.ends_with(".cs") && !allowed.contains(p))
                })
                .map(|p| {
                    format!("{p}: non-target language outside the grandfather roster and every [laws.target_languages.domains] glob")
                })
                .collect();
            for p in &paths {
                if p.starts_with("src/mios-portal/") {
                    let ext = p.rsplit('.').next();
                    let is_allowed = matches!(
                        ext,
                        Some("patch" | "js" | "css" | "ftl" | "json" | "cfg" | "mozconfig")
                    ) || p.ends_with("/mozconfig");
                    if !is_allowed {
                        errors.push(format!(
                            "{p}: not an allowed file type in product tree (patch/js/css/ftl only)"
                        ));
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

/// The forms of the lint that Law 4 asks for as an image's last instruction. The long one skips
/// only the lints that the image's own SSOT names.
const FINAL_LINT: [&str; 3] = [
    "RUN bootc container lint",
    "RUN bootc container lint --fatal-warnings",
    r#"RUN set -eu; skips="$(/usr/bin/mios-toml-get --from /usr/share/mios/mios.toml --lines 'build.lint.skip?')"; set --; for lint in ${skips}; do set -- "$@" --skip "$lint"; done; bootc container lint --fatal-warnings "$@""#,
];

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
            // Links count: what a build of the linked file does is what this image does.
            let mut paths = Vec::new();
            for entry in std::fs::read_dir(&ctx.root).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("Containerfile") && !entry.path().is_dir() {
                    paths.push(name);
                }
            }
            paths.sort();
            let label =
                regex::Regex::new(r#"(?i)^LABEL\s+.*containers\.bootc=[\"']?1(?:[\"']|\s|$)"#)
                    .map_err(|e| e.to_string())?;
            let mut count = 0;
            let mut errors = Vec::new();
            for path in &paths {
                let body = read(&ctx.root, path)?;
                let lines: Vec<_> = body
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.starts_with('#'))
                    .collect();
                let bootc = lines.iter().any(|s| label.is_match(s));
                if bootc {
                    count += 1;
                    // The last instruction starts after the last line that does not continue.
                    let above = lines.len().saturating_sub(1);
                    let start = lines[..above]
                        .iter()
                        .rposition(|l| !l.ends_with('\\'))
                        .map_or(0, |i| i + 1);
                    let last = lines[start..]
                        .iter()
                        .map(|l| l.trim_end_matches('\\').trim_end())
                        .collect::<Vec<_>>()
                        .join(" ");
                    if !FINAL_LINT.contains(&last.as_str()) {
                        errors.push(format!(
                            "{path}: final instruction must be RUN bootc container lint, with or without --fatal-warnings and the [build.lint].skip names"
                        ));
                    }
                } else if lines.iter().any(|s| s.contains(FINAL_LINT[0])) {
                    errors.push(format!(
                        "{path}: non-bootc image invokes bootc container lint"
                    ));
                }
            }
            finish(count, errors, "bootc final lint instruction")
        })())
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::super::audit::table::{self, Plant::*};
    use super::*;

    const SSOT: &str = "usr/share/mios/mios.toml";
    const POLICY: &str = "[laws.target_languages]
policy = 'rust-only'
grandfathered_cs = ['old/App.cs']
[laws.target_languages.domains.x]
language = 'Go'
extensions = ['.go']
globs = ['src/x/*', 'lib/?.go']
";

    #[test]
    fn each_check_reports_exactly_what_its_tree_deserves() {
        const FOREIGN: &str = ": non-target language outside the grandfather roster";
        const PRODUCT: &str = ": not an allowed file type in product tree";
        let track = Git(".");
        let tree = [
            (SSOT, POLICY),
            ("old/App.cs", ""),
            ("src/main.rs", ""),
            ("a.py", ""),
        ];
        let mut wrong = table::run(
            &TargetLanguagesCheck,
            &tree,
            &[
                ("a grandfathered file and target languages", &[track], Ok("audit: 4 subject(s)")),
                (
                    "every foreign extension, tracked",
                    &[
                        Put("a.bat", ""),
                        Put("b.cmd", ""),
                        Put("c.go", ""),
                        Put("d.cpp", ""),
                        Put("e.cxx", ""),
                        Put("f.cc", ""),
                        Put("g.cs", ""),
                        Git("."),
                    ],
                    Err(&[
                        &format!("a.bat{FOREIGN}"),
                        &format!("b.cmd{FOREIGN}"),
                        &format!("c.go{FOREIGN}"),
                        &format!("d.cpp{FOREIGN}"),
                        &format!("e.cxx{FOREIGN}"),
                        &format!("f.cc{FOREIGN}"),
                        &format!("g.cs{FOREIGN}"),
                    ]),
                ),
                (
                    "an untracked foreign file",
                    &[Git("."), Put("usr/libexec/mios/bogus.cpp", "// c++\n")],
                    Err(&[&format!("usr/libexec/mios/bogus.cpp{FOREIGN}")]),
                ),
                (
                    "no directory is exempt",
                    &[Put("tools/mios-portal-app/main.go", ""), Git(".")],
                    Err(&[&format!("tools/mios-portal-app/main.go{FOREIGN}")]),
                ),
                (
                    "a declared domain admits its language at any depth",
                    &[Put("src/x/main.go", ""), Put("src/x/y/z.go", ""), Put("lib/a.go", ""), Git(".")],
                    Ok("7 subject"),
                ),
                (
                    "a domain admits neither another path nor another language",
                    &[Put("lib/ab.go", ""), Put("src/x/a.cpp", ""), Put("src/y/main.go", ""), Git(".")],
                    Err(&["lib/ab.go: non-", "src/x/a.cpp: non-", "src/y/main.go: non-"]),
                ),
                (
                    "without domains nothing is admitted",
                    &[
                        Put(SSOT, "[laws.target_languages]\npolicy='rust-only'\ngrandfathered_cs=[]\n"),
                        Put("src/x/main.go", ""),
                        Git("."),
                    ],
                    Err(&["old/App.cs: non-", "src/x/main.go: non-"]),
                ),
                (
                    "product files of every allowed type",
                    &[
                        Put("src/mios-portal/a.patch", ""),
                        Put("src/mios-portal/a.js", ""),
                        Put("src/mios-portal/a.css", ""),
                        Put("src/mios-portal/a.ftl", ""),
                        Put("src/mios-portal/a.json", ""),
                        Put("src/mios-portal/a.cfg", ""),
                        Put("src/mios-portal/a.mozconfig", ""),
                        Put("src/mios-portal/mozconfig", ""),
                        Git("."),
                    ],
                    Ok("12 subject"),
                ),
                (
                    "product files of other types",
                    &[Git("."), Put("src/mios-portal/a.cpp", ""), Put("src/mios-portal/b.rs", "")],
                    Err(&[
                        &format!("src/mios-portal/a.cpp{FOREIGN}"),
                        &format!("src/mios-portal/a.cpp{PRODUCT}"),
                        &format!("src/mios-portal/b.rs{PRODUCT}"),
                    ]),
                ),
                ("no repository", &[], Err(&["git ls-files exit status"])),
                ("an empty repository", &[Git("a.py"), Drop(".git/index")], Err(&["git ls-files returned no subjects"])),
                (
                    "another policy",
                    &[Swap(SSOT, "rust-only", "any"), Git(".")],
                    Err(&["laws.target_languages.policy is \"any\", but this check enforces only"]),
                ),
                (
                    "no policy",
                    &[Swap(SSOT, "policy", "note"), Git(".")],
                    Err(&["SSOT laws.target_languages.policy is missing"]),
                ),
                (
                    "no roster",
                    &[Swap(SSOT, "grandfathered_cs", "note"), Git(".")],
                    Err(&["SSOT laws.target_languages.grandfathered_cs is missing"]),
                ),
                (
                    "a domain without a language",
                    &[Swap(SSOT, "language =", "note ="), Git(".")],
                    Err(&["domains.x.language must name the allowed language"]),
                ),
                (
                    "a domain without extensions",
                    &[Swap(SSOT, "['.go']", "[]"), Git(".")],
                    Err(&["domains.x must name extensions and globs"]),
                ),
                (
                    "domains that are no table",
                    &[
                        Put(SSOT, "[laws.target_languages]\npolicy='rust-only'\ngrandfathered_cs=[]\ndomains=1\n"),
                        Git("."),
                    ],
                    Err(&["SSOT laws.target_languages.domains must be a table"]),
                ),
            ],
        );
        const LAST: &str = "Containerfile: final instruction must be RUN bootc container lint, with or without --fatal-warnings and the [build.lint].skip names";
        const SKIPS: &str = "RUN set -eu; \\\n    skips=\"$(/usr/bin/mios-toml-get --from /usr/share/mios/mios.toml --lines 'build.lint.skip?')\"; \\\n    set --; for lint in ${skips}; do set -- \"$@\" --skip \"$lint\"; done; \\\n    bootc container lint --fatal-warnings \"$@\"";
        const PLAIN: &str = "RUN bootc container lint";
        let hidden = SKIPS.replace("-eu", "-u");
        let tree = [(
            "Containerfile",
            "FROM x\nLABEL containers.bootc=1\nRUN bootc container lint\n",
        )];
        wrong.extend(table::run(
            &LintIsFinalCheck,
            &tree,
            &[
                ("lint comes last", &[], Ok("instruction: 1 subject(s)")),
                (
                    "only comments and blank lines follow, with CRLF",
                    &[Swap("Containerfile", "lint\n", "lint\r\n\r\n  # end\r\n")],
                    Ok("1 subject"),
                ),
                (
                    "lint comes last and warnings are fatal",
                    &[Swap("Containerfile", "lint\n", "lint --fatal-warnings\n")],
                    Ok("1 subject"),
                ),
                (
                    "lint that skips what the SSOT names",
                    &[Swap("Containerfile", PLAIN, SKIPS)],
                    Ok("1 subject"),
                ),
                (
                    "a lint that skips, without set -e",
                    &[Swap("Containerfile", PLAIN, &hidden)],
                    Err(&[LAST]),
                ),
                (
                    "an instruction after a lint that skips",
                    &[
                        Swap("Containerfile", PLAIN, SKIPS),
                        Add("Containerfile", "RUN rm -rf /x\n"),
                    ],
                    Err(&[LAST]),
                ),
                (
                    "lint with another flag",
                    &[Swap("Containerfile", "lint\n", "lint --skip var-log\n")],
                    Err(&[LAST]),
                ),
                (
                    "lint with a flag after the known one",
                    &[Swap(
                        "Containerfile",
                        "lint\n",
                        "lint --fatal-warnings --skip var-log\n",
                    )],
                    Err(&[LAST]),
                ),
                (
                    "lint whose failure is swallowed",
                    &[Swap(
                        "Containerfile",
                        "lint\n",
                        "lint --fatal-warnings || true\n",
                    )],
                    Err(&[LAST]),
                ),
                (
                    "lint that is only an argument of the line above",
                    &[Swap("Containerfile", "RUN bootc", "RUN echo \\\nRUN bootc")],
                    Err(&[LAST]),
                ),
                (
                    "no lint",
                    &[Swap("Containerfile", "RUN bootc container lint\n", "")],
                    Err(&[LAST]),
                ),
                (
                    "an instruction after lint",
                    &[Add("Containerfile", "RUN rm -rf /x\n")],
                    Err(&[LAST]),
                ),
                (
                    "an instruction after lint with fatal warnings",
                    &[
                        Swap("Containerfile", "lint\n", "lint --fatal-warnings\n"),
                        Add("Containerfile", "RUN rm -rf /x\n"),
                    ],
                    Err(&[LAST]),
                ),
                (
                    "the label in another spelling",
                    &[Put(
                        "Containerfile",
                        "from x\n  label a=b containers.bootc=\"1\" c=d\nRUN true\n",
                    )],
                    Err(&[LAST]),
                ),
                (
                    "every Containerfile counts",
                    &[Put(
                        "Containerfile.b",
                        "LABEL containers.bootc='1'\nRUN bootc container lint\n",
                    )],
                    Ok("2 subject"),
                ),
                (
                    "a linked Containerfile counts",
                    &[
                        Put("a/Containerfile", "LABEL containers.bootc=1\nRUN true\n"),
                        Link("Containerfile.d", "a/Containerfile"),
                    ],
                    Err(&["Containerfile.d: final instruction must be RUN bootc container lint"]),
                ),
                (
                    "a link to nothing",
                    &[Link("Containerfile.d", "gone")],
                    Err(&["Containerfile.d: No such file or directory"]),
                ),
                (
                    "an ordinary image",
                    &[Put("Containerfile.c", "FROM y\n")],
                    Ok("1 subject"),
                ),
                (
                    "an ordinary image that runs lint",
                    &[Put("Containerfile.c", "FROM y\nRUN bootc container lint\n")],
                    Err(&["Containerfile.c: non-bootc image invokes bootc container lint"]),
                ),
                (
                    "no bootc image",
                    &[Swap("Containerfile", "bootc=1", "bootc=10")],
                    Err(&["no subjects examined"]),
                ),
                (
                    "one in a subdirectory does not count",
                    &[Drop("Containerfile"), Put("a/Containerfile", tree[0].1)],
                    Err(&["no subjects examined"]),
                ),
            ],
        ));
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}
