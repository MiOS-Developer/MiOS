// AI-hint: The mios-stresstest command: whole chats against agent-pipe at a rising number at a time, held back by the host's load, with their latency, error rate and a verdict.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/stress.py, usr/libexec/mios/mios-stresstest, src/mios-rs/mios-agent-pipe/src/kernel/clusterhealth.rs
use super::sched::round;
use crate::{
    app::App,
    http,
    kernel::config::{agent_pipe_port, env_str},
    py,
};
use futures_util::future::join_all;
use serde_json::{json, Map, Value};
use std::{sync::Arc, time::Instant};

const USAGE: &str = "usage: mios-stresstest [-h] [--endpoint ENDPOINT] [--model MODEL]
                       [--concurrency CONCURRENCY] [--count COUNT]
                       [--start-concurrency START_CONCURRENCY]
                       [--load-ceiling LOAD_CEILING] [--timeout-s TIMEOUT_S]
                       [--max-error-rate MAX_ERROR_RATE]
                       [--max-p95-s MAX_P95_S] [--verbose]";
const HELP: &str = "
MiOS agent-pipe end-to-end direct-chat stress test

options:
  -h, --help            show this help message and exit
  --endpoint ENDPOINT
  --model MODEL
  --concurrency CONCURRENCY
                        target concurrency
  --count COUNT         total requests
  --start-concurrency START_CONCURRENCY
  --load-ceiling LOAD_CEILING
                        host 1-min load over which to STOP ramping (0=off; set
                        ~cpu*1.5)
  --timeout-s TIMEOUT_S
  --max-error-rate MAX_ERROR_RATE
  --max-p95-s MAX_P95_S
  --verbose";
const OPTIONS: [&str; 11] = [
    "--help",
    "--endpoint",
    "--model",
    "--concurrency",
    "--count",
    "--start-concurrency",
    "--load-ceiling",
    "--timeout-s",
    "--max-error-rate",
    "--max-p95-s",
    "--verbose",
];

/// Each kind of probe, its share of the run and its question.
const PROBES: [(&str, f64, &str); 3] = [
    (
        "chat",
        0.6,
        "Briefly say hello and confirm you are responding (probe #{i}).",
    ),
    (
        "tool",
        0.3,
        "What is the current system status? Use your tools (probe #{i}).",
    ),
    (
        "research",
        0.1,
        "Give a 3-point comparison of two well-known open-source databases (probe #{i}).",
    ),
];

#[derive(Clone, Debug, PartialEq)]
struct Options {
    endpoint: Option<String>,
    model: String,
    concurrency: i64,
    count: i64,
    start_concurrency: i64,
    load_ceiling: f64,
    timeout_s: f64,
    max_error_rate: f64,
    max_p95_s: f64,
    verbose: bool,
}

struct Turn {
    seconds: f64,
    ok: bool,
    kind: &'static str,
}

/// `mios-stresstest`: prints the report as JSON. 0 when the run is within the limits, 1 when not, 2 for a wrong argument.
pub fn main(args: &[String]) -> i32 {
    let app = App::from_process();
    let options = match defaults(&app) {
        Ok(options) => parse(options, args),
        Err(why) => return failed(&why),
    };
    let options = match options {
        Ok(Some(options)) => options,
        Ok(None) => {
            println!("{USAGE}\n{HELP}");
            return 0;
        }
        Err(why) => {
            eprintln!("{USAGE}\nmios-stresstest: error: {why}");
            return 2;
        }
    };
    let endpoint = match &options.endpoint {
        Some(endpoint) => endpoint.clone(),
        None => match agent_pipe_port(&app) {
            Ok(port) => format!("http://localhost:{port}/v1"),
            Err(why) => return failed(&why.to_string()),
        },
    };
    let report = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime.block_on(run(&options, &endpoint)),
        Err(why) => return failed(&why.to_string()),
    };
    println!("{}", py::json(&report).pretty(2, false, true));
    i32::from(report["verdict"]["pass"] != true)
}

fn failed(why: &str) -> i32 {
    eprintln!("mios-stresstest: {why}");
    1
}

