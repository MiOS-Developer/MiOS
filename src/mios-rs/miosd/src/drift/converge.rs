// AI-hint: Convergence and cross-subsystem consistency checks for miosd drift runner.
// AI-related: usr/share/mios/mios.toml, tools/native/mios-gen/src/pod_quadlets.rs, src/mios-rs/mios-agent-pipe/src/routing/router.rs, src/mios-rs/mios-gate/src/port/data_safety.rs

use super::audit::{self, Audit};
use super::{Check, DriftCtx, Verdict};

pub struct ConvergeSSOTCheck;
impl Check for ConvergeSSOTCheck {
    fn id(&self) -> &'static str {
        "check_converge_ssot"
    }
    fn describe(&self) -> &'static str {
        "Assert system convergence scripts agree with SSOT model"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(converge(ctx))
    }
}

pub struct GuacamoleConsistencyCheck;
impl Check for GuacamoleConsistencyCheck {
    fn id(&self) -> &'static str {
        "check_guacamole_consistency"
    }
    fn describe(&self) -> &'static str {
        "Assert guacamole configuration matches SSOT"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::native(ctx, "mios-gen", &["render-desktop", "--check"])
    }
}

pub struct RouterParityCheck;
impl Check for RouterParityCheck {
    fn id(&self) -> &'static str {
        "check_router_parity"
    }
    fn describe(&self) -> &'static str {
        "Assert agent-pipe routes every plan of its corpus as the row says, and names no intent without a row"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        // The router the server runs; then the intents its source names.
        let parity = ["run", "mios-router-parity"];
        match audit::native(ctx, "mios-agent-relay", &parity) {
            Verdict::Pass(_) => audit::native(ctx, "mios-gate", &["router-intent-coverage"]),
            failed => failed,
        }
    }
}

const SSOT: &str = "usr/share/mios/mios.toml";
// The selector the ONE heavy lane's engine overlay names (mios-gen pod_quadlets).
const HEAVY_ENGINE: &str = "ai.heavy_engine";

/// 1-based line of `key =` inside `[section]` (else the header) for path:line diagnostics.
fn ssot_line(text: &str, section: &str, key: &str) -> usize {
    let (mut active, mut header) = (false, 0);
    for (index, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            active = line.trim_matches(|c| c == '[' || c == ']').trim() == section;
            if active && header == 0 {
                header = index + 1;
            }
        } else if active
            && line
                .strip_prefix(key)
                .is_some_and(|rest| rest.trim_start().starts_with('='))
        {
            return index + 1;
        }
    }
    header.max(1)
}

fn field<'a>(
    doc: &'a toml::Value,
    text: &str,
    section: &str,
    key: &str,
) -> Result<(&'a toml::Value, String), String> {
    let at = format!("{SSOT}:{}", ssot_line(text, section, key));
    let value = audit::at(doc, &format!("{section}.{key}"))
        .map_err(|e| format!("{at}: {e}; declare it"))?;
    Ok((value, at))
}

