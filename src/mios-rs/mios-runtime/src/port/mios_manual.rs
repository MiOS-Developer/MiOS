// AI-hint: Records every source comment in the corpus ledger, moves long ones into the manual, deletes only those that landed there, and renders the derived tables in docs.
// AI-related: usr/libexec/mios/mios-manual, src/mios-rs/mios-runtime/src/shared/mios_comments.rs, usr/share/mios/reference/manual-corpus.tsv, docs/design/doc-generative-documentation.md
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::CString,
    fs,
    io::{ErrorKind, Read, Write},
    path::Path,
    process::Command,
};

use regex::{NoExpand, Regex};
use toml::Value;

use crate::{
    shared::mios_comments::{classify, iter_source_files, lex, Block, Policy, RefIndex, Verdict},
    support::{at, Json, Outcome},
};

pub const TOOLS: &[crate::Tool] = &[("mios-manual", main)];

const LEDGER: &str = "usr/share/mios/reference/manual-corpus.tsv";
const FLOOR: &str = "usr/share/mios/reference/doc-ratchet-floor.tsv";
const HARVEST_DIR: &str = "usr/share/doc/mios/manual/_harvest";
const HARVEST_HEADER: &str = "<!-- AI-hint: Prose harvested out of source comments by `mios-manual harvest`; each passage carries the mios-src anchor that proves which comment it came from. -->\n\n# Harvested notes\n\n";
/// The limit `--class overlong-hint` applies instead of [ai_tag].hint_max_chars.
const OVERLONG_HINT: usize = 260;

// A reader that closes the pipe early must not stop a run between a doc and its ledger row.
macro_rules! say {
    ($($text:tt)*) => {{ let _ = writeln!(std::io::stdout(), $($text)*); }};
}
macro_rules! warn {
    ($($text:tt)*) => {{ let _ = writeln!(std::io::stderr(), $($text)*); }};
}

// ---- command line ----

/// Name, flags, options that take a value, and the summary for --help.
const COMMANDS: &str = "\
ledger|write check||rebuild or verify the corpus ledger
locate|||print the current file:start-end of a ledger SHA12
audit|json stale||census of the comment corpus; --stale also resolves references (slow)
coverage|json write-floor||the two ratchet numbers; --write-floor records the lowest ceiling ever seen
harvest|apply dry-run refresh check|path to class block doc|move a source comment's prose into a doc
check-functions|all|doc path|verify harvested AI-functions lines against source
distill|dry-run||scrape, sanitize and distil comments into the manual
prune|only-landed apply dry-run|path class block|delete a comment that provably landed in a doc
landing|check||verify every pruned block still lands in a doc
rehash|dry-run|from|carry landings across a comment rewrite made since --from (default HEAD)
render|check||splice derived sections into MIOS-GEN markers; --check only reports stale ones";

fn commands() -> impl Iterator<Item = [&'static str; 4]> {
    COMMANDS.lines().map(|line| {
        let mut parts = line.split('|');
        [(); 4].map(|()| parts.next().unwrap_or_default())
    })
}

#[derive(Default)]
struct Args {
    root: String,
    command: &'static str,
    flags: Vec<&'static str>,
    values: HashMap<&'static str, String>,
}

impl Args {
    fn on(&self, flag: &str) -> bool {
        self.flags.contains(&flag)
    }
    fn value(&self, name: &str) -> Option<&str> {
        let value = self.values.get(name).map(String::as_str);
        value.filter(|text| !text.is_empty())
    }
    /// The block is the one --block names, or --block was not given.
    fn wants(&self, block: &Block) -> bool {
        let named = self.value("block");
        named.is_none_or(|sha| block.sha12.starts_with(sha))
    }

    /// Err holds a usage error, or nothing when --help was asked.
    fn parse(words: &[String]) -> Result<Args, Option<String>> {
        let mut args = Args::default();
        let (mut flags, mut options) = ("", "root");
        let mut words = words.iter();
        while let Some(word) = words.next() {
            if matches!(word.as_str(), "-h" | "--help") {
                return Err(None);
            }
            let unknown = || format!("unrecognized arguments: {word}");
            let Some(long) = word.strip_prefix("--") else {
                if args.command.is_empty() {
                    let known = commands().find(|command| command[0] == word);
                    let known = known.ok_or_else(|| format!("no such command: {word}"))?;
                    [args.command, flags, options, _] = known;
                } else if args.command == "locate" && !args.values.contains_key("sha12") {
                    args.values.insert("sha12", word.clone());
                } else {
                    return Err(Some(unknown()));
                }
                continue;
            };
            if let Some(flag) = flags.split_whitespace().find(|flag| *flag == long) {
                args.flags.push(flag);
                continue;
            }
            let inline = long.split_once('=');
            let name = inline.map_or(long, |cut| cut.0);
            let mut options = options.split_whitespace();
            let option = options.find(|option| *option == name).ok_or_else(unknown)?;
            let next = || words.next().filter(|word| !word.starts_with('-')).cloned();
            let value = inline.map(|cut| cut.1.to_owned()).or_else(next);
            let value = value.ok_or_else(|| format!("--{name}: expected one argument"))?;
            args.values.insert(option, value);
        }
        let unnamed = args.command == "locate" && !args.values.contains_key("sha12");
        if unnamed || args.command.is_empty() {
            return Err(Some("a command is required, and a SHA12 for locate".into()));
        }
        args.root = args.values.remove("root").unwrap_or_else(default_root);
        Ok(args)
    }
}

/// MIOS_ROOT, else the tree whose usr/libexec/mios this program was started from.
fn default_root() -> String {
    let named = std::env::var("MIOS_ROOT").unwrap_or_default();
    if !named.is_empty() {
        return named;
    }
    let program = std::env::args_os().next().unwrap_or_default();
    let program = std::path::absolute(program).unwrap_or_default();
    let dir = program.parent().and_then(Path::to_str).unwrap_or_default();
    let root = dir.strip_suffix("/usr/libexec/mios").unwrap_or_default();
    if root.is_empty() { "/" } else { root }.into()
}

pub fn main(words: &[String]) -> i32 {
    let args = match Args::parse(words) {
        Ok(args) => args,
        Err(problem) => {
            let mut usage = "usage: mios-manual [--root ROOT] COMMAND [OPTIONS]\n".to_owned();
            if let Some(problem) = problem {
                warn!("{usage}mios-manual: error: {problem}");
                return 2;
            }
            for [name, flags, options, about] in commands() {
                let flags = flags.split_whitespace().map(|flag| format!(" [--{flag}]"));
                let options = options.split_whitespace();
                let options = options.map(|option| format!(" [--{option} VALUE]"));
                let all: String = options.chain(flags).collect();
                usage += &format!("\n  {name}{all}\n      {about}");
            }
            say!("{usage}");
            return 0;
        }
    };
    let run = match args.command {
        "ledger" => cmd_ledger,
        "locate" => cmd_locate,
        "audit" => cmd_audit,
        "coverage" => cmd_coverage,
        "harvest" => cmd_harvest,
        "check-functions" => cmd_check_functions,
        "distill" => cmd_distill,
        "prune" => cmd_prune,
        "landing" => cmd_landing,
        "rehash" => cmd_rehash,
        _ => cmd_render,
    };
    run(&args).unwrap_or_else(|problem| {
        warn!("{problem}");
        1
    })
}

// ---- files and text ----

fn full(root: &str, rel: &str) -> String {
    Path::new(root).join(rel).to_string_lossy().into_owned()
}

fn read(path: &str) -> Outcome<String> {
    Ok(fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?)
}

fn write(path: &str, text: &str) -> Outcome<()> {
    Ok(fs::write(path, text).map_err(|e| format!("{path}: {e}"))?)
}

/// The file with every line ending as `\n`; bytes that are not UTF-8 are replaced.
fn lossy(path: &str) -> std::io::Result<String> {
    Ok(unix_lines(&String::from_utf8_lossy(&fs::read(path)?)))
}

fn unix_lines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// What a doc holds before a passage is added: nothing when it does not exist yet.
fn doc_text(path: &str) -> Outcome<String> {
    if Path::new(path).is_file() {
        read(path).map(|text| unix_lines(&text))
    } else {
        Ok(String::new())
    }
}

fn append(path: &str, text: &str) -> Outcome<()> {
    if let Some(dir) = Path::new(path).parent() {
        fs::create_dir_all(dir)?;
    }
    let mut options = fs::OpenOptions::new();
    let opened = options.append(true).create(true).open(path);
    let written = opened.and_then(|mut file| file.write_all(text.as_bytes()));
    Ok(written.map_err(|e| format!("{path}: {e}"))?)
}

fn head(text: &str, chars: usize) -> &str {
    let end = text.char_indices().nth(chars);
    end.map_or(text, |(end, _)| &text[..end])
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The names in a directory of the tree, sorted; none when it cannot be read.
fn names_in(root: &str, dir: &str) -> Vec<String> {
    let entries = fs::read_dir(full(root, dir)).into_iter().flatten();
    let names = entries.filter_map(|entry| entry.ok()?.file_name().into_string().ok());
    let mut names: Vec<_> = names.collect();
    names.sort();
    names
}

/// Every .md file below `dir`, relative to `root`; linked directories are not entered.
fn markdown_below(root: &str, dir: &str, found: &mut Vec<String>) {
    for name in names_in(root, dir) {
        let rel = format!("{dir}/{name}");
        let path = full(root, &rel);
        if !Path::new(&path).is_dir() {
            found.extend(name.ends_with(".md").then_some(rel));
        } else if name != ".git" && !Path::new(&path).is_symlink() {
            markdown_below(root, &rel, found);
        }
    }
}

fn git(root: &str, args: &[&str]) -> Outcome<String> {
    let done = Command::new("git").args(["-C", root]).args(args).output()?;
    if !done.status.success() {
        return Err(String::from_utf8_lossy(&done.stderr).trim().into());
    }
    Ok(String::from_utf8(done.stdout)?)
}

/// Tracked paths that match a shell pattern; none when git cannot list them.
/// Matched again here because git ignores case where core.ignorecase is set.
fn tracked(root: &str, pattern: &str) -> Vec<String> {
    let listed = git(root, &["ls-files", "-z", pattern]).unwrap_or_default();
    let paths = listed.split('\0').filter(|path| fits(path, pattern));
    paths.map(str::to_owned).collect()
}

/// `fnmatch.fnmatchcase`: `*` also matches a slash.
fn fits(path: &str, pattern: &str) -> bool {
    let (Ok(glob), Ok(name)) = (CString::new(pattern), CString::new(path)) else {
        return false;
    };
    // SAFETY: both strings end in NUL and outlive the call.
    !path.is_empty()
        && unsafe { libc::fnmatch(glob.as_ptr(), name.as_ptr(), libc::FNM_NOESCAPE) == 0 }
}

// ---- configuration ----

/// The mios.toml of the tree: under usr/share/mios, or at the root of the installer repo.
fn ssot(root: &str) -> Outcome<Value> {
    let shipped = full(root, "usr/share/mios/mios.toml");
    let at_root = full(root, "mios.toml");
    let own = Path::new(&shipped).is_file() || !Path::new(&at_root).is_file();
    let path = if own { shipped } else { at_root };
    Ok(toml::from_str(&read(&path)?).map_err(|e| format!("{path}: {e}"))?)
}

fn policy(root: &str) -> Outcome<Policy> {
    Policy::from_toml(&ssot(root)?)
}

fn rows<'a>(ssot: &'a Value, key: &str) -> &'a [Value] {
    let rows = at(ssot, key).and_then(Value::as_array);
    rows.map_or(&[], Vec::as_slice)
}

/// The texts in a list.
fn texts<'a>(ssot: &'a Value, key: &str) -> impl Iterator<Item = &'a str> {
    rows(ssot, key).iter().filter_map(Value::as_str)
}

