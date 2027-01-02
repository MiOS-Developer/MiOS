// AI-hint: Measures 4K random, 1M sequential and fsync performance of a directory and compares it with the storage floors for AI inference.
// AI-related: usr/bin/mios-bench-storage, src/mios-rs/mios-runtime/src/support.rs
use crate::support::{float_repr, quiet_pipe, Json, Outcome};
use std::{
    ffi::CString,
    fs::File,
    io::{Read, Result, Write},
    os::unix::{ffi::OsStrExt, fs::FileExt},
    path::{Component, Path, PathBuf},
    sync::OnceLock,
    time::Instant,
};

pub const TOOLS: &[crate::Tool] = &[("mios-bench-storage", main)];

const BLOCK: usize = 4096;
const MIB: usize = 1 << 20;
const MAX_RANDOM_OPS: u32 = 50_000;

struct Floor {
    name: &'static str,
    description: &'static str,
    read_iops: i64,
    write_iops: i64,
    read_mbps: f64,
    write_mbps: f64,
    fsync_p95_us: f64,
}

const FLOORS: [Floor; 4] = [
    Floor {
        name: "edge_llm",
        description: "Floor for Edge LLM Inference (llama.cpp, quantized GGUF models, low KV slot paging)",
        read_iops: 3000,
        write_iops: 1500,
        read_mbps: 250.0,
        write_mbps: 120.0,
        fsync_p95_us: 20000.0,
    },
    Floor {
        name: "heavy_gpu",
        description: "Floor for Heavy GPU Inference & Multi-Agent Swarms (vLLM, SGLang, continuous KV swapping)",
        read_iops: 20000,
        write_iops: 10000,
        read_mbps: 1200.0,
        write_mbps: 600.0,
        fsync_p95_us: 5000.0,
    },
    Floor {
        name: "cephfs_pool",
        description: "Floor for Distributed CephFS Cluster Subvolumes & Shared Model Caches",
        read_iops: 1500,
        write_iops: 800,
        read_mbps: 180.0,
        write_mbps: 90.0,
        fsync_p95_us: 35000.0,
    },
    Floor {
        name: "standard",
        description: "General NVMe / SATA SSD Workstation Storage Baseline",
        read_iops: 5000,
        write_iops: 2500,
        read_mbps: 400.0,
        write_mbps: 200.0,
        fsync_p95_us: 15000.0,
    },
];

const USAGE: &str = "\
usage: mios-bench-storage [-h] [--path PATH] [--file-size FILE_SIZE]
                          [--duration DURATION]
                          [--profile {edge_llm,heavy_gpu,cephfs_pool,standard}]
                          [--quick] [--json]
";

const HELP: &str = "
MiOS Storage Performance Benchmark Tool (mios-bench-storage)

options:
  -h, --help            show this help message and exit
  --path, --target-dir PATH
                        Benchmark target directory (default: system tmp or
                        /var/tmp/mios/bench)
  --file-size FILE_SIZE
                        Benchmark scratch file size in MB (default: 32MB)
  --duration, --runtime DURATION
                        Test duration in seconds per phase (default: 1.5s)
  --profile {edge_llm,heavy_gpu,cephfs_pool,standard}
                        AI Inference Floor Profile
  --quick               Quick mode (0.5s duration, 16MB file)
  --json                Output machine-readable JSON
";

struct Options {
    path: String,
    size_mb: i64,
    seconds: f64,
    floor: &'static Floor,
    quick: bool,
    json: bool,
}

