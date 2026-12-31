// AI-hint: Counts and truncates text in model tokens with the configured tokenizer (about four characters a token without one), and shapes OpenAI usage objects.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/tokenize.py, src/mios-rs/mios-agent-pipe/src/context/compact.rs, automation/72-hermes-agent.sh
use crate::{
    app::{App, Part},
    info,
    kernel::config::{env_set, env_str},
    py, warning,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use fancy_regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};

const CHARS_PER_TOKEN: usize = 4;

/// The token counter chosen by MIOS_TOKENIZER_BACKEND, _ENCODING, _PATH and _CACHE_DIR.
/// Building it does what server.py did with make_backend and set_backend.
pub struct Tokenizer {
    /// None estimates from the length of the text.
    vocabulary: Option<Vocabulary>,
}

impl Part for Tokenizer {
    fn build(app: &App) -> Self {
        let kind = env_str(app, "MIOS_TOKENIZER_BACKEND", "tiktoken")
            .trim()
            .to_lowercase();
        let loaded = match kind.as_str() {
            "" | "heuristic" => return Tokenizer { vocabulary: None },
            "tiktoken" | "openai" | "bpe" => configured_vocabulary(app),
            "hf" | "huggingface" | "tokenizers" => {
                Err("reading a tokenizer.json is not supported".to_owned())
            }
            _ => Err("no such backend".to_owned()),
        };
        match &loaded {
            Ok(_) => info!("tokenizer backend {kind} installed"),
            Err(why) => {
                warning!("tokenizer_backend={kind:?} unavailable ({why}) -- using the heuristic")
            }
        }
        Tokenizer {
            vocabulary: loaded.ok(),
        }
    }
}

/// A published vocabulary: the name of its file in the cache, that file's SHA-256, and the pattern
/// that splits text into the pieces it encodes one by one.
struct Encoding {
    file: &'static str,
    sha256: &'static str,
    pattern: &'static str,
}

const R50K_PATTERN: &str =
    r"'(?:[sdmt]|ll|ve|re)| ?\p{L}++| ?\p{N}++| ?[^\s\p{L}\p{N}]++|\s++$|\s+(?!\S)|\s";
const CL100K_PATTERN: &str = r"'(?i:[sdmt]|ll|ve|re)|[^\r\n\p{L}\p{N}]?+\p{L}++|\p{N}{1,3}+| ?[^\s\p{L}\p{N}]++[\r\n]*+|\s++$|\s*[\r\n]|\s+(?!\S)|\s";
const O200K_PATTERN: &str = concat!(
    r"[^\r\n\p{L}\p{N}]?[\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}]*[\p{Ll}\p{Lm}\p{Lo}\p{M}]+(?i:'s|'t|'re|'ve|'m|'ll|'d)?",
    r"|[^\r\n\p{L}\p{N}]?[\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}]+[\p{Ll}\p{Lm}\p{Lo}\p{M}]*(?i:'s|'t|'re|'ve|'m|'ll|'d)?",
    r"|\p{N}{1,3}| ?[^\s\p{L}\p{N}]+[\r\n/]*|\s*[\r\n]+|\s+(?!\S)|\s+",
);

fn encoding(name: &str) -> Option<Encoding> {
    let (file, sha256, pattern) = match name {
        "r50k_base" => (
            "0ea1e91bbb3a60f729a8dc8f777fd2fc07cd8df4",
            "306cd27f03c1a714eca7108e03d66b7dc042abe8c258b44c199a7ed9838dd930",
            R50K_PATTERN,
        ),
        "p50k_base" | "p50k_edit" => (
            "ec7223a39ce59f226a68acc30dc1af2788490e15",
            "94b5ca7dff4d00767bc256fdd1b27e5b17361d7b8a5f968547f9f23eb70d2069",
            R50K_PATTERN,
        ),
        "cl100k_base" => (
            "9b5ad71b2ce5302211f9c61530b329a4922fc6a4",
            "223921b76ee99bde995b7ff738513eef100fb51d18c93597a113bcffe865b2a7",
            CL100K_PATTERN,
        ),
        "o200k_base" | "o200k_harmony" => (
            "fb374d419588a4632f3f557e76b4b70aebbca790",
            "446a9538cb6c348e3516120d7c08b09f57c36495e2acfffe59a5bf8b0cfb1a2d",
            O200K_PATTERN,
        ),
        _ => return None,
    };
    Some(Encoding {
        file,
        sha256,
        pattern,
    })
}

