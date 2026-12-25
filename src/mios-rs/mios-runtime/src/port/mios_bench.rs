// AI-hint: Agent-plane benchmark: runs a prompt suite k times and gates trial records on pass@k, pass^k and utility against a baseline.
// AI-related: usr/libexec/mios/mios-bench, usr/lib/mios/agent-pipe/mios_pipe/scheduler/bench.py, usr/share/mios/eval/, automation/99-postcheck.sh
use crate::support::{self, float_repr, Json, Outcome};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::Path,
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-bench", main)];

const USAGE: &str = "usage: mios-bench {score,verify,gate,eval,run} ...

  score RESULTS [--k 8] [--baseline FILE [--json]]
      print pass@k / pass^k for recorded trials; with --baseline, gate on the utility delta
  score --suite DIR [--results FILE] [--k 8] [--tolerance 0] [--record-baseline]
      score a frozen suite directory and gate on its baseline.json
  verify|gate CANDIDATE --baseline FILE [--k 8] [--min-delta 0] [--allow-neutral] [--json]
      fail unless the candidate's utility holds with no regression
  eval [--trials FILE] [--baseline FILE] [--suite FILE] [--tolerance N] [--k N] [--record]
      gate frozen trials on a recorded baseline; defaults come from [eval] in mios.toml
  run SUITE | --suite NAME [--k 8] [--endpoint URL] [--out FILE] [--timeout 120]
      ask MIOS_AI_ENDPOINT each prompt k times and score the answers

A trial file is a JSON list of {task, ok, cost, latency_ms, error, security_violation}, or
{\"results\": [...]}. A path of - reads standard input.
Exit status: 0 pass, 1 regression or bad data, 2 usage or missing input.";

const GATES: [&str; 4] = ["pass_at_1", "pass_at_k", "pass_hat_k", "pass_and_k_rate"];

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Flag,
    Text,
    Int,
    Float,
}
use Kind::{Flag, Float, Int, Text};

type Command = fn(&Args) -> Outcome<i32>;
type Spec = &'static [(&'static str, Kind)];
const SCORE: Spec = &[
    ("--suite", Text),
    ("--results", Text),
    ("--record-baseline", Flag),
    ("--tolerance", Float),
    ("--k", Int),
    ("--baseline", Text),
    ("--json", Flag),
    ("--help", Flag),
];
const VERIFY: Spec = &[
    ("--baseline", Text),
    ("--k", Int),
    ("--min-delta", Float),
    ("--allow-neutral", Flag),
    ("--json", Flag),
    ("--help", Flag),
];
const EVAL: Spec = &[
    ("--trials", Text),
    ("--baseline", Text),
    ("--suite", Text),
    ("--tolerance", Float),
    ("--k", Int),
    ("--record", Flag),
    ("--help", Flag),
];
const RUN: Spec = &[
    ("--suite", Text),
    ("--k", Int),
    ("--endpoint", Text),
    ("--out", Text),
    ("--timeout", Float),
    ("--help", Flag),
];

/// Parsed arguments; the one positional is stored under "".
struct Args(HashMap<&'static str, String>);

impl Args {
    fn parse(spec: Spec, positional: bool, args: &[String]) -> Result<Args, String> {
        let mut found = HashMap::new();
        let mut args = args.iter();
        let mut literal = false;
        while let Some(arg) = args.next() {
            if !literal && arg == "--" {
                literal = true;
                continue;
            }
            if literal || arg == "-" || !arg.starts_with('-') {
                if !positional || found.insert("", arg.clone()).is_some() {
                    return Err(format!("unrecognized arguments: {arg}"));
                }
                continue;
            }
            let (name, inline) = match arg.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None if arg == "-h" => ("--help", None),
                None => (arg.as_str(), None),
            };
            let exact = spec.iter().find(|option| option.0 == name);
            let mut near = spec
                .iter()
                .filter(|option| name.len() > 2 && option.0.starts_with(name));
            let &(option, kind) = match (exact, near.next(), near.next()) {
                (Some(option), ..) | (None, Some(option), None) => option,
                (None, Some(_), Some(_)) => return Err(format!("ambiguous option: {name}")),
                _ => return Err(format!("unrecognized arguments: {arg}")),
            };
            let value = match (kind, inline) {
                (Flag, None) => String::new(),
                (Flag, Some(_)) => return Err(format!("argument {option}: takes no value")),
                (_, Some(value)) => value,
                (_, None) => args
                    .next()
                    .filter(|v| !v.starts_with('-') || *v == "-" || v.parse::<f64>().is_ok())
                    .ok_or_else(|| format!("argument {option}: expected one argument"))?
                    .clone(),
            };
            if (kind == Int && value.trim().parse::<i64>().is_err())
                || (kind == Float && value.trim().parse::<f64>().is_err())
            {
                return Err(format!("argument {option}: invalid number: '{value}'"));
            }
            found.insert(option, value);
        }
        Ok(Args(found))
    }
    fn has(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }
    /// The value, or None when it is absent or empty.
    fn text(&self, name: &str) -> Option<&str> {
        self.0
            .get(name)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }
    fn number<T: std::str::FromStr>(&self, name: &str) -> Option<T> {
        self.text(name)?.trim().parse().ok()
    }
    fn k(&self) -> i64 {
        self.number("--k").unwrap_or(8).max(1)
    }
}

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    let Some((command, rest)) = args.split_first() else {
        eprintln!("{USAGE}\nmios-bench: a command is required");
        return 2;
    };
    let (spec, positional, act): (Spec, bool, Command) = match command.as_str() {
        "score" => (SCORE, true, score),
        "verify" | "gate" => (VERIFY, true, verify),
        "eval" => (EVAL, false, eval),
        "run" => (RUN, true, run),
        "-h" | "--help" => {
            println!("{USAGE}");
            return 0;
        }
        other => {
            eprintln!("{USAGE}\nmios-bench: invalid choice: '{other}'");
            return 2;
        }
    };
    let args = match Args::parse(spec, positional, rest) {
        Ok(args) => args,
        Err(why) => return fail(2, &format!("mios-bench {command}: {why}")),
    };
    if args.has("--help") {
        println!("{USAGE}");
        return 0;
    }
    act(&args).unwrap_or_else(|why| fail(1, &format!("mios-bench {command}: {why}")))
}

