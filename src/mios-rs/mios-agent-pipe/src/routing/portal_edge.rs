// AI-hint: The Portal's terminal card rules from [theme.edge] and the web terminal page baked from [ttyd].
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_edge.py, automation/41-services.sh, automation/98-drift-checks.sh
use std::{
    fmt::Write as _,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::portal_settings::{self, files_now, Seen};
use crate::{
    app::{App, Part},
    kernel::config::{self, TierDirs},
    py,
};

const STYLE_ID: &str = "mios-edge";
const TTYD_ANCHOR: &str = "#terminal-container .terminal{height:calc(100% - 10px);padding:5px}";
const TTYD_POINTER_STYLE: &str =
    r#"<style id="mios-terminal-pointer">.xterm-helper-textarea{pointer-events:none}</style>"#;
const TTYD_VIEWPORT: &str =
    r#"<meta name="viewport" content="width=device-width,initial-scale=1">"#;
const HINT: &str =
    "/* AI-hint: Portal expanded terminal card CSS rendered by portal_edge.py from mios.toml \
                    [theme.edge].portal_term_* */";
const CSS_GOLDEN: &str = "usr/share/mios/theme/fixtures/edge/portal-term.css";
/// The pin of the baked page: automation/41-services.sh fails unless the page it bakes matches it.
const TTYD_GOLDEN: &str = "usr/share/mios/theme/fixtures/edge/ttyd-page.json";

fn pixels(data: &Value, key: &str) -> Result<i64, String> {
    let value = config::section(data, "theme.edge")[key].take();
    value.as_i64().filter(|px| *px >= 0).ok_or_else(|| {
        let got = py::repr(&value);
        format!("[theme.edge].{key} must be a non-negative integer, got {got}")
    })
}

/// The rules of the expanded terminal card; the error names a missing or mistyped [theme.edge] key.
fn term_css(data: &Value) -> Result<String, String> {
    let chrome = pixels(data, "portal_term_chrome_px")?;
    let bleed = config::section(data, "theme.edge")["portal_term_bleed"].take();
    let Some(bleed) = bleed.as_bool() else {
        let got = py::repr(&bleed);
        return Err(format!(
            "[theme.edge].portal_term_bleed must be a boolean, got {got}"
        ));
    };
    let mut css = format!(
        "{HINT}\n.card.term.exp .embed-box{{border-width:{chrome}px;border-radius:{chrome}px}}\n"
    );
    if bleed {
        css.push_str(
            ".card.term.exp .embed{margin-left:calc(-1*var(--card-pad-x));\
             margin-right:calc(-1*var(--card-pad-x));margin-bottom:calc(-1*var(--card-pad-bottom))}\n\
             .card.term.exp .embed-bar{padding:0 var(--card-pad-x)}\n",
        );
    }
    Ok(css)
}

/// The settings files as they are now: neither the settings database nor what only root may set changes the card.
fn layered(app: &App) -> Value {
    match app.test_toml() {
        Some(data) => data.clone(),
        None => config::merge_layers(TierDirs::of(app).layer_paths()),
    }
}

/// The card rules, or what is wrong with them, and the settings files they were read from: a Portal page reads those
/// again only when one changed.
#[derive(Default)]
struct Card(Mutex<Option<(Seen, Result<String, String>)>>);

impl Part for Card {
    fn build(_: &App) -> Self {
        Card::default()
    }
}

fn card(app: &App) -> Result<String, String> {
    let now = files_now(app);
    let part = app.part::<Card>();
    let mut held = part.0.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, css)) = held.as_ref().filter(|(seen, _)| *seen == now) {
        return css.clone();
    }
    let css = term_css(&layered(app));
    *held = Some((now, css.clone()));
    css
}

