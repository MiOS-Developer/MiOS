// AI-hint: Lists the routes agent-pipe serves, read from its Rust source, in the committed record that check_surface_parity compares.
// AI-related: src/mios-rs/mios-agent-pipe/src/server/run.rs, usr/share/mios/ai/v1/surface.generated.json, automation/98-drift-checks.sh, usr/share/mios/mios.toml
use super::support;
use clap::Parser;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::{Path, PathBuf},
};

pub const TOOLS: &[super::Tool] = &[("server-routes", server_routes)];

const CRATE: &str = "src/mios-rs/mios-agent-pipe/src";
const SERVER: &str = "server/run.rs";
const RECORD: &str = "usr/share/mios/ai/v1/surface.generated.json";
const METHODS: &str = "get|post|put|delete|patch|options|head|any";

/// A source file, and the same text with every comment and every literal's content blanked out.
struct Source {
    text: String,
    code: String,
}

/// Blank comments, strings and characters, so that brackets and names found in the rest are code. Offsets stay.
fn code_only(text: &str) -> String {
    let mut code = text.as_bytes().to_vec();
    let bytes = text.as_bytes();
    let find = |from: usize, end: &str| {
        let rest = bytes.get(from..).unwrap_or_default();
        rest.windows(end.len())
            .position(|found| found == end.as_bytes())
            .map_or(bytes.len(), |at| from + at)
    };
    let mut blank = |range: Range<usize>| {
        for byte in &mut code[range] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    let mut at = 0;
    while at < bytes.len() {
        let rest = &bytes[at..];
        // `r` begins a raw string unless it ends a name; `br` begins one too.
        let in_name =
            |at: usize| at > 0 && (bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_');
        let named = in_name(at) && (bytes[at - 1] != b'b' || in_name(at - 1));
        let hashes = rest[1..].iter().take_while(|b| **b == b'#').count();
        at = if rest.starts_with(b"//") {
            let end = find(at, "\n");
            blank(at..end);
            end
        } else if rest.starts_with(b"/*") {
            let end = (find(at + 2, "*/") + 2).min(bytes.len());
            blank(at..end);
            end
        } else if rest[0] == b'r' && !named && rest.get(1 + hashes) == Some(&b'"') {
            let start = at + 2 + hashes;
            let end = find(start, &format!("\"{}", "#".repeat(hashes)));
            blank(start..end);
            end + 1 + hashes
        } else if rest[0] == b'"' {
            let mut end = at + 1;
            while end < bytes.len() && bytes[end] != b'"' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            let end = end.min(bytes.len());
            blank(at + 1..end);
            end + 1
        } else if rest.starts_with(b"'\\") {
            let end = find(at + 3, "'");
            blank(at + 1..end);
            end + 1
        } else if rest[0] == b'\'' {
            // A character ends after one; a lifetime does not end.
            let wide = text[at + 1..].chars().next().map_or(0, char::len_utf8);
            if wide > 0 && bytes.get(at + 1 + wide) == Some(&b'\'') {
                blank(at + 1..at + 1 + wide);
                at + 2 + wide
            } else {
                at + 1
            }
        } else {
            at + 1
        };
    }
    String::from_utf8_lossy(&code).into_owned()
}

impl Source {
    fn new(text: String) -> Source {
        let code = code_only(&text);
        Source { text, code }
    }

    /// What the bracket at `open` holds.
    fn inside(&self, open: usize) -> Result<Range<usize>, String> {
        let mut depth = 0usize;
        for (at, byte) in self.code.bytes().enumerate().skip(open) {
            match byte {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Ok(open + 1..at);
                    }
                }
                _ => {}
            }
        }
        Err("a bracket is never closed".into())
    }

    /// `range` up to the first `end` outside any bracket.
    fn until(&self, range: Range<usize>, end: u8) -> Range<usize> {
        let mut depth = 0isize;
        for at in range.clone() {
            match self.code.as_bytes()[at] {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                byte if byte == end && depth == 0 => return range.start..at,
                _ => {}
            }
        }
        range
    }

    /// The value of `let NAME = ...;` inside `body`, or of a constant of the file.
    fn defined(&self, name: &str, body: &Range<usize>) -> Result<Range<usize>, String> {
        let unknown = || format!("{name} is not defined beside the route that uses it");
        let local = pattern(&format!(r"\blet\s+{name}\s*(?::[^=]*)?=\s"))?;
        let constant = pattern(&format!(r"\b(?:const|static)\s+{name}\s*:[^=]*=\s"))?;
        let found = local
            .find(&self.code[body.clone()])
            .map(|found| body.start + found.end())
            .or_else(|| Some(constant.find(&self.code)?.end()))
            .ok_or_else(unknown)?;
        Ok(self.until(found..self.code.len(), b';'))
    }

    /// A path written here, or the constant named here.
    fn path(&self, at: Range<usize>, body: &Range<usize>) -> Result<String, String> {
        let written = self.text[at.clone()].trim();
        let literal = |text: &str| Some(text.strip_prefix('"')?.strip_suffix('"')?.to_owned());
        if let Some(path) = literal(written) {
            return Ok(path);
        }
        let named = self.defined(written, body)?;
        literal(self.text[named].trim()).ok_or_else(|| format!("{written} is no plain path"))
    }

    /// The methods a route answers: `get(a).put(b)`, `on(filter, a)`, or a helper made from one of these.
    fn methods(&self, at: Range<usize>, body: &Range<usize>) -> Result<BTreeSet<String>, String> {
        let call = pattern(r"^\s*\.?\s*(?:\w+\s*::\s*)*(\w+)\s*\(")?;
        let plain = pattern(&format!("^(?:{METHODS})$"))?;
        let mut methods = BTreeSet::new();
        let mut from = at.start;
        while !self.code[from..at.end].trim().is_empty() {
            let found = call
                .captures(&self.code[from..at.end])
                .ok_or_else(|| format!("no method in {:?}", self.text[from..at.end].trim()))?;
            let first = from == at.start;
            let given = self.inside(from + found[0].len() - 1)?;
            from = given.end + 1;
            match &found[1] {
                name if plain.is_match(name) => {
                    methods.insert(name.to_uppercase());
                }
                "layer" | "route_layer" | "with_state" if !first => {}
                "on" => {
                    let filter = self.until(given, b',');
                    let filter = self.defined(self.code[filter].trim(), body)?;
                    let named = pattern(r"\bMethodFilter::([A-Z]+)\b")?;
                    let named = named.captures_iter(&self.code[filter]);
                    methods.extend(named.map(|found| found[1].to_owned()));
                }
                helper if first => {
                    let made = self.defined(helper, body)?;
                    let method = pattern(&format!(r"(?:^|[^.\w])({METHODS})\s*\("))?;
                    let method = method.captures(&self.code[made]);
                    let method = method.ok_or_else(|| format!("{helper} names no method"))?;
                    methods.insert(method[1].to_uppercase());
                }
                other => return Err(format!("unknown call .{other}() on a route")),
            }
        }
        match methods.is_empty() {
            true => Err("a route without a method".into()),
            false => Ok(methods),
        }
    }
}

