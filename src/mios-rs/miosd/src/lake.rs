// AI-hint: Native LAKE federated recall client and bounded shard scheduler for Spice.ai's local SQL API.
// AI-related: src/mios-rs/miosd/src/main.rs, usr/share/doc/mios/manual/ch12-unified-memory-and-pgvector-schema.md

use clap::Subcommand;
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::Read;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinSet;

const VECTOR_DIMENSIONS: usize = 768;
const MAX_SHARDS: usize = 16;
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Subcommand, Debug)]
pub enum Action {
    /// Query pgvector knowledge datasets through the local Spice SQL runtime.
    Recall {
        /// Local Spice runtime base URL.
        #[arg(long, default_value = "http://127.0.0.1:8090")]
        endpoint: String,
        /// Spice dataset name for each pgvector shard. Supply at least two.
        #[arg(long = "dataset", required = true, num_args = 2..=MAX_SHARDS)]
        datasets: Vec<String>,
        /// Number of globally ranked rows to return.
        #[arg(long, default_value_t = 3)]
        limit: usize,
        /// Run shards concurrently, or sequentially for a same-workload baseline.
        #[arg(
            long,
            value_parser = ["parallel", "sequential", "compare"],
            default_value = "parallel"
        )]
        mode: String,
        /// Per-shard SQL deadline, in milliseconds.
        #[arg(long, default_value_t = 200)]
        timeout_ms: u64,
    },
}

#[derive(Clone, Deserialize)]
struct RecallRequest {
    vector: Vec<f64>,
    owner_user: Option<String>,
    emb_version: Option<String>,
}

#[derive(Clone)]
struct Endpoint {
    host: String,
    port: u16,
}

struct ShardResult {
    elapsed_ms: u128,
    rows: Vec<Value>,
}

pub async fn run(action: &Action) -> Result<(), String> {
    match action {
        Action::Recall {
            endpoint,
            datasets,
            limit,
            mode,
            timeout_ms,
        } => {
            if !(1..=100).contains(limit) {
                return Err("LAKE recall limit must be between 1 and 100".into());
            }
            if !(1..=60_000).contains(timeout_ms) {
                return Err(
                    "LAKE per-shard timeout must be between 1 and 60000 milliseconds".into(),
                );
            }
            let request = read_request()?;
            let result = if mode == "compare" {
                let sequential = recall(
                    endpoint,
                    datasets,
                    *limit,
                    "sequential",
                    *timeout_ms,
                    request.clone(),
                )
                .await?;
                let parallel =
                    recall(endpoint, datasets, *limit, "parallel", *timeout_ms, request).await?;
                let sequential_ms = sequential["scheduler"]["elapsed_ms"]
                    .as_u64()
                    .ok_or("sequential LAKE timing is missing")?;
                let parallel_ms = parallel["scheduler"]["elapsed_ms"]
                    .as_u64()
                    .ok_or("parallel LAKE timing is missing")?;
                let speedup = sequential_ms as f64 / parallel_ms.max(1) as f64;
                json!({
                    "rows": parallel["rows"].clone(),
                    "benchmark": {
                        "shards": datasets.len(),
                        "sequential_elapsed_ms": sequential_ms,
                        "parallel_elapsed_ms": parallel_ms,
                        "throughput_speedup": speedup,
                        "under_200ms": parallel_ms < 200,
                        "over_2x": speedup > 2.0,
                    }
                })
            } else {
                recall(endpoint, datasets, *limit, mode, *timeout_ms, request).await?
            };
            println!(
                "{}",
                serde_json::to_string(&result).map_err(|e| e.to_string())?
            );
            Ok(())
        }
    }
}

fn read_request() -> Result<RecallRequest, String> {
    let mut input = String::new();
    std::io::stdin()
        .take((64 * 1024) as u64)
        .read_to_string(&mut input)
        .map_err(|e| format!("cannot read recall request: {e}"))?;
    let request: RecallRequest =
        serde_json::from_str(&input).map_err(|e| format!("invalid recall request JSON: {e}"))?;
    if request.vector.len() != VECTOR_DIMENSIONS
        || request.vector.iter().any(|value| !value.is_finite())
    {
        return Err(format!(
            "query vector must contain exactly {VECTOR_DIMENSIONS} finite values"
        ));
    }
    for (name, value) in [
        ("owner_user", request.owner_user.as_deref()),
        ("emb_version", request.emb_version.as_deref()),
    ] {
        if value.is_some_and(|text| text.is_empty() || text.len() > 256 || text.contains('\0')) {
            return Err(format!("invalid {name} in recall request"));
        }
    }
    Ok(request)
}