/// None asks for the help text. Long options may be shortened to an unambiguous prefix.
fn parse(args: &[String]) -> std::result::Result<Option<Options>, String> {
    const FLAGS: [&str; 9] = [
        "--path",
        "--target-dir",
        "--file-size",
        "--duration",
        "--runtime",
        "--profile",
        "--quick",
        "--json",
        "--help",
    ];
    let mut options = Options {
        path: String::new(),
        size_mb: 32,
        seconds: 1.5,
        floor: &FLOORS[3],
        quick: false,
        json: false,
    };
    let mut unknown = Vec::new();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg, None), |(n, v)| (n, Some(v)));
        let matches: Vec<_> = match FLAGS.iter().find(|flag| **flag == name) {
            Some(flag) => vec![*flag],
            None if name.len() > 2 => FLAGS.into_iter().filter(|f| f.starts_with(name)).collect(),
            None => vec![],
        };
        let flag = match matches[..] {
            _ if arg == "-h" => return Ok(None),
            [] => {
                unknown.push(arg);
                continue;
            }
            [flag] => flag,
            _ => {
                let matches = matches.join(", ");
                return Err(format!("ambiguous option: {arg} could match {matches}"));
            }
        };
        if let "--quick" | "--json" | "--help" = flag {
            if let Some(value) = inline {
                let flag = if flag == "--help" { "-h/--help" } else { flag };
                return Err(format!(
                    "argument {flag}: ignored explicit argument '{value}'"
                ));
            }
            match flag {
                "--quick" => options.quick = true,
                "--json" => options.json = true,
                _ => return Ok(None),
            }
            continue;
        }
        let label = match flag {
            "--path" | "--target-dir" => "--path/--target-dir",
            "--duration" | "--runtime" => "--duration/--runtime",
            _ => flag,
        };
        // A separate value may start with a dash only when it is a negative number.
        let value = inline
            .or_else(|| {
                args.next().filter(|value| {
                    let negative = value.strip_prefix('-');
                    negative.is_none_or(|rest| {
                        rest.is_empty()
                            || rest.starts_with(|c: char| c.is_ascii_digit() || c == '.')
                    })
                })
            })
            .ok_or_else(|| format!("argument {label}: expected one argument"))?;
        let bad = |kind| format!("argument {label}: invalid {kind}: '{value}'");
        match flag {
            "--file-size" => {
                options.size_mb = value.trim().parse().map_err(|_| bad("int value"))?;
            }
            "--duration" | "--runtime" => {
                options.seconds = value.trim().parse().map_err(|_| bad("float value"))?;
            }
            "--profile" => {
                options.floor = FLOORS.iter().find(|f| f.name == value).ok_or_else(|| {
                    let names = FLOORS
                        .each_ref()
                        .map(|f| format!("'{}'", f.name))
                        .join(", ");
                    format!("{} (choose from {names})", bad("choice"))
                })?;
            }
            _ => options.path = value.to_owned(),
        }
    }
    if unknown.is_empty() {
        Ok(Some(options))
    } else {
        Err(format!("unrecognized arguments: {}", unknown.join(" ")))
    }
}

fn round(value: f64, digits: usize) -> f64 {
    format!("{value:.digits$}").parse().unwrap_or(value)
}

/// Percentile `p` (0..=100) of sorted `data`, interpolated between neighbours.
fn percentile(data: &[f64], p: f64) -> f64 {
    let place = data.len().saturating_sub(1) as f64 * (p / 100.0);
    let at = |index: f64| data.get(index as usize).copied().unwrap_or(0.0);
    if place.fract() == 0.0 {
        return at(place);
    }
    at(place.floor()) * (place.ceil() - place) + at(place.ceil()) * (place - place.floor())
}

/// Operations per second and mean latency in microseconds; a write run includes its final fsync.
fn random_4k(file: &File, seconds: f64, write: bool, buffer: &mut [u8]) -> Result<(f64, f64)> {
    let block = &mut buffer[..BLOCK];
    let blocks = (file.metadata()?.len() / BLOCK as u64).max(2);
    let mut seed = [0; 8];
    File::open("/dev/urandom")?.read_exact(&mut seed)?;
    let mut state = u64::from_ne_bytes(seed) | 1;
    let (mut ops, mut busy_us) = (0, 0.0);
    let start = Instant::now();
    while start.elapsed().as_secs_f64() < seconds && ops < MAX_RANDOM_OPS {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let offset = state % blocks * BLOCK as u64;
        let began = Instant::now();
        if write {
            file.write_at(block, offset)?;
        } else {
            file.read_at(block, offset)?;
        }
        busy_us += began.elapsed().as_secs_f64() * 1e6;
        ops += 1;
    }
    if write {
        file.sync_all()?;
    }
    let rate = f64::from(ops) / start.elapsed().as_secs_f64();
    Ok((round(rate, 2), round(busy_us / f64::from(ops.max(1)), 2)))
}

