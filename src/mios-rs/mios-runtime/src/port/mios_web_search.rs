// AI-hint: The web_search verb: queries the local SearXNG, optionally expanding one query into several concurrent ones merged by reciprocal rank fusion, and prints JSON.
// AI-related: usr/libexec/mios/mios-web-search, usr/lib/mios/agent-pipe/mios_pipe/routing/web_research.py
use crate::support::{at, http, quiet_pipe, Json, Outcome};
use chrono::Datelike;
use mios_resolver::layers;
use regex::Regex;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-web-search", main)];

const HELP: &str = "\
usage: mios-web-search [-n LIMIT] [--fanout N] [--max-workers N] [--timeout SECONDS] [--json]
                       [--news | --category NAME] [--time-range day|week|month|year] query...

--fanout expands the query into N concurrent sub-queries (1 = single); --news searches dated stories;
--time-range recency-filters a general search. Output is always JSON.";

const OPTIONS: [&str; 9] = [
    "--help",
    "--limit",
    "--fanout",
    "--max-workers",
    "--json",
    "--timeout",
    "--news",
    "--category",
    "--time-range",
];

struct Args {
    query: String,
    limit: usize,
    fanout: i64,
    workers: i64,
    timeout: f64,
    category: String,
    time_range: String,
}

fn env_int(name: &str, default: i64) -> Outcome<i64> {
    match std::env::var(name) {
        Ok(text) => Ok(text
            .trim()
            .parse()
            .map_err(|_| format!("{name}: invalid integer {text:?}"))?),
        Err(_) => Ok(default),
    }
}

/// The option `arg` names and its attached value, or None when argparse would read `arg` as query text:
/// a lone dash, a negative number, or dashed text with a space that names no option.
fn option(arg: &str) -> Result<Option<(&'static str, Option<&str>)>, String> {
    if !arg.starts_with('-') || arg == "-" {
        return Ok(None);
    }
    if !arg.starts_with("--") {
        if let Some(value) = arg.strip_prefix("-n") {
            let value = value.strip_prefix('=').unwrap_or(value);
            return Ok(Some(("--limit", Some(value).filter(|v| !v.is_empty()))));
        }
        if arg.starts_with("-h") {
            return Ok(Some(("--help", None)));
        }
    } else {
        let (name, value) = arg
            .split_once('=')
            .map_or((arg, None), |(name, value)| (name, Some(value)));
        let named: Vec<_> = OPTIONS.iter().filter(|o| o.starts_with(name)).collect();
        match named[..] {
            [one] => return Ok(Some((one, value))),
            [] => {}
            _ => return Err(format!("ambiguous option: {arg}")),
        }
    }
    let number = arg[1..].starts_with(|c: char| c.is_ascii_digit() || c == '.')
        && arg.parse::<f64>().is_ok();
    if number || arg.contains(' ') {
        return Ok(None);
    }
    Err(format!("unrecognized arguments: {arg}"))
}

/// None asks for the help text.
fn parse_args(args: &[String], fanout: i64, workers: i64) -> Result<Option<Args>, String> {
    let mut out = Args {
        query: String::new(),
        limit: 5,
        fanout,
        workers,
        timeout: 12.0,
        category: String::new(),
        time_range: String::new(),
    };
    let (mut words, mut news, mut closed) = (Vec::new(), false, false);
    let mut rest = args.iter().map(String::as_str);
    while let Some(arg) = rest.next() {
        let named = if arg == "--" { None } else { option(arg)? };
        let Some((name, value)) = named else {
            // The query is one run of words: text after a later option is not part of it.
            if closed {
                return Err(format!("unrecognized arguments: {arg}"));
            }
            if arg == "--" {
                words.extend(rest.by_ref());
            } else {
                words.push(arg);
            }
            continue;
        };
        closed = !words.is_empty();
        if matches!(name, "--help" | "--json" | "--news") {
            if value.is_some() {
                return Err(format!("argument {name}: ignored explicit argument"));
            }
            if name == "--help" {
                return Ok(None);
            }
            news |= name == "--news";
            continue;
        }
        let value = match value {
            Some(value) => value,
            None => rest
                .next()
                .filter(|v| *v != "--" && matches!(option(v), Ok(None)))
                .ok_or_else(|| format!("argument {name}: expected one argument"))?,
        };
        let invalid = || format!("argument {name}: invalid value: {value:?}");
        let int = || value.trim().parse::<i64>().map_err(|_| invalid());
        match name {
            "--limit" => out.limit = int()?.max(1) as usize,
            "--fanout" => out.fanout = int()?,
            "--max-workers" => out.workers = int()?,
            "--timeout" => out.timeout = value.trim().parse().map_err(|_| invalid())?,
            "--category" => out.category = value.into(),
            _ if ["", "day", "week", "month", "year"].contains(&value) => {
                out.time_range = value.into()
            }
            _ => return Err(invalid()),
        }
    }
    if words.is_empty() {
        return Err("the following arguments are required: query".into());
    }
    if news {
        out.category = "news".into();
    }
    out.query = words.join(" ").trim().into();
    Ok(Some(out))
}

