// AI-hint: Checks that a literal beside a port variable equals that port's [ports] value, and that every allocated port is referenced by a consumer or registered as unbound.
// AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh, src/mios-rs/mios-gate/src/port/support.rs
use super::support::{port_keys, present, repr, ssot, text_lossy, tracked, under, Check};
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
const DESCRIBES_PORTS: [&str; 14] = [
    "usr/share/doc/",
    "usr/share/mios/reference/",
    "usr/share/mios/mios.toml",
    "usr/share/mios/names.generated.txt",
    "usr/share/mios/referenced_names.txt",
    "automation/lib/globals.sh",
    "automation/lib/globals.ps1",
    "automation/manifest.json",
    "tools/manifest.json",
    "tests/golden/",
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
        if present(root, &dir)? {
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
    rust_call: Regex,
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
            // The dotted path of a setting, and the helpers that take a key of the table.
            rust_call: regex(
                r#""ports\.([a-z0-9_]+)"|\bport(?:_of)?\(\s*(?:&?\w+\s*,\s*)?"([a-z0-9_]+)"\s*\)"#,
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
        for call in self.rust_call.captures_iter(code) {
            keys.extend(call.iter().skip(1).flatten().map(|k| k.as_str().to_owned()));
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
    use super::super::ssot_nodes::fixture::{shipped, Table, GONE};
    use super::*;

    const NO_SSOT: &str = "cannot run: cannot read <root>/usr/share/mios/mios.toml: No such file or directory (os error 2)";

    #[test]
    fn port_rows() {
        let mut table = Table::default();
        let (fallbacks, bound) = (CHECKS[0].1, CHECKS[1].1);

        let two = "[ports]\nt_one = 81\nt_two = 82\n";
        let stale = |file: &str, key: &str, literal: u16, want: u16| {
            format!("{file} pairs MIOS_PORT_{key} with {literal}, SSOT says {want} -- a literal beside the name is the hardcode the SSOT exists to replace")
        };
        let unrendered = |file: &str, key: &str, literal: u16| {
            format!("{file} pairs MIOS_PORT_{key} with literal {literal}, but [ports] has no '{}' key, so nothing is rendered and the literal masks the missing key", key.to_lowercase())
        };
        let shrinks = |entry: &str| {
            format!("[ports].stale_fallbacks still lists '{entry}', which now agrees with the SSOT or no longer exists -- the register only shrinks")
        };
        table.row(
            "every spelling in one tree",
            fallbacks,
            &format!("{two}stale_fallbacks = [\"usr/bin/gone:T_ONE\", \"usr/bin/known:T_ONE\"]\n"),
            &[
                ("usr/bin/known", "${MIOS_PORT_T_ONE:-80}\n"),
                (
                    "usr/bin/a",
                    "# ${MIOS_PORT_T_ONE:-1}\nget(\"MIOS_PORTS_T_ONE\", \"081\") or 7\n\
                     X=${MIOS_PORTS_T_TWO:=82} ${MIOS_PORT_T_NEW:-9}\n",
                ),
                ("usr/bin/b", "_MiosPort 'MIOS_PORTS_T_TWO' 5\n"),
                ("usr/bin/c", "get('MIOS_T_TWO_PORT', '6')\n"),
                (
                    "usr/lib/systemd/system/d.service",
                    "Environment=MIOS_PORT_T_TWO=4\n",
                ),
                ("usr/lib/mios/target/e", "${MIOS_PORT_T_ONE:-1}\n"),
            ],
            &[
                unrendered("usr/bin/a", "T_NEW", 9),
                stale("usr/bin/a", "T_ONE", 7, 81),
                stale("usr/bin/b", "T_TWO", 5, 82),
                stale("usr/bin/c", "T_TWO", 6, 82),
                stale("usr/lib/systemd/system/d.service", "T_TWO", 4, 82),
                shrinks("usr/bin/gone:T_ONE"),
            ],
        );
        // Each line with the port written as @, in a file of its own: another number is found.
        let spellings = [
            ("shell_default", "P=\"${MIOS_PORTS_T_ONE:-@}\""),
            ("shell_assign", "P=\"${MIOS_PORT_T_ONE:=@}\""),
            ("double_quoted", "get(\"MIOS_PORTS_T_ONE\", \"@\")"),
            ("single_quoted", "get('MIOS_PORTS_T_ONE', '@')"),
            (
                "second_literal",
                "int(e.get(\"MIOS_PORTS_T_ONE\", \"81\") or @)",
            ),
            ("bare_or", "get(\"MIOS_PORTS_T_ONE\") or \"@\""),
            ("argument_pair", "_MiosPort 'MIOS_PORTS_T_ONE' @"),
            ("unit_pin", "Environment=MIOS_PORTS_T_ONE=@"),
            ("suffixed_name", "get(\"MIOS_T_ONE_PORT\", \"@\")"),
        ]
        .map(|(name, line)| (format!("usr/libexec/mios/{name}"), line));
        for port in ["80", "81"] {
            let bodies = spellings
                .each_ref()
                .map(|(file, line)| (file, line.replace('@', port)));
            let files = bodies
                .each_ref()
                .map(|(file, body)| (file.as_str(), body.as_str()));
            let mut want: Vec<_> = files
                .iter()
                .filter(|_| port == "80")
                .map(|(file, _)| stale(file, "T_ONE", 80, 81))
                .collect();
            want.sort();
            table.row(port, fallbacks, two, &files, &want);
        }
        let literal = "${MIOS_PORT_T_ONE:-1}\n";
        table.row(
            "references, comments, prose and projections",
            fallbacks,
            two,
            &[
                ("usr/bin/reference", "P=\"${MIOS_PORTS_T_ONE}\"\n"),
                (
                    "usr/bin/hash",
                    "  # ${MIOS_PORT_T_ONE:-1} ${MIOS_PORT_T_NEW:-9}\n",
                ),
                ("usr/bin/slashes", "// ${MIOS_PORT_T_ONE:-1}\n"),
                ("usr/bin/dashes", "-- ${MIOS_PORT_T_ONE:-1}\n"),
                ("usr/bin/semicolon", "; ${MIOS_PORT_T_ONE:-1}\n"),
                ("usr/lib/mios/a.md", literal),
                ("usr/lib/mios/reference/a", literal),
                ("automation/lib/globals.sh", literal),
                ("usr/share/outside_the_roots", literal),
            ],
            &["clean: 5 file(s) scanned; every MIOS_PORT_* literal matches [ports]"],
        );
        table.row(
            "a second name for no port",
            fallbacks,
            two,
            &[("usr/bin/a", "get(\"MIOS_PG_PORT\", \"5432\")\n")],
            &[unrendered("usr/bin/a", "PG", 5432)],
        );
        let known = ("usr/bin/known", "${MIOS_PORT_T_ONE:-80}\n");
        for (register, want) in [
            ("[]", vec![stale("usr/bin/known", "T_ONE", 80, 81)]),
            ("[\"\", \" usr/bin/known:T_ONE \"]", vec!["clean: 1 file(s) scanned; every MIOS_PORT_* literal matches [ports] or is one of 1 registered as shrink-only debt".to_owned()]),
            ("[\"usr/bin/known:T_ONE\", \"usr/bin/known:T_ONE\"]", vec!["[ports].stale_fallbacks lists an entry twice: usr/bin/known:T_ONE".to_owned()]),
            ("[\"usr/bin/known:T_ONE\", \"usr/bin/known:T_TWO\"]", vec![shrinks("usr/bin/known:T_TWO")]),
            ("3", vec!["cannot run: [ports].stale_fallbacks is not a list".to_owned()]),
        ] {
            let toml = format!("{two}stale_fallbacks = {register}\n");
            table.row(register, fallbacks, &toml, &[known], &want);
        }
        let agrees = ("usr/bin/a", "${MIOS_PORT_T_ONE:-81}\n");
        for (case, toml, files, want) in [
            ("an agreeing literal", two, &[agrees][..], "clean: 1 file(s) scanned; every MIOS_PORT_* literal matches [ports]"),
            ("a literal with a leading zero", two, &[("usr/bin/a", "${MIOS_PORT_T_ONE:-081}\n")], "clean: 1 file(s) scanned; every MIOS_PORT_* literal matches [ports]"),
            ("nothing to scan", two, &[], "cannot run: no file to scan under usr/lib/systemd/system, usr/share/containers/systemd, usr/libexec/mios, usr/lib/mios, usr/bin, automation"),
            ("a tracked root that is gone", two, &[agrees, ("automation/x", ""), ("automation", GONE)], "cannot run: automation is tracked but missing from the worktree -- the subject of this check is gone, which is not a pass"),
            ("an empty port table", "[ports]\n", &[agrees], "cannot run: [ports] is empty -- the gate would pass vacuously"),
            ("fallbacks without an SSOT", GONE, &[agrees], NO_SSOT),
        ] {
            table.row(case, fallbacks, toml, files, &[want]);
        }

        let idle = |key: &str| {
            format!("port '{key}' is allocated but no Quadlet, unit or program references MIOS_PORT_{} -- the collision check guards a number nothing binds", key.to_uppercase())
        };
        table.row(
            "ports nothing reads and a rotten register",
            bound,
            "[ports]\nstack_id = 0\nt_one = 81\nt_two = 82\nunbound = [\"t_ghost\", \"t_one\", \"t_one\"]\n",
            &[("usr/bin/a", "$MIOS_PORTS_T_ONE\n"), ("docs/b", "$MIOS_PORTS_T_TWO\n"), ("tests/golden/all.snap", "MIOS_PORTS_T_TWO=82\n")],
            &[
                "[ports].unbound lists a key twice: t_one",
                "[ports].unbound names 't_ghost', which is not a [ports] key",
                "port 't_one' IS referenced now but still sits in [ports].unbound -- the register only shrinks, so remove it",
                &idle("t_two"),
            ],
        );
        let by_key = [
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
        ];
        let keyed = "[ports]\nstack_id = 0\nt_rs = 1\nt_py = 2\nt_idle = 3\nunbound = [\" t_idle \", \"\"]\n";
        table.row(
            "ports read by key",
            bound,
            keyed,
            &by_key,
            &["clean: 3 port(s): 2 referenced by a consumer, 1 registered unbound"],
        );
        let untracked = [&by_key[..], &[(".git", GONE)]].concat();
        table.row(
            "no repository to list",
            bound,
            keyed,
            &untracked,
            &["cannot run: git ls-files failed in <root> (exit 128): *"],
        );

        // Each file reads the port named beside it, and the last column says whether that binds it.
        let python = "p = d[\"ports\"][\"KEY\"]\n";
        let rust = "d.get(\"ports\").and_then(|p| p.get(\"KEY\"))\n";
        let variable = "P=${MIOS_PORTS_UPPER}\n";
        let consumers = [
            (
                "quadlet",
                "usr/share/containers/systemd/a.container",
                "PublishPort=${MIOS_PORT_UPPER}:80\n",
                true,
            ),
            ("unit", "usr/lib/systemd/system/a.service", variable, true),
            (
                "server",
                "usr/lib/mios/agent-pipe/server.py",
                variable,
                true,
            ),
            ("prefix", "usr/bin/a", "$MIOS_PORTS_UPPER_ADMIN\n", false),
            ("manual", "usr/share/doc/mios/x.md", variable, false),
            ("reference", "usr/share/mios/reference/x", variable, false),
            ("globals", "automation/lib/globals.sh", variable, false),
            ("ledger", "tasks.jsonl", variable, false),
            ("decisions", "ADR.md", variable, false),
            ("rust_program", "src/consumer.rs", rust, true),
            ("rust_test", "crate/tests/it.rs", rust, false),
            ("rust_in_python", "src/consumer.py", rust, false),
            ("python_file", "usr/libexec/mios/x.py", python, true),
            (
                "python_shebang",
                "usr/libexec/mios/mios-x",
                &format!("#!/usr/bin/env python3\n{python}"),
                true,
            ),
            (
                "shell_shebang",
                "usr/libexec/mios/mios-y",
                &format!("#!/usr/bin/bash\n{python}"),
                false,
            ),
            ("python_test", "usr/libexec/mios/test_x.py", python, false),
            (
                "python_dash_test",
                "usr/libexec/mios/test-x.py",
                python,
                false,
            ),
            ("python_suite", "tests/x.py", python, false),
            ("crate_suite", "tools/native/c/tests/x.py", python, false),
        ];
        let mut toml = "[ports]\n".to_owned();
        let mut want = Vec::new();
        let bodies = consumers.map(|(key, file, body, binds)| {
            toml.push_str(&format!("{key} = 81\n"));
            if !binds {
                want.push(idle(key));
            }
            (
                file,
                body.replace("UPPER", &key.to_uppercase())
                    .replace("KEY", key),
            )
        });
        want.sort();
        let files = bodies.each_ref().map(|(file, body)| (*file, body.as_str()));
        table.row("who binds a port", bound, &toml, &files, &want);
        let ssot_only = "[ports]\nt_one = 81\n[x]\nurl = \"${MIOS_PORTS_T_ONE}\"\n";
        table.row(
            "a port the SSOT alone names",
            bound,
            ssot_only,
            &[],
            &[idle("t_one")],
        );
        for (case, toml, want) in [
            ("an empty table of ports", "[ports]\nunbound = []\n", "[ports] declares no numeric port -- the gate would pass vacuously over an empty set"),
            ("a register that is no list", "[ports]\nt_one = 81\nunbound = 3\n", "cannot run: [ports].unbound is not a list"),
            ("no SSOT", GONE, NO_SSOT),
        ] {
            table.row(case, bound, toml, &[agrees], &[want]);
        }
        table.finish();
    }

    #[test]
    fn lookup_rows() {
        let mut table = Table::default();
        let lookups = Lookups::new().unwrap();
        let bound = "if let Some(tab) = doc.get(\"ports\").and_then(|v| v.as_table()) {\n    \
                     if let Some(p) = tab.get(\"t_one\").and_then(|v| v.as_integer()) {}\n}\n";
        let chain = r#"d.get("ports").and_then(|p| p.get("t_one"))"#;
        let commented = |with: &str| {
            bound
                .lines()
                .map(|l| format!("{with} {l}\n"))
                .collect::<String>()
        };
        for (src, want) in [
            (bound.to_owned(), "t_one"),
            ("let t = d\n    .get(\"ports\")\n    .and_then(|p| p.as_table())?;\nt.get(\"t_one\");\n".into(), "t_one"),
            (chain.into(), "t_one"),
            (format!("/* a /* b */ c */ {chain}"), "t_one"),
            (format!("/* note */ {chain}"), "t_one"),
            (format!(r##"let q = '"'; let u = "//"; let r = r#"/* "x"#; {chain}"##), "t_one"),
            (format!("let q = '\"'; let u = \"http://h/*x\"; let r = r#\"// \"no\" comment\"#;\n{bound}"), "t_one"),
            (format!(r#"bar"//"; {chain}"#), "t_one"),
            (format!(r#"bar"\"//"; {chain}"#), "t_one"),
            (format!(r#"x.get("ports").and_then(|a| b{}"#, &chain[1..]), "t_one"),
            (r#"at(&data, "ports.t_one")"#.into(), "t_one"),
            (r#"let p = port("t_one")?;"#.into(), "t_one"),
            (r#"port_of(&data, "t_one")?"#.into(), "t_one"),
            (r#"// port("t_one")"#.into(), ""),
            (r#"die("ports.t_one is not set"); import("t_one"); at(&data, "paths.t_one")"#.into(), ""),
            (format!("// {chain}"), ""),
            (format!("let x = 1; // {chain}\n"), ""),
            (commented("//"), ""),
            (commented("///"), ""),
            (format!("/* {bound} */"), ""),
            (format!("/* outer /* nested */ {bound} */"), ""),
            (format!("/* /* */ {chain}"), ""),
            (format!("#[cfg(test)]\n{chain}"), ""),
            (format!("fn main() {{}}\n#[cfg(test)]\nmod tests {{\n{bound}}}\n"), ""),
            (format!("let r = r\"\\\"; //{chain}"), ""),
            (chain.replace("|p|", "|q|"), ""),
            (bound.replace("\"ports\"", "\"rde\""), ""),
            ("let Some(t) = d.get(\"ports\");\nu.get(\"t_one\");\n".into(), ""),
            ("t.get(\"t_one\");\nlet Some(t) = d.get(\"ports\");\n".into(), ""),
        ] {
            let read: Vec<_> = lookups.rust(&src).into_iter().collect();
            table.same(&src, read.join(" "), want.to_owned());
        }
        let chain = "    \"port\": (base.get(\"ports\") or {}).get(\"t_one\"),\n";
        for (src, want) in [
            (chain.to_owned(), "t_one"),
            ("d.get(\"ports\", {}).get(\"t_one\")".into(), "t_one"),
            ("d[\"ports\"][\"t_one\"]".into(), "t_one"),
            (chain.replace("\"ports\"", "\"paths\""), ""),
            (format!("# {chain}"), ""),
        ] {
            let read: Vec<_> = lookups.python(&src).into_iter().collect();
            table.same(&src, read.join(" "), want.to_owned());
        }
        table.finish();
    }

    #[test]
    fn shipped_declarations() {
        let (root, data) = shipped();
        let mut table = Table::default();
        let drained = register(&data, "stale_fallbacks").unwrap();
        table.same("registered stale literals", drained, Vec::new());
        let unbound = register(&data, "unbound").unwrap();
        for key in ["guacd", "redis", "pxe_hub_api", "forge_ssh", "devpod_agent"] {
            let real = port_keys(&data).contains(key);
            let waived = unbound.iter().any(|k| k == key);
            table.same(key, (real, waived), (true, false));
        }
        let consumer = std::fs::read_to_string(root.join("src/mios-rs/miosd/src/rde.rs")).unwrap();
        let read = Lookups::new().unwrap().rust(&consumer);
        table.same(
            "the consumer of devpod_agent",
            read.contains("devpod_agent"),
            true,
        );
        let mut paths = Vec::new();
        for dir in ROOTS {
            scan_paths(&root, &root.join(dir), &mut paths).unwrap();
        }
        table.same("more than 200 files scanned", paths.len() > 200, true);
        table.finish();
    }
}
