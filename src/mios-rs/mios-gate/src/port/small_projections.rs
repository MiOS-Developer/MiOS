// AI-hint: Checks of small rendered files and of single settings against the files that use them.
// AI-related: automation/98-drift-checks.sh, src/mios-rs/mios-gate/src/port/support.rs
use super::artifact_tools::fnmatch;
use super::support::{at, plain, repr_str, ssot, text_lossy, toml_file, Check, Ctx, SSOT};
use super::Named;
use regex::Regex;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use toml::{Table, Value};

pub const CHECKS: &[Named] = &[
    ("chrony-ptp-dropin", |c| answer(chrony_ptp_dropin(c))),
    ("converge-ssot", |c| {
        answer(converge_ssot(
            c,
            &|name| std::env::var(name).ok(),
            &sqlite_vec,
        ))
    }),
    ("curl-retry", |c| answer(curl_retry(c))),
    ("metal-vfio", |c| answer(metal_vfio(c))),
    ("migration-toggles", |c| answer(migration_toggles(c))),
    ("no-pending-snapshots", |c| answer(no_pending_snapshots(c))),
];

/// An error is why the check could not run.
type Answer = Result<Check, String>;

fn answer(got: Answer) -> Check {
    got.unwrap_or_else(Check::cannot_run)
}

fn found(why: impl Into<String>) -> Answer {
    Ok(Check::of(vec![why.into()], ""))
}

/// The mios.toml named as the operand, else the tree's own.
fn settings(ctx: &Ctx) -> PathBuf {
    let given = ctx.args.first();
    given.map_or_else(|| ctx.root.join(SSOT), PathBuf::from)
}

/// The table at `dotted`, empty when absent; anything else on the way is an error.
fn table(doc: &Value, dotted: &str) -> Result<Table, String> {
    let mut here = doc;
    for key in dotted.split('.') {
        match here.get(key) {
            None => return Ok(Table::new()),
            Some(next) if next.is_table() => here = next,
            Some(_) => return Err(format!("[{dotted}]: {key} is not a table")),
        }
    }
    Ok(here.as_table().cloned().unwrap_or_default())
}

fn setting(table: &Table, key: &str, default: &str) -> String {
    table.get(key).map_or_else(|| default.to_owned(), plain)
}

/// Whether the agents' interpreter can load sqlite_vec, which only that interpreter can tell.
fn sqlite_vec() -> bool {
    let venv = Path::new("/usr/lib/mios/agents/.venv/bin/python3");
    let python = if venv.is_file() {
        venv
    } else {
        Path::new("python3")
    };
    let probe = Command::new(python)
        .args(["-c", "import sqlite_vec"])
        .output();
    probe.is_ok_and(|p| p.status.success())
}

fn converge_ssot(
    ctx: &Ctx,
    env: &dyn Fn(&str) -> Option<String>,
    sqlite_vec: &dyn Fn() -> bool,
) -> Answer {
    let unread = |why| format!("cannot read [converge] from {why}");
    let path = settings(ctx);
    let doc = toml_file(&path).map_err(unread)?;
    let part = |name| table(&doc, name).map_err(|e| unread(format!("{}: {e}", path.display())));
    let (ai, inference) = (part("ai")?, part("converge.inference")?);
    let memory = part("converge.memory")?;
    // A MIOS_CONVERGE_* variable wins over the SSOT.
    let value = |name: &str, ssot: String| {
        let name = format!("MIOS_CONVERGE_{name}");
        env(&name).filter(|v| !v.is_empty()).unwrap_or(ssot)
    };

    let engine = setting(&ai, "heavy_engine", "");
    let lora = setting(&inference, "vllm_allow_runtime_lora", "false").to_lowercase();
    let lora = value("INFERENCE_VLLM_ALLOW_RUNTIME_LORA", lora);
    if lora == "true" && engine != "vllm" {
        return found(format!("[converge.inference].vllm_allow_runtime_lora=true but [ai].heavy_engine is '{engine}', not 'vllm'"));
    }
    let dir = setting(&memory, "cold_storage_dir", "/var/lib/mios/history/");
    let dir = value("MEMORY_COLD_STORAGE_DIR", dir);
    if dir.contains("/tenants/") {
        return found(format!(
            "[converge.memory].cold_storage_dir cannot sit inside a CephFS tenants mount: {dir}"
        ));
    }
    // `parse` alone would take a sign.
    let whole = |text: &str| {
        let digits = text.bytes().all(|b| b.is_ascii_digit());
        text.parse::<u64>().ok().filter(|_| digits)
    };
    let days = setting(&memory, "cold_retention_days", "30");
    let days = value("MEMORY_COLD_RETENTION_DAYS", days);
    if whole(&days).is_none_or(|n| n < 1) {
        return found(format!(
            "[converge.memory].cold_retention_days must be an integer >= 1, got: {days}"
        ));
    }
    let level = setting(&memory, "cold_zstd_level", "3");
    let level = value("MEMORY_COLD_ZSTD_LEVEL", level);
    if whole(&level).is_none_or(|n| !(1..=19).contains(&n)) {
        return found(format!(
            "[converge.memory].cold_zstd_level must be an integer 1..19, got: {level}"
        ));
    }
    let vec = setting(&memory, "sqlite_vec_enable", "false").to_lowercase();
    if value("MEMORY_SQLITE_VEC_ENABLE", vec) == "true" && !sqlite_vec() {
        return found("[converge.memory].sqlite_vec_enable=true but sqlite_vec is not importable");
    }
    Ok(Check::pass(format!("[converge] SSOT values validated (retention={days}d zstd={level} heavy_engine={engine} runtime_lora={lora})")))
}

