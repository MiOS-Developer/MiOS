// AI-hint: Native fitness-function postcheck suite porting automation/99-postcheck.sh's 19 build-abort invariants to `miosd postcheck`.
// AI-related: automation/99-postcheck.sh, src/mios-rs/mios-build/src/unit_exec.rs, src/mios-rs/miosd/src/main.rs, src/mios-rs/mios-tests/src/image_build/steps/checks.rs

use regex::Regex;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Outcome of a single postcheck invariant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Fail,
    Warn,
    Skip,
}

/// Structured result for one invariant in the postcheck suite.
#[derive(Debug, Clone, Serialize)]
pub struct CheckResult {
    pub id: String,
    pub status: CheckStatus,
    pub detail: String,
}

/// Aggregate report returned by `run()`.
#[derive(Debug, Clone, Serialize)]
pub struct PostcheckReport {
    pub root: PathBuf,
    pub results: Vec<CheckResult>,
    pub passed: usize,
    pub failed: usize,
    pub warned: usize,
    pub skipped: usize,
}

impl PostcheckReport {
    pub fn is_ok(&self) -> bool {
        self.failed == 0
    }
}

/// Metadata for each registered invariant.
pub struct InvariantSpec {
    pub id: &'static str,
    pub summary: &'static str,
    pub run: fn(&Path) -> CheckResult,
}

/// All 19 build-abort invariants ported from `automation/99-postcheck.sh`.
pub const INVARIANTS: &[InvariantSpec] = &[
    InvariantSpec {
        id: "expired_password",
        summary: "Owner login in /etc/shadow is locked (no baked password hash)",
        run: check_expired_password,
    },
    InvariantSpec {
        id: "openssh_version",
        summary: "OpenSSH sshd version >= 9.6",
        run: check_openssh_version,
    },
    InvariantSpec {
        id: "cockpit_config",
        summary: "Cockpit LoginTo = false mitigation enforced",
        run: check_cockpit_config,
    },
    InvariantSpec {
        id: "kargs",
        summary: "kargs.d/*.toml valid and no btrfs-only discard=async on non-btrfs root",
        run: check_kargs,
    },
    InvariantSpec {
        id: "unit_execs",
        summary: "Every boot-reachable systemd unit can exec its declared program",
        run: check_unit_execs,
    },
    InvariantSpec {
        id: "critical_tools",
        summary: "Critical system binaries (podman, bootc, cockpit-bridge, rpm-ostree) present",
        run: check_critical_tools,
    },
    InvariantSpec {
        id: "nvidia_ctk_version",
        summary: "NVIDIA Container Toolkit version >= 1.18 when installed",
        run: check_nvidia_ctk_version,
    },
    InvariantSpec {
        id: "cockpit_version",
        summary: "Cockpit RPM version >= 361 (warn-only)",
        run: check_cockpit_version,
    },
    InvariantSpec {
        id: "wsl_conf",
        summary: "/etc/wsl.conf pure ASCII, pure LF, valid INI, matches /usr/lib/wsl.conf",
        run: check_wsl_conf,
    },
    InvariantSpec {
        id: "sysusers_fixed_uids",
        summary: "sysusers.d login-shell users have fixed UIDs (not '-')",
        run: check_sysusers_fixed_uids,
    },
    InvariantSpec {
        id: "sysusers_gid_resolution",
        summary: "sysusers.d u-line numeric GIDs resolve to a g-line or /etc/group",
        run: check_sysusers_gid_resolution,
    },
    InvariantSpec {
        id: "tmpfiles_canonical_run",
        summary: "tmpfiles.d entries use /run instead of legacy /var/run or /var/lock",
        run: check_tmpfiles_canonical_run,
    },
    InvariantSpec {
        id: "systemd_unit_syntax",
        summary: "MiOS systemd units pass systemd-analyze verify",
        run: check_systemd_unit_syntax,
    },
    InvariantSpec {
        id: "tmpfiles_syntax",
        summary: "MiOS tmpfiles.d configs pass systemd-tmpfiles --dry-run --create",
        run: check_tmpfiles_syntax,
    },
    InvariantSpec {
        id: "law5_no_vendor_urls",
        summary: "UNIFIED-AI-REDIRECTS: no vendor cloud URLs in active config",
        run: check_law5_no_vendor_urls,
    },
    InvariantSpec {
        id: "law5_no_dead_lane",
        summary: "UNIFIED-AI-REDIRECTS: no retired :11434 lane in active config",
        run: check_law5_no_dead_lane,
    },
    InvariantSpec {
        id: "law5_no_agent_recursion",
        summary:
            "UNIFIED-AI-REDIRECTS: no [agents.*] dispatch target loops to orchestrator/gateway",
        run: check_law5_no_agent_recursion,
    },
    InvariantSpec {
        id: "law6_unprivileged_quadlets",
        summary: "UNPRIVILEGED-QUADLETS: every Quadlet declares non-root User= unless allowlisted",
        run: check_law6_unprivileged_quadlets,
    },
    InvariantSpec {
        id: "law3_bound_images",
        summary: "BOUND-IMAGES: Quadlet -> bound-images.d/ coverage and no stale bindings",
        run: check_law3_bound_images,
    },
    InvariantSpec {
        id: "bare_safe_env",
        summary: "BARE-SAFE-ENV: non-bare exemption ceiling and secret-key floor enforced",
        run: check_bare_safe_env,
    },
    InvariantSpec {
        id: "secrets_never_in_env",
        summary: "SECRETS-NEVER-IN-ENV: secret-bearing env files are mode 0600",
        run: check_secrets_never_in_env,
    },
    InvariantSpec {
        id: "bound_images_resolve",
        summary: "BOUND-IMAGES-RESOLVE: bound-images.d symlinks resolve to baked images",
        run: check_bound_images_resolve,
    },
];

/// Run all invariants (or a filtered subset if `only` is non-empty) against `root`.
pub fn run(root: &Path, only: &[String]) -> Result<PostcheckReport, String> {
    if !only.is_empty() {
        let known: BTreeSet<&str> = INVARIANTS.iter().map(|s| s.id).collect();
        for name in only {
            if !known.contains(name.as_str()) {
                return Err(format!(
                    "unknown postcheck invariant '{name}' (use --list to see valid names)"
                ));
            }
        }
    }

    let filter: BTreeSet<&str> = only.iter().map(String::as_str).collect();
    let mut results = Vec::new();
    let mut passed = 0;
    let mut failed = 0;
    let mut warned = 0;
    let mut skipped = 0;

    for spec in INVARIANTS {
        if !filter.is_empty() && !filter.contains(spec.id) {
            continue;
        }
        let res = (spec.run)(root);
        match res.status {
            CheckStatus::Pass => passed += 1,
            CheckStatus::Fail => failed += 1,
            CheckStatus::Warn => warned += 1,
            CheckStatus::Skip => skipped += 1,
        }
        results.push(res);
    }

    Ok(PostcheckReport {
        root: root.to_path_buf(),
        results,
        passed,
        failed,
        warned,
        skipped,
    })
}

fn ok(id: &str, detail: impl Into<String>) -> CheckResult {
    CheckResult {
        id: id.to_string(),
        status: CheckStatus::Pass,
        detail: detail.into(),
    }
}

fn fail(id: &str, detail: impl Into<String>) -> CheckResult {
    CheckResult {
        id: id.to_string(),
        status: CheckStatus::Fail,
        detail: detail.into(),
    }
}

fn warn(id: &str, detail: impl Into<String>) -> CheckResult {
    CheckResult {
        id: id.to_string(),
        status: CheckStatus::Warn,
        detail: detail.into(),
    }
}