fn defaults(app: &Arc<App>) -> Result<Options, String> {
    const CEILING: &str = "MIOS_STRESS_LOAD_CEILING";
    let ceiling = env_str(app, CEILING, "0");
    Ok(Options {
        endpoint: app
            .env()
            .contains_key("MIOS_STRESS_ENDPOINT")
            .then(|| env_str(app, "MIOS_STRESS_ENDPOINT", "")),
        model: env_str(app, "MIOS_STRESS_MODEL", "mios-agent"),
        concurrency: 8,
        count: 40,
        start_concurrency: 2,
        load_ceiling: number(&ceiling)
            .ok_or_else(|| format!("{CEILING} is not a number: {}", py::repr_str(&ceiling)))?,
        timeout_s: 600.0,
        max_error_rate: 0.02,
        max_p95_s: 120.0,
        verbose: false,
    })
}

fn number(text: &str) -> Option<f64> {
    py::float(&Value::from(text))
}

/// The options `args` name; None asks for the help. A name may be shortened while it stays clear.
fn parse(mut options: Options, args: &[String]) -> Result<Option<Options>, String> {
    let mut args = args.iter().map(String::as_str).peekable();
    let mut unknown = Vec::new();
    while let Some(arg) = args.next() {
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
        let exact = OPTIONS.iter().filter(|option| **option == name);
        let found: Vec<&str> = match exact.copied().next() {
            Some(option) => vec![option],
            None if arg == "-h" => vec![OPTIONS[0]],
            None if name.len() > 2 && name.starts_with("--") => OPTIONS
                .into_iter()
                .filter(|option| option.starts_with(name))
                .collect(),
            None => vec![],
        };
        let option = match found[..] {
            [option] => option,
            [] => {
                unknown.push(arg);
                continue;
            }
            _ => {
                let could = found.join(", ");
                return Err(format!("ambiguous option: {arg} could match {could}"));
            }
        };
        if let "--help" | "--verbose" = option {
            if let Some(value) = value {
                let value = py::repr_str(value);
                let option = option.replace("--help", "-h/--help");
                return Err(format!(
                    "argument {option}: ignored explicit argument {value}"
                ));
            }
            if option == "--help" {
                return Ok(None);
            }
            options.verbose = true;
            continue;
        }
        // A negative number is a value, every other word with a dash is an option.
        let is_value = |word: &&str| !word.starts_with('-') || *word == "-" || negative(word);
        let value = value
            .or_else(|| args.next_if(is_value))
            .ok_or_else(|| format!("argument {option}: expected one argument"))?;
        let invalid = |kind| {
            format!(
                "argument {option}: invalid {kind} value: {}",
                py::repr_str(value)
            )
        };
        let whole = || py::int(&Value::from(value)).ok_or_else(|| invalid("int"));
        let float = || number(value).ok_or_else(|| invalid("float"));
        match option {
            "--endpoint" => options.endpoint = Some(value.into()),
            "--model" => options.model = value.into(),
            "--concurrency" => options.concurrency = whole()?,
            "--count" => options.count = whole()?,
            "--start-concurrency" => options.start_concurrency = whole()?,
            "--load-ceiling" => options.load_ceiling = float()?,
            "--timeout-s" => options.timeout_s = float()?,
            "--max-error-rate" => options.max_error_rate = float()?,
            _ => options.max_p95_s = float()?,
        }
    }
    match unknown[..] {
        [] => Ok(Some(options)),
        _ => Err(format!("unrecognized arguments: {}", unknown.join(" "))),
    }
}

/// `-1`, `-1.5` or `-.5`
fn negative(word: &str) -> bool {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    word.strip_prefix('-')
        .is_some_and(|rest| match rest.split_once('.') {
            Some((whole, part)) => (whole.is_empty() || digits(whole)) && digits(part),
            None => digits(rest),
        })
}

/// Every chat is waited for before the next wave begins, so the run never holds more than one wave open.
async fn run(options: &Options, endpoint: &str) -> Value {
    let base = endpoint.trim_end_matches('/');
    let base = base.strip_suffix("/v1").unwrap_or(base);
    let probes = probes(usize::try_from(options.count).unwrap_or(0));
    let (target, ceiling) = (options.concurrency.max(1), options.load_ceiling);
    let mut at_once = options.start_concurrency.max(1);
    let mut turns: Vec<Turn> = Vec::new();
    let began = Instant::now();
    while turns.len() < probes.len() {
        let wave = probes[turns.len()..].iter();
        let wave = wave.take(usize::try_from(at_once).unwrap_or(usize::MAX));
        turns.extend(join_all(wave.map(|probe| chat(options, base, probe))).await);
        let load = load(base).await;
        let next = ramp(at_once, target, load, ceiling);
        if options.verbose {
            let load = load.map_or(Value::Null, Value::from);
            eprintln!(
                "[stress] {}/{} conc {at_once}->{next} load={}",
                turns.len(),
                probes.len(),
                py::str(&load)
            );
        }
        at_once = next;
    }
    let totals = totals(&turns, began.elapsed().as_secs_f64());
    json!({
        "agg": totals,
        "by_kind": by_kind(&turns),
        "verdict": verdict(&totals, options),
        "endpoint": base,
        "concurrency_target": target,
        "load_ceiling": ceiling,
    })
}