/// The terminal card rules in their style element; a bad [theme.edge] is logged and gives an empty text.
/// Reads files: not for the async threads.
pub fn style_block(app: &Arc<App>) -> String {
    match card(app) {
        Ok(css) => format!(r#"<style id="{STYLE_ID}">{css}</style>"#),
        Err(why) => {
            crate::warning!("portal: [theme.edge] terminal css skipped: {why}");
            String::new()
        }
    }
}

struct Ttyd {
    url: String,
    /// These three are as [ttyd] has them, for the pin and for comparing.
    version: Value,
    sha256: Value,
    /// Where the image keeps the patched page.
    path: Value,
}

/// The pinned web terminal page; the error names each missing [ttyd] key.
fn ttyd_source(data: &Value) -> Result<Ttyd, String> {
    let mut ttyd = config::section(data, "ttyd");
    let keys = ["version", "page_source", "page_sha256", "page_path"];
    let missing: Vec<&str> = keys
        .into_iter()
        .filter(|key| !py::truthy(&ttyd[*key]))
        .collect();
    if !missing.is_empty() {
        return Err(format!("[ttyd] lacks {}", missing.join(", ")));
    }
    let [version, source, sha256, path] = keys.map(|key| ttyd[key].take());
    let source = source.as_str().ok_or("[ttyd].page_source must be a text")?;
    Ok(Ttyd {
        url: with_version(source, &py::str(&version))?,
        version,
        sha256,
        path,
    })
}

/// `source.format(version=version)`, refusing every other field; a doubled brace is a brace.
fn with_version(source: &str, version: &str) -> Result<String, String> {
    let (mut url, mut rest) = (String::new(), source);
    while let Some(at) = rest.find(['{', '}']) {
        let (text, field) = rest.split_at(at);
        url.push_str(text);
        rest = if let Some(after) = field.strip_prefix("{version}") {
            url.push_str(version);
            after
        } else if field.starts_with("{{") || field.starts_with("}}") {
            url.push_str(&field[..1]);
            &field[2..]
        } else {
            return Err(format!(
                "[ttyd].page_source may only name {{version}}, got {}",
                py::repr_str(source)
            ));
        };
    }
    Ok(url + rest)
}

/// The `.terminal` rule the baked page carries.
fn ttyd_rule(data: &Value) -> Result<String, String> {
    let pad = pixels(data, "ttyd_padding_px")?;
    Ok(format!(
        "#terminal-container .terminal{{height:calc(100% - {}px);padding:{pad}px}}",
        2 * i128::from(pad)
    ))
}

fn pattern(text: &str) -> Result<Regex, String> {
    Regex::new(text).map_err(|e| e.to_string())
}

/// The page inside ttyd's src/html.h (a gzipped C array) with our `.terminal` rule, a viewport as wide as the device
/// and a touch rule.
fn ttyd_page(html_h: &[u8], data: &Value) -> Result<String, String> {
    let rule = ttyd_rule(data)?;
    let want = ttyd_source(data)?.sha256;
    let got = format!("{:x}", Sha256::digest(html_h));
    if got != want {
        return Err(format!(
            "ttyd html.h sha256 {got} != [ttyd].page_sha256 {}",
            py::str(&want)
        ));
    }
    let text = std::str::from_utf8(html_h)
        .ok()
        .filter(|text| text.is_ascii())
        .ok_or("ttyd html.h is not ASCII text")?;
    let byte = pattern("0x([0-9a-fA-F]{2})")?;
    let raw: Vec<u8> = pattern(r"index_html\[\]\s*=\s*\{([^}]*)\}")?
        .captures(text)
        .map(|body| {
            byte.captures_iter(body.get(1).map_or("", |body| body.as_str()))
                .filter_map(|hex| u8::from_str_radix(&hex[1], 16).ok())
                .collect()
        })
        .unwrap_or_default();
    let size = pattern(r"index_html_len\s*=\s*([0-9]+)")?
        .captures(text)
        .and_then(|size| size[1].parse::<usize>().ok());
    if raw.is_empty() || size != Some(raw.len()) {
        return Err("ttyd html.h: index_html[] missing or not index_html_len bytes long".into());
    }
    let page = portal_settings::gunzip(&raw)
        .ok()
        .and_then(|page| String::from_utf8(page).ok())
        .ok_or("ttyd html.h: index_html[] is not a gzipped UTF-8 page")?;
    let hits = page.matches(TTYD_ANCHOR).count();
    if hits != 1 {
        let anchor = py::repr_str(TTYD_ANCHOR);
        return Err(format!(
            "ttyd page: .terminal padding anchor {anchor} found {hits} times, expected 1"
        ));
    }
    let page = page.replace(TTYD_ANCHOR, &rule);

    // Without a viewport a phone lays the page out as wide as a desktop, and every cell becomes microscopic.
    let heads = pattern(r"(?is)<head\b[^>]*>(.*?)</head\s*>")?;
    let heads: Vec<_> = heads
        .captures_iter(&page)
        .filter_map(|head| head.get(1))
        .collect();
    let [head] = heads[..] else {
        return Err(format!(
            "ttyd page: head found {} times, expected 1",
            heads.len()
        ));
    };
    let viewport = fancy_regex::Regex::new(
        r#"(?i)<meta\b[^>]*\bname\s*=\s*(['"]?)viewport\1(?=[\s/>])[^>]*>"#,
    )
    .map_err(|e| e.to_string())?;
    let found = viewport
        .find_iter(head.as_str())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let content = match found[..] {
        [] => format!("{}{TTYD_VIEWPORT}", head.as_str()),
        [old] => {
            let (before, after) = (old.start(), old.end());
            let head = head.as_str();
            format!("{}{TTYD_VIEWPORT}{}", &head[..before], &head[after..])
        }
        _ => {
            return Err(format!(
                "ttyd page: viewport found {} times, expected at most 1",
                found.len()
            ))
        }
    };
    // The hidden input of the terminal keeps the keyboard, but a touch must not snap to it.
    Ok(format!(
        "{}{content}{TTYD_POINTER_STYLE}{}",
        &page[..head.start()],
        &page[head.end()..]
    ))
}

/// The committed pin of the baked page.
fn ttyd_golden(data: &Value, page_sha256: &Value) -> Result<String, String> {
    let ttyd = ttyd_source(data)?;
    let pin = json!({"version": ttyd.version, "source_sha256": ttyd.sha256,
                     "page_sha256": page_sha256, "terminal_rule": ttyd_rule(data)?});
    Ok(py::json(&pin).pretty(2, false, true) + "\n")
}

// ---- the command line --------------------------------------------------------------------------

/// `mios_toml.vendor_tree`: the shipped settings of the tree at `root`, unless the environment names others.
fn vendor_tree(app: &App, root: &Path) -> Value {
    let env = |key: &str, path: &str| {
        let set = app.env().get(key).filter(|value| !value.is_empty());
        set.map_or_else(|| root.join(path), PathBuf::from)
    };
    let tiers = TierDirs {
        vendor: env("MIOS_VENDOR_TOML", "usr/share/mios/mios.toml"),
        vendor_d: env("MIOS_VENDOR_TOML_D", "usr/lib/mios/mios.d"),
        host: PathBuf::new(),
        host_d: PathBuf::new(),
        user: PathBuf::new(),
        user_d: PathBuf::new(),
    };
    config::merge_layers(tiers.layer_paths())
}

/// An error without its number; the paths of temporary files would only confuse.
fn reason(why: &std::io::Error) -> String {
    let text = why.to_string();
    text.split(" (os error").next().unwrap_or(&text).to_owned()
}

/// Replace a file in one step, keeping its mode (0644 for a new one).
fn write_atomic(path: &str, text: &str) -> Result<(), String> {
    let folder = match path.rsplit_once('/') {
        None => ".",
        Some((folder, _)) if folder.trim_matches('/').is_empty() => "/",
        Some((folder, _)) => folder,
    };
    let write = || {
        std::fs::create_dir_all(folder)?;
        let mode = std::fs::metadata(path).map_or(0o644, |at| at.permissions().mode() & 0o7777);
        let mut file = tempfile::Builder::new()
            .prefix(".mios-write.")
            .suffix(".tmp")
            .tempfile_in(folder)?;
        file.write_all(text.as_bytes())?;
        file.as_file().sync_all()?;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))?;
        file.persist(path).map_err(|e| e.error)?;
        std::fs::File::open(folder)?.sync_all()
    };
    write().map_err(|why| format!("{path}: {}", reason(&why)))
}