/// The entries of a table, in file order.
fn entries<'a>(ssot: &'a Value, key: &str) -> impl Iterator<Item = (&'a String, &'a Value)> {
    let table = at(ssot, key).and_then(Value::as_table);
    table.into_iter().flatten()
}

fn text<'a>(table: &'a Value, key: &str) -> &'a str {
    table.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// A value as a table cell, or `missing`.
fn cell(value: Option<&Value>, missing: &str) -> String {
    match value {
        None => missing.into(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Boolean(on)) => if *on { "True" } else { "False" }.into(),
        Some(other) => other.to_string(),
    }
}

// ---- the ledger ----

const COLUMNS: &str = "path start_line end_line lines words sha12 class reason as stale landed_doc landed_anchor landed_words pruned";
const PATH: usize = 0;
const LINES: usize = 3;
const WORDS: usize = 4;
const SHA: usize = 5;
const LANDED_DOC: usize = 10;
const LANDED_ANCHOR: usize = 11;
const LANDED_WORDS: usize = 12;
const PRUNED: usize = 13;

type Row = [String; PRUNED + 1];

/// Every row, duplicates included. Landing is recorded on the first row of a hash.
#[derive(Default)]
struct Ledger {
    rows: Vec<Row>,
    first: HashMap<String, usize>,
}

impl Ledger {
    fn read(root: &str) -> Outcome<Ledger> {
        let mut ledger = Ledger::default();
        let text = doc_text(&full(root, LEDGER))?;
        for line in text.lines().filter(|line| !line.starts_with('#')) {
            let cells: Vec<String> = line.split('\t').map(str::to_owned).collect();
            if let Ok(row) = Row::try_from(cells) {
                ledger.add(row);
            }
        }
        Ok(ledger)
    }
    fn read_filled(root: &str) -> Outcome<Ledger> {
        let ledger = Ledger::read(root)?;
        let filled = !ledger.rows.is_empty();
        let problem = format!("{LEDGER} is empty -- run `mios-manual ledger --write` first");
        filled.then_some(ledger).ok_or(problem.into())
    }
    fn add(&mut self, row: Row) {
        let index = self.rows.len();
        self.first.entry(row[SHA].clone()).or_insert(index);
        self.rows.push(row);
    }
    fn get(&self, sha12: &str) -> Option<&Row> {
        self.first.get(sha12).map(|index| &self.rows[*index])
    }
    fn get_mut(&mut self, sha12: &str) -> Option<&mut Row> {
        self.first.get(sha12).map(|index| &mut self.rows[*index])
    }
    /// Record a landing on a row that may not be there yet.
    fn land_new(&mut self, block: &Block, verdict: &Verdict, doc: &str) {
        if self.get(&block.sha12).is_none() {
            let verdict = Verdict {
                as_: "doc",
                ..verdict.clone()
            };
            let mut new = row(block, &verdict, None);
            new[LINES] = (block.end_line - block.start_line + 1).to_string();
            self.add(new);
        }
        self.land(block, doc);
    }
    fn land(&mut self, block: &Block, doc: &str) {
        if let Some(row) = self.get_mut(&block.sha12) {
            row[LANDED_DOC] = doc.into();
            row[LANDED_ANCHOR] = format!("mios-src:{}", block.sha12);
            row[LANDED_WORDS] = block.words.to_string();
        }
    }
    /// Landing describes the text, not the site: it holds for every row with the same hash.
    fn all(mut self) -> Vec<Row> {
        for index in 0..self.rows.len() {
            let first = self.first[&self.rows[index][SHA]];
            for column in LANDED_DOC..=PRUNED {
                if first != index && !self.rows[first][column].is_empty() {
                    self.rows[index][column] = self.rows[first][column].clone();
                }
            }
        }
        self.rows
    }
    fn save(self, root: &str) -> Outcome<()> {
        write(&full(root, LEDGER), &table(sorted(self.all())))
    }
}

fn sorted(mut rows: Vec<Row>) -> Vec<Row> {
    rows.sort_by(|a, b| (&a[PATH], &a[SHA]).cmp(&(&b[PATH], &b[SHA])));
    rows
}

fn table(rows: Vec<Row>) -> String {
    let mut out = format!("# {}\n", COLUMNS.replace(' ', "\t"));
    for row in rows {
        out += &row.join("\t");
        out.push('\n');
    }
    out
}

/// One row; landing is carried over by hash, never worked out again.
fn row(block: &Block, verdict: &Verdict, old: Option<&Row>) -> Row {
    let kept = |column: usize| old.map(|old| old[column].clone()).unwrap_or_default();
    let pruned = old.map_or("0", |old| &old[PRUNED]);
    [
        block.path.clone(),
        String::new(),
        String::new(),
        block.lines.to_string(),
        block.words.to_string(),
        block.sha12.clone(),
        verdict.cls.into(),
        verdict.reason.into(),
        verdict.as_.into(),
        u8::from(verdict.stale).to_string(),
        kept(LANDED_DOC),
        kept(LANDED_ANCHOR),
        kept(LANDED_WORDS),
        pruned.into(),
    ]
}

/// Whether a row's knowledge is in a doc. The docs read are kept: none changes while it is asked.
struct Landing<'a> {
    root: &'a str,
    ratio: f64,
    docs: HashMap<String, String>,
}

impl<'a> Landing<'a> {
    fn new(root: &'a str, policy: &Policy) -> Self {
        let (ratio, docs) = (policy.landing_min_word_ratio, HashMap::new());
        Landing { root, ratio, docs }
    }
    /// The doc must exist, carry the block's hash as an anchor and keep most of its words:
    /// anything weaker would let a stub authorise deleting a long note.
    fn proves(&mut self, row: &Row) -> bool {
        let doc = &row[LANDED_DOC];
        if !doc.is_empty() && !self.docs.contains_key(doc) {
            let text = lossy(&full(self.root, doc)).unwrap_or_default();
            self.docs.insert(doc.clone(), text);
        }
        let anchor = format!("mios-src:{}", row[SHA]);
        let count = |cell: &str| match cell.trim() {
            "" => Some(0.0),
            digits => digits.parse::<i64>().ok().map(|count| count as f64),
        };
        let words = count(&row[LANDED_WORDS]).zip(count(&row[WORDS]));
        self.docs
            .get(doc)
            .is_some_and(|text| text.contains(&anchor))
            && words.is_some_and(|(got, want)| got >= self.ratio * want)
    }
}

/// Every comment block of the tree with its verdict, and the files whose comments had to be
/// counted by the plain line lexer.
fn census(
    root: &str,
    policy: &Policy,
    refs: Option<&RefIndex>,
    mut each: impl FnMut(Block, Verdict),
) -> Outcome<BTreeSet<String>> {
    let mut degraded = BTreeSet::new();
    for (rel, path) in iter_source_files(root)? {
        let (blocks, fallback) = lex(&path, None);
        for mut block in blocks {
            block.path.clone_from(&rel);
            let verdict = classify(&block, policy, refs);
            each(block, verdict);
        }
        if fallback {
            degraded.insert(path);
        }
    }
    Ok(degraded)
}

/// A census counted by the plain line lexer is not the same everywhere, so it is not recorded.
fn refuse_degraded(degraded: BTreeSet<String>) -> Outcome<()> {
    if degraded.is_empty() {
        return Ok(());
    }
    let all = Vec::from_iter(degraded).join("\n  ");
    Err(format!("cannot build a reproducible census: these files did not parse as Python, so their comments were counted by the fallback lexer:\n  {all}").into())
}

fn cmd_ledger(args: &Args) -> Outcome<i32> {
    let prior = Ledger::read(&args.root)?;
    let (mut rows, mut seen) = (Vec::new(), HashSet::new());
    let degraded = census(&args.root, &policy(&args.root)?, None, |block, verdict| {
        rows.push(row(&block, &verdict, prior.get(&block.sha12)));
        seen.insert(block.sha12);
    })?;
    // A pruned block is gone from the tree; its landing proof must outlive it.
    let found = rows.len();
    let gone = prior.rows.iter().enumerate().filter(|(index, row)| {
        prior.first[&row[SHA]] == *index && row[PRUNED] == "1" && !seen.contains(&row[SHA])
    });
    rows.extend(gone.map(|(_, row)| row.clone()));
    let (total, tombstones) = (rows.len(), rows.len() - found);
    let text = table(sorted(rows));
    refuse_degraded(degraded)?;
    let path = full(&args.root, LEDGER);
    if args.on("check") {
        if doc_text(&path)? != text {
            return Err(format!("{LEDGER} is stale -- run `mios-manual ledger --write`").into());
        }
        say!("{LEDGER} up to date ({total} rows)");
        return Ok(0);
    }
    fs::create_dir_all(full(&args.root, "usr/share/mios/reference"))?;
    write(&path, &text)?;
    say!("wrote {LEDGER}: {total} rows ({tombstones} tombstones carried)");
    Ok(0)
}

fn cmd_locate(args: &Args) -> Outcome<i32> {
    let sha12 = args.values.get("sha12").map_or("", String::as_str);
    let mut hits = BTreeSet::new();
    census(&args.root, &policy(&args.root)?, None, |block, _| {
        if block.sha12.starts_with(sha12) {
            hits.insert((block.path, block.start_line, block.end_line));
        }
    })?;
    if hits.is_empty() {
        return Err(format!("no block matches {sha12}").into());
    }
    for (path, start, end) in hits {
        say!("{path}:{start}-{end}");
    }
    Ok(0)
}

// ---- comments into docs ----

/// A short title for a passage: its leading `key:` label, or its first words without ornament.
fn slug(text: &str) -> String {
    let line = one_line(text);
    let line = line.trim_start_matches(|c: char| " -=*#/_.:|>+".contains(c));
    let line = line.trim_end_matches(|c: char| " -=*_".contains(c));
    let label = line.split_once(": ").map_or("", |cut| cut.0);
    let plain = |c: char| c.is_alphanumeric() || "_ ./-".contains(c);
    if label.starts_with(|c: char| c.is_ascii_alphabetic())
        && (3..=41).contains(&label.chars().count())
        && label.chars().all(plain)
    {
        return label.trim().to_owned();
    }
    let short = head(line, 60);
    if short.len() < line.len() {
        let short = short.rsplit_once(' ').map_or(short, |cut| cut.0);
        return short.trim_end_matches([' ', ',', ';', ':']).to_owned() + "...";
    }
    let untitled = "harvested note";
    if line.is_empty() { untitled } else { line }.into()
}

/// The doc form of a comment; the anchor in it is what proves the landing.
fn passage(block: &Block, text: &str) -> String {
    let (title, text) = (slug(text), text.trim());
    let (sha12, site) = (&block.sha12, site(block));
    format!("### {title}\n\n{text}\n\n<!-- mios-src:{sha12} from {site} -->\n")
}

fn site(block: &Block) -> String {
    format!("{}:{}-{}", block.path, block.start_line, block.end_line)
}

/// [docs.sanitize]: development paths become the installed ones, and a secret that reached a
/// comment does not reach a doc that ships.
struct Sanitizer {
    paths: Vec<(String, String)>,
    secrets: Vec<Regex>,
    mask: String,
}

impl Sanitizer {
    fn new(ssot: &Value) -> Outcome<Sanitizer> {
        let pairs = rows(ssot, "docs.sanitize.path_rewrites").iter();
        let pair = |pair: &Value| match pair.as_array()?.as_slice() {
            [from, to] => Some((cell(Some(from), ""), cell(Some(to), ""))),
            _ => None,
        };
        let secrets = texts(ssot, "docs.sanitize.redact_patterns").map(secret_pattern);
        Ok(Sanitizer {
            paths: pairs.filter_map(pair).collect(),
            secrets: secrets.collect::<Outcome<_>>()?,
            mask: cell(at(ssot, "docs.sanitize.redact_with"), "[redacted]"),
        })
    }
    fn clean(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for (from, to) in &self.paths {
            text = text.replace(from, to);
        }
        for secret in &self.secrets {
            text = secret.replace_all(&text, NoExpand(&self.mask)).into_owned();
        }
        text
    }
}

