// AI-hint: mios-dup-report: groups the resolved MIOS_* environment by value, classifies each group, and proposes value-aliases.tsv rows for the known alias families.
// AI-related: usr/libexec/mios/mios-env-snapshot, usr/share/mios/reference/value-aliases.tsv, usr/share/mios/reference/value-dup-report.tsv
use super::support::text_lossy;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const CHECKS: &[super::Named] = &[];
pub const TOOLS: &[super::Tool] = &[("mios-dup-report", main)];

const USAGE: &str = "\
usage: mios-dup-report [options]

Measure MIOS_* value duplication and propose value-aliases.tsv rows.

  --snapshot FILE       read KEY=VALUE lines from FILE ('-' for stdin) instead of the resolver
  --snapshot-cmd CMD    shell command that emits the snapshot on stdout
  --aliases FILE        existing value-aliases.tsv (default: auto-detect)
  --root DIR            repo root (default: the current directory)
  --section {a,b,all}   section(s) to print (default: all)
  --tsv                 render section (a) as 4-column TSV
  --write-tsv [PATH]    regenerate the section-(a) TSV artifact and exit (no stdout report)
  --min-count N         minimum group size for section (a) (default: 2)
  --max-keys N          cap keys listed per group (0 = unlimited, default: 12)
  --include-unset       list all members of the empty-value group
  -h, --help            show this help
";

const SNAPSHOT_REL: &str = "usr/libexec/mios/mios-env-snapshot";
const DEFAULT_TSV_REL: &str = "usr/share/mios/reference/value-dup-report.tsv";
const ALIAS_MAPS: [&str; 3] = [
    "usr/share/mios/reference/value-aliases.tsv",
    "usr/share/mios/value-aliases.tsv",
    "reference/value-aliases.tsv",
];
/// Launcher tables that point many names at one target on purpose.
const FIND_ALIAS_PREFIX: &str = "MIOS_FIND_ALIASES_";

/// Alias families; a family's number is its position, from 1.
const FAMILIES: [&str; 13] = [
    "PORTS_<X> = PORT_<X> = <X>_PORT ; [ports]-native plural PORTS_ chosen canonical (audit 4.2)",
    "SERVICES_<svc>_* = <svc>_* (UID/GID/USER)",
    "PGVECTOR_* = PG_* ; *_USER is a keep-distinct false-friend (audit 4.1)",
    "ROUTING_* = bare * (NL routing phrase lists)",
    "STORAGE_CEPHFS_* = CEPHFS_*",
    "A2O_* = FRONTIER_* (lane/orchestration under two plane names)",
    "PATHS_* = bare * (filesystem paths)",
    "COLORS_ANSI_<n> = ANSI_<n> (theme projection)",
    "COLORS_<role> = COLOR_<role>",
    "ENV_MIOS_URL_* = URL_* (repo/download URLs)",
    "EDITIONS_..._MINI_* = MINI_* ; base MINI is source, editions re-emit (canonical=MINI)",
    "WSL2_DESKTOP_COMPAT_* = WSLG_* (GDK/QT backend)",
    "*_TIMEOUT_SECONDS = *_TIMEOUT_S ; house style *_TIMEOUT_S chosen canonical",
];

/// Families that differ by prefix alone: (family, canonical prefix, alias prefix). `normalize`
/// applies them in this order, one after another.
const PREFIXES: [(usize, &str, &str); 10] = [
    (8, "MIOS_COLORS_ANSI_", "MIOS_ANSI_"),
    (9, "MIOS_COLORS_", "MIOS_COLOR_"),
    (2, "MIOS_SERVICES_", "MIOS_"),
    (3, "MIOS_PGVECTOR_", "MIOS_PG_"),
    (4, "MIOS_ROUTING_", "MIOS_"),
    (5, "MIOS_STORAGE_CEPHFS_", "MIOS_CEPHFS_"),
    (6, "MIOS_A2O_", "MIOS_FRONTIER_"),
    (7, "MIOS_PATHS_", "MIOS_"),
    (10, "MIOS_ENV_MIOS_URL_", "MIOS_URL_"),
    (12, "MIOS_WSL2_DESKTOP_COMPAT_", "MIOS_WSLG_"),
];

type Env = BTreeMap<String, String>;

struct Options {
    snapshot: Option<String>,
    snapshot_cmd: Option<String>,
    aliases: Option<PathBuf>,
    root: PathBuf,
    section: String,
    tsv: bool,
    /// The outer level is the flag, the inner one its optional path.
    write_tsv: Option<Option<PathBuf>>,
    min_count: usize,
    max_keys: usize,
    include_unset: bool,
}