fn configured_vocabulary(app: &App) -> Result<Vocabulary, String> {
    let name = env_set(app, "MIOS_TOKENIZER_ENCODING").ok_or("no encoding is configured")?;
    let encoding = encoding(&name).ok_or_else(|| format!("unknown encoding {name:?}"))?;
    let dir = env_set(app, "TIKTOKEN_CACHE_DIR")
        .or_else(|| env_set(app, "MIOS_TOKENIZER_CACHE_DIR"))
        .or_else(|| env_set(app, "DATA_GYM_CACHE_DIR"))
        .map_or_else(
            || std::env::temp_dir().join("data-gym-cache"),
            PathBuf::from,
        );
    Vocabulary::load(&dir, &encoding)
}

/// Byte-pair encoding: the rank of every token's bytes. The lowest rank merges first.
struct Vocabulary {
    split: Regex,
    ranks: HashMap<Vec<u8>, u32>,
}

impl Vocabulary {
    /// The cached file of `encoding`. It is only ever read, never fetched.
    fn load(dir: &Path, encoding: &Encoding) -> Result<Vocabulary, String> {
        let path = dir.join(encoding.file);
        let data = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let digest: String = Sha256::digest(&data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if digest != encoding.sha256 {
            return Err(format!("{}: checksum mismatch", path.display()));
        }
        let ranks = data
            .split(|b| *b == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| {
                let (token, rank) = std::str::from_utf8(line).ok()?.trim_end().split_once(' ')?;
                Some((STANDARD.decode(token).ok()?, rank.parse().ok()?))
            })
            .collect::<Option<_>>()
            .ok_or_else(|| format!("{}: malformed line", path.display()))?;
        Ok(Vocabulary {
            split: Regex::new(encoding.pattern).map_err(|e| e.to_string())?,
            ranks,
        })
    }

    /// Where each token of `text` ends, in bytes; None when the text cannot be split. Markers such
    /// as `<|endoftext|>` are ordinary text.
    fn token_ends(&self, text: &str) -> Option<Vec<usize>> {
        let mut ends = Vec::new();
        for piece in self.split.find_iter(text) {
            let piece = piece.ok()?;
            let bytes = piece.as_str().as_bytes();
            if self.ranks.contains_key(bytes) {
                ends.push(piece.end());
            } else {
                self.merge(bytes, piece.start(), &mut ends);
            }
        }
        Some(ends)
    }

    /// Merge the neighbours of lowest rank, leftmost first, until none is a token.
    fn merge(&self, piece: &[u8], offset: usize, ends: &mut Vec<usize>) {
        // Part `i` is `piece[i..next[i]]`; a part merged into the one before it has `next` 0.
        let mut next: Vec<usize> = (1..=piece.len()).collect();
        let mut prev: Vec<usize> = (0..piece.len()).map(|i| i.saturating_sub(1)).collect();
        let pair = |start: usize, end: usize| {
            let rank = *self.ranks.get(&piece[start..end])?;
            Some(Reverse((rank, start, end)))
        };
        let mut pairs: BinaryHeap<_> = (2..=piece.len())
            .filter_map(|end| pair(end - 2, end))
            .collect();
        while let Some(Reverse((_, start, end))) = pairs.pop() {
            let middle = next[start];
            if middle == 0 || middle == piece.len() || next[middle] != end {
                continue;
            }
            next[start] = end;
            next[middle] = 0;
            if end < piece.len() {
                prev[end] = start;
                pairs.extend(pair(start, next[end]));
            }
            if start > 0 {
                pairs.extend(pair(prev[start], end));
            }
        }
        let mut at = 0;
        while at < piece.len() {
            at = next[at];
            ends.push(offset + at);
        }
    }
}

impl Tokenizer {
    fn token_ends(&self, text: &str) -> Option<Vec<usize>> {
        self.vocabulary.as_ref()?.token_ends(text)
    }
}

pub fn count_text(app: &Arc<App>, text: &str) -> i64 {
    let count = app
        .part::<Tokenizer>()
        .token_ends(text)
        .map_or_else(|| py::len(text) / CHARS_PER_TOKEN, |ends| ends.len());
    i64::try_from(count).unwrap_or(i64::MAX)
}

/// `tools` is the request's `tools` value; None, null and an empty list count nothing.
pub fn count_messages(app: &Arc<App>, messages: &[Value], tools: Option<&Value>) -> i64 {
    let mut text = String::new();
    for message in messages.iter().filter_map(Value::as_object) {
        match message.get("content") {
            Some(parts @ Value::Array(_)) => text.push_str(&py::dumps(parts)),
            Some(content) => text.push_str(&py::str_or_empty(content)),
            None => {}
        }
        for key in ["tool_calls", "function_call"] {
            if let Some(calls) = message.get(key).filter(|v| py::truthy(v)) {
                text.push_str(&py::dumps(calls));
            }
        }
    }
    if let Some(tools) = tools.filter(|v| py::truthy(v)) {
        text.push_str(&py::dumps(tools));
    }
    count_text(app, &text)
}

/// At most about `max_tokens` tokens of `text`; trailing space is removed only when it is cut.
pub fn truncate_to_tokens(app: &Arc<App>, text: &str, max_tokens: i64) -> String {
    let limit = usize::try_from(max_tokens).unwrap_or(0);
    let cut = match app.part::<Tokenizer>().token_ends(text) {
        Some(ends) if ends.len() <= limit => return text.to_owned(),
        Some(ends) => {
            let end = limit.checked_sub(1).map_or(0, |last| ends[last]);
            // A token can end inside a character.
            String::from_utf8_lossy(&text.as_bytes()[..end])
        }
        None if py::len(text) / CHARS_PER_TOKEN <= limit => return text.to_owned(),
        None => py::head(text, limit.saturating_mul(CHARS_PER_TOKEN)).into(),
    };
    // Python's rstrip also counts the four separator controls as space.
    cut.trim_end_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
        .to_owned()
}

/// Every field OpenAI clients expect; null or a non-object gives all zeros.
pub fn normalize_usage(usage: &Value) -> Value {
    let count = |key: &str| {
        usage
            .get(key)
            .filter(|v| py::truthy(v))
            .cloned()
            .unwrap_or_else(|| json!(0))
    };
    let details = |key: &str, field: &str| match usage.get(key) {
        Some(Value::Object(known)) => {
            let mut known = known.clone();
            known.entry(field).or_insert(json!(0));
            Value::Object(known)
        }
        _ => json!({ field: 0 }),
    };
    let (prompt, completion, mut total) = (
        count("prompt_tokens"),
        count("completion_tokens"),
        count("total_tokens"),
    );
    if !py::truthy(&total) {
        total = match (prompt.as_i64(), completion.as_i64()) {
            (Some(p), Some(c)) => json!(p.saturating_add(c)),
            _ => json!(py::float(&prompt).unwrap_or(0.0) + py::float(&completion).unwrap_or(0.0)),
        };
    }
    json!({
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": total,
        "prompt_tokens_details": details("prompt_tokens_details", "cached_tokens"),
        "completion_tokens_details": details("completion_tokens_details", "reasoning_tokens"),
    })
}

/// The usage of the exchange the client sees, at least one token each way; not the sum of the
/// model calls behind it.
pub fn usage_estimate(app: &Arc<App>, prompt: &str, completion: &str) -> Value {
    normalize_usage(&json!({
        "prompt_tokens": count_text(app, prompt).max(1),
        "completion_tokens": count_text(app, completion).max(1),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heuristic() -> Arc<App> {
        App::for_test("", &[("MIOS_TOKENIZER_BACKEND", " Heuristic ")])
    }

    /// An App whose cached vocabulary is every byte and then `merged`, in the published file format.
    fn with_vocabulary(merged: &[&str]) -> Arc<App> {
        let bytes = (0..=255u8).map(|b| vec![b]);
        let tokens = bytes.chain(merged.iter().map(|t| t.as_bytes().to_vec()));
        let line = |(rank, token)| format!("{} {rank}\n", STANDARD.encode::<Vec<u8>>(token));
        let data: String = tokens.enumerate().map(line).collect();
        let digest = Sha256::digest(&data);
        let digest: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("words"), data).unwrap();
        let encoding = Encoding {
            file: "words",
            sha256: digest.leak(),
            pattern: CL100K_PATTERN,
        };
        let app = App::for_test("", &[]);
        app.preset(Tokenizer {
            vocabulary: Some(Vocabulary::load(dir.path(), &encoding).unwrap()),
        });
        app
    }

    #[test]
    fn a_vocabulary_or_the_estimate_counts_and_cuts_as_the_python_did() {
        let words = with_vocabulary(&[
            "he", "ll", "hell", "hello", " w", "or", " wor", "ld", " world", "aa", "aaaa", "aaa",
            "日", "!!", "'ll", "ab",
        ]);
        let (bytes, guess) = (with_vocabulary(&[]), heuristic());
        let hello = "hello world ".repeat(17);
        let (xs, ys, ab) = ("x".repeat(1000), "y".repeat(5000), "a b ".repeat(100));
        #[rustfmt::skip]
        let cases = [
            // As the reference library does.
            ("two words", &words, "hello world", 2, 4, "hello world"),
            ("one of them", &words, "hello world", 2, 1, "hello"),
            ("none of them", &words, "hello world", 2, 0, ""),
            ("capitals", &words, "HELLO'LL 12345\r\n  x", 19, 4, "HELL"),
            ("merges", &words, "aaaaaaaaaaa", 3, 4, "aaaaaaaaaaa"),
            ("half a character", &words, "日本🎉 <|endoftext|>", 24, 4, "日\u{fffd}"),
            ("lines", &words, "ababba  \n\n ", 9, 4, "ababba"),
            ("no words", &words, "", 0, 4, ""),
            ("a token a byte", &bytes, "hello", 5, 10, "hello"),
            ("cut to the token", &bytes, "hello world", 11, 5, "hello"),
            ("under the limit", &bytes, "hi", 2, 10, "hi"),
            ("estimated", &guess, &hello, 51, 1, "hell"),
            ("nothing", &guess, "", 0, 0, ""),
            ("50 tokens", &guess, &xs, 250, 50, &xs[..200]),
            ("0 tokens", &guess, &xs, 250, 0, ""),
            ("1500 characters", &guess, &ys, 1250, 375, &ys[..1500]),
            ("short", &guess, "short", 1, 100, "short"),
            ("cut after a space", &guess, &ab, 100, 10, &ab[..39]),
            ("a separator control", &guess, "ab \x1c cdé fg hij", 3, 1, "ab"),
            ("exactly the limit", &guess, "éé  éé", 1, 1, "éé  éé"),
            ("a space left alone", &guess, "x ", 0, 0, "x "),
            ("below zero", &guess, "xyzw ", 1, -3, ""),
        ];
        for (label, app, text, count, limit, cut) in cases {
            assert_eq!(count_text(app, text), count, "{label}");
            assert_eq!(truncate_to_tokens(app, text, limit), cut, "{label}");
        }

        for name in ["r50k_base", "p50k_base", "cl100k_base", "o200k_base"] {
            let pattern = Regex::new(encoding(name).unwrap().pattern);
            assert!(pattern.is_ok(), "{name}");
        }
        // Whatever cannot be used gives the estimate.
        const BACKEND: &str = "MIOS_TOKENIZER_BACKEND";
        const ENCODING: &str = "MIOS_TOKENIZER_ENCODING";
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().to_str().unwrap();
        let file = encoding("cl100k_base").unwrap().file;
        std::fs::write(dir.path().join(file), "YQ== 0\n").unwrap();
        let own_cache = [
            (ENCODING, "cl100k_base"),
            ("MIOS_TOKENIZER_CACHE_DIR", cache),
        ];
        // The library's own variable comes first.
        let library_cache = [
            (ENCODING, "cl100k_base"),
            ("MIOS_TOKENIZER_CACHE_DIR", "/nonexistent"),
            ("TIKTOKEN_CACHE_DIR", cache),
        ];
        #[rustfmt::skip]
        let unusable = [
            (&[][..], None),
            (&own_cache, Some("checksum mismatch")),
            (&[(ENCODING, "o200k_base"), ("TIKTOKEN_CACHE_DIR", cache)], None),
            (&library_cache, Some("checksum mismatch")),
            (&[(BACKEND, "hf")], None),
            (&[(BACKEND, "no_such_backend")], None),
            (&[(BACKEND, "tiktoken"), (ENCODING, "")], Some("no encoding is configured")),
            (&[(ENCODING, "x")], Some("unknown encoding \"x\"")),
        ];
        for (env, why) in unusable {
            let app = App::for_test("", env);
            assert_eq!(count_text(&app, &"é".repeat(43)), 10, "{env:?}");
            if let Some(why) = why {
                let error = configured_vocabulary(&app).err().unwrap();
                let whole = error == why || why == "checksum mismatch";
                assert!(whole && error.ends_with(why), "{env:?}: {error}");
            }
        }
    }

    #[test]
    fn messages_are_counted_whole_and_usage_always_has_every_field() {
        let (bytes, guess) = (with_vocabulary(&[]), heuristic());
        let tools = json!([{"type": "function", "function": {"name": "x"}}]);
        let mixed = json!([
            {"role": "user", "content": "a".repeat(40)},
            {"content": []},
            {"content": {"k": null}},
            "skip",
            {"content": null, "tool_calls": [{"id": "é", "n": 1.5}]},
            {"content": 7, "function_call": {"name": "f"}},
        ]);
        let arguments = format!("{{\"query\": \"{}\"}}", "a".repeat(400));
        let search = json!({"id": "1", "function": {"name": "web_search", "arguments": arguments}});
        let (long, short) = ("a".repeat(40), "b".repeat(12));
        let two = |a: &str, b: &str| json!([{"role": "user", "content": a}, {"role": "assistant", "content": b}]);
        let hi = json!([{"role": "assistant", "content": "hi"}]);
        let calls = json!([{"role": "assistant", "content": "hi", "tool_calls": [search]}]);
        #[rustfmt::skip]
        let chats = [
            // 144 and 95 characters.
            ("every shape and a tool", &guess, mixed.clone(), Some(&tools), 36),
            ("every shape", &guess, mixed, None, 23),
            ("two messages and a tool", &guess, two(&long, &short), Some(&tools), 25),
            ("two messages", &guess, two(&long, &short), None, 13),
            ("nothing", &guess, json!([]), None, 0),
            ("nothing and no tools", &guess, json!([]), Some(&json!([])), 0),
            ("a short one", &guess, hi, None, 0),
            ("a tool call", &guess, calls, None, 121),
            ("with the vocabulary", &bytes, two("abc", "de"), None, 5),
        ];
        for (label, app, messages, tools, count) in chats {
            let messages = messages.as_array().unwrap();
            assert_eq!(count_messages(app, messages, tools), count, "{label}");
        }

        let empty = r#"{"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0, "prompt_tokens_details": {"cached_tokens": 0}, "completion_tokens_details": {"reasoning_tokens": 0}}"#;
        let told = json!({
            "prompt_tokens": 3, "completion_tokens": null,
            "prompt_tokens_details": {"audio_tokens": 1},
            "completion_tokens_details": {"reasoning_tokens": 9},
        });
        let filled = r#"{"prompt_tokens": 3, "completion_tokens": 0, "total_tokens": 3, "prompt_tokens_details": {"audio_tokens": 1, "cached_tokens": 0}, "completion_tokens_details": {"reasoning_tokens": 9}}"#;
        for (usage, expected) in [(Value::Null, empty), (json!([1]), empty), (told, filled)] {
            assert_eq!(py::dumps(&normalize_usage(&usage)), expected, "{usage}");
        }
        for (usage, total) in [
            (
                json!({"prompt_tokens": 2, "completion_tokens": 5, "total_tokens": 11}),
                json!(11),
            ),
            (
                json!({"prompt_tokens": 1.5, "completion_tokens": 2}),
                json!(3.5),
            ),
        ] {
            assert_eq!(normalize_usage(&usage)["total_tokens"], total, "{usage}");
        }
        for (prompt, completion, counts) in [("", "", [1, 1, 2]), (&*long, &*short, [10, 3, 13])] {
            let usage = usage_estimate(&guess, prompt, completion);
            let keys = ["prompt_tokens", "completion_tokens", "total_tokens"];
            assert_eq!(keys.map(|key| &usage[key]), counts, "{prompt:?}");
        }
    }
}
