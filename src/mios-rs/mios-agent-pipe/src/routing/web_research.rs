// AI-hint: Live web research for a turn: searches, reads and ranks pages into grounding text, and collects the sources each turn cites.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/web_research.py
use std::{
    collections::{HashMap, HashSet},
    net::Ipv6Addr,
    process::Stdio,
    sync::{
        atomic::{AtomicI64, Ordering::Relaxed},
        Arc, LazyLock, Mutex, MutexGuard, PoisonError,
    },
    time::Duration,
};

use futures_util::future::{join_all, BoxFuture};
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::{
    access::firewall::note_untrusted,
    app::{App, Part},
    context::grounding::{current_date_str, current_year, get_client_env, temporal_reference},
    ctx, http, info,
    kernel::{
        config::{env_set, env_str, toml_section},
        httpclient,
    },
    lifecycle::verity::{news_research_evidence, Fetched, NewsRetrieval, NewsSearch},
    py,
    routing::{jsonsalvage::loads_lenient, lanes_resolver::pick_inference_backend},
    server::{
        enrich::{is_action_domain, routed_domain},
        registries::{conv_key, RoutingPhrases},
        settings::Settings,
    },
    warning,
};

/// One source as (title, url).
pub type SourceRef = (String, String);

/// `_sources_var`: the sources this request has collected. Tasks it starts share the same list;
/// a request opens a fresh one with `ctx::set(Sources::default())`.
#[derive(Clone, Default)]
pub struct Sources(pub Arc<Mutex<Vec<SourceRef>>>);

/// `_src_turn_var`: the turn whose bucket sources go to, also sent to sub-requests.
#[derive(Clone, Debug, PartialEq)]
pub struct SrcTurn(pub String);

/// Receives each progress step (an object) as it happens.
pub type Emit<'a> = &'a (dyn Fn(Value) + Send + Sync);

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

fn locked<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A setting that may be negative, as a count.
fn count(n: i64) -> usize {
    usize::try_from(n).unwrap_or(0)
}

struct UrlParts {
    scheme: String,
    /// Lower case; "" when missing.
    host: String,
    port: String,
    path: String,
}

/// Characters that compatibility normalization turns into one of `/?#@:`, which would move the host's end.
const HOST_SPOOFS: &str = "\u{2047}\u{2048}\u{2049}\u{2100}\u{2101}\u{2105}\u{2106}\u{2a74}\u{fe13}\u{fe16}\u{fe55}\u{fe56}\u{fe5f}\u{fe6b}\u{ff03}\u{ff0f}\u{ff1a}\u{ff1f}\u{ff20}";

/// `urllib.parse.urlsplit`, or None where it raises.
fn urlsplit(url: &str) -> Option<UrlParts> {
    let url = url
        .trim_start_matches(|c| c <= ' ')
        .replace(['\t', '\r', '\n'], "");
    let (scheme, rest) = url
        .split_once(':')
        .filter(|(name, _)| {
            name.starts_with(|c: char| c.is_ascii_alphabetic())
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        })
        .unwrap_or(("", &url));
    let (netloc, rest) = match rest.strip_prefix("//") {
        Some(rest) => rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len())),
        None => ("", rest),
    };
    if netloc.contains(|c| HOST_SPOOFS.contains(c)) {
        return None;
    }
    let address = netloc.rsplit('@').next().unwrap_or_default();
    let (host, port) = if netloc.contains(['[', ']']) {
        let (host, port) = address.strip_prefix('[')?.split_once(']')?;
        if !(port.is_empty() || port.starts_with(':')) {
            return None;
        }
        host.split('%').next()?.parse::<Ipv6Addr>().ok()?;
        (host, port.trim_start_matches(':'))
    } else {
        address.split_once(':').unwrap_or((address, ""))
    };
    Some(UrlParts {
        scheme: scheme.to_lowercase(),
        host: host.to_lowercase(),
        port: port.to_owned(),
        path: rest.split(['?', '#']).next().unwrap_or_default().to_owned(),
    })
}

/// An http or https URL with a host and no blanks in it.
fn is_valid_http_url(url: &str) -> bool {
    let url = py::strip(url);
    !url.contains(|c: char| c.is_whitespace() || c < ' ')
        && urlsplit(url).is_some_and(|parts| {
            matches!(parts.scheme.as_str(), "http" | "https") && !parts.host.is_empty()
        })
}

/// The part of a URL from its host's end up to `?` or `#`.
fn url_path(url: &str) -> &str {
    let after = url.split_once("://").map_or(url, |(_, after)| after);
    let path = after.find('/').map_or("", |at| &after[at..]);
    path.split(['?', '#']).next().unwrap_or_default()
}

/// Whether a URL points below a site's front page.
fn url_has_path(url: &str) -> bool {
    !url_path(url).trim_matches('/').is_empty()
}

/// Page text without images, navigation bullets and link targets, so that a size limit holds the article.
fn clean_web_text(text: &str) -> String {
    static STEPS: LazyLock<[(Regex, &str); 7]> = LazyLock::new(|| {
        [
            (re(r"!\[[^\]]*\]\([^)]*\)"), ""),
            (re(r"\[[\s\x1C-\x1F]*\]\([^)]*\)"), ""),
            (
                re(r"(?m)^[\s\x1C-\x1F]*[\*\-+][\s\x1C-\x1F]*\[[^\]]*\]\([^)]*\)[\s\x1C-\x1F]*$"),
                "",
            ),
            (
                re(r"\[([^\]]+)\]\((?:https?|ftp|mailto|javascript)[^)]*\)"),
                "$1",
            ),
            (re(r"\(data:[^)]*\)"), ""),
            (re(r"(?m)^[\s\x1C-\x1F]*[\*\-+][)\]\s\x1C-\x1F]*$"), ""),
            (re(r"\n{3,}"), "\n\n"),
        ]
    });
    let cleaned = STEPS.iter().fold(text.to_owned(), |text, (find, put)| {
        find.replace_all(&text, *put).into_owned()
    });
    py::strip(&cleaned).to_owned()
}

/// Page text without the lines that are mostly links: menus, headers and footers.
fn strip_nav_chrome(text: &str) -> String {
    static LINE_END: LazyLock<Regex> =
        LazyLock::new(|| re(r"\r\n|[\n\r\x0B\x0C\x1C-\x1E\x{85}\x{2028}\x{2029}]"));
    static LINK: LazyLock<Regex> = LazyLock::new(|| re(r"!?\[[^\]]*\]\([^)\s]*\)"));
    static WORD: LazyLock<Regex> = LazyLock::new(|| re("[A-Za-z]{2,}"));
    static BLANKS: LazyLock<Regex> = LazyLock::new(|| re(r"\n{3,}"));
    let is_menu = |line: &str| {
        let line = py::strip(line);
        let links: Vec<usize> = LINK.find_iter(line).map(|m| py::len(m.as_str())).collect();
        links.len() >= 2
            && links.iter().sum::<usize>() as f64 >= 0.6 * py::len(line) as f64
            && WORD.find_iter(&LINK.replace_all(line, " ")).count() <= 6
    };
    let kept: Vec<&str> = LINE_END.split(text).filter(|line| !is_menu(line)).collect();
    py::strip(&BLANKS.replace_all(&kept.join("\n"), "\n\n")).to_owned()
}

/// A configured word list, trimmed and in lower case; empty when it is not a list.
fn word_list(words: &Value) -> HashSet<String> {
    words
        .as_array()
        .into_iter()
        .flatten()
        .map(|word| py::str(word).trim().to_lowercase())
        .filter(|word| !word.is_empty())
        .collect()
}

/// The English words too common to show a shared topic, read once.
struct EnglishStopwords(HashSet<String>);

impl Part for EnglishStopwords {
    fn build(app: &App) -> Self {
        EnglishStopwords(match env_set(app, "MIOS_SEARCH_ANCHOR_STOPWORDS") {
            Some(csv) => csv
                .split(',')
                .map(|word| word.trim().to_lowercase())
                .filter(|word| !word.is_empty())
                .collect(),
            None => word_list(&toml_section(app, "search")["anchor_stopwords"]),
        })
    }
}

/// The main part of `[locale].language`: "en" for en_US.UTF-8, and when unset.
fn locale_lang(app: &App) -> String {
    let language = py::str_or_empty(&toml_section(app, "locale")["language"])
        .trim()
        .to_lowercase();
    match language.split(['_', '.', '-', '@']).next() {
        Some(main) if !main.is_empty() => main.to_owned(),
        _ => "en".to_owned(),
    }
}

/// `anchor_tokens` for a given language. One without its own list is not screened at all: the English
/// list would drop content words of other languages.
fn anchor_tokens_in(app: &App, text: &str, lang: &str) -> HashSet<String> {
    // Han, kana and hangul count one character at a time, every other script by the word.
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        const CJK: &str = r"\x{3040}-\x{30ff}\x{3100}-\x{312f}\x{3400}-\x{4dbf}\x{4e00}-\x{9fff}\x{f900}-\x{faff}\x{ac00}-\x{d7af}";
        re(&format!(r"[{CJK}]|[[\p{{L}}\p{{N}}]--[{CJK}]]+"))
    });
    let english = app.part::<EnglishStopwords>();
    let own;
    let stop = if lang == "en" {
        &english.0
    } else {
        own = word_list(&toml_section(app, "search")["anchor_stopwords_i18n"][lang]);
        &own
    };
    TOKEN
        .find_iter(text)
        .filter_map(|found| {
            let mut token = found.as_str().to_lowercase();
            if token.chars().all(char::is_numeric)
                || token.is_ascii() && token.len() < 3
                || stop.contains(&token)
            {
                return None;
            }
            // The Latin plural.
            if token.ends_with('s') && py::len(&token) >= 5 {
                token.pop();
            }
            Some(token)
        })
        .collect()
}