fn fail(code: i32, why: &str) -> i32 {
    eprintln!("{why}");
    code
}

fn load(path: &str) -> Outcome<Json> {
    let text = if path == "-" {
        std::io::read_to_string(std::io::stdin())
    } else {
        fs::read_to_string(path)
    };
    text.map_err(Into::into)
        .and_then(|text| Json::parse(&text))
        .map_err(|why| format!("{path}: {why}").into())
}

fn list(doc: &Json) -> &[Json] {
    match doc {
        Json::List(rows) => rows,
        _ => &[],
    }
}

fn load_records(path: &str) -> Outcome<Vec<Json>> {
    let doc = load(path)?;
    Ok(list(doc.get("results").unwrap_or(&doc)).to_vec())
}

/// Every record of a delta gate must be an object: a dropped one would hide a trial.
fn only_objects(records: Vec<Json>) -> Outcome<Vec<Json>> {
    if records.iter().all(|r| matches!(r, Json::Dict(_))) {
        return Ok(records);
    }
    Err("a trial record is not a JSON object".into())
}

fn truthy(value: Option<&Json>) -> bool {
    !matches!(
        value,
        None | Some(Json::Null | Json::Bool(false) | Json::Int(0))
    ) && !matches!(value, Some(Json::Float(v)) if *v == 0.0)
        && !matches!(value, Some(Json::Str(v)) if v.is_empty())
        && !matches!(value, Some(Json::List(v)) if v.is_empty())
        && !matches!(value, Some(Json::Dict(v)) if v.is_empty())
}

/// Python's str() of a scalar.
fn text(value: Option<&Json>) -> String {
    match value {
        None | Some(Json::Null) => "None".into(),
        Some(Json::Bool(v)) => if *v { "True" } else { "False" }.into(),
        Some(Json::Str(v)) => v.clone(),
        Some(other) => other.dumps(false, false),
    }
}

/// The value as text, "" when it is absent or falsy.
fn text_or_empty(value: Option<&Json>) -> String {
    if truthy(value) {
        text(value)
    } else {
        String::new()
    }
}

fn number(value: &Json) -> Outcome<f64> {
    match value {
        Json::Bool(v) => Ok(f64::from(*v)),
        Json::Int(v) => Ok(*v as f64),
        Json::Float(v) => Ok(*v),
        Json::Str(v) => Ok(v.trim().parse()?),
        _ => Err(format!("not a number: {}", value.dumps(false, false)).into()),
    }
}

fn number_or_zero(value: Option<&Json>) -> Outcome<f64> {
    value
        .filter(|v| truthy(Some(v)))
        .map_or(Ok(0.0), |v| number(v))
}

/// Python's round(): the nearest decimal of the exact value.
fn round(value: f64, digits: usize) -> f64 {
    format!("{value:.digits$}").parse().unwrap_or(value)
}