fn skip(id: &str, detail: impl Into<String>) -> CheckResult {
    CheckResult {
        id: id.to_string(),
        status: CheckStatus::Skip,
        detail: detail.into(),
    }
}

fn under(root: &Path, rel: &str) -> PathBuf {
    root.join(rel.trim_start_matches('/'))
}

fn is_live_root(root: &Path) -> bool {
    root == Path::new("/")
}

fn parse_toml_file(path: &Path) -> Result<toml::Value, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    toml::from_str::<toml::Value>(&raw).map_err(|e| format!("{}: {e}", path.display()))
}

/// Compare two dotted version strings numerically (e.g. "9.6" vs "9.10" -> Less).
pub fn version_ge(actual: &str, minimum: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.split('.')
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect()
    };
    let a = parse(actual);
    let m = parse(minimum);
    let len = a.len().max(m.len());
    for i in 0..len {
        let av = *a.get(i).unwrap_or(&0);
        let mv = *m.get(i).unwrap_or(&0);
        if av != mv {
            return av > mv;
        }
    }
    true
}

fn command_in_path(tool: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(tool);
        if candidate.is_file() {
            #[cfg(unix)]
            if let Ok(meta) = fs::metadata(&candidate) {
                if meta.permissions().mode() & 0o111 != 0 {
                    return true;
                }
            }
            #[cfg(not(unix))]
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// 1. expired_password
// ---------------------------------------------------------------------------
fn check_expired_password(root: &Path) -> CheckResult {
    let id = "expired_password";
    let shadow = under(root, "etc/shadow");
    if !shadow.is_file() {
        return skip(id, format!("{} not present", shadow.display()));
    }
    let mut username = "mios".to_string();
    let ssot = under(root, "usr/share/mios/mios.toml");
    if ssot.is_file() {
        if let Ok(doc) = parse_toml_file(&ssot) {
            if let Some(u) = doc
                .get("identity")
                .and_then(|t| t.get("username"))
                .and_then(toml::Value::as_str)
                .filter(|s| !s.is_empty())
            {
                username = u.to_string();
            }
        }
    }
    let content = match fs::read_to_string(&shadow) {
        Ok(c) => c,
        Err(e) => return fail(id, format!("cannot read {}: {e}", shadow.display())),
    };
    let prefix = format!("{username}:");
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix(&prefix) {
            let field = rest.split(':').next().unwrap_or("");
            let is_locked = !field.is_empty() && field.chars().all(|c| c == '!' || c == '*');
            if !is_locked {
                return fail(
                    id,
                    format!(
                        "User '{username}' in {} has a baked password (field is not locked '!*'); images bake no credentials",
                        shadow.display()
                    ),
                );
            }
            return ok(
                id,
                format!(
                    "User '{username}' in {} is locked ('{field}')",
                    shadow.display()
                ),
            );
        }
    }
    ok(
        id,
        format!("User '{username}' not present in {}", shadow.display()),
    )
}

// ---------------------------------------------------------------------------
// 2. openssh_version
// ---------------------------------------------------------------------------
fn check_openssh_version(root: &Path) -> CheckResult {
    let id = "openssh_version";
    if !is_live_root(root) {
        return skip(id, "host probe skipped for non-root fixture");
    }
    let output = match Command::new("sshd").arg("-V").output() {
        Ok(o) => o,
        Err(_) => return fail(id, "sshd not found in image"),
    };
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let re = Regex::new(r"OpenSSH_([0-9]+(?:\.[0-9]+)*)").expect("valid regex");
    let Some(caps) = re.captures(&combined) else {
        return fail(id, "unable to parse OpenSSH version from sshd -V");
    };
    let ver = &caps[1];
    if !version_ge(ver, "9.6") {
        return fail(id, format!("OpenSSH version {ver} is below required 9.6"));
    }
    ok(id, format!("OpenSSH {ver} >= 9.6"))
}

// ---------------------------------------------------------------------------
// 3. cockpit_config
// ---------------------------------------------------------------------------
fn check_cockpit_config(root: &Path) -> CheckResult {
    let id = "cockpit_config";
    let etc_conf = under(root, "etc/cockpit/cockpit.conf");
    let lib_conf = under(root, "usr/lib/cockpit/cockpit.conf");
    let conf = if etc_conf.is_file() {
        etc_conf
    } else if lib_conf.is_file() {
        lib_conf
    } else {
        return skip(id, "Cockpit config not found at expected paths");
    };
    let content = match fs::read_to_string(&conf) {
        Ok(c) => c,
        Err(e) => return fail(id, format!("cannot read {}: {e}", conf.display())),
    };
    if !content.contains("LoginTo = false") {
        return fail(
            id,
            format!("Cockpit LoginTo mitigation missing in {}", conf.display()),
        );
    }
    ok(
        id,
        format!("Cockpit LoginTo = false enforced in {}", conf.display()),
    )
}

// ---------------------------------------------------------------------------
// 4. kargs
// ---------------------------------------------------------------------------
fn check_kargs(root: &Path) -> CheckResult {
    let id = "kargs";
    let dir = under(root, "usr/lib/bootc/kargs.d");
    if !dir.is_dir() {
        return fail(id, format!("Kargs.d missing: {}", dir.display()));
    }
    let ssot = under(root, "usr/share/mios/mios.toml");
    let mut errors = Vec::new();
    let mut root_fs = String::new();
    if ssot.is_file() {
        match parse_toml_file(&ssot) {
            Ok(doc) => {
                if let Some(fs_type) = doc
                    .get("bootc_install")
                    .and_then(|t| t.get("root_fs_type"))
                    .and_then(toml::Value::as_str)
                {
                    root_fs = fs_type.to_string();
                }
            }
            Err(e) => errors.push(e),
        }
    }

    let mut toml_files: Vec<PathBuf> = match fs::read_dir(&dir) {
        Ok(rd) => rd
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("toml"))
            .collect(),
        Err(e) => return fail(id, format!("cannot read {}: {e}", dir.display())),
    };
    toml_files.sort();
    if toml_files.is_empty() {
        return fail(id, format!("Kargs.d has no *.toml: {}", dir.display()));
    }

    for f in &toml_files {
        let name = f.file_name().and_then(|s| s.to_str()).unwrap_or("?");
        let doc = match parse_toml_file(f) {
            Ok(d) => d,
            Err(e) => {
                errors.push(format!("{name}: {e}"));
                continue;
            }
        };
        let Some(arr) = doc.get("kargs").and_then(toml::Value::as_array) else {
            errors.push(format!("{name}: kargs must be an array of strings"));
            continue;
        };
        let mut all_strings = true;
        for v in arr {
            let Some(s) = v.as_str() else {
                all_strings = false;
                break;
            };
            if let Some(flags) = s.strip_prefix("rootflags=") {
                if flags.split(',').any(|opt| opt == "discard=async") && root_fs != "btrfs" {
                    let fs_label = if root_fs.is_empty() {
                        "unset"
                    } else {
                        root_fs.as_str()
                    };
                    errors.push(format!(
                        "{name}: {s} carries btrfs-only discard=async but [bootc_install].root_fs_type is '{fs_label}'"
                    ));
                }
            }
        }
        if !all_strings {
            errors.push(format!("{name}: kargs must be an array of strings"));
        }
    }

    if !errors.is_empty() {
        return fail(id, format!("Kargs.d invalid: {}", errors.join("; ")));
    }
    ok(id, format!("Kargs.d: {} files valid", toml_files.len()))
}

