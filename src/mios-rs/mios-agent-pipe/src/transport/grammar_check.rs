// AI-hint: Runs the grammar engine on a caller's lark and regex grammars, always in a child process with processor and memory limits.
// AI-related: src/mios-rs/mios-agent-pipe/src/transport/mcp_schema.rs, src/mios-rs/mios-agent-pipe/src/cli.rs, usr/lib/mios/agent-pipe/mios_pipe/transport/mcp_schema.py
//! The engine's own fuel does not bound every grammar: a few hundred bytes of terminals joined with "&" run for
//! minutes and take gigabytes. So the kernel bounds a child: this same program, started again to answer one request.
use super::mcp_schema::{on_stack, LEAST_STACK};
use crate::{app::App, kernel::config::toml_section};
use llguidance::{
    api::TopLevelGrammar,
    toktrie::{ApproximateTokEnv, InferenceCapabilities, TokEnv, TokRxInfo, TokTrie},
    Matcher, ParserFactory,
};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read, Write},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The argument that makes `mios-agent-pipe` the child instead of the server.
pub const CHILD_FLAG: &str = "--check-grammars";
/// More than any answer takes.
const MOST_ANSWER: u64 = 256;

/// What the custom grammars of one request may cost.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Limits {
    /// UTF-8 bytes their definitions may take together.
    pub bytes: u64,
    /// Work the engine may put into one grammar's lexer: building it, then matching all inputs.
    pub lexer_fuel: u64,
    /// Processor time of the child.
    pub cpu_seconds: u64,
    /// Address space of the child.
    pub memory_mb: u64,
}

impl Limits {
    pub fn of(app: &App) -> Self {
        let table = toml_section(app, "agent_pipe");
        // Only a positive integer counts; anything else leaves the default.
        let limit = |key: &str, default| table[key].as_u64().filter(|n| *n > 0).unwrap_or(default);
        Self {
            bytes: limit("client_grammar_max_bytes", 16384),
            lexer_fuel: limit("client_grammar_lexer_fuel", 20000),
            cpu_seconds: limit("client_grammar_cpu_seconds", 2),
            memory_mb: limit("client_grammar_memory_mb", 1024),
        }
    }
}

/// A definition and the texts it must accept.
#[derive(Clone, Serialize, Deserialize)]
pub struct Grammar {
    /// "lark" or "regex".
    pub syntax: String,
    pub definition: String,
    pub inputs: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum Verdict {
    Ok,
    /// A definition is invalid or costs more than the limits allow.
    Grammar,
    /// An input does not match its grammar.
    Input,
}

#[derive(Serialize, Deserialize)]
struct Request {
    grammars: Vec<Grammar>,
    limits: Limits,
}

/// Compiles the grammars and matches their inputs in one child, so one budget covers them all. Dropping the future
/// kills the child.
pub async fn check(grammars: Vec<Grammar>, limits: Limits) -> Verdict {
    if grammars.is_empty() {
        return Verdict::Ok;
    }
    // Processor time is the budget; the wall clock only ends a child that is stuck or starved.
    let patience = Duration::from_secs(limits.cpu_seconds.saturating_mul(5).saturating_add(5));
    let asked = tokio::time::timeout(patience, ask(&Request { grammars, limits })).await;
    asked
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
        .unwrap_or_else(|why| {
            // A child that a limit stopped lands here, and so does one that could not start.
            crate::warning!("grammar check gave no answer: {why}");
            Verdict::Grammar
        })
}

async fn ask(request: &Request) -> io::Result<Verdict> {
    // The link leads to the running program even after its file was replaced.
    let mut child = tokio::process::Command::new("/proc/self/exe")
        .arg0("mios-agent-relay")
        .args(CHILD_ARGS)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    #[cfg(test)]
    STARTED.set(STARTED.get() + 1);
    let mut answer = String::new();
    if let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) {
        stdin.write_all(&serde_json::to_vec(request)?).await?;
        drop(stdin);
        stdout.take(MOST_ANSWER).read_to_string(&mut answer).await?;
    }
    let status = child.wait().await?;
    if !status.success() {
        return Err(io::Error::other(status.to_string()));
    }
    let answer = answer.strip_prefix(BEFORE_ANSWER).unwrap_or_default();
    serde_json::from_str(answer).map_err(|_| io::ErrorKind::InvalidData.into())
}