/// Every path a commit of the tree could carry; without a usable git, every file in it.
fn committable(root: &Path) -> Result<Vec<String>, String> {
    if root.join(".git").exists() {
        let listing = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["ls-files", "-z", "--cached", "--others"])
            .arg("--exclude-standard")
            .output();
        if let Ok(Output { status, stdout, .. }) = listing {
            if status.success() {
                let listing = String::from_utf8_lossy(&stdout);
                let paths = listing.split('\0').filter(|p| !p.is_empty());
                return Ok(paths.map(str::to_owned).collect());
            }
        }
    }
    let mut files = Vec::new();
    every_file(root, "", &mut files)?;
    Ok(files)
}

/// `support::walk` would pass over directories that may hold what is looked for here.
fn every_file(dir: &Path, prefix: &str, out: &mut Vec<String>) -> Result<(), String> {
    let fail = |e| format!("{}: {e}", dir.display());
    for entry in fs::read_dir(dir).map_err(fail)? {
        let entry = entry.map_err(fail)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = format!("{prefix}{name}");
        if !entry.file_type().map_err(fail)?.is_dir() {
            out.push(rel);
        } else if ![".git", ".devloop", "target"].contains(&&*name) {
            every_file(&entry.path(), &format!("{rel}/"), out)?;
        }
    }
    Ok(())
}

fn base_name(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

fn curl_retry(ctx: &Ctx) -> Answer {
    let regex = |pattern| Regex::new(pattern).map_err(|e| e.to_string());
    let fetch = regex(r"\b(?:curl|wget)\b")?;
    let url = regex("https?://")?;
    let retried = regex(r"--retry|--tries|scurl\b|localhost|127\.0\.0\.1")?;
    let mut findings = Vec::new();
    for rel in committable(&ctx.root)? {
        let script = rel.starts_with("automation/") || rel.starts_with("usr/libexec/mios/");
        let read = base_name(&rel).starts_with("Containerfile") || script && rel.ends_with(".sh");
        let other = [".git", "node_modules", "test-drift-gates.sh"];
        if !read || other.iter().any(|part| rel.contains(part)) {
            continue;
        }
        let body = match text_lossy(&ctx.root.join(&rel)) {
            Ok(body) => body,
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::IsADirectory
                ) =>
            {
                continue
            }
            Err(e) => return Err(format!("{rel}: {e}")),
        };
        for (n, line) in body.lines().enumerate() {
            let fetches = fetch.is_match(line) && url.is_match(line);
            if fetches && !line.trim().starts_with('#') && !retried.is_match(line) {
                findings.push(format!("unretried network fetch: {rel}:{}", n + 1));
            }
        }
    }
    Ok(Check::of(findings, "every build fetch is retried"))
}

