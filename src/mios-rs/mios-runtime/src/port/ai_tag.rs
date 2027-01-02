// AI-hint: Writes the AI header (hint, related files, functions) on every taggable file, and defines which files are taggable for the tools that read those headers.
// AI-related: usr/lib/mios/mios_tools/ai_tag.py, usr/libexec/mios/mios-ai-tag, usr/libexec/mios/mios-ai-hint-coverage, usr/share/mios/mios.toml
use crate::support::{self, Json, Outcome};
use regex::Regex;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Read, Write},
    path::Path,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-ai-tag", main)];

const EXT: &str = " .md .sh .bash .py .toml .yaml .yml .container .service .path .timer .socket \
    .mount .target .conf .te .fc .if .html .js .css .ps1 .rules .env .sql .jinja .j2 .repo .ini \
    .cfg .network .volume .pod .build .image .kargs .bu .tmpl .in .preset .desktop .pp .spec .star \
    .txt .gitignore .gitattributes .editorconfig .dockerignore .cron .sudoers .pam .mod .bat .cmd \
    .rs .snap .psm1 .qml .nft .ks .template .defaults ";
const BASENAMES: &str = " Containerfile Dockerfile Justfile justfile Makefile Modelfile Kitfile \
    .gitignore .gitattributes .dockerignore .editorconfig .bashrc .profile ";
const NO_COMMENTS: &str = " .json .jsonl .map .csv .tsv ";

// Files that must stay header-free: agent prompts, vendored or mirrored copies, generator
// outputs and formats without comments. Anchored to whole path components, so a code
// directory that only shares a name stays taggable.
const SKIP_DIR: &str = r"(?x)(^|/)(\.git|\.venv|venv|node_modules|site-packages|__pycache__|web_dist|
    dist|assets|\.cache|\.mypy_cache|\.pytest_cache|\.ruff_cache|target|
    base-qwen[^/]*|\.idea|\.vscode-test|finetune/venv|\.gemini|\.rustup|
    \.tmp\.driveupload|tr_clone|tr_remote|shellcheck-v[0-9.]+|
    \.agents|\.artifacts|\.(claude|opencode)/(agents|commands)|\.(codex|vibe|github)/agents|commands/(claude|codex|copilot|spark)|
    usr/share/mios/open-webui/system-prompts|
    usr/share/mios/(vendored|extensions|postgres/migrations)|tests/templates/golden|
    tests/(golden(\.txt)?|snapshots|cmd|cli|fixtures/cdi)|docs/agy/w10-live-boot)(/|$)";
const SKIP_SUFFIX: &str = r"(?xi)
    \.(gguf|safetensors|bin|pt|pth|onnx|png|jpg|jpeg|gif|ico|webp|svg|woff2?|
    ttf|otf|so|o|a|zip|gz|xz|zst|tar|whl|pyc|wasm|pdf|mp4|mp3|lock)$|
    \.json\.tmpl$|
    (^|/)(\.mios/system-prompt\.md|\.prompt\.md|TASKS\.md|automation/lib/globals\.(sh|ps1)|
    usr/share/mios/(names\.generated\.txt|referenced_names\.txt|reference/env-baseline\.txt)|
    \.devcontainer/Containerfile|usr/share/mios/windows/MiOS-[^/]*\.cfg)$";

const TEACHER_PROMPT: &str = "You document a codebase FOR AI AGENTS. Write ONE dense line (<=240 chars) \
    stating WHAT THE FILE IS and its ROLE/USE in the MiOS system -- for a script/tool/config, what an \
    agent would use it for or what it controls. Be concrete (name the component/port/effect), not \
    generic. No preamble, no file name, no quotes, no markdown -- just the one line.";
const BOM: &[u8] = b"\xef\xbb\xbf";

pub struct Tagger {
    hint_cap: usize,
    /// Directories whose files stay header-free.
    pub skip_dir: Regex,
    skip_suffix: Regex,
    header: Regex,
    marker: Regex,
    hint: Regex,
    wrapped: Regex,
    indent: Regex,
    docstring: Regex,
    imports: Regex,
    /// What `related` collects from any file, in order.
    mentions: [Regex; 4],
    localhost: Regex,
    py_names: [Regex; 2],
    sh_names: [Regex; 2],
}

