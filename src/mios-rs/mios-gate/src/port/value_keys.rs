// AI-hint: One value, one declaration: the resolved MIOS_* environment against the value-duplication ledger, and the registered alias pairs against that environment.
// AI-related: usr/libexec/mios/mios-env-snapshot, usr/share/mios/reference/value-dup-baseline.tsv, usr/share/mios/reference/value-aliases.tsv, tools/native/mios-resolver/src/names.rs
use super::support::{repr_str, text, under, Check, Ctx, SSOT};
use mios_resolver::names;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

pub const CHECKS: &[super::Named] = &[
    ("no-duplicate-value-key", no_duplicate_value_key),
    ("value-aliases", value_aliases),
];
pub const TOOLS: &[super::Tool] = &[];

const SNAPSHOT: &str = "usr/libexec/mios/mios-env-snapshot";
const BASELINE: &str = "usr/share/mios/reference/value-dup-baseline.tsv";
const ALIASES: &str = "usr/share/mios/reference/value-aliases.tsv";

/// A keep-distinct row both checks honour carries at least this much reason.
const KEEP_DISTINCT_MIN_REASON: usize = 20;
/// Findings of one kind listed before the rest are only counted.
const CAP: usize = 15;
/// Protocol-wide values only. A port MiOS allocates must not be listed: the exemption would
/// outlive the allocation and hide a real duplicate.
const EXEMPT_VALUES: [&str; 10] = [
    "", "true", "false", "0", "1", "80", "443", "8080", "53", "22",
];
const DEFAULT_HEADER: &str = "\
# value-dup-baseline.tsv -- ratcheted exemption ledger for
# automation/98-drift-checks.sh::check_no_duplicate_value_key.
# Regenerate: MIOS_VALUE_DUP_BASELINE_BUMP=1 bash automation/98-drift-checks.sh check_no_duplicate_value_key
# Format: value<TAB>key_count<TAB>comma-separated MIOS_* keys  (value escapes \\\\ \\t \\r)";

type Names = BTreeMap<String, String>;
type Groups = BTreeMap<String, Vec<String>>;

/// The two operands, or the tree's own snapshot tool and `reference` when they are not both given.
fn operands(ctx: &Ctx, reference: &str) -> (PathBuf, PathBuf) {
    match ctx.args.as_slice() {
        [snapshot, table, ..] => (snapshot.into(), table.into()),
        _ => (ctx.root.join(SNAPSHOT), ctx.root.join(reference)),
    }
}

/// Runs the snapshot tool over the same vendor file `declarations` reads.
fn snapshot(root: &Path, tool: &Path) -> Result<Output, String> {
    let vendor = std::path::absolute(root.join(SSOT));
    vendor
        .and_then(|vendor| {
            Command::new("bash")
                .arg(tool)
                .env("MIOS_VENDOR_TOML", vendor)
                .output()
        })
        .map_err(|e| format!("mios-env-snapshot could not be run: {e}"))
}

/// The `NAME=value` lines of a snapshot; the last of a repeated name wins.
fn assignments(stdout: &str) -> Names {
    // The line ends Python's splitlines knows.
    let ends = |c| matches!(c, '\n'..='\r' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}');
    stdout
        .split(ends)
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

/// Emitted name -> the SSOT key path whose value it carries.
fn declarations(root: &Path) -> Result<Names, String> {
    let merged = mios_resolver::resolve_projection(root).map_err(|e| e.to_string())?;
    let sources = names::registry(&merged)?.sources;
    if sources.is_empty() {
        return Err(format!(
            "the SSOT layers of {} declare no name",
            root.display()
        ));
    }
    Ok(sources)
}

/// The numbered lines of a table that are neither blank nor passed over by `comment`.
fn rows(body: &str, comment: fn(&str) -> bool) -> Vec<(usize, &str)> {
    let lines = body.lines().enumerate().map(|(i, line)| (i + 1, line));
    lines
        .filter(|(_, line)| !line.trim().is_empty() && !comment(line))
        .collect()
}

struct Alias {
    line: usize,
    canonical: String,
    alias: String,
    disposition: String,
    reason: String,
}

impl Alias {
    fn keep_distinct(&self) -> bool {
        self.disposition == "keep-distinct"
    }
    fn reasoned(&self) -> bool {
        self.reason.chars().count() >= KEEP_DISTINCT_MIN_REASON
    }
}

/// The registered pairs; a row that is not three tab-separated fields is an error, or nothing would
/// check the pair it names.
fn alias_rows(path: &Path) -> Result<Vec<Alias>, String> {
    let body = text(path)?;
    let parse = |(line, raw): (usize, &str)| {
        let mut fields = raw.splitn(3, '\t');
        let (canonical, alias, rest) = (fields.next()?, fields.next()?, fields.next()?);
        let disposition = rest.split('\t').next()?.split_whitespace().next()?;
        let reason = rest.split_once('#').map_or("", |(_, reason)| reason);
        Some(Alias {
            line,
            canonical: canonical.trim().to_owned(),
            alias: alias.trim().to_owned(),
            disposition: disposition.to_owned(),
            reason: reason.trim().to_owned(),
        })
    };
    rows(&body, |line| line.trim_start().starts_with('#'))
        .into_iter()
        .map(|row| {
            parse(row).ok_or_else(|| {
                format!(
                    "{} line {}: expected canonical, alias and disposition separated by tabs",
                    path.display(),
                    row.0
                )
            })
        })
        .collect()
}

/// What makes two names one declaration: the key path both trace to. An untraced name stands alone.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Shape<'a> {
    Declared(&'a str),
    Name(String),
}

fn shape<'a>(name: &str, sources: &'a Names) -> Shape<'a> {
    match sources.get(name) {
        Some(path) => Shape::Declared(path),
        None => Shape::Name(name.replace('_', "")),
    }
}