fn metal_vfio(ctx: &Ctx) -> Answer {
    let generator = ctx.root.join("usr/libexec/mios/mios-metal-vfio-gen");
    if !generator.is_file() {
        return found("(68) MiOS-Metal vfio generator script missing");
    }
    let toml = settings(ctx);
    let run = Command::new("bash").arg(&generator).arg(&toml).output();
    let run = run.map_err(|e| format!("bash: {e}"))?;
    let said = [run.stdout, run.stderr].concat();
    let said = String::from_utf8_lossy(&said);
    if !run.status.success() {
        let code = run.status.code().unwrap_or(-1);
        let said = said.trim().replace('\n', "; ");
        return found(format!(
            "(68) MiOS-Metal vfio generator exited {code}: {said}"
        ));
    }
    let emitted = |key: &str| {
        let mut pairs = said.lines().rev().filter_map(|l| l.split_once('='));
        let (_, value) = pairs.find(|(name, _)| name.trim() == key)?;
        Some(value.trim().trim_matches('"').to_owned())
    };
    let metal = table(&toml_file(&toml)?, "metal")?;
    // The generator has defaults of its own, so each value is compared with the SSOT.
    let expected = [
        (
            "ENABLED",
            setting(&metal, "enabled", "false").to_lowercase(),
        ),
        (
            "GUEST_CPU_PERCENT",
            setting(&metal, "guest_cpu_percent", "80"),
        ),
        (
            "GUEST_RAM_PERCENT",
            setting(&metal, "guest_ram_percent", "80"),
        ),
        ("DGPU_MODE", setting(&metal, "dgpumode", "vfio-pci")),
    ];
    let mismatch = |(name, want): &(&str, String)| {
        let key = format!("MIOS_METAL_{name}");
        let want = repr_str(want);
        let why = match emitted(&key).map(|got| repr_str(&got)) {
            None => format!("not emitted at all (expected {want})"),
            Some(got) if got != want => format!("projected {got} but [metal] says {want}"),
            Some(_) => return None,
        };
        Some(format!(
            "(68) MiOS-Metal vfio projection disagrees with [metal] SSOT: {key}: {why}"
        ))
    };
    Ok(Check::of(
        expected.iter().filter_map(mismatch).collect(),
        "mios-metal-vfio-gen projects [metal] SSOT faithfully",
    ))
}

/// What [network.ntp.ptp] says the drop-in for `dev` is, and its refclock line.
fn ptp_dropin(toml: &Path, dev: &str) -> Result<(String, String), String> {
    let doc = toml_file(toml)?;
    let key = |name: &str| {
        let value = at(&doc, &format!("network.ntp.ptp.{name}")).and_then(Value::as_str);
        value.ok_or(format!("no [network.ntp.ptp].{name}"))
    };
    let refclock = format!("refclock PHC {dev} {}", key("refclock_options")?);
    let (mark, step) = (key("owner_mark")?, key("step_comment")?);
    let body = format!(
        "{mark}\n{refclock}\n{step}\nmakestep {}\n",
        key("makestep")?
    );
    Ok((body, refclock))
}

fn chrony_ptp_dropin(ctx: &Ctx) -> Answer {
    let script = ctx.root.join("usr/libexec/mios/mios-chrony-ptp-dropin");
    let unit = "usr/lib/systemd/system/mios-chrony-ptp.service";
    if !script.is_file() || !ctx.root.join(unit).is_file() {
        return found("Chrony PTP drop-in generator script or service unit missing");
    }
    // --render exits before bash has read the whole script, so its syntax is a check of its own.
    let parsed = Command::new("bash").arg("-n").arg(&script).output();
    let parsed = parsed.map_err(|e| format!("bash: {e}"))?;
    if !parsed.status.success() {
        let why = String::from_utf8_lossy(&parsed.stderr);
        let why = why.trim_end().replace('\n', " | ");
        return found(format!("mios-chrony-ptp-dropin is not valid bash: {why}"));
    }
    let toml = ctx.root.join(SSOT);
    let helper = || {
        let mut bash = Command::new("bash");
        bash.arg(&script).env("MIOS_TOML", &toml);
        bash
    };
    let rendered = helper().args(["--render", "/dev/ptp0"]).output().ok();
    let rendered = rendered.filter(|r| r.status.success()).map(|r| r.stdout);
    let wanted = ptp_dropin(&toml, "/dev/ptp0").ok();
    if rendered.is_none() || rendered != wanted.map(|(body, _)| body.into_bytes()) {
        return found(
            "mios-chrony-ptp-dropin --render differs from the [network.ntp.ptp] projection",
        );
    }

    // The image cannot know its platform: it bakes no refclock and loads the runtime drop-ins.
    let conf = ctx.root.join("etc/chrony.conf");
    let baked = || conf.is_file().then(|| text_lossy(&conf).ok());
    let before = baked();
    if let Some(body) = &before {
        let body = body.as_deref().unwrap_or_default();
        if body.lines().any(|l| l.trim_start().starts_with("refclock")) {
            return found("etc/chrony.conf bakes a refclock; the PHC decision belongs to mios-chrony-ptp-dropin at runtime");
        }
        if !body.split('\n').any(|l| l == "confdir /etc/chrony.d") {
            return found("etc/chrony.conf does not load /etc/chrony.d, so the runtime PTP drop-in would be ignored");
        }
    }

    // Host a has only a network card's clock; host b has one too, and a Hyper-V clock on ptp1.
    let scratch = tempfile::tempdir().map_err(|e| format!("no scratch directory: {e}"))?;
    let clocks = [
        ("a", "ptp0", "igc\n"),
        ("b", "ptp0", "atlantic ptp\n"),
        ("b", "ptp1", "hyperv\n"),
    ];
    for (host, clock, name) in clocks {
        let host = scratch.path().join(host);
        let (sys, dev) = (host.join("sys").join(clock), host.join("dev"));
        fs::create_dir_all(&sys)
            .and_then(|()| fs::create_dir_all(&dev))
            .and_then(|()| fs::write(sys.join("clock_name"), name))
            .and_then(|()| fs::write(dev.join(clock), ""))
            .map_err(|e| format!("{}: {e}", host.display()))?;
    }
    let boot = |host: &str| {
        let at = scratch.path().join(host);
        let run = helper()
            .env("PTP_SYSFS_DIR", at.join("sys"))
            .env("PTP_DEV_DIR", at.join("dev"))
            .env("CHRONY_D", at.join("chrony.d"))
            .output()
            .map_err(|e| format!("bash: {e}"))?;
        if !run.status.success() {
            let why = String::from_utf8_lossy(&run.stderr);
            return Err(format!("mios-chrony-ptp-dropin failed: {}", why.trim()));
        }
        Ok(at.join("chrony.d/10-ptp.conf"))
    };

    if boot("a")?.exists() {
        return found(
            "mios-chrony-ptp-dropin made a bare-metal NIC PHC the preferred, trusted refclock",
        );
    }
    let first = text_lossy(&boot("b")?).unwrap_or_default();
    let dev = scratch.path().join("b/dev/ptp1");
    let (_, refclock) = ptp_dropin(&toml, &dev.to_string_lossy())?;
    let mut clocks = first.lines().filter(|l| l.starts_with("refclock"));
    if clocks.next() != Some(&*refclock) || clocks.next().is_some() {
        return found("mios-chrony-ptp-dropin did not write exactly one refclock for the Hyper-V clock on ptp1");
    }
    if text_lossy(&boot("b")?).ok() != Some(first) {
        return found("mios-chrony-ptp-dropin is not idempotent");
    }
    let clock = scratch.path().join("b/sys/ptp1");
    fs::remove_dir_all(&clock).map_err(|e| format!("{}: {e}", clock.display()))?;
    if boot("b")?.exists() {
        return found(
            "mios-chrony-ptp-dropin left a stale 10-ptp.conf after the Hyper-V clock disappeared",
        );
    }
    if before.is_some() && baked() != before {
        return found("mios-chrony-ptp-dropin mutated canonical etc/chrony.conf");
    }
    Ok(Check::pass("Chrony PTP drop-in: refclock only for a hypervisor clock, idempotent, stale drop-in retired, canonical chrony.conf unchanged"))
}

