// AI-hint: Writes evicted knowledge rows to a compressed file before deleting them from the database.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/cold_evict.py, src/mios-rs/mios-agent-pipe/src/scheduler/evict.rs, src/mios-rs/mios-agent-pipe/src/memory/knowledge.rs
use crate::{
    app::App,
    kernel::config::{env_set, toml_section},
    memory::pg,
    py,
    scheduler::evict,
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};
use tempfile::TempPath;

/// Carries out a plan from `evict::plan_sweep`. Returns `{"exported": count, "dest": path}`, 0 and "" when nothing
/// was removed; on an error no row has been deleted unless the delete itself failed.
pub fn cold_sweep<'a>(
    app: &'a Arc<App>,
    plan: &'a Value,
    table: &'a str,
    dest_dir: &'a str,
    zstd_level: i64,
) -> BoxFuture<'a, Result<Value, String>> {
    Box::pin(sweep(
        app,
        plan,
        table,
        dest_dir,
        zstd_level,
        move |sql, params| {
            Box::pin(async move { pg::execute(app, &sql, &params).await })
                as BoxFuture<'a, Option<Vec<Value>>>
        },
    ))
}

/// `cold_sweep` with its database: `run` takes a statement and its parameters.
async fn sweep<'a>(
    app: &'a App,
    plan: &'a Value,
    table: &'a str,
    dest_dir: &'a str,
    zstd_level: i64,
    run: impl Fn(String, Value) -> BoxFuture<'a, Option<Vec<Value>>> + Send + Sync,
) -> Result<Value, String> {
    let knowledge = toml_section(app, "knowledge");
    let limit = |env: &str, key: &str, default: i64| match env_set(app, env)
        .map(Value::from)
        .or_else(|| knowledge.get(key).filter(|v| py::truthy(v)).cloned())
    {
        Some(set) => py::int(&set).ok_or_else(|| format!("[knowledge].{key} is not a number")),
        None => Ok(default),
    };
    let min_access = limit("MIOS_KNOWLEDGE_EVICT_MIN_ACCESS", "evict_min_access", 1)?;
    let ttl_days = limit("MIOS_KNOWLEDGE_EVICT_TTL_DAYS", "evict_ttl_days", 90)?;

    let mut ids = Vec::new();
    for (key, over_cap) in [("ttl_delete", false), ("cap_delete", true)] {
        let count = py::int(&plan[key]).unwrap_or(0);
        if count > 0 {
            let condition = evict::evict_where(!over_cap);
            let sql = evict::select_ids_sql(table, &condition, &evict::order_by(over_cap));
            let params = evict::evict_params(min_access, ttl_days, count);
            ids.extend(evict::parse_ids(
                &run(sql, params).await.unwrap_or_default(),
            ));
        }
    }
    let nothing = json!({"exported": 0, "dest": ""});
    if ids.is_empty() {
        return Ok(nothing);
    }
    if !(1..=22).contains(&zstd_level) {
        return Err("zstd compression level must be an integer from 1 to 22".into());
    }
    let sql = format!("SELECT row_to_json(t) FROM {table} t WHERE id = ANY(%(ids)s)");
    let rows = run(sql, json!({"ids": ids})).await.unwrap_or_default();
    if rows.is_empty() {
        return Ok(nothing);
    }
    let archive = archive(app, &rows, dest_dir, zstd_level).await?;
    let exported = ids.len();
    run(evict::delete_ids_sql(table), json!({"ids": ids})).await;
    Ok(json!({"exported": exported, "dest": archive.to_string_lossy()}))
}