/// `os.path.join`
fn join(root: &str, path: &str) -> String {
    Path::new(root).join(path).display().to_string()
}

/// None when `path` holds exactly `rendered`, else a line that names the file and its first different line.
/// The error is a file that is not text.
fn golden_diff(path: &str, rendered: &str) -> Result<Option<String>, String> {
    let committed = match std::fs::read(path) {
        Ok(bytes) => String::from_utf8(bytes).map_err(|e| format!("{path}: {}", e.utf8_error()))?,
        Err(why) => {
            return Ok(Some(format!(
                "{path}: cannot read the committed golden ({}); run --write-fixture",
                reason(&why)
            )))
        }
    };
    if committed == rendered {
        return Ok(None);
    }
    let ended = |text| [super::vision::splitlines(text), vec!["<end of file>"]].concat();
    let (old, new) = (ended(&committed), ended(rendered));
    Ok(Some(
        match old.iter().zip(&new).position(|(old, new)| old != new) {
            None => format!("{path}: differs from the generator only in line endings"),
            Some(at) => format!(
                "{path}:{}: committed {}, generator renders {}",
                at + 1,
                py::repr_str(old[at]),
                py::repr_str(new[at])
            ),
        },
    ))
}

/// Report how each golden under `root` differs from its render; the exit status is 1 when one does.
fn goldens_differ(root: &str, renders: &[(&str, String)], said: &mut Said) -> Result<i32, String> {
    let mut status = 0;
    for (path, text) in renders {
        if let Some(why) = golden_diff(&join(root, path), text)? {
            let _ = writeln!(said.err, "[portal_edge] DRIFT {why}");
            status = 1;
        }
    }
    Ok(status)
}

const USAGE: &str = "\
usage: mios-portal-edge [-h] [--check-fixture ROOT | --write-fixture ROOT |
                        --ttyd-url | --ttyd-page HTML_H |
                        --write-ttyd-golden HTML_H] [--out PATH]
                        [--installed-version V] [--golden-root ROOT]
";
const HELP: &str = "
MiOS Portal edge-to-edge terminal card CSS and ttyd page from [theme.edge]

options:
  -h, --help            show this help message and exit
  --check-fixture ROOT  Diff ROOT/{usr/share/mios/theme/fixtures/edge/portal-
                        term.css,usr/share/mios/theme/fixtures/edge/ttyd-
                        page.json} against the vendor-tier render
  --write-fixture ROOT  Regenerate the Portal CSS golden under ROOT from the
                        vendor tier
  --ttyd-url            Print the pinned ttyd html.h URL
  --ttyd-page HTML_H    Bake the patched ttyd page from HTML_H and verify it
                        against the golden
  --write-ttyd-golden HTML_H
                        Regenerate the ttyd golden from HTML_H
  --out PATH            Write --ttyd-page here instead of [ttyd].page_path
  --installed-version V
                        With --ttyd-page: the ttyd package version, which must
                        equal [ttyd].version
  --golden-root ROOT    The tree holding the ttyd golden (default: this
                        file's)
";

const HELP_OPTION: &str = "-h/--help";
/// Only one of these may be given.
const TASKS: [&str; 5] = [
    "--check-fixture",
    "--write-fixture",
    TTYD_URL,
    "--ttyd-page",
    "--write-ttyd-golden",
];
const TTYD_URL: &str = "--ttyd-url";
const MORE: [&str; 3] = ["--out", "--installed-version", "--golden-root"];

#[derive(Default)]
struct Options {
    /// One of `TASKS` and its value; None prints the card rules.
    task: Option<(&'static str, String)>,
    out: Option<String>,
    installed_version: Option<String>,
    golden_root: Option<String>,
}

/// What argparse takes an argument for.
enum Word<'a> {
    /// The option and the value after its `=`.
    Option(&'static str, Option<&'a str>),
    Ambiguous(String),
    Unknown,
    Plain,
}

fn word(arg: &str) -> Word<'_> {
    let names = || ["--help"].into_iter().chain(TASKS).chain(MORE);
    if !arg.starts_with('-') || arg == "-" {
        return Word::Plain;
    }
    let (name, value) = match arg.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (arg, None),
    };
    // `-hx` is -h, and x is not looked at any more.
    if let Some(more) = arg.strip_prefix("-h") {
        let more = more.trim_start_matches('h');
        return Word::Option(HELP_OPTION, more.starts_with(['=', '-']).then_some(more));
    }
    let mut found: Vec<&'static str> = names().filter(|known| *known == name).collect();
    if found.is_empty() && name.starts_with("--") {
        found = names().filter(|known| known.starts_with(name)).collect();
    }
    match found[..] {
        ["--help"] => Word::Option(HELP_OPTION, value),
        [name] => Word::Option(name, value),
        [_, ..] => Word::Ambiguous(found.join(", ")),
        // One dash before a `=` begins every option.
        [] if name == "-" => {
            let all: Vec<&str> = ["-h"].into_iter().chain(names()).collect();
            Word::Ambiguous(all.join(", "))
        }
        [] if arg.contains(' ') || is_number(arg) => Word::Plain,
        [] => Word::Unknown,
    }
}