// Every value used to come from ${MIOS_CONV_*:-literal}, which nothing exports, so the
// legacy check graded its own drifted defaults. Read the SSOT only; a missing key fails.
fn converge(ctx: &DriftCtx) -> Audit {
    let text = audit::read(&ctx.root, SSOT)?;
    let doc: toml::Value = text.parse().map_err(|e| format!("{SSOT}: {e}"))?;
    let mut errors = Vec::new();
    let (engine, engine_at) = field(&doc, &text, "ai", "heavy_engine")?;
    let engine = engine
        .as_str()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .ok_or_else(|| {
            format!("{engine_at}: [ai].heavy_engine must name the heavy lane's engine")
        })?;
    let lanes = heavy_engine_lanes(&doc, engine, &engine_at, &mut errors);
    let (lora, lora_at) = field(&doc, &text, "converge.inference", "vllm_allow_runtime_lora")?;
    let lora = lora.as_bool().ok_or_else(|| {
        format!("{lora_at}: [converge.inference].vllm_allow_runtime_lora must be a boolean")
    })?;
    if lora && engine != "vllm" {
        errors.push(format!("{lora_at}: [converge.inference].vllm_allow_runtime_lora = true, but runtime LoRA is a vLLM feature and [ai].heavy_engine = {engine:?} ({engine_at}); select \"vllm\" or turn runtime LoRA off"));
    }
    let (dir, at) = field(&doc, &text, "converge.memory", "cold_storage_dir")?;
    let dir = dir
        .as_str()
        .ok_or_else(|| format!("{at}: [converge.memory].cold_storage_dir must be a path string"))?;
    if dir.contains("/tenants/") {
        errors.push(format!("{at}: [converge.memory].cold_storage_dir {dir:?} sits inside a CephFS tenants mount; keep cold archives outside /tenants/"));
    }
    let (days, at) = field(&doc, &text, "converge.memory", "cold_retention_days")?;
    if !days.as_integer().is_some_and(|d| d >= 1) {
        errors.push(format!(
            "{at}: [converge.memory].cold_retention_days must be an integer >= 1, got {days}"
        ));
    }
    let (level, at) = field(&doc, &text, "converge.memory", "cold_zstd_level")?;
    if !level.as_integer().is_some_and(|l| (1..=19).contains(&l)) {
        errors.push(format!(
            "{at}: [converge.memory].cold_zstd_level must be an integer 1..19, got {level}"
        ));
    }
    let (vec, vec_at) = field(&doc, &text, "converge.memory", "sqlite_vec_enable")?;
    let vec = vec.as_bool().ok_or_else(|| {
        format!("{vec_at}: [converge.memory].sqlite_vec_enable must be a boolean")
    })?;
    let mut subjects = 6 + lanes;
    if vec {
        subjects += sqlite_vec_installed(ctx, &doc, &vec_at, &mut errors)?;
    }
    audit::finish(
        subjects,
        errors,
        "[converge] SSOT bounds and the tree surfaces they govern",
    )
}

/// The heavy lane is ONE unit whose engine is an overlay of its spec, selected by
/// [ai].heavy_engine. The selector must name an overlay of every spec that reads it,
/// and at least one spec must read it, or the key selects nothing. Returns the
/// number of specs examined.
fn heavy_engine_lanes(
    doc: &toml::Value,
    engine: &str,
    engine_at: &str,
    errors: &mut Vec<String>,
) -> usize {
    let mut lanes = 0;
    for kind in ["containers", "images"] {
        for (name, spec) in doc
            .get(kind)
            .and_then(toml::Value::as_table)
            .into_iter()
            .flatten()
        {
            let Some(engines) = spec.get("engine").and_then(toml::Value::as_table) else {
                continue;
            };
            if engines.get("select").and_then(toml::Value::as_str) != Some(HEAVY_ENGINE) {
                continue;
            }
            lanes += 1;
            if !engines.get(engine).is_some_and(toml::Value::is_table) {
                let section = format!("{kind}.{name}.engine");
                let mut declared: Vec<&str> = engines
                    .iter()
                    .filter(|(_, overlay)| overlay.is_table())
                    .map(|(key, _)| key.as_str())
                    .collect();
                declared.sort_unstable();
                errors.push(format!("{engine_at}: [ai].heavy_engine = {engine:?} names no overlay of [{section}] (declared: {}); select one of those or declare [{section}.{engine}]", declared.join(", ")));
            }
        }
    }
    if lanes == 0 {
        errors.push(format!("{engine_at}: [ai].heavy_engine selects nothing: no [containers.*.engine] or [images.*.engine] table has select = \"{HEAVY_ENGINE}\""));
    }
    lanes
}