// ---------------------------------------------------------------------------
// 5. unit_execs
// ---------------------------------------------------------------------------
fn check_unit_execs(root: &Path) -> CheckResult {
    let id = "unit_execs";
    match crate::unit_exec::check(root) {
        Ok(report) => {
            if !report.failures.is_empty() {
                return fail(
                    id,
                    format!(
                        "{} boot-reachable unit command(s) missing: {}",
                        report.failures.len(),
                        report.failures.join("; ")
                    ),
                );
            }
            ok(
                id,
                format!(
                    "{} enabled units, {} commands: every program is present",
                    report.units, report.commands
                ),
            )
        }
        Err(e) => fail(id, format!("unit-exec-check failed: {e}")),
    }
}

// ---------------------------------------------------------------------------
// 6. critical_tools
// ---------------------------------------------------------------------------
fn check_critical_tools(root: &Path) -> CheckResult {
    let id = "critical_tools";
    const TOOLS: &[&str] = &["podman", "bootc", "cockpit-bridge", "rpm-ostree"];
    let mut missing = Vec::new();
    for tool in TOOLS {
        let present = if is_live_root(root) {
            command_in_path(tool)
        } else {
            ["usr/bin", "usr/sbin", "usr/libexec", "bin", "sbin"]
                .iter()
                .any(|dir| under(root, dir).join(tool).is_file())
        };
        if !present {
            missing.push(*tool);
        }
    }
    if !missing.is_empty() {
        return fail(
            id,
            format!(
                "Critical tool(s) missing from image: {}",
                missing.join(", ")
            ),
        );
    }
    ok(id, format!("All {} critical tools present", TOOLS.len()))
}

// ---------------------------------------------------------------------------
// 7. nvidia_ctk_version
// ---------------------------------------------------------------------------
fn check_nvidia_ctk_version(root: &Path) -> CheckResult {
    let id = "nvidia_ctk_version";
    if !is_live_root(root) || !command_in_path("nvidia-ctk") {
        return skip(id, "nvidia-ctk not installed or non-root fixture");
    }
    let Ok(output) = Command::new("nvidia-ctk").arg("--version").output() else {
        return skip(id, "nvidia-ctk failed to execute");
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let re = Regex::new(r"version ([0-9]+(?:\.[0-9]+)*)").expect("valid regex");
    let Some(caps) = re.captures(&text) else {
        return fail(id, "unable to parse nvidia-ctk version");
    };
    let ver = &caps[1];
    if !version_ge(ver, "1.18") {
        return fail(
            id,
            format!("nvidia-container-toolkit version {ver} is below required 1.18"),
        );
    }
    ok(id, format!("nvidia-ctk {ver} >= 1.18"))
}

// ---------------------------------------------------------------------------
// 8. cockpit_version
// ---------------------------------------------------------------------------
fn check_cockpit_version(root: &Path) -> CheckResult {
    let id = "cockpit_version";
    if !is_live_root(root) || !command_in_path("rpm") {
        return skip(id, "rpm unavailable or non-root fixture");
    }
    let Ok(output) = Command::new("rpm")
        .args(["-q", "cockpit", "--queryformat", "%{VERSION}"])
        .output()
    else {
        return skip(id, "rpm -q cockpit failed");
    };
    if !output.status.success() {
        return skip(id, "cockpit RPM not installed");
    }
    let ver = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !version_ge(&ver, "361") {
        return warn(id, format!("Cockpit version {ver} below 361"));
    }
    ok(id, format!("Cockpit {ver} >= 361"))
}

// ---------------------------------------------------------------------------
// 9. wsl_conf
// ---------------------------------------------------------------------------
fn check_wsl_conf(root: &Path) -> CheckResult {
    let id = "wsl_conf";
    let etc_wsl = under(root, "etc/wsl.conf");
    if !etc_wsl.is_file() {
        return skip(id, "/etc/wsl.conf not present");
    }
    let bytes = match fs::read(&etc_wsl) {
        Ok(b) => b,
        Err(e) => return fail(id, format!("cannot read {}: {e}", etc_wsl.display())),
    };
    if bytes.iter().any(|&b| b > 0x7F) {
        return fail(id, "/etc/wsl.conf contains non-ASCII bytes");
    }
    if bytes.contains(&b'\r') {
        return fail(id, "/etc/wsl.conf contains CRLF line endings");
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut sections: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut current_section: Option<String> = None;
    for (idx, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let sec = line[1..line.len() - 1].trim().to_ascii_lowercase();
            sections.entry(sec.clone()).or_default();
            current_section = Some(sec);
        } else if let Some((k, _v)) = line.split_once('=') {
            let Some(ref sec) = current_section else {
                return fail(
                    id,
                    format!("wsl.conf line {}: key outside section", idx + 1),
                );
            };
            let key = k.trim().to_ascii_lowercase();
            if key.is_empty() {
                return fail(id, format!("wsl.conf line {}: empty key", idx + 1));
            }
            sections.entry(sec.clone()).or_default().insert(key);
        } else {
            return fail(id, format!("wsl.conf line {}: invalid INI syntax", idx + 1));
        }
    }
    for (sec, req_keys) in [("boot", &["systemd"][..]), ("user", &["default"][..])] {
        let Some(keys) = sections.get(sec) else {
            return fail(id, format!("wsl.conf missing required [{sec}] section"));
        };
        for k in req_keys {
            if !keys.contains(*k) {
                return fail(id, format!("wsl.conf missing required key {sec}.{k}"));
            }
        }
    }
    let ref_wsl = under(root, "usr/lib/wsl.conf");
    if ref_wsl.is_file() {
        match fs::read(&ref_wsl) {
            Ok(ref_bytes) if ref_bytes != bytes => {
                return fail(
                    id,
                    "/etc/wsl.conf drifted from /usr/lib/wsl.conf reference at build time",
                );
            }
            Err(e) => return fail(id, format!("cannot read {}: {e}", ref_wsl.display())),
            _ => {}
        }
    }
    ok(id, "/etc/wsl.conf is pure ASCII/LF, valid INI, and in sync")
}

// ---------------------------------------------------------------------------
// 10 & 11. sysusers.d helpers + checks
// ---------------------------------------------------------------------------
fn effective_sysusers_files(root: &Path) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut files = Vec::new();
    for rel in ["etc/sysusers.d", "usr/lib/sysusers.d"] {
        let dir = under(root, rel);
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = rd
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("conf"))
            .collect();
        entries.sort();
        for p in entries {
            if let Some(base) = p.file_name().and_then(|s| s.to_str()) {
                if seen.insert(base.to_string()) {
                    files.push(p);
                }
            }
        }
    }
    files
}

fn check_sysusers_fixed_uids(root: &Path) -> CheckResult {
    let id = "sysusers_fixed_uids";
    let shell_re = Regex::new(r"/(bash|zsh|sh|fish|dash|csh|tcsh|ksh)$").expect("valid regex");
    let mut bad = Vec::new();
    // systemd-sysusers reads every effective file in one order, by file name across
    // /etc and /usr/lib, and the FIRST line for a user wins; later lines for the same
    // name are ignored. So a package file that declares a user with an auto UID is
    // harmless when an earlier MiOS file already fixed that user's UID.
    let mut files = effective_sysusers_files(root);
    files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    let mut defined = BTreeSet::new();
    for f in files {
        let Ok(content) = fs::read_to_string(&f) else {
            continue;
        };
        for (idx, line) in content.lines().enumerate() {
            let trimmed = line.trim();
            if !trimmed.starts_with('u') {
                continue;
            }
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            if parts.len() < 3
                || !matches!(parts[0], "u" | "u!")
                || !defined.insert(parts[1].to_string())
            {
                continue;
            }
            if parts[2] == "-" {
                if let Some(shell) = parts.last() {
                    if shell_re.is_match(shell) {
                        bad.push(format!("{}:{}: {}", f.display(), idx + 1, trimmed));
                    }
                }
            }
        }
    }
    if !bad.is_empty() {
        return fail(
            id,
            format!(
                "sysusers.d defines login-shell user with auto-allocated UID: {}",
                bad.join("; ")
            ),
        );
    }
    ok(id, "All login-shell sysusers entries have fixed UIDs")
}