/// `-1`, `-1.5` or `-.5`, in any script's digits and with a line break at its end, as argparse has it
fn is_number(arg: &str) -> bool {
    pattern(r"^-(\d+|\d*\.\d+)\n?$").is_ok_and(|number| number.is_match(arg))
}

/// The command line as argparse reads it; None asks for the help.
fn options(args: &[String]) -> Result<Option<Options>, String> {
    let mut found = Options::default();
    let mut unknown: Vec<&str> = Vec::new();
    let mut args = args.iter().map(String::as_str).peekable();
    while let Some(arg) = args.next() {
        if arg == "--" {
            unknown.push(arg);
            unknown.extend(args.by_ref());
            break;
        }
        let (name, value) = match word(arg) {
            Word::Option(name, value) => (name, value),
            Word::Ambiguous(names) => {
                return Err(format!("ambiguous option: {arg} could match {names}"))
            }
            Word::Unknown | Word::Plain => {
                unknown.push(arg);
                continue;
            }
        };
        let value = match value {
            Some(value) if [HELP_OPTION, TTYD_URL].contains(&name) => {
                let value = py::repr_str(value.trim_start_matches('='));
                return Err(format!(
                    "argument {name}: ignored explicit argument {value}"
                ));
            }
            None if name == HELP_OPTION => return Ok(None),
            None if name == TTYD_URL => "",
            Some(value) => value,
            None => args
                .next_if(|next| matches!(word(next), Word::Plain))
                .ok_or_else(|| format!("argument {name}: expected one argument"))?,
        };
        let value = value.to_owned();
        match name {
            "--out" => found.out = Some(value),
            "--installed-version" => found.installed_version = Some(value),
            "--golden-root" => found.golden_root = Some(value),
            task => {
                if let Some((other, _)) = found.task.filter(|(other, _)| *other != task) {
                    return Err(format!(
                        "argument {task}: not allowed with argument {other}"
                    ));
                }
                found.task = Some((task, value));
            }
        }
    }
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    // A task with an empty value is no task.
    found.task = found
        .task
        .filter(|(task, value)| *task == TTYD_URL || !value.is_empty());
    Ok(Some(found))
}

/// What the program prints, held until its work is done.
#[derive(Default)]
struct Said {
    out: String,
    err: String,
}

/// The command line the image build and the drift checks use; returns the exit status.
/// `tree` is the root of the checkout or image that holds the vendor configuration and the goldens.
pub fn main(app: &Arc<App>, tree: &str, args: &[String]) -> i32 {
    let mut said = Said::default();
    let status = match options(args) {
        Err(why) => {
            said.err = format!("{USAGE}mios-portal-edge: error: {why}\n");
            2
        }
        Ok(None) => {
            said.out = format!("{USAGE}{HELP}");
            0
        }
        Ok(Some(options)) => run(app, tree, options, &mut said).unwrap_or_else(|why| {
            let _ = writeln!(said.err, "[portal_edge] ERROR: {why}");
            1
        }),
    };
    let mut stdout = std::io::stdout();
    let printed = stdout
        .write_all(said.out.as_bytes())
        .and_then(|()| stdout.flush());
    if let Err(why) = &printed {
        let _ = writeln!(said.err, "[portal_edge] ERROR: stdout: {}", reason(why));
    }
    let told = std::io::stderr().write_all(said.err.as_bytes());
    // The status a Python program ends with when its output is lost.
    printed.and(told).map_or(120, |()| status)
}