fn migration_toggles(ctx: &Ctx) -> Answer {
    let doc = toml_file(&settings(ctx))?;
    let Some(migration) = doc.get("migration").and_then(Value::as_table) else {
        return found("[migration] table is missing");
    };
    let mut on = vec!["use_rust_names_registry", "use_rust_version_check"];
    on.retain(|key| migration.get(*key) != Some(&Value::Boolean(false)));
    if !on.is_empty() {
        return found(format!("inert toggle(s) not false: {}", on.join(", ")));
    }
    Ok(Check::pass("[migration] inert toggles default false"))
}

fn no_pending_snapshots(ctx: &Ctx) -> Answer {
    let snapshots = table(&ssot(&ctx.root)?, "snapshots")?;
    let globs: Vec<Vec<char>> = match snapshots.get("pending_globs") {
        Some(Value::Array(globs)) => globs
            .iter()
            .map(|g| g.as_str().map(|g| g.chars().collect()))
            .collect::<Option<_>>()
            .ok_or("[snapshots].pending_globs holds something other than a string")?,
        _ => Vec::new(),
    };
    if globs.is_empty() {
        return found("[snapshots].pending_globs is empty or missing in mios.toml");
    }
    let recipe = setting(&snapshots, "accept_recipe", "test-accept");
    let mut pending = committable(&ctx.root)?;
    pending.retain(|rel| {
        let name: Vec<char> = base_name(rel).chars().collect();
        globs.iter().any(|g| fnmatch(g, &name)) && ctx.root.join(rel).exists()
    });
    pending.sort();
    let told = pending.iter().map(|rel| {
        format!("pending snapshot artifact: {rel} -- accept or discard it with `just {recipe}`")
    });
    Ok(Check::of(told.collect(), "no pending snapshot artifacts"))
}

#[cfg(test)]
mod tests {
    use super::super::data_safety::planted::{verify, Do, Do::*, Row};
    use super::*;

