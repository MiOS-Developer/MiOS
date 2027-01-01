// AI-hint: `miosd seal-composefs` -- Rust port of automation/77-composefs-verity.sh: writes ostree prepare-root.conf from [security].composefs_mode and `--check` verifies the sealed posture.
// AI-doc: usr/share/doc/mios/manual/automation.md
// AI-related: automation/77-composefs-verity.sh, usr/share/mios/mios.toml ([security].composefs_native)
//! Composefs/fs-verity sealing and its integrity check.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use clap::Args;

pub const DEFAULT_CONF: &str = "/usr/lib/ostree/prepare-root.conf";
pub const DEFAULT_ETC_SYSTEMD: &str = "/etc/systemd/system";
const REMOUNT_UNIT: &str = "systemd-remount-fs.service";

#[derive(Args, Debug, Clone, Default)]
pub struct SealComposefsArgs {
    /// Verify the sealed posture instead of writing it (non-zero exit on regression)
    #[arg(long)]
    pub check: bool,
    /// prepare-root.conf path (default: $COMPOSEFS_CONF, $COMPOSEFS_TARGET_CONF, then the FHS path)
    #[arg(long)]
    pub conf: Option<PathBuf>,
    /// Directory receiving the systemd-remount-fs mask (default: $SYSTEMD_ETC_DIR or /etc/systemd/system)
    #[arg(long)]
    pub etc_systemd: Option<PathBuf>,
    /// mios.toml to read [security] from (default: layered overlay)
    #[arg(long)]
    pub toml: Option<PathBuf>,
}

/// Typed diagnostics; every variant maps to one regression of the posture.
#[derive(Debug, PartialEq, Eq)]
pub enum SealError {
    ConfMissing(PathBuf),
    ConfUnreadable(PathBuf, String),
    ModeMismatch {
        expected: String,
        found: Option<String>,
    },
    TransientSet(String),
    MaskMissing(PathBuf),
    Io(String),
}

impl fmt::Display for SealError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConfMissing(p) => write!(
                f,
                "ConfMissing: {} does not exist (image is not sealed)",
                p.display()
            ),
            Self::ConfUnreadable(p, e) => write!(f, "ConfUnreadable: {}: {e}", p.display()),
            Self::ModeMismatch { expected, found } => write!(
                f,
                "ModeMismatch: [composefs] enabled = {} (expected {expected})",
                found.as_deref().unwrap_or("<unset>")
            ),
            Self::TransientSet(s) => write!(f, "TransientSet: [{s}] transient is not false"),
            Self::MaskMissing(p) => write!(
                f,
                "MaskMissing: {} is not a symlink to /dev/null",
                p.display()
            ),
            Self::Io(e) => write!(f, "Io: {e}"),
        }
    }
}

impl std::error::Error for SealError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub mode: String,
    pub mask_remount: bool,
}

fn truthy(v: &str) -> bool {
    matches!(v, "true" | "TRUE" | "1" | "yes" | "YES")
}

fn resolve_toml(explicit: &Option<PathBuf>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.clone());
    }
    if let Ok(p) = std::env::var("MIOS_TOML") {
        if !p.is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    let mut cands = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        cands.push(PathBuf::from(home).join(".config/mios/mios.toml"));
    }
    cands.push(PathBuf::from("/etc/mios/mios.toml"));
    cands.push(PathBuf::from("/usr/share/mios/mios.toml"));
    cands.into_iter().find(|p| p.is_file())
}

/// Read [security].composefs_mode / mask_systemd_remount_fs. Unknown mode -> verity (warns).
pub fn load_policy(toml_path: &Option<PathBuf>) -> Policy {
    let doc = resolve_toml(toml_path)
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| s.parse::<toml::Table>().ok());
    let sec = doc
        .as_ref()
        .and_then(|d| d.get("security"))
        .and_then(|v| v.as_table());
    let scalar = |k: &str| {
        sec.and_then(|t| t.get(k)).map(|v| match v {
            toml::Value::String(s) => s.clone(),
            other => other.to_string(),
        })
    };
    let mut mode = scalar("composefs_mode").unwrap_or_else(|| "verity".into());
    if !matches!(mode.as_str(), "verity" | "yes" | "off") {
        eprintln!("[WARN] Unknown composefs_mode='{mode}', falling back to 'verity'");
        mode = "verity".into();
    }
    let mask_remount = scalar("mask_systemd_remount_fs")
        .map(|v| truthy(&v))
        .unwrap_or(true);
    Policy { mode, mask_remount }
}