/// PEP 503-normalised project name a requirements.txt line declares, if any.
fn requirement(line: &str) -> Option<String> {
    let line = line.split('#').next()?.trim();
    if line.starts_with('-') {
        return None;
    }
    let name: String = line
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    let mut out = String::new();
    for c in name.to_ascii_lowercase().chars() {
        if !matches!(c, '-' | '_' | '.') {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    (!out.is_empty()).then_some(out)
}

/// The legacy check imported sqlite_vec on the HOST running the gate, which says nothing
/// about the image. The tree property: a package set the image installs declares it --
/// a requirements file phase 72 pip-installs (automation/72-hermes-agent.sh reads exactly
/// [packages.ai].python_requirements) or the Fedora RPM in an enabled [packages.*].pkgs.
fn sqlite_vec_installed(
    ctx: &DriftCtx,
    doc: &toml::Value,
    at: &str,
    errors: &mut Vec<String>,
) -> Result<usize, String> {
    let (mut examined, mut found) = (0, false);
    for file in audit::strings(doc, "packages.ai.python_requirements")? {
        examined += 1;
        found |= audit::read(&ctx.root, file.trim_start_matches('/'))?
            .lines()
            .any(|line| requirement(line).as_deref() == Some("sqlite-vec"));
    }
    let packages = audit::at(doc, "packages")?
        .as_table()
        .ok_or("SSOT packages must be a table")?;
    for section in packages.values().filter_map(toml::Value::as_table) {
        if section.get("enable").and_then(toml::Value::as_bool) == Some(false) {
            continue;
        }
        examined += 1;
        found |= section
            .get("pkgs")
            .and_then(toml::Value::as_array)
            .is_some_and(|pkgs| {
                pkgs.iter()
                    .any(|p| p.as_str() == Some("python3-sqlite-vec"))
            });
    }
    if !found {
        errors.push(format!("{at}: [converge.memory].sqlite_vec_enable = true but no package set the image installs declares sqlite_vec; add sqlite-vec to a [packages.ai].python_requirements file or python3-sqlite-vec to an enabled [packages.*].pkgs"));
    }
    Ok(examined)
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::laws::table::{run, Edit::*};
    use super::*;

    const REQUIREMENTS: &str = "usr/lib/mios/agent-pipe/requirements.txt";
    const LANE: &str = "[containers.mios-llm-heavy.engine]\nselect = \"ai.heavy_engine\"\n[containers.mios-llm-heavy.engine.vllm.Container]\nImage = \"v\"\n[containers.mios-llm-heavy.engine.sglang.Container]\nImage = \"s\"\n";

    #[test]
    fn every_convergence_check_names_each_plant() {
        let ssot = format!("[ai]\nheavy_engine = \"vllm\"\n[converge.inference]\nvllm_allow_runtime_lora = false\n[converge.memory]\nsqlite_vec_enable = false\ncold_storage_dir = \"/var/lib/mios/history/\"\ncold_retention_days = 90\ncold_zstd_level = 10\n{LANE}[packages.ai]\npython_requirements = [\"{REQUIREMENTS}\"]\npkgs = [\"python3\"]\n[packages.bloat]\nenable = false\npkgs = [\"python3-sqlite-vec\"]\n");
        let converge = [
            Put(SSOT, &ssot),
            Put(REQUIREMENTS, "# sqlite-vec\nfastapi\nsqlite-vecx\n"),
        ];
        let sglang = Sub(SSOT, "= \"vllm\"", "= \"sglang\"");
        let lora = Sub(SSOT, "runtime_lora = false", "runtime_lora = true");
        let vec = Sub(SSOT, "vec_enable = false", "vec_enable = true");

        let desktop = [
            Put("render-desktop", "echo \"$@\"\n"),
            Link("tools/mios-gen", "/bin/sh"),
        ];

        let router = [
            Put("run", "echo \"$@\"\n"),
            Put("router-intent-coverage", "echo \"$@\"\n"),
            Link("tools/mios-agent-relay", "/bin/sh"),
            Link("tools/mios-gate", "/bin/sh"),
        ];

        run(&[
            (&ConvergeSSOTCheck, &converge, &[
                ("in bounds", &[], Ok("7 subject")),
                ("the other declared engine", &[sglang], Ok("7 subject")),
                ("runtime LoRA on vLLM", &[lora], Ok("7 subject")),
                ("runtime LoRA on another engine", &[sglang, lora], Err(&["mios.toml:4: [converge.inference].vllm_allow_runtime_lora = true, but runtime LoRA is a vLLM feature and [ai].heavy_engine = \"sglang\" (usr/share/mios/mios.toml:2)"])),
                ("runtime LoRA that is no boolean", &[Sub(SSOT, "runtime_lora = false", "runtime_lora = \"no\"")], Err(&["mios.toml:4: [converge.inference].vllm_allow_runtime_lora must be a boolean"])),
                ("engine no overlay declares", &[Sub(SSOT, "= \"vllm\"", "= \"tgi\"")], Err(&["mios.toml:2: [ai].heavy_engine = \"tgi\" names no overlay of [containers.mios-llm-heavy.engine] (declared: sglang, vllm)"])),
                ("engine no lane reads", &[Sub(SSOT, LANE, "")], Err(&["mios.toml:2: [ai].heavy_engine selects nothing"])),
                ("no engine", &[Put(SSOT, "[other]\nx = 1\n")], Err(&["ai.heavy_engine is missing"])),
                ("cold storage in a tenants mount", &[Sub(SSOT, "/var/lib/mios/history/", "/mnt/ceph/tenants/a/")], Err(&["mios.toml:7: [converge.memory].cold_storage_dir \"/mnt/ceph/tenants/a/\" sits inside a CephFS tenants mount"])),
                ("retention below 1", &[Sub(SSOT, "= 90", "= 0")], Err(&["mios.toml:8: [converge.memory].cold_retention_days must be an integer >= 1, got 0"])),
                ("retention that is no integer", &[Sub(SSOT, "= 90", "= \"90\"")], Err(&["mios.toml:8: [converge.memory].cold_retention_days must be an integer"])),
                ("zstd level above 19", &[Sub(SSOT, "= 10", "= 20")], Err(&["mios.toml:9: [converge.memory].cold_zstd_level must be an integer 1..19, got 20"])),
                ("zstd level below 1", &[Sub(SSOT, "= 10", "= 0")], Err(&["1..19, got 0"])),
                ("sqlite-vec required in another spelling", &[vec, Put(REQUIREMENTS, "fastapi\nSqlite_Vec>=0.1 ; python_version >= '3.9'\n")], Ok("9 subject")),
                ("sqlite-vec from an enabled package set", &[vec, Sub(SSOT, "enable = false\npkgs", "enable = true\npkgs")], Ok("10 subject")),
                ("sqlite-vec nothing installs", &[vec], Err(&["mios.toml:6: [converge.memory].sqlite_vec_enable = true but no package set"])),
                ("sqlite-vec with no requirements file", &[vec, Gone(REQUIREMENTS)], Err(&["requirements.txt: No such file"])),
                ("sqlite-vec with no requirements key", &[vec, Sub(SSOT, "python_requirements", "other")], Err(&["packages.ai.python_requirements is missing"])),
                ("no SSOT", &[Gone(SSOT)], Err(&["mios.toml: No such file"])),
            ]),
            (&GuacamoleConsistencyCheck, &desktop, &[
                ("launchers as projected", &[], Ok("exit 0: --check --root ")),
                ("a drifted launcher", &[Put("render-desktop", "echo DRIFT: x.desktop\nexit 1\n")], Err(&["exit status: 1: DRIFT: x.desktop"])),
                ("no generator", &[Gone("tools/mios-gen")], Err(&["required native mios-gen unavailable"])),
            ]),
            (&RouterParityCheck, &router, &[
                ("the router and its corpus agree", &[], Ok("native mios-gate [\"router-intent-coverage\"] exit 0: --root ")),
                ("a row the router contradicts", &[Put("run", "echo \"$1: row 0\"\nexit 1\n")], Err(&["exit status: 1: mios-router-parity: row 0"])),
                ("an intent without a row", &[Put("router-intent-coverage", "echo unmapped intent: x\nexit 1\n")], Err(&["exit status: 1: unmapped intent: x"])),
                ("no server program", &[Gone("tools/mios-agent-relay")], Err(&["required native mios-agent-relay unavailable"])),
                ("no gate", &[Gone("tools/mios-gate")], Err(&["required native mios-gate unavailable"])),
            ]),
        ]);
    }

    #[test]
    fn requirement_names_are_normalised() {
        for (line, want) in [
            ("  Foo.Bar__baz[extra]>=1 # c", Some("foo-bar-baz")),
            ("-r other.txt", None),
        ] {
            assert_eq!(requirement(line).as_deref(), want, "{line}");
        }
    }
}