    const SHELL: &str = "automation/a.sh";
    const VFIO: &str = "usr/libexec/mios/mios-metal-vfio-gen";
    const PTP: &str = "usr/libexec/mios/mios-chrony-ptp-dropin";
    const UNIT: &str = "usr/lib/systemd/system/mios-chrony-ptp.service";
    const CONF: &str = "etc/chrony.conf";
    const TREE: [(&str, &str); 6] = [
        (
            SSOT,
            r##"[ai]
heavy_engine = "sglang"
[converge.inference]
vllm_allow_runtime_lora = false
[converge.memory]
sqlite_vec_enable = false
cold_storage_dir = "/var/history/"
cold_retention_days = 90
cold_zstd_level = 10
[metal]
enabled = false
guest_cpu_percent = 85
guest_ram_percent = 85
dgpumode = "vfio-pci"
[migration]
use_rust_names_registry = false
use_rust_version_check = false
[network.ntp.ptp]
hypervisor_clocks = ["hyperv", "KVM virtual PTP"]
refclock_options = "poll 3 prefer trust"
owner_mark = "# Generated."
step_comment = "# No step."
makestep = "0 0"
[snapshots]
pending_globs = ["*.snap.new", "*.pending-snap"]
accept_recipe = "accept-all"
"##,
        ),
        (
            VFIO,
            include_str!("../../../../../usr/libexec/mios/mios-metal-vfio-gen"),
        ),
        (
            PTP,
            include_str!("../../../../../usr/libexec/mios/mios-chrony-ptp-dropin"),
        ),
        (UNIT, "[Service]\n"),
        (CONF, "pool x iburst\nconfdir /etc/chrony.d\n"),
        (SHELL, "curl --retry 3 https://example.org/a\n"),
    ];

    /// The operands are the environment, NAME=VALUE, and `sqlite_vec` when that can be loaded.
    fn overridden(ctx: &Ctx) -> Check {
        let env = |name: &str| {
            let mut pairs = ctx.args.iter().filter_map(|a| a.split_once('='));
            let (_, value) = pairs.find(|(var, _)| *var == name)?;
            Some(value.to_owned())
        };
        let tree = Ctx {
            root: ctx.root.clone(),
            args: Vec::new(),
        };
        answer(converge_ssot(&tree, &env, &|| {
            ctx.args.iter().any(|a| a == "sqlite_vec")
        }))
    }

    const NOT_TOML: Do = Write(SSOT, "x = [");
    const UNREADABLE: [Do; 2] = [Without(SSOT), Write("usr/share/mios/mios.toml/x", "")];