/// Content words of `text`, lowercased, in the configured language, for topic overlap.
pub fn anchor_tokens(app: &Arc<App>, text: &str) -> HashSet<String> {
    anchor_tokens_in(app, text, &locale_lang(app))
}

/// True when `text` shares a content word with `anchor`, or `anchor` is empty.
pub fn shares_anchor(app: &Arc<App>, text: &str, anchor: &HashSet<String>) -> bool {
    anchor.is_empty() || !anchor_tokens(app, text).is_disjoint(anchor)
}

/// The article links among `candidates` (anchor text, URL), best first, scored by the shape of the URL
/// and the length of the anchor text with the weights of `[web_research]`.
fn rank_links(
    app: &Arc<App>,
    candidates: &[(String, String)],
    page_url: &str,
    anchor: &HashSet<String>,
) -> Vec<String> {
    let table = toml_section(app, "web_research");
    let weight = |key: &str, default: i64| {
        Some(&table[key])
            .filter(|value| !value.is_boolean())
            .and_then(py::int)
            .unwrap_or(default)
    };
    let (segment, slug, slug_len) = (
        weight("seg_base", 1),
        weight("slug_weight", 2),
        weight("slug_min_len", 12),
    );
    let (digit, headline, headline_len) = (
        weight("digit_weight", 1),
        weight("anchor_weight", 2),
        weight("anchor_min_len", 25),
    );
    let (min_score, top_n) = (weight("min_score", 2), weight("top_n", 6));
    let mut seen = HashSet::new();
    let mut scored: Vec<(i64, &String)> = Vec::new();
    for (label, url) in candidates {
        if !(url.starts_with("http://") || url.starts_with("https://"))
            || url == page_url
            || seen.contains(url)
            || !url_has_path(url)
            || label.starts_with('!')
            || label.contains("](")
            || anchor.len() >= 2 && !shares_anchor(app, &format!("{url} {label}"), anchor)
        {
            continue;
        }
        let path = url_path(url);
        let segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        let last = segments
            .last()
            .map_or(String::new(), |s| s.replace('_', "-"));
        let mut score = segment * segments.len() as i64;
        if last.contains('-') && py::len(&last) as i64 >= slug_len {
            score += slug;
        }
        if path.contains(char::is_numeric) {
            score += digit;
        }
        if py::len(label) as i64 >= headline_len {
            score += headline;
        }
        if score >= min_score {
            seen.insert(url);
            scored.push((score, url));
        }
    }
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored
        .into_iter()
        .take(count(top_n))
        .map(|(_, url)| url.clone())
        .collect()
}

/// `rank_links` over a page's listed links and the markdown links in its text.
fn rank_article_links(
    app: &Arc<App>,
    links: &[Value],
    text: &str,
    anchor: &HashSet<String>,
    page_url: &str,
) -> Vec<String> {
    static LINK: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
        fancy_regex::Regex::new(r"(?<!\!)\[([^\]]{0,200})\]\((https?://[^)\s]+)\)")
            .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
    });
    let listed = links.iter().filter_map(|link| {
        let url = [link, &link["href"], &link["url"]]
            .into_iter()
            .filter_map(Value::as_str)
            .find(|url| !url.is_empty())?;
        Some((String::new(), py::strip(url).to_owned()))
    });
    let written = LINK
        .captures_iter(text)
        .map_while(Result::ok)
        .map(|found| (py::strip(&found[1]).to_owned(), found[2].to_owned()));
    let candidates: Vec<(String, String)> = listed.chain(written).collect();
    rank_links(app, &candidates, page_url, anchor)
}

/// Where a local page reader listens: its URL variable, its port variable, then `[ports]`. None when
/// nothing usable is configured.
fn webtool_address(app: &App, url_env: &str, port_env: &str, key: &str) -> Option<(String, u16)> {
    let local = |port| ("127.0.0.1".to_owned(), port);
    let url = env_str(app, url_env, "");
    if !url.trim().is_empty() {
        let parts = urlsplit(url.trim())?;
        let port = match parts.port.as_str() {
            "" => 0,
            port => port.parse().ok()?,
        };
        let port = match port {
            0 if parts.scheme == "https" => 443,
            0 => 80,
            port => port,
        };
        let host = Some(parts.host).filter(|host| !host.is_empty());
        return Some((host.unwrap_or_else(|| local(0).0), port));
    }
    let port = env_str(app, port_env, "");
    let port = port.trim();
    if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) {
        return port.parse().ok().filter(|port| *port > 0).map(local);
    }
    let port = toml_section(app, "ports")[key].as_i64()?;
    u16::try_from(port).ok().filter(|port| *port > 0).map(local)
}

/// Whether something accepts IPv4 connections there within a fifth of a second.
async fn is_port_open(host: &str, port: u16) -> bool {
    let Ok(mut found) = tokio::net::lookup_host((host, port)).await else {
        return false;
    };
    let Some(address) = found.find(|address| address.is_ipv4()) else {
        return false;
    };
    let connect = tokio::net::TcpStream::connect(address);
    matches!(
        tokio::time::timeout(Duration::from_millis(200), connect).await,
        Ok(Ok(_))
    )
}

/// A command and every process it started, killed when this is dropped unless it was let go.
struct Group(Option<i32>);

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(id) = self.0 {
            // SAFETY: kill takes two integers and touches no memory.
            unsafe { libc::kill(-id, libc::SIGKILL) };
        }
    }
}

/// The JSON object a command prints, or None when it cannot run, prints none, or takes longer than
/// `limit` seconds. It is killed then, and when the turn is cancelled, with what it started: the deep readers run
/// the plain one when their service fails.
async fn run_tool(app: &App, name: &str, args: &[&str], limit: f64) -> Option<Value> {
    let child = tokio::process::Command::new(name)
        .args(args)
        .env_clear()
        .envs(app.env())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let id = child.id().and_then(|id| i32::try_from(id).ok());
    let limit = Duration::try_from_secs_f64(limit.max(0.0)).unwrap_or(Duration::MAX);
    let work = std::pin::pin!(tokio::time::timeout(limit, child.wait_with_output()));
    // Last, so that it is dropped first: the command, not yet reaped, still holds the group's number.
    let mut group = Group(id);
    let output = work.await.ok()?;
    group.0 = None;
    let output = output.ok()?;
    // Sound output too: a field that a service nests, as in {"data": {"markdown": ...}}, is lifted to the top.
    loads_lenient(&String::from_utf8_lossy(&output.stdout))
}

/// The page readers of one research run.
struct Reader<'a> {
    app: &'a Arc<App>,
    limits: &'a Settings,
    /// What `extract` printed for each URL.
    documents: Mutex<HashMap<String, Value>>,
    /// How many more pages may also go to the deep readers.
    crawl_budget: AtomicI64,
}

impl Reader<'_> {
    async fn extract(&self, url: &str) -> String {
        let chars = self.limits.web_research_fetch_chars.to_string();
        let args = ["-n", &chars, url];
        let limit = self.limits.web_research_fetch_timeout;
        let Some(document) = run_tool(self.app, "mios-web-extract", &args, limit).await else {
            return String::new();
        };
        let text = py::strip(document["content"].as_str().unwrap_or_default()).to_owned();
        locked(&self.documents).insert(url.to_owned(), document);
        text
    }

    /// Text and links from a deep reader; both empty when it is not listening or fails.
    async fn read_deeply(&self, crawler: bool, url: &str) -> (String, Vec<Value>) {
        let chars = self.limits.web_research_fetch_chars.to_string();
        let (address, name, args) = if crawler {
            (
                ["MIOS_CRAWL_SERVICE_URL", "MIOS_PORTS_CRAWL4AI", "crawl4ai"],
                "mios-crawl",
                vec!["--json", "--max-chars", &chars, url],
            )
        } else {
            (
                ["MIOS_FIRECRAWL_URL", "MIOS_PORTS_FIRECRAWL", "firecrawl"],
                "mios-firecrawl",
                vec!["--max-chars", &chars, url],
            )
        };
        let [url_env, port_env, key] = address;
        let Some((host, port)) = webtool_address(self.app, url_env, port_env, key) else {
            return Default::default();
        };
        if !is_port_open(&host, port).await {
            return Default::default();
        }
        match run_tool(
            self.app,
            name,
            &args,
            self.limits.web_research_crawl_timeout,
        )
        .await
        {
            Some(page) if py::truthy(&page["success"]) => (
                py::strip(page["markdown"].as_str().unwrap_or_default()).into(),
                page["links"].as_array().cloned().unwrap_or_default(),
            ),
            _ => Default::default(),
        }
    }

    fn is_long(&self, text: &str) -> bool {
        py::len(text) as i64 >= self.limits.web_research_min_chars
    }
}