/// The layers folded in order. One this account may not read is left out, as the verb needs no secret, and so is one
/// that does not parse, named on stderr: a broken overlay must not stop a search.
fn merge(paths: &[PathBuf]) -> Outcome<toml::Value> {
    let (mut merged, _) = layers::merge_readable_layer_files(paths).or_else(|_| {
        let usable = |path: &&PathBuf| match layers::merge_readable_layer_files(&[path]) {
            Ok(_) => true,
            Err(error) => {
                eprintln!("mios-web-search: skipped layer: {error}");
                false
            }
        };
        layers::merge_readable_layer_files(&paths.iter().filter(usable).collect::<Vec<_>>())
    })?;
    mios_resolver::db_overlay::maybe_apply_db_overlay(&mut merged, false);
    mios_resolver::ports::derive_ports(&mut merged);
    Ok(merged)
}

/// The merged mios.toml and every MIOS_* value it renders, process inputs applied.
struct Ssot {
    merged: toml::Value,
    exports: BTreeMap<String, String>,
}

impl Ssot {
    fn load() -> Outcome<Ssot> {
        let mut merged = merge(&layers::resolve_layer_paths(None))?;
        mios_resolver::names::overlay_inputs(&mut merged, |key| std::env::var(key).ok())?;
        let offset = mios_resolver::stack_offset_of(&merged);
        let mut exports = mios_resolver::emit::build_exports_map(&merged, offset);
        mios_resolver::emit::resolve_cross_references(&mut exports);
        Ok(Ssot { merged, exports })
    }

    fn require(&self, name: &str) -> Outcome<&str> {
        match self.exports.get(name) {
            Some(value) if !value.is_empty() && !value.contains("${") => Ok(value),
            _ => Err(format!("{name} does not resolve from the layered mios.toml SSOT").into()),
        }
    }

    fn stopwords(&self) -> HashSet<String> {
        let csv = std::env::var("MIOS_WEB_ANCHOR_STOPWORDS").unwrap_or_default();
        let listed = clean(csv.split(','));
        if !listed.is_empty() {
            return listed;
        }
        let list = at(&self.merged, "search.anchor_stopwords").and_then(toml::Value::as_array);
        clean(list.into_iter().flatten().filter_map(toml::Value::as_str))
    }
}

fn clean<'a>(words: impl Iterator<Item = &'a str>) -> HashSet<String> {
    let words = words.map(str::trim).filter(|word| !word.is_empty());
    words.map(str::to_owned).collect()
}

fn rows<'a>(from: &'a Json, key: &str) -> &'a [Json] {
    match from.get(key) {
        Some(Json::List(rows)) => rows,
        _ => &[],
    }
}

fn text<'a>(row: &'a Json, key: &str) -> &'a str {
    row.get(key).and_then(Json::as_str).unwrap_or_default()
}