/// The regex crate has no look-ahead, so `(?![A])[B]{n,}` is read as one character of B that is
/// not in A and then n-1 more of B. A pattern it still cannot read stops the run: skipping it
/// would publish what it was meant to hide.
fn secret_pattern(pattern: &str) -> Outcome<Regex> {
    let guarded = Regex::new(r"\(\?!\[([^\]\^][^\]]*)\]\)(\[[^\]]+\])\{([1-9][0-9]*),\}")?;
    let plain = guarded.replace_all(pattern, |found: &regex::Captures| {
        let (not, class) = (&found[1], &found[2]);
        let more = found[3].parse::<u32>().unwrap_or(1) - 1;
        format!("[{class}&&[^{not}]]{class}{{{more},}}")
    });
    Ok(Regex::new(&plain).map_err(|e| format!("[docs.sanitize].redact_patterns: {e}"))?)
}

/// The manual page for a file: one per source directory.
fn page(rel: &str, dir: &str) -> String {
    let parent = rel.rsplit('/').nth(1).unwrap_or("root");
    let kept = |c: char| c.is_alphanumeric() || "-_.".contains(c);
    let name = parent.replace(|c| !kept(c), "-");
    format!("{}/{name}.md", dir.trim_end_matches('/'))
}

/// Copy every comment the narrative ratchet counts into the manual. Never edits source.
fn cmd_distill(args: &Args) -> Outcome<i32> {
    let (root, dry_run) = (&args.root, args.on("dry-run"));
    let ssot = ssot(root)?;
    let policy = Policy::from_toml(&ssot)?;
    if at(&ssot, "docs.distill.enable").is_some_and(|on| on.as_bool() == Some(false)) {
        say!("distill disabled ([docs.distill].enable = false)");
        return Ok(0);
    }
    let dir = at(&ssot, "docs.distill.dest_dir").and_then(Value::as_str);
    let dir = dir.filter(|dir| !dir.is_empty());
    let dir = dir.unwrap_or("usr/share/doc/mios/manual");
    let sanitizer = Sanitizer::new(&ssot)?;
    let mut ledger = Ledger::read_filled(root)?;
    let mut landing = Landing::new(root, &policy);
    let mut pages: BTreeMap<String, Vec<Block>> = BTreeMap::new();
    let degraded = census(root, &policy, None, |block, verdict| {
        if verdict.cls != "MIGRATE" {
            return;
        }
        match ledger.get(&block.sha12) {
            Some(row) if landing.proves(row) => return,
            Some(_) => {}
            None => ledger.add(row(&block, &verdict, None)),
        }
        pages.entry(page(&block.path, dir)).or_default().push(block);
    })?;
    refuse_degraded(degraded)?;
    if pages.is_empty() {
        say!("nothing to distil: every scraped comment already landed");
        return Ok(0);
    }
    let (mut written, mut recorded) = (0, 0);
    for (doc, blocks) in &pages {
        let path = full(root, doc);
        let existing = doc_text(&path)?;
        let (mut chunks, mut queued) = (Vec::new(), HashSet::new());
        for block in blocks {
            // A passage that is already there only needs its landing recorded.
            if !holds(&existing, block) && queued.insert(&block.sha12) {
                chunks.push(passage(block, &sanitizer.clean(&block.text)));
            }
        }
        let (new, all) = (chunks.len(), blocks.len());
        written += new;
        if dry_run {
            say!("would distil {new} block(s) and record {all} landing(s) -> {doc}");
            continue;
        }
        if !chunks.is_empty() {
            let mut added = chunks.join("\n");
            if existing.is_empty() {
                let area = doc.rsplit('/').next().unwrap_or(doc);
                let area = area.strip_suffix(".md").unwrap_or(area);
                added.insert_str(0, &format!("<!-- AI-hint: Manual pages distilled from the source comments of {area}, sanitized, each passage anchored to the comment it came from. -->\n\n# {area}\n\n"));
            }
            append(&path, &added)?;
            say!("distilled {new} block(s) -> {doc}");
        }
        blocks.iter().for_each(|block| ledger.land(block, doc));
        recorded += all;
    }
    if recorded > 0 {
        ledger.save(root)?;
    }
    let count = pages.len();
    say!("distilled {written} block(s), recorded {recorded} landing(s) across {count} manual page(s)");
    Ok(0)
}

/// The doc already carries the block's anchor.
fn holds(doc: &str, block: &Block) -> bool {
    doc.contains(&format!("mios-src:{}", block.sha12))
}

/// Copy a comment into a doc and record where it landed. Never edits source.
fn cmd_harvest(args: &Args) -> Outcome<i32> {
    let root = &args.root;
    let policy = policy(root)?;
    if args.on("check") {
        return cmd_check_functions(args);
    }
    if args.on("refresh") {
        return refresh(args);
    }
    if args.value("class") == Some("overlong-hint") {
        return harvest_hints(args);
    }
    let (Some(source), Some(doc)) = (args.value("path"), args.value("to")) else {
        return Err("error: --path and --to are required unless --class is specified".into());
    };
    let path = full(root, doc);
    // Its generator would overwrite the prose; a generated doc says so in its header.
    if Path::new(&path).is_file() {
        let start = lossy(&path)?;
        let start = head(&start, 1024);
        if start.contains("DO NOT EDIT") || start.contains("GENERATED by") {
            return Err(format!("error: {doc} is a generated document -- harvest into a hand-written doc, or omit --to for the _harvest area").into());
        }
    }
    let mut wanted = Vec::new();
    census(root, &policy, None, |block, verdict| {
        if block.path == source && verdict.cls == "MIGRATE" && args.wants(&block) {
            wanted.push(block);
        }
    })?;
    if wanted.is_empty() {
        let which = args.value("block").map(|sha| format!(" matching {sha}"));
        let which = which.unwrap_or_default();
        return Err(format!("no MIGRATE block in {source}{which}").into());
    }
    let mut ledger = Ledger::read_filled(root)?;
    let existing = doc_text(&path)?;
    let (skipped, added): (Vec<_>, Vec<_>) = wanted.iter().partition(|b| holds(&existing, b));
    if args.on("dry-run") {
        added.iter().for_each(|block| would_harvest(block, doc));
    } else {
        let chunks: Vec<_> = added.iter().map(|b| passage(b, &b.text)).collect();
        if !chunks.is_empty() {
            append(&path, &(harvest_lead(&existing) + &chunks.join("\n")))?;
        }
        added.iter().for_each(|block| ledger.land(block, doc));
        ledger.save(root)?;
        for Block { sha12, words, .. } in added {
            say!("harvested {sha12} ({words} words) -> {doc}");
        }
    }
    for block in skipped {
        say!("already landed: {}", block.sha12);
    }
    Ok(0)
}

fn would_harvest(block: &Block, doc: &str) {
    let Block { sha12, words, .. } = block;
    say!(
        "would harvest {sha12} ({words} words) {} -> {doc}",
        site(block)
    );
}

/// What goes between a doc's text and the next passage.
fn harvest_lead(existing: &str) -> String {
    match existing {
        "" => HARVEST_HEADER,
        text if text.ends_with("\n\n") => "",
        _ => "\n",
    }
    .into()
}

/// Every header block over the limit, for `--class overlong-hint`.
fn overlong_hints(args: &Args) -> Outcome<(Vec<(Block, Verdict)>, Policy)> {
    let mut policy = policy(&args.root)?;
    policy.hint_max_chars = OVERLONG_HINT as i64;
    let mut found = Vec::new();
    census(&args.root, &policy, None, |block, verdict| {
        let long = block.in_header_block && block.text.chars().count() > OVERLONG_HINT;
        if (verdict.cls == "MIGRATE_HEADER" || long) && args.wants(&block) {
            found.push((block, verdict));
        }
    })?;
    Ok((found, policy))
}

fn harvest_hints(args: &Args) -> Outcome<i32> {
    let (root, apply) = (&args.root, args.on("apply") && !args.on("dry-run"));
    let (wanted, _) = overlong_hints(args)?;
    if wanted.is_empty() {
        warn!("no overlong-hint blocks found");
        return Ok(0);
    }
    let mut ledger = Ledger::read_filled(root)?;
    let (mut added, mut skipped) = (0, 0);
    for (block, verdict) in &wanted {
        let doc = page(&block.path, HARVEST_DIR);
        let path = full(root, &doc);
        let existing = doc_text(&path)?;
        if holds(&existing, block) {
            skipped += 1;
            ledger.land(block, &doc);
            continue;
        }
        added += 1;
        if apply {
            let passage = passage(block, &block.text);
            append(&path, &format!("{}{passage}\n", harvest_lead(&existing)))?;
            ledger.land_new(block, verdict, &doc);
        } else {
            would_harvest(block, &doc);
        }
    }
    if apply {
        ledger.save(root)?;
        say!("harvested {added} overlong hint(s) into {HARVEST_DIR}/ ({skipped} already landed)");
    } else {
        say!("dry-run: {added} overlong hint(s) would be harvested ({skipped} already landed)");
    }
    Ok(0)
}

/// Bring the harvested copy of each file's header up to date with the source.
fn refresh(args: &Args) -> Outcome<i32> {
    let (root, apply) = (&args.root, args.on("apply") && !args.on("dry-run"));
    let only = args.value("path").map(|path| path.replace('\\', "/"));
    let docs = if let Some(path) = args.value("path") {
        let to = args.value("to").map(str::to_owned);
        vec![to.unwrap_or_else(|| page(path, HARVEST_DIR))]
    } else if let Some(doc) = args.value("doc") {
        vec![doc.to_owned()]
    } else if Path::new(&full(root, HARVEST_DIR)).is_dir() {
        harvested_docs(root)
    } else {
        warn!("no harvest directory at {}", full(root, HARVEST_DIR));
        return Ok(0);
    };
    let mut ledger = Ledger::read(root)?;
    let anchor = harvest_anchor()?;
    let (mut refreshed, mut skipped) = (0, 0);
    for doc in &docs {
        let path = full(root, doc);
        let mut existing = doc_text(&path)?;
        let sources = anchor.captures_iter(&existing);
        let sources: Vec<_> = sources.map(|found| found[2].to_owned()).collect();
        let mut changed = false;
        for named in sources {
            let source = named.replace('\\', "/");
            let source_path = full(root, &source);
            let other = only.as_ref().is_some_and(|only| *only != source);
            if other || !Path::new(&source_path).is_file() {
                continue;
            }
            let mut blocks = lex(&source_path, None).0.into_iter();
            let Some(mut block) = blocks.find(|b| b.in_header_block || b.start_line == 1) else {
                continue;
            };
            block.path.clone_from(&source);
            let Some(old) = harvested_passage(&existing, &anchor, &named) else {
                continue;
            };
            let fresh = passage(&block, &block.text);
            if existing[old.clone()].trim() == fresh.trim() {
                skipped += 1;
                continue;
            }
            refreshed += 1;
            let Block { sha12, words, .. } = &block;
            if !apply {
                say!("would refresh {sha12} ({words} words) {source} in {doc}");
                continue;
            }
            existing.replace_range(old, &(fresh + "\n"));
            changed = true;
            let verdict = classify(&block, &Policy::default(), None);
            let (cls, reason) = ("STAY", "ai-header");
            ledger.land_new(
                &block,
                &Verdict {
                    cls,
                    reason,
                    ..verdict
                },
                doc,
            );
            say!("refreshed {sha12} ({words} words) {source} -> {doc}");
        }
        if changed {
            write(&path, &existing)?;
        }
    }
    if apply {
        ledger.save(root)?;
        say!("refreshed {refreshed} block(s) in _harvest/ ({skipped} already current)");
    } else {
        say!("dry-run: {refreshed} block(s) would be refreshed ({skipped} already current)");
    }
    Ok(0)
}