impl NewsRetrieval for Reader<'_> {
    fn search<'a>(
        &'a self,
        query: &'a str,
        news: bool,
        time_range: &'a str,
    ) -> BoxFuture<'a, Vec<Value>> {
        Box::pin(async move {
            let results = self.limits.web_research_results.to_string();
            let fanout = self.limits.web_research_fanout.to_string();
            let mut args = vec!["-n", &results, "--fanout", &fanout];
            if news {
                args.push("--news");
            }
            if !time_range.is_empty() {
                args.extend(["--time-range", time_range]);
            }
            args.push(py::head(query, 400));
            let limit = self.limits.web_research_search_timeout;
            let found = run_tool(self.app, "mios-web-search", &args, limit).await;
            let rows = found.as_ref().and_then(|found| found["results"].as_array());
            rows.into_iter()
                .flatten()
                .filter(|row| row["url"].as_str().is_some_and(is_valid_http_url))
                .cloned()
                .collect()
        })
    }

    /// Every reader at once. The one meant for articles wins when it gives enough text, else the longest text.
    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Fetched> {
        Box::pin(async move {
            let deeply = self.limits.web_research_crawl_fallback
                && self.crawl_budget.fetch_sub(1, Relaxed) > 0;
            let deep = |crawler| async move {
                if deeply {
                    self.read_deeply(crawler, url).await
                } else {
                    Default::default()
                }
            };
            let (read, (crawled, mut links), (fired, more)) =
                tokio::join!(self.extract(url), deep(true), deep(false));
            links.extend(more);
            if let Some(Value::Array(own)) = self.document(url).map(|mut d| d["links"].take()) {
                links.extend(own);
            }
            let (text, engine) = if deeply && self.is_long(&fired) {
                (fired, "firecrawl")
            } else {
                let mut best = (read, "read");
                for (text, engine) in [(crawled, "deep-crawl"), (fired, "firecrawl")] {
                    if py::len(&text) > py::len(&best.0) {
                        best = (text, engine);
                    }
                }
                best
            };
            Fetched {
                text,
                engine: engine.into(),
                links,
            }
        })
    }

    fn document(&self, url: &str) -> Option<Value> {
        locked(&self.documents).get(url).cloned()
    }

    fn rank_links(&self, links: &[Value], text: &str, page_url: &str) -> Vec<String> {
        rank_article_links(self.app, links, text, &HashSet::new(), page_url)
    }
}

const JUDGE_PROMPT: &str = "\
    You decide whether the GATHERED web content actually DELIVERS what the USER QUERY asks for \
    -- not merely whether it is on-topic. Reply JSON ONLY: {\"answerable\": true|false, \
    \"better_query\": \"<sharper web-search query if NOT answerable, else empty>\", \
    \"scrape_url\": \"<a concrete authoritative http(s) URL whose page most likely HAS the \
    answer, to fetch directly -- e.g. a major outlet's lite/text news index for a \
    current-events ask -- else empty>\"}. STRICT: answerable=true ONLY when the content \
    contains the SPECIFIC deliverable the user asked for -- e.g. if they asked to 'compile \
    reviews', you need actual REVIEW verdicts/scores from named outlets, NOT pre-launch hype or \
    'the game exists' pages; if they asked 'what's new', you need actual DATED \
    headlines/stories, NOT news homepages or nav text. answerable=false when the content is \
    off-topic, junk (dictionary/brand/homepage), pre-launch filler, or missing the specific \
    facts -- then KEEP LOOPING: give a sharper better_query (a DIFFERENT angle than before) + a \
    concrete scrape_url. Better to loop again than to declare a thin/wrong page answerable. \
    better_query + scrape_url must be concrete and AVOID vague words a search engine \
    mis-matches to a brand/product. Prefer lightweight text/lite endpoints. STRICT RECENCY: If \
    the USER QUERY asks for 'today', 'recent', 'latest', 'now', or a specific year/date, the \
    GATHERED content MUST contain facts or stories from that exact timeframe. If the content is \
    stale or from a past year/timeframe relative to the CURRENT DATE (e.g. last year's results \
    when the query asks for the current year/today), set answerable=false and you MUST suggest \
    a sharper query with the correct year/date or a concrete authoritative news URL to scrape. \
    Don't accept year-old listicles or posts as 'today'.";

/// What the judge model says about the pages gathered so far.
struct Verdict {
    answerable: bool,
    better_query: String,
    scrape_url: String,
}

/// Whether `gathered` answers `question`; a judge that cannot be asked counts as a yes, so it never holds up the answer.
async fn judge(app: &Arc<App>, limits: &Settings, question: &str, gathered: &str) -> Verdict {
    let settled = |answerable| Verdict {
        answerable,
        better_query: String::new(),
        scrape_url: String::new(),
    };
    if py::strip(gathered).is_empty() {
        return settled(false);
    }
    let (endpoint, model) = (&limits.judge_endpoint, &limits.judge_model);
    let (endpoint, model) = pick_inference_backend(app, endpoint, model, &[], &[], false)
        .await
        .unwrap_or_else(|_| (endpoint.clone(), model.clone()));
    let version = if endpoint.ends_with("/v1") { "" } else { "/v1" };
    let body = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": JUDGE_PROMPT},
            {"role": "user", "content": format!(
                "CURRENT DATE: {}\nUSER QUERY: {question}\n\nGATHERED:\n{gathered}",
                current_date_str()
            )},
        ],
        "stream": false,
        "temperature": 0.0,
        "max_tokens": 200,
        "response_format": {"type": "json_object"},
    });
    const LIMIT_S: f64 = 20.0;
    let request =
        http::post(format!("{endpoint}{version}/chat/completions"), &body).timeout(LIMIT_S);
    // The request's own limit adds the time to connect to the time to answer.
    let asked = httpclient::post(app, request);
    let reply = match tokio::time::timeout(Duration::from_secs_f64(LIMIT_S), asked).await {
        Ok(Ok(response)) if response.status != 200 => return settled(true),
        Ok(Ok(response)) => response.json().await.map_err(|why| why.to_string()),
        Ok(Err(why)) => Err(why.to_string()),
        Err(_) => Err("it did not answer in time".to_owned()),
    };
    let said = reply.and_then(|reply| {
        let text = match &reply["choices"][0]["message"]["content"] {
            Value::String(text) if !text.is_empty() => text,
            other if reply.is_object() && !py::truthy(other) => "{}",
            _ => return Err("its reply has no text".to_owned()),
        };
        loads_lenient(text).ok_or_else(|| "its reply is not JSON".to_owned())
    });
    match said {
        Ok(said) => Verdict {
            answerable: py::truthy(&said["answerable"]),
            better_query: py::str_or_empty(&said["better_query"]),
            scrape_url: py::str_or_empty(&said["scrape_url"]),
        },
        Err(why) => {
            warning!("web-research: the judge could not be asked: {why}");
            settled(true)
        }
    }
}

/// `str(row.get(key, ""))`
fn field(row: &Value, key: &str) -> String {
    row.get(key).map(py::str).unwrap_or_default()
}

/// Whether `phrase` stands in `text` as whole words (ASCII letters and digits make words).
fn has_phrase(text: &str, phrase: &str) -> bool {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    !phrase.is_empty()
        && text.char_indices().any(|(at, _)| {
            text[at..].starts_with(phrase)
                && !word(text[..at].chars().next_back())
                && !word(text[at + phrase.len()..].chars().next())
        })
}

/// The pages of one run.
#[derive(Default)]
struct Pages {
    /// Article text by URL.
    real: HashMap<String, String>,
    /// What little a thin or blocked page gave.
    thin: HashMap<String, String>,
    /// Every result considered, in the order it was read.
    touched: Vec<Value>,
}

impl Pages {
    fn keep(&mut self, reader: &Reader<'_>, url: &str, text: String) {
        if reader.is_long(&text) {
            self.real.insert(url.to_owned(), strip_nav_chrome(&text));
        } else if !text.is_empty() {
            self.thin.insert(url.to_owned(), text);
        }
    }

    /// The best text for a result: what was read, else the search engine's excerpt.
    fn text(&self, row: &Value) -> String {
        let url = field(row, "url");
        [self.real.get(&url), self.thin.get(&url)]
            .into_iter()
            .flatten()
            .find(|text| !text.is_empty())
            .cloned()
            .unwrap_or_else(|| field(row, "content"))
    }
}