fn run(app: &Arc<App>, tree: &str, options: Options, said: &mut Said) -> Result<i32, String> {
    let Some((task, value)) = options.task else {
        said.out = term_css(&layered(app))?;
        return Ok(0);
    };
    let data = vendor_tree(app, Path::new(tree));
    let ttyd = ttyd_source(&data)?;
    let golden_root = options.golden_root.as_deref().unwrap_or(tree);
    if task == TTYD_URL {
        said.out = ttyd.url + "\n";
        return Ok(0);
    }
    if matches!(task, "--check-fixture" | "--write-fixture") {
        // The page's own checksum is known only where it is baked, so it is read back from the golden.
        let page_sha256 = std::fs::read(join(&value, TTYD_GOLDEN))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|pin| pin.get("page_sha256").cloned())
            .unwrap_or_else(|| "".into());
        let renders = [
            (CSS_GOLDEN, term_css(&data)?),
            (TTYD_GOLDEN, ttyd_golden(&data, &page_sha256)?),
        ];
        if task == "--check-fixture" {
            return goldens_differ(&value, &renders, said);
        }
        return write_atomic(&join(&value, CSS_GOLDEN), &renders[0].1).map(|()| 0);
    }
    let html_h = std::fs::read(&value).map_err(|why| format!("{value}: {}", reason(&why)))?;
    let page = ttyd_page(&html_h, &data)?;
    let page_sha256 = format!("{:x}", Sha256::digest(&page));
    let pin = ttyd_golden(&data, &page_sha256.into())?;
    if task == "--write-ttyd-golden" {
        return write_atomic(&join(golden_root, TTYD_GOLDEN), &pin).map(|()| 0);
    }
    if let Some(installed) = options.installed_version {
        if ttyd.version != installed {
            return Err(format!(
                "ttyd package {installed} != [ttyd].version {}; the page would not match the binary",
                py::str(&ttyd.version)
            ));
        }
    }
    let status = goldens_differ(golden_root, &[(TTYD_GOLDEN, pin)], said)?;
    if status == 0 {
        let out = options.out.filter(|out| !out.is_empty());
        let out = out.as_deref().or(ttyd.path.as_str());
        write_atomic(out.ok_or("[ttyd].page_path must be a text")?, &page)?;
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const TREE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
    const PAGE: &str = "<head><style>#terminal-container .terminal{height:calc(100% - 10px);padding:5px}</style></head>";

    fn html_h(page: &str, longer: usize) -> Vec<u8> {
        let raw = super::super::portal_settings::gzip(page.as_bytes(), 9).unwrap();
        let hex: Vec<String> = raw.iter().map(|b| format!("0x{b:02x}")).collect();
        format!(
            "unsigned char index_html[] = {{{}}};\nunsigned int index_html_len = {};\n",
            hex.join(","),
            raw.len() + longer
        )
        .into_bytes()
    }

    fn ttyd_data(html_h: &[u8], pad: i64) -> Value {
        json!({"ttyd": {"version": "1.7.7", "page_source": "https://example.invalid/{version}/html.h",
                        "page_sha256": format!("{:x}", Sha256::digest(html_h)), "page_path": "/nonexistent/index.html"},
               "theme": {"edge": {"ttyd_padding_px": pad}}})
    }

    fn edge(chrome: Value, bleed: Value) -> Value {
        json!({"theme": {"edge": {"portal_term_chrome_px": chrome, "portal_term_bleed": bleed}}})
    }

    /// What the Python makes of the same settings, pages and words.
    #[test]
    fn rules_pages_and_options_are_the_pythons() {
        let bleed = ".card.term.exp .embed{margin-left:calc(-1*var(--card-pad-x));margin-right:calc(-1*var(--card-pad-x));\
                     margin-bottom:calc(-1*var(--card-pad-bottom))}\n.card.term.exp .embed-bar{padding:0 var(--card-pad-x)}\n";
        for (chrome, bleeds, margins) in [(0, true, bleed), (3, true, bleed), (3, false, "")] {
            assert_eq!(
                term_css(&edge(chrome.into(), bleeds.into())).unwrap(),
                format!("{HINT}\n.card.term.exp .embed-box{{border-width:{chrome}px;border-radius:{chrome}px}}\n{margins}"),
                "chrome {chrome}, bleed {bleeds}"
            );
        }
        for (data, why) in [
            (
                edge(json!(true), json!(true)),
                "chrome_px must be a non-negative integer, got True",
            ),
            (
                edge(json!(-1), json!(true)),
                "chrome_px must be a non-negative integer, got -1",
            ),
            (
                edge(json!("0"), json!(true)),
                "chrome_px must be a non-negative integer, got '0'",
            ),
            (
                edge(json!(0), json!("yes")),
                "bleed must be a boolean, got 'yes'",
            ),
            (
                json!({}),
                "chrome_px must be a non-negative integer, got None",
            ),
            (
                edge(json!(0), Value::Null),
                "bleed must be a boolean, got None",
            ),
        ] {
            let got = term_css(&data).unwrap_err();
            assert!(got.ends_with(why), "{got}");
        }
        // The Portal's pages carry the rules; bad settings cost only them.
        for (chrome, bleed, tail) in [
            (3, "false", "border-width:3px;border-radius:3px}\n</style>"),
            (0, "'yes'", ""),
        ] {
            let toml = format!(
                "[theme.edge]\nportal_term_chrome_px = {chrome}\nportal_term_bleed = {bleed}\n"
            );
            let app = App::for_test(&toml, &[]);
            let block = style_block(&app);
            let start = if tail.is_empty() {
                ""
            } else {
                "<style id=\"mios-edge\">/* AI-hint: "
            };
            assert!(block.starts_with(start) && block.ends_with(tail), "{block}");
            assert_eq!(block.is_empty(), tail.is_empty(), "{block}");
            let page = super::super::portal::portal_theme_css(&app);
            assert!(page.ends_with(&block), "{page}");
            assert_eq!(page.contains("mios-edge"), !tail.is_empty(), "{page}");
        }

        let body = "<body><textarea class=\"xterm-helper-textarea\" tabindex=\"0\"></textarea>\
                    <script>document.querySelector(\"textarea\").focus()</script></body>";
        for (pad, height, old, body) in [
            (0, 0, "", ""),
            (2, 4, "", body),
            (2, 4, "<meta name=viewport content=\"width=980\">", ""),
            (2, 4, "<meta name=\"viewport\" content=\"width=980\">", ""),
            (
                2,
                4,
                "<META charset=x name='viewport' content=\"width=980\">",
                "",
            ),
        ] {
            let page = PAGE.replace("</head>", &format!("{old}</head>"));
            let source = html_h(&format!("<html>{page}{body}</html>"), 0);
            assert_eq!(
                ttyd_page(&source, &ttyd_data(&source, pad)).unwrap(),
                format!(
                    "<html><head><style>#terminal-container .terminal{{height:calc(100% - {height}px);padding:{pad}px}}</style>\
                     <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
                     <style id=\"mios-terminal-pointer\">.xterm-helper-textarea{{pointer-events:none}}</style></head>{body}</html>"
                ),
                "padding {pad}, {old:?} {body:?}"
            );
        }
        let twice = "<meta name=viewport><meta name=\"viewport\"></head>";
        let (none, zeros) = (Value::Null, "0".repeat(64));
        for (page, longer, pad, key, value, why) in [
            (
                PAGE.replace("padding:5px", "padding:6px"),
                0,
                0,
                "",
                &none,
                "found 0 times",
            ),
            (PAGE.repeat(2), 0, 0, "", &none, "found 2 times"),
            (
                PAGE.replace("head>", "body>"),
                0,
                0,
                "",
                &none,
                "head found 0",
            ),
            (
                PAGE.replace("<head>", "").replace("</head>", ""),
                0,
                0,
                "",
                &none,
                "head found 0",
            ),
            (
                PAGE.replace("</head>", twice),
                0,
                0,
                "",
                &none,
                "viewport found 2",
            ),
            (PAGE.into(), 1, 0, "", &none, "index_html_len"),
            (PAGE.into(), 0, -1, "", &none, "ttyd_padding_px"),
            (
                PAGE.into(),
                0,
                0,
                "page_sha256",
                &json!(zeros),
                "[ttyd].page_sha256 0000",
            ),
            (
                PAGE.into(),
                0,
                0,
                "page_path",
                &json!(""),
                "[ttyd] lacks page_path",
            ),
        ] {
            let source = html_h(&page, longer);
            let mut data = ttyd_data(&source, pad);
            if !key.is_empty() {
                data["ttyd"][key] = value.clone();
            }
            let got = ttyd_page(&source, &data).unwrap_err();
            assert!(got.contains(why), "{why}: {got}");
        }
        let source = html_h(PAGE, 0);
        let with = |key: &str, value: Value| {
            let mut data = ttyd_data(&source, 0);
            data["ttyd"][key] = value;
            data
        };
        let url = |text: &str| ttyd_source(&with("page_source", text.into())).map(|ttyd| ttyd.url);
        assert_eq!(url("a/{{version}}/{version}").unwrap(), "a/{version}/1.7.7");
        for bad in ["{other}", "{}", "{version", "}"] {
            assert!(url(bad).is_err(), "{bad}");
        }
        assert!(ttyd_source(&with("page_source", 5.into())).is_err());
        // The largest padding does not overflow, and a version that is a number stays one in the pin.
        let wide = ttyd_rule(&ttyd_data(&source, i64::MAX)).unwrap();
        assert!(wide.contains("100% - 18446744073709551614px"), "{wide}");
        let pin = ttyd_golden(&with("version", json!(1.7)), &Value::Null).unwrap();
        assert!(pin.starts_with("{\n  \"version\": 1.7,"), "{pin}");
        assert!(pin.contains("\"page_sha256\": null,"), "{pin}");

        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_str().unwrap();
        std::fs::write(path, "a\nb\n").unwrap();
        let line_ends = Some("F: differs from the generator only in line endings");
        for (text, want) in [
            ("a\nb\n", None),
            ("a\nc\n", Some("F:2: committed 'b', generator renders 'c'")),
            (
                "a\n",
                Some("F:2: committed 'b', generator renders '<end of file>'"),
            ),
            ("a\r\nb\n", line_ends),
            ("a\rb", line_ends),
            ("a\u{2028}b\u{c}", line_ends),
        ] {
            let got = golden_diff(path, text).unwrap();
            let got = got.map(|why| why.replace(path, "F"));
            assert_eq!(got.as_deref(), want, "{text:?}");
        }
        std::fs::write(path, b"\xff").unwrap();
        assert!(golden_diff(path, "a").is_err());

        let read = |args: &str| {
            let args: Vec<String> = args.split_whitespace().map(String::from).collect();
            match options(&args) {
                Err(why) => why,
                Ok(None) => "help".into(),
                Ok(Some(found)) => {
                    let task = found.task.map(|(task, value)| format!("{task} {value}"));
                    format!("{:?} {:?}", task.unwrap_or_default(), found.out)
                }
            }
        };
        for (args, want) in [
            ("--ttyd-u --ttyd-url", r#""--ttyd-url " None"#),
            ("--check=/a=b --check /", r#""--check-fixture /" None"#),
            ("--check-fixture= --out -", r#""" Some("-")"#),
            ("--out -1.5 --out=--x", r#""" Some("--x")"#),
            ("--bogus -hx", "help"),
            ("-hh --ttyd", "help"),
            ("-h-", "argument -h/--help: ignored explicit argument '-'"),
            (
                "--he=1",
                "argument -h/--help: ignored explicit argument '1'",
            ),
            (
                "--ttyd --help",
                "ambiguous option: --ttyd could match --ttyd-url, --ttyd-page",
            ),
            (
                "--ttyd-url --check-fixture= -h",
                "argument --check-fixture: not allowed with argument --ttyd-url",
            ),
            ("--x --out -1x", "argument --out: expected one argument"),
            ("--out --", "argument --out: expected one argument"),
            ("--out -१ --inst -.5", r#""" Some("-१")"#),
            (
                "-=1 --out",
                "ambiguous option: -=1 could match -h, --help, --check-fixture, --write-fixture, --ttyd-url, \
                 --ttyd-page, --write-ttyd-golden, --out, --installed-version, --golden-root",
            ),
            (
                "--x a --ttyd-url -- --out",
                "unrecognized arguments: --x a -- --out",
            ),
        ] {
            assert_eq!(read(args), want, "{args}");
        }
    }

    /// The program on a tree of its own and on this one, and the launcher that serves the page it bakes.
    #[test]
    fn goldens_pages_and_the_terminal_launcher_work_on_files() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        let read = |name: &str| std::fs::read_to_string(at(name)).unwrap();
        let write = |name: &str, text: &str| std::fs::write(at(name), text).unwrap();
        let source = html_h(PAGE, 0);
        std::fs::write(at("html.h"), &source).unwrap();
        let vendor = format!(
            "[ttyd]\nversion = '9.9.9'\npage_source = 'https://example.invalid/{{version}}/html.h'\npage_sha256 = '{:x}'\n\
             page_path = '{}'\nsocket = '{}'\n[settings_page]\nfixed = ['theme.edge']\n\
             [theme.edge]\nttyd_padding_px = 0\nportal_term_chrome_px = 0\nportal_term_bleed = true\n",
            Sha256::digest(&source),
            at("ttyd/index.html"),
            at("vendor-{variant}.sock"),
        );
        write("vendor.toml", &vendor);
        let app = App::with_env(
            [
                ("MIOS_VENDOR_TOML", at("vendor.toml")),
                ("MIOS_VENDOR_TOML_D", at("none")),
                ("MIOS_HOST_TOML", at("none")),
                ("MIOS_HOST_TOML_D", at("none")),
                ("MIOS_USER_TOML", at("user.toml")),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value)),
        );
        // The exit status of `main`, and what it prints.
        let cli_in = |tree: &str, args: &[&str], want: i32, parts: &[&str]| {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            assert_eq!(main(&app, tree, &args), want, "{args:?}");
            if let Ok(Some(options)) = options(&args) {
                let mut said = Said::default();
                let status = run(&app, tree, options, &mut said).unwrap_or_else(|why| {
                    said.err = why;
                    1
                });
                let said = if want == 0 { said.out } else { said.err };
                assert_eq!(status, want, "{args:?}: {said}");
                for part in parts {
                    assert!(said.contains(part), "{args:?}: {part} is not in {said}");
                }
            }
        };
        let root = at("");
        let cli = |args: &[&str], want: i32, parts: &[&str]| cli_in(&root, args, want, parts);

        // The Portal's page and the program show an edited file at once, even one that `[settings_page].fixed` keeps
        // from the server.
        for (user, width) in [
            ("", "border-width:0px"),
            (
                "[theme.edge]\nportal_term_chrome_px = 2\n",
                "border-width:2px",
            ),
            (
                "[theme.edge]\nportal_term_chrome_px = 80\n",
                "border-width:80px",
            ),
        ] {
            write("user.toml", user);
            assert!(style_block(&app).contains(width), "{width}");
            cli(&[], 0, &[width]);
        }
        std::fs::remove_file(at("user.toml")).unwrap();
        assert!(style_block(&app).contains("border-width:0px"));

        let (html, page) = (at("html.h"), at("ttyd/index.html"));
        let (check, bake) = (["--check-fixture", &root], ["--ttyd-page", html.as_str()]);
        cli(
            &["--ttyd-url"],
            0,
            &["https://example.invalid/9.9.9/html.h\n"],
        );
        cli(
            &check,
            1,
            &[
                "portal-term.css: cannot read",
                "ttyd-page.json: cannot read",
            ],
        );
        cli(&["--write-fixture", &root], 0, &[]);
        cli(&["--write-ttyd-golden", &html], 0, &[]);
        cli(&check, 0, &[]);
        let (css, pin) = (read(CSS_GOLDEN), read(TTYD_GOLDEN));
        let other = "ttyd package 9.9.8 != [ttyd].version 9.9.9";
        cli(
            &[&bake[..], &["--installed-version", "9.9.8"]].concat(),
            1,
            &[other],
        );
        assert!(!Path::new(&page).exists());
        cli(
            &[&bake[..], &["--installed-version", "9.9.9"]].concat(),
            0,
            &[],
        );
        assert!(read("ttyd/index.html").contains("padding:0px"));

        // Both goldens are named when they differ, a page that differs from its pin is not installed, and a rewrite
        // keeps the golden's mode.
        std::fs::remove_file(&page).unwrap();
        write(
            CSS_GOLDEN,
            &css.replace("border-width:0px", "border-width:1px"),
        );
        write(TTYD_GOLDEN, &pin.replace("padding:0px", "padding:5px"));
        let drift = ["ttyd-page.json:", "padding:5px"];
        cli(
            &check,
            1,
            &[&drift[..], &["portal-term.css:", "border-width:1px"]].concat(),
        );
        cli(&bake, 1, &drift);
        assert!(!Path::new(&page).exists());
        let mode = std::fs::Permissions::from_mode(0o640);
        std::fs::set_permissions(at(CSS_GOLDEN), mode).unwrap();
        cli(&["--write-fixture", &root], 0, &[]);
        assert_eq!(read(CSS_GOLDEN), css);
        let mode = std::fs::metadata(at(CSS_GOLDEN)).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o640);
        cli(&["--ttyd-url", "--check-fixture", &root], 2, &[]);
        cli(&["--ttyd-page"], 2, &[]);

        // An empty --out is none, and a folder that is not there yet is made even when the write then fails.
        write(TTYD_GOLDEN, &pin);
        cli(&[&bake[..], &["--out", ""]].concat(), 0, &[]);
        assert!(Path::new(&page).exists());
        cli(&[&bake[..], &["--out", &at("new/")]].concat(), 1, &[]);
        assert!(Path::new(&at("new")).is_dir());
        // A page that is not the pinned one, and a place that is not a text, are refused.
        std::fs::write(&html, html_h(&PAGE.replace("5px", "6px"), 0)).unwrap();
        cli(&bake, 1, &["page_sha256"]);
        std::fs::write(&html, &source).unwrap();
        write("vendor.toml", &vendor.replace(&format!("'{page}'"), "true"));
        cli(&bake, 1, &["page_path must be a text"]);
        // The Portal rules are not written while the other golden cannot be rendered.
        write(
            "vendor.toml",
            &vendor.replace("ttyd_padding_px = 0", "ttyd_padding_px = -1"),
        );
        cli(&["--write-fixture", &at("other")], 1, &["ttyd_padding_px"]);
        assert!(!Path::new(&at("other")).exists());
        write("vendor.toml", &vendor);

        // The committed goldens are what this tree's shipped settings render, and a page that cannot be baked stops
        // the image build.
        let shipped_app = App::for_test("", &[]);
        let args = ["--check-fixture", TREE].map(String::from);
        assert_eq!(main(&shipped_app, TREE, &args), 0);
        let shipped = vendor_tree(&shipped_app, Path::new(TREE));
        let ttyd = ttyd_source(&shipped).unwrap();
        let version = format!("/{}/", py::str(&ttyd.version));
        assert!(ttyd.url.contains(&version), "{}", ttyd.url);
        assert_eq!(ttyd.sha256.as_str().map(str::len), Some(64));
        let phases = shipped["build"]["phases"]["list"].as_array().unwrap();
        let baked = |phase: &&Value| phase["script"] == "41-services.sh";
        assert_eq!(phases.iter().find(baked).unwrap()["fatal"], true);

        // The launcher: ttyd is a script here that prints its arguments. A child writes it, because a file this
        // process has open for writing could be busy when another test forks.
        std::fs::create_dir(at("bin")).unwrap();
        let made = "printf '#!/bin/sh\\nprintf \"%%s\\\\n\" \"$@\"\\n' >\"$0\"; chmod 700 \"$0\"";
        let made = Command::new("sh")
            .args(["-c", made, &at("bin/ttyd")])
            .status();
        assert!(made.unwrap().success());
        let (missing, own) = (at("missing.html"), at("{variant}.sock"));
        let logon = "-I PAGE /usr/bin/miosd remote-login web --root /";
        let web = ("MIOS_TERMINAL_REMOTE_LOGIN_WEB_ENTRY", "true");
        let worker = ("MIOS_TERMINAL_REMOTE_LOGIN_WORKER", "/usr/bin/miosd");
        for (label, env, want) in [
            ("the logon by default", vec![web, worker], Ok(logon)),
            (
                "a password in the environment",
                vec![
                    web,
                    worker,
                    ("MIOS_TTYD_AUTH_USER", "owner"),
                    ("MIOS_TTYD_AUTH_PASS", "planted-password"),
                    ("CREDENTIALS_DIRECTORY", &root),
                ],
                Ok(logon),
            ),
            (
                "the logon is off",
                vec![("MIOS_TERMINAL_REMOTE_LOGIN_WEB_ENTRY", "false"), worker],
                Ok("-I PAGE /bin/bash"),
            ),
            (
                "a shell of the owner's",
                vec![web, worker, ("MIOS_TTYD_BASH_SHELL", "/bin/zsh -l")],
                Ok("-I PAGE /bin/zsh -l"),
            ),
            (
                "a page of the owner's",
                vec![web, worker, ("MIOS_TTYD_PAGE_PATH", &html)],
                Ok("-I HTML /usr/bin/miosd remote-login web --root /"),
            ),
            (
                "a page that is not there",
                vec![web, worker, ("MIOS_TTYD_PAGE_PATH", &missing)],
                Err("explicit page is not readable"),
            ),
            (
                "a port, not a socket",
                vec![web, worker, ("MIOS_TTYD_SOCKET", "8310")],
                Err("absolute [ttyd].socket"),
            ),
            (
                "a program looked up on PATH",
                vec![web, ("MIOS_TERMINAL_REMOTE_LOGIN_WORKER", "miosd")],
                Err("absolute [terminal.remote_login].worker"),
            ),
        ] {
            // Without a socket of its own in the environment it takes the one in the settings.
            let socket = if label == "the logon is off" {
                ""
            } else {
                &own
            };
            let path = format!("{}:{}", at("bin"), std::env::var("PATH").unwrap());
            let out = Command::new("bash")
                .args([&format!("{TREE}/usr/libexec/mios/mios-ttyd-launch"), "bash"])
                .env_remove("MIOS_TTYD_BASH_SHELL")
                .env_remove("MIOS_TTYD_PAGE_PATH")
                .envs(app.env())
                .env("PATH", path)
                .env("MIOS_TTYD_SOCKET", socket)
                .envs(env)
                .output()
                .unwrap();
            let [said, why] = [out.stdout, out.stderr].map(|text| String::from_utf8(text).unwrap());
            match want {
                Err(part) => {
                    assert_eq!((out.status.code(), said.as_str()), (Some(2), ""), "{label}");
                    assert!(why.contains(part), "{label}: {why}");
                }
                Ok(tail) => {
                    assert!(out.status.success(), "{label}: {why}");
                    let words: Vec<&str> = said.lines().collect();
                    let tail = tail.replace("PAGE", &page).replace("HTML", &html);
                    assert!(words.join(" ").ends_with(&tail), "{label}: {said}");
                    // Every account can read a command line: there is no password on it, and no port. Only the owner
                    // and the Portal's process may open the socket.
                    assert!(!said.contains("planted-password"), "{label}: {said}");
                    let bad = ["-c", "--credential", "-p", "--port"];
                    assert!(
                        !words.iter().any(|word| bad.contains(word)),
                        "{label}: {said}"
                    );
                    let after =
                        |flag| words[words.iter().position(|word| *word == flag).unwrap() + 1];
                    let name = if socket.is_empty() {
                        "vendor-bash.sock"
                    } else {
                        "bash.sock"
                    };
                    assert_eq!(after("-i"), at(name), "{label}");
                    assert!(after("-U").ends_with(":mios-agent-pipe"), "{label}: {said}");
                }
            }
        }
    }
}