fn harvested_docs(root: &str) -> Vec<String> {
    let names = names_in(root, HARVEST_DIR).into_iter();
    let pages = names.filter(|name| name.ends_with(".md"));
    pages.map(|name| format!("{HARVEST_DIR}/{name}")).collect()
}

fn harvest_anchor() -> Outcome<Regex> {
    Ok(Regex::new(
        r"<!--\s*mios-src:([0-9a-f]+)\s+from\s+([^:]+):\d+-\d+\s*-->",
    )?)
}

/// Where the first passage from `source` sits: its `### ` heading through its anchor.
fn harvested_passage(doc: &str, anchor: &Regex, source: &str) -> Option<std::ops::Range<usize>> {
    let mut anchors = anchor
        .captures_iter(doc)
        .filter(|found| &found[2] == source);
    anchors.find_map(|found| {
        let start = doc[..found.get_match().start()].rfind("###")?;
        let end = found.get_match().end();
        let blank = doc[end..].len() - doc[end..].trim_start_matches('\n').len();
        doc[start..]
            .starts_with("### ")
            .then_some(start..end + blank)
    })
}

// ---- pruning ----

/// Put `new(block)` in place of each block's lines in one source file.
fn replace_blocks(path: &str, blocks: &mut [Block], new: impl Fn(&Block) -> String) -> Outcome<()> {
    let text = read(path)?;
    // The lexer also counts a line for a carriage return on its own.
    let ends = Regex::new(r"[^\r\n]*(?:\r\n|\r|\n)|[^\r\n]+")?;
    let mut lines: Vec<_> = ends
        .find_iter(&text)
        .map(|line| line.as_str().to_owned())
        .collect();
    // Last first, so the earlier line numbers stay right.
    blocks.sort_by_key(|block| std::cmp::Reverse(block.start_line));
    for block in blocks.iter() {
        let end = block.end_line.min(lines.len());
        lines.splice((block.start_line - 1).min(end)..end, [new(block)]);
    }
    write(path, &lines.concat())
}

/// Delete a source comment. The only command that edits source.
fn cmd_prune(args: &Args) -> Outcome<i32> {
    let root = &args.root;
    let usual = policy(root)?;
    let mut ledger = Ledger::read(root)?;
    let hints = args.value("class") == Some("overlong-hint");
    if !hints && args.value("path").is_none() {
        return Err("error: --path is required unless --class is specified".into());
    }
    let (mut found, policy) = if hints {
        overlong_hints(args)?
    } else {
        let (mut found, policy) = (Vec::new(), usual);
        census(root, &policy, None, |block, verdict| {
            if verdict.cls == "MIGRATE" && args.wants(&block) {
                found.push((block, verdict));
            }
        })?;
        (found, policy)
    };
    found.retain(|(block, _)| args.value("path").is_none_or(|path| block.path == path));
    let mut landing = Landing::new(root, &policy);
    let mut targets = Vec::new();
    for (block, _) in found {
        match ledger.get(&block.sha12) {
            None => warn!("refusing {}: no ledger row", block.sha12),
            Some(row) if (!hints || args.on("only-landed")) && !landing.proves(row) => {
                let sha12 = &block.sha12;
                warn!("refusing {sha12}: not landed in a doc (harvest it first)");
            }
            Some(_) => targets.push(block),
        }
    }
    if targets.is_empty() {
        return Err("nothing prunable (harvest first, then prune)".into());
    }
    let dry_run = args.on("dry-run") || (hints && !args.on("apply"));
    let sites = targets.iter().map(|b| format!("{} ({})", site(b), b.sha12));
    let sites: Vec<_> = sites.collect();
    if dry_run {
        let what = if hints { "overlong-hint " } else { "" };
        sites
            .iter()
            .for_each(|site| say!("would prune {what}{site}"));
        return Ok(0);
    }
    let mut files: BTreeMap<String, Vec<Block>> = BTreeMap::new();
    for block in targets {
        files.entry(block.path.clone()).or_default().push(block);
    }
    let changed = files.len();
    for (rel, mut blocks) in files {
        replace_blocks(&full(root, &rel), &mut blocks, |block| {
            match ledger.get(&block.sha12) {
                Some(row) if hints => hint_stub(block, &row[LANDED_DOC]),
                _ => String::new(),
            }
        })?;
        for block in &blocks {
            if let Some(row) = ledger.get_mut(&block.sha12) {
                row[PRUNED] = "1".into();
            }
        }
    }
    ledger.save(root)?;
    if hints {
        let count = sites.len();
        say!("pruned {count} overlong hint(s) across {changed} file(s)");
    } else {
        sites.iter().for_each(|site| say!("pruned {site}"));
    }
    Ok(0)
}

/// The two header lines that replace an overlong hint.
fn hint_stub(block: &Block, doc: &str) -> String {
    let summary = summarize_hint(&block.text, 130);
    let hashed = [".py", ".sh", ".ps1", ".yml", ".toml"];
    if hashed.iter().any(|ext| block.path.ends_with(ext)) {
        format!("# {summary}\n# AI-doc: {doc}\n")
    } else {
        format!("/* {summary} */\n/* AI-doc: {doc} */\n")
    }
}

/// The hint in at most `limit` characters, cut at a sentence or a word.
fn summarize_hint(text: &str, limit: usize) -> String {
    let mut lines = Vec::new();
    for line in text.trim().lines() {
        let mut line = line.trim();
        for mark in ["#", "//", "/*", "*/", "\"\"\""] {
            line = line.strip_prefix(mark).map_or(line, str::trim);
            line = line.strip_suffix(mark).map_or(line, str::trim);
        }
        line = line.strip_prefix("AI-hint:").map_or(line, str::trim);
        if !line.is_empty() {
            lines.push(line);
        }
    }
    let body = lines.join(" ");
    let budget = limit - "AI-hint: ".len();
    let short = head(&body, budget);
    let cut = |mark: &str, least: usize| {
        let end = short.rfind(mark)?;
        (short[..end].chars().count() > least).then_some(&short[..end])
    };
    let summary = if short.len() == body.len() {
        body.clone()
    } else if let Some(sentence) = cut(". ", 60) {
        format!("{sentence}.")
    } else {
        format!("{}...", cut(" ", 30).unwrap_or(head(short, budget - 3)))
    };
    format!("AI-hint: {summary}").trim_end().to_owned()
}

// ---- landing proofs ----

fn cmd_landing(args: &Args) -> Outcome<i32> {
    let root = &args.root;
    let ssot = ssot(root)?;
    let policy = Policy::from_toml(&ssot)?;
    let ledger = Ledger::read(root)?;
    let mut docs = Vec::new();
    markdown_below(root, "usr/share/doc", &mut docs);
    let anchor = Regex::new(r"<!--\s*mios-src:([0-9a-f]+)\s+from\s+(\S+?:\d+-\d+)\s*-->")?;
    let mut homes: HashMap<String, Vec<String>> = HashMap::new();
    let mut sites: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for doc in docs {
        let Ok(text) = lossy(&full(root, &doc)) else {
            continue;
        };
        for (index, line) in text.split('\n').enumerate() {
            for found in anchor.captures_iter(line) {
                homes.entry(found[1].into()).or_default().push(doc.clone());
                let key = format!("{} {}", &found[1], &found[2]);
                let site = format!("{doc}:{}", index + 1);
                sites.entry(key).or_default().push(site);
            }
        }
    }
    let known: HashSet<_> = texts(&ssot, "docs.anchor_duplicates_grandfathered").collect();
    sites.retain(|key, sites| sites.len() > 1 && !known.contains(key.as_str()));
    for (key, sites) in &sites {
        let sites = sites.join(", ");
        warn!("duplicate anchor mios-src:{key} claimed by {sites}");
    }
    let mut landing = Landing::new(root, &policy);
    let (mut pruned, mut moved, mut lost) = (0, 0, 0);
    for row in ledger.all().iter().filter(|row| row[PRUNED] == "1") {
        pruned += 1;
        if landing.proves(row) {
            continue;
        }
        let (sha12, path, mut recorded) = (&row[SHA], &row[PATH], row[LANDED_DOC].as_str());
        let mut docs = homes.get(sha12).into_iter().flatten();
        let elsewhere = docs.find(|doc| *doc != recorded);
        if recorded.is_empty() {
            recorded = "<unset>";
        }
        if let Some(doc) = elsewhere {
            moved += 1;
            say!("moved: block {sha12} ({path}) now lands in {doc}, ledger says {recorded}");
        } else {
            lost += 1;
            warn!("lost: pruned block {sha12} ({path}) no longer lands in {recorded}");
        }
    }
    if lost > 0 || !sites.is_empty() {
        return Ok(1);
    }
    say!("landing proofs intact ({pruned} pruned block(s) still documented, {moved} moved)");
    Ok(0)
}

/// Fail for every function a harvested AI-functions line names that its source no longer has.
fn cmd_check_functions(args: &Args) -> Outcome<i32> {
    let root = &args.root;
    let target = args.value("doc").or_else(|| args.value("path"));
    let target = target.filter(|_| !args.on("all"));
    let usual = format!("{HARVEST_DIR}/mios.md");
    let docs = match target {
        Some(doc) => vec![doc.to_owned()],
        None if Path::new(&full(root, &usual)).is_file() => vec![usual],
        None => harvested_docs(root),
    };
    let anchor = harvest_anchor()?;
    let mut failures = 0;
    let mut fail = |problem: String| {
        failures += 1;
        warn!("FAIL: {problem}");
    };
    for doc in &docs {
        let Ok(text) = lossy(&full(root, doc)) else {
            continue;
        };
        let mut claim: Option<(usize, Vec<&str>)> = None;
        for (index, line) in text.split('\n').enumerate() {
            if let Some(names) = line.trim().strip_prefix("AI-functions:") {
                let names = names.split(',').map(str::trim);
                let names = names.filter(|name| !matches!(*name, "" | "(test)"));
                let names = names.map(|name| name.strip_prefix("class ").map_or(name, str::trim));
                claim = Some((index + 1, names.collect()));
            }
            let found = anchor.captures(line);
            let Some((found, (at, names))) = found.and_then(|found| Some((found, claim.take()?)))
            else {
                continue;
            };
            let source = &found[2];
            match lossy(&full(root, source)) {
                Ok(code) => {
                    for name in names {
                        let word = Regex::new(&format!(r"\b{}\b", regex::escape(name)))?;
                        if !word.is_match(&code) {
                            fail(format!(
                                "{doc}:{at}: function '{name}' is absent from {source}"
                            ));
                        }
                    }
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    fail(format!("{doc}:{at}: source file {source} does not exist"));
                }
                Err(e) => fail(format!("{doc}:{at}: error reading {source}: {e}")),
            }
        }
    }
    if failures > 0 {
        return Err(format!("harvested functions check: FAIL ({failures} violation(s))").into());
    }
    let all = format!("{HARVEST_DIR}/*.md");
    let target = target.unwrap_or(&all);
    say!("harvested functions intact across {target}");
    Ok(0)
}

// ---- census reports ----