fn dict(rows: Vec<(&str, Json)>) -> Json {
    Json::Dict(rows.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn strings(rows: impl IntoIterator<Item = String>) -> Json {
    Json::List(rows.into_iter().map(Json::Str).collect())
}

/// Task name -> (trials, passes).
type Tasks = BTreeMap<String, (i64, i64)>;

fn by_task(records: &[Json], passed: fn(&Json) -> bool) -> Tasks {
    let mut tasks = Tasks::new();
    for record in records.iter().filter(|r| matches!(r, Json::Dict(_))) {
        let slot = tasks.entry(text_or_empty(record.get("task"))).or_default();
        slot.0 += 1;
        slot.1 += i64::from(passed(record));
    }
    tasks
}

fn is_ok(record: &Json) -> bool {
    truthy(record.get("ok"))
}

/// C(a, k) / C(n, k) for 1 <= k <= n.
fn comb_ratio(a: i64, n: i64, k: i64) -> f64 {
    if a < k {
        return 0.0;
    }
    let (mut top, mut bottom) = (1.0, 1.0);
    for i in 0..k {
        top *= (a - i) as f64;
        bottom *= (n - i) as f64;
        if bottom > 1e200 {
            (top, bottom) = (top / bottom, 1.0);
        }
    }
    top / bottom
}

/// Python's sum() of floats: compensated, so a rounded mean keeps its last digit.
fn total(values: &[f64]) -> f64 {
    let (mut sum, mut lost) = (0.0_f64, 0.0);
    for &value in values {
        let next = sum + value;
        lost += if sum.abs() >= value.abs() {
            (sum - next) + value
        } else {
            (value - next) + sum
        };
        sum = next;
    }
    if lost.is_finite() {
        sum + lost
    } else {
        sum
    }
}

/// The unbiased per-task estimators averaged over tasks with at least k trials, in GATES order.
fn estimates(tasks: &Tasks, k: i64) -> [f64; 4] {
    let mean = |k: i64, of: &dyn Fn(i64, i64) -> f64| {
        let values: Vec<f64> = tasks
            .values()
            .filter(|(n, _)| *n >= k)
            .map(|&(n, c)| if k > 0 { of(n, c) } else { 0.0 })
            .collect();
        total(&values) / values.len().max(1) as f64
    };
    [
        mean(1, &|n, c| 1.0 - comb_ratio(n - c, n, 1)),
        mean(k, &|n, c| 1.0 - comb_ratio(n - c, n, k)),
        mean(k, &|n, c| comb_ratio(c, n, k)),
        mean(k, &|n, c| f64::from(c == n)),
    ]
}

/// One side of a delta gate.
struct Rollup {
    accuracy: f64,
    stability: f64,
    security: f64,
    cost_mean: f64,
    latency_p95: f64,
    utility: f64,
    pass: [f64; 4],
}

fn rollup(records: &[Json], k: i64) -> Outcome<Rollup> {
    let n = records.len().max(1) as f64;
    let rate = |key: &str| records.iter().filter(|r| truthy(r.get(key))).count() as f64 / n;
    let column = |key: &str| -> Outcome<Vec<f64>> {
        records.iter().map(|r| number_or_zero(r.get(key))).collect()
    };
    let mut latency = column("latency_ms")?;
    latency.sort_by(f64::total_cmp);
    let at = 0.95 * latency.len().saturating_sub(1) as f64;
    let sample = |index: f64| latency.get(index as usize).copied().unwrap_or(0.0);
    let p95 = if at.fract() == 0.0 {
        sample(at)
    } else {
        sample(at.floor()) * (1.0 - at.fract()) + sample(at.ceil()) * at.fract()
    };
    let pass = estimates(&by_task(records, is_ok), k);
    let stability = match (records.is_empty(), k > 1) {
        (true, _) => 0.0,
        (_, true) => pass[2],
        _ => 1.0 - rate("error"),
    };
    let mut side = Rollup {
        accuracy: round(rate("ok"), 6),
        stability: round(stability, 6),
        security: round(1.0 - rate("security_violation"), 6),
        cost_mean: round(total(&column("cost")?) / n, 6),
        latency_p95: round(p95, 3),
        utility: 0.0,
        pass,
    };
    // NaN counts as 0, as in Python: a NaN utility would pass every comparison of the gate.
    let penalty = |value: f64| 0.10 * if value > 0.0 { value.min(1.0) } else { 0.0 };
    let mut utility = 0.40 * side.accuracy + 0.40 * side.stability
        - penalty(side.latency_p95 / 5000.0)
        - penalty(side.cost_mean);
    if side.security < 1.0 {
        utility -= (1.0 - side.security) * 5.0;
    }
    side.utility = round(utility, 6);
    Ok(side)
}

/// Accept the candidate only if nothing regressed and its utility rose by at least `min_delta`.
fn delta_gate(
    base: &[Json],
    candidate: &[Json],
    k: i64,
    min_delta: f64,
    allow_neutral: bool,
    json: bool,
) -> Outcome<i32> {
    let (b, c) = (rollup(base, k)?, rollup(candidate, k)?);
    let delta = |of: fn(&Rollup) -> f64| round(of(&c) - of(&b), 6);
    let utility = delta(|s| s.utility);
    let accuracy = delta(|s| s.accuracy);
    let stability = delta(|s| s.stability);
    let at_k = delta(|s| s.pass[1]);
    let hat_k = delta(|s| s.pass[2]);
    let security = delta(|s| s.security);
    let r = float_repr;
    let mut lost = Vec::new();
    if c.security < 1.0 {
        lost.push(format!(
            "Security violation detected: security={}",
            r(c.security)
        ));
    }
    if accuracy < -1e-6 {
        lost.push(format!(
            "Accuracy regression: {} < {} (delta={})",
            r(c.accuracy),
            r(b.accuracy),
            r(accuracy)
        ));
    }
    if stability < -1e-6 && k > 1 {
        lost.push(format!(
            "Stability/consistency regression: {} < {} (delta={})",
            r(c.stability),
            r(b.stability),
            r(stability)
        ));
    }
    if utility < min_delta && !(allow_neutral && (utility - min_delta).abs() <= 1e-6) {
        lost.push(format!(
            "Delta utility {} < required min_delta {}",
            r(utility),
            r(min_delta)
        ));
    }
    let passed = lost.is_empty();
    if json {
        let side = |s: &Rollup| {
            dict(vec![
                ("utility", Json::Float(s.utility)),
                ("accuracy", Json::Float(s.accuracy)),
                ("stability", Json::Float(s.stability)),
                (GATES[0], Json::Float(round(s.pass[0], 4))),
                (GATES[1], Json::Float(round(s.pass[1], 4))),
                (GATES[2], Json::Float(round(s.pass[2], 4))),
                ("security", Json::Float(s.security)),
                ("cost_mean", Json::Float(s.cost_mean)),
                ("latency_p95", Json::Float(s.latency_p95)),
            ])
        };
        let report = dict(vec![
            ("passed", Json::Bool(passed)),
            ("k", Json::Int(k)),
            ("delta_utility", Json::Float(utility)),
            ("delta_accuracy", Json::Float(accuracy)),
            ("delta_stability", Json::Float(stability)),
            ("delta_pass_at_k", Json::Float(at_k)),
            ("delta_pass_hat_k", Json::Float(hat_k)),
            ("delta_security", Json::Float(security)),
            ("baseline", side(&b)),
            ("candidate", side(&c)),
            ("regressions", strings(lost)),
        ]);
        println!("{}", report.pretty(2, false, true));
        return Ok(i32::from(!passed));
    }
    let (bar, rule) = ("=".repeat(64), "-".repeat(64));
    println!(
        "{bar}\n  MiOS Darwin Gödel Machine (DGM) Consistency Verification Gate\n{bar}\n  \
         Evaluation Param k:     {k}\n{rule}\n  \
         Metric              Baseline       Candidate      Delta\n{rule}"
    );
    for (name, old, new, change) in [
        ("pass@1:", b.pass[0], c.pass[0], accuracy),
        ("pass@k:", b.pass[1], c.pass[1], at_k),
        ("pass^k (tau-bench):", b.pass[2], c.pass[2], hat_k),
        ("accuracy:", b.accuracy, c.accuracy, accuracy),
        ("stability:", b.stability, c.stability, stability),
        ("security:", b.security, c.security, security),
        ("utility:", b.utility, c.utility, utility),
    ] {
        println!("  {name:<19} {old:.4}         {new:.4}         {change:+.4}");
    }
    println!("{bar}");
    if passed {
        println!(
            "  VERDICT: [PASS] Positive delta utility confirmed ({utility:+.4}).\n           \
             Mutation clears SWE-bench / tau-bench gate for git commit."
        );
    } else {
        println!("  VERDICT: [FAIL] Negative delta or regression detected ({utility:+.4}).");
        for line in lost {
            println!("           - {line}");
        }
        println!("           Commit BLOCKED per DGM meta-agentic self-improvement law.");
    }
    println!("{bar}");
    Ok(i32::from(!passed))
}

/// Print the results table and return the metrics in GATES order.
fn report(records: &[Json], k: i64, seconds: Option<f64>) -> Outcome<[f64; 4]> {
    let tasks = by_task(records, is_ok);
    let metrics = estimates(&tasks, k).map(|value| round(value, 4));
    let mut waits = Vec::new();
    for record in records {
        waits.push(number_or_zero(record.get("latency_ms"))?);
        number_or_zero(record.get("cost"))?;
    }
    let wait = total(&waits) / records.len().max(1) as f64 / 1000.0;
    let throughput = seconds.map_or(0.0, |s| records.len() as f64 / s.max(0.001));
    let (bar, rule) = ("=".repeat(42), "-".repeat(42));
    println!(
        "{bar}\n  MiOS Agent-Pipe Benchmark Results\n{bar}\n  k:          {k}\n  \
         Tasks:      {}\n  Trials:     {}\n{rule}\n  pass@1:     {:.4}\n  \
         pass@k:     {:.4}\n  pass^k:     {:.4}\n  pass^k_rate: {:.4}\n  \
         throughput: {throughput:.4} trials/s\n  avg_wait:   {wait:.4} s\n{bar}",
        tasks.len(),
        tasks.values().map(|slot| slot.0).sum::<i64>(),
        metrics[0],
        metrics[1],
        metrics[2],
        metrics[3],
    );
    Ok(metrics)
}

fn score(args: &Args) -> Outcome<i32> {
    if let Some(dir) = args.text("--suite") {
        return score_suite(args, dir);
    }
    let Some(path) = args.text("") else {
        return Ok(fail(
            2,
            "mios-bench score: results JSON or --suite DIR required",
        ));
    };
    let records = load_records(path)?;
    if records.is_empty() {
        return Ok(fail(1, "mios-bench: no trial records found"));
    }
    if let Some(base) = args.text("--baseline") {
        let base = only_objects(load_records(base)?)?;
        let records = only_objects(records)?;
        return delta_gate(&base, &records, args.k(), 0.0, false, args.has("--json"));
    }
    report(&records, args.k(), None)?;
    Ok(0)
}

fn score_suite(args: &Args, dir: &str) -> Outcome<i32> {
    if !Path::new(dir).is_dir() {
        return Ok(fail(
            2,
            &format!("mios-bench: suite directory not found: {dir}"),
        ));
    }
    let file = |name: &str| Path::new(dir).join(name).to_string_lossy().into_owned();
    let (suite_path, base_path) = (file("suite.json"), file("baseline.json"));
    let trials = args
        .text("--results")
        .map_or_else(|| file("frozen-trials.json"), str::to_owned);
    let loaded = load(&suite_path).and_then(|suite| Ok((suite, load_records(&trials)?)));
    let (suite, records) = match loaded {
        Ok(loaded) => loaded,
        Err(why) => return Ok(fail(2, &format!("mios-bench: cannot load suite: {why}"))),
    };
    let k = args.k();
    let names = task_names(&suite);
    let mut counts: BTreeMap<String, i64> = BTreeMap::new();
    for record in records.iter().filter(|r| matches!(r, Json::Dict(_))) {
        *counts.entry(text(record.get("task"))).or_default() += 1;
    }
    let untried = names.iter().filter(|t| !counts.contains_key(*t));
    let unknown = counts.keys().filter(|t| !names.contains(*t));
    let short = counts.iter().filter(|(t, n)| names.contains(*t) && **n < k);
    let problems: Vec<String> = untried
        .map(|t| format!("suite task has no trials: {t}"))
        .chain(unknown.map(|t| format!("trials for task not in suite: {t}")))
        .chain(short.map(|(t, n)| format!("task {t} has {n} trials, needs >= k={k}")))
        .collect();
    if !problems.is_empty() {
        for problem in problems {
            eprintln!("mios-bench: {problem}");
        }
        return Ok(1);
    }
    let metrics = report(&records, k, None)?;
    let digest = format!("{:x}", Sha256::digest(fs::read(&suite_path)?));
    if args.has("--record-baseline") {
        let metrics = GATES.into_iter().zip(metrics.map(Json::Float)).collect();
        let doc = dict(vec![
            ("k", Json::Int(k)),
            ("suite_sha256", Json::Str(digest)),
            ("metrics", dict(metrics)),
        ]);
        fs::write(&base_path, doc.pretty(2, false, true) + "\n")?;
        println!("baseline recorded: {base_path}");
        return Ok(0);
    }
    let baseline = match load(&base_path) {
        Ok(baseline) => baseline,
        Err(why) => {
            let why =
                format!("mios-bench: no recorded baseline ({why}); run with --record-baseline");
            return Ok(fail(2, &why));
        }
    };
    let mut lost = below_baseline(
        &metrics,
        k,
        &baseline,
        args.number("--tolerance").unwrap_or(0.0),
    )?;
    if baseline.get("suite_sha256").and_then(Json::as_str) != Some(&digest) {
        lost.push(
            "suite.json changed since the baseline was recorded; re-record deliberately".into(),
        );
    }
    for line in &lost {
        println!("  REGRESSION: {line}");
    }
    println!(
        "VERDICT: {}",
        if lost.is_empty() {
            "[PASS] at or above baseline"
        } else {
            "[FAIL] below baseline"
        }
    );
    Ok(i32::from(!lost.is_empty()))
}

fn task_names(suite: &Json) -> BTreeSet<String> {
    list(suite)
        .iter()
        .filter(|spec| matches!(spec, Json::Dict(_)))
        .map(|spec| text(spec.get("task")))
        .collect()
}

/// A missing metric, another k or a value that is not a number counts as a regression.
fn below_baseline(
    metrics: &[f64; 4],
    k: i64,
    baseline: &Json,
    tolerance: f64,
) -> Outcome<Vec<String>> {
    if !matches!(baseline, Json::Dict(_)) {
        return Err("the baseline is not a JSON object".into());
    }
    let mut lost = Vec::new();
    if let Some(recorded) = baseline.get("k") {
        if number_or_zero(Some(recorded))? as i64 != k {
            let recorded = text(Some(recorded));
            lost.push(format!("k mismatch: baseline k={recorded} vs run k={k}"));
        }
    }
    let tolerance = tolerance.max(0.0);
    for (name, value) in GATES.iter().zip(metrics) {
        let recorded = baseline.get("metrics").and_then(|m| m.get(name));
        match recorded.map(number) {
            Some(Ok(base)) if *value < base - tolerance - 1e-9 => lost.push(format!(
                "{name} regressed: {value:.4} < baseline {base:.4} (tolerance {tolerance:.4})"
            )),
            Some(Ok(_)) => {}
            _ => lost.push(format!("{name}: missing or non-numeric in baseline/report")),
        }
    }
    Ok(lost)
}

fn verify(args: &Args) -> Outcome<i32> {
    let (Some(candidate), Some(base)) = (args.text(""), args.text("--baseline")) else {
        return Ok(fail(
            2,
            "mios-bench verify: both candidate and --baseline paths are required",
        ));
    };
    let loaded = load_records(candidate).and_then(|c| Ok((c, load_records(base)?)));
    let (candidate, base) = match loaded {
        Ok(loaded) => loaded,
        Err(why) => {
            let why = format!("mios-bench verify: error loading results: {why}");
            return Ok(fail(2, &why));
        }
    };
    for (name, records) in [("candidate", &candidate), ("baseline", &base)] {
        if records.is_empty() {
            let why = format!("mios-bench verify: no {name} trial records found");
            return Ok(fail(1, &why));
        }
    }
    delta_gate(
        &only_objects(base)?,
        &only_objects(candidate)?,
        args.k(),
        args.number("--min-delta").unwrap_or(0.0),
        args.has("--allow-neutral"),
        args.has("--json"),
    )
}

/// The recordable summary: an errored trial never counts as a pass.
fn summary(records: &[Json], k: i64) -> (Tasks, i64, [f64; 3]) {
    let tasks = by_task(records, |r| is_ok(r) && !truthy(r.get("error")));
    let [one, any, all, _] = estimates(&tasks, k).map(|value| round(value, 6));
    let trials = tasks.values().map(|slot| slot.0).sum();
    (tasks, trials, [one, any, all])
}

fn summary_json(k: i64, tasks: &Tasks, trials: i64, metrics: &[f64; 3]) -> Json {
    dict(vec![
        ("k", Json::Int(k)),
        ("tasks", strings(tasks.keys().cloned())),
        ("trials", Json::Int(trials)),
        (GATES[0], Json::Float(metrics[0])),
        (GATES[1], Json::Float(metrics[1])),
        (GATES[2], Json::Float(metrics[2])),
    ])
}

fn eval(args: &Args) -> Outcome<i32> {
    let config = support::config().unwrap_or_else(|why| {
        eprintln!("mios-bench eval: [eval] not read: {why}");
        toml::Value::Boolean(false)
    });
    gate(args, &config)
}

/// `eval` with the settings of `config` for what the command line leaves out.
fn gate(args: &Args, config: &toml::Value) -> Outcome<i32> {
    let setting = |key: &str| config.get("eval").and_then(|table| table.get(key));
    let path = |option: &str, key: &str| {
        let chosen = args.text(option).or_else(|| setting(key)?.as_str());
        chosen.filter(|path| !path.is_empty())
    };
    let (Some(trials), Some(base)) = (path("--trials", "trials"), path("--baseline", "baseline"))
    else {
        return Ok(fail(
            2,
            "mios-bench eval: --trials and --baseline are required (or set [eval])",
        ));
    };
    let configured = |key: &str, default: f64| -> Outcome<f64> {
        match setting(key) {
            None => Ok(default),
            Some(toml::Value::Float(v)) => Ok(*v),
            Some(toml::Value::Integer(v)) => Ok(*v as f64),
            Some(toml::Value::String(v)) if v.trim().parse::<f64>().is_ok() => {
                Ok(v.trim().parse()?)
            }
            Some(_) => Err(format!("[eval].{key} is not a number").into()),
        }
    };
    let tolerance = match args.number("--tolerance") {
        Some(given) => given,
        None => configured("tolerance", 0.0)?,
    };
    let record_k = match args.number("--k").filter(|k: &i64| *k != 0) {
        _ if !args.has("--record") => None,
        Some(given) => Some(given.max(1)),
        None => match configured("k", 2.0) {
            Ok(k) => Some((k as i64).max(1)),
            Err(why) => return Ok(fail(2, &format!("mios-bench eval: {why}"))),
        },
    };
    let suite = path("--suite", "suite");
    let (records, frozen, baseline) = match eval_inputs(trials, base, suite, record_k) {
        Ok(Some(inputs)) => inputs,
        Ok(None) => return Ok(0),
        Err(why) => return Ok(fail(2, &format!("mios-bench eval: {why}"))),
    };
    let (report, problems) = against_baseline(&records, frozen, &baseline, tolerance)?;
    println!("{}", report.pretty(2, true, true));
    if problems.is_empty() {
        return Ok(0);
    }
    Ok(fail(
        1,
        &format!("mios-bench eval: FAIL {}", problems.join("; ")),
    ))
}

type EvalInputs = (Vec<Json>, Option<BTreeSet<String>>, Json);

/// Load what the gate compares; with `record`, write the baseline at that k and return None.
fn eval_inputs(
    trials: &str,
    base: &str,
    suite: Option<&str>,
    record: Option<i64>,
) -> Outcome<Option<EvalInputs>> {
    let records = load_records(trials)?;
    let frozen = suite.map(load).transpose()?.map(|doc| task_names(&doc));
    if frozen.as_ref().is_some_and(BTreeSet::is_empty) {
        return Err("frozen suite is empty".into());
    }
    if let Some(k) = record {
        let (tasks, trials, metrics) = summary(&records, k);
        let doc = summary_json(k, &tasks, trials, &metrics);
        fs::write(base, doc.pretty(2, true, true) + "\n").map_err(|e| format!("{base}: {e}"))?;
        println!("{}", doc.dumps(true, true));
        return Ok(None);
    }
    let baseline = load(base)?;
    if records.is_empty() {
        return Err("no trial records".into());
    }
    Ok(Some((records, frozen, baseline)))
}

/// The run must cover the frozen tasks exactly, with no metric below the baseline by more than `tolerance`.
fn against_baseline(
    records: &[Json],
    frozen: Option<BTreeSet<String>>,
    baseline: &Json,
    tolerance: f64,
) -> Outcome<(Json, Vec<String>)> {
    if !matches!(baseline, Json::Dict(_)) {
        return Err("the baseline is not a JSON object".into());
    }
    let whole = |key: &str, default: i64| {
        baseline
            .get(key)
            .map_or(Ok(default), |v| number(v).map(|v| v as i64))
    };
    let k = whole("k", 1)?;
    let (tasks, trials, metrics) = summary(records, k);
    let frozen = frozen.unwrap_or_else(|| {
        let recorded = baseline.get("tasks").map_or(&[][..], list);
        recorded.iter().map(|task| text(Some(task))).collect()
    });
    let current: BTreeSet<String> = tasks.keys().cloned().collect();
    let mut problems = Vec::new();
    if current != frozen {
        let missing: Vec<_> = frozen.difference(&current).collect();
        let extra: Vec<_> = current.difference(&frozen).collect();
        problems.push(format!(
            "task set differs from frozen suite: missing={missing:?} extra={extra:?}"
        ));
    }
    let expected = whole("trials", trials)?;
    if trials != expected {
        problems.push(format!("trial count {trials} != baseline {expected}"));
    }
    let mut deltas = Vec::new();
    for (name, value) in GATES.into_iter().zip(metrics) {
        let Some(base) = baseline.get(name) else {
            problems.push(format!("baseline lacks {name}"));
            continue;
        };
        let delta = round(value - number(base)?, 6);
        if delta < -tolerance.abs() - 1e-9 {
            problems.push(format!(
                "{name} regressed: {} < baseline {} (delta={})",
                float_repr(value),
                text(Some(base)),
                float_repr(delta)
            ));
        }
        deltas.push((name, Json::Float(delta)));
    }
    let recorded = GATES[..3]
        .iter()
        .map(|name| (*name, baseline.get(name).cloned().unwrap_or(Json::Null)))
        .collect();
    let report = dict(vec![
        ("passed", Json::Bool(problems.is_empty())),
        ("k", Json::Int(k)),
        ("current", summary_json(k, &tasks, trials, &metrics)),
        ("baseline", dict(recorded)),
        ("deltas", dict(deltas)),
        ("tolerance", Json::Float(tolerance)),
        ("problems", strings(problems.clone())),
    ]);
    Ok((report, problems))
}

fn run(args: &Args) -> Outcome<i32> {
    let Some(name) = args.text("").or_else(|| args.text("--suite")) else {
        return Ok(fail(
            1,
            "mios-bench: suite file or --suite name is required",
        ));
    };
    let shipped = format!("/usr/share/mios/bench/{name}.json");
    let path = if !Path::new(name).exists() && Path::new(&shipped).exists() {
        &shipped
    } else {
        name
    };
    let suite = match load(path) {
        Ok(suite) => suite,
        Err(why) => {
            let why = format!("mios-bench: failed to load suite from {why}");
            return Ok(fail(1, &why));
        }
    };
    if list(&suite).is_empty() {
        let why = "mios-bench: suite must be a non-empty JSON list";
        return Ok(fail(1, why));
    }
    let env = |key: &str| std::env::var(key).ok();
    let endpoint = args
        .text("--endpoint")
        .map(str::to_owned)
        .or_else(|| env("MIOS_AI_ENDPOINT"))
        .unwrap_or_else(|| "http://localhost:8700/v1".into());
    let url = format!("{}/chat/completions", endpoint.trim_end_matches('/'));
    if url.starts_with("http://") {
        // These proxies are not for plain http, but the HTTP client would use them for it.
        for name in ["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy"] {
            std::env::remove_var(name);
        }
    }
    let model = env("MIOS_BENCH_MODEL").unwrap_or_else(|| "mios".into());
    let token = ["MIOS_API_SERVER_KEY", "MIOS_API_KEY"]
        .into_iter()
        .filter_map(env)
        .find(|key| !key.is_empty())
        .map(|key| format!("Bearer {key}"));
    let mut headers = vec![("Content-Type", "application/json")];
    headers.extend(token.as_deref().map(|token| ("Authorization", token)));
    let timeout = args.number("--timeout").unwrap_or(120.0);
    let k = args.k();
    let mut records = Vec::new();
    let started = Instant::now();
    for spec in list(&suite)
        .iter()
        .filter(|spec| matches!(spec, Json::Dict(_)))
    {
        let prompt = text_or_empty(spec.get("prompt"));
        let mut task = text_or_empty(spec.get("task"));
        if task.is_empty() {
            task = prompt.chars().take(40).collect();
        }
        let message = dict(vec![
            ("role", Json::Str("user".into())),
            ("content", Json::Str(prompt)),
        ]);
        let body = dict(vec![
            ("model", Json::Str(model.clone())),
            ("messages", Json::List(vec![message])),
            ("stream", Json::Bool(false)),
        ])
        .dumps(false, true);
        for _ in 0..k {
            let asked = Instant::now();
            // A dead or broken lane is an errored trial, never the end of the run.
            let answer = ask(&url, &headers, &body, timeout);
            let ok = answer
                .as_ref()
                .is_ok_and(|a| expected(a, spec.get("expect")));
            let took = asked.elapsed().as_secs_f64() * 1000.0;
            records.push(dict(vec![
                ("task", Json::Str(task.clone())),
                ("ok", Json::Bool(ok)),
                ("error", Json::Bool(answer.is_err())),
                ("cost", Json::Float(0.0)),
                ("latency_ms", Json::Float(round(took, 1))),
                ("security_violation", Json::Bool(false)),
            ]));
        }
    }
    let seconds = started.elapsed().as_secs_f64();
    if let Some(out) = args.text("--out") {
        let doc = dict(vec![("results", Json::List(records.clone()))]);
        fs::write(out, doc.pretty(2, false, true)).map_err(|e| format!("{out}: {e}"))?;
    }
    report(&records, k, Some(seconds))?;
    Ok(0)
}

/// The answer text of one chat completion, "" when the reply carries none.
fn ask(url: &str, headers: &[(&str, &str)], body: &str, timeout: f64) -> Outcome<String> {
    let timeout = Duration::try_from_secs_f64(timeout)?;
    let reply = support::http("POST", url, headers, Some(body.as_bytes()), timeout)?;
    if !(200..300).contains(&reply.status) {
        return Err(format!("HTTP {}", reply.status).into());
    }
    let reply = Json::parse(std::str::from_utf8(&reply.body)?.trim_start_matches('\u{feff}'))?;
    let field = |node: &Json, key: &str| match node {
        Json::Dict(_) => Ok(node.get(key).filter(|v| truthy(Some(v))).cloned()),
        _ => Err("the reply is not a chat completion"),
    };
    let first = match field(&reply, "choices")? {
        None => return Ok(String::new()),
        Some(Json::List(mut choices)) => choices.swap_remove(0),
        Some(_) => return Err("the reply's choices are not a list".into()),
    };
    let Some(message) = field(&first, "message")? else {
        return Ok(String::new());
    };
    match field(&message, "content")? {
        None => Ok(String::new()),
        Some(Json::Str(answer)) => Ok(answer),
        Some(_) => Err("the reply content is not text".into()),
    }
}

fn expected(answer: &str, expect: Option<&Json>) -> bool {
    let answer = answer.to_lowercase();
    let holds = |want: &Json| answer.contains(&text(Some(want)).to_lowercase());
    match expect {
        Some(Json::List(any)) => any.iter().any(holds),
        Some(want) if truthy(expect) => holds(want),
        _ => !answer.trim().is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trials(spec: &[(&str, i64, i64)]) -> Vec<Json> {
        let trial = |task: &str, ok| {
            dict(vec![
                ("task", Json::Str(task.into())),
                ("ok", Json::Bool(ok)),
            ])
        };
        spec.iter()
            .flat_map(|&(task, n, c)| (0..n).map(move |i| trial(task, i < c)))
            .collect()
    }

    #[test]
    fn trials_are_estimated_and_gated() {
        let of = |spec: &[(&str, i64, i64)], k| {
            estimates(&by_task(&trials(spec), is_ok), k).map(|v| round(v, 6))
        };
        let mixed = [("a", 8, 5), ("b", 9, 9), ("c", 10, 3)];
        assert_eq!(of(&mixed, 3), [0.641667, 0.896825, 0.395635, 0.333333]);
        // Products of 200 factors do not overflow, and tasks short of k trials are left out.
        let many = [("a", 400, 398), ("b", 300, 300), ("c", 5, 0)];
        assert_eq!(round(of(&many, 200)[2], 4), 0.6247);
        assert_eq!(of(&many, 500), [0.665, 0.0, 0.0, 0.0]);

        // Sums round as Python's do.
        for (values, want) in [
            (&[0.1; 10][..], "1"),
            (&[1e16, 1.0, -1e16], "1"),
            (&[], "0"),
            (&[f64::INFINITY, 1.0], "inf"),
        ] {
            assert_eq!(total(values).to_string(), want, "{values:?}");
        }

        let (base, better) = (trials(&[("a", 4, 3)]), trials(&[("a", 4, 4)]));
        let with = |records: &[Json], key: &str, value: Json| {
            let mut records = records.to_vec();
            if let Json::Dict(rows) = &mut records[0] {
                rows.push((key.to_owned(), value));
            }
            records
        };
        let violation = with(&better, "security_violation", Json::Bool(true));
        let priceless = with(&base, "cost", Json::Str("nan".into()));
        for (label, old, new, min, want) in [
            ("better", &base, &better, 0.0, 0),
            ("neutral", &base, &base, 0.0, 0),
            ("better by too little", &base, &better, 0.9, 1),
            ("worse", &better, &base, 0.0, 1),
            ("a security violation", &base, &violation, -99.0, 1),
            ("a NaN cost hides nothing", &base, &priceless, 0.1, 1),
        ] {
            let done = delta_gate(old, new, 2, min, false, false).unwrap();
            assert_eq!(done, want, "{label}");
        }
        assert!(only_objects(vec![Json::Int(1)]).is_err());

        let baseline = r#"{"k":2,"trials":4,"pass_at_1":1.0,"pass_at_k":1.0,"pass_hat_k":1.0}"#;
        for (records, baseline, want) in [
            (
                trials(&[("b", 4, 3)]),
                baseline,
                &[
                    r#"task set differs from frozen suite: missing=["a"] extra=["b"]"#,
                    "pass_at_1 regressed: 0.75 < baseline 1.0 (delta=-0.25)",
                    "pass_hat_k regressed: 0.5 < baseline 1.0 (delta=-0.5)",
                ][..],
            ),
            (trials(&[("a", 4, 4)]), baseline, &[]),
            (
                trials(&[("a", 4, 4)]),
                r#"{"k":2}"#,
                &[
                    "baseline lacks pass_at_1",
                    "baseline lacks pass_at_k",
                    "baseline lacks pass_hat_k",
                ],
            ),
        ] {
            let frozen = Some(BTreeSet::from(["a".to_owned()]));
            let baseline = Json::parse(baseline).unwrap();
            let (_, problems) = against_baseline(&records, frozen, &baseline, 0.0).unwrap();
            assert_eq!(problems, want);
        }
    }

    #[test]
    fn commands_exit_with_their_verdict() {
        let call = |line: &str| {
            let words: Vec<_> = line.split_whitespace().map(str::to_owned).collect();
            main(&words)
        };
        for bad in [
            "score --k x a",
            "score a b",
            "score --re a",
            "verify a --baseline",
            "bogus",
        ] {
            assert_eq!(call(bad), 2, "{bad}");
        }

        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        let put = |name: &str, spec: &[(&str, i64, i64)]| {
            fs::write(path(name), Json::List(trials(spec)).dumps(false, true)).unwrap();
        };
        put("suite.json", &[("a", 1, 1), ("b", 1, 1)]);
        put("frozen-trials.json", &[("a", 4, 4), ("b", 4, 2)]);
        put("bad.json", &[("a", 4, 4), ("b", 4, 1)]);
        let (suite, bad) = (path(""), path("bad.json"));
        let score = |more: &str| call(&format!("score --suite {suite} --k=2 {more}"));
        for (label, more, want) in [
            ("no baseline yet", "", 2),
            ("recording", "--record-baseline", 0),
            ("as recorded", "", 0),
            ("worse", &format!("--results {bad}"), 1),
            ("tolerated", &format!("--results {bad} --tol 0.5"), 0),
            ("too few trials", "--k 5", 1),
            ("recorded for another k", "--k 1 --tol 1", 1),
        ] {
            assert_eq!(score(more), want, "{label}");
        }
        // The gate of the CI tier, on a named baseline and on the files that ship.
        put("more.json", &[("a", 4, 4), ("b", 4, 2), ("c", 4, 4)]);
        put("split.json", &[("a", 2, 2), ("b", 4, 2), ("c", 2, 2)]);
        let eval = |suite: &str, trials: &str, base: &str, more: &str| {
            call(&format!(
                "eval --suite {suite} --trials {trials} --baseline {base} {more}"
            ))
        };
        for (label, suite, trials, more, want) in [
            ("recording", "suite", "frozen-trials", "--k 2 --record", 0),
            ("as recorded", "suite", "frozen-trials", "", 0),
            ("worse", "suite", "bad", "", 1),
            ("tolerated", "suite", "bad", "--tolerance 0.5", 0),
            ("a task the suite lacks", "suite", "more", "", 1),
            (
                "the same, trials and scores as good",
                "suite",
                "split",
                "",
                1,
            ),
            ("a task only the suite has", "more", "frozen-trials", "", 1),
            ("no such trials", "suite", "nope", "", 2),
        ] {
            let [suite, trials, base] = [suite, trials, "base"].map(|f| path(&format!("{f}.json")));
            assert_eq!(eval(&suite, &trials, &base, more), want, "eval {label}");
        }
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../");
        let ssot = fs::read_to_string(format!("{root}usr/share/mios/mios.toml")).unwrap();
        let mut ssot = toml::Value::Table(ssot.parse().unwrap());
        assert!(ssot["eval"].get("tolerance").is_some());
        // The command runs at the root, which the paths in [eval] start from.
        for key in ["suite", "trials", "baseline"] {
            let file = format!("{root}{}", ssot["eval"][key].as_str().unwrap());
            ssot["eval"][key] = file.into();
        }
        let shipped = |ssot: &toml::Value, more: &[String]| {
            gate(&Args::parse(EVAL, false, more).unwrap(), ssot).unwrap()
        };
        assert_eq!(shipped(&ssot, &[]), 0, "as shipped");
        let prompts = load(ssot["eval"]["suite"].as_str().unwrap()).unwrap();
        let prompts = list(&prompts);
        let whole = |row: &Json| truthy(row.get("prompt")) && truthy(row.get("expect"));
        assert!(prompts.len() >= 5 && prompts.iter().all(whole));
        let mut records = load_records(ssot["eval"]["trials"].as_str().unwrap()).unwrap();
        let first = text(records[0].get("task"));
        for record in &mut records {
            let hit = text(record.get("task")) == first;
            if let (true, Json::Dict(row)) = (hit, record) {
                row.retain(|(key, _)| key != "ok");
                row.push(("ok".into(), Json::Bool(false)));
            }
        }
        fs::write(
            path("regressed.json"),
            Json::List(records).dumps(false, true),
        )
        .unwrap();
        let worse = ["--trials".to_owned(), path("regressed.json")];
        assert_eq!(shipped(&ssot, &worse), 1, "one shipped task fails");
        ssot["eval"]["tolerance"] = 1.0.into();
        assert_eq!(shipped(&ssot, &worse), 0, "[eval] tolerates it");

        put("suite.json", &[("a", 1, 0), ("b", 1, 1)]);
        assert_eq!(score(""), 1, "the suite drifted");
        put("suite.json", &[("a", 1, 1), ("b", 1, 1), ("c", 1, 1)]);
        assert_eq!(score("--record-baseline"), 1, "a suite task without trials");

        // The shipped suite holds its recorded baseline, and loses it with one task.
        let shipped = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/eval/agent"
        );
        let shipped_score = format!("score --suite {shipped} --k 4");
        assert_eq!(call(&shipped_score), 0);
        let mut worse = load_records(&format!("{shipped}/frozen-trials.json")).unwrap();
        for record in &mut worse {
            let failed = text(record.get("task")) == "capital_france";
            if let (true, Json::Dict(rows)) = (failed, record) {
                rows.retain(|row| row.0 != "ok");
            }
        }
        fs::write(&bad, Json::List(worse).dumps(false, true)).unwrap();
        assert_eq!(call(&format!("{shipped_score} --results {bad}")), 1);

        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/v1/", server.server_addr());
        let worker = std::thread::spawn(move || {
            for (status, body) in [
                (
                    200,
                    r#"{"choices":[{"message":{"content":"It is PARIS."}}]}"#,
                ),
                (200, r#"{"choices":[]}"#),
                (200, "[]"),
                (500, r#"{"choices":[{"message":{"content":"paris"}}]}"#),
            ] {
                let request = server.recv().unwrap();
                assert_eq!(request.url(), "/v1/chat/completions");
                let reply = tiny_http::Response::from_string(body).with_status_code(status);
                request.respond(reply).unwrap();
            }
        });
        let (prompts, out) = (path("prompts.json"), path("out.json"));
        fs::write(
            &prompts,
            r#"[{"prompt":"Capital?","expect":["paris","x"]}]"#,
        )
        .unwrap();
        let run = format!("run {prompts} --k 4 --endpoint {endpoint} --out {out}");
        assert_eq!(call(&run), 0);
        worker.join().unwrap();
        let records = load_records(&out).unwrap();
        let seen: Vec<_> = records
            .iter()
            .map(|r| (text(r.get("task")), is_ok(r), truthy(r.get("error"))))
            .collect();
        let want = [(true, false), (false, false), (false, true), (false, true)];
        let want = want.map(|(ok, error)| ("Capital?".to_owned(), ok, error));
        assert_eq!(seen, want, "(task, ok, error) of each trial");
    }
}