    #[test]
    fn each_setting_is_checked_against_its_users() {
        const CONVERGE: &str = "converge";
        const METAL: &str = "metal-vfio";
        const TOGGLES: &str = "migration-toggles";
        const LORA_OFF: &str = "[converge.inference].vllm_allow_runtime_lora=true but [ai].heavy_engine is 'sglang', not 'vllm'";
        const NO_SQLITE: &str =
            "[converge.memory].sqlite_vec_enable=true but sqlite_vec is not importable";
        const METAL_OK: &[&str] = &["clean: mios-metal-vfio-gen projects [metal] SSOT faithfully"];
        const TOGGLES_OK: &[&str] = &["clean: [migration] inert toggles default false"];
        let checks: Vec<Named> = [CHECKS, &[(CONVERGE, overridden)]].concat();
        let rows: &[Row] = &[
            (
                "legal values",
                CONVERGE,
                &[],
                &["clean: [converge] SSOT values validated (retention=90d zstd=10 heavy_engine=sglang runtime_lora=false)"],
            ),
            (
                "defaults of an empty file",
                CONVERGE,
                &[Write(SSOT, "")],
                &["clean: [converge] SSOT values validated (retention=30d zstd=3 heavy_engine= runtime_lora=false)"],
            ),
            (
                "runtime LoRA without vLLM",
                CONVERGE,
                &[Swap(SSOT, "runtime_lora = false", "runtime_lora = true")],
                &[LORA_OFF],
            ),
            (
                "runtime LoRA with vLLM",
                CONVERGE,
                &[Swap(SSOT, "runtime_lora = false", "runtime_lora = true"), Swap(SSOT, "sglang", "vllm")],
                &["clean: *"],
            ),
            (
                "an archive in a tenants mount",
                CONVERGE,
                &[Swap(SSOT, "/var/history/", "/srv/tenants/a/")],
                &["[converge.memory].cold_storage_dir cannot sit inside a CephFS tenants mount: /srv/tenants/a/"],
            ),
            (
                "no retention",
                CONVERGE,
                &[Swap(SSOT, "days = 90", "days = 0")],
                &["[converge.memory].cold_retention_days must be an integer >= 1, got: 0"],
            ),
            (
                "retention that is not whole",
                CONVERGE,
                &[Swap(SSOT, "days = 90", "days = 1.5")],
                &["[converge.memory].cold_retention_days must be an integer >= 1, got: 1.5"],
            ),
            (
                "a level too high",
                CONVERGE,
                &[Swap(SSOT, "level = 10", "level = 20")],
                &["[converge.memory].cold_zstd_level must be an integer 1..19, got: 20"],
            ),
            (
                "a signed level",
                CONVERGE,
                &[Swap(SSOT, "level = 10", "level = \"+3\"")],
                &["[converge.memory].cold_zstd_level must be an integer 1..19, got: +3"],
            ),
            (
                "sqlite_vec missing",
                CONVERGE,
                &[Swap(SSOT, "sqlite_vec_enable = false", "sqlite_vec_enable = true")],
                &[NO_SQLITE],
            ),
            (
                "sqlite_vec there",
                CONVERGE,
                &[Swap(SSOT, "sqlite_vec_enable = false", "sqlite_vec_enable = true"), Args(&["sqlite_vec"])],
                &["clean: *"],
            ),
            (
                "runtime LoRA from the environment",
                CONVERGE,
                &[Args(&["MIOS_CONVERGE_INFERENCE_VLLM_ALLOW_RUNTIME_LORA=true"])],
                &[LORA_OFF],
            ),
            (
                "the archive from the environment",
                CONVERGE,
                &[Args(&["MIOS_CONVERGE_MEMORY_COLD_STORAGE_DIR=/a/tenants/b"])],
                &["[converge.memory].cold_storage_dir cannot*"],
            ),
            (
                "numbers from the environment, one of them empty",
                CONVERGE,
                &[
                    Swap(SSOT, "days = 90", "days = 0"),
                    Args(&["MIOS_CONVERGE_MEMORY_COLD_RETENTION_DAYS=7", "MIOS_CONVERGE_MEMORY_COLD_ZSTD_LEVEL="]),
                ],
                &["clean: [converge] SSOT values validated (retention=7d zstd=10 *"],
            ),
            (
                "a level from the environment",
                CONVERGE,
                &[Args(&["MIOS_CONVERGE_MEMORY_COLD_ZSTD_LEVEL=0"])],
                &["[converge.memory].cold_zstd_level must be an integer 1..19, got: 0"],
            ),
            (
                "sqlite_vec from the environment",
                CONVERGE,
                &[Args(&["MIOS_CONVERGE_MEMORY_SQLITE_VEC_ENABLE=true"])],
                &[NO_SQLITE],
            ),
            (
                "a value where a table belongs",
                CONVERGE,
                &[Write(SSOT, "converge = 1")],
                &["cannot run: cannot read [converge] from <root>/usr/share/mios/mios.toml: [converge.inference]: converge is not a table"],
            ),
            (
                "settings that are not TOML",
                CONVERGE,
                &[NOT_TOML],
                &["cannot run: cannot read [converge] from <root>/usr/share/mios/mios.toml: TOML parse error*"],
            ),
            (
                "settings that cannot be read",
                CONVERGE,
                &UNREADABLE,
                &["cannot run: cannot read [converge] from <root>/usr/share/mios/mios.toml: Is a directory*"],
            ),
            (
                "the settings named as the operand",
                "converge-ssot",
                &[Args(&["<root>/none.toml"])],
                &["cannot run: cannot read [converge] from <root>/none.toml: No such file*"],
            ),
            ("the generator's own output", METAL, &[], METAL_OK),
            ("both on their defaults", METAL, &[Write(SSOT, "")], METAL_OK),
            (
                "a value that is not the SSOT's",
                METAL,
                &[Write(VFIO, "echo MIOS_METAL_ENABLED=false\necho 'MIOS_METAL_ENABLED=\"true\"'\necho MIOS_METAL_GUEST_CPU_PERCENT=85\necho MIOS_METAL_DGPU_MODE=Vfio-pci")],
                &[
                    "(68) MiOS-Metal vfio projection disagrees with [metal] SSOT: MIOS_METAL_ENABLED: projected 'true' but [metal] says 'false'",
                    "(68) MiOS-Metal vfio projection disagrees with [metal] SSOT: MIOS_METAL_GUEST_RAM_PERCENT: not emitted at all (expected '85')",
                    "(68) MiOS-Metal vfio projection disagrees with [metal] SSOT: MIOS_METAL_DGPU_MODE: projected 'Vfio-pci' but [metal] says 'vfio-pci'",
                ],
            ),
            (
                "a generator that fails",
                METAL,
                &[Write(VFIO, "echo one; echo two >&2; exit 3")],
                &["(68) MiOS-Metal vfio generator exited 3: one; two"],
            ),
            (
                "no generator",
                METAL,
                &[Without(VFIO)],
                &["(68) MiOS-Metal vfio generator script missing"],
            ),
            (
                "metal settings that are not TOML",
                METAL,
                &[NOT_TOML],
                &["(68) MiOS-Metal vfio generator exited 1: mios-metal-vfio-gen: cannot read*"],
            ),
            (
                "metal settings a generator does not notice are unreadable",
                METAL,
                &[NOT_TOML, Write(VFIO, "")],
                &["cannot run: <root>/usr/share/mios/mios.toml: TOML parse error*"],
            ),
            ("both toggles off", TOGGLES, &[], TOGGLES_OK),
            (
                "one toggle on, one gone",
                TOGGLES,
                &[Swap(SSOT, "names_registry = false", "names_registry = true"), Swap(SSOT, "use_rust_version_check = false\n", "")],
                &["inert toggle(s) not false: use_rust_names_registry, use_rust_version_check"],
            ),
            (
                "no table",
                TOGGLES,
                &[Swap(SSOT, "[migration]", "[migrated]")],
                &["[migration] table is missing"],
            ),
            (
                "the toggles of the file named as the operand",
                TOGGLES,
                &[Write("v.toml", "migration = 1"), Args(&["<root>/v.toml"])],
                &["[migration] table is missing"],
            ),
            (
                "toggles that cannot be read",
                TOGGLES,
                &UNREADABLE,
                &["cannot run: <root>/usr/share/mios/mios.toml: Is a directory*"],
            ),
        ];
        verify(&checks, &TREE, rows);
    }