fn check_sysusers_gid_resolution(root: &Path) -> CheckResult {
    let id = "sysusers_gid_resolution";
    let files = effective_sysusers_files(root);
    let mut known_gids = BTreeSet::new();

    for f in &files {
        let Ok(content) = fs::read_to_string(f) else {
            continue;
        };
        for line in content.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3 && parts[0] == "g" && parts[2].chars().all(|c| c.is_ascii_digit()) {
                known_gids.insert(parts[2].to_string());
            }
        }
    }

    let etc_group = under(root, "etc/group");
    if let Ok(content) = fs::read_to_string(&etc_group) {
        for line in content.lines() {
            if let Some(gid) = line.split(':').nth(2) {
                if !gid.is_empty() && gid.chars().all(|c| c.is_ascii_digit()) {
                    known_gids.insert(gid.to_string());
                }
            }
        }
    }

    let mut unresolved = Vec::new();
    for f in &files {
        let Ok(content) = fs::read_to_string(f) else {
            continue;
        };
        for (idx, line) in content.lines().enumerate() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3 && parts[0] == "u" {
                if let Some((_uid, gid)) = parts[2].split_once(':') {
                    if !gid.is_empty()
                        && gid.chars().all(|c| c.is_ascii_digit())
                        && !known_gids.contains(gid)
                    {
                        unresolved.push(format!("{}:{}: {}", f.display(), idx + 1, line.trim()));
                    }
                }
            }
        }
    }

    if !unresolved.is_empty() {
        return fail(
            id,
            format!(
                "sysusers.d u-line references unresolved numeric GID: {}",
                unresolved.join("; ")
            ),
        );
    }
    ok(
        id,
        "All u-line GIDs resolve via cross-file g-lines or /etc/group",
    )
}

// ---------------------------------------------------------------------------
// 12. tmpfiles_canonical_run
// ---------------------------------------------------------------------------
fn check_tmpfiles_canonical_run(root: &Path) -> CheckResult {
    let id = "tmpfiles_canonical_run";
    let mut legacy = Vec::new();
    for rel in ["usr/lib/tmpfiles.d", "etc/tmpfiles.d"] {
        let dir = under(root, rel);
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = rd
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("conf"))
            .collect();
        entries.sort();
        for f in entries {
            let Ok(content) = fs::read_to_string(&f) else {
                continue;
            };
            for (idx, line) in content.lines().enumerate() {
                let trimmed = line.trim();
                if trimmed.is_empty()
                    || !trimmed
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic())
                {
                    continue;
                }
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.len() >= 2
                    && (parts[1].starts_with("/var/run/") || parts[1].starts_with("/var/lock/"))
                {
                    legacy.push(format!("{}:{}: {}", f.display(), idx + 1, trimmed));
                }
            }
        }
    }
    if !legacy.is_empty() {
        return fail(
            id,
            format!(
                "tmpfiles.d entry uses /var/run or /var/lock: {}",
                legacy.join("; ")
            ),
        );
    }
    ok(id, "tmpfiles.d entries use canonical /run paths")
}

// ---------------------------------------------------------------------------
// 13. systemd_unit_syntax
// ---------------------------------------------------------------------------
fn check_systemd_unit_syntax(root: &Path) -> CheckResult {
    let id = "systemd_unit_syntax";
    if !is_live_root(root) || !command_in_path("systemd-analyze") {
        return skip(id, "systemd-analyze unavailable or non-root fixture");
    }
    let dir = under(root, "usr/lib/systemd/system");
    let Ok(rd) = fs::read_dir(&dir) else {
        return skip(id, "systemd unit dir not present");
    };
    let mut units: Vec<PathBuf> = rd
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name().and_then(|s| s.to_str()).is_some_and(|n| {
                    n.starts_with("mios-") && (n.ends_with(".service") || n.ends_with(".target"))
                })
        })
        .collect();
    units.sort();
    let mut bad = Vec::new();
    for u in units {
        let Ok(out) = Command::new("systemd-analyze")
            .args(["--no-pager", "verify"])
            .arg(&u)
            .output()
        else {
            continue;
        };
        let prefix = format!("{}:", u.display());
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        for line in combined.lines() {
            if line.starts_with(&prefix) {
                bad.push(line.to_string());
            }
        }
    }
    if !bad.is_empty() {
        return fail(
            id,
            format!("systemd-analyze verify errors: {}", bad.join("; ")),
        );
    }
    ok(id, "MiOS units lint clean")
}

// ---------------------------------------------------------------------------
// 14. tmpfiles_syntax
// ---------------------------------------------------------------------------
fn check_tmpfiles_syntax(root: &Path) -> CheckResult {
    let id = "tmpfiles_syntax";
    if !is_live_root(root) || !command_in_path("systemd-tmpfiles") {
        return skip(id, "systemd-tmpfiles unavailable or non-root fixture");
    }
    let dir = under(root, "usr/lib/tmpfiles.d");
    let Ok(rd) = fs::read_dir(&dir) else {
        return fail(id, "no MiOS tmpfiles.d config directory found");
    };
    let mut configs: Vec<PathBuf> = rd
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.contains("mios") && n.ends_with(".conf"))
        })
        .collect();
    configs.sort();
    if configs.is_empty() {
        return fail(id, "no MiOS tmpfiles.d config found");
    }

    let mut declared = BTreeSet::new();
    for f in effective_sysusers_files(root) {
        if let Ok(c) = fs::read_to_string(&f) {
            for line in c.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 2 && matches!(parts[0], "u" | "g" | "m") {
                    declared.insert(parts[1].to_string());
                    if parts.len() >= 3
                        && !parts[2]
                            .chars()
                            .all(|ch| ch.is_ascii_digit() || ch == ':' || ch == '-')
                    {
                        declared.insert(parts[2].to_string());
                    }
                }
            }
        }
    }

    let mut bad = Vec::new();
    for f in configs {
        let Ok(out) = Command::new("systemd-tmpfiles")
            .args(["--dry-run", "--create"])
            .arg(&f)
            .output()
        else {
            continue;
        };
        let prefix = format!("{}:", f.display());
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        for line in combined.lines() {
            if !line.starts_with(&prefix) {
                continue;
            }
            if line.contains("Failed to resolve user") || line.contains("Failed to resolve group") {
                let target = line
                    .split('\'')
                    .nth(1)
                    .or_else(|| line.split('"').nth(1))
                    .unwrap_or("");
                if declared.contains(target) {
                    continue;
                }
            }
            bad.push(line.to_string());
        }
    }
    if !bad.is_empty() {
        return fail(
            id,
            format!("systemd-tmpfiles reported errors: {}", bad.join("; ")),
        );
    }
    ok(id, "MiOS tmpfiles.d configs parse clean")
}

// ---------------------------------------------------------------------------
// 15 & 16. Law 5 active-config scan (no vendor URLs, no :11434)
// ---------------------------------------------------------------------------
fn walk_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk_files(&p, out);
        } else if p.is_file() {
            out.push(p);
        }
    }
}