/// Counts by name, in the order the names were met.
#[derive(Default)]
struct Tally(Vec<(&'static str, usize)>);

impl Tally {
    fn add(&mut self, name: &'static str, count: usize) {
        match self.0.iter_mut().find(|row| row.0 == name) {
            Some(row) => row.1 += count,
            None => self.0.push((name, count)),
        }
    }
    /// The largest first.
    fn sorted(mut self) -> Vec<(&'static str, usize)> {
        self.0.sort_by_key(|row| std::cmp::Reverse(row.1));
        self.0
    }
}

fn thousands(count: usize) -> String {
    let digits = count.to_string();
    let groups = digits.as_bytes().rchunks(3).rev();
    let groups: Vec<_> = groups.map(String::from_utf8_lossy).collect();
    groups.join(",")
}

fn cmd_audit(args: &Args) -> Outcome<i32> {
    let policy = policy(&args.root)?;
    let refs = args.on("stale").then(|| RefIndex::build(&args.root));
    let refs = refs
        .transpose()
        .map_err(|e| format!("audit --stale: {e}"))?;
    let [mut classes, mut reasons, mut words] = [(); 3].map(|()| Tally::default());
    let (mut total, mut stale) = (0, 0);
    census(&args.root, &policy, refs.as_ref(), |block, verdict| {
        total += 1;
        classes.add(verdict.cls, 1);
        reasons.add(verdict.reason, 1);
        words.add(verdict.cls, block.words);
        stale += usize::from(verdict.stale);
    })?;
    let [classes, reasons, words] = [classes, reasons, words].map(Tally::sorted);
    if args.on("json") {
        let int = |count: usize| Json::Int(count as i64);
        let dict = |rows: &[(&str, usize)]| {
            Json::Dict(rows.iter().map(|row| (row.0.into(), int(row.1))).collect())
        };
        let report = Json::Dict(vec![
            ("blocks".into(), int(total)),
            ("by_class".into(), dict(&classes)),
            ("by_reason".into(), dict(&reasons)),
            ("words_by_class".into(), dict(&words)),
            ("stale".into(), refs.map_or(Json::Null, |_| int(stale))),
        ]);
        say!("{}", report.pretty(2, false, true));
        return Ok(0);
    }
    say!("comment blocks: {total}");
    for (class, count) in &classes {
        let words = words.iter().find(|row| row.0 == *class);
        let words = thousands(words.map_or(0, |row| row.1));
        say!("  {class:16} {count:6}  ({words} words)");
    }
    if refs.is_some() {
        say!("  stale refs      {stale:6}");
    }
    Ok(0)
}

fn cmd_coverage(args: &Args) -> Outcome<i32> {
    let root = &args.root;
    if args.on("write-floor") {
        return write_floor(root);
    }
    let policy = policy(root)?;
    let ledger = Ledger::read(root)?;
    let mut landing = Landing::new(root, &policy);
    let (mut narrative, mut hints) = (0, 0);
    census(root, &policy, None, |block, verdict| {
        let count = match verdict.cls {
            "MIGRATE" => &mut narrative,
            "MIGRATE_HEADER" => &mut hints,
            _ => return,
        };
        let row = ledger.get(&block.sha12);
        *count += usize::from(!row.is_some_and(|row| landing.proves(row)));
    })?;
    if args.on("json") {
        say!("{{\"unmigrated_narrative\": {narrative}, \"overlong_hints\": {hints}}}");
    } else {
        say!("unmigrated narrative blocks: {narrative}\nover-cap AI-hint headers:    {hints}");
    }
    Ok(0)
}

/// Record the lowest ceiling each ratchet ever had, so one that was lowered cannot be raised back.
fn write_floor(root: &str) -> Outcome<i32> {
    const KEYS: &str = "max_unmigrated_narrative max_stale_refs max_overlong_hints max_undocumented_components max_stub_verb_pages";
    let (ssot, path) = (ssot(root)?, full(root, FLOOR));
    Policy::from_toml(&ssot)?;
    let mut floors = HashMap::new();
    for line in doc_text(&path)?
        .lines()
        .filter(|line| !line.starts_with('#'))
    {
        let cells = line.split_once('\t').map(|c| (c.0, c.1.trim()));
        let floor = cells.filter(|c| c.1.bytes().all(|byte| byte.is_ascii_digit()));
        if let Some((key, Ok(floor))) = floor.map(|c| (c.0, c.1.parse())) {
            floors.insert(key.trim().to_owned(), floor);
        }
    }
    let (mut lines, mut shown) = (String::new(), Vec::new());
    for key in KEYS.split(' ') {
        let mut ceilings = ["ai_tag", "docs"]
            .iter()
            .filter_map(|table| at(&ssot, table)?.get(key));
        if let Some(ceiling) = ceilings.next() {
            let ceiling = ceiling.as_integer();
            let ceiling =
                ceiling.ok_or_else(|| format!("mios.toml {key} is not a whole number"))?;
            let floor = floors.get(key).map_or(ceiling, |floor| ceiling.min(*floor));
            lines += &format!("{key}\t{floor}\n");
            shown.push(format!("{key}={floor}"));
        }
    }
    fs::create_dir_all(full(root, "usr/share/mios/reference"))?;
    let text = format!("# ratchet_key\tlowest_ceiling_ever_recorded\n{lines}");
    write(&path, &text)?;
    say!("wrote {FLOOR}: {}", shown.join(", "));
    Ok(0)
}

// ---- landings across a rewrite ----

/// Pairs of equal items in an alignment of `a` and `b`: the longest common run, then the same on
/// each side of it.
fn aligned(a: &[String], b: &[String]) -> Vec<(usize, usize)> {
    let mut places: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, item) in b.iter().enumerate() {
        places.entry(item).or_default().push(index);
    }
    let (mut pairs, mut spans) = (Vec::new(), vec![(0..a.len(), 0..b.len())]);
    while let Some((left, right)) = spans.pop() {
        let (mut size, mut from_a, mut from_b) = (0, 0, 0);
        let mut runs: HashMap<usize, usize> = HashMap::new();
        for i in left.clone() {
            let mut next = HashMap::new();
            let same = places.get(a[i].as_str()).into_iter().flatten();
            for &j in same.filter(|j| right.contains(j)) {
                // Keyed one past the item, so the run before item j is under j.
                let run = 1 + runs.get(&j).unwrap_or(&0);
                next.insert(j + 1, run);
                if run > size {
                    (size, from_a, from_b) = (run, i + 1 - run, j + 1 - run);
                }
            }
            runs = next;
        }
        if size > 0 {
            pairs.extend((0..size).map(|step| (from_a + step, from_b + step)));
            spans.push((left.start..from_a, right.start..from_b));
            spans.push((from_a + size..left.end, from_b + size..right.end));
        }
    }
    pairs.sort_unstable();
    pairs
}

/// Carry landings over a rewrite that changed only the ids in comments. Each changed file is read
/// as it was at --from and as it is now, and its comments are paired on their text with every word
/// that holds a digit masked. The pair's hash moves in the ledger and in every doc anchor.
fn cmd_rehash(args: &Args) -> Outcome<i32> {
    let root = &args.root;
    let rev = args.values.get("from").map_or("HEAD", String::as_str);
    let changed = match git(root, &["diff", "--name-only", "--no-renames", rev]) {
        Ok(listed) => listed,
        Err(problem) => {
            return Err(format!("rehash: git diff against {rev} failed: {problem}").into());
        }
    };
    let changed: HashSet<_> = changed.split_whitespace().collect();
    let masked = Regex::new("[a-z0-9_#.-]*[0-9][a-z0-9_#.-]*")?;
    let (mut moves, mut unclear) = (HashMap::<String, String>::new(), HashSet::new());
    let mut degraded = BTreeSet::new();
    for (rel, path) in iter_source_files(root)? {
        if !changed.contains(rel.as_str()) {
            continue;
        }
        let show = ["-C", root, "show", &format!("{rev}:{rel}")];
        let old = Command::new("git").args(show).output()?;
        if !old.status.success() {
            continue;
        }
        let (before, old_fallback) = lex(&path, Some(&old.stdout));
        let (after, fallback) = lex(&path, None);
        if old_fallback || fallback {
            degraded.insert(path);
        }
        let key = |blocks: &[Block]| -> Vec<String> {
            let texts = blocks
                .iter()
                .map(|block| masked.replace_all(&block.norm, "#"));
            texts.map(String::from).collect()
        };
        for (old, new) in aligned(&key(&before), &key(&after)) {
            let (old, new) = (&before[old].sha12, &after[new].sha12);
            if old != new && moves.entry(old.clone()).or_insert_with(|| new.clone()) != new {
                unclear.insert(old.clone());
            }
        }
    }
    refuse_degraded(degraded)?;
    // Two different comments would claim it.
    moves.retain(|old, _| !unclear.contains(old));
    let mut rows = Ledger::read(root)?.rows;
    let mut moved = 0;
    for row in &mut rows {
        if let Some(new) = moves.get(&row[SHA]) {
            row[SHA].clone_from(new);
            moved += 1;
        }
    }
    let marker = Regex::new("mios-src:([0-9a-f]{12})")?;
    let mut docs = Vec::new();
    for rel in tracked(root, "*.md") {
        let path = full(root, &rel);
        if !Path::new(&path).is_file() {
            continue;
        }
        let text = read(&path)?;
        let new = marker.replace_all(&text, |found: &regex::Captures| {
            let sha12 = moves.get(&found[1]).map_or(&found[1], String::as_str);
            format!("mios-src:{sha12}")
        });
        if new != text {
            docs.push((path, new.into_owned()));
        }
    }
    let (count, pages) = (moves.len(), docs.len());
    if args.on("dry-run") {
        say!(
            "rehash: {count} hash(es) would move: {moved} ledger row(s), {pages} doc(s) (dry run)"
        );
        return Ok(0);
    }
    for (path, text) in &docs {
        write(path, text)?;
    }
    write(&full(root, LEDGER), &table(rows))?;
    say!("rehash: {count} hash(es) moved: {moved} ledger row(s), {pages} doc(s); {} ambiguous hash(es) left alone", unclear.len());
    Ok(0)
}

// ---- derived sections ----

/// A table under its heading, closed by the comment that names its source.
fn listing(heading: &str, rows: impl Iterator<Item = String>, source: &str) -> String {
    let rule = "|---".repeat(heading.matches('|').count() - 1);
    let rows: String = rows.map(|row| row + "\n").collect();
    format!("{heading}\n{rule}|\n{rows}\n<!-- derived from {source} -->")
}

/// The body for a `kind:argument` marker. None: no such kind. Err: the SSOT has no such value.
fn derive(root: &str, ssot: &Value, id: &str) -> Option<Outcome<String>> {
    let (kind, arg) = id.split_once(':').unwrap_or((id, ""));
    Some(match kind {
        "ports" => ports(ssot, arg),
        "laws" => Ok(laws(ssot)),
        "root-exceptions" => Ok(root_exceptions(ssot)),
        "pipeline" => Ok(pipeline(ssot)),
        "verbs" => verbs(ssot, arg),
        "boilerplate" => boilerplate(ssot, arg),
        "index" => index(root, ssot, arg, false),
        "index-strict" => index(root, ssot, arg, true),
        "related" => related(root, arg),
        "units" => Ok(units(root)),
        "events" => events(root),
        "features" => Ok(features(ssot)),
        "remote-access" => remote_access(ssot, if arg.is_empty() { "ide" } else { arg }),
        _ => return None,
    })
}

/// The entry of a table that `arg` names, or all of them in name order.
fn chosen<'a>(ssot: &'a Value, table: &str, arg: &str) -> BTreeMap<&'a String, &'a Value> {
    let entries = entries(ssot, table);
    entries
        .filter(|entry| arg.is_empty() || entry.0 == arg)
        .collect()
}