/// Grounding text for `query`, or "" when research does not apply or finds nothing.
/// Adds `_web_stats`, `_web_steps`, `_web_sources` (and the `_news_*` keys) to `refined`.
pub fn web_research_enrich<'a>(
    app: &'a Arc<App>,
    query: &'a str,
    mut refined: Option<&'a mut Value>,
    emit: Option<Emit<'a>>,
    quick: bool,
) -> BoxFuture<'a, String> {
    Box::pin(async move {
        let limits = app.part::<Settings>();
        if !limits.web_research_enabled || py::strip(query).is_empty() {
            return String::new();
        }
        let given = refined.as_deref().unwrap_or(&Value::Null);
        let flag = |key: &str| py::truthy(&given[key]);
        let news = flag("news");
        if given["intent"] == "chat" && !news || flag("local_state") {
            return String::new();
        }
        let domain = routed_domain().filter(|domain| !domain.is_empty());
        if domain.is_some() && is_action_domain(app, domain.as_deref()) {
            return String::new();
        }
        let hinted = || {
            given["hint_tools"].as_array().is_some_and(|hints| {
                hints.iter().any(|hint| {
                    let hint = py::str(hint).to_lowercase();
                    hint.trim() == "open_url" || limits.web_enrich_verbs.contains(&hint.trim())
                })
            })
        };
        let flagged = news
            || ["web", "deep", "deep_research"].into_iter().any(flag)
            || domain.as_deref() == Some("web");
        if !flagged && !hinted() {
            return String::new();
        }
        // These pages reach the chat without going through a tool call.
        note_untrusted(app, &conv_key(), "web_research");

        let mut search_q = py::strip(query).to_owned();
        let env = get_client_env();
        let place = py::strip(&py::str_or_empty(&env["location"])).to_owned();
        if !place.is_empty() {
            let lower = search_q.to_lowercase();
            let town = place.split(',').next().unwrap_or_default();
            let local = flag("needs_location")
                || app
                    .part::<RoutingPhrases>()
                    .location_sensitive_phrases
                    .iter()
                    .any(|phrase| has_phrase(&lower, &phrase.to_lowercase()));
            if local && !lower.contains(&town.trim().to_lowercase()) {
                search_q = format!("{search_q} {place}");
                info!("web-research: the query is limited to the caller's location");
            }
        }
        let recent = news || flag("needs_recency");
        static YEAR: LazyLock<Regex> = LazyLock::new(|| re(r"\b(?:19|20)\d{2}\b"));
        if recent && !news && !YEAR.is_match(&search_q) {
            search_q = format!("{search_q} {}", current_year()).trim().to_owned();
        }
        let mut time_range = limits.web_research_time_range.clone();
        if time_range.is_empty() {
            time_range = py::str_or_empty(&given["_news_time_range"]);
        }
        if time_range.is_empty() && recent {
            time_range = limits.web_research_recency_range.clone();
        }
        let topic = format!("{query} {}", py::str_or_empty(&given["refined_text"]));
        let want = count(limits.web_research_fetch_n.max(1));
        let reader = Reader {
            app,
            limits: &limits,
            documents: Mutex::default(),
            crawl_budget: AtomicI64::new(limits.web_research_crawl_max),
        };

        if let (true, Some(refined)) = (news, refined.as_deref_mut()) {
            let today = py::str(&temporal_reference(Some(&env), Some(&current_date_str()))["date"]);
            let search = NewsSearch {
                today: &today,
                time_range: &time_range,
                timezone: &py::str_or_empty(&env["timezone"]),
                news_category: limits.web_research_use_news_category,
                fetch_n: want,
                passes: count(limits.web_research_passes),
                crawl_max: count(limits.web_research_crawl_max),
                min_chars: count(limits.web_research_min_chars),
                block_chars: count(limits.web_research_block_chars),
            };
            return news_research_evidence(app, &search_q, refined, &reader, search, emit).await;
        }

        let mut steps: Vec<Value> = Vec::new();
        let mut step = |emoji: &str, label: &str, detail: &str| {
            let step = json!({"emoji": emoji, "label": label, "detail": detail});
            if let Some(emit) = emit {
                emit(step.clone());
            }
            steps.push(step);
        };
        let anchor = anchor_tokens(app, &topic);
        let mut pages = Pages::default();
        let mut seen: HashSet<String> = HashSet::new();
        let mut link_budget = count(limits.web_research_crawl_max);
        let (mut deep_pages, mut passes) = (0, 0);

        // Pages the user named are read directly; one real page makes a search unnecessary.
        for named in SRC_URL.find_iter(&topic).take(3) {
            let url = named
                .as_str()
                .trim_end_matches(|c| ".,);]}>\"'".contains(c));
            if !is_valid_http_url(url) || !seen.insert(url.to_owned()) {
                continue;
            }
            let text = reader.extract(url).await;
            if text.is_empty() {
                continue;
            }
            let row = json!({"url": url, "title": "named source", "content": ""});
            record(app, std::slice::from_ref(&row));
            pages.keep(&reader, url, text);
            if pages.real.contains_key(url) {
                info!("web-research: read the named page {url}, no search needed");
                pages.touched.push(row);
            }
        }
        let attempts = match (pages.real.is_empty(), quick) {
            (false, _) => 0,
            (_, true) => 1,
            _ => limits.web_research_max_attempts,
        };

        for attempt in 1..=attempts {
            let within = match time_range.as_str() {
                "" => String::new(),
                range => format!("{range} · "),
            };
            let detail = format!("{within}{search_q}");
            step("🔎", "searching the web", py::head(&detail, 72));
            let mut results = reader.search(&search_q, false, &time_range).await;
            let found = results.len();
            results.retain(|row| {
                let text = ["title", "url", "content"]
                    .map(|key| field(row, key))
                    .join(" ");
                shares_anchor(app, &text, &anchor)
            });
            if results.len() < found {
                let dropped = found - results.len();
                info!("web-research: dropped {dropped}/{found} off-topic results");
            }
            results.retain(|row| !seen.contains(&field(row, "url")));
            // Articles first; two front pages stay as places to find article links.
            let (mut ordered, homes): (Vec<Value>, Vec<Value>) =
                results.into_iter().partition(|row| {
                    py::truthy(&row["publishedDate"]) || url_has_path(&field(row, "url"))
                });
            let keep = if ordered.is_empty() { homes.len() } else { 2 };
            ordered.extend(homes.into_iter().take(keep));

            let mut batches = ordered.chunks(want);
            for _ in 0..limits.web_research_passes {
                passes += 1;
                let Some(batch) = batches.next() else {
                    break;
                };
                pages.touched.extend_from_slice(batch);
                let urls: Vec<String> = batch.iter().map(|row| field(row, "url")).collect();
                seen.extend(urls.iter().cloned());
                let fetched = join_all(urls.iter().map(|url| reader.fetch(url))).await;
                let mut found: Vec<String> = Vec::new();
                for ((row, url), page) in batch.iter().zip(&urls).zip(fetched) {
                    let deeply = page.engine != "read";
                    deep_pages += usize::from(deeply && !page.text.is_empty());
                    if !page.text.is_empty() {
                        record(app, std::slice::from_ref(row));
                    }
                    let title = field(row, "title");
                    let title = Some(py::strip(&title))
                        .filter(|t| !t.is_empty())
                        .unwrap_or(url);
                    let label = if deeply {
                        "reading the page deeply"
                    } else {
                        "reading the page"
                    };
                    step("📖", label, py::head(title, 60));
                    // A front page or a thin one: look for the articles behind it.
                    if link_budget > 0 && (!url_has_path(url) || !reader.is_long(&page.text)) {
                        let links = &page.links;
                        found.extend(rank_article_links(app, links, &page.text, &anchor, url));
                    }
                    pages.keep(&reader, url, page.text);
                }
                let mut stories: Vec<String> = Vec::new();
                for url in found {
                    if stories.len() < link_budget.min(want) && seen.insert(url.clone()) {
                        stories.push(url);
                    }
                }
                link_budget -= stories.len();
                let fetched = join_all(stories.iter().map(|url| reader.fetch(url))).await;
                for (url, page) in stories.iter().zip(fetched) {
                    deep_pages += usize::from(page.engine != "read" && !page.text.is_empty());
                    pages.keep(&reader, url, page.text);
                    pages
                        .touched
                        .push(json!({"url": url, "title": "story", "content": ""}));
                    step("📖", "reading the story", py::head(url, 60));
                }
                if pages.real.len() >= want {
                    break;
                }
            }
            if attempt >= attempts {
                break;
            }
            let gathered: Vec<String> = pages
                .touched
                .iter()
                .map(|row| py::head(&pages.text(row), 600).to_owned())
                .collect();
            let gathered = gathered.join("\n\n");
            let verdict = judge(app, &limits, query, py::head(&gathered, 5000)).await;
            if verdict.answerable {
                break;
            }
            let source = py::strip(&verdict.scrape_url);
            let mut scraped = false;
            if is_valid_http_url(source) && seen.insert(source.to_owned()) {
                step("📖", "reading the best source", py::head(source, 60));
                let (text, _) = reader.read_deeply(false, source).await;
                if reader.is_long(&text) {
                    pages.keep(&reader, source, text);
                    pages.touched.push(
                        json!({"url": source, "title": "news source (judge-picked)", "content": ""}),
                    );
                    record(app, &[json!({"url": source, "title": "news source"})]);
                    deep_pages += 1;
                    scraped = true;
                }
            }
            let better = py::strip(&verdict.better_query);
            if !better.is_empty() && better != search_q && shares_anchor(app, better, &anchor) {
                search_q = better.to_owned();
            } else if !scraped {
                info!("web-research: no better query, so the search ends here");
                break;
            }
            let detail = format!("not answered -> {search_q}");
            let label = format!("retry {}", attempt + 1);
            step("🔁", &label, py::head(&detail, 60));
        }

        // One entry per URL, the judge's pick first, then pages that were read, then excerpts.
        let unique: Map<String, Value> = pages
            .touched
            .iter()
            .map(|row| (field(row, "url"), row.clone()))
            .collect();
        let mut ranked: Vec<(&String, &Value)> = unique.iter().collect();
        ranked.sort_by_key(|(url, row)| {
            (
                !field(row, "title").contains("judge-picked"),
                !pages.real.contains_key(*url),
                !pages.thin.contains_key(*url),
            )
        });
        let blocks: Vec<String> = (1..)
            .zip(ranked)
            .filter_map(|(n, (url, row))| {
                let text = clean_web_text(&pages.text(row));
                let title = field(row, "title");
                let text = py::head(&text, count(limits.web_research_block_chars));
                (!text.is_empty()).then(|| format!("[{n}] {} ({url})\n{text}", py::strip(&title)))
            })
            .collect();
        if blocks.is_empty() {
            return String::new();
        }
        info!(
            "web-research: {} results, {} real / {} thin, {deep_pages} read deeply over {passes} pass(es)",
            pages.touched.len(),
            pages.real.len(),
            pages.thin.len()
        );
        let text = blocks.join("\n\n");
        if let Some(refined) = refined.and_then(Value::as_object_mut) {
            refined.insert(
                "_web_stats".into(),
                json!({"sources": blocks.len(), "real": pages.real.len(), "crawled": deep_pages, "passes": passes}),
            );
            refined.insert("_web_steps".into(), steps.into());
            refined.insert("_web_sources".into(), text.clone().into());
        }
        format!("{ANSWER_RULES}{text}")
    })
}

const ANSWER_RULES: &str = "\
    LIVE WEB RESEARCH. The following is retrieved source text, not proof that every result is \
    relevant or current. Answer only from evidence that supports the user's question and cite \
    its numbered source. Index titles, snippets, loading pages and a successful fetch do not \
    establish a factual story. Publication/update dates do not establish event dates. State \
    gaps or uncertainty plainly; never fill missing current facts with model memory or relabel \
    older reports as today's events.\n\n";

/// `_SOURCES_REGISTRY`: the sources of the latest turns, oldest first, so that a turn also sees what
/// its sub-requests found.
struct TurnSources(Mutex<Vec<(String, Vec<SourceRef>)>>);

impl Part for TurnSources {
    fn build(_: &App) -> Self {
        TurnSources(Mutex::default())
    }
}