fn law5_scan_files(root: &Path) -> Vec<PathBuf> {
    const DIRS: &[&str] = &[
        "etc/containers/systemd",
        "usr/share/containers/systemd",
        "usr/lib/systemd/system",
        "usr/share/mios/ai",
        "etc/mios/ai",
    ];
    const EXTS: &[&str] = &[
        "container",
        "service",
        "json",
        "toml",
        "conf",
        "yaml",
        "yml",
    ];
    let mut all = Vec::new();
    for rel in DIRS {
        let dir = under(root, rel);
        if dir.is_dir() {
            walk_files(&dir, &mut all);
        }
    }
    all.into_iter()
        .filter(|p| {
            p.extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| EXTS.contains(&e))
        })
        .collect()
}

fn check_law5_no_vendor_urls(root: &Path) -> CheckResult {
    let id = "law5_no_vendor_urls";
    let re = Regex::new(
        r"https?://(api\.openai\.com|api\.anthropic\.com|generativelanguage\.googleapis\.com|api\.cohere\.|api\.mistral\.|api\.cline\.bot|api\.cursor\.com|api\.githubcopilot\.com)",
    )
    .expect("valid regex");
    let mut hits = Vec::new();
    for f in law5_scan_files(root) {
        let Ok(content) = fs::read_to_string(&f) else {
            continue;
        };
        for line in content.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with('#') || trimmed.starts_with("//") {
                continue;
            }
            if re.is_match(line) {
                hits.push(f.display().to_string());
                break;
            }
        }
    }
    if !hits.is_empty() {
        return fail(
            id,
            format!(
                "UNIFIED-AI-REDIRECTS: vendor cloud URL found in active config: {}",
                hits.join(", ")
            ),
        );
    }
    ok(id, "No vendor URLs in active config")
}

fn check_law5_no_dead_lane(root: &Path) -> CheckResult {
    let id = "law5_no_dead_lane";
    let mut hits = Vec::new();
    for f in law5_scan_files(root) {
        let Ok(content) = fs::read_to_string(&f) else {
            continue;
        };
        for line in content.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with('#') || trimmed.starts_with("//") {
                continue;
            }
            if line.contains(":11434") {
                hits.push(f.display().to_string());
                break;
            }
        }
    }
    if !hits.is_empty() {
        return fail(
            id,
            format!(
                "UNIFIED-AI-REDIRECTS: retired :11434 lane in active config: {}",
                hits.join(", ")
            ),
        );
    }
    ok(id, "No retired :11434 lane in active config")
}

// ---------------------------------------------------------------------------
// 17. Law 5 agent recursion guard
// ---------------------------------------------------------------------------
fn extract_port(url: &str) -> Option<String> {
    let re = Regex::new(r":(\d+)").expect("valid regex");
    re.captures(url).map(|c| c[1].to_string())
}

fn check_law5_no_agent_recursion(root: &Path) -> CheckResult {
    let id = "law5_no_agent_recursion";
    let ssot = under(root, "usr/share/mios/mios.toml");
    if !ssot.is_file() {
        return skip(id, format!("{} not found", ssot.display()));
    }
    let doc = match parse_toml_file(&ssot) {
        Ok(d) => d,
        Err(e) => return fail(id, e),
    };
    let orch_port = doc
        .get("ai")
        .and_then(|t| t.get("endpoint"))
        .and_then(toml::Value::as_str)
        .and_then(extract_port);
    let gw_port = doc
        .get("ports")
        .and_then(|t| t.get("hermes"))
        .and_then(|v| {
            v.as_integer()
                .map(|n| n.to_string())
                .or_else(|| v.as_str().map(|s| s.trim().to_string()))
        })
        .filter(|s| !s.is_empty());

    let mut labels = BTreeMap::new();
    if let Some(ref p) = orch_port {
        labels.insert(p.clone(), "orchestrator");
    }
    if let Some(ref p) = gw_port {
        labels.insert(p.clone(), "thin-gateway");
    }

    let mut bad = Vec::new();
    let agents = doc.get("agents").and_then(toml::Value::as_table);
    if let Some(table) = agents {
        for (name, cfg) in table {
            let Some(ep) = cfg.get("endpoint").and_then(toml::Value::as_str) else {
                continue;
            };
            if let Some(port) = extract_port(ep.trim()) {
                if let Some(role) = labels.get(&port) {
                    bad.push(format!(
                        "[agents.{name}] endpoint {ep} loops to {role} (:{port})"
                    ));
                }
            }
        }
    }
    if !bad.is_empty() {
        return fail(
            id,
            format!("UNIFIED-AI-REDIRECTS agent recursion: {}", bad.join("; ")),
        );
    }
    ok(
        id,
        format!(
            "orchestrator=:{} gateway=:{} agents={} clean",
            orch_port.as_deref().unwrap_or(""),
            gw_port.as_deref().unwrap_or(""),
            agents.map(|t| t.len()).unwrap_or(0)
        ),
    )
}