/// Values two or more declarations share, each declaration under one name, and how many further
/// groups keep-distinct rows explain.
fn live_groups(env: &Names, sources: &Names, aliases: &[Alias]) -> (Groups, usize) {
    let mut by_value: BTreeMap<&str, BTreeMap<Shape, BTreeSet<&str>>> = BTreeMap::new();
    for (name, value) in env {
        // A value of punctuation alone is notation, not a fact two keys could duplicate.
        if !EXEMPT_VALUES.contains(&value.as_str()) && value.contains(char::is_alphanumeric) {
            let declared = by_value.entry(value).or_default();
            let names = declared.entry(shape(name, sources)).or_default();
            names.insert(name);
        }
    }
    let mut explained: BTreeSet<(&str, Shape)> = BTreeSet::new();
    for row in aliases.iter().filter(|r| r.keep_distinct() && r.reasoned()) {
        if let (Some(a), Some(b)) = (env.get(&row.canonical), env.get(&row.alias)) {
            let distinct = shape(&row.alias, sources);
            if a == b && shape(&row.canonical, sources) != distinct {
                explained.insert((a, distinct));
            }
        }
    }
    let (mut live, mut coincidental) = (Groups::new(), 0);
    for (value, declared) in by_value.into_iter().filter(|(_, d)| d.len() > 1) {
        let residual = declared.into_iter().filter_map(|(shape, names)| {
            let canonical = match shape {
                Shape::Declared(path) => names::canonical_name(path),
                Shape::Name(_) => String::new(),
            };
            let name = names.get(canonical.as_str()).or(names.first())?;
            let name = (*name).to_owned();
            (!explained.contains(&(value, shape))).then_some(name)
        });
        let mut residual: Vec<String> = residual.collect();
        if residual.len() > 1 {
            residual.sort();
            live.insert(value.to_owned(), residual);
        } else {
            coincidental += 1;
        }
    }
    (live, coincidental)
}

fn escape(value: &str) -> String {
    let out = value
        .replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\r', "\\r");
    // A value may itself start like a comment, which the reader would drop.
    if out.starts_with('#') {
        format!("\\{out}")
    } else {
        out
    }
}

fn unescape(field: &str) -> String {
    let mut out = String::new();
    let mut chars = field.chars().peekable();
    while let Some(c) = chars.next() {
        let escaped = match chars.peek() {
            Some('t') => Some('\t'),
            Some('r') => Some('\r'),
            Some(&next @ ('#' | '\\')) => Some(next),
            _ => None,
        };
        match escaped.filter(|_| c == '\\') {
            Some(escaped) => {
                chars.next();
                out.push(escaped);
            }
            None => out.push(c),
        }
    }
    out
}

/// Rewrites the ledger from the live groups under the header it already has.
fn regenerate(path: &Path, live: &Groups) -> Result<Check, String> {
    let header = if path.is_file() {
        let body = text(path)?;
        let kept: Vec<_> = body
            .lines()
            .take_while(|line| line.starts_with('#') || line.trim().is_empty())
            .filter(|line| !line.starts_with("#!"))
            .collect();
        kept.join("\n")
    } else {
        DEFAULT_HEADER.to_owned()
    };
    let mut groups: Vec<_> = live.iter().collect();
    groups.sort_by_key(|(_, names)| std::cmp::Reverse(names.len()));
    let rows: Vec<_> = groups
        .into_iter()
        .map(|(value, names)| format!("{}\t{}\t{}", escape(value), names.len(), names.join(",")))
        .collect();
    let count = live.len();
    let body = format!("{header}\n#!ceiling\t{count}\n{}\n", rows.join("\n"));
    std::fs::write(path, body).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Check::pass(format!(
        "LEDGER REGENERATED from the live resolver: {count} groups, ceiling {count} (MIOS_VALUE_DUP_BASELINE_BUMP=1)\n\
         review the diff -- every row added here is a duplicate this gate will stop reporting"
    )))
}

/// The ledger's ceiling and its groups.
fn ledger(path: &Path) -> Result<(Option<i64>, Groups), String> {
    let body = text(path).map_err(|e| format!("ratchet ledger unreadable: {e}"))?;
    let (mut ceiling, mut base) = (None, Groups::new());
    // Column 0 only: a value may begin with whitespace and then a "#".
    let rows = rows(&body, |line| {
        line.starts_with('#') && !line.starts_with("#!ceiling\t")
    });
    for (n, row) in rows {
        if let Some(count) = row.strip_prefix("#!ceiling\t") {
            let count = count.trim().parse();
            ceiling =
                Some(count.map_err(|_| format!("ledger line {n}: malformed #!ceiling directive"))?);
            continue;
        }
        let fields: Vec<_> = row.split('\t').collect();
        let [value, declared, names] = fields[..] else {
            return Err(format!(
                "ledger line {n}: expected 3 tab-separated fields, found {}",
                fields.len()
            ));
        };
        let declared: i64 = declared
            .trim()
            .parse()
            .map_err(|_| format!("ledger line {n}: key_count field is not an integer"))?;
        let names = names.split(',').filter(|name| !name.is_empty());
        let mut names: Vec<String> = names.map(str::to_owned).collect();
        if usize::try_from(declared) != Ok(names.len()) {
            return Err(format!(
                "ledger line {n}: key_count {declared} disagrees with the {} keys listed",
                names.len()
            ));
        }
        names.sort();
        base.insert(unescape(value), names);
    }
    Ok((ceiling, base))
}