fn dict(pairs: Vec<(&str, Json)>) -> Json {
    Json::Dict(pairs.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

fn string(value: &str) -> Json {
    Json::Str(value.into())
}

fn excerpt(row: &Json) -> Json {
    Json::Str(text(row, "content").chars().take(500).collect())
}

/// An absolute http(s) URL with a host and no blank or control character.
fn fetchable(url: &str) -> bool {
    if url.chars().any(|c| c.is_whitespace() || c < ' ') {
        return false;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !["http", "https"].contains(&scheme.to_ascii_lowercase().as_str()) {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    match host.strip_prefix('[') {
        Some(inner) => inner
            .split_once(']')
            .is_some_and(|(ip, _)| ip.parse::<std::net::Ipv6Addr>().is_ok()),
        None => !host.contains(['[', ']']) && !host.starts_with(':') && !host.is_empty(),
    }
}

fn matches(pattern: &str, query: &str) -> bool {
    Regex::new(pattern).is_ok_and(|re| re.is_match(query))
}

/// A general query that asks for the latest and names no past year is filtered to the last year,
/// so old listicles do not crowd out current pages.
fn recency(query: &str, category: &str, time_range: &str) -> String {
    let cue = r"(?i)\b(?:latest|newest|recent|current|today(?:'s)?|this\s+year|breaking)\b";
    if !time_range.is_empty() || !category.trim().is_empty() || !matches(cue, query) {
        return time_range.into();
    }
    let year = chrono::Local::now().year();
    let past = Regex::new(r"\b(?:19|20)[0-9]{2}\b").is_ok_and(|re| {
        re.find_iter(query)
            .any(|m| m.as_str().parse::<i32>().is_ok_and(|named| named < year))
    });
    if past { "" } else { "year" }.into()
}

fn quote_plus(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b' ' => out.push('+'),
            b if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) => out.push(b as char),
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn fetch(
    method: &str,
    url: &str,
    header: (&str, &str),
    body: Option<&str>,
    seconds: f64,
) -> Outcome<Json> {
    let limit = Duration::try_from_secs_f64(seconds)?;
    let (status, reply) = if url.starts_with("https://") {
        let reply = http(method, url, &[header], body.map(str::as_bytes), limit)?;
        (reply.status, reply.body)
    } else {
        // support::http would send this host-local request to the proxy named by HTTPS_PROXY or ALL_PROXY.
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(limit))
            .http_status_as_error(false)
            .build()
            .into();
        let request = ureq::http::Request::builder().method(method).uri(url);
        let request = request.header(header.0, header.1);
        let mut reply = match body {
            Some(body) => agent.run(request.body(body)?)?,
            None => agent.run(request.body(())?)?,
        };
        let bytes = reply.body_mut().with_config().limit(64 << 20);
        let bytes = bytes.read_to_vec()?;
        (reply.status().as_u16(), bytes)
    };
    if !(200..300).contains(&status) {
        return Err(format!("HTTP Error {status}").into());
    }
    match Json::parse(&String::from_utf8_lossy(&reply))? {
        found @ Json::Dict(_) => Ok(found),
        _ => Err("the reply is not a JSON object".into()),
    }
}

#[derive(Default)]
struct Found {
    results: Vec<Json>,
    answers: Vec<Json>,
    infoboxes: Vec<Json>,
}

fn search(base: &str, query: &str, args: &Args) -> Outcome<Found> {
    let mut url = format!("{base}/search?q={}&format=json", quote_plus(query));
    let range = recency(query, &args.category, &args.time_range);
    for (key, value) in [("categories", &args.category), ("time_range", &range)] {
        if !value.is_empty() {
            url.push_str(&format!("&{key}={}", quote_plus(value)));
        }
    }
    let agent = ("User-Agent", "mios-web-search/2 (+local SearXNG)");
    let data = fetch("GET", &url, agent, None, args.timeout)?;
    let mut seen = HashSet::new();
    let mut results = Vec::new();
    for row in rows(&data, "results") {
        let url = text(row, "url").trim();
        if fetchable(url) && seen.insert(url.trim_end_matches('/')) {
            results.push(dict(vec![
                ("title", row.get("title").cloned().unwrap_or(string(""))),
                ("url", string(url)),
                ("content", excerpt(row)),
                ("publishedDate", string(text(row, "publishedDate"))),
            ]));
        }
    }
    let boxes = rows(&data, "infoboxes").iter().take(2).map(|row| {
        let title = row.get("infobox").cloned().unwrap_or(string(""));
        dict(vec![("title", title), ("content", excerpt(row))])
    });
    Ok(Found {
        results,
        answers: rows(&data, "answers").to_vec(),
        infoboxes: boxes.collect(),
    })
}

/// Words in any script; each CJK character counts as one.
fn words(text: &str) -> Vec<&str> {
    const CJK: &str = r"\x{3040}-\x{30ff}\x{3100}-\x{312f}\x{3400}-\x{4dbf}\x{4e00}-\x{9fff}\x{f900}-\x{faff}\x{ac00}-\x{d7a3}";
    Regex::new(&format!(r"[{CJK}]|[[\p{{L}}\p{{N}}]--[{CJK}]]+"))
        .map(|re| re.find_iter(text).map(|m| m.as_str()).collect())
        .unwrap_or_default()
}

/// The words that tie a sub-query to the request: no stopwords, bare numbers or short Latin words, plural folded.
fn anchors(text: &str, stopwords: &HashSet<String>) -> HashSet<String> {
    let mut out = HashSet::new();
    for word in words(text) {
        let mut word = word.to_lowercase();
        if word.chars().all(char::is_numeric)
            || (word.is_ascii() && word.len() < 3)
            || stopwords.contains(&word)
        {
            continue;
        }
        if word.chars().count() >= 5 && word.ends_with('s') {
            word.pop();
        }
        out.insert(word);
    }
    out
}

fn ask_expansions(ssot: &Ssot, query: &str, args: &Args) -> Outcome<Vec<String>> {
    let env = |name| std::env::var(name).ok();
    let model = env("MIOS_WEB_EXPAND_MODEL").or_else(|| env("MIOS_DAEMON_MODEL"));
    let model = model.map_or_else(|| ssot.require("MIOS_AI_MODEL").map(str::to_owned), Ok)?;
    let endpoint = env("MIOS_WEB_EXPAND_ENDPOINT").or_else(|| env("MIOS_DAEMON_ENDPOINT"));
    let endpoint = match endpoint {
        Some(endpoint) => endpoint,
        None => format!(
            "http://localhost:{}/v1",
            ssot.require("MIOS_PORTS_LLM_LIGHT")?
        ),
    };
    let endpoint = endpoint.trim_end_matches('/');
    let base = endpoint.strip_suffix("/v1").unwrap_or(endpoint);
    let year = chrono::Local::now().year();
    // A bare year pulls encyclopedia year pages when the engine already filters by date.
    let clause = if args.time_range.is_empty() && args.category.trim().is_empty() {
        format!(
            "For ANYTHING time-sensitive (trending, latest, current, 'this year', best-of), \
             anchor the query to {year} (or 'latest') -- NEVER a past year."
        )
    } else {
        "The search engine ALREADY filters by recency, so for time-sensitive facets use \
         'latest'/'today' or a concrete event/topic term -- do NOT append a bare year (it \
         pulls encyclopedia year-overview pages)."
            .into()
    };
    let system = format!(
        "The current year is {year}. You expand a user's question into DIVERSE web-search \
         queries for parallel retrieval. Each query must target a DIFFERENT facet, angle, \
         sub-topic, or named entity of the request -- NOT a synonym or rewording of the others. \
         For a broad request, split it into specific sub-topics that surface concrete \
         stories/facts (e.g. distinct regions, sectors, or events), not generic homepages. \
         {clause} Each is a SHORT keyword query, not a question. Output JSON only: \
         {{\"queries\":[\"...\",\"...\"]}}."
    );
    let user = format!(
        "Make {} alternative search queries for: {query}",
        args.fanout - 1
    );
    let payload = serde_json::json!({
        "model": model,
        "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
        "stream": false, "max_tokens": 512, "temperature": 0.0,
        "chat_template_kwargs": {"enable_thinking": false},
        "response_format": {"type": "json_object"},
    });
    let reply = fetch(
        "POST",
        &format!("{base}/v1/chat/completions"),
        ("Content-Type", "application/json"),
        Some(&payload.to_string()),
        args.timeout.min(6.0),
    )
    .map_err(|error| format!("via {model} @ {base} ({error})"))?;
    let choice = rows(&reply, "choices").first();
    let content = choice
        .and_then(|c| c.get("message"))
        .map_or("", |m| text(m, "content"));
    let content = if content.is_empty() { "{}" } else { content };
    let found = Json::parse(content)?;
    let found = rows(&found, "queries").iter().filter_map(Json::as_str);
    Ok(found
        .map(|q| q.trim().to_owned())
        .filter(|q| !q.is_empty())
        .collect())
}

/// Keep the sub-queries that say something and stay on the request, at most `k` with the original first.
/// A long, instruction-like request is itself a poor query, so it gives way to its reformulations.
fn screen(
    query: &str,
    extra: Vec<String>,
    k: usize,
    stopwords: &HashSet<String>,
) -> Outcome<Vec<String>> {
    let min_words = env_int("MIOS_WEB_EXPAND_MIN_WORDS", 2)?;
    let min_chars = env_int("MIOS_WEB_EXPAND_MIN_CHARS", 6)?;
    let long = words(query).len() as i64 > env_int("MIOS_WEB_REFORMULATE_WORDS", 7)?;
    let anchor = anchors(query, stopwords);
    let mut out = Vec::new();
    if !long || extra.is_empty() {
        out.push(query.to_owned());
    }
    for q in extra {
        let (tokens, chars) = (words(&q).len() as i64, q.chars().count() as i64);
        if tokens < min_words || chars < min_chars {
            eprintln!("mios-web-search: dropped degenerate expansion {q:?} ({tokens} tok / {chars} chars)");
            continue;
        }
        if anchor.len() >= 2 && anchors(&q, stopwords).is_disjoint(&anchor) {
            eprintln!("mios-web-search: dropped off-anchor expansion {q:?}");
            continue;
        }
        if q.to_lowercase() != query.to_lowercase() && !out.contains(&q) {
            out.push(q);
        }
        if out.len() >= k {
            break;
        }
    }
    if out.is_empty() {
        out.push(query.to_owned());
    }
    Ok(out)
}

/// Reciprocal rank fusion of every sub-query's results, one row per URL.
fn fuse(found: Vec<Found>, limit: usize, rrf_k: i64) -> Found {
    let mut ranked: Vec<(f64, Json)> = Vec::new();
    let (mut place, mut seen) = (HashMap::new(), HashSet::new());
    let mut out = Found::default();
    for one in found {
        for (index, row) in one.results.into_iter().enumerate() {
            let at = *place
                .entry(text(&row, "url").to_owned())
                .or_insert(ranked.len());
            if at == ranked.len() {
                ranked.push((0.0, row));
            }
            ranked[at].0 += 1.0 / (rrf_k + index as i64 + 1) as f64;
        }
        out.answers.extend(one.answers.into_iter().filter(|answer| {
            let key = answer.as_str().map(str::to_owned);
            seen.insert(key.unwrap_or_else(|| answer.dumps(true, true)))
        }));
        out.infoboxes.extend(one.infoboxes);
    }
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
    out.results = ranked.into_iter().take(limit).map(|row| row.1).collect();
    out.infoboxes.truncate(2);
    out
}

fn fan_out(ssot: &Ssot, base: &str, args: &Args) -> Outcome<(Vec<String>, Found)> {
    let rrf_k = env_int("MIOS_WEB_RRF_K", 60)?;
    // A cold or busy model never blocks the search.
    let extra = ask_expansions(ssot, &args.query, args).unwrap_or_else(|error| {
        eprintln!("mios-web-search: query expansion failed: {error}; using single query");
        Vec::new()
    });
    let queries = screen(&args.query, extra, args.fanout as usize, &ssot.stopwords())?;
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(query) = queries.get(index) else {
                return done;
            };
            if let Ok(found) = search(base, query, args) {
                done.push((index, found));
            }
        }
    };
    let workers = args.workers.clamp(1, queries.len() as i64);
    let mut found = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..workers).map(|_| scope.spawn(work)).collect();
        let done = threads.into_iter().filter_map(|thread| thread.join().ok());
        done.flatten().collect::<Vec<_>>()
    });
    found.sort_by_key(|one| one.0);
    let found = found.into_iter().map(|one| one.1).collect();
    Ok((queries, fuse(found, args.limit, rrf_k)))
}