fn main(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{USAGE}");
        return 0;
    }
    let done = parse(args)
        .map_err(|e| format!("{USAGE}mios-dup-report: error: {e}"))
        .and_then(|o| {
            let report = run(&o).map_err(|e| format!("[mios-dup-report] ERROR: {e}"))?;
            let written = std::io::stdout().write_all(report.as_bytes());
            written.map_err(|e| format!("[mios-dup-report] ERROR: stdout: {e}"))
        });
    match done {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            2
        }
    }
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        snapshot: None,
        snapshot_cmd: None,
        aliases: None,
        root: ".".into(),
        section: "all".into(),
        tsv: false,
        write_tsv: None,
        min_count: 2,
        max_keys: 12,
        include_unset: false,
    };
    let mut rest = args.iter().peekable();
    while let Some(arg) = rest.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let value = match flag {
            "--tsv" | "--include-unset" => inline,
            "--write-tsv" => inline.or_else(|| rest.next_if(|a| !a.starts_with('-')).cloned()),
            _ => inline.or_else(|| rest.next_if(|a| !a.starts_with("--")).cloned()),
        };
        let given = || {
            let value = value.clone();
            value.ok_or_else(|| format!("argument {flag}: expected one argument"))
        };
        let count = || {
            let n = given()?;
            n.parse()
                .map_err(|_| format!("argument {flag}: invalid int value: '{n}'"))
        };
        match flag {
            "--tsv" if value.is_none() => o.tsv = true,
            "--include-unset" if value.is_none() => o.include_unset = true,
            "--write-tsv" => o.write_tsv = Some(value.map(PathBuf::from)),
            // An empty value is the same as leaving the flag out.
            "--snapshot" => o.snapshot = Some(given()?).filter(|v| !v.is_empty()),
            "--snapshot-cmd" => o.snapshot_cmd = Some(given()?).filter(|v| !v.is_empty()),
            "--aliases" => o.aliases = Some(given()?).filter(|v| !v.is_empty()).map(Into::into),
            "--root" => o.root = given()?.into(),
            "--min-count" => o.min_count = count()?,
            "--max-keys" => o.max_keys = count()?,
            "--section" => {
                o.section = given()?;
                if !["a", "b", "all"].contains(&o.section.as_str()) {
                    return Err(format!(
                        "argument --section: invalid choice: '{}' (choose from 'a', 'b', 'all')",
                        o.section
                    ));
                }
            }
            _ => return Err(format!("unrecognized arguments: {arg}")),
        }
    }
    Ok(o)
}

/// What goes to stdout.
fn run(o: &Options) -> Result<String, String> {
    let root = std::path::absolute(&o.root).map_err(|e| format!("{}: {e}", o.root.display()))?;
    let detected = || {
        ALIAS_MAPS
            .iter()
            .map(|m| root.join(m))
            .find(|m| m.is_file())
    };
    let aliases = match o.aliases.clone().or_else(detected) {
        Some(path) => Aliases::parse(&read(&path)?),
        None => Aliases::default(),
    };
    let env = parse_env(&snapshot(o, &root)?);
    if env.is_empty() {
        return Err("snapshot produced no MIOS_* keys.".into());
    }
    let groups = groups(&env, o.min_count);
    if let Some(path) = &o.write_tsv {
        let dest = path.clone().unwrap_or_else(|| root.join(DEFAULT_TSV_REL));
        let dir = dest.parent().map_or(Ok(()), std::fs::create_dir_all);
        dir.and_then(|()| std::fs::write(&dest, tsv(&groups)))
            .map_err(|e| format!("{}: {e}", dest.display()))?;
        eprintln!(
            "[mios-dup-report] wrote {} ({} duplicate groups)",
            dest.display(),
            groups.len()
        );
        return Ok(String::new());
    }
    Ok(match (o.section.as_str(), o.tsv) {
        ("b", _) => section_b(&env, &aliases),
        (_, true) => tsv(&groups),
        ("a", _) => section_a(&env, &groups, o),
        _ => section_a(&env, &groups, o) + "\n" + &section_b(&env, &aliases),
    })
}

