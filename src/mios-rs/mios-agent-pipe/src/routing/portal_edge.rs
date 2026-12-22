// AI-hint: The Portal's terminal card rules from [theme.edge] and the web terminal page baked from [ttyd].
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_edge.py, automation/41-services.sh, automation/98-drift-checks.sh
use std::{
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};

use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{
    app::App,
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

/// The terminal card rules in their style element; a bad [theme.edge] is logged and gives an empty text.
pub fn style_block(app: &Arc<App>) -> String {
    match term_css(&config::merged(app)) {
        Ok(css) => format!(r#"<style id="{STYLE_ID}">{css}</style>"#),
        Err(why) => {
            crate::warning!("portal: [theme.edge] terminal css skipped: {why}");
            String::new()
        }
    }
}

struct Ttyd {
    version: String,
    url: String,
    sha256: String,
    /// Where the image keeps the patched page.
    path: String,
}

/// The pinned web terminal page; the error names each missing [ttyd] key.
fn ttyd_source(data: &Value) -> Result<Ttyd, String> {
    let ttyd = config::section(data, "ttyd");
    let keys = ["version", "page_source", "page_sha256", "page_path"];
    let missing: Vec<&str> = keys
        .into_iter()
        .filter(|key| !py::truthy(&ttyd[*key]))
        .collect();
    if !missing.is_empty() {
        return Err(format!("[ttyd] lacks {}", missing.join(", ")));
    }
    let [version, source, sha256, path] = keys.map(|key| py::str(&ttyd[key]));
    Ok(Ttyd {
        url: source.replace("{version}", &version),
        version,
        sha256,
        path,
    })
}

/// The `.terminal` rule the baked page carries.
fn ttyd_rule(data: &Value) -> Result<String, String> {
    let pad = pixels(data, "ttyd_padding_px")?;
    Ok(format!(
        "#terminal-container .terminal{{height:calc(100% - {}px);padding:{pad}px}}",
        2 * pad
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
            "ttyd html.h sha256 {got} != [ttyd].page_sha256 {want}"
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
    let page = super::portal_settings::gzip(&["-d"], &raw)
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
fn ttyd_golden(data: &Value, page_sha256: &str) -> Result<String, String> {
    let ttyd = ttyd_source(data)?;
    let pin = json!({"version": config::section(data, "ttyd")["version"], "source_sha256": ttyd.sha256,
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

/// Replace a file in one step, keeping its mode (0644 for a new one).
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let folder = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder)?;
    let mode = std::fs::metadata(path).map_or(0o644, |at| at.permissions().mode() & 0o7777);
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(mode))?;
    file.persist(path).map_err(|e| e.error)?;
    std::fs::File::open(folder)?.sync_all()
}

/// None when `path` holds exactly `rendered`, else a line that names the file and its first different line.
fn golden_diff(path: &Path, rendered: &str) -> Option<String> {
    let shown = path.display();
    let committed = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(why) => {
            return Some(format!(
                "{shown}: cannot read the committed golden ({why}); run --write-fixture"
            ))
        }
    };
    if committed == rendered {
        return None;
    }
    let ended = |text: &'_ str| -> Vec<String> {
        let end = "<end of file>".to_owned();
        text.lines().map(String::from).chain([end]).collect()
    };
    let (old, new) = (ended(&committed), ended(rendered));
    Some(
        match old.iter().zip(&new).position(|(old, new)| old != new) {
            None => format!("{shown}: differs from the generator only in line endings"),
            Some(at) => format!(
                "{shown}:{}: committed {}, generator renders {}",
                at + 1,
                py::repr_str(&old[at]),
                py::repr_str(&new[at])
            ),
        },
    )
}

/// Say on stderr how each golden under `root` differs from its render; whether they all match.
fn goldens_match(root: &Path, renders: &[(&str, String)]) -> bool {
    let mut same = true;
    for (path, text) in renders {
        if let Some(why) = golden_diff(&root.join(path), text) {
            eprintln!("[portal_edge] DRIFT {why}");
            same = false;
        }
    }
    same
}

const USAGE: &str = "usage: portal_edge [-h] [--check-fixture ROOT | --write-fixture ROOT | --ttyd-url | --ttyd-page HTML_H | \
                     --write-ttyd-golden HTML_H] [--out PATH] [--installed-version V] [--golden-root ROOT]";
const HELP: &str = "
MiOS Portal edge-to-edge terminal card CSS and ttyd page from [theme.edge]

options:
  -h, --help                  show this help message and exit
  --check-fixture ROOT        Diff the CSS and ttyd goldens under ROOT against the vendor-tier render
  --write-fixture ROOT        Regenerate the Portal CSS golden under ROOT from the vendor tier
  --ttyd-url                  Print the pinned ttyd html.h URL
  --ttyd-page HTML_H          Bake the patched ttyd page from HTML_H and verify it against the golden
  --write-ttyd-golden HTML_H  Regenerate the ttyd golden from HTML_H
  --out PATH                  Write --ttyd-page here instead of [ttyd].page_path
  --installed-version V       With --ttyd-page: the ttyd package version, which must equal [ttyd].version
  --golden-root ROOT          The tree holding the ttyd golden (default: this one)";

#[derive(Default)]
enum Task {
    #[default]
    PrintCss,
    CheckFixture(PathBuf),
    WriteFixture(PathBuf),
    TtydUrl,
    TtydPage(PathBuf),
    WriteTtydGolden(PathBuf),
}

#[derive(Default)]
struct Options {
    task: Task,
    help: bool,
    out: Option<PathBuf>,
    installed_version: Option<String>,
    golden_root: Option<PathBuf>,
}

fn options(args: &[String]) -> Result<Options, String> {
    let mut found = Options::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        if matches!(name, "-h" | "--help") {
            found.help = true;
            return Ok(found);
        }
        let mut value = || {
            let next = || args.next().filter(|next| !next.starts_with('-')).cloned();
            inline
                .clone()
                .or_else(next)
                .ok_or_else(|| format!("argument {name}: expected one argument"))
        };
        let task = match name {
            "--check-fixture" => Task::CheckFixture(value()?.into()),
            "--write-fixture" => Task::WriteFixture(value()?.into()),
            "--ttyd-page" => Task::TtydPage(value()?.into()),
            "--write-ttyd-golden" => Task::WriteTtydGolden(value()?.into()),
            "--ttyd-url" if inline.is_none() => Task::TtydUrl,
            "--out" => {
                found.out = Some(value()?.into());
                continue;
            }
            "--installed-version" => {
                found.installed_version = Some(value()?);
                continue;
            }
            "--golden-root" => {
                found.golden_root = Some(value()?.into());
                continue;
            }
            _ => return Err(format!("unrecognized arguments: {arg}")),
        };
        if !matches!(found.task, Task::PrintCss) {
            return Err(format!(
                "argument {name}: not allowed with the other task given"
            ));
        }
        found.task = task;
    }
    Ok(found)
}

/// The command line the image build and the drift checks use; returns the exit status.
/// `tree` is the root of the checkout or image that holds the vendor configuration and the goldens.
pub fn main(app: &Arc<App>, tree: &Path, args: &[String]) -> i32 {
    let options = match options(args) {
        Ok(options) => options,
        Err(why) => {
            eprintln!("{USAGE}\nportal_edge: error: {why}");
            return 2;
        }
    };
    if options.help {
        println!("{USAGE}\n{HELP}");
        return 0;
    }
    match run(app, tree, options) {
        Ok(status) => status,
        Err(why) => {
            eprintln!("[portal_edge] ERROR: {why}");
            1
        }
    }
}

fn run(app: &Arc<App>, tree: &Path, options: Options) -> Result<i32, String> {
    if let Task::PrintCss = options.task {
        print!("{}", term_css(&config::merged(app))?);
        return Ok(0);
    }
    let data = vendor_tree(app, tree);
    let ttyd = ttyd_source(&data)?;
    let named = |path: &Path, why: std::io::Error| format!("{}: {why}", path.display());
    let write = |path: &Path, text: &str| write_atomic(path, text).map_err(|e| named(path, e));
    let bake = |source: &Path| -> Result<(String, String), String> {
        let html_h = std::fs::read(source).map_err(|e| named(source, e))?;
        let page = ttyd_page(&html_h, &data)?;
        let pin = ttyd_golden(&data, &format!("{:x}", Sha256::digest(&page)))?;
        Ok((page, pin))
    };
    let golden_root = options.golden_root.as_deref().unwrap_or(tree);
    match options.task {
        Task::PrintCss => {}
        Task::TtydUrl => println!("{}", ttyd.url),
        Task::WriteFixture(root) => write(&root.join(CSS_GOLDEN), &term_css(&data)?)?,
        Task::CheckFixture(root) => {
            // The page's own checksum is known only where it is baked, so it is read back from the golden.
            let sha256 = std::fs::read(root.join(TTYD_GOLDEN))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .map(|pin| py::str_or_empty(&pin["page_sha256"]))
                .unwrap_or_default();
            let renders = [
                (CSS_GOLDEN, term_css(&data)?),
                (TTYD_GOLDEN, ttyd_golden(&data, &sha256)?),
            ];
            return Ok(i32::from(!goldens_match(&root, &renders)));
        }
        Task::WriteTtydGolden(source) => write(&golden_root.join(TTYD_GOLDEN), &bake(&source)?.1)?,
        Task::TtydPage(source) => {
            let (page, pin) = bake(&source)?;
            if let Some(installed) = options.installed_version {
                if installed != ttyd.version {
                    return Err(format!(
                        "ttyd package {installed} != [ttyd].version {}; the page would not match the binary",
                        ttyd.version
                    ));
                }
            }
            if !goldens_match(golden_root, &[(TTYD_GOLDEN, pin)]) {
                return Ok(1);
            }
            write(&options.out.unwrap_or_else(|| ttyd.path.into()), &page)?;
        }
    }
    Ok(0)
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
            main(&app, dir.path(), &args)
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
    }

    #[test]
    fn a_difference_names_its_line() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "a\nb\n").unwrap();
        let diff = |text: &str| {
            let why = golden_diff(file.path(), text)?;
            Some(why.replace(file.path().to_str().unwrap(), "F"))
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
        assert_eq!(
            diff("a\r\nb\n").unwrap(),
            "F: differs from the generator only in line endings"
        );
    }

    /// The committed goldens are what this tree's shipped settings render.
    #[test]
    fn the_shipped_settings_render_the_committed_goldens() {
        let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let app = App::for_test("", &[]);
        let args = [
            "--check-fixture".to_owned(),
            tree.to_str().unwrap().to_owned(),
        ];
        assert_eq!(main(&app, &tree, &args), 0);
    }
}