    #[test]
    fn each_file_a_commit_could_carry_is_looked_at() {
        const CURL: &str = "curl-retry";
        const PENDING: &str = "no-pending-snapshots";
        const CURL_OK: &[&str] = &["clean: every build fetch is retried"];
        const PENDING_OK: &[&str] = &["clean: no pending snapshot artifacts"];
        const FETCH: &str = "wget http://example.org/b\n";
        const LINES: &str = "# curl https://example.org\ncurl -f https://example.org/a\nscurl https://example.org\ncurl http://localhost:1\ncurl http://127.0.0.1/\nwget --tries=2 http://example.org\ncurl \"$url\"\ncurly https://example.org\n  wget http://example.org/b\n";
        let rows: &[Row] = &[
            ("a retried fetch", CURL, &[], CURL_OK),
            (
                "only a remote fetch without a retry",
                CURL,
                &[Write(SHELL, LINES)],
                &["unretried network fetch: automation/a.sh:2", "unretried network fetch: automation/a.sh:9"],
            ),
            (
                "in a build file and in a tool, tracked or not",
                CURL,
                &[Write("x/Containerfile.dev", FETCH), Untracked("usr/libexec/mios/d/t.sh", FETCH)],
                &["unretried network fetch: *", "unretried network fetch: *"],
            ),
            (
                "in no build script",
                CURL,
                &[
                    Write("tools/a.sh", FETCH),
                    Write("automation/a.py", FETCH),
                    Write("automation/test-drift-gates.sh", FETCH),
                    Write("automation/node_modules/a.sh", FETCH),
                    Write(".github/Containerfile", FETCH),
                    Write(".gitignore", "ignored.sh\n"),
                    Untracked("automation/ignored.sh", FETCH),
                    Gone(SHELL),
                ],
                CURL_OK,
            ),
            (
                "a script whose directory became a file",
                CURL,
                &[Write("automation/d/b.sh", FETCH), Gone("automation/d"), Untracked("automation/d", "")],
                CURL_OK,
            ),
            (
                "without git",
                CURL,
                &[Write("automation/d/b.sh", FETCH), Gone(".git")],
                &["unretried network fetch: automation/d/b.sh:1"],
            ),
            ("no snapshot", PENDING, &[], PENDING_OK),
            (
                "an accepted, an ignored and a deleted one",
                PENDING,
                &[
                    Write("t/x.snap", ""),
                    Write(".gitignore", "i.snap.new\n"),
                    Untracked("i.snap.new", ""),
                    Write("gone.snap.new", ""),
                    Gone("gone.snap.new"),
                ],
                PENDING_OK,
            ),
            (
                "a tracked and an untracked one",
                PENDING,
                &[Write("t/x.snap.new", ""), Untracked("z.pending-snap", "")],
                &[
                    "pending snapshot artifact: t/x.snap.new -- accept or discard it with `just accept-all`",
                    "pending snapshot artifact: z.pending-snap -- accept or discard it with `just accept-all`",
                ],
            ),
            (
                "one without git and without a recipe",
                PENDING,
                &[
                    Write("vendored/x.snap.new", ""),
                    Write("target/x.snap.new", ""),
                    Swap(SSOT, "accept_recipe", "other"),
                    Gone(".git"),
                ],
                &["pending snapshot artifact: vendored/x.snap.new -- accept or discard it with `just test-accept`"],
            ),
            (
                "no patterns",
                PENDING,
                &[Swap(SSOT, "pending_globs", "other")],
                &["[snapshots].pending_globs is empty or missing in mios.toml"],
            ),
            (
                "a pattern that is not text",
                PENDING,
                &[Swap(SSOT, "\"*.pending-snap\"", "5")],
                &["cannot run: [snapshots].pending_globs holds something other than a string"],
            ),
            (
                "patterns that cannot be read",
                PENDING,
                &UNREADABLE,
                &["cannot run: <root>/usr/share/mios/mios.toml: Is a directory*"],
            ),
        ];
        verify(CHECKS, &TREE, rows);
    }