fn ports(ssot: &Value, arg: &str) -> Outcome<String> {
    let groups = chosen(ssot, "ports.categories", arg);
    if groups.is_empty() && !arg.is_empty() {
        return Err(format!("ports: no such category '{arg}' in [ports.categories]").into());
    }
    let ports = at(ssot, "ports");
    let mut out = Vec::new();
    for (name, group) in groups {
        // An empty member holds an index and names no service.
        for member in texts(group, "members").filter(|member| !member.is_empty()) {
            let port = cell(ports.and_then(|ports| ports.get(member)), "?");
            out.push(format!("| {name} | {member} | {port} |"));
        }
        for (pin, port) in entries(group, "pinned") {
            let port = cell(Some(port), "");
            out.push(format!("| {name} | {pin} (pinned) | {port} |"));
        }
    }
    let source = "usr/share/mios/mios.toml [ports.categories]";
    Ok(listing(
        "| Category | Service | Port |",
        out.into_iter(),
        source,
    ))
}

fn laws(ssot: &Value) -> String {
    let laws = rows(ssot, "laws.laws").iter().map(|law| {
        let value = |key| cell(law.get(key), "None");
        let (id, slug, to, by) = (
            value("id"),
            value("slug"),
            value("applies_to"),
            value("enforced_by"),
        );
        format!("| {id} | {slug} | {to} | `{by}` |")
    });
    let source = "usr/share/mios/mios.toml [laws].laws";
    listing("| # | Law | Applies to | Enforced by |", laws, source)
}

fn root_exceptions(ssot: &Value) -> String {
    let units = rows(ssot, "security.privileged_quadlets.root").iter();
    let units = units.map(|entry| {
        let (unit, why) = (cell(entry.get("unit"), "?"), cell(entry.get("why"), ""));
        match entry.as_str() {
            Some(unit) => format!("| `{unit}` | see `[security.privileged_quadlets]` |"),
            None => format!("| `{unit}` | {why} |"),
        }
    });
    let source = "usr/share/mios/mios.toml [security.privileged_quadlets].root";
    listing("| Quadlet | Runs as root because |", units, source)
}

fn pipeline(ssot: &Value) -> String {
    let phases = rows(ssot, "build.phases.list");
    let lines = phases.iter().map(|phase| {
        let value = |key| cell(phase.get(key), "");
        let (name, script, class) = (value("name"), value("script"), value("apply_class"));
        let fatal = if value("fatal") == "True" {
            "yes"
        } else {
            "no"
        };
        let ordinal = cell(phase.get("ordinal"), "?");
        format!("| {ordinal} | {name} | `{script}` | {fatal} | {class} |")
    });
    let count = phases.len();
    let source = format!("usr/share/mios/mios.toml [build.phases].list ({count} phases)");
    listing("| # | Phase | Script | Fatal | Applies |", lines, &source)
}

fn verbs(ssot: &Value, arg: &str) -> Outcome<String> {
    let verbs = chosen(ssot, "verbs", arg);
    if verbs.is_empty() && !arg.is_empty() {
        return Err(format!("verbs: no such verb '{arg}' in [verbs]").into());
    }
    let source = format!("usr/share/mios/mios.toml [verbs] ({} verb(s))", verbs.len());
    let tables = verbs.iter().filter(|(_, verb)| verb.is_table());
    let lines = tables.map(|(name, verb)| {
        let (surface, about) = (
            cell(verb.get("surface"), ""),
            cell(verb.get("description"), ""),
        );
        format!("| `mios {name}` | {surface} | {about} |")
    });
    Ok(listing("| Verb | Surface | Description |", lines, &source))
}

fn boilerplate(ssot: &Value, arg: &str) -> Outcome<String> {
    let key = if arg.is_empty() { "what-mios-is" } else { arg };
    let known = chosen(ssot, "docs.boilerplate", "");
    let text = known
        .iter()
        .find(|entry| *entry.0 == key)
        .and_then(|entry| entry.1.as_str());
    let Some(text) = text.filter(|text| !text.is_empty()).map(str::trim) else {
        let have: Vec<_> = known.keys().map(|key| key.as_str()).collect();
        let have = if have.is_empty() {
            "none".into()
        } else {
            have.join(", ")
        };
        return Err(format!("boilerplate: no '{key}' in [docs.boilerplate] (have: {have})").into());
    };
    let source = format!("usr/share/mios/mios.toml [docs.boilerplate].{key}");
    Ok(format!("{text}\n\n<!-- derived from {source} -->"))
}

/// The start of a file, which holds its AI header.
fn header(path: &str) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(16_000).read_to_end(&mut bytes)?;
    Ok(head(&unix_lines(&String::from_utf8_lossy(&bytes)), 4000).to_owned())
}