fn pattern(text: &str) -> Result<Regex, String> {
    Regex::new(text).map_err(|e| e.to_string())
}

/// Every Rust file below `dir`, by its path from the crate's source folder.
fn sources(dir: &Path, below: &str, all: &mut BTreeMap<String, Source>) -> Result<(), String> {
    let unread = |e: std::io::Error| format!("{}: {e}", dir.display());
    for entry in std::fs::read_dir(dir).map_err(unread)? {
        let entry = entry.map_err(unread)?;
        let (path, name) = (entry.path(), entry.file_name());
        let name = format!("{below}{}", name.to_string_lossy());
        if path.is_dir() {
            sources(&path, &format!("{name}/"), all)?;
        } else if name.ends_with(".rs") {
            all.insert(name, Source::new(support::text(&path)?));
        }
    }
    Ok(())
}

/// `routing/portal.rs` is `routing::portal`, `dispatch/mod.rs` is `dispatch`.
fn module(path: &str) -> String {
    let path = path.trim_end_matches(".rs").trim_end_matches("/mod");
    path.replace('/', "::")
}

/// `METHOD PATH -> MODULE` of every route the server's `ROUTERS` bring in, themselves or by merging another router.
/// Its own description and that one's viewer pages have no module and are left out.
fn routes(all: &BTreeMap<String, Source>) -> Result<BTreeSet<String>, String> {
    let server = all
        .get(SERVER)
        .ok_or_else(|| format!("{CRATE}/{SERVER} is missing"))?;
    let router = pattern(r"\bpub\s+fn\s+router\s*\(\s*\)[^{;]*\{")?;
    let mut bodies = BTreeMap::new();
    for (path, source) in all {
        if let Some(found) = router.find(&source.code) {
            bodies.insert(module(path), (source, source.inside(found.end() - 1)?));
        }
    }
    let named = pattern(r"\b(\w+)::router\b")?;
    let named = |code: &str| -> Vec<String> {
        let found = named.captures_iter(code);
        found.map(|found| found[1].to_owned()).collect()
    };
    let list = server
        .defined("ROUTERS", &(0..0))
        .map_err(|e| format!("{CRATE}/{SERVER}: {e}"))?;
    let mut waiting = named(&server.code[list]);
    if waiting.is_empty() {
        return Err(format!("{CRATE}/{SERVER}: ROUTERS names no router"));
    }
    let (mut seen, mut routes) = (BTreeSet::new(), BTreeSet::new());
    let route = pattern(r"\.\s*route\s*\(")?;
    while let Some(name) = waiting.pop() {
        // A module may hand on the router of a file below it.
        let last = |at: &&String| at.rsplit("::").next() == Some(name.as_str());
        let within = |at: &&String| at.split("::").any(|part| part == name);
        let own: Vec<_> = bodies.keys().filter(last).collect();
        let own = match own[..] {
            [] => bodies.keys().filter(within).collect(),
            _ => own,
        };
        let [module] = own[..] else {
            return Err(format!("{name}::router is found {} times", own.len()));
        };
        if !seen.insert(module) {
            continue;
        }
        let (source, body) = &bodies[module];
        waiting.extend(named(&source.code[body.clone()]));
        for found in route.find_iter(&source.code[body.clone()]) {
            let given = source.inside(body.start + found.end() - 1)?;
            let path = source.until(given.clone(), b',');
            let mut answer = path.end + 1..given.end;
            // The comma a wrapped call ends with.
            if source.code[answer.clone()].trim_end().ends_with(',') {
                let kept = source.code[answer.clone()].trim_end().len() - 1;
                answer.end = answer.start + kept;
            }
            let of = |e| format!("{module}: {e}");
            let path = source.path(path, body).map_err(of)?;
            for method in source.methods(answer, body).map_err(of)? {
                routes.insert(format!("{method} {path} -> {module}"));
            }
        }
    }
    Ok(routes)
}

