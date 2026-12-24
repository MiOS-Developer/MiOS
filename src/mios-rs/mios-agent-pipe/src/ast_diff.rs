// AI-hint: Compares two versions of a source file by structure, flags risky patterns, and holds the two-role review votes that allow a merge.
// AI-related: usr/lib/mios/agent-pipe/mios_ast_diff.py, tests/test-ast-diff-peer-review.sh
mod python;

use std::{
    borrow::Cow,
    collections::HashMap,
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
};

use regex::{Captures, Regex};
use serde_json::{json, Map, Value};

use crate::{
    app::{App, Part},
    argval, py,
};

// Where case does not matter, Python takes the dotted capital and the dotless small i for an i.
static SECURITY_PATTERNS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    [
        (
            r"\b(?:eval|exec)[\s\x1c-\x1f]*\(",
            "Dynamic code execution via eval/exec",
        ),
        (
            r"\b(?:system|popen|subprocess\.call|os\.spawn)[\s\x1c-\x1f]*\(",
            "Direct shell command execution",
        ),
        (
            r#"(?i)\b(?:password|passwd|secret|ap[iİı]_key|token)[\s\x1c-\x1f]*=[\s\x1c-\x1f]*['"][^'"]{6,}['"]"#,
            "Potential plaintext secret/credential literal",
        ),
        (
            r"(?i)\b(?:SELECT|[iİı]NSERT|UPDATE|DELETE)\b.*?\+[\s\x1c-\x1f]*[a-zA-Z_İı]",
            "Potential SQL injection query concatenation",
        ),
        (
            r"\b(?:strcpy|strcat|sprintf|gets)[\s\x1c-\x1f]*\(",
            "Unsafe C string buffer manipulation (strcpy/strcat/sprintf/gets)",
        ),
        (r"\bunsafe[\s\x1c-\x1f]*\{", "Rust unsafe block introduced"),
    ]
    .into_iter()
    .filter_map(|(pattern, risk)| Some((Regex::new(pattern).ok()?, risk)))
    .collect()
});

/// The characters the pattern crate and Python class differently: `extra` is part of a word only here, `missing`
/// only in Python.
static WORD_DIFFERENCES: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?P<extra>[\w--[\p{L}\p{N}_]])|(?P<missing>[\p{N}--\w])").ok());

/// The text with each such character replaced by one of the same length that both class as Python does.
fn python_words(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        return text.into();
    }
    WORD_DIFFERENCES.as_ref().map_or(text.into(), |odd| {
        odd.replace_all(text, |found: &Captures| {
            let extra = found.name("extra").is_some();
            match (found[0].len(), extra) {
                (2, true) => "\u{a1}",
                (2, false) => "\u{aa}",
                (3, true) => "\u{2010}",
                (3, false) => "\u{904}",
                (_, true) => "\u{1f600}",
                (_, false) => "\u{10000}",
            }
        })
    })
}

/// The tokens of every language but Python, by group name; `skip` is whitespace as Python counts it.
static TOKENS: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?P<string>"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`[\s\S]*?`)"#,
        r"|(?P<number>\b0x[0-9a-fA-F]+\b|\b\d+(?:\.\d+)?(?:[eE][+-]?\d+)?\b)",
        r"|(?P<keyword>\b(?:fn|func|def|function|class|struct|impl|let|const|var|mut|type|interface|pub|public|private|return|if|else|for|while|loop|match|switch|case|break|continue|import|use|package|include)\b)",
        r"|(?P<ident>\b[a-zA-Z_][a-zA-Z0-9_]*\b)",
        r"|(?P<op>==|!=|<=|>=|=>|->|::|\+=|-=|\*=|/=|&&|\|\||[+\-*/%<>=!&|^~])",
        r"|(?P<punct>[{}\[\](),;:])",
        r"|(?P<skip>[\s\x1c-\x1f]+)",
        r"|(?P<misc>.)",
    ))
    .ok()
});
const TOKEN_KINDS: [&str; 7] = [
    "string", "number", "keyword", "ident", "op", "punct", "misc",
];