    #[test]
    fn the_ptp_dropin_trusts_only_a_hypervisor_clock() {
        const OK: &[&str] = &["clean: Chrony PTP drop-in: *"];
        const RENDER: &[&str] =
            &["mios-chrony-ptp-dropin --render differs from the [network.ntp.ptp] projection"];
        const MISSING: &[&str] = &["Chrony PTP drop-in generator script or service unit missing"];
        const NOT_ONE: &[&str] = &["mios-chrony-ptp-dropin did not write exactly one refclock for the Hyper-V clock on ptp1"];
        let cases: &[(&str, &[Do], &[&str])] = &[
            ("the helper as it is", &[], OK),
            ("other settings", &[Swap(SSOT, "poll 3", "poll 4"), Swap(SSOT, "0 0", "1 3")], OK),
            ("no chrony.conf", &[Without(CONF)], OK),
            ("no helper", &[Without(PTP)], MISSING),
            ("no unit", &[Without(UNIT)], MISSING),
            ("a helper that fails", &[Swap(PTP, "\nhv_dev=\"\"", "\nexit 3")], &["cannot run: mios-chrony-ptp-dropin failed: "]),
            (
                "a helper that does not parse to its end",
                &[Append(PTP, "syntax error ((((\n")],
                &["mios-chrony-ptp-dropin is not valid bash: *"],
            ),
            ("a helper that renders something else", &[Swap(PTP, "\\nmakestep", "\\nstep")], RENDER),
            ("a setting gone", &[Swap(SSOT, "makestep", "other")], RENDER),
            ("settings that cannot be read", &UNREADABLE, RENDER),
            (
                "a baked refclock",
                &[Append(CONF, "  refclock PHC /dev/ptp0\n")],
                &["etc/chrony.conf bakes a refclock; the PHC decision belongs to mios-chrony-ptp-dropin at runtime"],
            ),
            (
                "drop-ins that are not loaded",
                &[Swap(CONF, "confdir", "#confdir")],
                &["etc/chrony.conf does not load /etc/chrony.d, so the runtime PTP drop-in would be ignored"],
            ),
            (
                "a directive that ends in a carriage return",
                &[Swap(CONF, "chrony.d\n", "chrony.d\r\n")],
                &["etc/chrony.conf does not load /etc/chrony.d*"],
            ),
            (
                "a helper that ignores the clock's name",
                &[Swap(PTP, "! is_hypervisor_clock \"$name\"", "false")],
                &["mios-chrony-ptp-dropin made a bare-metal NIC PHC the preferred, trusted refclock"],
            ),
            ("the wrong clock", &[Swap(PTP, "hv_dev=\"$dev\"", "hv_dev=/dev/ptp0")], NOT_ONE),
            (
                "two refclocks",
                &[Swap(PTP, "\nchmod 0644", "\necho refclock >> \"$TMP_FILE\"\nchmod 0644")],
                NOT_ONE,
            ),
            ("a clock the settings do not trust", &[Swap(SSOT, "\"hyperv\", ", "")], NOT_ONE),
            (
                "another drop-in at each boot",
                &[Swap(PTP, "\nmkdir -p", "\n[[ ! -e \"$DROPIN_FILE\" ]] || STEP_COMMENT=again\nmkdir -p")],
                &["mios-chrony-ptp-dropin is not idempotent"],
            ),
            (
                "a drop-in never retired",
                &[Swap(PTP, "rm -f \"$DROPIN_FILE\"", ":")],
                &["mios-chrony-ptp-dropin left a stale 10-ptp.conf after the Hyper-V clock disappeared"],
            ),
            (
                "a helper that writes to chrony.conf",
                &[Swap(PTP, "\nhv_dev=\"\"", "\necho >> \"${MIOS_TOML%/usr/*}/etc/chrony.conf\"\nhv_dev=\"\"")],
                &["mios-chrony-ptp-dropin mutated canonical etc/chrony.conf"],
            ),
        ];
        let rows = cases
            .iter()
            .map(|(case, plant, want)| (*case, "chrony-ptp-dropin", *plant, *want));
        verify(CHECKS, &TREE, &rows.collect::<Vec<Row>>());
    }
}