fn record(routes: &BTreeSet<String>) -> String {
    let record = json!({
        "object": "mios.agent_pipe.routes",
        "count": routes.len(),
        "routes": routes,
    });
    format!("{record:#}\n")
}

/// What the committed record lacks or has too much.
fn differences(routes: &BTreeSet<String>, committed: &str) -> Vec<String> {
    let old: Option<Value> = serde_json::from_str(committed).ok();
    let Some(old) = old.as_ref().and_then(|old| old["routes"].as_array()) else {
        return vec![format!("{RECORD} lists no routes")];
    };
    let old: BTreeSet<String> = old
        .iter()
        .map(|route| route.as_str().unwrap_or_default().to_owned())
        .collect();
    let added = routes.difference(&old);
    let mut found: Vec<String> = added
        .map(|route| format!("routes: ADDED '{route}'"))
        .collect();
    let gone = old.difference(routes);
    found.extend(gone.map(|route| {
        format!("routes: REMOVED '{route}' (in the record, gone from the Rust server)")
    }));
    if found.is_empty() && committed != record(routes) {
        found.push(format!("{RECORD} is not written as the generator does"));
    }
    found
}

/// Record every route agent-pipe serves, or compare the record with the source.
#[derive(Parser)]
#[command(
    name = "server-routes",
    infer_long_args = true,
    args_override_self = true
)]
struct Args {
    #[arg(long)]
    root: Option<PathBuf>,
    /// Compare the committed record without writing it
    #[arg(long)]
    check: bool,
}

fn run(root: &Path, check: bool) -> Result<Vec<String>, String> {
    let mut all = BTreeMap::new();
    sources(&root.join(CRATE), "", &mut all)?;
    let routes = routes(&all)?;
    let path = root.join(RECORD);
    if check {
        return Ok(differences(&routes, &support::text(&path)?));
    }
    let text = record(&routes);
    if !support::current(&path, text.as_bytes()) {
        crate::greeter::write_atomic(&path, &text)?;
    }
    Ok(Vec::new())
}