/// How deep a tree may go: where the Python service ran out of stack comparing it.
const MAX_DEPTH: usize = 498;
/// Room for the parser's recursion at that depth, more than an async worker thread has.
const PARSER_STACK: usize = 64 << 20;
const TOO_DEEP: &str = "the code nests too deeply to compare";

/// One node of a tree listed parent first: its depth and its "kind:value" text.
type Row = (usize, String);

/// Drops comments outside quoted text; an unterminated block comment is kept.
fn strip_comments(code: &str, rust: bool) -> String {
    let code: Vec<char> = code.chars().collect();
    let next_is = |at: usize, c: char| code.get(at + 1) == Some(&c);
    let mut out = String::with_capacity(code.len());
    let mut at = 0;
    while let Some(&c) = code.get(at) {
        let start = at;
        if matches!(c, '"' | '\'' | '`') {
            at += 1;
            let lifetime = rust
                && c == '\''
                && code.get(at).is_some_and(|n| py::is_alpha(*n) || *n == '_')
                && !next_is(at, '\'');
            while let Some(end) = code.get(at).filter(|_| !lifetime) {
                at += if *end == '\\' { 2 } else { 1 };
                if *end == c {
                    break;
                }
            }
        } else if c == '/' && next_is(at, '*') {
            let end = code[at + 2..].windows(2).position(|w| w == ['*', '/']);
            match end {
                None => at = code.len(),
                Some(end) => {
                    out.push(' ');
                    at += end + 4;
                    continue;
                }
            }
        } else if c == '/' && next_is(at, '/') {
            while code.get(at).is_some_and(|c| *c != '\n') {
                at += 1;
            }
            continue;
        } else {
            at += 1;
        }
        out.extend(&code[start..at.min(code.len())]);
    }
    out
}

/// A tree of brackets, declarations and tokens for the languages without a parser here.
fn generic_rows(code: &str, lang: &str) -> Result<Vec<Row>, String> {
    let code = strip_comments(&code.replace("\r\n", "\n"), lang == "rust");
    let tokens = TOKENS
        .as_ref()
        .ok_or("the token pattern does not compile")?;
    let words = python_words(&code);
    let mut found = tokens.captures_iter(&words).filter_map(|token| {
        TOKEN_KINDS
            .iter()
            .find_map(|kind| Some((*kind, code[token.name(kind)?.range()].to_owned())))
    });
    let mut rows = vec![(1, format!("{lang}_program:None"))];
    let mut depth = 2;
    let mut next = found.next();
    while let Some((kind, text)) = next {
        next = found.next();
        let row = match text.as_str() {
            "{" | "(" | "[" => format!("block_{text}:{text}"),
            "}" | ")" | "]" => {
                depth = (depth - 1).max(2);
                continue;
            }
            "fn" | "func" | "def" | "function" if next.is_some() => {
                let (_, name) = next.unwrap_or_default();
                next = found.next();
                format!("func_decl:{name}")
            }
            _ => format!("{kind}:{text}"),
        };
        if depth > MAX_DEPTH {
            return Err(TOO_DEEP.into());
        }
        rows.push((depth, row));
        depth += usize::from(matches!(text.as_str(), "{" | "(" | "["));
    }
    Ok(rows)
}

fn python_rows(code: &str) -> Result<Vec<Row>, String> {
    let parsed = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(PARSER_STACK)
            .spawn_scoped(scope, || {
                let tree = python::parse(code)?;
                let mut rows = Vec::new();
                tree.list(1, &mut rows);
                Ok(rows)
            })
            .map(|thread| thread.join())
    });
    match parsed {
        Ok(Ok(Ok(rows))) => Ok(rows),
        Ok(Ok(Err(python::Fault::Syntax(why, line)))) => {
            Ok(vec![(1, format!("syntax_error:{why} (line {line})"))])
        }
        Ok(Ok(Err(python::Fault::Refused(why)))) => Err(why.into()),
        Ok(Err(_)) => Err("the Python parser stopped unexpectedly".into()),
        Err(why) => Err(format!("the Python parser could not start: {why}")),
    }
}