fn answer(args: &Args) -> Outcome<(bool, Json)> {
    let ssot = Ssot::load()?;
    let base = ssot.require("MIOS_URLS_SEARXNG")?.trim_end_matches('/');
    let mut out = vec![("query", string(&args.query))];
    let found = if args.fanout > 1 {
        let (queries, found) = fan_out(&ssot, base, args)?;
        let queries = queries.into_iter().map(Json::Str).collect();
        out.push(("queries", Json::List(queries)));
        found
    } else {
        let mut found = search(base, &args.query, args)?;
        found.results.truncate(args.limit);
        found
    };
    let success = ![&found.results, &found.answers, &found.infoboxes]
        .iter()
        .all(|rows| rows.is_empty());
    out.insert(0, ("success", Json::Bool(success)));
    out.extend([
        ("count", Json::Int(found.results.len() as i64)),
        ("answers", Json::List(found.answers)),
        ("infoboxes", Json::List(found.infoboxes)),
        ("results", Json::List(found.results)),
    ]);
    Ok((success, dict(out)))
}

fn main(argv: &[String]) -> i32 {
    quiet_pipe();
    let defaults = env_int("MIOS_WEB_FANOUT", 1)
        .and_then(|fanout| Ok((fanout, env_int("MIOS_WEB_FANOUT_WORKERS", 4)?)));
    let (fanout, workers) = match defaults {
        Ok(pair) => pair,
        Err(error) => {
            eprintln!("mios-web-search: {error}");
            return 1;
        }
    };
    let args = match parse_args(argv, fanout, workers) {
        Ok(Some(args)) => args,
        Ok(None) => {
            println!("{HELP}");
            return 0;
        }
        Err(error) => {
            eprintln!("mios-web-search: error: {error}\nsee mios-web-search --help");
            return 2;
        }
    };
    let failed = |mut head: Vec<_>, error: String| {
        head.insert(0, ("success", Json::Bool(false)));
        head.extend([("error", Json::Str(error)), ("results", Json::List(vec![]))]);
        dict(head)
    };
    let (code, out) = if args.query.is_empty() {
        (64, failed(vec![], "empty query".into()))
    } else {
        match answer(&args) {
            Ok((success, out)) => (i32::from(!success), out),
            Err(error) => {
                let error = format!("web search unavailable: {error}");
                (1, failed(vec![("query", string(&args.query))], error))
            }
        }
    };
    println!("{}", out.dumps(false, false));
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &[&str]) -> Result<Option<Args>, String> {
        let line: Vec<_> = line.iter().map(|a| a.to_string()).collect();
        parse_args(&line, 1, 4)
    }

    #[test]
    fn model_written_queries_parse_as_argparse_reads_them() {
        for (line, query) in [
            (&["-n", "3", "-5 deg"][..], "-5 deg"),
            (&["-n3", "-5", "a"], "-5 a"),
            (&["--news today"], "--news today"),
            (&["--news", "--", "-foo", "-n"], "-foo -n"),
        ] {
            assert_eq!(args(line).unwrap().unwrap().query, query);
        }
        let short = args(&["--fan=2", "--max", "7", "-n0", "--news", "a"]);
        let short = short.unwrap().unwrap();
        assert_eq!((short.fanout, short.workers, short.limit), (2, 7, 1));
        assert_eq!(short.category, "news");
        for line in [
            &["a", "-n", "3", "b"][..],
            &["--time", "1", "a"],
            &["--bogus", "a"],
            &["--time-range", "decade", "a"],
            &["--limit", "--news", "a"],
            &["--news"],
        ] {
            assert!(args(line).is_err(), "{line:?}");
        }
    }

    #[test]
    fn expansions_are_screened_and_long_requests_give_way() {
        let stop = clean("the,best,find,please".split(','));
        let extra = |list: &[&str]| list.iter().map(|q| q.to_string()).collect();
        let offered = [
            "solar panel prices Ontario",
            "x",
            "banana bread recipe",
            "SOLAR PANELS COST",
            "太陽 solar panel",
        ];
        assert_eq!(
            screen("solar panels cost", extra(&offered), 9, &stop).unwrap(),
            [
                "solar panels cost",
                "solar panel prices Ontario",
                "太陽 solar panel"
            ]
        );
        let long = "please find the best solar panels cost in ontario";
        assert_eq!(
            screen(long, extra(&offered), 2, &stop).unwrap(),
            ["solar panel prices Ontario", "SOLAR PANELS COST"]
        );
        assert_eq!(screen(long, extra(&["x"]), 2, &stop).unwrap(), [long]);
        assert_eq!(words("太陽 a_b é1"), ["太", "陽", "a", "b", "é1"]);
    }

    #[test]
    fn only_undated_general_queries_are_limited_to_the_last_year() {
        assert_eq!(recency("latest news", "", ""), "year");
        assert_eq!(recency("latest 2019 car", "", ""), "");
        assert_eq!(recency("latest", "news", ""), "");
        assert_eq!(recency("currently", "", ""), "");
        assert_eq!(recency("latest", "", "day"), "day");
    }

    #[test]
    fn a_reply_is_filtered_deduplicated_and_fused() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let worker = std::thread::spawn(move || {
            let first = server.recv().unwrap();
            let asked = first.url().to_owned();
            let body = r#"{"results": [{"title": "é", "url": "https://a.org/x/", "content": "c", "publishedDate": null},
                {"url": "https://a.org/x"}, {"url": "http:///x"}, {"url": "javascript:alert(1)"}, {"url": "http://[broken"},
                {"url": "http://sp ace/"}, {"title": null, "url": "http://u@[::1]:8/z", "content": null}],
                "answers": [{"b": 1, "a": "é"}, "plain"], "infoboxes": [{"infobox": "I", "content": "z"}]}"#;
            first
                .respond(tiny_http::Response::from_string(body))
                .unwrap();
            let failing = tiny_http::Response::from_string("no").with_status_code(500);
            server.recv().unwrap().respond(failing).unwrap();
            asked
        });
        let asked = args(&["--news", "é+/~ b"]).unwrap().unwrap();
        let found = search(&base, &asked.query, &asked).unwrap();
        let error = search(&base, "q", &asked).err().unwrap();
        assert_eq!(error.to_string(), "HTTP Error 500");
        assert_eq!(
            worker.join().unwrap(),
            "/search?q=%C3%A9%2B%2F~+b&format=json&categories=news"
        );
        // As the Python printed them.
        assert_eq!(
            Json::List(found.results.clone()).dumps(false, false),
            r#"[{"title": "é", "url": "https://a.org/x/", "content": "c", "publishedDate": ""}, {"title": null, "url": "http://u@[::1]:8/z", "content": "", "publishedDate": ""}]"#
        );
        let other = Found {
            results: vec![found.results[1].clone()],
            answers: found.answers.clone(),
            ..Found::default()
        };
        let fused = fuse(vec![found, other], 1, 60);
        assert_eq!(text(&fused.results[0], "url"), "http://u@[::1]:8/z");
        assert_eq!((fused.results.len(), fused.answers.len()), (1, 2));
    }

    #[test]
    fn a_broken_layer_is_skipped_and_the_others_still_merge() {
        let dir = tempfile::tempdir().unwrap();
        let layer = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, body).unwrap();
            path
        };
        let paths = [
            layer("vendor", "[search]\nanchor_stopwords = [\"a\"]"),
            layer("host", "bad = = toml"),
            layer("user", "[urls]\nsearxng = \"http://x\""),
        ];
        let merged = merge(&paths).unwrap();
        assert!(at(&merged, "search.anchor_stopwords").is_some());
        assert_eq!(
            at(&merged, "urls.searxng").unwrap().as_str(),
            Some("http://x")
        );
    }
}