#[cfg(test)]
thread_local! {
    /// The children that this thread, and so one test, has started.
    pub(super) static STARTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(not(test))]
const CHILD_ARGS: &[&str] = &["run", "mios-agent-pipe", CHILD_FLAG];
#[cfg(not(test))]
const BEFORE_ANSWER: &str = "";
// A test's own program is the test harness: it plays the child through an ignored test, and announces that first.
// With one thread it would also print the name of the test.
#[cfg(test)]
const CHILD_ARGS: &[&str] = &[
    "transport::grammar_check::tests::child",
    "--exact",
    "--ignored",
    "--test-threads=2",
];
#[cfg(test)]
const BEFORE_ANSWER: &str = "\nrunning 1 test\n";

/// The child: one request on stdin, one answer on stdout. Gives the exit status.
pub fn child() -> i32 {
    i32::from(answer().is_err())
}

fn answer() -> io::Result<()> {
    // Neither a crash nor another process of this user can lay a caller's text open.
    // SAFETY: takes plain integers and changes only this process.
    checked(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) })?;
    let mut request = Vec::new();
    io::stdin().read_to_end(&mut request)?;
    let request: Request = serde_json::from_slice(&request)?;
    let memory = request.limits.memory_mb.saturating_mul(1 << 20);
    for (resource, most) in [
        (libc::RLIMIT_CPU, request.limits.cpu_seconds),
        (libc::RLIMIT_AS, memory),
    ] {
        let limit = libc::rlimit {
            rlim_cur: most,
            rlim_max: most,
        };
        // SAFETY: `limit` outlives the call, which only reads it.
        checked(unsafe { libc::setrlimit(resource, &limit) })?;
    }
    let verdict = serde_json::to_vec(&judge(&request))?;
    let mut stdout = io::stdout();
    stdout.write_all(&verdict)?;
    stdout.flush()
}

fn checked(status: libc::c_int) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The engine refuses lark groups nested deeper than this.
const GROUP_NESTING: usize = 30;
/// Stack the engine needs for one definition or group; an unoptimised build uses up to half.
const LEVEL_STACK: usize = 32 << 10;

/// The engine recurses along chains of definitions and through the groups of each.
fn stack_for(definition: &str) -> usize {
    let group = |c: &char| matches!(c, '(' | '[');
    let levels: usize = definition
        .split(':')
        .map(|part| 1 + part.chars().filter(group).take(GROUP_NESTING).count())
        .sum();
    levels.saturating_mul(LEVEL_STACK)
}