/// `AstDiffEngine.compute_ast_diff`; the Python default `lang` is "python". Err when the code nests too deeply to compare.
pub fn compute_ast_diff(
    original_code: &str,
    modified_code: &str,
    lang: &str,
) -> Result<Value, String> {
    let language = lang.to_lowercase();
    let rows = |code: &str| match argval::strip(&language) {
        "python" | "py" => python_rows(code),
        other => generic_rows(code, other),
    };
    let (before, after) = (rows(original_code)?, rows(modified_code)?);
    let same_text = original_code == modified_code;
    let same_tree = before == after;
    let mutations = if same_tree {
        0
    } else {
        let changed = before.iter().zip(&after).filter(|(a, b)| a.1 != b.1);
        (before.len().abs_diff(after.len()) + changed.count()).max(1)
    };
    let scanned = python_words(modified_code);
    let risks: Vec<&str> = SECURITY_PATTERNS
        .iter()
        .filter(|(pattern, _)| pattern.is_match(&scanned))
        .map(|(_, risk)| *risk)
        .collect();
    Ok(json!({
        "language": lang,
        "has_semantic_diff": !same_tree,
        "is_purely_cosmetic": !same_text && same_tree,
        "is_textually_identical": same_text,
        "mutations_count": mutations,
        "security_risks": &risks,
        "has_security_risks": !risks.is_empty(),
        "ast_orig_nodes": before.len(),
        "ast_mod_nodes": after.len(),
    }))
}

const REQUIRED_ROLES: [&str; 2] = ["reviewer", "security_auditor"];

struct Review {
    id: Value,
    title: Value,
    language: String,
    diff: Value,
    /// Role to comment, in voting order.
    approvals: Map<String, Value>,
    rejections: Map<String, Value>,
    /// Both stay in the record once they have applied, as the Python record kept them.
    pending_roles: Option<Vec<&'static str>>,
    rejection_reason: Option<String>,
}

impl Review {
    /// The record as it stands after a vote: any rejection blocks, and both roles must approve.
    fn record(&mut self) -> Value {
        let missing: Vec<&str> = REQUIRED_ROLES
            .into_iter()
            .filter(|role| !self.approvals.contains_key(*role))
            .collect();
        let status = if !self.rejections.is_empty() {
            let roles: Value = self.rejections.keys().cloned().collect();
            self.rejection_reason = Some(format!("Rejected by: {}", py::repr(&roles)));
            "rejected"
        } else if missing.is_empty() {
            "approved"
        } else {
            self.pending_roles = Some(missing);
            "pending"
        };
        let mut record = json!({
            "review_id": self.id,
            "title": self.title,
            "language": self.language,
            "diff_result": self.diff,
            "approvals": self.approvals,
            "rejections": self.rejections,
            "status": status,
            "can_merge": status == "approved",
        });
        if let Some(roles) = &self.pending_roles {
            record["pending_roles"] = json!(roles);
        }
        if let Some(reason) = &self.rejection_reason {
            record["rejection_reason"] = json!(reason);
        }
        record
    }
}

/// What a review id is found by. Python's dict finds 1, 1.0 and true under the same key and refuses lists.
fn key(id: &Value) -> Result<String, String> {
    match id {
        Value::String(text) => Ok(format!("text {text}")),
        Value::Array(_) | Value::Object(_) => Err("a review id is a text or a number".into()),
        Value::Bool(yes) => Ok(i32::from(*yes).to_string()),
        other => Ok(py::repr(other).trim_end_matches(".0").to_owned()),
    }
}

/// `global_gate`: the open review records by review id.
#[derive(Default)]
pub struct TwoPeerReviewGate {
    reviews: Mutex<HashMap<String, Review>>,
}