/// Write `rows`, one JSON text per line, to `<dest_dir>/<year>/<month-day>/<random>.jsonl.zst`. Nothing stays behind
/// when that fails or is cancelled.
async fn archive(app: &App, rows: &[Value], dest_dir: &str, level: i64) -> Result<PathBuf, String> {
    let day = chrono::Utc::now().format("%Y/%m-%d").to_string();
    let folder = Path::new(dest_dir).join(day);
    let failed = |e: std::io::Error| format!("cannot write the cold archive: {e}");
    tokio::fs::create_dir_all(&folder).await.map_err(failed)?;
    let name = py::uuid_hex();
    let plain =
        TempPath::try_from_path(folder.join(format!("{name}.jsonl.tmp"))).map_err(failed)?;
    let packed =
        TempPath::try_from_path(folder.join(format!("{name}.jsonl.zst"))).map_err(failed)?;

    let mut text = String::new();
    for row in rows {
        text += &match row {
            Value::Object(fields) => py::dumps(fields.get("row_to_json").unwrap_or(row)),
            other => py::str(other),
        };
        text.push('\n');
    }
    tokio::fs::write(&plain, text).await.map_err(failed)?;

    let zstd =
        find_zstd(app).ok_or("zstd binary not found on system PATH; cannot compress cold tier")?;
    let done = tokio::process::Command::new(zstd)
        .args((level > 19).then_some("--ultra"))
        .arg(format!("-{level}"))
        .arg("-o")
        .args([&packed, &plain])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("cannot run zstd: {e}"))?;
    if !done.status.success() {
        return Err(format!("zstd failed: {}", done.status));
    }
    packed.keep().map_err(|e| failed(e.error))
}