fn server_routes(args: &[String]) -> i32 {
    let args = args.iter().map(String::as_str);
    let args = Args::parse_from([TOOLS[0].0].into_iter().chain(args));
    match run(&args.root.unwrap_or_else(support::root), args.check) {
        Ok(found) if found.is_empty() => return 0,
        Ok(found) => found.iter().for_each(|line| eprintln!("    {line}")),
        Err(why) => eprintln!("    the served routes are unknown: {why}"),
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = r##"// pub fn router() { .route("/comment", get(a)) }
use x;
const PATH: &str = "/named";
pub fn router() -> axum::Router<Arc<App>> {
    let all = [MethodFilter::POST, MethodFilter::HEAD].into_iter().fold(MethodFilter::GET, MethodFilter::or);
    let file = |name: &'static str| {
        get(move |app| read(app, name, ')', '\'', r#"get("}")"#))
    };
    /* .route("/old", get(a)) */
    Router::new()
        .route(PATH, get(a).put(b))
        .route(
            "/a/{id}", // a note, with a comma
            post(|| async { ")" }).layer(Limit::disable()),
        )
        .route("/file", file("x, y"))
        .route("/some/{*path}", on(all, |request| run(request)))
        .route("/ws", axum::routing::any(socket))
        .merge(two::router())
}
#[cfg(test)]
mod tests { fn t() { Router::new().route("/test", get(a)); } }
"##;
    const TWO: &str = "pub fn router() -> R {\n    Router::new().route(\"/two\", options(a))\n}\n";
    const RUN: &str =
        "const ROUTERS: [(&str, Routes); 2] = [(\"docs\", docs), (\"one\", one::router)];\n";

    fn all(files: &[(&str, &str)]) -> BTreeMap<String, Source> {
        let file = |(path, text): &(&str, &str)| (path.to_string(), Source::new(text.to_string()));
        files.iter().map(file).collect()
    }

    #[test]
    fn mounted_routes_are_listed_with_their_methods() {
        // `one` hands on the router of a file below it; nothing mounts the third.
        let files = [
            (SERVER, RUN),
            ("one/inner.rs", ONE),
            ("deep/two.rs", TWO),
            ("three.rs", TWO),
        ];
        let found = routes(&all(&files)).unwrap();
        let found: Vec<&str> = found.iter().map(String::as_str).collect();
        assert_eq!(
            found,
            [
                "ANY /ws -> one::inner",
                "GET /file -> one::inner",
                "GET /named -> one::inner",
                "GET /some/{*path} -> one::inner",
                "HEAD /some/{*path} -> one::inner",
                "OPTIONS /two -> deep::two",
                "POST /a/{id} -> one::inner",
                "POST /some/{*path} -> one::inner",
                "PUT /named -> one::inner",
            ]
        );
    }

    #[test]
    fn what_cannot_be_read_is_an_error() {
        let one = |from: &str, to: &str| ONE.replace(from, to);
        for (server, one, why) in [
            ("", ONE.into(), "ROUTERS is not defined"),
            (
                "const ROUTERS: [u8; 0] = [];",
                ONE.into(),
                "ROUTERS names no router",
            ),
            (RUN, String::new(), "one::router is found 0 times"),
            (RUN, one("two::", "six::"), "six::router is found 0 times"),
            (
                RUN,
                one("(PATH,", "(ROOT,"),
                "one::inner: ROOT is not defined",
            ),
            (RUN, one("\"/named\"", "join()"), "PATH is no plain path"),
            (RUN, one("file(\"x", "page(\"x"), "page is not defined"),
            (RUN, one(".put(b)", ".trace(b)"), "unknown call .trace()"),
            (
                RUN,
                one("get(a).put(b)", "handler"),
                "no method in \"handler\"",
            ),
        ] {
            let files = [(SERVER, server), ("one/inner.rs", &one), ("two.rs", TWO)];
            let error = routes(&all(&files)).unwrap_err();
            assert!(error.contains(why), "{error} lacks {why}");
        }
        assert!(routes(&all(&[])).unwrap_err().contains("is missing"));
    }

    #[test]
    fn the_record_differs_by_route_or_by_writing() {
        let routes = BTreeSet::from(["GET /a -> one".to_owned(), "GET /b -> one".to_owned()]);
        let written = record(&routes);
        assert_eq!(differences(&routes, &written), [""; 0]);
        let changed = written.replace("/a", "/c");
        assert_eq!(
            differences(&routes, &changed),
            [
                "routes: ADDED 'GET /a -> one'",
                "routes: REMOVED 'GET /c -> one' (in the record, gone from the Rust server)",
            ]
        );
        for (text, why) in [
            (written.trim_end(), "is not written as the generator does"),
            ("{}", "lists no routes"),
            ("not JSON", "lists no routes"),
        ] {
            let found = differences(&routes, text);
            assert!(found[0].ends_with(why), "{found:?}");
        }
    }
}