impl Part for TwoPeerReviewGate {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

impl TwoPeerReviewGate {
    fn open(&self) -> MutexGuard<'_, HashMap<String, Review>> {
        self.reviews.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A `title` or `patch_id` Python counts as false gets a generated one. Returns the review record.
    pub fn create_review(
        &self,
        original_code: &str,
        modified_code: &str,
        lang: &str,
        title: Value,
        patch_id: Value,
    ) -> Result<Value, String> {
        let id = if py::truthy(&patch_id) {
            patch_id
        } else {
            format!("rev-{}", py::head(&py::uuid_hex(), 8)).into()
        };
        let mut review = Review {
            title: if py::truthy(&title) {
                title
            } else {
                format!("AST Diff Review {}", py::str(&id)).into()
            },
            language: lang.to_owned(),
            diff: compute_ast_diff(original_code, modified_code, lang)?,
            approvals: Map::new(),
            rejections: Map::new(),
            pending_roles: None,
            rejection_reason: None,
            id,
        };
        let key = key(&review.id)?;
        let record = review.record();
        self.open().insert(key, review);
        Ok(record)
    }

    /// Err for an unknown review, role or decision; otherwise the updated record.
    pub fn submit_vote(
        &self,
        review_id: &Value,
        role: &str,
        decision: &str,
        comment: Value,
    ) -> Result<Value, String> {
        let key = key(review_id)?;
        let mut reviews = self.open();
        let review = reviews
            .get_mut(&key)
            .ok_or_else(|| format!("Review session '{}' not found", py::str(review_id)))?;
        let voter = role.to_lowercase();
        let voter = argval::strip(&voter);
        if !REQUIRED_ROLES.contains(&voter) {
            return Err(format!(
                "Invalid peer review role '{role}'. Required: ['reviewer', 'security_auditor']"
            ));
        }
        let (cast, withdrawn, word) = match argval::strip(&decision.to_lowercase()) {
            "approve" | "approved" | "ok" | "yes" => {
                (&mut review.approvals, &mut review.rejections, "Approved")
            }
            "reject" | "rejected" | "block" | "no" => {
                (&mut review.rejections, &mut review.approvals, "Rejected")
            }
            _ => {
                return Err(format!(
                    "Invalid decision '{decision}'. Must be 'approve' or 'reject'."
                ))
            }
        };
        let comment = if py::truthy(&comment) {
            comment
        } else {
            word.into()
        };
        cast.insert(voter.to_owned(), comment);
        withdrawn.shift_remove(voter);
        Ok(review.record())
    }