/// The exact prepare-root.conf the legacy heredoc produced.
pub fn render_conf(mode: &str) -> String {
    format!(
        "# AI-hint: ostree prepare-root (composefs mode, root/etc mount policy); generated from mios.toml [security].composefs_mode by automation/77-composefs-verity.sh.\n[composefs]\nenabled = {mode}\n\n[root]\ntransient = false\n\n[etc]\ntransient = false\n"
    )
}

/// Section-aware `key = value` lookup (prepare-root.conf uses bare words, so it is not strict TOML).
fn conf_value(text: &str, section: &str, key: &str) -> Option<String> {
    let mut cur = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            cur = rest.trim_end_matches(']').trim().to_string();
            continue;
        }
        if cur == section {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim() == key {
                    return Some(
                        v.split('#')
                            .next()
                            .unwrap_or("")
                            .trim()
                            .trim_matches('"')
                            .to_string(),
                    );
                }
            }
        }
    }
    None
}

fn ostree_context(etc_systemd: &Path) -> bool {
    etc_systemd != Path::new(DEFAULT_ETC_SYSTEMD)
        || Path::new("/ostree").is_dir()
        || Path::new("/sysroot/ostree").is_dir()
        || Path::new("/run/.containerenv").is_file()
}

struct Resolved {
    conf: PathBuf,
    conf_overridden: bool,
    etc_systemd: PathBuf,
}

fn resolve(args: &SealComposefsArgs) -> Resolved {
    let env = |k: &str| {
        std::env::var(k)
            .ok()
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let env_conf = env("COMPOSEFS_CONF");
    let conf_overridden = env_conf.is_some(); // parity: only $COMPOSEFS_CONF disables the mask
    let conf = args
        .conf
        .clone()
        .or(env_conf)
        .or_else(|| env("COMPOSEFS_TARGET_CONF"))
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONF));
    let etc_systemd = args
        .etc_systemd
        .clone()
        .or_else(|| env("SYSTEMD_ETC_DIR"))
        .unwrap_or_else(|| PathBuf::from(DEFAULT_ETC_SYSTEMD));
    Resolved {
        conf,
        conf_overridden,
        etc_systemd,
    }
}

fn mask_required(policy: &Policy, r: &Resolved) -> bool {
    !r.conf_overridden
        && policy.mode == "verity"
        && policy.mask_remount
        && ostree_context(&r.etc_systemd)
}

pub fn seal(args: &SealComposefsArgs) -> Result<(), SealError> {
    let policy = load_policy(&args.toml);
    let r = resolve(args);
    if policy.mode == "off" {
        println!("[SKIP] composefs_mode=off -- honoring base image's prepare-root.conf");
        return Ok(());
    }
    let io = |e: std::io::Error| SealError::Io(e.to_string());
    let orig = PathBuf::from(format!("{}.orig", r.conf.display()));
    if r.conf.is_file() && !orig.exists() {
        println!(
            "[INFO] Backing up existing {} -> {}",
            r.conf.display(),
            orig.display()
        );
        fs::copy(&r.conf, &orig).map_err(io)?;
    }
    println!(
        "[INFO] Writing {} with composefs mode={}",
        r.conf.display(),
        policy.mode
    );
    if let Some(parent) = r.conf.parent() {
        fs::create_dir_all(parent).map_err(io)?;
    }
    fs::write(&r.conf, render_conf(&policy.mode)).map_err(io)?;
    if mask_required(&policy, &r) {
        println!(
            "[INFO] Masking {REMOUNT_UNIT} in {}",
            r.etc_systemd.display()
        );
        fs::create_dir_all(&r.etc_systemd).map_err(io)?;
        let link = r.etc_systemd.join(REMOUNT_UNIT);
        if link.symlink_metadata().is_ok() {
            fs::remove_file(&link).map_err(io)?;
        }
        std::os::unix::fs::symlink("/dev/null", &link).map_err(io)?;
    }
    println!("[ OK ] Composefs mode={} configured", policy.mode);
    Ok(())
}