// ---------------------------------------------------------------------------
// 18. Law 6 unprivileged quadlets
// ---------------------------------------------------------------------------
fn check_law6_unprivileged_quadlets(root: &Path) -> CheckResult {
    let id = "law6_unprivileged_quadlets";
    let ssot = under(root, "usr/share/mios/mios.toml");
    if !ssot.is_file() {
        return skip(id, format!("{} not found", ssot.display()));
    }
    let doc = match parse_toml_file(&ssot) {
        Ok(d) => d,
        Err(e) => return fail(id, e),
    };
    let allowlist: BTreeSet<String> = doc
        .get("security")
        .and_then(|t| t.get("privileged_quadlets"))
        .and_then(|t| t.get("root"))
        .and_then(toml::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(toml::Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();

    let user_re = Regex::new(r"(?m)^[ \t]*User=(.*)$").expect("valid regex");
    let mut bad = Vec::new();
    for rel in ["etc/containers/systemd", "usr/share/containers/systemd"] {
        let dir = under(root, rel);
        if !dir.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        walk_files(&dir, &mut files);
        for f in files {
            if f.extension().and_then(|s| s.to_str()) != Some("container") {
                continue;
            }
            let Ok(content) = fs::read_to_string(&f) else {
                continue;
            };
            let user = user_re
                .captures(&content)
                .map(|c| c[1].trim().to_string())
                .unwrap_or_default();
            if user.is_empty() || user == "root" || user == "0" {
                let fname = f.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if !allowlist.contains(fname) {
                    bad.push(format!(
                        "{}: undocumented User=root/0 or missing User= (Law 6)",
                        f.display()
                    ));
                }
            }
        }
    }
    if !bad.is_empty() {
        return fail(id, format!("UNPRIVILEGED-QUADLETS: {}", bad.join("; ")));
    }
    ok(
        id,
        "Every Quadlet declares non-root User= (or is allowlisted)",
    )
}

// ---------------------------------------------------------------------------
// 19. Law 3 bound-images.d coverage
// ---------------------------------------------------------------------------
fn check_law3_bound_images(root: &Path) -> CheckResult {
    let id = "law3_bound_images";
    if !root.join(BINDINGS).is_dir() {
        return skip(id, format!("{BINDINGS} not present"));
    }
    match bound_images(root) {
        Ok((_, faults)) if faults.is_empty() => ok(
            id,
            "Every Quadlet has a corresponding bound-images.d/ symlink",
        ),
        Ok((_, faults)) => fail(id, format!("BOUND-IMAGES drift: {}", faults.join("; "))),
        Err(e) => fail(id, format!("BOUND-IMAGES could not be checked: {e}")),
    }
}

const BINDINGS: &str = "usr/lib/bootc/bound-images.d";

/// Law 3: how many Quadlets `root` holds, and each one whose image is not bound into the OS image.
/// The drift gate asks the same of the checkout.
pub fn bound_images(root: &Path) -> Result<(usize, Vec<String>), String> {
    let policy = parse_toml_file(&root.join("usr/share/mios/mios.toml"))?;
    let tokens: Vec<&str> = policy
        .get("build")
        .and_then(|b| b.get("bake")?.get("firstboot_tokens")?.as_array())
        .map(|a| a.iter().filter_map(toml::Value::as_str).collect())
        .unwrap_or_default();
    let mut errors = Vec::new();
    let mut seen = BTreeSet::new();
    let mut count = 0;
    for dir in ["etc/containers/systemd", "usr/share/containers/systemd"] {
        let dir = root.join(dir);
        if !dir.exists() {
            continue;
        }
        for quadlet in quadlets(&dir)? {
            count += 1;
            let base = quadlet
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            seen.insert(base.clone());
            let Some(fault) = unbound(root, &base) else {
                continue;
            };
            let body =
                fs::read_to_string(&quadlet).map_err(|e| format!("{}: {e}", quadlet.display()))?;
            let image = body
                .lines()
                .find_map(|l| l.strip_prefix("Image="))
                .unwrap_or("");
            if !tokens.iter().any(|t| !t.is_empty() && image.contains(t)) {
                errors.push(format!("{base}: {fault} in {BINDINGS}/"));
            }
        }
    }
    let failed = |e: std::io::Error| format!("{BINDINGS}: {e}");
    let mut stale = Vec::new();
    for entry in fs::read_dir(root.join(BINDINGS)).map_err(failed)? {
        let name = entry.map_err(failed)?.file_name();
        let name = name.to_string_lossy().into_owned();
        if name.ends_with(".container") && !seen.contains(&name) {
            stale.push(format!(
                "{name}: stale binding in {BINDINGS}/ (no source Quadlet)"
            ));
        }
    }
    stale.sort();
    errors.extend(stale);
    Ok((count, errors))
}

/// Whether `root` is a checkout that no build has bound images in: it has a .git, and its bindings
/// directory holds only the tracked .gitkeep. An image being built has that .gitkeep too, but no .git.
pub fn is_source_tree(root: &Path) -> bool {
    let names = fs::read_dir(root.join(BINDINGS)).map(|entries| {
        entries
            .map(|e| e.map(|e| e.file_name()))
            .collect::<Result<Vec<_>, _>>()
    });
    root.join(".git").exists() && matches!(names, Ok(Ok(names)) if names == [".gitkeep"])
}

/// Every `*.container` under `dir`, at any depth and through linked directories.
/// One that cannot be listed is an error, not an empty answer.
fn quadlets(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let failed = |e: std::io::Error| format!("{}: {e}", dir.display());
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).map_err(failed)? {
        let path = entry.map_err(failed)?.path();
        if path.is_dir() {
            // A link back up would only list the same units again.
            let real = path.canonicalize().map_err(failed)?;
            if !dir.canonicalize().map_err(failed)?.starts_with(real) {
                out.extend(quadlets(&path)?);
            }
        } else if path.extension().is_some_and(|x| x == "container") {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

/// Why the binding `name` binds nothing, if so. The build makes each one a link
/// to its Quadlet's installed path, which starts at the image root.
fn unbound(root: &Path, name: &str) -> Option<&'static str> {
    let link = root.join(BINDINGS).join(name);
    if link.symlink_metadata().is_err() {
        return Some("no symlink");
    }
    let Ok(target) = fs::read_link(&link) else {
        return Some("not a symlink");
    };
    let target = match target.strip_prefix("/") {
        Ok(installed) => root.join(installed),
        Err(_) => root.join(BINDINGS).join(target),
    };
    (!target.is_file()).then_some("broken symlink")
}

// ---------------------------------------------------------------------------
// 20. Law 10 BARE-SAFE-ENV
// ---------------------------------------------------------------------------
fn check_bare_safe_env(root: &Path) -> CheckResult {
    let id = "bare_safe_env";
    let ssot = under(root, "usr/share/mios/mios.toml");
    if !ssot.is_file() {
        return skip(id, format!("{} not found", ssot.display()));
    }
    let doc = match parse_toml_file(&ssot) {
        Ok(d) => d,
        Err(e) => return fail(id, e),
    };
    let Some(nb) = doc.get("security").and_then(|t| t.get("non_bare_env")) else {
        return fail(id, "BARE-SAFE-ENV: [security.non_bare_env] is missing");
    };
    let Some(max_declared) = nb.get("max_declared").and_then(toml::Value::as_integer) else {
        return fail(
            id,
            "BARE-SAFE-ENV: [security.non_bare_env].max_declared is missing",
        );
    };
    let declared_count = nb
        .get("keys")
        .and_then(toml::Value::as_array)
        .map(|a| a.len() as i64)
        .unwrap_or(0);
    if declared_count > max_declared {
        return fail(
            id,
            format!(
                "BARE-SAFE-ENV: {declared_count} keys declared non-bare but ceiling is {max_declared}"
            ),
        );
    }

    let Some(sk) = doc.get("security").and_then(|t| t.get("secret_keys")) else {
        return fail(
            id,
            "SECRETS-NEVER-IN-ENV: [security.secret_keys] is missing",
        );
    };
    let Some(min_keys) = sk.get("min_keys").and_then(toml::Value::as_integer) else {
        return fail(
            id,
            "SECRETS-NEVER-IN-ENV: [security.secret_keys].min_keys is unreadable",
        );
    };
    let sk_count = sk
        .get("keys")
        .and_then(toml::Value::as_array)
        .map(|a| a.len() as i64)
        .unwrap_or(0);
    if sk_count < min_keys {
        return fail(
            id,
            format!(
                "SECRETS-NEVER-IN-ENV: {sk_count} keys declared in [security.secret_keys], below floor of {min_keys}"
            ),
        );
    }

    ok(
        id,
        format!(
            "BARE-SAFE-ENV: {declared_count}/{max_declared} non-bare keys; {sk_count}>={min_keys} secret keys"
        ),
    )
}

// ---------------------------------------------------------------------------
// 21. Law 11 SECRETS-NEVER-IN-ENV (0600 mode)
// ---------------------------------------------------------------------------
fn check_secrets_never_in_env(root: &Path) -> CheckResult {
    let id = "secrets_never_in_env";
    let ssot = under(root, "usr/share/mios/mios.toml");
    let secret_keys: Vec<String> = if ssot.is_file() {
        parse_toml_file(&ssot)
            .ok()
            .and_then(|doc| {
                doc.get("security")
                    .and_then(|t| t.get("secret_keys"))
                    .and_then(|t| t.get("keys"))
                    .and_then(toml::Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(toml::Value::as_str)
                            .map(regex::escape)
                            .collect()
                    })
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let pattern = if secret_keys.is_empty() {
        r"\$6\$|\$y\$".to_string()
    } else {
        format!(r"({})=|\$6\$|\$y\$", secret_keys.join("|"))
    };
    let re = Regex::new(&pattern).expect("valid regex");

    const DIRS: &[&str] = &[
        "etc",
        "run/secrets",
        "usr/share/mios",
        "usr/lib/mios",
        "var/lib/mios",
    ];
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut bad = Vec::<String>::new();
    for rel in DIRS {
        let dir = under(root, rel);
        if !dir.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        walk_files(&dir, &mut files);
        for f in files {
            let fname = f.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if !fname.ends_with(".env") && !fname.contains("secrets") {
                continue;
            }
            let Ok(content) = fs::read_to_string(&f) else {
                continue;
            };
            let has_secret = content.lines().any(|line| {
                let t = line.trim_start();
                !t.starts_with('#') && re.is_match(line)
            });
            if has_secret {
                #[cfg(unix)]
                {
                    let mode = fs::metadata(&f)
                        .map(|m| m.permissions().mode() & 0o777)
                        .unwrap_or(0);
                    if mode != 0o600 {
                        bad.push(format!("{} (mode {:03o}, must be 600)", f.display(), mode));
                    }
                }
            }
        }
    }

    if !bad.is_empty() {
        return fail(
            id,
            format!(
                "SECRETS-NEVER-IN-ENV: secret-bearing env file is not mode 0600: {}",
                bad.join("; ")
            ),
        );
    }
    ok(id, "Every secret-bearing env file is mode 0600")
}

// ---------------------------------------------------------------------------
// 22. BOUND-IMAGES-RESOLVE
// ---------------------------------------------------------------------------
fn check_bound_images_resolve(root: &Path) -> CheckResult {
    let id = "bound_images_resolve";
    let bake_val = std::env::var("MIOS_BAKE_BOUND_IMAGES").unwrap_or_else(|_| "0".to_string());
    if matches!(bake_val.as_str(), "0" | "false" | "False" | "no" | "") {
        return skip(
            id,
            format!("MIOS_BAKE_BOUND_IMAGES={bake_val} (sidecar bake skipped)"),
        );
    }
    let lbi_dir = under(root, "usr/lib/bootc/bound-images.d");
    if !lbi_dir.is_dir() {
        return skip(id, format!("{} not present", lbi_dir.display()));
    }
    let lbi_tsv = under(root, "usr/share/mios/artifacts/sbom/bound-images.tsv");
    if !lbi_tsv.is_file() {
        return skip(id, format!("{} not present", lbi_tsv.display()));
    }
    let Ok(tsv_content) = fs::read_to_string(&lbi_tsv) else {
        return fail(id, format!("cannot read {}", lbi_tsv.display()));
    };
    let mut baked = BTreeSet::new();
    for line in tsv_content.lines() {
        let img = line.split('\t').next().unwrap_or("").trim();
        if !img.is_empty() && img != "image" {
            baked.insert(img.to_string());
        }
    }

    let default_re = Regex::new(r"^\$\{[A-Za-z0-9_]+:-(.+)\}$").expect("valid regex");
    let mut errors = Vec::new();
    if let Ok(rd) = fs::read_dir(&lbi_dir) {
        for entry in rd.filter_map(Result::ok) {
            let p = entry.path();
            if fs::symlink_metadata(&p)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
            {
                let target = match fs::canonicalize(&p) {
                    Ok(t) if t.is_file() => t,
                    _ => {
                        errors.push(format!(
                            "symlink {} points to nonexistent file",
                            p.file_name().and_then(|s| s.to_str()).unwrap_or("?")
                        ));
                        continue;
                    }
                };
                if let Ok(content) = fs::read_to_string(&target) {
                    if let Some(raw_line) = content
                        .lines()
                        .find(|l| l.trim_start().to_ascii_lowercase().starts_with("image="))
                    {
                        let raw_ref = raw_line
                            .split_once('=')
                            .map(|(_, v)| v.split('#').next().unwrap_or("").trim())
                            .unwrap_or("");
                        let resolved = if let Some(caps) = default_re.captures(raw_ref) {
                            caps[1].to_string()
                        } else {
                            raw_ref.to_string()
                        };
                        let resolved = resolved.trim_matches('"').trim_matches('\'');
                        if !resolved.is_empty()
                            && !resolved.starts_with("localhost/mios")
                            && !baked.contains(resolved)
                        {
                            errors.push(format!(
                                "Image '{resolved}' was not baked in bound-images.tsv"
                            ));
                        }
                    }
                }
            }
        }
    }
    if !errors.is_empty() {
        return fail(id, format!("BOUND-IMAGES-RESOLVE: {}", errors.join("; ")));
    }
    ok(id, "Every bound-images.d symlink resolves to a baked image")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn write_file(root: &Path, rel: &str, content: &str) {
        let p = under(root, rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(p, content).unwrap();
    }

    #[test]
    fn expired_password_positive_and_negative() {
        let tmp = TempDir::new().unwrap();
        write_file(tmp.path(), "etc/shadow", "mios:!*:20799:0:99999:7:::\n");
        assert_eq!(check_expired_password(tmp.path()).status, CheckStatus::Pass);

        write_file(
            tmp.path(),
            "etc/shadow",
            "mios:$6$fakehash:0:0:99999:7:::\n",
        );
        assert_eq!(check_expired_password(tmp.path()).status, CheckStatus::Fail);

        write_file(tmp.path(), "etc/shadow", "mios::0:0:99999:7:::\n");
        assert_eq!(check_expired_password(tmp.path()).status, CheckStatus::Fail);
    }

    #[test]
    fn kargs_positive_and_negative() {
        let tmp = TempDir::new().unwrap();
        assert_eq!(check_kargs(tmp.path()).status, CheckStatus::Fail);

        write_file(
            tmp.path(),
            "usr/lib/bootc/kargs.d/10-base.toml",
            "kargs = [\"iommu=pt\", \"lockdown=integrity\"]\n",
        );
        assert_eq!(check_kargs(tmp.path()).status, CheckStatus::Pass);

        write_file(
            tmp.path(),
            "usr/lib/bootc/kargs.d/15-bad.toml",
            "kargs = [\"rootflags=discard=async,noatime\"]\n",
        );
        write_file(
            tmp.path(),
            "usr/share/mios/mios.toml",
            "[bootc_install]\nroot_fs_type = \"xfs\"\n",
        );
        assert_eq!(check_kargs(tmp.path()).status, CheckStatus::Fail);

        write_file(
            tmp.path(),
            "usr/share/mios/mios.toml",
            "[bootc_install]\nroot_fs_type = \"btrfs\"\n",
        );
        assert_eq!(check_kargs(tmp.path()).status, CheckStatus::Pass);
    }

    #[test]
    fn cockpit_config_positive_and_negative() {
        let tmp = TempDir::new().unwrap();
        assert_eq!(check_cockpit_config(tmp.path()).status, CheckStatus::Skip);

        write_file(
            tmp.path(),
            "etc/cockpit/cockpit.conf",
            "[WebService]\nLoginTo = false\n",
        );
        assert_eq!(check_cockpit_config(tmp.path()).status, CheckStatus::Pass);

        write_file(
            tmp.path(),
            "etc/cockpit/cockpit.conf",
            "[WebService]\nLoginTo = true\n",
        );
        assert_eq!(check_cockpit_config(tmp.path()).status, CheckStatus::Fail);
    }

    #[test]
    fn wsl_conf_positive_and_negative() {
        let tmp = TempDir::new().unwrap();
        let valid = "[boot]\nsystemd=true\n[user]\ndefault=mios\n";
        write_file(tmp.path(), "etc/wsl.conf", valid);
        write_file(tmp.path(), "usr/lib/wsl.conf", valid);
        assert_eq!(check_wsl_conf(tmp.path()).status, CheckStatus::Pass);

        // CRLF fails
        write_file(
            tmp.path(),
            "etc/wsl.conf",
            "[boot]\r\nsystemd=true\r\n[user]\r\ndefault=mios\r\n",
        );
        assert_eq!(check_wsl_conf(tmp.path()).status, CheckStatus::Fail);

        // Drift from /usr/lib/wsl.conf fails
        write_file(
            tmp.path(),
            "etc/wsl.conf",
            "[boot]\nsystemd=false\n[user]\ndefault=mios\n",
        );
        assert_eq!(check_wsl_conf(tmp.path()).status, CheckStatus::Fail);
    }

    #[test]
    fn sysusers_fixed_uids_and_gid_resolution() {
        let tmp = TempDir::new().unwrap();
        write_file(
            tmp.path(),
            "usr/lib/sysusers.d/mios.conf",
            "g mios 1000\nu mios 1000:1000 \"MiOS\" /home/mios /bin/bash\n",
        );
        assert_eq!(
            check_sysusers_fixed_uids(tmp.path()).status,
            CheckStatus::Pass
        );
        assert_eq!(
            check_sysusers_gid_resolution(tmp.path()).status,
            CheckStatus::Pass
        );

        // Auto UID with login shell fails
        write_file(
            tmp.path(),
            "usr/lib/sysusers.d/bad.conf",
            "u baduser - \"Bad\" /home/bad /bin/bash\n",
        );
        assert_eq!(
            check_sysusers_fixed_uids(tmp.path()).status,
            CheckStatus::Fail
        );

        // A later auto-UID line for a user an earlier file already fixed is ignored,
        // as systemd-sysusers ignores it (first definition by file name wins).
        let tmp2 = TempDir::new().unwrap();
        write_file(
            tmp2.path(),
            "usr/lib/sysusers.d/10-mios.conf",
            "u cephadm 1005 \"Ceph\" /var/lib/cephadm /sbin/nologin\n",
        );
        write_file(
            tmp2.path(),
            "usr/lib/sysusers.d/cephadm.conf",
            "u cephadm - \"Ceph\" /var/lib/cephadm /bin/bash\n",
        );
        assert_eq!(
            check_sysusers_fixed_uids(tmp2.path()).status,
            CheckStatus::Pass
        );
        // The same auto-UID line still fails when it is the first definition.
        write_file(
            tmp2.path(),
            "usr/lib/sysusers.d/00-early.conf",
            "u cephadm - \"Ceph\" /var/lib/cephadm /bin/bash\n",
        );
        assert_eq!(
            check_sysusers_fixed_uids(tmp2.path()).status,
            CheckStatus::Fail
        );
        // "u!" (locked account) lines are users too.
        let tmp3 = TempDir::new().unwrap();
        write_file(
            tmp3.path(),
            "usr/lib/sysusers.d/bad.conf",
            "u! locked - \"L\" /home/l /bin/bash\n",
        );
        assert_eq!(
            check_sysusers_fixed_uids(tmp3.path()).status,
            CheckStatus::Fail
        );

        // Unresolved numeric GID fails
        write_file(
            tmp.path(),
            "usr/lib/sysusers.d/badgid.conf",
            "u nogrp 1001:9999 \"NoGrp\" /home/n /sbin/nologin\n",
        );
        assert_eq!(
            check_sysusers_gid_resolution(tmp.path()).status,
            CheckStatus::Fail
        );
    }

    #[test]
    fn tmpfiles_canonical_run_positive_and_negative() {
        let tmp = TempDir::new().unwrap();
        write_file(
            tmp.path(),
            "usr/lib/tmpfiles.d/mios.conf",
            "d /run/mios 0755 root root -\n",
        );
        assert_eq!(
            check_tmpfiles_canonical_run(tmp.path()).status,
            CheckStatus::Pass
        );

        write_file(
            tmp.path(),
            "usr/lib/tmpfiles.d/bad.conf",
            "d /var/run/mios 0755 root root -\n",
        );
        assert_eq!(
            check_tmpfiles_canonical_run(tmp.path()).status,
            CheckStatus::Fail
        );
    }

    #[test]
    fn law5_vendor_url_dead_lane_and_recursion() {
        let tmp = TempDir::new().unwrap();
        write_file(
            tmp.path(),
            "usr/share/mios/ai/cfg.toml",
            "# https://api.openai.com\nendpoint = \"http://127.0.0.1:8080/v1\"\n",
        );
        assert_eq!(
            check_law5_no_vendor_urls(tmp.path()).status,
            CheckStatus::Pass
        );
        assert_eq!(
            check_law5_no_dead_lane(tmp.path()).status,
            CheckStatus::Pass
        );

        write_file(
            tmp.path(),
            "usr/share/mios/ai/bad.toml",
            "url = \"https://api.openai.com/v1\"\n",
        );
        assert_eq!(
            check_law5_no_vendor_urls(tmp.path()).status,
            CheckStatus::Fail
        );

        write_file(
            tmp.path(),
            "usr/share/mios/ai/dead.toml",
            "url = \"http://127.0.0.1:11434/v1\"\n",
        );
        assert_eq!(
            check_law5_no_dead_lane(tmp.path()).status,
            CheckStatus::Fail
        );

        write_file(
            tmp.path(),
            "usr/share/mios/mios.toml",
            "[ai]\nendpoint = \"http://127.0.0.1:8081/v1\"\n[ports]\nhermes = 8082\n[agents.coder]\nendpoint = \"http://127.0.0.1:8090/v1\"\n",
        );
        assert_eq!(
            check_law5_no_agent_recursion(tmp.path()).status,
            CheckStatus::Pass
        );

        write_file(
            tmp.path(),
            "usr/share/mios/mios.toml",
            "[ai]\nendpoint = \"http://127.0.0.1:8081/v1\"\n[ports]\nhermes = 8082\n[agents.loop]\nendpoint = \"http://127.0.0.1:8081/v1\"\n",
        );
        assert_eq!(
            check_law5_no_agent_recursion(tmp.path()).status,
            CheckStatus::Fail
        );
    }

    #[test]
    fn law6_unprivileged_quadlets_positive_and_negative() {
        let tmp = TempDir::new().unwrap();
        write_file(
            tmp.path(),
            "usr/share/mios/mios.toml",
            "[security.privileged_quadlets]\nroot = [\"allowed.container\"]\n",
        );
        write_file(
            tmp.path(),
            "usr/share/containers/systemd/ok.container",
            "[Container]\nUser=1000\n",
        );
        write_file(
            tmp.path(),
            "usr/share/containers/systemd/allowed.container",
            "[Container]\nUser=root\n",
        );
        assert_eq!(
            check_law6_unprivileged_quadlets(tmp.path()).status,
            CheckStatus::Pass
        );

        write_file(
            tmp.path(),
            "usr/share/containers/systemd/bad.container",
            "[Container]\nImage=foo\n",
        );
        assert_eq!(
            check_law6_unprivileged_quadlets(tmp.path()).status,
            CheckStatus::Fail
        );
    }

    #[test]
    fn bare_safe_env_and_secrets_mode() {
        let tmp = TempDir::new().unwrap();
        write_file(
            tmp.path(),
            "usr/share/mios/mios.toml",
            "[security.non_bare_env]\nmax_declared = 1\nkeys = [\"MIOS_A\"]\n[security.secret_keys]\nmin_keys = 1\nkeys = [\"MIOS_TOKEN\"]\n",
        );
        assert_eq!(check_bare_safe_env(tmp.path()).status, CheckStatus::Pass);

        #[cfg(unix)]
        {
            let env_path = under(tmp.path(), "etc/test.env");
            fs::create_dir_all(env_path.parent().unwrap()).unwrap();
            fs::write(&env_path, "MIOS_TOKEN=secret\n").unwrap();
            fs::set_permissions(&env_path, fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                check_secrets_never_in_env(tmp.path()).status,
                CheckStatus::Fail
            );

            fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(
                check_secrets_never_in_env(tmp.path()).status,
                CheckStatus::Pass
            );
        }
    }

    #[test]
    fn version_ge_comparison() {
        assert!(version_ge("9.6", "9.6"));
        assert!(version_ge("9.10", "9.6"));
        assert!(!version_ge("9.5", "9.6"));
        assert!(version_ge("1.18.2", "1.18"));
        assert!(!version_ge("1.17.9", "1.18"));
    }
}