/// The turn id if one is set, else the conversation key.
pub fn src_turn_key() -> String {
    ctx::get::<SrcTurn>()
        .map(|turn| turn.0)
        .filter(|turn| !turn.is_empty())
        .unwrap_or_else(conv_key)
}

/// Open an empty bucket for this turn; call once per turn, after the conversation key is set.
pub fn src_turn_init(app: &Arc<App>) {
    let key = src_turn_key();
    if key.is_empty() {
        return;
    }
    let part = app.part::<TurnSources>();
    let mut turns = locked(&part.0);
    match turns.iter_mut().find(|(turn, _)| *turn == key) {
        Some((_, sources)) => sources.clear(),
        None => turns.push((key, Vec::new())),
    }
    let cap = count(app.part::<Settings>().sources_registry_cap);
    if cap > 0 && turns.len() > cap {
        let extra = turns.len() - cap;
        turns.drain(..extra);
    }
}

/// Record a list of result objects (`url` or `link`, `title` or `name`) for this turn.
pub fn src_record(app: &Arc<App>, items: &Value) {
    record(app, items.as_array().map_or(&[], Vec::as_slice));
}

fn record(app: &Arc<App>, items: &[Value]) {
    let either = |item: &Value, keys: [&str; 2]| {
        let found = keys.iter().map(|key| &item[*key]).find(|v| py::truthy(v));
        py::strip(&found.map(py::str).unwrap_or_default()).to_owned()
    };
    let sources: Vec<SourceRef> = items
        .iter()
        .filter_map(|item| {
            let url = either(item, ["url", "link"]);
            let url = url
                .trim_end_matches('\\')
                .trim_end_matches(|c| ".,;:)]}>\"'".contains(c))
                .trim_end_matches('\\');
            is_valid_http_url(url).then(|| (either(item, ["title", "name"]), url.to_owned()))
        })
        .collect();
    if let Some(own) = ctx::get::<Sources>() {
        locked(&own.0).extend(sources.iter().cloned());
    }
    let key = src_turn_key();
    let part = app.part::<TurnSources>();
    let mut turns = locked(&part.0);
    if let Some((_, held)) = turns.iter_mut().find(|(turn, _)| *turn == key) {
        held.extend(sources);
    }
}

/// This turn's sources, including those of its sub-agents: one per URL, capped at `max_sources`.
pub fn src_collected(app: &Arc<App>) -> Vec<SourceRef> {
    let mut all = ctx::get::<Sources>().map_or_else(Vec::new, |own| locked(&own.0).clone());
    let key = src_turn_key();
    let part = app.part::<TurnSources>();
    if let Some((_, held)) = locked(&part.0).iter().find(|(turn, _)| *turn == key) {
        all.extend_from_slice(held);
    }
    // A front page is cited only when there is nothing better.
    if all.iter().any(|(_, url)| url_has_path(url)) {
        all.retain(|(_, url)| url_has_path(url));
    }
    let mut seen = HashSet::new();
    all.retain(|(_, url)| seen.insert(url.clone()));
    all.truncate(count(app.part::<Settings>().max_sources).max(1));
    all
}

/// Record the sources an answer lists, or its bare URLs when it has no numbered list.
pub fn src_record_from_text(app: &Arc<App>, text: &str) {
    static LINE: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?m)^\s*\d+\.\s+(.*?)\s+[—\-]+\s+(https?://\S+?)\s*$"));
    if !text.contains("http") {
        return;
    }
    let mut items: Vec<Value> = LINE
        .captures_iter(text)
        .map(|line| json!({"title": &line[1], "url": &line[2]}))
        .collect();
    if items.is_empty() {
        let urls = SRC_URL.find_iter(text);
        items = urls.map(|url| json!({"url": url.as_str()})).collect();
    }
    record(app, &items);
}

static SRC_URL: LazyLock<Regex> = LazyLock::new(|| re(r#"https?://[^\s\)\]\}<>"']+"#));

/// Record a sub-agent's sources from its response body, else from its answer text.
pub fn harvest_sub_sources(app: &Arc<App>, rj: &Value, content: &str) {
    match &rj["mios_sources"] {
        listed if py::truthy(listed) => src_record(app, listed),
        _ => src_record_from_text(app, content),
    }
}

/// Keep the sources that match the question, or the answer when there is no question.
pub fn filter_relevant_sources(
    app: &Arc<App>,
    refs: Vec<SourceRef>,
    answer: &str,
    question: &str,
) -> Vec<SourceRef> {
    const PLAIN_HOSTS: [&str; 6] = ["www", "docs", "blog", "support", "help", "reddit"];
    let asked = !py::strip(question).is_empty();
    let topic = anchor_tokens(app, if asked { question } else { answer });
    if topic.is_empty() {
        // A question without content words matches nothing; an answer without them cannot judge.
        return if asked { Vec::new() } else { refs };
    }
    let is_relevant = |(title, url): &SourceRef| {
        let (host, path) = urlsplit(url.trim()).map_or_else(Default::default, |p| (p.host, p.path));
        let host = host.strip_prefix("www.").unwrap_or(&host);
        let site = host.split('.').next().unwrap_or_default();
        let site = if PLAIN_HOSTS.contains(&site) {
            ""
        } else {
            site
        };
        !anchor_tokens(app, &format!("{title} {site} {path}")).is_disjoint(&topic)
    };
    refs.into_iter().filter(is_relevant).collect()
}

pub fn sources_markdown(refs: &[SourceRef]) -> String {
    if refs.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = (1..)
        .zip(refs)
        .map(|(n, (title, url))| {
            let label = if title.is_empty() { url } else { title };
            format!("{n}. {} — {url}", py::head(label, 90))
        })
        .collect();
    format!("\n\n**Sources:**\n{}", lines.join("\n"))
}

/// The `mios_sources` array of a response.
pub fn sources_metadata(refs: &[SourceRef]) -> Value {
    (1..)
        .zip(refs)
        .map(|(n, (title, url))| json!({"n": n, "title": title, "url": url}))
        .collect()
}

/// The `url_citation` annotations of a message; the indexes count characters.
pub fn sources_annotations(refs: &[SourceRef], text: &str) -> Value {
    refs.iter()
        .filter(|(_, url)| !url.is_empty())
        .map(|(title, url)| {
            let start = text.find(url.as_str()).map(|at| py::len(&text[..at]));
            json!({
                "type": "url_citation",
                "url": url,
                "title": if title.is_empty() { url } else { title },
                "start_index": start.unwrap_or(0),
                "end_index": start.map_or(0, |start| start + py::len(url)),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        access::firewall::read_untrusted, context::grounding::ClientEnv,
        server::registries::ConvKey,
    };
    use std::os::unix::fs::PermissionsExt;

    const PROSE: &str = "Real prose that reports the storm at length, with enough words to stay in the body of the page.";
    const STORY: &str = "https://news.test/world/the-big-storm-of-2026";

    /// Stands in for all four page tools: logs its call, then answers with the page file named like the end of its
    /// last argument, else by its name and that argument.
    const TOOL: &str = r#"#!/bin/sh
dir=$(dirname "$0"); name=$(basename "$0"); for last; do :; done
echo "$name $*" >> "$dir/calls"
prose="Real prose that reports the storm at length, with enough words to stay in the body of the page."
[ -f "$dir/pages/${last##*/}" ] && exec cat "$dir/pages/${last##*/}"
case "$name $last" in
  mios-web-search*) echo '{"results": [{"url": "https://news.test/", "title": "Storm news"},
    {"url": "http:///broken/storm", "title": "storm"}, {"url": "https://cats.test/a", "title": "Cats"}]}';;
  "mios-web-extract https://slow.test/a") exec sleep 30;;
  "mios-crawl https://slow.test/b") sleep 30 & echo $! > "$dir/helper"; wait;;
  "mios-crawl https://nest.test/a") printf '{"success": true, "data": {"markdown": "\\u001c %s\\u001f"}}' "$prose";;
  "mios-web-extract https://news.test/world/the-big-storm-of-2026") echo "{\"content\": \"STORY $prose\"}";;
  mios-web-extract*) echo '{"content": "thin"}';;
  "mios-crawl https://news.test/") printf %s "{\"success\": true, \"markdown\":
    \"[Home](https://news.test/) [About](https://news.test/about) [Contact](https://news.test/contact)\\n\\n$prose\",
    \"links\": [{\"href\": \"https://news.test/world/the-big-storm-of-2026\"}, {\"href\": \"https://news.test/about\"}]}";;
  *) echo '{"success": false}';;