async fn chat(options: &Options, base: &str, (kind, prompt): &(&'static str, String)) -> Turn {
    let body = json!({
        "model": options.model,
        "stream": false,
        "messages": [{"role": "user", "content": prompt}],
    });
    let began = Instant::now();
    let ask = http::post(format!("{base}/v1/chat/completions"), &body).timeout(options.timeout_s);
    // No time, or a time that is no number, lets no chat through.
    let ok = options.timeout_s > 0.0
        && match ask.send().await {
            // An answer counts when all of it arrived.
            Ok(answer) => answer.status == 200 && answer.bytes().await.is_ok(),
            Err(_) => false,
        };
    Turn {
        seconds: began.elapsed().as_secs_f64(),
        ok,
        kind,
    }
}

/// The host's load over the last minute, as agent-pipe reports it.
async fn load(base: &str) -> Option<f64> {
    let answer = http::get(format!("{base}/v1/scheduler")).timeout(5.0);
    let answer = answer.send().await.ok()?.json().await.ok()?;
    py::float(answer["admission"]["host"]["load"].get(0)?)
}

/// `count` probes of every kind by its share, the kinds in turn.
fn probes(count: usize) -> Vec<(&'static str, String)> {
    let shares = PROBES.map(|(_, share, _)| count as f64 * share);
    let mut left = shares.map(|share| share as usize);
    let mut largest_rest_first = [0, 1, 2];
    largest_rest_first.sort_by(|a, b| shares[*b].fract().total_cmp(&shares[*a].fract()));
    let missing = count - left.iter().sum::<usize>();
    for kind in largest_rest_first.into_iter().take(missing) {
        left[kind] += 1;
    }
    let mut all = Vec::new();
    while all.len() < count {
        for (left, (kind, _, prompt)) in left.iter_mut().zip(PROBES) {
            if *left > 0 {
                *left -= 1;
                let prompt = prompt.replace("{i}", &all.len().to_string());
                all.push((kind, prompt));
            }
        }
    }
    all
}

/// How many chats the next wave has: two more up to the target, or half of them while the load is over its ceiling.
fn ramp(at_once: i64, target: i64, load: Option<f64>, ceiling: f64) -> i64 {
    if ceiling > 0.0 && load.is_some_and(|load| load > ceiling) {
        return (at_once / 2).max(1);
    }
    at_once.saturating_add(2).min(target)
}

/// The nearest of the sorted values; 0 when there is none.
fn percentile(sorted: &[f64], percent: f64) -> f64 {
    let last = sorted.len().saturating_sub(1);
    let at = (percent / 100.0 * last as f64).round_ties_even();
    sorted.get(at as usize).copied().unwrap_or(0.0)
}

/// Latencies are those of the answered chats only.
fn totals(turns: &[Turn], wall_s: f64) -> Value {
    let answered = turns.iter().filter(|turn| turn.ok);
    let mut seconds: Vec<f64> = answered.map(|turn| turn.seconds).collect();
    seconds.sort_by(f64::total_cmp);
    let (count, ok) = (turns.len(), seconds.len());
    let per = |part: usize, whole: f64| {
        if whole > 0.0 {
            part as f64 / whole
        } else {
            0.0
        }
    };
    json!({
        "count": count,
        "ok": ok,
        "errors": count - ok,
        "error_rate": round(per(count - ok, count as f64), 4),
        "p50_s": round(percentile(&seconds, 50.0), 3),
        "p95_s": round(percentile(&seconds, 95.0), 3),
        "p99_s": round(percentile(&seconds, 99.0), 3),
        "max_s": round(percentile(&seconds, 100.0), 3),
        "throughput_rps": round(per(ok, wall_s), 3),
        "wall_s": round(wall_s, 2),
    })
}

fn by_kind(turns: &[Turn]) -> Value {
    let mut kinds = Map::new();
    for turn in turns {
        let kind = kinds.entry(turn.kind).or_insert(json!({"n": 0, "ok": 0}));
        for (name, more) in [("n", true), ("ok", turn.ok)] {
            kind[name] = json!(kind[name].as_u64().unwrap_or(0) + u64::from(more));
        }
    }
    kinds.into()
}

fn verdict(totals: &Value, options: &Options) -> Value {
    if totals["count"] == 0 {
        return json!({"pass": false, "reasons": ["no requests completed"]});
    }
    let over = |name: &str, limit: f64| totals[name].as_f64().is_some_and(|found| found > limit);
    let shown = |number: f64| py::str(&json!(number));
    let mut reasons = Vec::new();
    if over("error_rate", options.max_error_rate) {
        let (found, limit) = (py::str(&totals["error_rate"]), options.max_error_rate);
        reasons.push(format!("error_rate {found} > {}", shown(limit)));
    }
    if over("p95_s", options.max_p95_s) {
        let (found, limit) = (py::str(&totals["p95_s"]), options.max_p95_s);
        reasons.push(format!("p95 {found}s > {}s", shown(limit)));
    }
    let pass = reasons.is_empty();
    if pass {
        reasons.push("within thresholds".into());
    }
    json!({"pass": pass, "reasons": reasons})
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::State, http::StatusCode, routing::get, Json, Router};
    use std::sync::Mutex;

    #[test]
    fn waves_numbers_and_verdict_are_those_of_the_python() {
        let all = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0];
        for (percent, want) in [(0.0, 1.0), (50.0, 5.0), (95.0, 10.0), (100.0, 10.0)] {
            assert_eq!(percentile(&all, percent), want, "{percent}");
        }
        assert_eq!(percentile(&[], 95.0), 0.0);

        // At a time, target, load, ceiling, and how many come next.
        for (at_once, target, load, ceiling, want) in [
            (4, 16, Some(10.0), 50.0, 6),
            (8, 16, Some(99.0), 50.0, 4),
            (8, 16, Some(50.0), 50.0, 10),
            (15, 16, Some(10.0), 50.0, 16),
            (1, 16, Some(99.0), 50.0, 1),
            (4, 16, Some(999.0), 0.0, 6),
            (4, 16, None, 50.0, 6),
            // A start above the target falls to it.
            (9, 4, None, 0.0, 4),
        ] {
            assert_eq!(
                ramp(at_once, target, load, ceiling),
                want,
                "{at_once} {load:?}"
            );
        }

        let kinds = |count| {
            probes(count)
                .iter()
                .map(|probe| &probe.0[..1])
                .collect::<String>()
        };
        for (count, want) in [
            (0, ""),
            (1, "c"),
            (4, "ctrc"),
            (5, "ctctc"),
            (10, "ctrctctccc"),
        ] {
            assert_eq!(kinds(count), want);
        }
        let ends = "databases (probe #2).";
        assert!(probes(10)[2].1.ends_with(ends), "{:?}", probes(10)[2]);

        let turn = |seconds, ok, kind| Turn { seconds, ok, kind };
        let turns = [
            turn(1.0, true, "tool"),
            turn(0.5, false, "chat"),
            turn(3.0, true, "chat"),
        ];
        let some = totals(&turns, 2.0);
        assert_eq!(
            py::dumps(&some),
            r#"{"count": 3, "ok": 2, "errors": 1, "error_rate": 0.3333, "p50_s": 1.0, "p95_s": 3.0, "p99_s": 3.0, "max_s": 3.0, "throughput_rps": 1.0, "wall_s": 2.0}"#
        );
        assert_eq!(
            py::dumps(&by_kind(&turns)),
            r#"{"tool": {"n": 1, "ok": 1}, "chat": {"n": 2, "ok": 1}}"#
        );
        let app = App::for_test("", &[]);
        let limits = Options {
            max_p95_s: 2.5,
            ..defaults(&app).unwrap()
        };
        for (totals, pass, reasons) in [
            (
                &some,
                false,
                vec!["error_rate 0.3333 > 0.02", "p95 3.0s > 2.5s"],
            ),
            (&totals(&turns[..1], 1.0), true, vec!["within thresholds"]),
            (&totals(&[], 1.0), false, vec!["no requests completed"]),
        ] {
            let want = json!({"pass": pass, "reasons": reasons});
            assert_eq!(verdict(totals, &limits), want);
        }
    }

    #[test]
    fn the_command_line_is_read_as_argparse_does() {
        let env = [
            ("MIOS_STRESS_MODEL", "'m'"),
            ("MIOS_STRESS_LOAD_CEILING", "1.5"),
        ];
        let usual = || defaults(&App::for_test("", &env)).unwrap();
        assert_eq!((usual().model.as_str(), usual().load_ceiling), ("m", 1.5));
        let wrong = App::for_test("", &[("MIOS_STRESS_LOAD_CEILING", "much")]);
        assert!(defaults(&wrong).is_err());
        let read = |args: &str| {
            let args: Vec<String> = args.split_whitespace().map(str::to_owned).collect();
            parse(usual(), &args)
        };
        let want = Options {
            endpoint: Some("http://x".into()),
            count: -3,
            concurrency: 4,
            max_p95_s: 0.5,
            verbose: true,
            ..usual()
        };
        let args = "--end http://x --count -3 --conc=4 --max-p .5 --verb";
        assert_eq!(read(args), Ok(Some(want)));
        for args in ["-h", "--he", "--count 1 --help --nope"] {
            assert_eq!(read(args), Ok(None), "{args}");
        }
        for (args, why) in [
            ("--count x", "argument --count: invalid int value: 'x'"),
            ("--count 1.5", "argument --count: invalid int value: '1.5'"),
            (
                "--timeout-s -x",
                "argument --timeout-s: expected one argument",
            ),
            (
                "--timeout-s x",
                "argument --timeout-s: invalid float value: 'x'",
            ),
            ("--model", "argument --model: expected one argument"),
            (
                "--verbose=1",
                "argument --verbose: ignored explicit argument '1'",
            ),
            (
                "--max 1",
                "ambiguous option: --max could match --max-error-rate, --max-p95-s",
            ),
            ("7 --nope -x", "unrecognized arguments: 7 --nope -x"),
        ] {
            assert_eq!(read(args), Err(why.into()), "{args}");
        }
    }

    /// Every third chat fails; the load goes over the ceiling after four chats.
    #[tokio::test]
    async fn a_run_waits_for_each_wave_and_halves_it_under_load() {
        #[derive(Default)]
        struct Seen {
            chats: Vec<Value>,
            /// How many chats had come in when the load was asked for.
            waves: Vec<usize>,
        }
        type Shared = State<Arc<Mutex<Seen>>>;
        async fn chat(State(seen): Shared, Json(body): Json<Value>) -> StatusCode {
            let chats = &mut seen.lock().unwrap().chats;
            chats.push(body);
            match chats.len() % 3 {
                0 => StatusCode::BAD_GATEWAY,
                _ => StatusCode::OK,
            }
        }
        async fn load(State(seen): Shared) -> Json<Value> {
            let mut seen = seen.lock().unwrap();
            let chats = seen.chats.len();
            seen.waves.push(chats);
            let load = if chats > 4 { 9.0 } else { 1.0 };
            Json(json!({"admission": {"host": {"load": [load, 0.0, 0.0]}}}))
        }
        let seen = Arc::new(Mutex::new(Seen::default()));
        let router = Router::new()
            .route("/v1/chat/completions", axum::routing::post(chat))
            .route("/v1/scheduler", get(load))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });
        let options = Options {
            count: 9,
            load_ceiling: 5.0,
            max_error_rate: 0.5,
            ..defaults(&App::for_test("", &[])).unwrap()
        };
        let report = run(&options, &format!("{base}/v1/")).await;
        assert_eq!(report["endpoint"], base);
        assert_eq!(report["agg"]["errors"], 3);
        assert_eq!(report["verdict"]["pass"], true, "{report}");
        assert_eq!(report["by_kind"]["chat"]["n"], 5);
        {
            let seen = seen.lock().unwrap();
            assert_eq!(seen.waves, [2, 6, 8, 9]);
            let prompt = format!(
                "{} (probe #0).",
                "Briefly say hello and confirm you are responding"
            );
            assert!(seen.chats.contains(&json!({
                "model": "mios-agent",
                "stream": false,
                "messages": [{"role": "user", "content": prompt}],
            })));
        }
        let none = run(&options, "http://127.0.0.1:1").await;
        assert_eq!(
            (&none["agg"]["ok"], &none["verdict"]["pass"]),
            (&json!(0), &json!(false))
        );
    }
}
