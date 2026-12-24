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
# automation/98-drift-checks.sh::check_no_duplicate_value_key (WS-GUP task_2063).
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
    let rows = rows(&body, |line| line.trim_start().starts_with('#'));
    Ok(rows.into_iter().filter_map(parse).collect())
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
    let rows = alias_rows(&table)?;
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
        if matches!(disposition.as_str(), "derive" | "delete") && va != vb {
            bad.push(format!(
                "{a}={} != {b}={} (disposition={disposition}: MUST be equal -- silent SSOT divergence)",
                repr_str(va),
                repr_str(vb)
            ));
        }
        if !row.keep_distinct() {
            continue;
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
    use super::*;

    const REASON: &str = "# a priority level and a ceiling that agree by accident";

    /// A tree declaring `[a] k`, `[b] k` and `[c] k`, whose snapshot tool prints `env`.
    fn tree(env: &str, aliases: &str, ledger: &str) -> (tempfile::TempDir, Ctx) {
        let tmp = tempfile::tempdir().unwrap();
        for (path, body) in [
            (SSOT, "[a]\nk = \"x9\"\n[b]\nk = \"x9\"\n[c]\nk = \"x9\"\n"),
            (SNAPSHOT, &format!("cat <<'END'\n{env}\nEND\n")),
            (ALIASES, aliases),
            (BASELINE, ledger),
        ] {
            let path = tmp.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        let root = tmp.path().to_owned();
        (tmp, Ctx { root, args: vec![] })
    }

    #[test]
    fn a_shared_value_is_a_finding_until_ledger_or_reason_covers_it() {
        let env = "MIOS_A_K=x9\nMIOS_B_K=x9\nMIOS_ROOT_A=/\nMIOS_ROOT_B=/";
        let (_tmp, ctx) = tree(env, "", "#!ceiling\t0\n");
        assert_eq!(
            no_duplicate_value_key(&ctx).findings,
            [
                "NEW duplicate-value group, not on the ratchet ledger: 'x9' is declared by MIOS_A_K, MIOS_B_K -- collapse it to one declaration, or, only if they are distinct facts, register the pair keep-distinct with its reason in value-aliases.tsv",
                "duplicate-value group count 1 EXCEEDS the ratchet ceiling 0 -- collapse the new duplicate instead of raising the ceiling",
                "resolver emitted 4 MIOS_* keys forming 1 non-exempt duplicate-value groups (0 more explained by keep-distinct rows); ledger declares 0",
            ]
        );
        let row = format!("MIOS_A_K\tMIOS_B_K\tkeep-distinct\t{REASON}\n");
        let (_tmp, ctx) = tree(env, &row, "#!ceiling\t0\n");
        let check = no_duplicate_value_key(&ctx);
        assert!(check.findings.is_empty() && check.cannot_run.is_none());
        assert_eq!(check.summary, "0 groups at ceiling 0; 1 coincidental groups explained by value-aliases.tsv keep-distinct rows");
    }

    #[test]
    fn a_ledger_row_that_no_longer_matches_is_a_finding() {
        let env = "MIOS_A_K=x9\nMIOS_B_K=x9";
        let ledger = "#!ceiling\t1\nx9\t2\tMIOS_A_K,MIOS_C_K\n\\#gone\t2\tMIOS_P,MIOS_Q\n";
        let (_tmp, ctx) = tree(env, "", ledger);
        assert_eq!(
            no_duplicate_value_key(&ctx).findings[..3],
            [
                "group 'x9' GREW: MIOS_B_K now also declare it",
                "ledger records a group for '#gone' that no longer exists -- tighten the ledger",
                "group 'x9' SHRANK: MIOS_C_K no longer resolve to it -- tighten the ledger",
            ]
        );
    }

    #[test]
    fn a_regenerated_ledger_is_clean_and_keeps_its_header() {
        let env = "MIOS_A_K=x9\nMIOS_B_K=x9\nMIOS_P=# a\\tb\nMIOS_Q=# a\\tb\nMIOS_R=# a\\tb";
        let (tmp, ctx) = tree(env, "", "# kept\n#!ceiling\t7\nold\t1\tMIOS_Z\n");
        duplicates(&ctx, true).unwrap();
        let ledger = std::fs::read_to_string(tmp.path().join(BASELINE)).unwrap();
        assert_eq!(
            ledger,
            "# kept\n#!ceiling\t2\n\\# a\\\\tb\t3\tMIOS_P,MIOS_Q,MIOS_R\nx9\t2\tMIOS_A_K,MIOS_B_K\n"
        );
        assert!(duplicates(&ctx, false).unwrap().findings.is_empty());
    }

    #[test]
    fn a_registered_pair_must_be_emitted_and_mean_what_it_says() {
        let env = "MIOS_A_K=x9\nMIOS_B_K=x9\nMIOS_FREE=x9\nMIOS_OTHER=2";
        let clean = format!("# note\nMIOS_A_K\tMIOS_B_K\tkeep-distinct\t{REASON}\nMIOS_A_K\tMIOS_FREE\tderive\nT_\tU_\tderive\n");
        let (_tmp, ctx) = tree(env, &clean, "");
        let check = value_aliases(&ctx);
        assert!(check.findings.is_empty() && check.cannot_run.is_none());

        let broken = format!("MIOS_A_K\tMIOS_OTHER\tderive\nMIOS_A_K\tMIOS_GONE\tderive\nMIOS_A_K\tMIOS_B_K\tkeep-distinct\nMIOS_B_K\tMIOS_A_K\tderive\nMIOS_A_K\tMIOS_FREE\tkeep-distinct\t{REASON}\nMIOS_A_K\tMIOS_A_K\tkeep-distinct\t{REASON}\n");
        let (_tmp, ctx) = tree(env, &broken, "");
        assert_eq!(
            value_aliases(&ctx).findings,
            [
                "MIOS_A_K='x9' != MIOS_OTHER='2' (disposition=derive: MUST be equal -- silent SSOT divergence)",
                "MIOS_GONE is registered (MIOS_A_K -> MIOS_GONE, derive) but the resolver does not emit it -- its consumers take their inline defaults; restore its key to the SSOT table that emits it",
                "line 3: MIOS_A_K / MIOS_B_K is keep-distinct without a reason -- say why either can change without the other becoming wrong",
                "line 4: MIOS_B_K / MIOS_A_K is already registered on line 3 -- one pair, one row",
                "MIOS_A_K == MIOS_FREE == 'x9' but MIOS_FREE traces to no SSOT declaration, so nothing shows the two are distinct facts",
                "MIOS_A_K and MIOS_A_K both carry a.k -- one declaration under two names is an alias (derive), never keep-distinct",
            ]
        );
    }

    #[test]
    fn an_environment_that_cannot_be_read_is_never_clean() {
        let (tmp, ctx) = tree("", "", "#!ceiling\t0\n");
        assert!(no_duplicate_value_key(&ctx).cannot_run.is_some());
        std::fs::write(tmp.path().join(SNAPSHOT), "echo broken >&2\nexit 3\n").unwrap();
        assert_eq!(
            value_aliases(&ctx).cannot_run.as_deref(),
            Some("mios-env-snapshot exited 3 -- no alias corpus was produced: broken")
        );
        assert!(no_duplicate_value_key(&ctx).cannot_run.is_some());
        let undecodable = "printf 'MIOS_A_K=\\377\\nMIOS_B_K=\\376\\n'\n";
        std::fs::write(tmp.path().join(SNAPSHOT), undecodable).unwrap();
        std::fs::write(tmp.path().join(ALIASES), "MIOS_A_K\tMIOS_B_K\tderive\n").unwrap();
        assert!(value_aliases(&ctx).cannot_run.is_some());
    }
}