/// The Rust source of every tool a program of this tree answers to, by the name in its TOOLS list.
fn tool_sources(root: &str) -> Outcome<BTreeMap<String, String>> {
    let list = Regex::new(
        r"(?ms)^(?:pub(?:\(crate\))? )?const TOOLS: &\[(?:\w+::)*Tool\] =\s*&\[(.*?)\];",
    )?;
    let entry = Regex::new(r#"\(\s*(?:"([^"]+)"|([A-Z_]+))\s*,"#)?;
    let constant = Regex::new(r#"(?m)^(?:pub )?const ([A-Z_]+): &str = "([^"]+)";"#)?;
    let mut sources = BTreeMap::new();
    for rel in tracked(root, "*.rs") {
        if let Some(program) = rel.strip_suffix("/src/main.rs") {
            let program = program.rsplit('/').next().unwrap_or_default();
            sources.entry(program.to_owned()).or_insert(rel.clone());
        }
        let Ok(text) = fs::read_to_string(full(root, &rel)) else {
            continue;
        };
        for list in list.captures_iter(&text) {
            for name in entry.captures_iter(&list[1]) {
                let literal = name.get(1).map(|name| name.as_str());
                let named = || {
                    let mut all = constant.captures_iter(&text);
                    Some(all.find(|found| found[1] == name[2])?.get(2)?.as_str())
                };
                if let Some(name) = literal.or_else(named) {
                    sources.insert(name.to_owned(), rel.clone());
                }
            }
        }
    }
    Ok(sources)
}

/// The AI-hint of every tracked file that matches a shell pattern. A link that one of this tree's
/// programs answers to has the hint of the Rust source that registers its name, or else the program's.
fn index(root: &str, ssot: &Value, pattern: &str, strict: bool) -> Outcome<String> {
    if pattern.is_empty() {
        return Err("index: needs a glob, e.g. index:usr/libexec/mios/mios-*".into());
    }
    let first = Regex::new(r"(?i)AI-hint:\s*(.+?)\s*(?:-->)?\s*$")?;
    let key = Regex::new(r"(?i)^[#/<!;\-*\s]*AI-(?:hint|related|functions):")?;
    let more = Regex::new(r"^[#/<!;\-*\s]*\s{2,}(\S.*)$")?;
    // The hint within the first 40 lines, with the indented lines that continue it.
    let hint = |header: &str| {
        let mut lines = header.lines().take(40);
        let mut parts = vec![lines.find_map(|line| Some(first.captures(line)?[1].to_owned()))?];
        let rest = lines.take_while(|line| !key.is_match(line));
        parts.extend(rest.map_while(|line| Some(more.captures(line)?[1].to_owned())));
        let parts = parts
            .iter()
            .map(|part| part.trim().trim_end_matches(['-', '>']));
        let hint = one_line(&parts.collect::<Vec<_>>().join(" "));
        let hint = hint.trim_matches(['"', '\'', ' ']);
        Some(hint.to_owned()).filter(|hint| !hint.is_empty())
    };
    let listed = git(root, &["ls-files", "--stage", "-z"]);
    let listed = listed.map_err(|_| "index: cannot enumerate tracked source modes")?;
    let cap = at(ssot, "ai_tag.hint_max_chars").and_then(Value::as_integer);
    let cap = cap.map_or(3000, |cap| cap as usize);
    let (mut found, mut missing) = (BTreeMap::new(), BTreeSet::new());
    let mut tools = None;
    for (meta, rel) in listed
        .split('\0')
        .filter_map(|entry| entry.split_once('\t'))
    {
        if !meta.ends_with(" 0") {
            return Err("index: unresolved Git entries are not source metadata".into());
        }
        // The index mode also tells a link whose target belongs to the host, not to this tree.
        let regular = meta.starts_with("100644 ") || meta.starts_with("100755 ");
        if !fits(rel, pattern) {
            continue;
        }
        let source = if regular {
            rel
        } else if meta.starts_with("120000 ") {
            if tools.is_none() {
                tools = Some(tool_sources(root)?);
            }
            let name = rel.rsplit('/').next().unwrap_or_default();
            let program = fs::read_link(full(root, rel)).unwrap_or_default();
            let program = program.file_name().and_then(|name| name.to_str());
            let source = |name| tools.as_ref()?.get(name);
            match source(name).or_else(|| source(program?)) {
                Some(source) => source,
                None => continue,
            }
        } else {
            continue;
        };
        let Ok(start) = header(&full(root, source)) else {
            continue;
        };
        if let Some(hint) = hint(&start) {
            found.insert(rel, one_line(head(&hint, cap)));
        } else {
            missing.insert(rel);
        }
    }
    let count = found.len();
    if strict && !missing.is_empty() {
        let (count, all) = (missing.len(), Vec::from_iter(missing).join(", "));
        return Err(format!("index-strict: {count} tracked file(s) matching '{pattern}' have no AI-hint header, so the index would omit them: {all}").into());
    }
    if found.is_empty() {
        return Err(format!("index: no tracked file with an AI-hint matches '{pattern}'").into());
    }
    let lines = found.iter().map(|(rel, hint)| {
        let short = head(hint, 200);
        if short.len() == hint.len() {
            return format!("| `{rel}` | {hint} |");
        }
        let short = short.rsplit_once(' ').map_or(short, |cut| cut.0);
        format!("| `{rel}` | {short}... |")
    });
    let source = format!("the AI-hint headers of {count} file(s) matching {pattern}");
    Ok(listing("| File | What it is |", lines, &source))
}

fn related(root: &str, arg: &str) -> Outcome<String> {
    if arg.is_empty() {
        return Err("related: needs a path, e.g. related:usr/libexec/mios/mios-manual".into());
    }
    let start = header(&full(root, arg)).map_err(|_| format!("related: no such file '{arg}'"))?;
    let line = Regex::new(r"(?im)AI-related:\s*(.+?)\s*(?:-->)?\s*$")?.captures(&start);
    let line = line.ok_or_else(|| format!("related: '{arg}' carries no AI-related header"))?;
    let items = line[1].split(',').map(str::trim);
    let items = items.filter(|item| !item.is_empty());
    let items: String = items.map(|item| format!("- `{item}`\n")).collect();
    Ok(format!(
        "{items}\n<!-- derived from the AI-related header of {arg} -->"
    ))
}

fn units(root: &str) -> String {
    let kinds = "service timer container socket target path mount automount";
    let dirs = "usr/lib/systemd/system usr/share/containers/systemd usr/lib/systemd/user";
    let mut units = Vec::new();
    for dir in dirs.split(' ') {
        for name in names_in(root, dir) {
            let kind = name.rsplit_once('.').map_or("", |cut| cut.1);
            if kinds.split(' ').any(|known| known == kind) {
                let unit = lossy(&full(root, &format!("{dir}/{name}"))).unwrap_or_default();
                let mut lines = unit.lines().map(str::trim);
                let about = lines.find_map(|line| line.strip_prefix("Description="));
                let about = about.map_or("?", |about| about.trim_matches(['\'', '"']));
                let line = format!("| `{name}` | `{dir}` | {about} |");
                units.push((name, line));
            }
        }
    }
    // Stable, so a name found in two directories keeps their order.
    units.sort_by(|a, b| a.0.cmp(&b.0));
    let source = format!("tracked unit files ({} unit(s))", units.len());
    let lines = units.into_iter().map(|unit| unit.1);
    listing("| Unit | Directory | Description |", lines, &source)
}

fn events(root: &str) -> Outcome<String> {
    let known = "\
config.changed|Emitted when mios.toml or runtime configuration changes
blade.role_applied|Emitted when blade archetype role changes
service.failover|Emitted when workload placement failover triggers
security.auth_posture|Emitted when auth posture status changes
agent.tool_call|Emitted when an agent invokes a tool verb
agent.memory_saved|Emitted when an agent saves a fact to memory";
    let schema = lossy(&full(root, "usr/share/mios/postgres/schema-init.sql")).unwrap_or_default();
    let named = Regex::new(r#"['"]([a-z0-9_\-.:]+)['"]\s*,\s*--\s*(.+)"#)?;
    let mut events: BTreeSet<_> = known
        .lines()
        .filter_map(|line| line.split_once('|'))
        .collect();
    let found = named.captures_iter(&schema).map(|found| found.extract().1);
    events.extend(found.map(|[kind, about]| (kind, about.trim())));
    let lines = events
        .iter()
        .map(|(kind, about)| format!("| `{kind}` | {about} |"));
    let source = format!("event schema definitions ({} event(s))", events.len());
    Ok(listing("| Event Kind | Description |", lines, &source))
}

fn features(ssot: &Value) -> String {
    let mut granted: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (archetype, features) in entries(ssot, "blade.archetypes") {
        let one = std::slice::from_ref(features);
        let features = features.as_array().map_or(one, Vec::as_slice);
        for feature in features.iter().filter_map(Value::as_str) {
            granted.entry(feature).or_default().push(archetype);
        }
    }
    let source = format!("[blade.archetypes] SSOT ({} feature(s))", granted.len());
    let lines = granted.into_iter().map(|(feature, mut by)| {
        by.sort_unstable();
        format!("| `{feature}` | `{}` |", by.join("`, `"))
    });
    listing(
        "| Capability / Feature | Granted by Archetypes |",
        lines,
        &source,
    )
}

/// How a phone terminal reaches the IDE of each host role: one row per role of the entry in
/// [[remote.sessions.entries]]. Host and tailnet names stay placeholders: they are the operator's.
fn remote_access(ssot: &Value, id: &str) -> Outcome<String> {
    let find = |list: &str, id: &str| rows(ssot, list).iter().find(|row| text(row, "id") == id);
    let port = |key: &str| at(ssot, "ports")?.get(key)?.as_integer();
    let shown = |port: Option<i64>| port.map_or("None".into(), |port| port.to_string());
    let is_true = |table: &Value, key: &str| cell(table.get(key), "") == "True";

    let entry = find("remote.sessions.entries", id).filter(|entry| text(entry, "type") == "ide");
    let web = entry.and_then(|entry| texts(entry, "transports").next());
    let (Some(entry), Some(web)) = (entry, web) else {
        return Err(
            format!("remote-access: no ide entry '{id}' in [[remote.sessions.entries]]").into(),
        );
    };
    let none = Value::Table(toml::Table::new());
    let web = find("remote.sessions.transports", web).unwrap_or(&none);
    let login = find("remote.sessions.transports", "terminal").map_or("", |t| text(t, "port"));
    let (route_id, account) = (text(web, "route"), text(entry, "account_key"));
    let mut routes = entries(ssot, "tailscale.serve.routes");
    let route = routes
        .find(|(name, _)| *name == route_id)
        .map(|route| route.1);
    let user = at(ssot, account).and_then(Value::as_str);
    let loopback = at(ssot, "network.loopback").and_then(Value::as_str);
    let given = route.zip(port(text(web, "port"))).zip(user.zip(loopback));
    let Some(((route, web_port), (user, loopback))) = given.filter(|_| !login.is_empty()) else {
        return Err(format!("remote-access: entry '{id}' needs its web app's route and [ports] key, the terminal transport, [network].loopback and its account_key").into());
    };
    let v6 = loopback.contains(':');
    let loopback = if v6 {
        format!("[{loopback}]")
    } else {
        loopback.into()
    };
    let served = at(ssot, "tailscale.serve").is_some_and(|serve| is_true(serve, "enabled"));
    let served = served && is_true(route, "enabled");
    let front = is_true(route, "front_door");
    let route_port = port(if front {
        "tailnet_https"
    } else {
        text(route, "upstream")
    });
    let path = Some(text(route, "path"))
        .filter(|path| !path.is_empty())
        .unwrap_or("/");
    let (label, command) = (text(web, "client_label"), text(web, "client_command"));
    let client = |url: String| match command {
        "" => format!("`{url}`"),
        command => format!("`{}`", command.replace("{url}", &url)),
    };
    // The port a WSL guest's Windows host forwards to the guest's sshd.
    let mut dialled = entries(ssot, "remote.transports").map(|entry| entry.1);
    let forwarded = dialled.find(|transport| text(transport, "port") == login);
    let forwarded = forwarded.map_or("", |transport| text(transport, "wsl_port"));
    let host = "<node>.<tailnet>.ts.net";
    // The address every host shares comes first; the node's own is the fallback.
    let services = at(ssot, "tailscale.services").unwrap_or(&none);
    let mut shared = entries(ssot, "tailscale.services").filter(|(_, service)| {
        is_true(service, "enabled") && texts(service, "routes").next() == Some(route_id)
    });
    let shared = shared.next().filter(|_| is_true(services, "enabled"));
    let shared = shared.map(|(name, _)| match port("tailnet_https") {
        None | Some(443) => format!("https://{name}.<tailnet>.ts.net"),
        Some(other) => format!("https://{name}.<tailnet>.ts.net:{other}"),
    });

    let (mut lines, mut configs, mut reached) = (Vec::new(), Vec::new(), BTreeSet::new());
    for role_id in texts(entry, "roles") {
        let role = |id: &str| find("remote.sessions.roles", id).unwrap_or(&none);
        let title = |id: &str| cell(role(id).get("label"), id);
        let (name, role) = (title(role_id), role(role_id));
        let wsl = texts(role, "virtualization").any(|kind| kind == "wsl");
        let key = if wsl && !forwarded.is_empty() {
            forwarded
        } else {
            login
        };
        reached.extend(port(key));
        let ssh_port = shown(port(key));
        let tag = match text(role, "tailscale_tag") {
            "" => "untagged (the default role)".into(),
            tag => format!("`{tag}`"),
        };
        let own = format!("https://{host}:{}{path}", shown(route_port));
        let tailnet = match &shared {
            _ if wsl => "tunnel only: a WSL guest runs no `tailscale serve`".into(),
            _ if !served => format!("off until `[tailscale.serve.routes.{route_id}]` is on"),
            None => client(own),
            Some(origin) => {
                let shared = client(format!("{origin}{path}"));
                format!("{shared} (shared, on every host); this node's own while that does not answer: `{own}`")
            }
        };
        let local = client(format!("http://localhost:{web_port}/"));
        let forward = format!("{web_port}:{loopback}:{web_port}");
        let tunnel = format!("`ssh -L {forward} -p {ssh_port} {user}@{host}`, then {local}");
        let mut login = format!("`ssh -p {ssh_port} {user}@{host}`");
        let via: Vec<_> = texts(role, "reach_via").map(title).collect();
        if !via.is_empty() {
            login += &format!(" (its {} forwards `[ports].{key}`)", via.join(", "));
        }
        lines.push(format!(
            "| {name} | {tag} | {login} | {tailnet} | {tunnel} |\n"
        ));
        configs.push(format!("# {name}\nHost <node>\n  HostName {host}\n  User {user}\n  Port {ssh_port}\n  LocalForward {web_port} {loopback}:{web_port}\n"));
    }
    reached.extend(route_port);
    let list = |list: Vec<String>| Json::List(list.into_iter().map(Json::Str).collect());
    let given = |key: &str| list(texts(services, key).map(str::to_owned).collect());
    // Sorted as text.
    let reached: BTreeSet<_> = reached.iter().map(|port| format!("tcp:{port}")).collect();
    let grant = Json::Dict(vec![
        ("src".into(), given("clients")),
        ("dst".into(), given("host_tags")),
        ("ip".into(), list(Vec::from_iter(reached))),
    ]);
    let note = match label {
        "" => String::new(),
        _ => format!("The IDE commands run in {label}; any browser opens the same URLs.\n\n"),
    };
    let (lines, configs) = (lines.concat(), configs.join("\n"));
    let (route_port, grant) = (shown(route_port), grant.dumps(false, true));
    Ok(format!("\
| Host role | Tailnet tag | Sign in | IDE on the tailnet | IDE through an ssh tunnel |
|---|---|---|---|---|
{lines}
{note}Blink `config` > Hosts, one entry per host (the SSH Config field takes the lines after `Host`):

```
{configs}```

Tailnet grant this access needs (a proposal: the ACL is the operator's). The SSH ports carry the sign-in and the tunnel; tcp:{route_port} is the IDE route's, used once it is on:

```json
{grant}
```

<!-- derived from usr/share/mios/mios.toml [[remote.sessions.entries]] {id}, [[remote.sessions.transports]], [remote.transports], [ports], [network].loopback, {account}, [tailscale.serve.routes.{route_id}], [tailscale.services] -->"))
}

/// Replace the interior of every MIOS-GEN marker pair in tracked Markdown. Nothing outside a pair
/// is ever written, so a table can go wrong but authored prose cannot be lost.
fn cmd_render(args: &Args) -> Outcome<i32> {
    let (root, check) = (&args.root, args.on("check"));
    let ssot = ssot(root)?;
    let mut docs = tracked(root, "*.md");
    markdown_below(root, "usr/share/doc/mios", &mut docs);
    docs.extend(texts(&ssot, "docs.render_extra").map(str::to_owned));
    let docs = BTreeSet::from_iter(docs);

    let open = Regex::new(r"<!--\s*MIOS-GEN:([^\s>]+)\s*-->")?;
    let mut derived = HashMap::new();
    let (mut changed, mut spliced) = (Vec::new(), 0);
    let (mut unknown, mut undefined) = (BTreeSet::new(), Vec::new());
    for doc in docs {
        let path = full(root, &doc);
        let Ok(source) = fs::read(&path) else {
            continue;
        };
        let source = String::from_utf8(source).map_err(|_| format!("{doc} is not UTF-8"))?;
        let (mut out, mut from) = (String::new(), 0);
        while let Some(found) = open.captures_at(&source, from) {
            let (marker, id) = (found.get_match(), &found[1]);
            out += &source[from..marker.end()];
            from = marker.end();
            let close = Regex::new(&format!(r"<!--\s*/MIOS-GEN:{}\s*-->", regex::escape(id)))?;
            let Some(close) = close.find_at(&source, from) else {
                continue;
            };
            let body = derived.entry(id.to_owned());
            match body.or_insert_with(|| derive(root, &ssot, id)) {
                Some(Ok(body)) => {
                    spliced += 1;
                    out += &format!("\n{body}\n");
                    from = close.start();
                }
                Some(Err(problem)) => undefined.push(format!("{doc}: {problem}")),
                None => _ = unknown.insert(id.to_owned()),
            }
            out += &source[from..close.end()];
            from = close.end();
        }
        out += &source[from..];
        if out != source {
            if !check {
                write(&path, &out)?;
            }
            changed.push(doc);
        }
    }
    let (count, stale) = (changed.len(), changed.join("\n  "));
    if !undefined.is_empty() {
        let all = undefined.join("\n  ");
        warn!("MIOS-GEN markers asking for values the SSOT does not define:\n  {all}");
    } else if !unknown.is_empty() {
        let all = Vec::from_iter(unknown).join(", ");
        warn!("unknown MIOS-GEN ids (no deriver): {all}");
    } else if !check {
        say!("rendered {spliced} marker(s); {count} file(s) updated");
        return Ok(0);
    } else if count == 0 {
        say!("derived sections up to date ({spliced} markers)");
        return Ok(0);
    } else {
        warn!("derived sections are stale -- run `mios-manual render`:\n  {stale}");
    }
    Ok(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values were taken from the Python tool on the same input.
    #[test]
    fn text_tables_and_rows_come_out_like_the_python() {
        for (text, title) in [
            ("--- Port map: the ports in use ---", "Port map"),
            ("* why   this\nexists", "why this exists"),
            ("=====", "harvested note"),
            (
                "Some note, that is long enough, to be cut near its sixtieth; char here",
                "Some note, that is long enough, to be cut near its...",
            ),
        ] {
            assert_eq!(slug(text), title);
        }
        let long = "First sentence is quite long and has more than sixty characters.";
        let (tail, solid) = ("tail ".repeat(30), "x".repeat(200));
        for (text, hint) in [
            (format!("# AI-hint: {long} {tail}"), long.to_owned()),
            (solid.clone(), format!("{}...", &solid[..118])),
        ] {
            assert_eq!(summarize_hint(&text, 130), format!("AI-hint: {hint}"));
        }

        let ssot = r#"[docs.sanitize]
path_rewrites = [["C:\\MiOS\\", "/usr/share/mios/"]]
redact_patterns = ["(?i)[a-z_]*(?:password|token)\\s*[:=]+\\s*(?![>\\s])[^\\s\"']{4,}"]
[blade.archetypes]
blade-x = ["gpu"]
blade = "gpu"
[ports.categories.ui]
pinned = { ssh = "22" }"#;
        let ssot = toml::from_str(ssot).unwrap();
        let clean = Sanitizer::new(&ssot).unwrap();
        for (text, expected) in [
            ("see C:\\MiOS\\etc", "see /usr/share/mios/etc"),
            ("HA_PASSWORD = hunter22 x", "[redacted] x"),
            ("DISCORD_TOKEN => none", "DISCORD_TOKEN => none"),
            ("token: abc", "token: abc"),
        ] {
            assert_eq!(clean.clean(text), expected);
        }
        assert!(secret_pattern("(?<=token )x+").is_err());
        assert!(features(&ssot).contains("| `gpu` | `blade`, `blade-x` |"));
        let table = ports(&ssot, "").unwrap();
        assert!(table.contains("| ui | ssh (pinned) | 22 |"));

        // Comments pair as difflib pairs them.
        let chars = |text: &str| text.chars().map(String::from).collect::<Vec<_>>();
        let alignments = [
            ("abxcd", "abcd", &[(0, 0), (1, 1), (3, 2), (4, 3)][..]),
            ("qabxcd", "abycdf", &[(1, 0), (2, 1), (4, 3), (5, 4)]),
            (
                "aabbaabb",
                "bbaabbaa",
                &[(0, 2), (1, 3), (2, 4), (3, 5), (4, 6), (5, 7)],
            ),
        ];
        for (a, b, pairs) in alignments {
            assert_eq!(aligned(&chars(a), &chars(b)), pairs, "{a} {b}");
        }

        // Rows with the same hash all stay, and share a landing.
        let mut ledger = Ledger::default();
        for path in ["b", "a"] {
            let mut row = Row::default();
            (row[PATH], row[SHA]) = (path.into(), "abc".into());
            ledger.add(row);
        }
        ledger.get_mut("abc").unwrap()[LANDED_DOC] = "d.md".into();
        let rows = sorted(ledger.all());
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (rows[0][PATH].as_str(), rows[0][LANDED_DOC].as_str()),
            ("a", "d.md")
        );
    }

    #[test]
    fn commands_change_only_what_they_can_prove() {
        const NOTE: &str = "usr/share/doc/n.md";
        const COMMENT: &str =
            "# one two three\n# four five six\n# seven\n# eight\n# nine\n# ten eleven\n";
        let source = format!("#!/bin/sh\n# AI-hint: x.\necho a\n\n{COMMENT}echo b\n");
        let ssot = "[docs]\nrender_extra = [\"notes.txt\"]\nmax_stale_refs = 9\nmax_overlong_hints = 5\n[ai_tag]\nmax_overlong_hints = 7\n[ports]\nweb = 8200\n[ports.categories.ui]\nmembers = [\"web\", \"\", \"gone\"]\npinned = { ssh = 22 }\n";
        let doc = "keep\n<!-- MIOS-GEN:ports:ui -->\nold\n<!-- /MIOS-GEN:ports:ui -->\nkeep <!-- MIOS-GEN:open -->\n";

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let put = |rel: &str, text: &str| {
            let path = dir.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let run = |words: &str| {
            let words = ["--root", root].into_iter().chain(words.split(' '));
            main(&words.map(String::from).collect::<Vec<_>>())
        };
        // Run a command, then compare its exit code and what a file holds after it.
        let step = |words: &str, code: i32, rel: &str, after: &str| {
            assert_eq!(run(words), code, "{words}");
            let text = fs::read_to_string(dir.path().join(rel)).unwrap();
            assert_eq!(text, after, "{rel} after {words}");
        };
        put("mios.toml", ssot);
        put("a.sh", &source);
        put("notes.txt", doc);
        put("d.md", "<!-- mios-src:abc from a:1-9 -->");
        put(FLOOR, "max_stale_refs\t4\nmax_overlong_hints\t-9\n");

        for words in [
            "nope",
            "ledger --nope",
            "harvest --path",
            "harvest --path --apply",
            "locate",
            "ledger --check=1",
        ] {
            assert_eq!(run(words), 2, "{words}");
        }

        // Only the text between markers is written, and only when the SSOT has the value.
        let table = "| Category | Service | Port |\n|---|---|---|\n| ui | web | 8200 |\n| ui | gone | ? |\n| ui | ssh (pinned) | 22 |\n\n<!-- derived from usr/share/mios/mios.toml [ports.categories] -->";
        let rendered = doc.replace("old", table);
        step("render --check", 1, "notes.txt", doc);
        step("render", 0, "notes.txt", &rendered);
        step("render --check", 0, "notes.txt", &rendered);
        let undefined = doc.replace("ports:ui", "ports:nope");
        put("notes.txt", &undefined);
        step("render", 1, "notes.txt", &undefined);

        // A floor is never raised, and one that is not a number is ignored.
        let floor = "# ratchet_key\tlowest_ceiling_ever_recorded\nmax_stale_refs\t4\nmax_overlong_hints\t7\n";
        step("coverage --write-floor", 0, FLOOR, floor);

        // A comment is deleted only once a doc holds it; the ledger makes its own directory.
        fs::remove_dir_all(dir.path().join("usr")).unwrap();
        put("usr/share/mios/mios.toml", "[docs]\n");
        step("ledger", 0, "a.sh", &source);
        step("ledger --check", 0, "a.sh", &source);
        step("prune --path a.sh", 1, "a.sh", &source);
        let passage = "### one two three four five six seven eight nine ten eleven\n\none two three\nfour five six\nseven\neight\nnine\nten eleven\n\n<!-- mios-src:b3e1b317985d from a.sh:5-10 -->\n";
        let note = format!("{HARVEST_HEADER}{passage}");
        let harvest = format!("harvest --path a.sh --to {NOTE}");
        step(&harvest, 0, NOTE, &note);
        step(&harvest, 0, NOTE, &note);
        step("prune --path a.sh", 0, "a.sh", &source.replace(COMMENT, ""));
        step("ledger", 0, LEDGER, "# path\tstart_line\tend_line\tlines\twords\tsha12\tclass\treason\tas\tstale\tlanded_doc\tlanded_anchor\tlanded_words\tpruned\na.sh\t\t\t6\t11\tb3e1b317985d\tMIGRATE\tnarrative-rationale\t\t0\tusr/share/doc/n.md\tmios-src:b3e1b317985d\t11\t1\na.sh\t\t\t2\t3\tf765d7ec50bf\tSTAY\tai-header\t\t0\t\t\t\t0\n");
        step("landing", 0, NOTE, &note);
        put(NOTE, "");
        step("landing", 1, NOTE, "");

        // Nor does a stub prove a landing: the doc needs the hash and most of the words.
        let mut landing = Landing::new(root, &Policy::default());
        for (sha12, words, proved) in [
            ("abc", "89", false),
            ("abc", "90", true),
            ("abc", "", false),
            ("abc", "x", false),
            ("def", "100", false),
        ] {
            let mut row = Row::default();
            (row[SHA], row[WORDS], row[LANDED_DOC]) = (sha12.into(), "100".into(), "d.md".into());
            row[LANDED_WORDS] = words.into();
            assert_eq!(landing.proves(&row), proved, "{sha12} {words}");
        }
    }

    #[test]
    fn from_test_mios_manual() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let put = |rel: &str, text: &str| {
            let path = dir.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let get = |rel: &str| fs::read_to_string(dir.path().join(rel)).unwrap();
        let git = |words: &str| git(root, &words.split(' ').collect::<Vec<_>>()).unwrap();
        let empty = Value::Table(toml::Table::new());
        let index = |pattern: &str| index(root, &empty, pattern, false).map_err(|e| e.to_string());

        // Without a repository the index is refused, not reported as empty.
        let refused = "index: cannot enumerate tracked source modes";
        assert_eq!(index("tools/*").unwrap_err(), refused);

        // A tracked link's target belongs to the host, so only the source file gives a hint, as it is on disk.
        git("init -q");
        put("tools/source", "# AI-hint: canonical source.\n");
        put("tools/target", "/usr/bin/host-runtime-alias\n");
        let target = git("hash-object -w tools/target");
        fs::remove_file(dir.path().join("tools/target")).unwrap();
        put("tools/alias", "# AI-hint: installed runtime wrapper.\n");
        git("add tools/source");
        git(&format!(
            "update-index --add --cacheinfo 120000,{},tools/alias",
            target.trim()
        ));
        for (source, alias) in [("canonical", "installed"), ("updated", "changed")] {
            put("tools/source", &format!("# AI-hint: {source} source.\n"));
            put("tools/alias", &format!("# AI-hint: {alias} wrapper.\n"));
            let listed = index("tools/*").unwrap();
            assert!(
                listed.contains(&format!("| `tools/source` | {source} source. |")),
                "{listed}"
            );
            assert!(!listed.contains("tools/alias"), "{listed}");
        }

        // A comment whose ids were rewritten keeps its landing; one whose words changed does not.
        put("usr/share/mios/mios.toml", "[docs]\n");
        let comments = |first: &str, second: &str| {
            put(
                "tool.sh",
                &format!("# {first}\necho a\n\n# {second}\necho b\n"),
            );
            let blocks = lex(&full(root, "tool.sh"), None).0;
            [0, 1].map(|n: usize| blocks[n].sha12.clone())
        };
        let first = "Closes K-001 by folding the parser into the gate.";
        let old = comments(first, "The second note explains the retry budget.");
        let [a, b] = &old;
        put(
            "doc.md",
            &format!("<!-- mios-src:{a} -->\nCloses K-001.\n<!-- mios-src:{b} -->\nRetry.\n"),
        );
        let landed = |sha12: &String| {
            let mut row = Row::default();
            (row[PATH], row[SHA], row[LANDED_DOC]) =
                ("tool.sh".into(), sha12.clone(), "doc.md".into());
            row
        };
        put(LEDGER, &table(old.iter().map(landed).collect()));
        git("add -A");
        git("-c user.name=t -c user.email=t@t commit -qm before");
        let new = comments(
            "Closes task_1 by folding the parser into the gate.",
            "The second note explains the timeout budget instead.",
        );
        assert_ne!(new[0], old[0]);
        let words = ["--root", root, "rehash", "--from", "HEAD"].map(String::from);
        assert_eq!(main(&words), 0);
        for rel in [LEDGER, "doc.md"] {
            let text = get(rel);
            assert!(
                text.contains(&new[0]) && text.contains(&old[1]),
                "{rel}: {text}"
            );
            assert!(
                !text.contains(&old[0]) && !text.contains(&new[1]),
                "{rel}: {text}"
            );
        }
    }
}