    pub fn get_review(&self, review_id: &Value) -> Result<Value, String> {
        let key = key(review_id)?;
        self.open()
            .get_mut(&key)
            .map(Review::record)
            .ok_or_else(|| format!("Review session '{}' not found", py::str(review_id)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (before, after, language, [semantic, cosmetic], [mutations, nodes before, nodes after], risks)
    type Case<'a> = (
        &'a str,
        &'a str,
        &'a str,
        [bool; 2],
        [usize; 3],
        &'a [&'a str],
    );

    #[test]
    fn differences_are_those_the_python_engine_reported() {
        let cases: [Case; 11] = [
            (
                "def f(a, b):\n    # x\n    return a + b\n",
                "\ndef f(a, b):\n\n    return (a + b)\n",
                "python",
                [false, true],
                [0, 12, 12],
                &[],
            ),
            (
                "def f(a, b):\n    return a + b\n",
                "def f(a, b):\n    return a * b\n",
                "python",
                [true, false],
                [1, 12, 12],
                &[],
            ),
            (
                "import os\nx.a",
                "import sys\nx.b",
                "py",
                [false, true],
                [0, 8, 8],
                &[],
            ),
            (
                "x = 'a'",
                "x = eval(",
                "python",
                [true, false],
                [5, 5, 1],
                &["Dynamic code execution via eval/exec"],
            ),
            (
                "pub fn f<'a>(a: i32) -> i32 {\n    // Add\n    a + 1\n}",
                "\npub fn f<'a>(a: i32) -> i32 {\n    /* Multi\n */\n    a + 1\n}\n",
                "rust",
                [false, true],
                [0, 17, 17],
                &[],
            ),
            (
                "fn f(a: i32) { a + 0x1F }",
                "fn g(a: i32) { unsafe { a - 1.5e3 } }",
                "Rust",
                [true, false],
                [6, 10, 12],
                &["Rust unsafe block introduced"],
            ),
            (
                "func H(n string) string { return \"a // b\" + n }",
                "func H(n string) string { return \"a\" + n } // c",
                "go",
                [true, false],
                [1, 11, 11],
                &[],
            ),
            (
                "void f(char *s) {\n strncpy(d, s, 3);\n}",
                "void f(char *s) {\n strcpy(d, s); // x\n}",
                " C ",
                [true, false],
                [4, 16, 14],
                &["Unsafe C string buffer manipulation (strcpy/strcat/sprintf/gets)"],
            ),
            (
                "q = 1",
                "password = 'hunter22'\nq = \"SELECT \" + x\nos.system('ls')",
                "js",
                [true, false],
                [12, 4, 14],
                &[
                    "Direct shell command execution",
                    "Potential plaintext secret/credential literal",
                    "Potential SQL injection query concatenation",
                ],
            ),
            ("a", "a", "go", [false, false], [0, 2, 2], &[]),
            (
                "a /* open",
                "a /* open x",
                "c",
                [true, false],
                [1, 5, 6],
                &[],
            ),
        ];
        for (before, after, lang, [semantic, cosmetic], [mutations, old, new], risks) in cases {
            assert_eq!(
                compute_ast_diff(before, after, lang),
                Ok(json!({
                    "language": lang,
                    "has_semantic_diff": semantic,
                    "is_purely_cosmetic": cosmetic,
                    "is_textually_identical": before == after,
                    "mutations_count": mutations,
                    "security_risks": risks,
                    "has_security_risks": !risks.is_empty(),
                    "ast_orig_nodes": old,
                    "ast_mod_nodes": new,
                }))
            );
        }
    }

    #[test]
    fn risks_are_seen_past_separators_and_combining_marks() {
        for (code, seen) in [
            ("eval \u{1c}(x)", true),
            ("\u{301}eval(x)", true),
            ("eval\u{301}(x)", false),
            ("medieval(x)", false),
            ("\u{b2}eval(x)", false),
            ("\u{131}nsert + \u{130}", true),
            ("AP\u{130}_\u{212a}EY = 'secret'", true),
        ] {
            let diff = compute_ast_diff("", code, "js").unwrap();
            assert_eq!(diff["has_security_risks"], seen, "{code:?}");
        }
    }

    #[test]
    fn comments_go_and_quoted_comment_marks_stay() {
        for (code, rust, want) in [
            (
                "fn f<'a>(x: &'a str) { // it's\n x; }",
                true,
                "fn f<'a>(x: &'a str) { \n x; }",
            ),
            (
                "s = \"\\\" // a\"; /* b */ t",
                false,
                "s = \"\\\" // a\";   t",
            ),
            ("s = `/* a */ // b`; // c", false, "s = `/* a */ // b`; "),
            ("'\"' // a", true, "'\"' "),
        ] {
            assert_eq!(strip_comments(code, rust), want);
        }
        let open = "/* unclosed ".repeat(30_000);
        assert_eq!(strip_comments(&open, false), open);
    }

    #[test]
    fn words_end_where_they_do_for_python() {
        let nodes = |code| compute_ast_diff(code, code, "js").unwrap()["ast_orig_nodes"].clone();
        for (code, want) in [
            ("a\u{b2}", 3),
            ("a\u{200d}b", 4),
            ("1\u{bd}if", 5),
            ("ab \u{301}", 3),
        ] {
            assert_eq!(nodes(code), want, "{code:?}");
        }
        assert_eq!(strip_comments("'\u{345} // a", true), "'\u{345} // a");
    }

    #[test]
    fn code_nested_past_the_limit_is_an_error_not_a_crash() {
        for (code, lang) in [
            ("(".repeat(498), "go"),
            (format!("a{}", "+a".repeat(495)), "python"),
            (format!("{}a", "-".repeat(200_000)), "python"),
            (
                format!("if a: b\n{}", "elif a: b\n".repeat(50_000)),
                "python",
            ),
            (format!("a{}", ".b".repeat(50_000)), "python"),
        ] {
            assert_eq!(compute_ast_diff("a", &code, lang), Err(TOO_DEEP.into()));
        }
        assert!(compute_ast_diff("a", &"(".repeat(497), "go").is_ok());
        assert!(compute_ast_diff("a", &format!("a{}", "+a".repeat(494)), "python").is_ok());
        let wrapped = format!("{}a{}", "(".repeat(200), ")".repeat(200));
        assert_eq!(
            compute_ast_diff("a", &wrapped, "python").unwrap()["mutations_count"],
            0
        );
    }

    #[test]
    fn a_merge_needs_both_roles_and_no_rejection() {
        let gate = TwoPeerReviewGate::default();
        let made = gate
            .create_review("a", "b", "python", "".into(), "p1".into())
            .unwrap();
        assert_eq!(made["title"], "AST Diff Review p1");
        assert_eq!(
            made["pending_roles"],
            json!(["reviewer", "security_auditor"])
        );

        let first = gate
            .submit_vote(&"p1".into(), " Reviewer ", "OK", "".into())
            .unwrap();
        assert_eq!(first["approvals"], json!({"reviewer": "Approved"}));
        assert_eq!(
            (&first["status"], &first["can_merge"]),
            (&json!("pending"), &json!(false))
        );
        assert_eq!(first["pending_roles"], json!(["security_auditor"]));

        let blocked = gate
            .submit_vote(&"p1".into(), "security_auditor", "reject", "bad".into())
            .unwrap();
        assert_eq!(
            (&blocked["status"], &blocked["can_merge"]),
            (&json!("rejected"), &json!(false))
        );
        assert_eq!(
            blocked["rejection_reason"],
            "Rejected by: ['security_auditor']"
        );

        let passed = gate
            .submit_vote(&"p1".into(), "security_auditor", "approve", "fine".into())
            .unwrap();
        assert_eq!(
            (&passed["status"], &passed["can_merge"]),
            (&json!("approved"), &json!(true))
        );
        assert_eq!(passed["rejections"], json!({}));
        assert_eq!(gate.get_review(&"p1".into()), Ok(passed));

        assert!(gate
            .submit_vote(&"p1".into(), "author", "approve", "".into())
            .is_err());
        assert!(gate
            .submit_vote(&"p1".into(), "reviewer", "maybe", "".into())
            .is_err());
        assert!(gate
            .submit_vote(&"p2".into(), "reviewer", "approve", "".into())
            .is_err());
        assert_eq!(gate.get_review(&"p1".into()).unwrap()["can_merge"], true);
        let again = gate
            .create_review("a", "c", "python", "t".into(), "p1".into())
            .unwrap();
        assert_eq!(
            (&again["approvals"], &again["can_merge"]),
            (&json!({}), &json!(false))
        );
        let named = gate
            .create_review("a", "c", "go", "".into(), "".into())
            .unwrap();
        assert!(named["review_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("rev-") && id.len() == 12));

        let number = |id: Value| gate.create_review("a", "a", "go", json!(["t"]), id);
        let made = number(json!(5)).unwrap();
        assert_eq!(
            (&made["review_id"], &made["title"]),
            (&json!(5), &json!(["t"]))
        );
        assert_eq!(gate.get_review(&json!(5.0)).unwrap()["review_id"], 5);
        assert!(gate.get_review(&"5".into()).is_err());
        assert!(number(json!([5])).is_err());
    }
}