/// The names of `these` whose declaration `those` lacks. By declaration, not spelling: another
/// alias of a recorded declaration is not growth, a recorded name that now traces elsewhere is.
fn only_in(these: &[String], those: &[String], sources: &Names) -> Vec<String> {
    let known: BTreeSet<_> = those.iter().map(|name| shape(name, sources)).collect();
    let by_shape: BTreeMap<_, _> = these.iter().map(|n| (shape(n, sources), n)).collect();
    let mut names: Vec<_> = by_shape
        .into_iter()
        .filter(|(shape, _)| !known.contains(shape))
        .map(|(_, name)| name.clone())
        .collect();
    names.sort();
    names
}

fn ratchet(live: &Groups, base: &Groups, ceiling: Option<i64>, sources: &Names) -> Vec<String> {
    let mut bad = Vec::new();
    let (mut new, mut grown, mut shrunk) = (Vec::new(), Vec::new(), Vec::new());
    for (value, names) in live {
        let quoted = repr_str(value);
        let Some(recorded) = base.get(value) else {
            new.push(format!(
                "NEW duplicate-value group, not on the ratchet ledger: {quoted} is declared by {} \
                 -- collapse it to one declaration, or, only if they are distinct facts, \
                 register the pair keep-distinct with its reason in value-aliases.tsv",
                names.join(", ")
            ));
            continue;
        };
        let added = only_in(names, recorded, sources).join(", ");
        if !added.is_empty() {
            grown.push(format!("group {quoted} GREW: {added} now also declare it"));
        }
        let removed = only_in(recorded, names, sources).join(", ");
        if !removed.is_empty() {
            shrunk.push(format!(
                "group {quoted} SHRANK: {removed} no longer resolve to it -- tighten the ledger"
            ));
        }
    }
    let gone = base.keys().filter(|value| !live.contains_key(*value));
    let gone: Vec<_> = gone
        .map(|value| {
            format!(
                "ledger records a group for {} that no longer exists -- tighten the ledger",
                repr_str(value)
            )
        })
        .collect();
    for (kinds, what) in [
        ([new, Vec::new()], "new groups"),
        ([grown, Vec::new()], "grown groups"),
        ([gone, shrunk], "stale ledger rows"),
    ] {
        let total: usize = kinds.iter().map(Vec::len).sum();
        bad.extend(kinds.into_iter().flat_map(|k| k.into_iter().take(CAP)));
        if total > CAP {
            bad.push(format!("... and {} further {what}", total - CAP));
        }
    }
    let count = live.len() as i64;
    match ceiling {
        None => bad.push("ratchet ledger carries no #!ceiling directive -- a ratchet without a ceiling is not a ratchet".into()),
        Some(max) if count > max => bad.push(format!("duplicate-value group count {count} EXCEEDS the ratchet ceiling {max} -- collapse the new duplicate instead of raising the ceiling")),
        Some(max) if count < max => bad.push(format!("duplicate-value group count {count} is BELOW the ratchet ceiling {max} -- lower the ceiling to {count} so the progress is locked in")),
        Some(_) => {}
    }
    bad
}

/// One value, one name, ratcheted: every group of declarations sharing a value is on the ledger.
fn no_duplicate_value_key(ctx: &Ctx) -> Check {
    let bump = std::env::var("MIOS_VALUE_DUP_BASELINE_BUMP").is_ok_and(|v| v == "1");
    duplicates(ctx, bump).unwrap_or_else(Check::cannot_run)
}