esac
"#;

    /// An App whose page tools are `TOOL`, with `pages` as its files.
    struct Tools {
        dir: tempfile::TempDir,
        app: Arc<App>,
        _deep: std::net::TcpListener,
    }

    fn tools(more: &[(&str, &str)], pages: &[(&str, Value)]) -> Tools {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("pages")).unwrap();
        for (name, page) in pages {
            std::fs::write(dir.path().join("pages").join(name), page.to_string()).unwrap();
        }
        for name in [
            "mios-web-search",
            "mios-web-extract",
            "mios-crawl",
            "mios-firecrawl",
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, TOOL).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let deep = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let path = format!("{}:/usr/bin:/bin", dir.path().display());
        let port = deep.local_addr().unwrap().port().to_string();
        let mut vars = vec![
            ("PATH", path.as_str()),
            ("MIOS_PORTS_CRAWL4AI", &port),
            ("MIOS_WEB_RESEARCH_MIN_CHARS", "50"),
            ("MIOS_WEB_RESEARCH_MAX_ATTEMPTS", "1"),
        ];
        vars.extend(more);
        let app = App::for_test("[search]\nanchor_stopwords = ['the']", &vars);
        Tools {
            dir,
            app,
            _deep: deep,
        }
    }

    fn set(words: &[&str]) -> HashSet<String> {
        words.iter().map(|word| word.to_string()).collect()
    }

    fn refs(list: &[(&str, &str)]) -> Vec<SourceRef> {
        let owned = |(title, url): &(&str, &str)| (title.to_string(), url.to_string());
        list.iter().map(owned).collect()
    }

    #[test]
    fn urls_topics_links_and_citations_match_the_python() {
        for (url, valid) in [
            ("https://example.org/weather", true),
            ("http://example.org/a", true),
            (" http://u:p@Example.org ", true),
            ("http://[::1]:80/", true),
            ("http:///go/v1/broken", false),
            ("https:///path", false),
            ("https://user@/", false),
            ("javascript:alert(1)", false),
            ("https://a b.test/", false),
            ("https://a\u{ff0f}b.test/", false),
            ("http://[::1/", false),
            ("http://[1.2.3.4]/", false),
            ("", false),
        ] {
            assert_eq!(is_valid_http_url(url), valid, "valid: {url}");
        }
        for (url, deep) in [
            ("https://x.com/", false),
            ("https://x.com", false),
            ("https://x.com/aaa/bbb/ccc/ddd", true),
        ] {
            assert_eq!(url_has_path(url), deep, "path: {url}");
        }
        let page = "* [Navlbl](https://s.test/)\nProse Zzqqx with an [Anchortxt](https://s.test/x) retained.\n\
                    ![Imgalt](https://s.test/img.png)\n\n\n\nTailz.";
        for (text, clean) in [
            (page, "Prose Zzqqx with an Anchortxt retained.\n\nTailz."),
            ("a\n\u{1f}* [b](c)\u{1c}\nd", "a\n\nd"),
            ("", ""),
        ] {
            assert_eq!(clean_web_text(text), clean, "clean: {text:?}");
        }

        let lists = "[search]\nanchor_stopwords = ['what', 'is', 'the', 'best', 'in']\n\
                     [search.anchor_stopwords_i18n]\nde = ['die', 'von', 'und', 'sie']\n";
        let english = App::for_test(lists, &[]);
        let german = App::for_test(&format!("{lists}[locale]\nlanguage = 'de_DE.UTF-8'"), &[]);
        let from_env = App::for_test(lists, &[("MIOS_SEARCH_ANCHOR_STOPWORDS", " Zorptel,ab")]);
        for (app, text, words) in [
            (
                &english,
                "What is the best weather in Toronto",
                set(&["weather", "toronto"]),
            ),
            (
                &english,
                "Zorptel ab Quibblers 2026 天気 한 glass",
                set(&["zorptel", "quibbler", "天", "気", "한", "glas"]),
            ),
            (&english, "हिन्दी", set(&["ह", "न", "द"])),
            (
                &german,
                "die best Wetter von Berlin und sie",
                set(&["best", "wetter", "berlin"]),
            ),
            (&from_env, "the zorptel", set(&["the"])),
        ] {
            assert_eq!(anchor_tokens(app, text), words, "topic words: {text}");
        }
        let brands = anchor_tokens(&english, "Zorptel Quibblers Frobnak");
        assert_eq!(brands, set(&["zorptel", "quibbler", "frobnak"]));
        for (text, anchor, shared) in [
            ("anything", set(&[]), true),
            ("brand Zorptel item", brands.clone(), true),
            ("aaaa bbbb cccc", brands, false),
            ("whatever", set(&["single"]), false),
            ("Assistant Code Privacy Guide", set(&["weather"]), false),
            ("Toronto Current Weather", set(&["weather"]), true),
        ] {
            assert_eq!(shares_anchor(&english, text, &anchor), shared, "{text}");
        }

        // The story, whose text is just long enough to count, scores 7 with the default weights, the plain link 3, the short one 1.
        let (story, plain) = (
            "https://s.test/sec/a-long-headline-7",
            "https://s.test/a-long-headline",
        );
        let links = [
            json!({"href": "https://s.test/ab"}),
            json!(plain),
            json!({"url": "https://s.test/"}),
        ];
        let text = format!(
            "[A headline of 25 letters.]({story}) ![picture](https://s.test/pictures/of/a-long-headline-8)"
        );
        for (toml, best) in [
            ("", &[story, plain][..]),
            ("[web_research]\ntop_n = 1", &[story]),
            ("[web_research]\nslug_weight = '0'", &[story]),
            (
                "[web_research]\nslug_weight = 'NaN'\nmin_score = true",
                &[story, plain],
            ),
            ("[web_research]\nslug_weight = 'NaN'\ntop_n = 1", &[story]),
            ("[web_research]\nslug_weight = 9\nmin_score = 14", &[story]),
            ("[web_research]\nmin_score = 7", &[story]),
            ("[web_research]\nmin_score = 8", &[]),
            ("[web_research]\nlink_rank_mode = 'embed'", &[story, plain]),
            ("web_research = ['not', 'a', 'table']", &[story, plain]),
        ] {
            let app = App::for_test(toml, &[]);
            let ranked = rank_article_links(&app, &links, &text, &set(&[]), "https://s.test/index");
            assert_eq!(ranked, best, "links: {toml}");
        }

        let app = App::for_test(
            "[search]\nanchor_stopwords = ['the', 'and', 'for', 'with', 'from', 'that', 'this', 'are', 'was',
             'were', 'has', 'have', 'you', 'your', 'our', 'what', 'about']",
            &[],
        );
        let one = [("Story One", "https://example.com/article-one")];
        let mixed = [
            ("AI privacy", "https://p.test/privacy?ref=weather#weather"),
            ("Talk", "https://docs.test/weathers"),
            ("", "https://www.weather.test/toronto"),
        ];
        let off_topic = [
            (
                "Don't let an assistant use your actual computer from the CLI - Reddit",
                "https://www.reddit.com/r/assistants/comments/abc/dont_let_it_use_your_actual_computer/",
            ),
            (
                "AI Privacy Risks: How AI Uses Personal Data",
                "https://www.privacyglobal.test/blog/ai-and-privacy-how-ai-uses-personal-data/",
            ),
            (
                "A search engine's AI Has Access to More Than You Think - Magazine",
                "https://www.magazine.test/explainers/a-search-engine-has-access-to-more-than-you-think",
            ),
        ];
        let poisoned = [(
            "AI Privacy Risks: How AI Uses Personal Data",
            "https://www.privacyglobal.test/blog/ai-privacy?ref=weather#forecast",
        )];
        let toronto = (
            "Toronto Current Weather",
            "https://www.theweathernetwork.test/en/city/ca/ontario/toronto/current",
        );
        let with_toronto = [&off_topic[..], &[toronto]].concat();
        let about_ai =
            "As an AI, I respect your personal privacy and your computer data from a search engine.";
        for (sources, answer, question, kept) in [
            (&mixed[..], "privacy", "Toronto?", &mixed[2..]),
            (&mixed, "privacy", "what is this?", &[]),
            (&mixed, "privacy", " ", &mixed[..1]),
            (&mixed, "the", "", &mixed),
            (&one, "a Story about One", "", &one),
            (&one, "completely unrelated zzzz", "", &[]),
            (
                &off_topic,
                "Current weather could not be retrieved from the search query.",
                "what is the weather today",
                &[],
            ),
            (&off_topic, about_ai, "what's the weather", &[]),
            (&off_topic, about_ai, "what is this?", &[]),
            (
                &poisoned,
                "Privacy risks are documented here.",
                "what's the weather",
                &[],
            ),
            (
                &with_toronto,
                "Toronto current weather is 13 C and clear.",
                "weather Toronto",
                &[toronto],
            ),
        ] {
            assert_eq!(
                filter_relevant_sources(&app, refs(sources), answer, question),
                refs(kept),
                "answer {answer:?} to {question:?} from {sources:?}"
            );
        }

        let long = "é".repeat(95);
        let cut = format!("\n\n**Sources:**\n1. {} — u", "é".repeat(90));
        for (sources, list) in [
            (&[][..], ""),
            (
                &[one[0], ("", "https://example.com/two")],
                "\n\n**Sources:**\n1. Story One — https://example.com/article-one\n\
                 2. https://example.com/two — https://example.com/two",
            ),
            (&[(&*long, "u")], &cut),
        ] {
            assert_eq!(sources_markdown(&refs(sources)), list, "{sources:?}");
        }
        assert_eq!(
            sources_metadata(&refs(&one)),
            json!([{"n": 1, "title": "Story One", "url": "https://example.com/article-one"}])
        );
        for (label, source, text, cited) in [
            (
                "in the text",
                one[0],
                "see https://example.com/article-one for details",
                ("Story One", 4, 35),
            ),
            (
                "characters, not bytes",
                ("Two", "https://site.test/two"),
                "ébody\n\n**Sources:**\n1. Two — https://site.test/two\n2. Three",
                ("Two", 29, 50),
            ),
            (
                "not in the text",
                ("", "https://site.test/two"),
                "none",
                ("https://site.test/two", 0, 0),
            ),
        ] {
            let (title, start, end) = cited;
            assert_eq!(
                sources_annotations(&refs(&[("", ""), source]), text),
                json!([{"type": "url_citation", "url": source.1, "title": title,
                        "start_index": start, "end_index": end}]),
                "citation {label}"
            );
        }
    }

    /// One call of `web_research_enrich` and all it does.
    #[derive(Default)]
    struct Run<'a> {
        label: &'a str,
        query: &'a str,
        /// `refined` before the call.
        given: Value,
        client: Value,
        env: &'a [(&'a str, &'a str)],
        pages: Vec<(&'a str, Value)>,
        /// What the judge answers, in turn. It is asked no more often.
        judge: Vec<(u16, Value)>,
        /// Every tool call, sorted.
        calls: &'a [&'a str],
        sources: &'a [(&'a str, &'a str)],
        /// What `refined` holds afterwards, or null when nothing is found.
        found: Value,
    }

    async fn check(run: Run<'_>) {
        let label = run.label;
        let replies = Arc::new(Mutex::new((0, run.judge)));
        let held = replies.clone();
        let answer = move || {
            let mut held = locked(&held);
            held.0 += 1;
            let (status, body) = held.1.get(held.0 - 1).cloned().unwrap_or_default();
            let status = axum::http::StatusCode::from_u16(status).unwrap_or_default();
            async move { (status, axum::Json(body)) }
        };
        let router = axum::Router::new().route("/v1/chat/completions", axum::routing::post(answer));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let _server = ctx::spawn_owned(async move { axum::serve(listener, router).await });
        let mut env = vec![
            ("MIOS_WEB_RESEARCH_JUDGE_ENDPOINT", endpoint.as_str()),
            ("MIOS_WEB_RESEARCH_JUDGE_MODEL", "judge"),
        ];
        env.extend(run.env);
        let tools = tools(&env, &run.pages);
        let emitted = Mutex::new(Vec::new());
        let emit = |step: Value| locked(&emitted).push(step);
        let mut refined = run.given.clone();
        let (text, sources) = ctx::scope(async {
            ctx::set(Sources::default());
            ctx::set(ConvKey("chat#fork:helper".into()));
            ctx::set(ClientEnv(run.client));
            let refined = Some(&mut refined);
            let text =
                web_research_enrich(&tools.app, run.query, refined, Some(&emit), false).await;
            (text, src_collected(&tools.app))
        })
        .await;

        let log = std::fs::read_to_string(tools.dir.path().join("calls")).unwrap_or_default();
        let mut calls: Vec<&str> = log.lines().collect();
        calls.sort();
        assert_eq!(calls, run.calls, "calls: {label}");
        let noted = if calls.is_empty() { "" } else { "web_research" };
        assert_eq!(read_untrusted(&tools.app, "chat"), noted, "{label}");
        assert_eq!(sources, refs(run.sources), "sources: {label}");
        let judge = locked(&replies);
        assert_eq!(judge.0, judge.1.len(), "questions to the judge: {label}");
        if run.found.is_null() {
            assert_eq!((text.as_str(), refined), ("", run.given), "{label}");
            return;
        }
        for (key, value) in run.found.as_object().unwrap() {
            assert_eq!(&refined[key], value, "{key}: {label}");
        }
        let grounding = refined["_web_sources"].as_str().unwrap();
        if refined["news"] == true {
            let answer = refined["_news_answer"].as_str().unwrap();
            assert!(text.starts_with("DATED SOURCE EVIDENCE"), "{label}");
            let told = [answer, grounding][usize::from(!grounding.is_empty())];
            assert!(text.ends_with(&format!("\n\n{told}")), "{label}: {text}");
        } else {
            assert!(text.starts_with("LIVE WEB RESEARCH. "), "{label}");
            assert_eq!(text, format!("{ANSWER_RULES}{grounding}"), "{label}");
            assert_eq!(json!(*locked(&emitted)), refined["_web_steps"], "{label}");
        }
    }

    // The expected text, steps and calls are what the Python produced with these same tools.
    #[tokio::test]
    async fn runs_readers_and_turns_do_what_the_python_does() {
        let step = |emoji: &str, label: &str, detail: &str| json!({"emoji": emoji, "label": label, "detail": detail});
        let searching = |detail: &str| step("🔎", "searching the web", detail);
        let deeply = step("📖", "reading the page deeply", "Storm news");
        let drilled = step("📖", "reading the story", STORY);
        let both = format!(
            "[1] Storm news (https://news.test/)\n{PROSE}\n\n[2] story ({STORY})\nSTORY {PROSE}"
        );
        let front = [("Storm news", "https://news.test/")];
        let reads = [
            "mios-crawl --json --max-chars 3000 https://news.test/",
            "mios-crawl --json --max-chars 3000 https://news.test/world/the-big-storm-of-2026",
            "mios-web-extract -n 3000 https://news.test/",
            "mios-web-extract -n 3000 https://news.test/world/the-big-storm-of-2026",
        ];
        let calls = |searches: &[&'static str]| [&reads[..], searches].concat();
        let said =
            |verdict: Value| json!({"choices": [{"message": {"content": verdict.to_string()}}]});
        let june = json!({"date": "2026-06-25"});

        check(Run {
            label: "an index page leads to its story",
            query: " storm of 2026 ",
            given: json!({"web": true, "needs_recency": true, "needs_location": true}),
            client: json!({"location": "Oslo, Norway"}),
            calls: &calls(&[
                "mios-web-search -n 8 --fanout 3 --time-range month storm of 2026 Oslo, Norway",
            ]),
            sources: &front,
            found: json!({
                "_web_sources": both,
                "_web_stats": {"sources": 2, "real": 2, "crawled": 1, "passes": 2},
                "_web_steps": [searching("month · storm of 2026 Oslo, Norway"), deeply, drilled],
            }),
            ..Run::default()
        })
        .await;
        check(Run {
            label: "a named page replaces the search",
            query: "storm (https://news.test/world/the-big-storm-of-2026).",
            given: json!({"hint_tools": ["Open_URL"]}),
            calls: &reads[3..],
            sources: &[("named source", STORY)],
            found: json!({"_web_sources": format!("[1] named source ({STORY})\nSTORY {PROSE}"), "_web_steps": []}),
            ..Run::default()
        })
        .await;
        for given in [
            json!({}),
            json!({"web": true, "local_state": true}),
            json!({"web": true, "intent": "chat"}),
            json!({"hint_tools": ["open_app"]}),
        ] {
            check(Run {
                label: &format!("a turn that needs no web starts nothing: {given}"),
                query: "storm",
                given,
                ..Run::default()
            })
            .await;
        }
        check(Run {
            label: "a satisfied judge ends the search",
            query: "storm",
            given: json!({"web": true}),
            env: &[("MIOS_WEB_RESEARCH_MAX_ATTEMPTS", "2")],
            judge: vec![(200, said(json!({"answerable": true, "better_query": "storm damage"})))],
            calls: &calls(&["mios-web-search -n 8 --fanout 3 storm"]),
            sources: &front,
            found: json!({"_web_sources": both, "_web_steps": [searching("storm"), deeply, drilled]}),
            ..Run::default()
        })
        .await;
        check(Run {
            label: "the judge asks for another search and, failing, does not block the answer",
            query: "storm",
            given: json!({"web": true}),
            env: &[("MIOS_WEB_RESEARCH_MAX_ATTEMPTS", "5")],
            judge: vec![
                (200, said(json!({"answerable": false, "better_query": "storm damage", "scrape_url": ""}))),
                (500, json!({})),
            ],
            calls: &calls(&[
                "mios-web-search -n 8 --fanout 3 storm",
                "mios-web-search -n 8 --fanout 3 storm damage",
            ]),
            sources: &front,
            found: json!({
                "_web_sources": both,
                "_web_steps": [searching("storm"), deeply, drilled,
                    step("🔁", "retry 2", "not answered -> storm damage"), searching("storm damage")],
            }),
            ..Run::default()
        })
        .await;
        // Only the flags of `refined` make a search recent, never a word of the question.
        for (query, given, call) in [
            (
                "xyz developments",
                json!({"web": true, "needs_recency": true}),
                "mios-web-search -n 8 --fanout 3 --time-range month xyz developments 2026",
            ),
            (
                "what happened today",
                json!({"web": true}),
                "mios-web-search -n 8 --fanout 3 what happened today",
            ),
        ] {
            check(Run {
                label: query,
                query,
                given,
                client: june.clone(),
                calls: &[call],
                ..Run::default()
            })
            .await;
        }

        let gap = |period: &str| {
            format!(
                "I couldn't verify substantive, dated article evidence for this news request. The retrieved results \
                 are insufficient for a factual news summary. No explicit date interval was specified; the search \
                 used the configured {period} period."
            )
        };
        for (period, call) in [
            (
                "month",
                "mios-web-search -n 8 --fanout 3 --time-range month xyz developments 2026",
            ),
            (
                "week",
                "mios-web-search -n 8 --fanout 3 --time-range week xyz developments 2026",
            ),
        ] {
            check(Run {
                label: &format!("news of the {period} without a dated article"),
                query: "xyz developments",
                given: json!({"news": true}),
                client: june.clone(),
                env: &[
                    ("MIOS_WEB_RESEARCH_RECENCY_RANGE", period),
                    ("MIOS_WEB_RESEARCH_USE_NEWS_CATEGORY", "false"),
                    ("MIOS_WEB_RESEARCH_CRAWL_MAX", "0"),
                ],
                calls: &[
                    "mios-web-extract -n 3000 https://cats.test/a",
                    "mios-web-extract -n 3000 https://news.test/",
                    call,
                ],
                found: json!({
                    "_news_answer": gap(period), "_news_evidence": [], "_web_sources": "",
                    "_web_stats": {"sources": 0, "real": 0, "examined": 2, "rejected": 2},
                }),
                ..Run::default()
            })
            .await;
        }

        // What the extractor makes of six pages: only the first is an article of the day it was published.
        let today = "2026-11-03";
        let prose = "The fictional research team published a detailed measurement report. The event described in the \
                     report occurred on 2026-10-10. The source reports methods, observations and limitations. "
            .repeat(3);
        let page = |kind: &str, published: &str, modified: &str, event: &[&str], text: &str| {
            json!({"document_type": kind, "title": "Synthetic dated measurement report", "content": prose,
                   "published_date": published, "modified_date": modified, "event_dates": event,
                   "article_text": text, "fetched_at": "2026-11-03T03:00:00Z"})
        };
        let pages = [
            (
                "verified",
                page("article", today, "", &["2026-10-10"], &prose),
            ),
            (
                "old",
                page("article", "2024-01-02", today, &[today], &prose),
            ),
            ("index", page("unverified", "", "", &[], "")),
            ("loading", page("article", today, "", &[], "")),
            ("event-only", page("article", "", "", &[today], &prose)),
            (
                "future",
                page("article", "2026-11-04", "", &[today], &prose),
            ),
        ];
        let shelf = |names: &[&str]| {
            let rows: Vec<Value> = names
                .iter()
                .map(|name| {
                    json!({"url": format!("https://dated.test/reports/{name}"), "title": format!("Synthetic {name}"),
                           "publishedDate": today, "content": "Search result only; not article proof."})
                })
                .collect();
            let mut pages = pages.to_vec();
            pages.push(("synthetic reports 2026", json!({ "results": rows })));
            pages
        };
        let env = [
            ("MIOS_WEB_RESEARCH_RECENCY_RANGE", "day"),
            ("MIOS_WEB_RESEARCH_USE_NEWS_CATEGORY", "true"),
            ("MIOS_WEB_RESEARCH_CRAWL_MAX", "0"),
            ("MIOS_WEB_RESEARCH_FETCH_N", "6"),
            ("MIOS_WEB_RESEARCH_MIN_CHARS", "300"),
            ("MIOS_WEB_RESEARCH_MAX_ATTEMPTS", "5"),
        ];
        let verified = "https://dated.test/reports/verified";
        let excerpt = prose.trim();
        check(Run {
            label: "only the article published today is quoted, and no judge is asked",
            query: "synthetic reports",
            given: json!({"intent": "chat", "news": true}),
            client: json!({"date": today}),
            env: &env,
            pages: shelf(&["verified", "old", "index", "loading", "event-only", "future"]),
            calls: &[
                "mios-web-extract -n 3000 https://dated.test/reports/event-only",
                "mios-web-extract -n 3000 https://dated.test/reports/future",
                "mios-web-extract -n 3000 https://dated.test/reports/index",
                "mios-web-extract -n 3000 https://dated.test/reports/loading",
                "mios-web-extract -n 3000 https://dated.test/reports/old",
                "mios-web-extract -n 3000 https://dated.test/reports/verified",
                "mios-web-search -n 8 --fanout 3 --news --time-range day synthetic reports 2026",
            ],
            sources: &[("Synthetic dated measurement report", verified)],
            found: json!({
                "_news_evidence": [{
                    "title": "Synthetic dated measurement report", "url": verified, "published_date": today,
                    "published_at": today, "publication_timezone": "", "fetched_at": "2026-11-03T03:00:00Z",
                    "modified_date": "", "event_dates": ["2026-10-10"], "excerpt": excerpt,
                    "evidence_kind": "dated-article-excerpt",
                }],
                "_news_answer": format!(
                    "Dated source excerpts (publication dates shown):\n\n- [Synthetic dated measurement \
                     report]({verified}) — published {today}.\n  > {excerpt}\n\nPublication dates describe the \
                     reports; they do not establish when the quoted events occurred. No explicit date interval was \
                     specified; the search used the configured day period."
                ),
                "_news_evidence_rejected": {"outside-publication-window": 2, "not-article": 1,
                    "insufficient-article-prose": 1, "unverified-publication-date-or-timezone": 1},
                "_web_stats": {"sources": 1, "real": 1, "examined": 6, "rejected": 5},
                "_web_sources": format!(
                    "[1] Synthetic dated measurement report ({verified})\nPublished: {today}\n\
                     Event dates are separate: ['2026-10-10']\n{excerpt}"
                ),
            }),
            ..Run::default()
        })
        .await;
        check(Run {
            label: "without a dated article the gap is stated",
            query: "synthetic reports",
            given: json!({"intent": "chat", "news": true}),
            client: json!({"date": today}),
            env: &env,
            pages: shelf(&["old", "index", "loading"]),
            calls: &[
                "mios-web-extract -n 3000 https://dated.test/reports/index",
                "mios-web-extract -n 3000 https://dated.test/reports/loading",
                "mios-web-extract -n 3000 https://dated.test/reports/old",
                "mios-web-search -n 8 --fanout 3 --news --time-range day synthetic reports 2026",
            ],
            found: json!({
                "_news_answer": gap("day"), "_news_evidence": [], "_web_sources": "",
                "_web_stats": {"sources": 0, "real": 0, "examined": 3, "rejected": 3},
            }),
            ..Run::default()
        })
        .await;

        let thin = json!({"content": "thin"});
        for (label, env, url, deep_pages, text, engine, document) in [
            (
                "a slow reader is given up",
                [("MIOS_WEB_RESEARCH_FETCH_TIMEOUT_S", "0.3")],
                "https://slow.test/a",
                0,
                "",
                "read",
                None,
            ),
            (
                "a missing reader is skipped",
                [("PATH", "/nonexistent")],
                "https://slow.test/a",
                0,
                "",
                "read",
                None,
            ),
            (
                "a nested page text is found and loses its control characters",
                [("MIOS_WEB_RESEARCH_CRAWL_TIMEOUT_S", "20")],
                "https://nest.test/a",
                1,
                PROSE,
                "deep-crawl",
                Some(&thin),
            ),
            (
                "a reader given up takes its own helper with it",
                [("MIOS_WEB_RESEARCH_CRAWL_TIMEOUT_S", "2")],
                "https://slow.test/b",
                1,
                "thin",
                "read",
                Some(&thin),
            ),
        ] {
            let tools = tools(&env, &[]);
            let limits = tools.app.part::<Settings>();
            let reader = Reader {
                app: &tools.app,
                limits: &limits,
                documents: Mutex::default(),
                crawl_budget: AtomicI64::new(deep_pages),
            };
            let started = std::time::Instant::now();
            let page = Fetched {
                text: text.into(),
                engine: engine.into(),
                links: vec![],
            };
            assert_eq!(reader.fetch(url).await, page, "{label}");
            assert!(started.elapsed() < Duration::from_secs(10), "{label}");
            assert_eq!(reader.document(url).as_ref(), document, "{label}");
            let Ok(helper) = std::fs::read_to_string(tools.dir.path().join("helper")) else {
                assert_ne!(url, "https://slow.test/b", "{label}");
                continue;
            };
            let stat = format!("/proc/{}/stat", helper.trim());
            // Gone, or dead and waiting for whoever inherits it.
            let ended = async {
                while std::fs::read_to_string(&stat).is_ok_and(|stat| !stat.contains(") Z ")) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            let ended = tokio::time::timeout(Duration::from_secs(10), ended).await;
            assert!(ended.is_ok(), "the helper still runs: {label}");
        }

        // Each row goes on from the turns the rows before it left; "" is the conversation without a turn id.
        type Step<'a> = (&'a str, &'a str, fn(&Arc<App>), &'a [(&'a str, &'a str)]);
        let steps: [Step; 9] = [
            (
                "a conversation keeps one source per article",
                "",
                |app| {
                    assert_eq!(src_turn_key(), "chat-xyz");
                    src_turn_init(app);
                    let items = json!([
                        {"title": "Story One", "url": "https://example.com/article-one"},
                        {"title": "Home", "url": "https://example.com/"},
                        {"title": "junk", "url": "not-a-url"},
                        {"title": "Story One dup", "url": "https://example.com/article-one"},
                    ]);
                    src_record(app, &items);
                },
                &[("Story One", "https://example.com/article-one")],
            ),
            (
                "an address without a host is no source",
                "never opened",
                |app| {
                    ctx::set(Sources::default());
                    let items = json!([{"title": "Broken", "url": "http:///go/v1/bad"},
                                       {"title": "Good", "url": "https://example.org/good"}]);
                    src_record(app, &items);
                },
                &[("Good", "https://example.org/good")],
            ),
            (
                "the list below an answer is read",
                "",
                |app| {
                    src_turn_init(app);
                    src_record_from_text(app, "answer body\n\n**Sources:**\n1. Title A — https://site.test/a\n2. Title B — https://site.test/b\n");
                },
                &[
                    ("Title A", "https://site.test/a"),
                    ("Title B", "https://site.test/b"),
                ],
            ),
            (
                "listed sources win over the text",
                "",
                |app| {
                    src_turn_init(app);
                    let listed = json!({"mios_sources": [{"title": "Struct", "url": "https://site.test/structured"}]});
                    harvest_sub_sources(app, &listed, "ignored https://site.test/ignored");
                },
                &[("Struct", "https://site.test/structured")],
            ),
            (
                "every shape of source is read",
                "one",
                |app| {
                    src_turn_init(app);
                    let items = json!([
                        {"title": "Home", "url": "https://example.com/"},
                        {"title": "junk", "url": "not-a-url"}, "junk",
                        {"name": "Story", "link": "https://example.com/one\\)."},
                        {"title": "again", "url": "https://example.com/one"},
                    ]);
                    src_record(app, &items);
                },
                &[("Story", "https://example.com/one")],
            ),
            (
                "a sub-agent adds to its turn, up to the limit",
                "one",
                |app| {
                    harvest_sub_sources(app, &json!({}), "body\n\n**Sources:**\n1. Two — https://site.test/two\n2. Three -- https://site.test/three\n");
                },
                &[
                    ("Story", "https://example.com/one"),
                    ("Two", "https://site.test/two"),
                ],
            ),
            ("a second turn is empty", "two", src_turn_init, &[]),
            ("a third turn is empty", "three", src_turn_init, &[]),
            ("the oldest turn is forgotten", "one", |_| (), &[]),
        ];
        let app = App::for_test("[dispatch]\nmax_sources = 2\nsources_registry_cap = 2", &[]);
        for (label, turn, work, expected) in steps {
            let collected = ctx::scope(async {
                ctx::set(ConvKey("chat-xyz".into()));
                ctx::set(SrcTurn(turn.into()));
                work(&app);
                src_collected(&app)
            });
            assert_eq!(collected.await, refs(expected), "{label}");
        }
    }
}