impl Tagger {
    pub fn new(ssot: &toml::Value) -> Outcome<Self> {
        let cap = support::at(ssot, "ai_tag.hint_max_chars").and_then(toml::Value::as_integer);
        Ok(Self {
            hint_cap: cap.map_or(3000, |n| n.max(0) as usize),
            skip_dir: Regex::new(SKIP_DIR)?,
            skip_suffix: Regex::new(SKIP_SUFFIX)?,
            header: Regex::new(r"(?i)^[#/<!;\-*\s]*AI-(?:hint|related|functions):")?,
            marker: Regex::new(r"(?i)AI-(?:hint|related|functions):")?,
            hint: Regex::new(r"(?i)AI-hint:\s*(.+?)\s*(?:-->)?\s*$")?,
            wrapped: Regex::new(r"^[#/<!;\-*\s]*\s{2,}\S")?,
            indent: Regex::new(r"^[#/<!;\-*\s]*\s{2,}")?,
            docstring: Regex::new(r#"(?sm)^\s*[ru]?(?:"""(.+?)"""|'''(.+?)''')"#)?,
            imports: Regex::new(r"(?m)^\s*from\s+([\w.]+)\s+import|^\s*import\s+([\w.]+)")?,
            mentions: [
                Regex::new(r"(?:source|\.)\s+([/\w.\-]+\.(?:sh|bash))")?,
                Regex::new(r"(/usr/(?:lib|libexec|share)/mios/[\w./\-]+|/etc/mios/[\w./\-]+)")?,
                Regex::new(r"\b(mios-[\w-]+)\b")?,
                Regex::new(r"\b([\w-]+\.(?:service|container|timer|socket|target|mount))\b")?,
            ],
            localhost: Regex::new(r"localhost:(\d{2,5})")?,
            py_names: [
                Regex::new(r"(?m)^\s*(?:async\s+)?def\s+([a-zA-Z_]\w*)")?,
                Regex::new(r"(?m)^\s*(class\s+[A-Z]\w*)")?,
            ],
            sh_names: [
                Regex::new(r"(?m)^\s*(?:function\s+)?([a-zA-Z_][\w-]*)\s*\(\)\s*\{?")?,
                Regex::new(r"(?m)^\s*function\s+([a-zA-Z_][\w-]*)")?,
            ],
        })
    }

    /// One line, without surrounding quotes, cut at the hint cap.
    fn clean(&self, text: &str) -> String {
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        line.trim_matches(['"', '\'', ' '])
            .chars()
            .take(self.hint_cap)
            .collect()
    }

    /// The hint a file's own header carries, wrapped lines joined; empty without one.
    pub fn existing_hint(&self, head: &str) -> String {
        let lines = splitlines(head);
        let mut lines = lines.iter().take(40);
        let Some(hint) = lines.find_map(|line| self.hint.captures(line)) else {
            return String::new();
        };
        let trim = |s: &str| s.trim().trim_end_matches(['-', '>']).trim().to_owned();
        let mut text = trim(&hint[1]);
        for line in lines.take_while(|l| !self.header.is_match(l) && self.wrapped.is_match(l)) {
            text.push(' ');
            text.push_str(&trim(&self.indent.replace(line, "")));
        }
        self.clean(&text)
    }

    /// A description the file already gives: front matter, docstring or first prose comment.
    fn description(&self, head: &str, path: &str) -> String {
        let lines = splitlines(head);
        if lines.first().is_some_and(|line| line.trim() == "---") {
            let matter = lines.iter().take(60).skip(1);
            let found = matter
                .take_while(|line| line.trim() != "---")
                .filter_map(|line| line.trim_start().strip_prefix("description:"))
                .find(|text| !text.is_empty());
            if let Some(text) = found {
                return self.clean(text);
            }
        }
        if path.ends_with(".py") {
            if let Some(text) = groups(&self.docstring, head).next() {
                return self.clean(text);
            }
        }
        let mut started = false;
        for line in lines.iter().take(30).map(|line| line.trim()) {
            if !started
                && (line.is_empty()
                    || line == "---"
                    || line.starts_with("#!")
                    || self.marker.is_match(line))
            {
                continue;
            }
            let comment = ["# ", "// ", "* ", "-- ", "<!-- "];
            if comment.iter().any(|mark| line.starts_with(mark)) || line == "#" || line == "//" {
                started = true;
                let text = self.clean(
                    line.trim_start_matches(['#', '/', '*', '-', '<', '!', ' '])
                        .trim_end_matches(['-', '>']),
                );
                let bare_path = |c: char| c.is_alphanumeric() || "_/.-".contains(c);
                if !text.contains("://") && !text.chars().all(bare_path) {
                    return text;
                }
            } else if started {
                break;
            }
        }
        String::new()
    }

    fn functions(&self, content: &str, path: &str) -> String {
        let names = if path.ends_with(".py") {
            &self.py_names
        } else {
            &self.sh_names
        };
        let found = names
            .iter()
            .flat_map(|names| groups(names, content))
            .map(|name| name.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|name| !name.starts_with("_test"));
        distinct(found, 12)
    }

    fn related(&self, content: &str, path: &str) -> String {
        let python = if path.ends_with(".py") { content } else { "" };
        let found = groups(&self.imports, python)
            .filter(|module| module.starts_with("mios") || module.starts_with('.'))
            .chain(self.mentions.iter().flat_map(|re| groups(re, content)))
            .map(str::to_owned)
            .chain(groups(&self.localhost, content).map(|port| format!("localhost:{port}")))
            .filter(|name| name != basename(path));
        distinct(found, 10)
    }

    /// Replace the header block in `raw`, or insert one after a shebang or front matter.
    /// The byte-order mark and the line ending are kept.
    fn retag(&self, raw: &[u8], style: &str, block: &str) -> Vec<u8> {
        let (bom, raw) = raw.strip_prefix(BOM).map_or((&b""[..], raw), |r| (BOM, r));
        let crlf = raw[..raw.len().min(65536)].windows(2).any(|w| w == b"\r\n");
        let text = String::from_utf8_lossy(raw).replace("\r\n", "\n");
        let mut lines: Vec<&str> = text.split('\n').collect();
        let old = lines.iter().position(|line| self.header.is_match(line));
        let (start, end) = match old {
            Some(start) => {
                let rest = lines[start..].iter().take_while(|line| {
                    self.header.is_match(line)
                        || self.wrapped.is_match(line)
                        || matches!(line.trim(), "-->" | "*/")
                });
                (start, start + rest.count())
            }
            None if lines[0].trim_start().starts_with("#!") => (1, 1),
            None if style == "md" && lines[0].trim() == "---" => {
                let close = lines
                    .iter()
                    .take(80)
                    .skip(1)
                    .position(|l| l.trim() == "---");
                let at = close.map_or(0, |index| index + 2);
                (at, at)
            }
            None => (0, 0),
        };
        lines.splice(start..end, block.split('\n'));
        let text = lines.join(if crlf { "\r\n" } else { "\n" });
        [bom, text.as_bytes()].concat()
    }

    /// Whether the name says this file takes a header.
    pub fn indexable(&self, path: &str) -> bool {
        if self.skip_suffix.is_match(path) {
            return false;
        }
        let ext = extension(path);
        if listed(NO_COMMENTS, &ext) {
            return false;
        }
        listed(EXT, &ext)
            || listed(BASENAMES, basename(path))
            || (ext.is_empty() && start_of(path, 2).is_some_and(|bytes| bytes == b"#!"))
    }

    /// `[aihints.<tool>]` in `root`'s mios.toml: hints by path for compiled programs, which
    /// have no header to carry one.
    pub fn sidecars(&self, root: &str) -> BTreeMap<String, String> {
        let ssot = std::fs::read_to_string(Path::new(root).join("usr/share/mios/mios.toml"))
            .ok()
            .and_then(|text| text.parse::<toml::Table>().ok())
            .unwrap_or_default();
        let rows = ssot.get("aihints").and_then(toml::Value::as_table);
        rows.into_iter()
            .flat_map(toml::Table::values)
            .filter_map(|row| {
                let path = plain(row.get("path")?);
                let path = path.trim().trim_start_matches('/');
                let hint = self.clean(&plain(row.get("hint")?));
                let named = !path.is_empty() && !hint.is_empty();
                named.then(|| (path.replace('\\', "/"), hint))
            })
            .collect()
    }

    /// The file's own hint, else the one `root`'s `sidecars` give it.
    pub fn hint_for(
        &self,
        path: &str,
        head: &str,
        root: &str,
        sidecars: &BTreeMap<String, String>,
    ) -> String {
        let own = self.existing_hint(head);
        if !own.is_empty() {
            return own;
        }
        let rel = Path::new(path)
            .strip_prefix(root)
            .unwrap_or(Path::new(path));
        sidecars
            .get(&*rel.to_string_lossy())
            .cloned()
            .unwrap_or_default()
    }

    /// Every taggable file under `roots`: compiled programs with a sidecar first, then the
    /// tracked files of a work tree, or all files where there is none.
    pub fn walk(&self, roots: &[String]) -> Vec<String> {
        let mut found = Vec::new();
        for root in roots {
            let at = |rel: &str| Path::new(root).join(rel).to_string_lossy().into_owned();
            let sidecars = self.sidecars(root);
            let compiled = sidecars.keys().map(|rel| at(rel));
            found.extend(compiled.filter(|p| Path::new(p).is_file() && !is_text(p)));
            // `git -C ""` means the current directory; an unset variable must not tag that.
            if root.is_empty() {
                continue;
            }
            match support::run(&["git", "-C", root, "ls-files", "-z"], None, None) {
                Ok(done) if done.code == 0 => {
                    let names = String::from_utf8_lossy(&done.stdout).into_owned();
                    let mut names: Vec<_> = names.split('\0').filter(|n| !n.is_empty()).collect();
                    names.sort_unstable();
                    names.retain(|rel| !self.skip_dir.is_match(rel));
                    let files = names.into_iter().map(at);
                    found.extend(files.filter(|path| self.takes_header(path)));
                }
                _ if self.skip_dir.is_match(root) => {}
                _ => self.descend(Path::new(root), &mut found),
            }
        }
        found
    }

    fn takes_header(&self, path: &str) -> bool {
        Path::new(path).is_file() && self.indexable(path) && is_text(path)
    }

    fn descend(&self, dir: &Path, found: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort_unstable();
        let (dirs, files): (Vec<_>, Vec<_>) = paths.into_iter().partition(|path| path.is_dir());
        let files = files.iter().map(|p| p.to_string_lossy().into_owned());
        found.extend(files.filter(|path| self.takes_header(path)));
        for dir in dirs {
            if !dir.is_symlink() && !self.skip_dir.is_match(&dir.to_string_lossy()) {
                self.descend(&dir, found);
            }
        }
    }

    /// Ask the teacher lane for a hint.
    fn generate(&self, endpoint: &str, model: &str, path: &str, head: &str) -> Outcome<String> {
        let rel = path.split_once("/mnt/c/").map_or(path, |cut| cut.1);
        let user = format!(
            "Path: {rel}\n\nFirst lines:\n{}\n\nOne-line AI-hint:",
            first_chars(head, 2400)
        );
        let request = serde_json::json!({
            "model": model, "stream": false, "temperature": 0.0, "max_tokens": 160,
            "messages": [{"role": "system", "content": TEACHER_PROMPT},
                         {"role": "user", "content": user}],
            "chat_template_kwargs": {"enable_thinking": false},
        });
        let reply = support::http(
            "POST",
            &format!("{}/v1/chat/completions", endpoint.trim_end_matches('/')),
            &[("Content-Type", "application/json")],
            Some(request.to_string().as_bytes()),
            Duration::from_secs(90),
        )?;
        if !(200..300).contains(&reply.status) {
            return Err(format!("HTTP {}", reply.status).into());
        }
        let body: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(&reply.body)?;
        Ok(self.clean(splitlines(answer(&body)?.trim()).first().unwrap_or(&"")))
    }
}

/// The text of the first choice, empty when there is none. A reply of another shape is an
/// error, so the caller falls back to the file's own words.
fn answer(body: &serde_json::Map<String, serde_json::Value>) -> Outcome<&str> {
    use serde_json::Value;
    let first = match body.get("choices") {
        None | Some(Value::Null) => return Ok(""),
        Some(Value::Array(choices)) if choices.is_empty() => return Ok(""),
        Some(choices) => choices.get(0).and_then(Value::as_object),
    };
    let message = match first.ok_or("malformed choices")?.get("message") {
        None | Some(Value::Null) => return Ok(""),
        Some(message) => message.as_object().ok_or("malformed message")?,
    };
    for key in ["content", "reasoning_content"] {
        match message.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::String(text)) if text.is_empty() => {}
            Some(Value::String(text)) => return Ok(text),
            Some(_) => return Err(format!("{key} is not text").into()),
        }
    }
    Ok("")
}