/// MiB per second over repeated passes of the file; a write run includes its final fsync.
fn sequential_1m(file: &File, seconds: f64, write: bool, buffer: &mut [u8]) -> Result<f64> {
    let size = file.metadata()?.len();
    let (mut offset, mut total) = (0, 0);
    let start = Instant::now();
    while start.elapsed().as_secs_f64() < seconds {
        let chunk = &mut buffer[..(size - offset).min(MIB as u64) as usize];
        let done = if write {
            file.write_at(chunk, offset)?
        } else {
            file.read_at(chunk, offset)?
        } as u64;
        total += done;
        offset += done;
        if done == 0 || offset >= size {
            offset = 0;
        }
    }
    if write {
        file.sync_all()?;
    }
    let mib = total as f64 / MIB as f64;
    Ok(round(mib / start.elapsed().as_secs_f64(), 2))
}

/// Sorted fsync times in microseconds, each after a 4K write.
fn fsync_latencies(file: &File, iterations: usize, block: &[u8]) -> Result<Vec<f64>> {
    let mut times = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        file.write_at(block, 0)?;
        let began = Instant::now();
        file.sync_all()?;
        times.push(began.elapsed().as_secs_f64() * 1e6);
    }
    times.sort_by(f64::total_cmp);
    Ok(times)
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

/// `measured`: random read and write IOPS, sequential read and write MiB/s, fsync p95.
fn assess(floor: &Floor, measured: [f64; 5]) -> Json {
    let [read_iops, write_iops, read_mbps, write_mbps, fsync_p95] = measured;
    let mut all_passed = true;
    let mut row = |value: f64, key, limit: Json, passed: bool| {
        all_passed &= passed;
        let passed = Json::Bool(passed);
        dict([
            ("measured", Json::Float(value)),
            (key, limit),
            ("passed", passed),
        ])
    };
    let mut iops = |value, min: i64| row(value, "required", Json::Int(min), value >= min as f64);
    let (read_4k, write_4k) = (
        iops(read_iops, floor.read_iops),
        iops(write_iops, floor.write_iops),
    );
    let mut mbps = |value, min| row(value, "required", Json::Float(min), value >= min);
    let (read_1m, write_1m) = (
        mbps(read_mbps, floor.read_mbps),
        mbps(write_mbps, floor.write_mbps),
    );
    let limit = floor.fsync_p95_us;
    let fsync = row(
        fsync_p95,
        "threshold_max",
        Json::Float(limit),
        fsync_p95 <= limit,
    );
    dict([
        ("profile", Json::Str(floor.name.into())),
        ("description", Json::Str(floor.description.into())),
        ("meets_ai_inference_floors", Json::Bool(all_passed)),
        (
            "evaluations",
            dict([
                ("iops_rand_read_4k", read_4k),
                ("iops_rand_write_4k", write_4k),
                ("mbps_seq_read_1m", read_1m),
                ("mbps_seq_write_1m", write_1m),
                ("fsync_latency_p95_us", fsync),
            ]),
        ),
    ])
}

static SCRATCH: OnceLock<CString> = OnceLock::new();