fn read(path: &Path) -> Result<String, String> {
    text_lossy(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn snapshot(o: &Options, root: &Path) -> Result<String, String> {
    if let Some(file) = &o.snapshot {
        if file != "-" {
            return read(Path::new(file));
        }
        let mut bytes = Vec::new();
        let read = std::io::stdin().read_to_end(&mut bytes);
        read.map_err(|e| format!("stdin: {e}"))?;
        return Ok(String::from_utf8_lossy(&bytes).into_owned());
    }
    let (program, args) = match &o.snapshot_cmd {
        Some(line) => ("/bin/sh", vec!["-c", line.as_str()]),
        None => ("bash", vec![SNAPSHOT_REL]),
    };
    let mut command = Command::new(program);
    // The command may be a filter over this program's own stdin.
    command.args(args).current_dir(root).stdin(Stdio::inherit());
    let out = command.output();
    let out = out.map_err(|e| {
        format!(
            "could not launch the resolver ({e}).\n  Provide a pre-captured snapshot with --snapshot FILE, or --snapshot-cmd CMD."
        )
    })?;
    if !out.status.success() {
        return Err(format!(
            "snapshot command exited {}.\n{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn parse_env(text: &str) -> Env {
    // The line boundaries of Python's str.splitlines: a value may carry any of them.
    text.split(|c| matches!(c, '\n'..='\r' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'))
        .filter(|line| line.starts_with("MIOS_"))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

/// The pairs value-aliases.tsv already declares, whatever their disposition.
#[derive(Default)]
struct Aliases {
    pairs: HashSet<(String, String)>,
    /// Rows whose two names both end in `_` cover every key under those prefixes.
    prefixes: Vec<(String, String)>,
}

impl Aliases {
    fn parse(text: &str) -> Aliases {
        let mut aliases = Aliases::default();
        for line in text
            .split(['\n', '\r'])
            .filter(|l| !l.trim_start().starts_with('#'))
        {
            let mut fields = line.split('\t').map(|f| f.trim().to_owned());
            let (Some(canon), Some(alias)) = (fields.next(), fields.next()) else {
                continue;
            };
            if canon.is_empty() || alias.is_empty() {
                continue;
            }
            if canon.ends_with('_') && alias.ends_with('_') {
                aliases.prefixes.push((canon, alias));
            } else {
                aliases.pairs.insert((canon, alias));
            }
        }
        aliases
    }

    fn declare(&self, a: &str, b: &str) -> bool {
        let one_way = |a: &str, b: &str| {
            self.pairs.contains(&(a.to_owned(), b.to_owned()))
                || self.prefixes.iter().any(|(canon, alias)| {
                    let tail = a.strip_prefix(canon.as_str());
                    tail.is_some() && tail == b.strip_prefix(alias.as_str())
                })
        };
        one_way(a, b) || one_way(b, a)
    }
}

/// The base key an edition's `_MINI_` key repeats.
fn edition_base(key: &str) -> Option<String> {
    let (_, name) = key
        .strip_prefix("MIOS_EDITIONS_")?
        .split_once("_MINI_")
        .filter(|(_, name)| !name.is_empty())?;
    Some(format!("MIOS_METAL_{name}"))
}

fn short_timeout(key: &str) -> Option<String> {
    let stem = key.strip_suffix("_TIMEOUT_SECONDS")?;
    Some(format!("{stem}_TIMEOUT_S"))
}

/// One stem for every spelling of a fact the families know; distinct facts that merely share a
/// value keep distinct stems.
fn normalize(key: &str) -> String {
    let mut key = key.to_owned();
    for (_, canon, alias) in PREFIXES {
        if let Some(tail) = key.strip_prefix(canon) {
            key = format!("{alias}{tail}");
        }
    }
    if !key.starts_with("MIOS_PORTS_") {
        // `MIOS_PORT` itself is a port with an empty name.
        let suffixed = key.strip_suffix("_PORT");
        let name = key
            .strip_prefix("MIOS_PORT_")
            .or(suffixed.map(|k| k.strip_prefix("MIOS_").unwrap_or("")));
        if let Some(name) = name {
            key = format!("MIOS_PORTS_{name}");
        }
    }
    let key = edition_base(&key).unwrap_or(key);
    short_timeout(&key).unwrap_or(key)
}

/// Whether a value looks like a path, URL, image or model reference, list or colour.
fn is_structured(value: &str) -> bool {
    let hex = value
        .strip_prefix('#')
        .is_some_and(|h| (3..=8).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_hexdigit()));
    hex || value.contains(['/', ',', ':'])
        || ["${", ".io", ".com", ".org"]
            .iter()
            .any(|t| value.contains(t))
}

fn classify(value: &str, keys: &[&str]) -> &'static str {
    if value.is_empty() {
        "unset-default"
    } else if keys.iter().all(|k| k.starts_with(FIND_ALIAS_PREFIX)) {
        "intentional-many-to-one"
    } else if keys
        .iter()
        .map(|k| normalize(k))
        .collect::<HashSet<_>>()
        .len()
        == 1
    {
        "true-alias"
    } else {
        "distinct-fact"
    }
}

struct Group<'a> {
    value: &'a str,
    keys: Vec<&'a str>,
    class: &'static str,
}

/// Keys sharing a value, largest group first.
fn groups(env: &Env, min_count: usize) -> Vec<Group<'_>> {
    let mut by_value: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (key, value) in env {
        by_value.entry(value).or_default().push(key);
    }
    let mut groups: Vec<_> = by_value
        .into_iter()
        .filter(|(_, keys)| keys.len() >= min_count)
        .map(|(value, keys)| Group {
            value,
            class: classify(value, &keys),
            keys,
        })
        .collect();
    groups.sort_by_key(|g| std::cmp::Reverse(g.keys.len()));
    groups
}

fn oneline(value: &str) -> String {
    value.replace('\t', "\\t")
}

fn tsv(groups: &[Group]) -> String {
    let mut out = String::from("Value\tCount\tClassification\tKeys\n");
    for Group { value, keys, class } in groups {
        let value = match *value {
            "" => "(EMPTY)".to_owned(),
            value => oneline(value),
        };
        out += &format!("{value}\t{}\t{class}\t{}\n", keys.len(), keys.join(","));
    }
    out
}

fn section_a(env: &Env, groups: &[Group], o: &Options) -> String {
    let distinct = env.values().collect::<HashSet<_>>().len();
    let in_groups: usize = groups.iter().map(|g| g.keys.len()).sum();
    let empty = env.values().filter(|v| v.is_empty()).count();
    let classes = [
        "true-alias",
        "distinct-fact",
        "intentional-many-to-one",
        "unset-default",
    ]
    .map(|c| format!("{c}={}", groups.iter().filter(|g| g.class == c).count()))
    .join(", ");
    let mut out = format!(
        "\
# ==================================================================
# (a) MIOS_* value-duplication groups  (source: live resolver snapshot)
# ------------------------------------------------------------------
# total keys resolved      : {}
# distinct values          : {distinct}
# groups with >= {} keys    : {}  ({in_groups} keys)
# keys resolving to empty  : {empty}  (unset-default)
# group classes            : {classes}
#
# class legend: true-alias = every key collapses to one canonical stem under the 13
#   systematic families (a safe mechanical collapse exists); distinct-fact =
#   independently-configurable facts that merely coincide (a [review] hint marks
#   structured values worth a human semantic-alias check); intentional-many-to-one =
#   launcher alias tables (by design); unset-default = empty vendor-layer value.
# ==================================================================
",
        env.len(),
        o.min_count,
        groups.len()
    );
    for Group { value, keys, class } in groups {
        let (mut shown, mut more) = (keys.as_slice(), String::new());
        if o.max_keys > 0 && keys.len() > o.max_keys {
            shown = &keys[..o.max_keys];
            let how = if value.is_empty() && !o.include_unset {
                "; --include-unset for all"
            } else {
                ""
            };
            more = format!("  (+{} more{how})", keys.len() - o.max_keys);
        }
        let hint = if *class == "distinct-fact" && is_structured(value) {
            "  [review: structured value shared across unrelated stems -- possible semantic alias]"
        } else {
            ""
        };
        let quoted = match *value {
            "" => "`(empty)`".to_owned(),
            value => format!("`{}`", oneline(value)),
        };
        out += &format!(
            "\n{quoted:<26} count={:<4} class={class}{hint}\n    {}{more}\n",
            keys.len(),
            shown.join(", ")
        );
    }
    out
}

/// (canonical, alias) pairs of one family whose two keys are both in the snapshot.
fn family_pairs(family: usize, env: &Env) -> BTreeSet<(String, String)> {
    let mut pairs = BTreeSet::new();
    for key in env.keys() {
        let candidates = match family {
            1 => match key.strip_prefix("MIOS_PORTS_") {
                Some(name) => ["MIOS_PORT_".to_owned() + name, format!("MIOS_{name}_PORT")]
                    .map(|alias| (key.clone(), alias))
                    .to_vec(),
                None => Vec::new(),
            },
            11 => Vec::from_iter(edition_base(key).map(|canon| (canon, key.clone()))),
            13 => Vec::from_iter(short_timeout(key).map(|canon| (canon, key.clone()))),
            // The first prefix that fits, so an ANSI colour is not also a colour role.
            _ => Vec::from_iter(
                PREFIXES
                    .iter()
                    .find(|(_, canon, _)| key.starts_with(canon))
                    .filter(|(id, _, _)| *id == family)
                    .map(|(_, canon, alias)| (key.clone(), key.replacen(canon, alias, 1))),
            ),
        };
        pairs.extend(
            candidates
                .into_iter()
                .filter(|(canon, alias)| env.contains_key(canon) && env.contains_key(alias)),
        );
    }
    pairs
}

fn section_b(env: &Env, aliases: &Aliases) -> String {
    let mut out = String::from(
        "\
# ==================================================================
# (b) Candidate value-aliases.tsv rows  (canonical<TAB>alias<TAB>derive)
# ------------------------------------------------------------------
# NEW pairs only: every pair below exists in the snapshot and is NOT already declared
# (concrete or prefix-wildcard) in the loaded map. Append the 'derive' rows after
# review; each is then enforced by 98-drift-checks.sh::check_value_aliases.
# 'REVIEW' lines are alias-shaped pairs whose values DISAGREE -- a false-friend to pin
# keep-distinct, or a silent SSOT drift to fix (audit section 4.1). Orientation:
# canonical (col 1) = SSOT-source spelling; review before committing.
# ==================================================================
",
    );
    let (mut derived, mut reviewed, mut mapped) = (0, 0, 0);
    for (i, note) in FAMILIES.iter().enumerate() {
        let (mut derive, mut review) = (Vec::new(), Vec::new());
        for (canon, alias) in family_pairs(i + 1, env) {
            let (cv, av) = (&env[&canon], &env[&alias]);
            if aliases.declare(&canon, &alias) {
                mapped += 1;
            } else if cv == av {
                derive.push(format!("{canon}\t{alias}\tderive\n"));
            } else {
                review.push(format!(
                    "# REVIEW  {canon}='{}'  !=  {alias}='{}'  (values differ -- keep-distinct or SSOT drift)\n",
                    oneline(cv),
                    oneline(av)
                ));
            }
        }
        derived += derive.len();
        reviewed += review.len();
        if derive.is_empty() && review.is_empty() {
            continue;
        }
        derive.sort_unstable();
        review.sort_unstable();
        out += &format!("\n# --- family {}: {note} ---\n", i + 1);
        out.extend(derive.into_iter().chain(review));
    }
    out + &format!(
        "\n# ------------------------------------------------------------------\n# candidate derive rows: {derived}   review(divergent) pairs: {reviewed}   already-mapped skipped: {mapped}\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(root: &Path, args: &[&str]) -> Result<String, String> {
        let mut args: Vec<_> = args.iter().map(|a| (*a).to_owned()).collect();
        args.extend(["--root".to_owned(), root.display().to_string()]);
        run(&parse(&args)?)
    }

    fn tree(snapshot: &str, aliases: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for (rel, text) in [(SNAPSHOT_REL, snapshot), (ALIAS_MAPS[0], aliases)] {
            let path = tmp.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        tmp
    }

    const SNAPSHOT: &str = "cat <<'E'
MIOS_PORTS_WEB=80
MIOS_WEB_PORT=80
MIOS_PORT_WEB=81
MIOS_SERVICES_X_UID=7
MIOS_X_UID=7
MIOS_X_GID=7
MIOS_PGVECTOR_DB=m
MIOS_PG_DB=m
MIOS_COLORS_ANSI_1=#fff
MIOS_COLOR_ANSI_1=#fff
MIOS_EDITIONS_A_MINI_K=v
MIOS_METAL_K=v
MIOS_TIMEOUT_SECONDS=3
MIOS_TIMEOUT_S=3
MIOS_FIND_ALIASES_A=/bin/a
MIOS_FIND_ALIASES_B=/bin/a
MIOS_E1=
MIOS_E2=
OTHER=80
E
";

    #[test]
    fn groups_are_classified_by_stem() {
        let tmp = tree(SNAPSHOT, "");
        assert_eq!(
            report(tmp.path(), &["--tsv"]).unwrap(),
            "Value\tCount\tClassification\tKeys
7\t3\tdistinct-fact\tMIOS_SERVICES_X_UID,MIOS_X_GID,MIOS_X_UID
(EMPTY)\t2\tunset-default\tMIOS_E1,MIOS_E2
#fff\t2\tdistinct-fact\tMIOS_COLORS_ANSI_1,MIOS_COLOR_ANSI_1
/bin/a\t2\tintentional-many-to-one\tMIOS_FIND_ALIASES_A,MIOS_FIND_ALIASES_B
3\t2\ttrue-alias\tMIOS_TIMEOUT_S,MIOS_TIMEOUT_SECONDS
80\t2\ttrue-alias\tMIOS_PORTS_WEB,MIOS_WEB_PORT
m\t2\ttrue-alias\tMIOS_PGVECTOR_DB,MIOS_PG_DB
v\t2\ttrue-alias\tMIOS_EDITIONS_A_MINI_K,MIOS_METAL_K
"
        );
        let text = report(tmp.path(), &["--section=a", "--max-keys", "1"]).unwrap();
        assert!(text.contains(
            "\n`(empty)`                  count=2    class=unset-default\n    MIOS_E1  (+1 more; --include-unset for all)\n"
        ));
        assert!(text.contains(
            "\n`#fff`                     count=2    class=distinct-fact  [review: structured value shared across unrelated stems -- possible semantic alias]\n    MIOS_COLORS_ANSI_1  (+1 more)\n"
        ));
    }

    #[test]
    fn only_undeclared_pairs_are_proposed() {
        let tmp = tree(
            SNAPSHOT,
            "# map\nMIOS_PG_\tMIOS_PGVECTOR_\tderive\nMIOS_X_UID\tMIOS_SERVICES_X_UID\n",
        );
        let text = report(tmp.path(), &["--section", "b"]).unwrap();
        let rows = text.split_once("before committing.\n").unwrap().1;
        assert_eq!(
            rows,
            "# ==================================================================

# --- family 1: PORTS_<X> = PORT_<X> = <X>_PORT ; [ports]-native plural PORTS_ chosen canonical (audit 4.2) ---
MIOS_PORTS_WEB\tMIOS_WEB_PORT\tderive
# REVIEW  MIOS_PORTS_WEB='80'  !=  MIOS_PORT_WEB='81'  (values differ -- keep-distinct or SSOT drift)

# --- family 11: EDITIONS_..._MINI_* = MINI_* ; base MINI is source, editions re-emit (canonical=MINI) ---
MIOS_METAL_K\tMIOS_EDITIONS_A_MINI_K\tderive

# --- family 13: *_TIMEOUT_SECONDS = *_TIMEOUT_S ; house style *_TIMEOUT_S chosen canonical ---
MIOS_TIMEOUT_S\tMIOS_TIMEOUT_SECONDS\tderive

# ------------------------------------------------------------------
# candidate derive rows: 3   review(divergent) pairs: 1   already-mapped skipped: 2
"
        );
    }

    #[test]
    fn a_snapshot_that_fails_or_is_empty_is_an_error() {
        let tmp = tree("echo gone >&2; exit 3\n", "");
        assert_eq!(
            report(tmp.path(), &[]).unwrap_err(),
            "snapshot command exited 3.\ngone"
        );
        assert_eq!(
            report(tmp.path(), &["--snapshot-cmd", "echo A=1"]).unwrap_err(),
            "snapshot produced no MIOS_* keys."
        );
        assert!(report(tmp.path(), &["--snapshot", "/nonexistent"]).is_err());
    }

    #[test]
    fn a_bare_port_key_and_empty_options_follow_the_defaults() {
        let tmp = tree("printf 'MIOS_PORT=1\\nMIOS_PORT_=1\\n'", "");
        let unset = ["--snapshot=", "--snapshot-cmd=", "--aliases=", "--tsv"];
        let text = report(tmp.path(), &unset).unwrap();
        assert!(text.ends_with("\n1\t2\ttrue-alias\tMIOS_PORT,MIOS_PORT_\n"));
        assert!(report(tmp.path(), &["--snapshot-cmd", "--tsv"]).is_err());
    }

    #[test]
    fn write_tsv_fills_the_tracked_artifact() {
        let tmp = tree(SNAPSHOT, "");
        assert_eq!(report(tmp.path(), &["--write-tsv"]).unwrap(), "");
        assert_eq!(
            std::fs::read_to_string(tmp.path().join(DEFAULT_TSV_REL)).unwrap(),
            report(tmp.path(), &["--tsv"]).unwrap()
        );
    }
}