fn duplicates(ctx: &Ctx, bump: bool) -> Result<Check, String> {
    let (tool, baseline) = operands(ctx, BASELINE);
    let out = snapshot(&ctx.root, &tool)?;
    if !out.status.success() {
        let mut why = format!(
            "mios-env-snapshot exited {} -- the resolver produced no environment, so this gate has no data",
            out.status.code().unwrap_or(-1)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<_> = stderr.trim().lines().collect();
        for line in &lines[lines.len().saturating_sub(5)..] {
            why.push_str(&format!("\n      snapshot stderr: {line}"));
        }
        return Err(why);
    }
    let env: Names = assignments(&String::from_utf8_lossy(&out.stdout))
        .into_iter()
        .map(|(name, value)| (name.trim_start().to_owned(), value.trim_end().to_owned()))
        .filter(|(name, _)| name.starts_with("MIOS_"))
        .collect();
    if env.is_empty() {
        return Err("mios-env-snapshot printed no MIOS_* name, so this gate has no data".into());
    }
    let sources = declarations(&ctx.root)
        .map_err(|why| format!("cannot tell aliases from duplicates: {why}"))?;
    let table = baseline.with_file_name("value-aliases.tsv");
    if !table.is_file() {
        return Err(format!(
            "{} is absent -- its keep-distinct rows are what tell a coincidence from a \
             duplicate, so this gate cannot classify a single group",
            table.display()
        ));
    }
    let (live, coincidental) = live_groups(&env, &sources, &alias_rows(&table)?);
    if bump {
        return regenerate(&baseline, &live);
    }
    let (ceiling, base) = ledger(&baseline)?;
    let mut bad = ratchet(&live, &base, ceiling, &sources);
    let count = live.len();
    let ceiling = ceiling.map_or("None".to_owned(), |max| max.to_string());
    if !bad.is_empty() {
        bad.push(format!(
            "resolver emitted {} MIOS_* keys forming {count} non-exempt duplicate-value groups \
             ({coincidental} more explained by keep-distinct rows); ledger declares {ceiling}",
            env.len()
        ));
    }
    Ok(Check::of(
        bad,
        format!(
            "{count} groups at ceiling {ceiling}; {coincidental} coincidental groups explained by \
             value-aliases.tsv keep-distinct rows"
        ),
    ))
}

/// Every registered pair is emitted; derive pairs agree, keep-distinct pairs are two declarations.
fn value_aliases(ctx: &Ctx) -> Check {
    aliases(ctx).unwrap_or_else(Check::cannot_run)
}

fn aliases(ctx: &Ctx) -> Result<Check, String> {
    let (tool, table) = operands(ctx, ALIASES);
    let missing: Vec<_> = [&tool, &table]
        .into_iter()
        .filter(|path| !path.is_file())
        .map(|path| under(path, &ctx.root))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "value-alias subject missing: {}",
            missing.join(", ")
        ));
    }
    let out = snapshot(&ctx.root, &tool)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "mios-env-snapshot exited {} -- no alias corpus was produced: {}",
            out.status.code().unwrap_or(-1),
            stderr.trim().lines().last().unwrap_or("no message")
        ));
    }
    // Undecodable bytes would all read alike, and two different values would agree.
    let stdout = std::str::from_utf8(&out.stdout)
        .map_err(|e| format!("mios-env-snapshot printed no readable environment: {e}"))?;
    let env = assignments(stdout);
    if env.is_empty() {
        return Err("mios-env-snapshot printed no name, so no pair can be compared".into());
    }
    let rows = alias_rows(&table)?;
    if rows.is_empty() {
        return Err(format!("{} registers no pair", under(&table, &ctx.root)));
    }
    let sources = if rows.iter().any(Alias::keep_distinct) {
        declarations(&ctx.root)
            .map_err(|why| format!("keep-distinct rows cannot be verified: {why}"))?
    } else {
        Names::new()
    };
    let mut bad = Vec::new();
    let mut seen = BTreeMap::new();
    for row in &rows {
        let (line, a, b, disposition) = (row.line, &row.canonical, &row.alias, &row.disposition);
        let first = *seen.entry((a.min(b), a.max(b))).or_insert(line);
        if first != line {
            bad.push(format!(
                "line {line}: {a} / {b} is already registered on line {first} -- one pair, one row"
            ));
        }
        let (Some(va), Some(vb)) = (env.get(a), env.get(b)) else {
            // A name ending in "_" is a family, not a variable.
            let stranded = [a, b].into_iter();
            let stranded = stranded.filter(|n| !env.contains_key(*n) && !n.ends_with('_'));
            bad.extend(stranded.map(|name| {
                format!(
                    "{name} is registered ({a} -> {b}, {disposition}) but the resolver does not emit it -- its consumers \
                     take their inline defaults; restore its key to the SSOT table that emits it"
                )
            }));
            continue;
        };
        match disposition.as_str() {
            "keep-distinct" => {}
            "derive" | "delete" => {
                if va != vb {
                    bad.push(format!(
                        "{a}={} != {b}={} (disposition={disposition}: MUST be equal -- silent SSOT divergence)",
                        repr_str(va),
                        repr_str(vb)
                    ));
                }
                continue;
            }
            _ => {
                bad.push(format!(
                    "line {line}: {a} / {b} has the disposition {}, which is none of derive, delete and keep-distinct, so nothing compares the pair",
                    repr_str(disposition)
                ));
                continue;
            }
        }
        if !row.reasoned() {
            bad.push(format!(
                "line {line}: {a} / {b} is keep-distinct without a reason -- say why \
                 either can change without the other becoming wrong"
            ));
        }
        let untraced = match (sources.get(a), sources.get(b)) {
            (Some(sa), Some(sb)) => {
                if sa == sb {
                    bad.push(format!(
                        "{a} and {b} both carry {sa} -- one declaration under two names is an alias \
                         (derive), never keep-distinct"
                    ));
                }
                continue;
            }
            (None, _) => a,
            _ => b,
        };
        if va == vb {
            bad.push(format!(
                "{a} == {b} == {} but {untraced} traces to no SSOT declaration, \
                 so nothing shows the two are distinct facts",
                repr_str(va)
            ));
        }
    }
    let summary = format!(
        "{} registered pairs hold in the resolved environment",
        rows.len()
    );
    Ok(Check::of(bad, summary))
}

#[cfg(test)]
mod tests {
    use super::super::Named;
    use super::*;