fn parse_endpoint(value: &str) -> Result<Endpoint, String> {
    let authority = value
        .strip_prefix("http://")
        .ok_or("Spice endpoint must use local http:// transport")?;
    if authority.contains('/')
        || authority.contains('@')
        || authority.contains('?')
        || authority.contains('#')
    {
        return Err(
            "Spice endpoint must be a bare loopback URL without credentials or path".into(),
        );
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => {
            let port = port
                .parse::<u16>()
                .map_err(|_| "Spice endpoint port is invalid")?;
            (host, port)
        }
        None => (authority, 8090),
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if !matches!(host, "localhost" | "127.0.0.1" | "::1") || port == 0 {
        return Err("Spice endpoint must resolve to localhost, 127.0.0.1, or ::1".into());
    }
    Ok(Endpoint {
        host: host.to_string(),
        port,
    })
}

fn validate_datasets(datasets: &[String]) -> Result<(), String> {
    if !(2..=MAX_SHARDS).contains(&datasets.len()) {
        return Err(format!(
            "LAKE recall requires between 2 and {MAX_SHARDS} datasets"
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for dataset in datasets {
        let valid = !dataset.is_empty()
            && dataset.len() <= 63
            && dataset.as_bytes()[0].is_ascii_lowercase()
            && dataset
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
        if !valid {
            return Err(format!("invalid Spice dataset name: {dataset:?}"));
        }
        if !seen.insert(dataset) {
            return Err(format!("duplicate Spice dataset: {dataset}"));
        }
    }
    Ok(())
}

fn sql_literal(value: &str) -> String {
    value.replace('\'', "''")
}

fn recall_sql(dataset: &str, request: &RecallRequest, limit: usize) -> String {
    let vector = format!(
        "[{}]",
        request
            .vector
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",")
    );
    let mut filters = vec!["emb IS NOT NULL".to_string()];
    if let Some(owner) = request.owner_user.as_deref() {
        let owner = sql_literal(owner);
        filters.push(format!("(owner_user = '{owner}' OR owner_user IS NULL)"));
    }
    if let Some(version) = request.emb_version.as_deref() {
        let version = sql_literal(version);
        filters.push(format!(
            "(emb_version = '{version}' OR emb_version IS NULL)"
        ));
    }
    format!(
        "SELECT id, q, answer, tier, satisfied, access_count, ts, last_access, \
         1.0 - (emb <=> '{vector}'::vector) AS score \
         FROM {dataset} WHERE {} ORDER BY emb <=> '{vector}'::vector LIMIT {limit}",
        filters.join(" AND ")
    )
}

async fn query_shard(
    endpoint: &Endpoint,
    dataset: String,
    request: &RecallRequest,
    limit: usize,
    timeout_ms: u64,
) -> Result<ShardResult, String> {
    let sql = recall_sql(&dataset, request, limit);
    let body = serde_json::to_vec(&json!({ "sql": sql }))
        .map_err(|e| format!("cannot encode Spice SQL request: {e}"))?;
    let started = Instant::now();
    let response =
        tokio::time::timeout(Duration::from_millis(timeout_ms), post_sql(endpoint, &body))
            .await
            .map_err(|_| format!("Spice query timed out for dataset {dataset}"))??;
    let rows = response
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("Spice response for {dataset} has no data array"))?
        .iter()
        .cloned()
        .map(|mut row| {
            if let Some(object) = row.as_object_mut() {
                object.insert("lake_shard".into(), Value::String(dataset.clone()));
            }
            row
        })
        .collect();
    Ok(ShardResult {
        elapsed_ms: started.elapsed().as_millis(),
        rows,
    })
}

async fn post_sql(endpoint: &Endpoint, body: &[u8]) -> Result<Value, String> {
    let address = if endpoint.host.contains(':') {
        format!("[{}]:{}", endpoint.host, endpoint.port)
    } else {
        format!("{}:{}", endpoint.host, endpoint.port)
    };
    let mut stream = TcpStream::connect(&address)
        .await
        .map_err(|e| format!("cannot connect to local Spice runtime: {e}"))?;
    let host_header = if endpoint.host.contains(':') {
        format!("[{}]:{}", endpoint.host, endpoint.port)
    } else {
        address
    };
    let request = format!(
        "POST /v1/sql HTTP/1.1\r\nHost: {host_header}\r\nContent-Type: application/json\r\nAccept: application/vnd.spiceai.sql.v1+json\r\nAccept-Encoding: identity\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|e| format!("cannot write Spice request headers: {e}"))?;
    stream
        .write_all(body)
        .await
        .map_err(|e| format!("cannot write Spice SQL request: {e}"))?;

    let mut response = Vec::new();
    let mut bounded = stream.take((MAX_RESPONSE_BYTES + 1) as u64);
    bounded
        .read_to_end(&mut response)
        .await
        .map_err(|e| format!("cannot read Spice SQL response: {e}"))?;
    if response.len() > MAX_RESPONSE_BYTES {
        return Err("Spice SQL response exceeds the 16 MiB client limit".into());
    }
    parse_http_json(&response)
}

fn parse_http_json(response: &[u8]) -> Result<Value, String> {
    let header_end = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or("Spice returned a malformed HTTP response")?;
    let headers = std::str::from_utf8(&response[..header_end])
        .map_err(|_| "Spice returned non-text HTTP headers")?;
    let status = headers
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or("Spice returned an invalid HTTP status line")?;
    let mut chunked = false;
    let mut content_length = None;
    for line in headers.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("transfer-encoding") {
                chunked = value.to_ascii_lowercase().contains("chunked");
            } else if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse::<usize>().ok();
            }
        }
    }
    let body = &response[header_end + 4..];
    let body = if chunked {
        decode_chunked(body)?
    } else if let Some(length) = content_length {
        if body.len() < length {
            return Err("Spice closed the response before its declared content length".into());
        }
        body[..length].to_vec()
    } else {
        body.to_vec()
    };
    if !(200..300).contains(&status) {
        let detail = String::from_utf8_lossy(&body);
        return Err(format!(
            "Spice SQL returned HTTP {status}: {}",
            detail.chars().take(256).collect::<String>()
        ));
    }
    serde_json::from_slice(&body).map_err(|e| format!("Spice returned invalid SQL JSON: {e}"))
}