/// `str(value or "")`: a sidecar's path or hint may be a bare number.
fn plain(value: &toml::Value) -> String {
    match value {
        toml::Value::String(text) => text.clone(),
        toml::Value::Boolean(yes) => if *yes { "True" } else { "" }.into(),
        toml::Value::Integer(0) => String::new(),
        toml::Value::Float(n) if *n == 0.0 => String::new(),
        toml::Value::Float(n) => support::float_repr(*n),
        toml::Value::Array(rows) if rows.is_empty() => String::new(),
        toml::Value::Table(rows) if rows.is_empty() => String::new(),
        other => other.to_string(),
    }
}

/// The first group that took part in each match.
fn groups<'t>(re: &'t Regex, text: &'t str) -> impl Iterator<Item = &'t str> {
    re.captures_iter(text)
        .filter_map(|found| found.iter().skip(1).flatten().next().map(|m| m.as_str()))
}

fn distinct(names: impl Iterator<Item = String>, limit: usize) -> String {
    let mut seen = HashSet::new();
    let names: Vec<_> = names
        .filter(|name| seen.insert(name.clone()))
        .take(limit)
        .collect();
    names.join(", ")
}

/// Python's str.splitlines().
fn splitlines(text: &str) -> Vec<&str> {
    let breaks = |c| {
        matches!(
            c,
            '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    };
    let mut lines: Vec<&str> = text
        .split('\n')
        .flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split(breaks))
        .collect();
    if lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines
}

fn first_chars(text: &str, count: usize) -> &str {
    text.char_indices()
        .nth(count)
        .map_or(text, |(end, _)| &text[..end])
}

fn listed(list: &str, name: &str) -> bool {
    !name.is_empty() && list.split(' ').any(|item| item == name)
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Lower-case, with its dot; a leading dot starts a name, not an extension.
fn extension(path: &str) -> String {
    let name = basename(path).trim_start_matches('.');
    name.rfind('.')
        .map_or(String::new(), |dot| name[dot..].to_lowercase())
}

pub fn start_of(path: &str, count: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let file = std::fs::File::open(path).ok()?;
    file.take(count).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

pub fn is_text(path: &str) -> bool {
    start_of(path, 2048).is_some_and(|bytes| !bytes.contains(&0))
}

fn comment_style(path: &str) -> &'static str {
    match extension(path).as_str() {
        ".md" | ".html" => "md",
        ".css" => "slashstar",
        ".js" | ".rs" | ".qml" => "slash",
        ".sql" => "dashdash",
        _ => "hash",
    }
}

fn header_block(style: &str, hint: &str, related: &str, functions: &str) -> String {
    let rows: Vec<_> = [
        ("AI-hint", hint),
        ("AI-related", related),
        ("AI-functions", functions),
    ]
    .iter()
    .filter(|row| !row.1.is_empty())
    .map(|(key, value)| format!("{key}: {value}"))
    .collect();
    match style {
        "md" => format!("<!-- {} -->", rows.join("\n     ")),
        "slashstar" => format!("/* {} */", rows.join(" */\n/* ")),
        "slash" => format!("// {}", rows.join("\n// ")),
        "dashdash" => format!("-- {}", rows.join("\n-- ")),
        _ => format!("# {}", rows.join("\n# ")),
    }
}

fn selftest(tagger: &Tagger) -> i32 {
    let new = "# AI-hint: new";
    let wrapped = "# AI-hint: first part\n#          second part\n# AI-related: foo\ncode()\n";
    let front = "---\ntitle: doc\n---\n# Content\n";
    let headed = "---\ntitle: doc\n---\n# AI-hint: new\n# Content\n";
    let retagged = [
        (
            "#!/bin/sh\necho\n",
            "hash",
            "#!/bin/sh\n# AI-hint: new\necho\n",
        ),
        (
            "#!/bin/sh\r\necho\r\n",
            "hash",
            "#!/bin/sh\r\n# AI-hint: new\r\necho\r\n",
        ),
        (
            "\u{feff}# code\n",
            "hash",
            "\u{feff}# AI-hint: new\n# code\n",
        ),
        (front, "md", headed),
        (wrapped, "hash", "# AI-hint: new\ncode()\n"),
    ];
    let header_free = ".agents/skills/x/SKILL.md /srv/MiOS/commands/codex/goal.md .prompt.MD \
        usr/share/mios/vendored/k3s/k3s-install.sh /srv/MiOS/automation/lib/globals.sh \
        tests/templates/golden/bash.snap a/tests/snapshots/x.snap a/tests/cmd/x.in/tools/x.sh \
        a/tests/golden.txt a/tests/fixtures/cdi/x.yaml .claude/agents/worker.md .vibe/agents/x.toml \
        .artifacts/run/x.py";
    let headed = "usr/lib/mios/agents/router.py /srv/MiOS/usr/share/mios/agents/run.sh \
        a/tests/snapshots.rs a/tests/cmd.sh a/tests/fixtures/x.sh .claude/hooks/x.sh tests/x.py \
        automation/lib/common.sh docs/design/w10-live-boot/notes.md";
    let taggable = |path: &str| tagger.indexable(path) && !tagger.skip_dir.is_match(path);
    let passed = retagged
        .iter()
        .all(|(raw, style, want)| tagger.retag(raw.as_bytes(), style, new) == want.as_bytes())
        && tagger.existing_hint(wrapped) == "first part second part"
        && !header_free.split_whitespace().any(taggable)
        && headed.split_whitespace().all(taggable);
    if passed {
        eprintln!("mios-ai-tag: --selftest passed (6/6 tests green)");
    } else {
        eprintln!("mios-ai-tag: --selftest failed");
    }
    i32::from(!passed)
}

const USAGE: &str = "usage: mios-ai-tag [-h] [--root ROOT] [--dry-run] [--no-llm] [--limit LIMIT]
                   [--manifest MANIFEST] [--hints-json HINTS_JSON]
                   [--selftest] [--teacher-endpoint TEACHER_ENDPOINT]
                   [--teacher-model TEACHER_MODEL]";
const HELP: &str = "
options:
  -h, --help            show this help message and exit
  --root ROOT
  --dry-run
  --no-llm
  --limit LIMIT
  --manifest MANIFEST
  --hints-json HINTS_JSON
  --selftest            Run internal self-tests
  --teacher-endpoint TEACHER_ENDPOINT
  --teacher-model TEACHER_MODEL";
const FLAGS: [&str; 4] = ["--help", "--dry-run", "--no-llm", "--selftest"];
const VALUES: [&str; 6] = [
    "--root",
    "--limit",
    "--manifest",
    "--hints-json",
    "--teacher-endpoint",
    "--teacher-model",
];

type Options = HashMap<&'static str, Vec<String>>;

/// Options by full name; as in argparse, a unique prefix names an option.
fn parse(args: &[String]) -> Result<Options, String> {
    let mut options = Options::new();
    let mut unknown = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let name = if name == "-h" { "--help" } else { name };
        let all = || FLAGS.iter().chain(&VALUES).copied();
        let named: Vec<_> = match all().find(|option| *option == name) {
            Some(option) => vec![option],
            None if name.len() > 2 => all().filter(|option| option.starts_with(name)).collect(),
            None => Vec::new(),
        };
        let option = match named[..] {
            [] => {
                unknown.push(arg.as_str());
                continue;
            }
            [option] => option,
            _ => {
                let could = named.join(", ");
                return Err(format!("ambiguous option: {arg} could match {could}"));
            }
        };
        let value = if VALUES.contains(&option) {
            let dashed = |v: &str| v.len() > 1 && v.starts_with('-') && v.parse::<f64>().is_err();
            inline
                .or_else(|| args.next().filter(|value| !dashed(value)).cloned())
                .ok_or_else(|| format!("argument {option}: expected one argument"))?
        } else if let Some(value) = inline {
            return Err(format!(
                "argument {option}: ignored explicit argument '{value}'"
            ));
        } else {
            String::new()
        };
        options.entry(option).or_default().push(value);
        if option == "--help" {
            return Ok(options);
        }
    }
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    if !options.contains_key("--selftest") && !options.contains_key("--root") {
        return Err(
            "the following arguments are required: --root (unless --selftest is passed)".into(),
        );
    }
    Ok(options)
}

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    let usage = |error: String| {
        eprintln!("{USAGE}\nmios-ai-tag: error: {error}");
        2
    };
    let options = match parse(args) {
        Ok(options) => options,
        Err(error) => return usage(error),
    };
    if options.contains_key("--help") {
        println!("{USAGE}\n{HELP}");
        return 0;
    }
    let limit = match options.get("--limit").and_then(|given| given.last()) {
        Some(text) => match text.trim().parse::<i64>() {
            Ok(limit) => limit,
            Err(_) => return usage(format!("argument --limit: invalid int value: '{text}'")),
        },
        None => 0,
    };
    tag(&options, limit).unwrap_or_else(|error| {
        eprintln!("[ai-tag] ERROR {error}");
        1
    })
}