    const REASON: &str = "# a priority level and a ceiling that agree by accident";
    const DECLARED: &str = "[a]\nk = \"x9\"\n[b]\nk = \"x9\"\n[c]\nk = \"x9\"\n";
    const NEW: &str = "NEW duplicate-value group, not on the ratchet ledger: 'x9' is declared by MIOS_A_K, MIOS_B_K -- collapse it to one declaration, or, only if they are distinct facts, register the pair keep-distinct with its reason in value-aliases.tsv";
    const EXCEEDS: &str = "duplicate-value group count 1 EXCEEDS the ratchet ceiling 0 -- collapse the new duplicate instead of raising the ceiling";
    const TWO_KEYS: &str = "resolver emitted 2 MIOS_* keys forming 1 non-exempt duplicate-value groups (0 more explained by keep-distinct rows); ledger declares 0";
    /// A file the tree lacks.
    const ABSENT: &str = "\0";

    /// Name, check, mios.toml, environment, alias table, ledger, outcome.
    type Row<'a> = (
        &'a str,
        Named,
        &'a str,
        &'a str,
        String,
        String,
        &'a [&'a str],
    );

    /// A tree whose snapshot tool prints `env`, or is `env` when that is a script.
    fn tree(ssot: &str, env: &str, aliases: &str, ledger: &str) -> (tempfile::TempDir, Ctx) {
        let tmp = tempfile::tempdir().unwrap();
        let printing = format!("cat <<'END'\n{env}\nEND\n");
        let script = env == ABSENT || env.starts_with("#!");
        for (path, body) in [
            (SSOT, ssot),
            (SNAPSHOT, if script { env } else { &printing }),
            (ALIASES, aliases),
            (BASELINE, ledger),
        ] {
            let path = tmp.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            if body != ABSENT {
                std::fs::write(path, body).unwrap();
            }
        }
        let root = tmp.path().to_owned();
        (tmp, Ctx { root, args: vec![] })
    }

    /// The findings, the reason it could not run or the clean summary.
    fn outcome(check: Named, ctx: &Ctx) -> Vec<String> {
        let check = check.1(ctx);
        let lines = match check.cannot_run {
            Some(why) => vec![format!("cannot run: {why}")],
            None if check.findings.is_empty() => vec![format!("clean: {}", check.summary)],
            None => check.findings,
        };
        let root = ctx.root.to_string_lossy();
        lines.iter().map(|l| l.replace(&*root, "ROOT")).collect()
    }

    /// The lines of the ledger written anew, and what the check then says of it.
    fn regenerated(ctx: &Ctx) -> Check {
        let mut lines = vec![duplicates(ctx, true).unwrap().summary];
        let ledger = std::fs::read_to_string(ctx.root.join(BASELINE)).unwrap();
        lines.extend(ledger.split('\n').map(str::to_owned));
        lines.extend(outcome(CHECKS[0], ctx));
        Check::of(lines, "")
    }

    #[test]
    fn one_value_has_one_declaration_and_each_registered_pair_holds() {
        let ab = "MIOS_A_K=x9\nMIOS_B_K=x9";
        let abc = "MIOS_A_K=x9\nMIOS_B_K=x9\nMIOS_C_K=x9";
        let none = "#!ceiling\t0\n";
        let held = "x9\t2\tMIOS_A_K,MIOS_B_K\n";
        let at = |ceiling: &str| format!("#!ceiling\t{ceiling}\n{held}");
        let row = |pair: &str, rest: &str| format!("{}\t{rest}\n", pair.replace(' ', "\t"));
        let distinct = |pair: &str| row(pair, &format!("keep-distinct\t{REASON}"));
        let a_b = distinct("MIOS_A_K MIOS_B_K");
        let spelled = "[code_mode]\nx = 'v'\n[codemode]\nx = 'v'\n";
        let broken = [
            row("MIOS_A_K MIOS_OTHER", "derive"),
            row("MIOS_A_K MIOS_GONE", "derive"),
            row("MIOS_A_K MIOS_B_K", "keep-distinct"),
            row("MIOS_B_K MIOS_A_K", "derive"),
            distinct("MIOS_A_K MIOS_FREE"),
            distinct("MIOS_A_K MIOS_A_K"),
        ];
        let new: &[&str] = &[NEW, EXCEEDS, TWO_KEYS];
        let explained: &[&str] = &["clean: 0 groups at ceiling 0; 1 coincidental groups explained by value-aliases.tsv keep-distinct rows"];
        let on_ledger: &[&str] = &["clean: 1 groups at ceiling 1; 0 coincidental groups explained by value-aliases.tsv keep-distinct rows"];
        let no_group: &[&str] = &["clean: 0 groups at ceiling 0; 0 coincidental groups explained by value-aliases.tsv keep-distinct rows"];
        let one_pair: &[&str] = &["clean: 1 registered pairs hold in the resolved environment"];
        let exits = "#!/bin/bash\necho first >&2\necho broken >&2\nexit 3\n";
        let named =
            "MIOS_PORTS_AGENT_PIPE=8470\nMIOS_PORT_AGENT_PIPE=8470\nMIOS_AGENT_PIPE_PORT=8470";
        let (dup, pair, bump): (Named, _, _) = (
            CHECKS[0],
            CHECKS[1],
            ("regenerated", regenerated as fn(&Ctx) -> Check),
        );
        let rows: Vec<Row> = vec![
            ("a new group, and punctuation is none", dup, DECLARED, "MIOS_A_K=x9\nMIOS_B_K=x9\nMIOS_ROOT_A=/\nMIOS_ROOT_B=/", "".into(), none.into(), &[
                NEW,
                EXCEEDS,
                "resolver emitted 4 MIOS_* keys forming 1 non-exempt duplicate-value groups (0 more explained by keep-distinct rows); ledger declares 0",
            ]),
            ("a reasoned row explains it", dup, DECLARED, ab, a_b.clone(), none.into(), explained),
            ("a row without a reason explains nothing", dup, DECLARED, ab, row("MIOS_A_K MIOS_B_K", "keep-distinct"), none.into(), new),
            ("nor does one with a short reason", dup, DECLARED, ab, row("MIOS_A_K MIOS_B_K", "keep-distinct\t# short"), none.into(), new),
            ("nor does a derive row", dup, DECLARED, ab, row("MIOS_A_K MIOS_B_K", &format!("derive\t{REASON}")), none.into(), new),
            ("nor does one whose canonical side has another value", dup, DECLARED, "MIOS_A_K=x9\nMIOS_B_K=x9\nMIOS_C_K=7", distinct("MIOS_C_K MIOS_B_K"), none.into(), &[
                NEW,
                EXCEEDS,
                "resolver emitted 3 MIOS_* keys forming 1 non-exempt duplicate-value groups (0 more explained by keep-distinct rows); ledger declares 0",
            ]),
            ("a row does not explain a third name", dup, DECLARED, abc, a_b.clone(), none.into(), &[
                "NEW duplicate-value group, not on the ratchet ledger: 'x9' is declared by MIOS_A_K, MIOS_C_K -- collapse it to one declaration, or, only if they are distinct facts, register the pair keep-distinct with its reason in value-aliases.tsv",
                EXCEEDS,
                "resolver emitted 3 MIOS_* keys forming 1 non-exempt duplicate-value groups (0 more explained by keep-distinct rows); ledger declares 0",
            ]),
            ("a row for each does", dup, DECLARED, abc, a_b.clone() + &distinct("MIOS_A_K MIOS_C_K"), none.into(), explained),
            ("spellings of one declaration", dup, "[ports]\nagent_pipe = 8470\n", named, "".into(), none.into(), no_group),
            ("two declarations spelled alike", dup, spelled, "MIOS_CODE_MODE_X=v\nMIOS_CODEMODE_X=v", "".into(), none.into(), &[
                "NEW duplicate-value group, not on the ratchet ledger: 'v' is declared by MIOS_CODEMODE_X, MIOS_CODE_MODE_X -- collapse it to one declaration, or, only if they are distinct facts, register the pair keep-distinct with its reason in value-aliases.tsv",
                EXCEEDS,
                TWO_KEYS,
            ]),
            ("protocol and empty values", dup, DECLARED, "MIOS_A_K=80\nMIOS_B_K=80\nMIOS_C_K=\nMIOS_D=\nMIOS_E=true\nMIOS_F=true", "".into(), none.into(), no_group),
            ("a group on the ledger", dup, DECLARED, ab, "".into(), at("1"), on_ledger),
            ("a ledger row that grew", dup, DECLARED, abc, "".into(), at("1"), &[
                "group 'x9' GREW: MIOS_C_K now also declare it",
                "resolver emitted 3 MIOS_* keys forming 1 non-exempt duplicate-value groups (0 more explained by keep-distinct rows); ledger declares 1",
            ]),
            ("growth explained by its own row", dup, DECLARED, abc, distinct("MIOS_A_K MIOS_C_K"), at("1"), on_ledger),
            ("ledger rows that no longer match", dup, DECLARED, ab, "".into(), "#!ceiling\t1\nx9\t2\tMIOS_A_K,MIOS_C_K\n\\#gone\t2\tMIOS_P,MIOS_Q\n".into(), &[
                "group 'x9' GREW: MIOS_B_K now also declare it",
                "ledger records a group for '#gone' that no longer exists -- tighten the ledger",
                "group 'x9' SHRANK: MIOS_C_K no longer resolve to it -- tighten the ledger",
                "resolver emitted 2 MIOS_* keys forming 1 non-exempt duplicate-value groups (0 more explained by keep-distinct rows); ledger declares 1",
            ]),
            ("a ceiling left high", dup, DECLARED, ab, "".into(), at("2"), &[
                "duplicate-value group count 1 is BELOW the ratchet ceiling 2 -- lower the ceiling to 1 so the progress is locked in",
                "resolver emitted 2 MIOS_* keys forming 1 non-exempt duplicate-value groups (0 more explained by keep-distinct rows); ledger declares 2",
            ]),
            ("a ledger without a ceiling", dup, DECLARED, ab, "".into(), held.into(), &[
                "ratchet ledger carries no #!ceiling directive -- a ratchet without a ceiling is not a ratchet",
                "resolver emitted 2 MIOS_* keys forming 1 non-exempt duplicate-value groups (0 more explained by keep-distinct rows); ledger declares None",
            ]),
            ("a malformed ceiling", dup, DECLARED, ab, "".into(), at("many"), &["cannot run: ledger line 1: malformed #!ceiling directive"]),
            ("a ledger count that disagrees", dup, DECLARED, ab, "".into(), "x9\t3\tMIOS_A_K\n".into(), &[
                "cannot run: ledger line 1: key_count 3 disagrees with the 1 keys listed",
            ]),
            ("a ledger count that is no number", dup, DECLARED, ab, "".into(), "x9\ttwo\tMIOS_A_K\n".into(), &[
                "cannot run: ledger line 1: key_count field is not an integer",
            ]),
            ("a ledger row of two fields", dup, DECLARED, ab, "".into(), "x9\t2\n".into(), &[
                "cannot run: ledger line 1: expected 3 tab-separated fields, found 2",
            ]),
            ("no ledger", dup, DECLARED, ab, "".into(), ABSENT.into(), &[
                "cannot run: ratchet ledger unreadable: ROOT/usr/share/mios/reference/value-dup-baseline.tsv: No such file or directory (os error 2)",
            ]),
            ("no alias table for the ledger", dup, DECLARED, ab, ABSENT.into(), none.into(), &[
                "cannot run: ROOT/usr/share/mios/reference/value-aliases.tsv is absent -- its keep-distinct rows are what tell a coincidence from a duplicate, so this gate cannot classify a single group",
            ]),
            ("names that trace to nothing", dup, "", ab, a_b.clone(), none.into(), &[
                "cannot run: cannot tell aliases from duplicates: the SSOT layers of ROOT declare no name",
            ]),
            ("an empty environment", dup, DECLARED, "", "".into(), none.into(), &[
                "cannot run: mios-env-snapshot printed no MIOS_* name, so this gate has no data",
            ]),
            ("a failing snapshot tool", dup, DECLARED, exits, "".into(), none.into(), &[
"cannot run: mios-env-snapshot exited 3 -- the resolver produced no environment, so this gate has no data\n      snapshot stderr: first\n      snapshot stderr: broken",
]),
            ("a ledger written anew", bump, DECLARED, "MIOS_A_K=x9\nMIOS_B_K=x9\nMIOS_P=# a\\tb\nMIOS_Q=# a\\tb\nMIOS_R=# a\\tb", "".into(), "# kept\n#!ceiling\t7\nold\t1\tMIOS_Z\n".into(), &[
                "LEDGER REGENERATED from the live resolver: 2 groups, ceiling 2 (MIOS_VALUE_DUP_BASELINE_BUMP=1)\nreview the diff -- every row added here is a duplicate this gate will stop reporting",
                "# kept",
                "#!ceiling\t2",
                "\\# a\\\\tb\t3\tMIOS_P,MIOS_Q,MIOS_R",
                "x9\t2\tMIOS_A_K,MIOS_B_K",
                "",
                "clean: 2 groups at ceiling 2; 0 coincidental groups explained by value-aliases.tsv keep-distinct rows",
            ]),
            ("pairs that hold", pair, DECLARED, "MIOS_A_K=x9\nMIOS_B_K=x9\nMIOS_FREE=x9\nMIOS_OTHER=2",
             format!("# note\n{a_b}{}{}", row("MIOS_A_K MIOS_FREE", "derive"), row("T_ U_", "derive")), "".into(), &[
                "clean: 3 registered pairs hold in the resolved environment",
            ]),
            ("pairs that do not", pair, DECLARED, "MIOS_A_K=x9\nMIOS_B_K=x9\nMIOS_FREE=x9\nMIOS_OTHER=2", broken.concat(), "".into(), &[
                "MIOS_A_K='x9' != MIOS_OTHER='2' (disposition=derive: MUST be equal -- silent SSOT divergence)",
                "MIOS_GONE is registered (MIOS_A_K -> MIOS_GONE, derive) but the resolver does not emit it -- its consumers take their inline defaults; restore its key to the SSOT table that emits it",
                "line 3: MIOS_A_K / MIOS_B_K is keep-distinct without a reason -- say why either can change without the other becoming wrong",
                "line 4: MIOS_B_K / MIOS_A_K is already registered on line 3 -- one pair, one row",
                "MIOS_A_K == MIOS_FREE == 'x9' but MIOS_FREE traces to no SSOT declaration, so nothing shows the two are distinct facts",
                "MIOS_A_K and MIOS_A_K both carry a.k -- one declaration under two names is an alias (derive), never keep-distinct",
            ]),
            ("two spellings kept distinct", pair, "[ports]\nagent_pipe = 8470\n", named, distinct("MIOS_PORTS_AGENT_PIPE MIOS_AGENT_PIPE_PORT"), "".into(), &[
                "MIOS_PORTS_AGENT_PIPE and MIOS_AGENT_PIPE_PORT both carry ports.agent_pipe -- one declaration under two names is an alias (derive), never keep-distinct",
            ]),
            ("a delete pair that diverged", pair, DECLARED, "T_A=1\nT_B=2", row("T_A T_B", "delete"), "".into(), &[
                "T_A='1' != T_B='2' (disposition=delete: MUST be equal -- silent SSOT divergence)",
            ]),
            ("neither side emitted", pair, DECLARED, "T_C=1", row("T_A T_B", "derive"), "".into(), &[
                "T_A is registered (T_A -> T_B, derive) but the resolver does not emit it -- its consumers take their inline defaults; restore its key to the SSOT table that emits it",
                "T_B is registered (T_A -> T_B, derive) but the resolver does not emit it -- its consumers take their inline defaults; restore its key to the SSOT table that emits it",
            ]),
            ("a family names no variable", pair, DECLARED, "T_C=1", row("T_ U_", "derive"), "".into(), one_pair),
            ("an unknown disposition", pair, DECLARED, ab, row("MIOS_A_K MIOS_B_K", "derived"), "".into(), &[
                "line 1: MIOS_A_K / MIOS_B_K has the disposition 'derived', which is none of derive, delete and keep-distinct, so nothing compares the pair",
            ]),
            ("a row of spaces for the pairs", pair, DECLARED, ab, "# note\nMIOS_A_K MIOS_B_K derive\n".into(), "".into(), &[
                "cannot run: ROOT/usr/share/mios/reference/value-aliases.tsv line 2: expected canonical, alias and disposition separated by tabs",
            ]),
            ("a row of spaces for the ledger", dup, DECLARED, ab, "MIOS_A_K\tMIOS_B_K\t\n".into(), none.into(), &[
                "cannot run: ROOT/usr/share/mios/reference/value-aliases.tsv line 1: expected canonical, alias and disposition separated by tabs",
            ]),
            ("no pair registered", pair, DECLARED, ab, "# note\n".into(), "".into(), &[
                "cannot run: usr/share/mios/reference/value-aliases.tsv registers no pair",
            ]),
            ("pairs that trace to nothing", pair, "", ab, a_b.clone(), "".into(), &[
                "cannot run: keep-distinct rows cannot be verified: the SSOT layers of ROOT declare no name",
            ]),
            ("no tool and no table", pair, DECLARED, ABSENT, ABSENT.into(), "".into(), &[
                "cannot run: value-alias subject missing: usr/libexec/mios/mios-env-snapshot, usr/share/mios/reference/value-aliases.tsv",
            ]),
            ("an empty environment for the pairs", pair, DECLARED, "", a_b.clone(), "".into(), &[
                "cannot run: mios-env-snapshot printed no name, so no pair can be compared",
            ]),
            ("a failing tool for the pairs", pair, DECLARED, exits, a_b, "".into(), &[
                "cannot run: mios-env-snapshot exited 3 -- no alias corpus was produced: broken",
            ]),
            ("undecodable values", pair, DECLARED, "#!/bin/bash\nprintf 'MIOS_A_K=\\377\\nMIOS_B_K=\\376\\n'\n", row("MIOS_A_K MIOS_B_K", "derive"), "".into(), &[
                "cannot run: mios-env-snapshot printed no readable environment: invalid utf-8 sequence of 1 bytes from index 9",
            ]),
        ];
        let mut wrong = Vec::new();
        for (name, check, ssot, env, aliases, ledger, want) in rows {
            let (_tmp, ctx) = tree(ssot, env, &aliases, &ledger);
            let got = outcome(check, &ctx);
            if got != want {
                wrong.push(format!("{name}: got {got:#?}, want {want:#?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// The shipped registry over the shipped mios.toml, then with [pgvector] keys that moved into
    /// the table after it, as when a header opens in the middle of a table.
    #[test]
    fn keys_a_lost_header_stranded_are_named_by_variable() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let aliases = text(&root.join(ALIASES)).unwrap();
        let shipped = text(&root.join(SSOT)).unwrap();
        let run = |ssot: &str| {
            let (_tmp, ctx) = tree(ssot, "", &aliases, "");
            let merged = mios_resolver::resolve_projection(&ctx.root).unwrap();
            let offset = mios_resolver::stack_offset_of(&merged);
            let env: String = mios_resolver::emit::build_exports_map(&merged, offset)
                .into_iter()
                .map(|(name, value)| {
                    format!(
                        "{name}={}\n",
                        value.replace('\\', "\\\\").replace('\n', "\\n")
                    )
                })
                .collect();
            let printing = format!("cat <<'END'\n{env}END\n");
            std::fs::write(ctx.root.join(SNAPSHOT), printing).unwrap();
            value_aliases(&ctx)
        };
        // The registry's own drift is the check's to report; here only the move may add a finding.
        let control = run(&shipped);
        assert_eq!(control.cannot_run, None);

        let from = shipped.find("\nrls_enable ").unwrap() + 1;
        let last = from + shipped[from..].find("\nlisten_loopback ").unwrap() + 1;
        let to = last + shipped[last..].find('\n').unwrap() + 1;
        let moved = &shipped[from..to];
        let anchor = "\nfallback_to_online = true\n";
        let rest = format!("{}{}", &shipped[..from], &shipped[to..]);
        assert_eq!(rest.matches(anchor).count(), 1, "this fixture is stale");
        let stranded = run(&rest.replace(anchor, &format!("{anchor}{moved}")));
        for name in ["HNSW_ITERATIVE_SCAN", "POOL_ENABLE", "RLS_ENABLE"] {
            let named = |check: &Check| {
                let start = format!("MIOS_PGVECTOR_{name} is registered");
                check.findings.iter().any(|f| f.starts_with(&start))
            };
            assert!(!named(&control), "{name} is reported while in its table");
            assert!(named(&stranded), "{name} is not reported");
        }
    }
}
