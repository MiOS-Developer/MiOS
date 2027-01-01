// AI-hint: One-shot utility that normalizes MiOS-owned text by replacing non-ASCII typographic characters and emojis with ASCII equivalents; byte-identical port of the retired tools/ascii-sweep.py.
// AI-doc: usr/share/doc/mios/manual/tools.md
// Python ranges 1F600-1F64F, 1F680-1F6FF and 1F900-1F9FF are subsets of 1F300-1FAFF.
// AI-related: tools/native/Cargo.toml, tools/native/mios-ascii-sweep/tests/cli.rs

//! `mios-ascii-sweep [--apply] [--paths P...]` -- dry-run by default.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

const TYPOGRAPHIC: &[(&str, &str)] = &[
    ("\u{2014}", "--"),
    ("\u{2013}", "-"),
    ("\u{2212}", "-"),
    ("\u{2018}", "'"),
    ("\u{2019}", "'"),
    ("\u{201a}", "'"),
    ("\u{201b}", "'"),
    ("\u{201c}", "\u{22}"),
    ("\u{201d}", "\u{22}"),
    ("\u{201e}", "\u{22}"),
    ("\u{201f}", "\u{22}"),
    ("\u{a0}", " "),
    ("\u{202f}", " "),
    ("\u{200b}", ""),
    ("\u{200c}", ""),
    ("\u{200d}", ""),
    ("\u{feff}", ""),
    ("\u{2026}", "..."),
    ("\u{b7}", "*"),
    ("\u{2022}", "*"),
    ("\u{2023}", "*"),
    ("\u{2043}", "-"),
    ("\u{ab}", "\u{22}"),
    ("\u{bb}", "\u{22}"),
    ("\u{2039}", "<"),
    ("\u{203a}", ">"),
    ("\u{2032}", "'"),
    ("\u{2033}", "\u{22}"),
    ("\u{2010}", "-"),
    ("\u{2500}", "-"),
    ("\u{2501}", "-"),
    ("\u{2550}", "="),
    ("\u{2502}", "|"),
    ("\u{2503}", "|"),
    ("\u{2551}", "|"),
    ("\u{250c}", "+"),
    ("\u{2510}", "+"),
    ("\u{2514}", "+"),
    ("\u{2518}", "+"),
    ("\u{250f}", "+"),
    ("\u{2513}", "+"),
    ("\u{2517}", "+"),
    ("\u{251b}", "+"),
    ("\u{2554}", "+"),
    ("\u{2557}", "+"),
    ("\u{255a}", "+"),
    ("\u{255d}", "+"),
    ("\u{251c}", "+"),
    ("\u{2524}", "+"),
    ("\u{252c}", "+"),
    ("\u{2534}", "+"),
    ("\u{253c}", "+"),
    ("\u{2192}", "->"),
    ("\u{2190}", "<-"),
    ("\u{2191}", "^"),
    ("\u{2193}", "v"),
    ("\u{25b6}", ">"),
    ("\u{25c0}", "<"),
    ("\u{25b2}", "^"),
    ("\u{25bc}", "v"),
    ("\u{25aa}", "*"),
    ("\u{25ab}", "*"),
    ("\u{b1}", "+/-"),
    ("\u{d7}", "x"),
    ("\u{f7}", "/"),
    ("\u{20ac}", "EUR"),
    ("\u{a3}", "GBP"),
    ("\u{a5}", "JPY"),
    ("\u{a2}", "c"),
    ("\u{a7}", "S"),
    ("\u{b0}", " deg"),
    ("\u{a9}", "(c)"),
    ("\u{ae}", "(R)"),
    ("\u{2122}", "(TM)"),
    ("\u{200e}", ""),
    ("\u{200f}", ""),
];
const STATUS_EMOJI: &[(&str, &str)] = &[
    ("\u{2705}", "[ok]"),
    ("\u{2713}", "[ok]"),
    ("\u{2714}", "[ok]"),
    ("\u{2717}", "[x]"),
    ("\u{2718}", "[x]"),
    ("\u{26a0}", "[!]"),
    ("\u{26a0}\u{fe0f}", "[!]"),
    ("\u{2139}", "[i]"),
    ("\u{2139}\u{fe0f}", "[i]"),
    ("\u{26d4}", "[!]"),
    ("\u{2728}", ""),
    ("\u{2733}", "*"),
    ("\u{2734}", "*"),
    ("\u{2755}", "[!]"),
    ("\u{2757}", "[!]"),
];

const TEXT_EXTS: &[&str] = &[
    ".md",
    ".txt",
    ".sh",
    ".bash",
    ".zsh",
    ".ps1",
    ".psd1",
    ".py",
    ".pl",
    ".rb",
    ".toml",
    ".yaml",
    ".yml",
    ".json",
    ".jsonl",
    ".conf",
    ".cfg",
    ".ini",
    ".rules",
    ".preset",
    ".target",
    ".service",
    ".socket",
    ".timer",
    ".mount",
    ".path",
    ".container",
    ".image",
    ".network",
    ".volume",
    ".te",
    ".fc",
    ".if",
    ".kbd",
    ".env",
    ".xml",
];
const TEXT_BASENAMES: &[&str] = &[
    "Containerfile",
    "Justfile",
    "Dockerfile",
    "Makefile",
    "LICENSE",
    "VERSION",
    ".gitignore",
    ".gitattributes",
    ".editorconfig",
    ".clinerules",
    ".cursorrules",
    ".env",
    ".env.mios",
    "env.defaults",
];
const SKIP_PATTERNS: &[&str] = &[
    "var/lib/mios/embeddings/",
    "var/lib/mios/training/",
    "var\\lib\\mios\\embeddings\\",
    "var\\lib\\mios\\training\\",
    "tools/ascii-sweep.py",
    "tools\\ascii-sweep.py",
];

