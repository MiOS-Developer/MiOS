// AI-hint: Checks that a literal beside a port variable equals that port's [ports] value, and that every allocated port is referenced by a consumer or registered as unbound.
// AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh, src/mios-rs/mios-gate/src/port/support.rs
use super::support::{port_keys, repr, ssot, text_lossy, tracked, under, Check};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub const CHECKS: &[super::Named] = &[
    ("port-fallbacks", |ctx| {
        port_fallbacks(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
    ("ports-bound", |ctx| {
        ports_bound(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
];
pub const TOOLS: &[super::Tool] = &[];

/// Roots that can bind or dial a port at runtime.
const ROOTS: [&str; 6] = [
    "usr/lib/systemd/system",
    "usr/share/containers/systemd",
    "usr/libexec/mios",
    "usr/lib/mios",
    "usr/bin",
    "automation",
];
/// Generated projections restate every value by construction, and prose binds nothing.
const SKIP_SUBSTR: [&str; 9] = [
    "/reference/",
    "/doc/",
    "__pycache__",
    "/.git/",
    "manifest.json",
    "names.generated",
    "referenced_names",
    "globals.sh",
    "globals.ps1",
];
const SKIP_EXT: [&str; 6] = [".md", ".json", ".tsv", ".txt", ".rmeta", ".pyc"];
const SKIP_DIRS: [&str; 3] = ["__pycache__", "target", "node_modules"];

/// Each captures the key and the literal beside it.
const LITERALS: [&str; 7] = [
    r"MIOS_(?:PORTS?)_([A-Z0-9_]+)\s*:[-=]\s*([0-9]+)",
    r#""MIOS_(?:PORTS?)_([A-Z0-9_]+)"\s*,\s*"([0-9]+)""#,
    r"'MIOS_(?:PORTS?)_([A-Z0-9_]+)'\s*,\s*'([0-9]+)'",
    r"'MIOS_(?:PORTS?)_([A-Z0-9_]+)'\s+([0-9]+)",
    r"^\s*Environment=MIOS_(?:PORTS?)_([A-Z0-9_]+)=([0-9]+)\s*$",
    // `get(K, "N") or M`: M is what runs when the variable is empty.
    r#"MIOS_(?:PORTS?)_([A-Z0-9_]+)["']?\s*[,)][^\n]{0,60}?\bor\s+["']?([0-9]+)"#,
    r#"MIOS_([A-Z0-9_]+)_PORT["']?\s*,\s*["']?([0-9]+)"#,
];

/// Surfaces that only describe ports never prove one is bound.
const DESCRIBES_PORTS: [&str; 13] = [
    "usr/share/doc/",
    "usr/share/mios/reference/",
    "usr/share/mios/mios.toml",
    "usr/share/mios/names.generated.txt",
    "usr/share/mios/referenced_names.txt",
    "automation/lib/globals.sh",
    "automation/lib/globals.ps1",
    "automation/manifest.json",
    "tools/manifest.json",
    "docs/",
    "ROADMAP.md",
    "tasks.jsonl",
    "ADR.md",
];

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

/// A file with its line ends as `\n`; None where there is no regular file to read.
fn body(path: &Path) -> Result<Option<String>, String> {
    match text_lossy(path) {
        Ok(text) => Ok(Some(text.replace("\r\n", "\n").replace('\r', "\n"))),
        Err(e) => match e.kind() {
            ErrorKind::NotFound | ErrorKind::IsADirectory | ErrorKind::NotADirectory => Ok(None),
            _ => Err(format!("cannot read {}: {e}", path.display())),
        },
    }
}

/// The non-blank entries of the shrink-only list `[ports].name`, in order.
fn register(data: &toml::Value, name: &str) -> Result<Vec<String>, String> {
    let Some(list) = data.get("ports").and_then(|p| p.get(name)) else {
        return Ok(Vec::new());
    };
    let list = list
        .as_array()
        .ok_or_else(|| format!("[ports].{name} is not a list"))?;
    Ok(list
        .iter()
        .map(|v| v.as_str().map_or_else(|| repr(v), str::to_owned))
        .map(|entry| entry.trim().to_owned())
        .filter(|entry| !entry.is_empty())
        .collect())
}

/// The entries `list` holds more than once.
fn repeated(list: &[String]) -> String {
    let mut seen = BTreeSet::new();
    let twice: BTreeSet<&str> = list
        .iter()
        .filter(|entry| !seen.insert(*entry))
        .map(String::as_str)
        .collect();
    twice.into_iter().collect::<Vec<_>>().join(", ")
}

/// Files under `dir` that could bind or dial a port.
fn scan_paths(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, String)>) -> Result<(), String> {
    let unreadable = |e| format!("cannot read {}: {e}", dir.display());
    for entry in std::fs::read_dir(dir).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        let path = entry.path();
        if path.is_dir() {
            if !path.is_symlink() && !SKIP_DIRS.iter().any(|d| entry.file_name() == *d) {
                scan_paths(root, &path, out)?;
            }
            continue;
        }
        let rel = under(&path, root);
        let slashed = format!("/{rel}");
        if !SKIP_SUBSTR.iter().any(|s| slashed.contains(s))
            && !SKIP_EXT.iter().any(|e| rel.ends_with(e))
        {
            out.push((path, rel));
        }
    }
    Ok(())
}

fn port_fallbacks(root: &Path) -> Result<Check, String> {
    let data = ssot(root).map_err(|e| format!("cannot read {e}"))?;
    let ports: BTreeMap<String, String> = data
        .get("ports")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flatten()
        .filter_map(|(key, v)| {
            let value = v.as_integer().or(v.as_bool().map(i64::from))?;
            Some((key.to_uppercase(), value.to_string()))
        })
        .collect();
    if ports.is_empty() {
        return Err("[ports] is empty -- the gate would pass vacuously".into());
    }
    let mut paths = Vec::new();
    for dir in ROOTS.map(|r| root.join(r)) {
        if dir.is_dir() {
            scan_paths(root, &dir, &mut paths)?;
        }
    }
    if paths.is_empty() {
        return Err(format!("no file to scan under {}", ROOTS.join(", ")));
    }

    let comment = regex(r"^\s*(#|//|--|;)")?;
    let literals = LITERALS
        .iter()
        .map(|p| regex(p))
        .collect::<Result<Vec<_>, _>>()?;
    // Both keyed "path:KEY", which is how the register names an entry.
    let (mut stale, mut unrendered) = (BTreeMap::new(), BTreeMap::new());
    for (path, rel) in &paths {
        let Some(body) = body(path)?.filter(|b| b.contains("MIOS_")) else {
            continue;
        };
        // Every character Python's splitlines() ends a line at.
        let lines = body.split([
            '\n', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
        ]);
        for line in lines.filter(|l| l.contains("MIOS_") && !comment.is_match(l)) {
            for found in literals.iter().flat_map(|re| re.captures_iter(line)) {
                let entry = format!("{rel}:{}", &found[1]);
                let literal = match found[2].trim_start_matches('0') {
                    "" => "0".to_owned(),
                    digits => digits.to_owned(),
                };
                match ports.get(&found[1]) {
                    None => {
                        unrendered.insert(entry, literal);
                    }
                    Some(want) if *want != literal => {
                        stale.insert(entry, format!("{literal}, SSOT says {want}"));
                    }
                    Some(_) => {}
                }
            }
        }
    }

    let register = register(&data, "stale_fallbacks")?;
    let registered: BTreeSet<&String> = register.iter().collect();
    let split = |entry: &str| {
        let (path, key) = entry.rsplit_once(':').unwrap_or_default();
        (path.to_owned(), key.to_owned())
    };
    let mut findings = Vec::new();
    for (entry, literal) in &unrendered {
        let (path, key) = split(entry);
        findings.push(format!(
            "{path} pairs MIOS_PORT_{key} with literal {literal}, but [ports] has no '{}' key, so nothing is rendered and the literal masks the missing key",
            key.to_lowercase()
        ));
    }
    if registered.len() != register.len() {
        findings.push(format!(
            "[ports].stale_fallbacks lists an entry twice: {}",
            repeated(&register)
        ));
    }
    for (entry, what) in stale.iter().filter(|(e, _)| !registered.contains(e)) {
        let (path, key) = split(entry);
        findings.push(format!(
            "{path} pairs MIOS_PORT_{key} with {what} -- a literal beside the name is the hardcode the SSOT exists to replace"
        ));
    }
    for entry in registered.iter().filter(|e| !stale.contains_key(**e)) {
        findings.push(format!(
            "[ports].stale_fallbacks still lists '{entry}', which now agrees with the SSOT or no longer exists -- the register only shrinks"
        ));
    }
    let debt = match register.len() {
        0 => String::new(),
        n => format!(" or is one of {n} registered as shrink-only debt"),
    };
    Ok(Check::of(
        findings,
        format!(
            "{} file(s) scanned; every MIOS_PORT_* literal matches [ports]{debt}",
            paths.len()
        ),
    ))
}

/// How a program reads a port without naming its variable: by key, out of the `[ports]` table.
struct Lookups {
    rust_token: Regex,
    rust_block: Regex,
    rust_table: Regex,
    rust_get: Regex,
    rust_chain: Regex,
    python_chain: Regex,
}

impl Lookups {
    fn new() -> Result<Lookups, String> {
        Ok(Lookups {
            // Strings and chars are stepped over whole, so a "//" inside one opens no comment.
            rust_token: regex(
                r#"(?s)(?P<line>//[^\n]*)|(?P<block>/\*)|(?P<raw>b?r(?P<hashes>#*)")|"(?:\\.|[^"\\])*"|'(?:\\'|\\[^']+|[^\\'\n])'"#,
            )?,
            rust_block: regex(r"/\*|\*/")?,
            rust_table: regex(
                r#"\blet\s+(?:Some\(\s*)?(\w+)\s*\)?\s*=\s*\w+\s*\.get\(\s*"ports"\s*\)"#,
            )?,
            rust_get: regex(r#"\b(\w+)\s*\.get\(\s*"([a-z0-9_]+)"\s*\)"#)?,
            rust_chain: regex(
                r#"\.get\(\s*"ports"\s*\)\s*\.and_then\(\s*\|(\w+)\|\s*(\w+)\s*\.get\(\s*"([a-z0-9_]+)"\s*\)"#,
            )?,
            python_chain: regex(
                r#"\.get\(\s*["']ports["']\s*(?:,\s*\{\}\s*)?\)(?:\s*or\s*\{\}\s*\))?\s*\.get\(\s*["']([a-z0-9_]+)["']|\[\s*["']ports["']\s*\]\s*\[\s*["']([a-z0-9_]+)["']\s*\]"#,
            )?,
        })
    }

    /// `body` with every Rust comment replaced by one space.
    fn rust_code(&self, body: &str) -> String {
        let (mut out, mut pos) = (String::new(), 0);
        while let Some(token) = self.rust_token.captures_at(body, pos) {
            let Some(whole) = token.get(0) else { break };
            out.push_str(&body[pos..whole.start()]);
            pos = whole.end();
            if token.name("line").is_some() {
                out.push(' ');
            } else if token.name("block").is_some() {
                let mut depth = 1;
                while depth > 0 {
                    let Some(edge) = self.rust_block.find_at(body, pos) else {
                        pos = body.len();
                        break;
                    };
                    depth += if edge.as_str() == "/*" { 1 } else { -1 };
                    pos = edge.end();
                }
                out.push(' ');
            } else {
                if let Some(hashes) = token.name("hashes") {
                    let before = body[..whole.start()].bytes().next_back();
                    if before.is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_') {
                        // The r ends an identifier: the quote opens an ordinary string.
                        pos -= 1;
                    } else {
                        let close = format!("\"{}", hashes.as_str());
                        let end = body[pos..].find(&close);
                        pos = end.map_or(body.len(), |at| pos + at + close.len());
                    }
                }
                out.push_str(&body[whole.start()..pos]);
            }
        }
        out.push_str(&body[pos..]);
        out
    }

    /// `[ports]` keys a Rust source reads outside its comments and test module.
    fn rust(&self, body: &str) -> BTreeSet<String> {
        let code = self.rust_code(body);
        let code = code.split("#[cfg(test)]").next().unwrap_or_default();
        let (mut keys, mut pos) = (BTreeSet::new(), 0);
        while let Some(chain) = self.rust_chain.captures_at(code, pos) {
            let Some(whole) = chain.get(0) else { break };
            if chain[1] == chain[2] {
                keys.insert(chain[3].to_owned());
                pos = whole.end();
            } else {
                pos = whole.start() + 1;
            }
        }
        for table in self.rust_table.captures_iter(code) {
            let after = &code[table.get(0).map_or(code.len(), |m| m.end())..];
            for get in self.rust_get.captures_iter(after) {
                if get[1] == table[1] {
                    keys.insert(get[2].to_owned());
                }
            }
        }
        keys
    }

    /// `[ports]` keys a Python program reads in one chained expression.
    fn python(&self, body: &str) -> BTreeSet<String> {
        let code: Vec<_> = body
            .split('\n')
            .filter(|l| !l.trim_start().starts_with('#'))
            .collect();
        self.python_chain
            .captures_iter(&code.join("\n"))
            .filter_map(|m| m.get(1).or(m.get(2)).map(|key| key.as_str().to_owned()))
            .collect()
    }
}

/// A shipped Python program: `*.py` or a python shebang, and not a test.
fn is_python_program(rel: &str, body: &str) -> bool {
    let base = rel.rsplit('/').next().unwrap_or(rel);
    let first = body.split('\n').next().unwrap_or_default();
    !base.starts_with("test_")
        && !base.starts_with("test-")
        && !format!("/{rel}").contains("/tests/")
        && (rel.ends_with(".py") || (first.starts_with("#!") && first.contains("python")))
}

fn ports_bound(root: &Path) -> Result<Check, String> {
    let data = ssot(root).map_err(|e| format!("cannot read {e}"))?;
    let keys = port_keys(&data);
    if keys.is_empty() {
        return Ok(Check::of(
            vec!["[ports] declares no numeric port -- the gate would pass vacuously over an empty set".into()],
            "",
        ));
    }

    let by_name: BTreeMap<String, &String> = keys.iter().map(|k| (k.to_uppercase(), k)).collect();
    let variable = regex(r"\bMIOS_(?:PORTS?)_([A-Z0-9_]+)\b")?;
    let lookups = Lookups::new()?;
    let mut referenced = BTreeSet::new();
    for rel in tracked(root, &[])? {
        if DESCRIBES_PORTS.iter().any(|p| rel.starts_with(p)) {
            continue;
        }
        let Some(body) = body(&root.join(&rel))? else {
            continue;
        };
        for name in variable.captures_iter(&body) {
            referenced.extend(by_name.get(&name[1]).map(|k| (*k).clone()));
        }
        let read = if rel.ends_with(".rs") && !format!("/{rel}").contains("/tests/") {
            lookups.rust(&body)
        } else if is_python_program(&rel, &body) {
            lookups.python(&body)
        } else {
            continue;
        };
        referenced.extend(read.into_iter().filter(|k| keys.contains(k)));
    }

    let register = register(&data, "unbound")?;
    let registered: BTreeSet<String> = register.iter().cloned().collect();
    let mut findings = Vec::new();
    if registered.len() != register.len() {
        findings.push(format!(
            "[ports].unbound lists a key twice: {}",
            repeated(&register)
        ));
    }
    for key in registered.difference(&keys) {
        findings.push(format!(
            "[ports].unbound names '{key}', which is not a [ports] key"
        ));
    }
    for key in registered.intersection(&referenced) {
        findings.push(format!(
            "port '{key}' IS referenced now but still sits in [ports].unbound -- the register only shrinks, so remove it"
        ));
    }
    for key in keys
        .iter()
        .filter(|k| !referenced.contains(*k) && !registered.contains(*k))
    {
        findings.push(format!(
            "port '{key}' is allocated but no Quadlet, unit or program references MIOS_PORT_{} -- the collision check guards a number nothing binds",
            key.to_uppercase()
        ));
    }
    Ok(Check::of(
        findings,
        format!(
            "{} port(s): {} referenced by a consumer, {} registered unbound",
            keys.len(),
            referenced.len(),
            register.len()
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::super::support::SSOT;
    use super::*;
    use std::process::Command;

    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for (rel, text) in files {
            let path = tmp.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        for args in [&["init", "-q"][..], &["add", "-A"]] {
            let git = Command::new("git")
                .arg("-C")
                .arg(tmp.path())
                .args(args)
                .status();
            assert!(git.unwrap().success());
        }
        tmp
    }

    #[test]
    fn every_literal_idiom_is_compared_with_the_port_table() {
        let tmp = tree(&[
            (
                SSOT,
                "[ports]\nt_one = 81\nt_two = 82\nstale_fallbacks = [\"usr/bin/gone:T_ONE\", \"usr/bin/known:T_ONE\"]\n",
            ),
            ("usr/bin/known", "${MIOS_PORT_T_ONE:-80}\n"),
            (
                "usr/bin/a",
                "# ${MIOS_PORT_T_ONE:-1}\nget(\"MIOS_PORTS_T_ONE\", \"081\") or 7\n\
                 X=${MIOS_PORTS_T_TWO:=82} ${MIOS_PORT_T_NEW:-9}\n",
            ),
            ("usr/bin/b", "_MiosPort 'MIOS_PORTS_T_TWO' 5\n"),
            ("usr/bin/c", "get('MIOS_T_TWO_PORT', '6')\n"),
            ("usr/lib/systemd/system/d.service", "Environment=MIOS_PORT_T_TWO=4\n"),
            ("usr/lib/mios/target/e", "${MIOS_PORT_T_ONE:-1}\n"),
        ]);
        let beside = "a literal beside the name is the hardcode the SSOT exists to replace";
        assert_eq!(
            port_fallbacks(tmp.path()).unwrap().findings,
            [
                "usr/bin/a pairs MIOS_PORT_T_NEW with literal 9, but [ports] has no 't_new' key, so nothing is rendered and the literal masks the missing key".to_owned(),
                format!("usr/bin/a pairs MIOS_PORT_T_ONE with 7, SSOT says 81 -- {beside}"),
                format!("usr/bin/b pairs MIOS_PORT_T_TWO with 5, SSOT says 82 -- {beside}"),
                format!("usr/bin/c pairs MIOS_PORT_T_TWO with 6, SSOT says 82 -- {beside}"),
                format!("usr/lib/systemd/system/d.service pairs MIOS_PORT_T_TWO with 4, SSOT says 82 -- {beside}"),
                "[ports].stale_fallbacks still lists 'usr/bin/gone:T_ONE', which now agrees with the SSOT or no longer exists -- the register only shrinks".to_owned(),
            ]
        );
    }

    #[test]
    fn agreeing_literals_are_clean_and_nothing_to_scan_is_not() {
        let table = (SSOT, "[ports]\nt_one = 81\n");
        let tmp = tree(&[table, ("usr/bin/a", "${MIOS_PORT_T_ONE:-81}\n")]);
        let check = port_fallbacks(tmp.path()).unwrap();
        assert_eq!(check.findings, [""; 0]);
        assert_eq!(
            check.summary,
            "1 file(s) scanned; every MIOS_PORT_* literal matches [ports]"
        );
        assert!(port_fallbacks(tree(&[table]).path()).is_err());
        assert!(port_fallbacks(tree(&[(SSOT, "[ports]\n"), ("usr/bin/a", "")]).path()).is_err());
    }

    #[test]
    fn ports_nothing_reads_and_register_rot_are_reported() {
        let tmp = tree(&[
            (
                SSOT,
                "[ports]\nstack_id = 0\nt_one = 81\nt_two = 82\nunbound = [\"t_ghost\", \"t_one\", \"t_one\"]\n",
            ),
            ("usr/bin/a", "$MIOS_PORTS_T_ONE\n"),
            ("docs/b", "$MIOS_PORTS_T_TWO\n"),
        ]);
        assert_eq!(
            ports_bound(tmp.path()).unwrap().findings,
            [
                "[ports].unbound lists a key twice: t_one",
                "[ports].unbound names 't_ghost', which is not a [ports] key",
                "port 't_one' IS referenced now but still sits in [ports].unbound -- the register only shrinks, so remove it",
                "port 't_two' is allocated but no Quadlet, unit or program references MIOS_PORT_T_TWO -- the collision check guards a number nothing binds",
            ]
        );
    }

    #[test]
    fn a_port_read_from_the_table_by_key_is_bound() {
        let tmp = tree(&[
            (
                SSOT,
                "[ports]\nt_rs = 1\nt_py = 2\nt_idle = 3\nunbound = [\"t_idle\"]\n",
            ),
            (
                "src/a.rs",
                "let Some(p) = doc.get(\"ports\") else {};\np.get(\"t_rs\");\n",
            ),
            (
                "usr/bin/b",
                "#!/usr/bin/python3\n(d.get('ports') or {}).get('t_py')\n",
            ),
            (
                "src/tests/c.rs",
                "d.get(\"ports\").and_then(|p| p.get(\"t_idle\"))",
            ),
        ]);
        let check = ports_bound(tmp.path()).unwrap();
        assert_eq!(check.findings, [""; 0]);
        assert_eq!(
            check.summary,
            "3 port(s): 2 referenced by a consumer, 1 registered unbound"
        );
        std::fs::remove_dir_all(tmp.path().join(".git")).unwrap();
        assert!(ports_bound(tmp.path()).is_err());
    }

    #[test]
    fn only_rust_code_outside_comments_and_tests_reads_a_port() {
        let lookups = Lookups::new().unwrap();
        let read = |src: &str| lookups.rust(src).into_iter().collect::<Vec<_>>().join(" ");
        let chain = r#"d.get("ports").and_then(|p| p.get("t_one"))"#;
        for prefix in [
            "",
            "/* a /* b */ c */ ",
            r##"let q = '"'; let u = "//"; let r = r#"/* "x"#; "##,
            r#"bar"//"; "#,
            r#"x.get("ports").and_then(|a| b."#,
        ] {
            let chain = chain.trim_start_matches(if prefix.ends_with("b.") { "d." } else { "" });
            assert_eq!(read(&format!("{prefix}{chain}")), "t_one", "{prefix}");
        }
        for prefix in ["// ", "/* /* */ ", "#[cfg(test)]\n", "let r = r\"\\\"; //"] {
            assert_eq!(read(&format!("{prefix}{chain}")), "", "{prefix}");
        }
        assert_eq!(read(&chain.replace("|p|", "|q|")), "");
        assert_eq!(read(r#"t.get("t_one"); let t = d.get("ports");"#), "");
    }
}