/// `--hints-json`: a hint by path, which wins over the one in the file.
fn hint_overrides(tagger: &Tagger, path: &str) -> Outcome<HashMap<String, String>> {
    let Json::Dict(rows) = Json::parse(&std::fs::read_to_string(path)?)? else {
        return Err(format!("{path}: not a JSON object").into());
    };
    let mut hints = HashMap::new();
    for (file, hint) in rows {
        match hint {
            Json::Str(hint) if hint.is_empty() => {}
            Json::Str(hint) => {
                hints.insert(file, tagger.clean(&hint));
            }
            Json::Null | Json::Bool(false) | Json::Int(0) => {}
            Json::List(rows) if rows.is_empty() => {}
            Json::Dict(rows) if rows.is_empty() => {}
            _ => return Err(format!("{path}: the hint for {file} is not text").into()),
        }
    }
    Ok(hints)
}

fn tag(options: &Options, limit: i64) -> Outcome<i32> {
    // Tagging works without a readable SSOT; only the teacher then has no default.
    let ssot = support::config().unwrap_or_else(|_| toml::Value::Table(toml::Table::new()));
    let tagger = Tagger::new(&ssot)?;
    if options.contains_key("--selftest") {
        return Ok(selftest(&tagger));
    }
    let given = |name: &str| options.get(name)?.last().filter(|v| !v.is_empty());
    let on = |name: &str| options.contains_key(name);
    let setting = |key: &str| support::at(&ssot, key).and_then(toml::Value::as_str);
    let port_key = setting("ai_tag.teacher_port_key").unwrap_or("llm_light");
    let from_env = || {
        let endpoint = std::env::var("MIOS_AI_TEACHER_ENDPOINT").ok()?;
        (!endpoint.is_empty()).then_some(endpoint)
    };
    let endpoint = options
        .get("--teacher-endpoint")
        .and_then(|given| given.last().cloned())
        .or_else(from_env)
        .or_else(|| {
            let port = support::at(&ssot, &format!("ports.{port_key}"))?.as_integer()?;
            Some(format!("http://localhost:{port}"))
        })
        .unwrap_or_default();
    let model = given("--teacher-model")
        .map(String::as_str)
        .or_else(|| setting("ai_tag.teacher_model").filter(|model| !model.is_empty()))
        .or_else(|| support::at(&ssot, "ai.available_models")?.get(0)?.as_str())
        .unwrap_or_default();

    let exists = |path: &&String| Path::new(path).exists();
    let overrides = match given("--hints-json").filter(exists) {
        Some(path) => hint_overrides(&tagger, path)?,
        None => HashMap::new(),
    };
    let done: HashSet<String> = match given("--manifest").filter(exists) {
        Some(path) => std::fs::read_to_string(path)?
            .lines()
            .map(|line| line.trim().to_owned())
            .filter(|line| !line.is_empty())
            .collect(),
        None => HashSet::new(),
    };
    let mut append = std::fs::OpenOptions::new();
    let mut manifest = given("--manifest")
        .filter(|_| !on("--dry-run"))
        .map(|path| append.append(true).create(true).open(path))
        .transpose()?;

    let mut files = tagger.walk(options.get("--root").map_or(&[], Vec::as_slice));
    // A compiled program is taggable through its sidecar; a header written into it would break it.
    files.retain(|path| !done.contains(path) && is_text(path));
    let (mut tagged, mut reused, mut generated, mut gap, mut errors) = (0, 0, 0, 0, 0);
    let mut overridden = 0;
    for path in &files {
        if limit != 0 && tagged >= limit {
            break;
        }
        let Ok(raw) = std::fs::read(path) else {
            errors += 1;
            continue;
        };
        let content = String::from_utf8_lossy(&raw);
        let head = first_chars(&content, 8192);
        let own = tagger.existing_hint(head);
        let hint = if let Some(hint) = overrides.get(path) {
            overridden += 1;
            hint.clone()
        } else if !own.is_empty() {
            reused += 1;
            own
        } else if on("--no-llm") {
            tagger.description(head, path)
        } else {
            match tagger.generate(&endpoint, model, path, head) {
                Ok(hint) => {
                    generated += i64::from(!hint.is_empty());
                    hint
                }
                Err(error) => {
                    eprintln!("[ai-tag] WARN gen {path}: {error}");
                    tagger.description(head, path)
                }
            }
        };
        if hint.is_empty() {
            gap += 1;
            continue;
        }
        let style = comment_style(path);
        let related = tagger.related(&content, path);
        let block = header_block(style, &hint, &related, &tagger.functions(&content, path));
        tagged += 1;
        if on("--dry-run") {
            println!("{path}:\n    {}", block.replace('\n', "\n    "));
            continue;
        }
        let written = std::fs::write(path, tagger.retag(&raw, style, &block)).and_then(|()| {
            manifest.as_mut().map_or(Ok(()), |file| {
                file.write_all(format!("{path}\n").as_bytes())
            })
        });
        if let Err(error) = written {
            eprintln!("[ai-tag] WARN write {path}: {error}");
            errors += 1;
        }
        if tagged % 50 == 0 {
            println!("[ai-tag] {tagged} tagged ...");
        }
    }
    let mut stats = vec![
        ("pending", files.len() as i64),
        ("tagged", tagged),
        ("reused_hint", reused),
        ("generated", generated),
        ("skipped_resume", done.len() as i64),
        ("gap", gap),
        ("errors", errors),
    ];
    if overridden > 0 {
        stats.push(("overridden", overridden));
    }
    let stats = stats.into_iter().map(|(k, v)| (k.into(), Json::Int(v)));
    println!("{}", Json::Dict(stats.collect()).pretty(2, false, true));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_come_from_the_file_a_sidecar_or_the_teacher() {
        let run = |line: &str| {
            let args: Vec<_> = line.split_whitespace().map(String::from).collect();
            main(&args)
        };
        let dir = tempfile::tempdir().unwrap();
        let root = &*dir.path().to_string_lossy();
        let at = |name: &str| format!("{root}/{name}");
        let read = |name: &str| std::fs::read_to_string(at(name)).unwrap();
        let write = |name: &str, text: &str| {
            let path = at(name);
            std::fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };

        // Each file before, and after when it changes. The headers are the ones the Python tagger wrote.
        let files = [
            ("a.py", "#!/usr/bin/env python3\r\n\"\"\"Counts\r\nthings.\r\n\"\"\"\r\nfrom .peer import x\r\nclass Box:\r\n    def run(self): \"mios-ai-tag.service localhost:8080\"\r\n",
             Some("#!/usr/bin/env python3\r\n# AI-hint: Counts things.\r\n# AI-related: .peer, mios-ai-tag, mios-ai-tag.service, localhost:8080\r\n# AI-functions: run, class Box\r\n\"\"\"Counts\r\nthings.\r\n\"\"\"\r\nfrom .peer import x\r\nclass Box:\r\n    def run(self): \"mios-ai-tag.service localhost:8080\"\r\n")),
            ("b.md", "---\ndescription: \"A guide\"\n---\n# T\n/etc/mios/x.toml\n",
             Some("---\ndescription: \"A guide\"\n---\n<!-- AI-hint: A guide\n     AI-related: /etc/mios/x.toml -->\n# T\n/etc/mios/x.toml\n")),
            ("c.css", "x\n", Some("/* AI-hint: Forced hint */\nx\n")),
            ("sub/run", "#!/bin/sh\n# AI-hint: old one\n#   wrapped\n# AI-functions: gone\nsource /lib/a.sh\nf() { :; }\n",
             Some("#!/bin/sh\n# AI-hint: old one wrapped\n# AI-related: /lib/a.sh\n# AI-functions: f\nsource /lib/a.sh\nf() { :; }\n")),
            ("dist/skipped.sh", "# A skipped file\n", None),
            ("usr/bin/tool", "\x7fELF\0# not a header\n", None),
            ("usr/share/mios/mios.toml", "[aihints]\nnote = 1\na = {path = 5, hint = 1.0}\nb = {path = 'b', hint = 0}\nc = {path = 'c', hint = true}\nd = {path = 'd', hint = false}\ne = {path = 'e'}\n[aihints.tool]\npath = \"/usr/bin/tool\"\nhint = \"Compiled.\"\n", None),
        ];
        for (name, before, _) in files {
            write(name, before);
        }
        let tagger = Tagger::new(&toml::Value::Integer(0)).unwrap();
        let tool = at("usr/bin/tool");
        assert_eq!(tagger.walk(&[root.to_owned()])[0], tool);
        assert!(tagger.walk(&[String::new()]).is_empty());
        // A sidecar value that is not text reads as Python prints it; an empty one gives no row.
        let sidecars = tagger.sidecars(root);
        let want = [("5", "1.0"), ("c", "True"), ("usr/bin/tool", "Compiled.")];
        let want = want.map(|(path, hint)| (path.to_owned(), hint.to_owned()));
        assert_eq!(sidecars, BTreeMap::from(want));
        for (head, hint) in [("", "Compiled."), ("# AI-hint: Own.\n", "Own.")] {
            let found = tagger.hint_for(&tool, head, root, &sidecars);
            assert_eq!(found, hint, "{head:?}");
        }

        let forced = format!(r#"{{"{root}/c.css": "\"Forced  hint\"", "x": null}}"#);
        write("hints.json", &forced);
        let tag_all = format!(
            "--root {root} --no-llm --hints-json {root}/hints.json --manifest {root}/manifest"
        );
        assert_eq!(run(&tag_all), 0);
        let mut done = String::new();
        for (name, before, after) in files {
            assert_eq!(read(name), after.unwrap_or(before), "{name}");
            if after.is_some() {
                done += &format!("{}\n", at(name));
            }
        }
        assert_eq!(read("manifest"), done);
        // A second run resumes: what the manifest names is left alone.
        write("c.css", "y\n");
        assert_eq!(run(&tag_all), 0);
        assert_eq!(read("c.css"), "y\n");

        // A teacher that fails or answers in another shape leaves the file's own words.
        let good = r#"{"choices":[{"message":{"content":" \"Starts it.\"\nmore"}}]}"#;
        let odd = r#"{"choices":[{"message":{"content":[{"text":"x"}]}}]}"#;
        let taught = [
            ("taught/a.sh", 500, "{}", "Starts the thing"),
            ("taught/b.sh", 200, good, "Starts it."),
            ("taught/c.sh", 200, odd, "Starts the thing"),
            ("taught/d.sh", 200, "[1]", "Starts the thing"),
        ];
        for (name, ..) in taught {
            write(name, "# Starts the thing\n");
        }
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", server.server_addr());
        let worker = std::thread::spawn(move || {
            for (_, status, body, _) in taught {
                let request = server.recv().unwrap();
                assert_eq!(request.url(), "/v1/chat/completions");
                let reply = tiny_http::Response::from_string(body).with_status_code(status);
                request.respond(reply).unwrap();
            }
        });
        let asking = format!("--root {root}/taught --teacher-endpoint {url}");
        assert_eq!(run(&asking), 0);
        worker.join().unwrap();
        for (name, _, _, hint) in taught {
            let want = format!("# AI-hint: {hint}\n# Starts the thing\n");
            assert_eq!(read(name), want, "{name}");
        }

        for (line, code) in [
            ("--selftest", 0),
            ("--dry --root=/dev/null/x --limit -5", 0),
            ("", 2),
            ("--root", 2),
            ("--root . extra", 2),
            ("--root . --t x", 2),
            ("--root . --limit x", 2),
            ("--root /dev/null/x --manifest /dev/null/x", 1),
        ] {
            assert_eq!(run(line), code, "{line:?}");
        }
    }

    #[test]
    fn text_gives_a_header_and_a_reply_gives_an_answer() {
        let tagger = Tagger::new(&toml::Value::Integer(0)).unwrap();
        assert_eq!(tagger.existing_hint("-- AI-hint: \"\"\nselect 1;\n"), "");
        for (style, path, text, want) in [
            ("hash", "run",
             "#!/bin/bash\n# Does a thing: starts mios-foo.service on localhost:8080\nfoo() {\n :; }\nfunction bar-x {\n}\nsource ./lib/x.sh\n",
             "# AI-hint: Does a thing: starts mios-foo.service on localhost:8080\n# AI-related: ./lib/x.sh, mios-foo, mios-foo.service, localhost:8080\n# AI-functions: foo, bar-x"),
            ("md", "m.py",
             "\"\"\"Doc string\n here.\"\"\"\nfrom mios_toml import x\nimport .y\nimport os\nclass Ab:\n  async def go(self): pass\n  def _test(self): pass\n",
             "<!-- AI-hint: Doc string here.\n     AI-related: mios_toml, .y\n     AI-functions: go, class Ab -->"),
        ] {
            let (hint, related) = (tagger.description(text, path), tagger.related(text, path));
            let header = header_block(style, &hint, &related, &tagger.functions(text, path));
            assert_eq!(header, want, "{path}");
        }

        // None: the reply has another shape than a chat completion.
        for (body, want) in [
            (
                r#"{"choices":[{"message":{"content":"a\nb"}}]}"#,
                Some("a\nb"),
            ),
            (
                r#"{"choices":[{"message":{"content":null,"reasoning_content":"r"}}]}"#,
                Some("r"),
            ),
            (r#"{"choices":[{"message":null}]}"#, Some("")),
            (r#"{"choices":[]}"#, Some("")),
            ("{}", Some("")),
            (r#"{"choices":5}"#, None),
            (r#"{"choices":[null]}"#, None),
            (r#"{"choices":[{"message":"x"}]}"#, None),
            (r#"{"choices":[{"message":{"content":5}}]}"#, None),
        ] {
            let reply = serde_json::from_str(body).unwrap();
            assert_eq!(answer(&reply).ok(), want, "{body}");
        }
    }
}