fn decode_chunked(mut body: &[u8]) -> Result<Vec<u8>, String> {
    let mut decoded = Vec::new();
    loop {
        let line_end = body
            .windows(2)
            .position(|window| window == b"\r\n")
            .ok_or("Spice returned malformed chunked SQL data")?;
        let size_text = std::str::from_utf8(&body[..line_end])
            .map_err(|_| "Spice returned a non-text chunk header")?
            .split(';')
            .next()
            .ok_or("Spice returned an empty chunk header")?;
        let size = usize::from_str_radix(size_text.trim(), 16)
            .map_err(|_| "Spice returned an invalid chunk length")?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Ok(decoded);
        }
        if body.len() < size + 2 || &body[size..size + 2] != b"\r\n" {
            return Err("Spice returned a truncated SQL chunk".into());
        }
        decoded.extend_from_slice(&body[..size]);
        if decoded.len() > MAX_RESPONSE_BYTES {
            return Err("Spice SQL response exceeds the 16 MiB client limit".into());
        }
        body = &body[size + 2..];
    }
}

async fn recall(
    endpoint_url: &str,
    datasets: &[String],
    limit: usize,
    mode: &str,
    timeout_ms: u64,
    request: RecallRequest,
) -> Result<Value, String> {
    validate_datasets(datasets)?;
    let endpoint = parse_endpoint(endpoint_url)?;
    let started = Instant::now();
    let mut results = Vec::with_capacity(datasets.len());
    if mode == "parallel" {
        let mut tasks = JoinSet::new();
        for dataset in datasets {
            let dataset = dataset.clone();
            let request_copy = request.clone();
            let endpoint_copy = endpoint.clone();
            tasks.spawn(async move {
                query_shard(&endpoint_copy, dataset, &request_copy, limit, timeout_ms).await
            });
        }
        while let Some(result) = tasks.join_next().await {
            results.push(result.map_err(|e| format!("LAKE shard task failed: {e}"))??);
        }
    } else {
        for dataset in datasets {
            results
                .push(query_shard(&endpoint, dataset.clone(), &request, limit, timeout_ms).await?);
        }
    }
    let elapsed_ms = started.elapsed().as_millis();
    let shard_service_ms: u128 = results.iter().map(|result| result.elapsed_ms).sum();
    let mut rows: Vec<Value> = results
        .iter_mut()
        .flat_map(|result| std::mem::take(&mut result.rows))
        .collect();
    rows.sort_by(|left, right| {
        score(right).total_cmp(&score(left)).then_with(|| {
            left.get("lake_shard")
                .and_then(Value::as_str)
                .cmp(&right.get("lake_shard").and_then(Value::as_str))
        })
    });
    rows.truncate(limit);
    let elapsed_seconds = (elapsed_ms as f64 / 1000.0).max(0.001);
    Ok(json!({
        "rows": rows,
        "scheduler": {
            "mode": mode,
            "shards": datasets.len(),
            "completed_shards": results.len(),
            "elapsed_ms": elapsed_ms,
            "shard_service_ms": shard_service_ms,
            "shard_queries_per_second": datasets.len() as f64 / elapsed_seconds,
            "overlap_factor": if mode == "parallel" && elapsed_ms > 0 {
                shard_service_ms as f64 / elapsed_ms as f64
            } else { 1.0 },
        }
    }))
}

fn score(row: &Value) -> f64 {
    row.get("score")
        .and_then(Value::as_f64)
        .or_else(|| {
            row.get("score")
                .and_then(Value::as_str)
                .and_then(|value| value.parse().ok())
        })
        .unwrap_or(f64::NEG_INFINITY)
}