/// Remove the scratch file, then let the signal end the process as it would have.
extern "C" fn interrupted(signal: libc::c_int) {
    // SAFETY: unlink, signal and raise are async-signal-safe, and SCRATCH was set before this handler.
    unsafe {
        if let Some(path) = SCRATCH.get() {
            libc::unlink(path.as_ptr());
        }
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

fn remove_on_signal(path: &Path) -> Result<()> {
    if SCRATCH
        .set(CString::new(path.as_os_str().as_bytes())?)
        .is_ok()
    {
        let handler = interrupted as extern "C" fn(libc::c_int) as libc::sighandler_t;
        for signal in [libc::SIGINT, libc::SIGTERM] {
            // SAFETY: the handler is async-signal-safe; a signal ignored by our parent stays ignored.
            unsafe {
                if libc::signal(signal, handler) == libc::SIG_IGN {
                    libc::signal(signal, libc::SIG_IGN);
                }
            }
        }
    }
    Ok(())
}

/// `os.path.abspath`: `..` is resolved in the text, not through symlinks.
fn absolute(path: &Path) -> Result<PathBuf> {
    let mut out = PathBuf::from("/");
    for part in std::path::absolute(path)?.components() {
        match part {
            Component::Normal(name) => out.push(name),
            Component::ParentDir => _ = out.pop(),
            _ => {}
        }
    }
    Ok(out)
}

fn benchmark(dir: &Path, size_mb: i64, seconds: f64, syncs: usize, floor: &Floor) -> Outcome<Json> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // The file keeps its name: some filesystems skip the log on fsync of an unlinked file.
    let mut scratch = tempfile::Builder::new()
        .prefix("mios_bench_scratch_")
        .suffix(".dat")
        .tempfile_in(dir)?;
    remove_on_signal(scratch.path())?;
    let mut buffer = vec![0; MIB];
    File::open("/dev/urandom")?.read_exact(&mut buffer)?;
    for _ in 0..size_mb {
        scratch.write_all(&buffer)?;
    }
    let file = scratch.as_file();
    file.sync_all()?;

    let (read_iops, read_us) = random_4k(file, seconds, false, &mut buffer)?;
    let (write_iops, write_us) = random_4k(file, seconds, true, &mut buffer)?;
    let read_mbps = sequential_1m(file, seconds, false, &mut buffer)?;
    let write_mbps = sequential_1m(file, seconds, true, &mut buffer)?;
    let times = fsync_latencies(file, syncs, &buffer[..BLOCK])?;
    let mean = times.iter().sum::<f64>() / times.len().max(1) as f64;
    let at = |p| round(percentile(&times, p), 2);
    let measured = [read_iops, write_iops, read_mbps, write_mbps, at(95.0)];
    Ok(dict([
        (
            "target_dir",
            Json::Str(absolute(dir)?.to_string_lossy().into()),
        ),
        ("file_size_mb", Json::Int(size_mb)),
        ("duration_sec", Json::Float(seconds)),
        ("iops_rand_read_4k", Json::Float(read_iops)),
        ("latency_rand_read_4k_us", Json::Float(read_us)),
        ("iops_rand_write_4k", Json::Float(write_iops)),
        ("latency_rand_write_4k_us", Json::Float(write_us)),
        ("mbps_seq_read_1m", Json::Float(read_mbps)),
        ("mbps_seq_write_1m", Json::Float(write_mbps)),
        (
            "fsync_latency_us",
            dict([
                ("p50_us", Json::Float(at(50.0))),
                ("p90_us", Json::Float(at(90.0))),
                ("p95_us", Json::Float(at(95.0))),
                ("p99_us", Json::Float(at(99.0))),
                ("max_us", Json::Float(at(100.0))),
                ("mean_us", Json::Float(round(mean, 2))),
            ]),
        ),
        ("assessment", assess(floor, measured)),
    ]))
}

/// The report for a person, or None when a field is missing.
fn text(report: &Json) -> Option<String> {
    let number = |table: &Json, key: &str| match table.get(key) {
        Some(Json::Float(value)) => Some(*value),
        _ => None,
    };
    let top = |key| number(report, key);
    let (assessment, fsync) = (report.get("assessment")?, report.get("fsync_latency_us")?);
    let fsync = |key| number(fsync, key).map(float_repr);
    let passed = |table: &Json, key: &str| table.get(key) == Some(&Json::Bool(true));
    let status = if passed(assessment, "meets_ai_inference_floors") {
        "PASS (Meets Floor)"
    } else {
        "WARN (Below Floor)"
    };
    let bar = "=".repeat(80);
    let mut out = format!(
        "{bar}
 MiOS Storage Performance Benchmark Report: {}
 Profile: {} ({})
 Overall Floor Status: {status}
{bar}
  Random 4K Read:       {:>10.1} IOPS  (latency: {:.1} us)
  Random 4K Write:      {:>10.1} IOPS  (latency: {:.1} us)
  Sequential 1M Read:   {:>10.1} MB/s
  Sequential 1M Write:  {:>10.1} MB/s
  fsync Latency:        p50: {} us | p95: {} us | p99: {} us
{}
",
        report.get("target_dir")?.as_str()?,
        assessment.get("profile")?.as_str()?,
        assessment.get("description")?.as_str()?,
        top("iops_rand_read_4k")?,
        top("latency_rand_read_4k_us")?,
        top("iops_rand_write_4k")?,
        top("latency_rand_write_4k_us")?,
        top("mbps_seq_read_1m")?,
        top("mbps_seq_write_1m")?,
        fsync("p50_us")?,
        fsync("p95_us")?,
        fsync("p99_us")?,
        "-".repeat(80),
    );
    let Json::Dict(rows) = assessment.get("evaluations")? else {
        return None;
    };
    for (key, row) in rows {
        let mark = if passed(row, "passed") {
            "[OK]"
        } else {
            "[FAIL]"
        };
        let measured = row.get("measured")?.dumps(false, true);
        let limit = row.get("required").or_else(|| row.get("threshold_max"))?;
        let limit = limit.dumps(false, true);
        out += &format!("  {mark} {key:<25}: measured={measured} req={limit}\n");
    }
    Some(out + &bar)
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    // SAFETY: only sets a disposition. Past a file size limit a write then fails, so the scratch file is removed.
    unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_IGN) };
    let options = match parse(args) {
        Ok(Some(options)) => options,
        Ok(None) => {
            print!("{USAGE}{HELP}");
            return 0;
        }
        Err(problem) => {
            eprintln!("{USAGE}mios-bench-storage: error: {problem}");
            return 2;
        }
    };
    let dir = if !options.path.is_empty() {
        options.path.into()
    } else if Path::new("/var/tmp").exists() {
        "/var/tmp/mios/bench".into()
    } else {
        std::env::temp_dir()
    };
    let (size_mb, seconds, syncs) = if options.quick {
        (16, 0.5, 20)
    } else {
        (options.size_mb, options.seconds, 50)
    };
    let shown = benchmark(&dir, size_mb, seconds, syncs, options.floor).and_then(|report| {
        if options.json {
            Ok(report.pretty(2, false, true))
        } else {
            text(&report).ok_or_else(|| "incomplete report".into())
        }
    });
    // A failed write, such as to a full disk, is an error of this run rather than a panic.
    match shown.and_then(|shown| Ok(writeln!(std::io::stdout(), "{shown}")?)) {
        Ok(()) => 0,
        Err(problem) => {
            eprintln!("[mios-bench-storage] Benchmark error: {problem}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bench_storage_reads_arguments_and_reports_as_the_python_did() {
        for (data, p, expected) in [
            (&[42.5][..], 100.0, 42.5),
            (&[], 50.0, 0.0),
            (&[10.0, 20.0], 25.0, 12.5),
            (&[10.0, 20.0], 100.0, 20.0),
        ] {
            assert_eq!(percentile(data, p), expected, "{data:?} at {p}");
        }

        for (args, problem) in [
            (&["--profile", "zz"][..], "argument --profile: invalid choice: 'zz' (choose from 'edge_llm', 'heavy_gpu', 'cephfs_pool', 'standard')"),
            (&["x", "--bogus"], "unrecognized arguments: x --bogus"),
            (&["--duration", "y"], "argument --duration/--runtime: invalid float value: 'y'"),
            (&["--file-size", "--json"], "argument --file-size: expected one argument"),
            (&["--quick=1"], "argument --quick: ignored explicit argument '1'"),
            (&["--p", "x"], "ambiguous option: --p could match --path, --profile"),
        ] {
            let given: Vec<_> = args.iter().map(|arg| arg.to_string()).collect();
            assert_eq!(parse(&given).err().as_deref(), Some(problem), "{args:?}");
        }
        let args = ["--pro=edge_llm", "--d=0.05", "--file-size", "-1"].map(String::from);
        let options = parse(&args).unwrap().unwrap();
        assert_eq!(
            (options.floor.name, options.seconds, options.size_mb),
            ("edge_llm", 0.05, -1)
        );

        for (label, measured, falses) in [
            ("at floor", [3000.0, 1500.0, 250.0, 120.0, 20000.0], 0),
            ("read IOPS", [2999.0, 1500.0, 250.0, 120.0, 20000.0], 2),
            ("write IOPS", [3000.0, 1499.0, 250.0, 120.0, 20000.0], 2),
            ("read MB/s", [3000.0, 1500.0, 249.0, 120.0, 20000.0], 2),
            ("write MB/s", [3000.0, 1500.0, 250.0, 119.0, 20000.0], 2),
            ("fsync p95", [3000.0, 1500.0, 250.0, 120.0, 20001.0], 2),
        ] {
            let shown = assess(&FLOORS[0], measured);
            let passed = shown.get("meets_ai_inference_floors") == Some(&Json::Bool(true));
            // A miss shows false twice: on its own row and in the overall verdict.
            let count = shown.dumps(false, true).matches("false").count();
            assert_eq!((passed, count), (falses == 0, falses), "{label}");
        }

        let mut report = Json::parse(
            r#"{"target_dir": "/t", "iops_rand_read_4k": 540558.8, "latency_rand_read_4k_us": 1.21,
            "iops_rand_write_4k": 269430.73, "latency_rand_write_4k_us": 2.91,
            "mbps_seq_read_1m": 9728.25, "mbps_seq_write_1m": 13742.01,
            "fsync_latency_us": {"p50_us": 77.94, "p95_us": 35589.8, "p99_us": 51742.84}}"#,
        )
        .unwrap();
        let assessment = assess(
            &FLOORS[3],
            [540558.8, 269430.73, 9728.25, 13742.01, 35589.8],
        );
        if let Json::Dict(rows) = &mut report {
            rows.push(("assessment".into(), assessment));
        }
        let expected = "\
================================================================================
 MiOS Storage Performance Benchmark Report: /t
 Profile: standard (General NVMe / SATA SSD Workstation Storage Baseline)
 Overall Floor Status: WARN (Below Floor)
================================================================================
  Random 4K Read:         540558.8 IOPS  (latency: 1.2 us)
  Random 4K Write:        269430.7 IOPS  (latency: 2.9 us)
  Sequential 1M Read:       9728.2 MB/s
  Sequential 1M Write:     13742.0 MB/s
  fsync Latency:        p50: 77.94 us | p95: 35589.8 us | p99: 51742.84 us
--------------------------------------------------------------------------------
  [OK] iops_rand_read_4k        : measured=540558.8 req=5000
  [OK] iops_rand_write_4k       : measured=269430.73 req=2500
  [OK] mbps_seq_read_1m         : measured=9728.25 req=400.0
  [OK] mbps_seq_write_1m        : measured=13742.01 req=200.0
  [FAIL] fsync_latency_p95_us     : measured=35589.8 req=15000.0
================================================================================";
        assert_eq!(text(&report).unwrap(), expected);
    }

    #[test]
    fn bench_storage_measures_cleans_up_and_names_a_bad_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("new/../bench");
        let bench = dir.path().join("bench");
        std::fs::create_dir(&bench).unwrap();
        std::fs::write(bench.join("mine.dat"), "keep").unwrap();
        let report = benchmark(&target, 2, 0.02, 5, &FLOORS[0]).unwrap();
        for key in [
            "iops_rand_read_4k",
            "latency_rand_read_4k_us",
            "iops_rand_write_4k",
            "latency_rand_write_4k_us",
            "mbps_seq_read_1m",
            "mbps_seq_write_1m",
        ] {
            assert!(
                matches!(report.get(key), Some(Json::Float(v)) if *v > 0.0),
                "{key}"
            );
        }
        assert_eq!(report.get("file_size_mb"), Some(&Json::Int(2)));
        let fsync = report.get("fsync_latency_us").unwrap();
        let slower = ["p50_us", "p95_us", "p99_us", "max_us"].map(|key| match fsync.get(key) {
            Some(Json::Float(us)) => *us,
            other => panic!("{key}: {other:?}"),
        });
        assert!(slower[0] > 0.0 && slower.is_sorted(), "{slower:?}");
        let assessment = report.get("assessment").unwrap();
        assert_eq!(
            assessment.get("profile").unwrap().as_str(),
            Some("edge_llm")
        );
        assert!(assessment.get("meets_ai_inference_floors").is_some());
        assert_eq!(report.get("target_dir").unwrap().as_str(), bench.to_str());
        let left: Vec<_> = std::fs::read_dir(&bench).unwrap().collect();
        assert_eq!(left.len(), 1, "{left:?}");
        assert_eq!(std::fs::read(bench.join("mine.dat")).unwrap(), b"keep");

        let plain = dir.path().join("plain");
        std::fs::write(&plain, "").unwrap();
        let problem = benchmark(&plain, 1, 0.0, 1, &FLOORS[0]).unwrap_err();
        assert!(problem.to_string().contains("File exists"));
    }
}