fn judge(request: &Request) -> Verdict {
    let deepest = request.grammars.iter().map(|g| stack_for(&g.definition));
    let stack = deepest.max().unwrap_or(0).saturating_add(LEAST_STACK);
    on_stack(stack, || {
        // One token per byte, so acceptance does not depend on any model's vocabulary.
        let mut tokens: Vec<Vec<u8>> = (0..=u8::MAX).map(|byte| vec![byte]).collect();
        tokens.push(b"\xff<eos>".to_vec());
        let trie = TokTrie::from(&TokRxInfo::new(257, 256), &tokens);
        let tokens: TokEnv = Arc::new(ApproximateTokEnv::new(trie));
        let mut factory =
            ParserFactory::new(&tokens, InferenceCapabilities::default(), &[]).ok()?;
        let limits = factory.quiet().limits_mut();
        limits.verbose_errors = false;
        limits.initial_lexer_fuel = request.limits.lexer_fuel;
        limits.step_lexer_fuel = request.limits.lexer_fuel;
        for grammar in &request.grammars {
            let definition = &grammar.definition;
            let parsed = match grammar.syntax.as_str() {
                "regex" => TopLevelGrammar::from_regex(definition),
                // Text starting with a brace is the engine's own JSON form of a grammar.
                _ => TopLevelGrammar::from_lark_or_grammar_list(definition).ok()?,
            };
            let start = Matcher::new(factory.create_parser(parsed));
            if start.is_error() {
                return None;
            }
            for input in &grammar.inputs {
                // The copy starts over but shares the lexer, whose limits then cover all inputs together.
                let mut matcher = start.clone();
                let bytes: Vec<u32> = input.bytes().map(u32::from).collect();
                if matcher.consume_tokens(&bytes).is_err()
                    || !matcher.is_accepting().is_ok_and(|done| done)
                {
                    return Some(Verdict::Input);
                }
            }
        }
        Some(Verdict::Ok)
    })
    .unwrap_or(Verdict::Grammar)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::Instant};

    /// Not a test: what CHILD_ARGS starts, with an empty environment.
    #[test]
    #[ignore = "started by the other tests as their child"]
    fn child() {
        if std::env::vars_os().next().is_none() {
            std::process::exit(super::child());
        }
    }

    const LIMITS: Limits = Limits {
        bytes: 0,
        lexer_fuel: 20000,
        cpu_seconds: 2,
        memory_mb: 1024,
    };

    fn grammar(syntax: &str, definition: &str, inputs: &[&str]) -> Vec<Grammar> {
        vec![Grammar {
            syntax: syntax.into(),
            definition: definition.into(),
            inputs: inputs.iter().map(|input| input.to_string()).collect(),
        }]
    }

    /// Runs for minutes when nothing stops it.
    fn costly() -> Vec<Grammar> {
        let terms: Vec<_> = (3..103).map(|n| format!("/(.*[a-z]){{{n}}}.*/")).collect();
        grammar("lark", &format!("start: T\nT: {}", terms.join(" & ")), &[])
    }

    #[tokio::test]
    async fn verdicts() {
        const LINES: &str = "start: line+ X\nline: /[é雪]+/ \"\\n\"\nX: \"x\"i";
        // Slow enough to need more than the default time in an unoptimised build.
        let patient = Limits {
            cpu_seconds: 60,
            ..LIMITS
        };
        let deep = Limits {
            lexer_fuel: 1_000_000,
            ..patient
        };
        let tight = Limits {
            memory_mb: 224,
            ..patient
        };
        // Each terminal nests in the one before it; the engine follows them recursively.
        let links: String = (0..5000)
            .map(|n| format!("T{n}: \"a\" | T{}\n", n + 1))
            .collect();
        let chain = format!("start: T0\n{links}T5000: \"b\"");
        let nested = |depth| format!("start: {}\"a\"{}", "(".repeat(depth), ")".repeat(depth));
        let words: Vec<String> = (0..1800).map(|n| format!("w{:x}", n * 7919)).collect();
        let words = words.join("|");
        let own_form = r#"{"grammars":[{"lark_grammar":"start: \"a\""}]}"#;
        let tiny: Vec<_> = (0..16384)
            .flat_map(|_| grammar("regex", "a", &[]))
            .collect();
        let second_wrong = [grammar("regex", "a", &["a"]), grammar("regex", "b", &["a"])].concat();
        use Verdict::{Grammar, Input, Ok};
        for (case, grammars, limits, expected) in [
            (
                "lark",
                grammar("lark", LINES, &["é\n雪\nX", "é\nx"]),
                LIMITS,
                Ok,
            ),
            (
                "lark, cut short",
                grammar("lark", LINES, &["é\nx", "é\n雪\n"]),
                LIMITS,
                Input,
            ),
            (
                "regex",
                grammar("regex", r"(?:a/|é)\d{2}", &["a/12"]),
                LIMITS,
                Ok,
            ),
            (
                "regex, too long",
                grammar("regex", r"(?:a/|é)\d{2}", &["a/123"]),
                LIMITS,
                Input,
            ),
            (
                "the engine's own form",
                grammar("lark", own_form, &["a"]),
                LIMITS,
                Ok,
            ),
            ("the second grammar's input", second_wrong, LIMITS, Input),
            ("open bracket", grammar("regex", "[", &[]), LIMITS, Grammar),
            (
                "backreference",
                grammar("regex", r"(a)\1", &[]),
                LIMITS,
                Grammar,
            ),
            (
                "missing rule",
                grammar("lark", "start: missing", &[]),
                LIMITS,
                Grammar,
            ),
            (
                "broken own form",
                grammar("lark", "{", &[]),
                LIMITS,
                Grammar,
            ),
            ("long chain", grammar("lark", &chain, &["b"]), deep, Ok),
            (
                "long chain, wrong input",
                grammar("lark", &chain, &["ab"]),
                deep,
                Input,
            ),
            (
                "nested groups",
                grammar("lark", &nested(20), &[]),
                LIMITS,
                Ok,
            ),
            (
                "groups nested too deep",
                grammar("lark", &nested(60), &[]),
                LIMITS,
                Grammar,
            ),
            (
                "word list",
                grammar("regex", &words, &["w0", "wd96189"]),
                patient,
                Ok,
            ),
            (
                "word list, no such word",
                grammar("regex", &words, &["wd9618"]),
                patient,
                Input,
            ),
            ("little memory", grammar("regex", "a", &["a"]), tight, Ok),
            (
                "joined terminals in little memory",
                costly(),
                tight,
                Grammar,
            ),
            (
                "wide repeat",
                grammar("regex", r"\w{1,2000}", &[]),
                patient,
                Ok,
            ),
            (
                "wide repeat on little fuel",
                grammar("regex", r"\w{1,2000}", &[]),
                Limits {
                    lexer_fuel: 5000,
                    ..patient
                },
                Grammar,
            ),
            (
                "many \\w*",
                grammar("regex", &r"\w*".repeat(5461), &[]),
                LIMITS,
                Grammar,
            ),
            (
                "many a?",
                grammar("regex", &"a?".repeat(8192), &[]),
                LIMITS,
                Grammar,
            ),
            ("joined terminals", costly(), LIMITS, Grammar),
            ("16384 grammars", tiny, LIMITS, Grammar),
        ] {
            let start = Instant::now();
            assert_eq!(check(grammars, limits).await, expected, "{case}");
            eprintln!("{case}: {:?}", start.elapsed());
            assert!(start.elapsed().as_secs() < 30, "{case}");
        }
    }

    /// This process's child with that processor limit, once it has set it.
    async fn limited_child(cpu_seconds: u64) -> i32 {
        loop {
            for entry in fs::read_dir("/proc").unwrap().flatten() {
                let Some(pid) = entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.parse().ok())
                else {
                    continue;
                };
                let limits = fs::read_to_string(entry.path().join("limits")).unwrap_or_default();
                let row = |name: &str| {
                    let line = limits.lines().find(|line| line.starts_with(name))?;
                    line[name.len()..].split_whitespace().next()?.parse().ok()
                };
                let parent = format!("PPid:\t{}\n", std::process::id());
                if row("Max cpu time") == Some(cpu_seconds)
                    && row("Max address space") == Some(1 << 30)
                    && fs::read_to_string(entry.path().join("status"))
                        .is_ok_and(|status| status.contains(&parent))
                {
                    return pid;
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn a_child_that_does_not_answer() {
        let signal = |pid, signal| assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
        let with = |cpu_seconds| Limits {
            cpu_seconds,
            ..LIMITS
        };
        let killed = async {
            let (verdict, ()) = tokio::join!(check(costly(), with(31)), async {
                signal(limited_child(31).await, libc::SIGKILL);
            });
            assert_eq!(verdict, Verdict::Grammar, "killed");
        };
        let stuck = async {
            let start = Instant::now();
            let (verdict, ()) = tokio::join!(check(costly(), with(1)), async {
                signal(limited_child(1).await, libc::SIGSTOP);
            });
            assert_eq!(verdict, Verdict::Grammar, "stuck");
            let took = start.elapsed().as_secs();
            assert!((10..13).contains(&took), "stuck: {took}s");
        };
        let caller_left = async {
            let pid = tokio::select! {
                verdict = check(costly(), with(37)) => panic!("caller left: {verdict:?}"),
                pid = limited_child(37) => pid,
            };
            let gone = format!("/proc/{pid}");
            for _ in 0..200 {
                if !fs::exists(&gone).unwrap() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("caller left: the child was not killed and reaped");
        };
        tokio::join!(killed, stuck, caller_left);
    }
}