type Counts = BTreeMap<&'static str, usize>;

fn decorative(c: char) -> bool {
    matches!(c as u32,
        0x1F300..=0x1FAFF
        | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0xFE0F)
}

fn lookup(table: &'static [(&'static str, &'static str)], key: &str) -> Option<&'static str> {
    table.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

/// Python `Path.suffix`: text after the last dot, empty for leading-dot or trailing-dot names.
fn suffix(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => &name[i..],
        _ => "",
    }
}

fn shebang_is_text(path: &Path) -> bool {
    use std::io::Read;
    let Ok(f) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = Vec::new();
    if f.take(512).read_to_end(&mut head).is_err() {
        return false;
    }
    head.starts_with(b"#!") && !head.contains(&0)
}

fn is_text_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if TEXT_BASENAMES.contains(&name.as_str()) {
        return true;
    }
    let sfx = suffix(&name);
    if TEXT_EXTS.contains(&sfx.to_lowercase().as_str()) {
        return true;
    }
    sfx.is_empty() && shebang_is_text(path)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.exists() && is_text_file(&p) {
            out.push(p);
        }
    }
}

fn list_tracked_files() -> Vec<PathBuf> {
    let out = Command::new("git")
        .args(["ls-files", "-z"])
        .stderr(Stdio::null())
        .output();
    let Ok(out) = out
        .map_err(|_| ())
        .and_then(|o| if o.status.success() { Ok(o) } else { Err(()) })
    else {
        let mut files = Vec::new();
        walk(Path::new("."), &mut files);
        return files;
    };
    let mut files = Vec::new();
    for raw in out.stdout.split(|b| *b == 0) {
        if raw.is_empty() {
            continue;
        }
        let rel = String::from_utf8_lossy(raw).into_owned();
        let p = PathBuf::from(&rel);
        if !p.exists() || SKIP_PATTERNS.iter().any(|s| rel.starts_with(s)) || !is_text_file(&p) {
            continue;
        }
        files.push(p);
    }
    files
}

fn bump(counts: &mut Counts, key: &'static str) {
    *counts.entry(key).or_insert(0) += 1;
}

fn sweep_text(text: &str) -> (String, Counts) {
    let mut counts = Counts::new();
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if i + 1 < chars.len() {
            let mut pair = String::new();
            pair.push(ch);
            pair.push(chars[i + 1]);
            if let Some(r) = lookup(STATUS_EMOJI, &pair) {
                out.push_str(r);
                bump(&mut counts, "status_emoji_pair");
                i += 2;
                continue;
            }
        }
        let mut buf = [0u8; 4];
        let one: &str = ch.encode_utf8(&mut buf);
        if let Some(r) = lookup(STATUS_EMOJI, one) {
            out.push_str(r);
            bump(&mut counts, "status_emoji");
        } else if let Some(r) = lookup(TYPOGRAPHIC, one) {
            out.push_str(r);
            bump(&mut counts, "typographic");
        } else {
            out.push(ch);
        }
        i += 1;
    }
    let mut final_text = String::with_capacity(out.len());
    for c in out.chars() {
        if decorative(c) {
            bump(&mut counts, "decorative_emoji");
        } else {
            final_text.push(c);
        }
    }
    (final_text, counts)
}

fn fmt_counts(c: &BTreeMap<&str, usize>) -> String {
    c.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn main() -> ExitCode {
    let mut apply = false;
    let mut paths: Option<Vec<String>> = None;
    for a in std::env::args().skip(1) {
        match a.as_str() {
            "--apply" => apply = true,
            "--paths" => paths = Some(paths.unwrap_or_default()),
            "-h" | "--help" => {
                println!("usage: mios-ascii-sweep [--apply] [--paths [PATH ...]]");
                return ExitCode::SUCCESS;
            }
            _ => match paths.as_mut() {
                Some(p) => p.push(a),
                None => {
                    eprintln!("mios-ascii-sweep: unrecognized argument: {a}");
                    return ExitCode::from(2);
                }
            },
        }
    }
    let files: Vec<PathBuf> = match paths {
        // Python treats an empty --paths list as unset.
        Some(p) if !p.is_empty() => p
            .into_iter()
            .map(PathBuf::from)
            .filter(|p| p.exists() && is_text_file(p))
            .collect(),
        _ => list_tracked_files(),
    };
    let mut grand: BTreeMap<&str, usize> = BTreeMap::new();
    let mut touched = 0usize;
    let mut report = String::new();
    for p in &files {
        let Ok(raw) = std::fs::read(p) else { continue };
        if raw.iter().take(8192).any(|b| *b == 0) {
            continue;
        }
        let Ok(text) = String::from_utf8(raw) else {
            continue;
        };
        let (new, counts) = sweep_text(&text);
        if counts.is_empty() {
            continue;
        }
        touched += 1;
        for (k, v) in &counts {
            *grand.entry(k).or_insert(0) += v;
        }
        let _ = writeln!(report, "{}: {}", p.display(), fmt_counts(&counts));
        if apply && new != text {
            if let Err(e) = std::fs::write(p, new) {
                eprintln!("mios-ascii-sweep: {}: {e}", p.display());
                return ExitCode::from(1);
            }
        }
    }
    print!("{report}");
    println!(
        "\n[{}] touched {touched} files; {}",
        if apply { "apply" } else { "dry-run" },
        fmt_counts(&grand)
    );
    ExitCode::SUCCESS
}
