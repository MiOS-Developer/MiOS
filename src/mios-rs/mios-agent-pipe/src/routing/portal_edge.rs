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
    let page = portal_settings::gzip(&["-d"], &raw)
        .and_then(|page| String::from_utf8(page).ok())
        .ok_or("ttyd html.h: index_html[] is not a gzipped UTF-8 page, or gzip cannot run")?;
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

    const PAGE: &str = "<head><style>#terminal-container .terminal{height:calc(100% - 10px);padding:5px}</style></head>";

    fn html_h(page: &str, longer: usize) -> Vec<u8> {
        let raw = super::super::portal_settings::gzip(&["-9"], page.as_bytes()).unwrap();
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

    #[test]
    fn a_card_without_bleed_keeps_its_margins_and_bad_values_name_their_key() {
        assert_eq!(
            term_css(&edge(json!(3), json!(false))).unwrap(),
            format!("{HINT}\n.card.term.exp .embed-box{{border-width:3px;border-radius:3px}}\n")
        );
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
        ] {
            let got = term_css(&data).unwrap_err();
            assert!(got.ends_with(why), "{got}");
        }
        let bad = App::for_test("[theme.edge]\nportal_term_chrome_px = 0\n", &[]);
        assert_eq!(style_block(&bad), "");
    }

    #[test]
    fn the_page_gets_our_rule_one_viewport_and_the_touch_rule() {
        // What the Python makes of the same page.
        let made = "<html><head><style>#terminal-container .terminal{height:calc(100% - 4px);padding:2px}</style>\
                    <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
                    <style id=\"mios-terminal-pointer\">.xterm-helper-textarea{pointer-events:none}</style></head></html>";
        let source = html_h(&format!("<html>{PAGE}</html>"), 0);
        assert_eq!(ttyd_page(&source, &ttyd_data(&source, 2)).unwrap(), made);
        for old in [
            "<meta name=viewport content=\"width=980\">",
            "<META charset=x name='viewport' content=\"width=980\">",
        ] {
            let page = PAGE.replace("</head>", &format!("{old}</head>"));
            let source = html_h(&format!("<html>{page}</html>"), 0);
            assert_eq!(ttyd_page(&source, &ttyd_data(&source, 2)).unwrap(), made);
        }
    }

    #[test]
    fn a_page_that_moved_is_refused() {
        let fails = |page: &str, longer: usize, pad: i64, why: &str| {
            let source = html_h(page, longer);
            let got = ttyd_page(&source, &ttyd_data(&source, pad)).unwrap_err();
            assert!(got.contains(why), "{got}");
        };
        fails(
            &PAGE.replace("padding:5px", "padding:6px"),
            0,
            0,
            "found 0 times",
        );
        fails(&PAGE.repeat(2), 0, 0, "found 2 times");
        fails(PAGE, 1, 0, "index_html_len");
        fails(PAGE, 0, -1, "ttyd_padding_px");
        fails(&PAGE.replace("head>", "body>"), 0, 0, "head found 0");
        let twice = PAGE.replace(
            "</head>",
            "<meta name=viewport><meta name=\"viewport\"></head>",
        );
        fails(&twice, 0, 0, "viewport found 2");
        let source = html_h(PAGE, 0);
        let mut data = ttyd_data(&source, 0);
        data["ttyd"]["page_sha256"] = "0".into();
        assert!(ttyd_page(&source, &data)
            .unwrap_err()
            .contains("page_sha256 0"));
        data["ttyd"]["page_path"] = "".into();
        let got = ttyd_page(&source, &data).unwrap_err();
        assert_eq!(got, "[ttyd] lacks page_path");
    }

    #[test]
    fn the_command_line_checks_writes_and_bakes() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        let source = html_h(PAGE, 0);
        std::fs::write(at("html.h"), &source).unwrap();
        let vendor = format!(
            "[ttyd]\nversion = '9.9.9'\npage_source = 'https://example.invalid/{{version}}/html.h'\npage_sha256 = '{:x}'\n\
             page_path = '{}'\n[theme.edge]\nttyd_padding_px = 0\nportal_term_chrome_px = 0\nportal_term_bleed = true\n",
            Sha256::digest(&source),
            at("ttyd/index.html")
        );
        std::fs::write(at("vendor.toml"), vendor).unwrap();
        let app = App::for_test("", &[("MIOS_VENDOR_TOML", &at("vendor.toml"))]);
        let cli = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            main(&app, dir.path().to_str().unwrap(), &args)
        };
        let root = at("");
        assert_eq!(cli(&["--ttyd-url"]), 0);
        assert_eq!(cli(&["--check-fixture", &root]), 1); // no goldens yet
        assert_eq!(cli(&["--write-fixture", &root]), 0);
        assert_eq!(cli(&["--write-ttyd-golden", &at("html.h")]), 0);
        assert_eq!(cli(&["--check-fixture", &root]), 0);
        let bake = ["--ttyd-page", &at("html.h"), "--installed-version"];
        assert_eq!(cli(&[&bake[..], &["9.9.8"]].concat()), 1);
        assert!(!Path::new(&at("ttyd/index.html")).exists());
        assert_eq!(cli(&[&bake[..], &["9.9.9"]].concat()), 0);
        let page = std::fs::read_to_string(at("ttyd/index.html")).unwrap();
        assert!(page.contains("padding:0px"));

        // A page that differs from its pin is not installed, and a rewrite keeps the golden's mode.
        std::fs::remove_file(at("ttyd/index.html")).unwrap();
        let pin = std::fs::read_to_string(at(TTYD_GOLDEN)).unwrap();
        std::fs::write(at(TTYD_GOLDEN), pin.replace("padding:0px", "padding:5px")).unwrap();
        assert_eq!(cli(&bake[..2]), 1);
        assert!(!Path::new(&at("ttyd/index.html")).exists());
        let css = PathBuf::from(at(CSS_GOLDEN));
        std::fs::set_permissions(&css, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert_eq!(cli(&["--write-fixture", &root]), 0);
        assert_eq!(
            std::fs::metadata(&css).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(cli(&["--ttyd-url", "--check-fixture", &root]), 2);
        assert_eq!(cli(&["--ttyd-page"]), 2);

        // An empty --out is none, and a folder that is not there yet is made even when the write then fails.
        std::fs::write(at(TTYD_GOLDEN), &pin).unwrap();
        assert_eq!(cli(&[&bake[..2], &["--out", ""]].concat()), 0);
        assert!(Path::new(&at("ttyd/index.html")).exists());
        assert_eq!(cli(&[&bake[..2], &["--out", &at("new/")]].concat()), 1);
        assert!(Path::new(&at("new")).is_dir());
        // A place that is not a text is refused.
        let vendor = std::fs::read_to_string(at("vendor.toml")).unwrap();
        let bad = vendor.replace(&format!("'{}'", at("ttyd/index.html")), "true");
        std::fs::write(at("vendor.toml"), bad).unwrap();
        assert_eq!(cli(&bake[..2]), 1);
        // The Portal rules are not written while the other golden cannot be rendered.
        let bad = vendor;
        let bad = bad.replace("ttyd_padding_px = 0", "ttyd_padding_px = -1");
        std::fs::write(at("vendor.toml"), bad).unwrap();
        assert_eq!(cli(&["--write-fixture", &at("other")]), 1);
        assert!(!Path::new(&at("other")).exists());
    }

    #[test]
    fn a_difference_names_its_line() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "a\nb\n").unwrap();
        let diff = |text: &str| {
            let path = file.path().to_str().unwrap();
            let why = golden_diff(path, text).unwrap()?;
            Some(why.replace(path, "F"))
        };
        assert_eq!(diff("a\nb\n"), None);
        assert_eq!(
            diff("a\nc\n").unwrap(),
            "F:2: committed 'b', generator renders 'c'"
        );
        assert_eq!(
            diff("a\n").unwrap(),
            "F:2: committed 'b', generator renders '<end of file>'"
        );
        for text in ["a\r\nb\n", "a\rb", "a\u{2028}b\u{c}"] {
            assert_eq!(
                diff(text).unwrap(),
                "F: differs from the generator only in line endings"
            );
        }
        std::fs::write(file.path(), b"\xff").unwrap();
        assert!(golden_diff(file.path().to_str().unwrap(), "a").is_err());
    }

    /// The committed goldens are what this tree's shipped settings render.
    #[test]
    fn the_shipped_settings_render_the_committed_goldens() {
        let tree = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
        let app = App::for_test("", &[]);
        let args = ["--check-fixture", tree].map(String::from);
        assert_eq!(main(&app, tree, &args), 0);
    }

    /// What argparse makes of the same words.
    #[test]
    fn the_command_line_is_read_as_argparse_does() {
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

    #[test]
    fn odd_ttyd_values_are_refused_or_kept_as_they_are() {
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
    }

    /// The Portal's page shows an edited file at once, even one that `[settings_page].fixed` keeps from the server.
    #[test]
    fn the_card_follows_the_settings_files() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        let app = App::with_env(
            [
                ("MIOS_VENDOR_TOML", at("vendor.toml")),
                ("MIOS_VENDOR_TOML_D", at("none")),
                ("MIOS_HOST_TOML", String::new()),
                ("MIOS_HOST_TOML_D", at("none")),
                ("MIOS_USER_TOML", at("user.toml")),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value)),
        );
        let vendor =
            "[settings_page]\nfixed = ['theme.edge']\n[theme.edge]\nportal_term_chrome_px = 0\n\
                      portal_term_bleed = true\n";
        std::fs::write(at("vendor.toml"), vendor).unwrap();
        assert!(style_block(&app).contains("border-width:0px"));
        std::fs::write(at("user.toml"), "[theme.edge]\nportal_term_chrome_px = 7\n").unwrap();
        assert!(style_block(&app).contains("border-width:7px"));
        std::fs::write(
            at("user.toml"),
            "[theme.edge]\nportal_term_chrome_px = 80\n",
        )
        .unwrap();
        assert!(style_block(&app).contains("border-width:80px"));
        std::fs::remove_file(at("user.toml")).unwrap();
        assert!(style_block(&app).contains("border-width:0px"));
    }
}