/// Collects every regression rather than stopping at the first.
pub fn check(args: &SealComposefsArgs) -> Vec<SealError> {
    let policy = load_policy(&args.toml);
    let r = resolve(args);
    if policy.mode == "off" {
        println!("[SKIP] composefs_mode=off -- nothing to verify");
        return Vec::new();
    }
    let text = match fs::read_to_string(&r.conf) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return vec![SealError::ConfMissing(r.conf)]
        }
        Err(e) => return vec![SealError::ConfUnreadable(r.conf, e.to_string())],
    };
    let mut errs = Vec::new();
    let found = conf_value(&text, "composefs", "enabled");
    if found.as_deref() != Some(policy.mode.as_str()) {
        errs.push(SealError::ModeMismatch {
            expected: policy.mode.clone(),
            found,
        });
    }
    for sec in ["root", "etc"] {
        if conf_value(&text, sec, "transient").as_deref() != Some("false") {
            errs.push(SealError::TransientSet(sec.to_string()));
        }
    }
    if mask_required(&policy, &r) {
        let link = r.etc_systemd.join(REMOUNT_UNIT);
        let ok = fs::read_link(&link)
            .map(|t| t == Path::new("/dev/null"))
            .unwrap_or(false);
        if !ok {
            errs.push(SealError::MaskMissing(link));
        }
    }
    errs
}

pub fn run(args: &SealComposefsArgs) -> Result<(), String> {
    if args.check {
        let errs = check(args);
        if errs.is_empty() {
            println!("[ OK ] composefs posture verified");
            return Ok(());
        }
        for e in &errs {
            eprintln!("[FAIL] {e}");
        }
        return Err(format!("{} composefs posture check(s) failed", errs.len()));
    }
    seal(args).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_matches_tracked_golden() {
        let golden = include_str!("../../../../usr/lib/ostree/prepare-root.conf");
        assert_eq!(render_conf("verity"), golden);
    }

    #[test]
    fn conf_parser_is_section_aware() {
        let t = render_conf("verity");
        assert_eq!(
            conf_value(&t, "composefs", "enabled").as_deref(),
            Some("verity")
        );
        assert_eq!(
            conf_value(&t, "root", "transient").as_deref(),
            Some("false")
        );
        assert_eq!(conf_value(&t, "root", "enabled"), None);
    }

    #[test]
    fn a_seal_passes_its_check_and_each_damage_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| dir.path().join(name);
        fs::write(
            file("mios.toml"),
            "[security]\ncomposefs_mode = \"verity\"\nmask_systemd_remount_fs = true\n",
        )
        .unwrap();
        let args = SealComposefsArgs {
            check: false,
            conf: Some(file("etc/prepare-root.conf")),
            etc_systemd: Some(file("systemd")),
            toml: Some(file("mios.toml")),
        };
        let (conf, mask) = (
            file("etc/prepare-root.conf"),
            file("systemd").join(REMOUNT_UNIT),
        );
        assert_eq!(check(&args), [SealError::ConfMissing(conf.clone())]);
        seal(&args).unwrap();
        assert_eq!(fs::read_to_string(&conf).unwrap(), render_conf("verity"));
        assert_eq!(fs::read_link(&mask).unwrap(), Path::new("/dev/null"));
        assert_eq!(check(&args), []);

        fs::remove_file(&mask).unwrap();
        assert_eq!(check(&args), [SealError::MaskMissing(mask)]);
        seal(&args).unwrap();
        fs::write(
            &conf,
            "[composefs]\nenabled = off\n[root]\ntransient = true\n[etc]\ntransient = false\n",
        )
        .unwrap();
        let mode = SealError::ModeMismatch {
            expected: "verity".into(),
            found: Some("off".into()),
        };
        assert_eq!(check(&args), [mode, SealError::TransientSet("root".into())]);
        let failed = run(&SealComposefsArgs {
            check: true,
            ..args
        });
        assert_eq!(failed.unwrap_err(), "2 composefs posture check(s) failed");
    }
}