fn find_zstd(app: &App) -> Option<PathBuf> {
    std::env::split_paths(app.env().get("PATH")?)
        .map(|folder| folder.join("zstd"))
        .find(|file| {
            file.metadata()
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Runs a sweep against rows 1 and 2 with this shell script as zstd. Returns the result, the statements it ran
    /// and the files it left. `real` is the zstd that unpacks the archive; without one it holds plain text.
    async fn swept(
        script: Option<&str>,
        plan: Value,
        level: i64,
        real: Option<&Path>,
    ) -> (Result<Value, String>, Vec<(String, Value)>, Vec<PathBuf>) {
        let home = tempfile::tempdir().unwrap();
        let (bin, dest) = (home.path().join("bin"), home.path().join("cold"));
        std::fs::create_dir(&bin).unwrap();
        if let Some(script) = script {
            // Written by a child: a file this process has open for writing cannot be run by another thread's fork.
            let made = std::process::Command::new("sh")
                .args([
                    "-c",
                    r#"printf '#!/bin/sh\n%s\n' "$1" >"$2" && chmod 755 "$2""#,
                    "sh",
                ])
                .arg(script)
                .arg(bin.join("zstd"))
                .status();
            assert!(made.unwrap().success());
        }
        let app = App::for_test(
            "[knowledge]\nevict_min_access = 3\nevict_ttl_days = 0",
            &[("PATH", bin.to_str().unwrap())],
        );
        let ran = Mutex::new(Vec::new());
        let ran = &ran;
        let result = sweep(
            &app,
            &plan,
            "knowledge",
            dest.to_str().unwrap(),
            level,
            |sql, params| {
                let rows = if sql.starts_with("SELECT id") {
                    json!([{"id": 1}, {"id": 2}])
                } else if sql.starts_with("SELECT row") {
                    json!([{"row_to_json": {"id": 1, "q": "\u{e9}"}}, {"row_to_json": {"id": 2}}])
                } else {
                    json!([])
                };
                ran.lock().unwrap().push((sql, params));
                Box::pin(async move { rows.as_array().cloned() })
            },
        )
        .await;
        let mut left = Vec::new();
        let mut folders = vec![dest];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).into_iter().flatten() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    if path.extension().unwrap() == "zst" {
                        let text = match real {
                            Some(zstd) => {
                                let unpack = std::process::Command::new(zstd)
                                    .arg("-dc")
                                    .arg(&path)
                                    .output();
                                unpack.unwrap().stdout
                            }
                            None => std::fs::read(&path).unwrap(),
                        };
                        assert_eq!(
                            String::from_utf8(text).unwrap(),
                            "{\"id\": 1, \"q\": \"\\u00e9\"}\n{\"id\": 2}\n"
                        );
                    }
                    left.push(path);
                }
            }
        }
        let ran = ran.lock().unwrap().clone();
        (result, ran, left)
    }

    #[tokio::test]
    async fn rows_are_deleted_only_once_their_archive_exists() {
        let plan =
            |ttl: i64, cap: i64| json!({"overflow": 0, "ttl_delete": ttl, "cap_delete": cap});
        // The arguments are the level, -o, the archive and the rows.
        let copy = |flags: &str, rows: u8, archive: u8| {
            format!(
                r#"[ "$1 $2" = "{flags}" ] && while IFS= read -r l; do printf '%s\n' "$l"; done <"${rows}" >"${archive}""#
            )
        };
        let (low, ultra) = (copy("-3 -o", 4, 3), copy("--ultra -20", 5, 4));
        let real = std::env::var_os("PATH")
            .and_then(|path| std::env::split_paths(&path).find(|dir| dir.join("zstd").is_file()))
            .map(|dir| dir.join("zstd"));
        let run = real
            .as_ref()
            .map(|zstd| format!(r#"exec "{}" "$@""#, zstd.display()));
        let mut done = vec![
            ("expired rows", &low, plan(2, 0), 3, None, &[2][..]),
            ("rows over the cap", &low, plan(0, 2), 3, None, &[2]),
            ("the highest levels", &ultra, plan(1, 1), 20, None, &[1, 1]),
        ];
        // Where zstd is installed, its own archive must hold the same rows.
        for level in [3, 20] {
            let run = run.as_ref().map(|run| {
                (
                    "zstd itself",
                    run,
                    plan(2, 0),
                    level,
                    real.as_deref(),
                    &[2][..],
                )
            });
            done.extend(run);
        }
        for (label, script, plan, level, real, limits) in done {
            let (result, ran, left) = swept(Some(script), plan, level, real).await;
            assert_eq!(left.len(), 1, "{label}: {result:?}");
            let dest = left[0].to_str().unwrap();
            assert!(dest.ends_with(".jsonl.zst"), "{label}: {dest}");
            // Each of the plan's two parts finds rows 1 and 2.
            let ids = [1, 2].repeat(limits.len());
            let expected = json!({"exported": ids.len(), "dest": dest});
            assert_eq!(result, Ok(expected), "{label}");
            assert_eq!(ran.len(), limits.len() + 2, "{label}");
            for ((sql, params), limit) in ran.iter().zip(limits) {
                assert!(
                    sql.starts_with("SELECT id FROM knowledge"),
                    "{label}: {sql}"
                );
                let expected = json!({"min_access": 3, "ttl_days": 90, "limit": limit});
                assert_eq!(*params, expected, "{label}");
            }
            let delete = "DELETE FROM knowledge WHERE id = ANY(%(ids)s)".to_owned();
            assert_eq!(ran[ran.len() - 1], (delete, json!({"ids": ids})), "{label}");
        }

        for (label, script, level) in [
            ("zstd fails half-way", Some(r#"echo part >"$3"; exit 1"#), 3),
            ("no zstd", None, 3),
            ("level too low", Some("exit 0"), 0),
            ("level too high", Some("exit 0"), 23),
        ] {
            let (result, ran, left) = swept(script, plan(0, 2), level, None).await;
            assert!(result.is_err(), "{label}: {result:?}");
            let read_only = ran.iter().all(|(sql, _)| sql.starts_with("SELECT"));
            assert!(read_only, "{label}: {ran:?}");
            assert!(left.is_empty(), "{label}: {left:?}");
        }

        let (result, ran, _) = swept(None, plan(0, 0), 3, None).await;
        let nothing = json!({"exported": 0, "dest": ""});
        assert_eq!((result, ran), (Ok(nothing), vec![]), "nothing to remove");
    }
}
